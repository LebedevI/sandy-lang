//! Авто­векторизация элемент-wise циклов (Этап 31).
//!
//! Пропуск выполняется после `inline::run` и перед `codegen`. Распознаётся
//! внутренний `while`-цикл вида:
//!
//! ```lisp
//! (let (i i64) INIT)                 ; непосредственно перед циклом
//! (while (i64.lt i N)
//!   (store.f64 base (i64.mul i 8) (f64.mul (load.f64 base2 (i64.mul i 8)) alpha))
//!   ...
//!   (set i (i64.add i 1)))
//! ```
//!
//! и переписывается в векторный цикл на существующих интринсиках
//! (`avx.load_pd`, `avx.mul_pd`, `avx.broadcast_sd`, ...), плюс скалярный
//! хвост на 0..LANES-1 итераций — это исходный цикл, продолжающийся с
//! первой невекторной итерации. Кодоген не меняется. Векторный цикл идёт
//! по той же индукционной переменной `i` (шаг LANES), поэтому новых
//! «прижимаемых» переменных не появляется — регистровое давление как у
//! скалярного кода.
//!
//! Гарантии: только бит-точные преобразования — каждый элемент вычисляется
//! теми же операциями в том же порядке, результат программы совпадает со
//! скалярным прогоном побитово. Поэтому подходят лишь циклы без перекрёстных
//! зависимостей: запрещены редукции (`set` по переменным вне тела), вызовы,
//! вложенный контроль, алиасы load/store по одной базе (синтаксическая
//! проверка — консервативная: ложный отказ, не ложный прогон).
//!
//! Скалярные типы: f64 (4 ланки, `vec4d`) и f32 (8 ланок, `vec8f`).
//! Векторный цикл идёт по исходной индукционной переменной, граница
//! инварианта инлайнится в условие. Темпы float-значений тела получают в
//! векторном цикле префикс `__vec_`: кодоген раскладывает слоты плоско на
//! всю функцию, и одно имя с типом `vec4d` в теле и `f64` в хвосте иначе
//! перезаписало бы запись в таблице слотов.
//! С `--bounds-check` пропуск отключён: векторные интринсики не проходят
//! проверку границ, ослаблять её нельзя.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Expr, Program, Span, Stmt, Ty};

/// Параметры векторизации для скалярного типа.
#[derive(Clone, Copy, PartialEq)]
struct Elem {
    scalar: Ty,
    vec: Ty,
    size: i64,
    lanes: i64,
    suffix: &'static str,
    bcast: &'static str,
}

fn elem_for_mem_op(op: &str) -> Option<Elem> {
    match op {
        "load.f64" | "store.f64" => Some(Elem {
            scalar: Ty::F64,
            vec: Ty::Vec4d,
            size: 8,
            lanes: 4,
            suffix: "pd",
            bcast: "avx.broadcast_sd",
        }),
        "load.f32" | "store.f32" => Some(Elem {
            scalar: Ty::F32,
            vec: Ty::Vec8f,
            size: 4,
            lanes: 8,
            suffix: "ps",
            bcast: "avx.broadcast_ss",
        }),
        _ => None,
    }
}

/// Векторный аналог скалярной float-операции.
fn vec_arith_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "f64.add" | "f32.add" => "avx.add",
        "f64.sub" | "f32.sub" => "avx.sub",
        "f64.mul" | "f32.mul" => "avx.mul",
        "f64.div" | "f32.div" => "avx.div",
        _ => return None,
    })
}

/// Конверсия в скалярный float-тип: имя операции -> тип результата.
fn conv_result_ty(op: &str) -> Option<Ty> {
    Some(match op {
        "i64.to_f64" | "f32.to_f64" => Ty::F64,
        "i64.to_f32" | "f64.to_f32" => Ty::F32,
        _ => return None,
    })
}

/// Конверсия, допустимая в векторизуемом значении, с проверкой аргумента.
fn conv_arg_ok(op: &str, arg: &Expr, scope: &BTreeMap<String, Ty>, ind: &str) -> bool {
    match op {
        "i64.to_f64" | "i64.to_f32" => is_i64_expr(arg, scope, ind),
        "f32.to_f64" => is_scalar_expr(arg, Ty::F32, scope, ind),
        "f64.to_f32" => is_scalar_expr(arg, Ty::F64, scope, ind),
        _ => false,
    }
}

fn call(op: &str, args: Vec<Expr>, span: Span) -> Expr {
    Expr::Call {
        op: op.to_string(),
        args,
        span,
    }
}

fn int_lit(v: i64, span: Span) -> Expr {
    Expr::Int { value: v, span }
}

fn ident(name: &str, span: Span) -> Expr {
    Expr::Ident {
        name: name.to_string(),
        span,
    }
}

pub fn run(mut prog: Program) -> Program {
    for f in prog.fns.iter_mut() {
        let mut scope: BTreeMap<String, Ty> = BTreeMap::new();
        for p in &f.params {
            scope.insert(p.name.clone(), p.ty);
        }
        let mut v = VecFn { bcasts: Vec::new() };
        let body = std::mem::take(&mut f.body);
        f.body = v.rewrite_block(body, &scope);
    }
    prog
}

struct VecFn {
    /// Инвариантные скалярные выражения текущего цикла, вынесенные в
    /// broadcast-регистры перед векторным `while`: `(выражение, имя __vec_bK)`.
    bcasts: Vec<(Expr, String)>,
}

impl VecFn {
    fn rewrite_block(&mut self, body: Vec<Stmt>, scope: &BTreeMap<String, Ty>) -> Vec<Stmt> {
        let mut out: Vec<Stmt> = Vec::with_capacity(body.len());
        let mut scope = scope.clone();
        for s in body {
            // let(i64) непосредственно перед while может оказаться объявлением
            // индукционной переменной — пара обрабатывается вместе.
            if matches!(s, Stmt::While { .. })
                && matches!(out.last(), Some(Stmt::Let { ty: Ty::I64, .. }))
            {
                let span = s.span();
                let (ind, init) = match out.last() {
                    Some(Stmt::Let {
                        name,
                        ty: Ty::I64,
                        value,
                        ..
                    }) => (name.clone(), value.clone()),
                    _ => unreachable!(),
                };
                let Stmt::While {
                    cond, body: wbody, ..
                } = s
                else {
                    unreachable!()
                };
                match self.try_vectorize(&ind, &init, &cond, wbody, &scope, span) {
                    Ok((stmts, names)) => {
                        for n in names {
                            scope.insert(n, Ty::I64);
                        }
                        out.extend(stmts);
                    }
                    Err((cond, wbody)) => {
                        let ext = extended_scope(&scope, &wbody);
                        let body = self.rewrite_block(wbody, &ext);
                        out.push(Stmt::While { cond, body, span });
                    }
                }
                continue;
            }
            match s {
                Stmt::While {
                    cond,
                    body: wbody,
                    span,
                } => {
                    let ext = extended_scope(&scope, &wbody);
                    let body = self.rewrite_block(wbody, &ext);
                    out.push(Stmt::While { cond, body, span });
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                    span,
                } => {
                    let ext_t = extended_scope(&scope, &then_body);
                    let then_body = self.rewrite_block(then_body, &ext_t);
                    let else_body = else_body.map(|b| {
                        let ext = extended_scope(&scope, &b);
                        self.rewrite_block(b, &ext)
                    });
                    out.push(Stmt::If {
                        cond,
                        then_body,
                        else_body,
                        span,
                    });
                }
                Stmt::Let {
                    name,
                    ty,
                    value,
                    span,
                } => {
                    scope.insert(name.clone(), ty);
                    out.push(Stmt::Let {
                        name,
                        ty,
                        value,
                        span,
                    });
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Попытка векторизации одного while. В случае отказа возвращает
    /// исходные cond/body для обычной рекурсии во вложенные тела.
    fn try_vectorize(
        &mut self,
        ind: &str,
        init: &Expr,
        cond: &Expr,
        body: Vec<Stmt>,
        scope: &BTreeMap<String, Ty>,
        span: Span,
    ) -> Result<(Vec<Stmt>, Vec<String>), (Expr, Vec<Stmt>)> {
        let mut mid = body;
        let orig_body = mid.clone();
        let fail = || (cond.clone(), orig_body.clone());
        self.bcasts.clear();

        // (while (i64.lt i N) ...)
        let Expr::Call {
            op: c_op,
            args: c_args,
            ..
        } = cond
        else {
            return Err(fail());
        };
        if c_op != "i64.lt" || c_args.len() != 2 {
            return Err(fail());
        }
        let n_expr = match &c_args[0] {
            Expr::Ident { name, .. } if name == ind => &c_args[1],
            _ => return Err(fail()),
        };
        if !is_i64_expr(n_expr, scope, ind) || !is_i64_expr(init, scope, ind) {
            return Err(fail());
        }

        // Последний оператор — (set i (i64.add i 1)) (допускается `1 i`).
        let Some(Stmt::Set {
            name: s_name,
            value: s_val,
            ..
        }) = mid.pop()
        else {
            return Err(fail());
        };
        if s_name != ind {
            return Err(fail());
        }
        let Expr::Call {
            op: i_op,
            args: i_args,
            ..
        } = &s_val
        else {
            return Err(fail());
        };
        let inc_ok = i_op == "i64.add"
            && i_args.len() == 2
            && match (&i_args[0], &i_args[1]) {
                (Expr::Ident { name, .. }, Expr::Int { value: 1, .. })
                | (Expr::Int { value: 1, .. }, Expr::Ident { name, .. }) => name == ind,
                _ => false,
            };
        if !inc_ok {
            return Err(fail());
        }

        // Тип элемента — по первой памятной операции в теле (любой глубины).
        let elem = first_mem_op(&mid).ok_or_else(fail)?;

        // Проверка и переписывание тела — один проход: формы аффинных i64-
        // темпов зависят от точки в теле.
        let mut aff: BTreeMap<String, (i64, Option<Expr>)> = BTreeMap::new();
        let mut scalar_temps: BTreeSet<String> = BTreeSet::new();
        let mut loads: Vec<(String, i64, Option<Expr>)> = Vec::new();
        let mut store_offsets: BTreeMap<String, (i64, Option<Expr>)> = BTreeMap::new();
        let mut vec_body: Vec<Stmt> = Vec::new();

        for s in mid {
            match s {
                Stmt::Let {
                    name,
                    ty,
                    value,
                    span: l_span,
                } if ty == elem.scalar => {
                    if !self.validate_value(
                        &value,
                        &elem,
                        &scalar_temps,
                        &aff,
                        scope,
                        ind,
                        &mut loads,
                    ) {
                        return Err(fail());
                    }
                    let vval =
                        self.vec_value(&value, &elem, &scalar_temps, &aff, scope, ind, l_span);
                    scalar_temps.insert(name.clone());
                    vec_body.push(Stmt::Let {
                        name: format!("__vec_{name}"),
                        ty: elem.vec,
                        value: vval,
                        span: l_span,
                    });
                }
                Stmt::Let {
                    name,
                    ty: Ty::I64,
                    value,
                    ..
                } => {
                    // i64-темп живёт только в адресах; в векторном теле
                    // исчезает — его форма подставлена в смещения.
                    let a = self.affine(&value, ind, &aff, scope).ok_or_else(fail)?;
                    aff.insert(name, a);
                }
                Stmt::Set {
                    name,
                    value,
                    span: st_span,
                } if scalar_temps.contains(&name) => {
                    if !self.validate_value(
                        &value,
                        &elem,
                        &scalar_temps,
                        &aff,
                        scope,
                        ind,
                        &mut loads,
                    ) {
                        return Err(fail());
                    }
                    let vval =
                        self.vec_value(&value, &elem, &scalar_temps, &aff, scope, ind, st_span);
                    vec_body.push(Stmt::Set {
                        name: format!("__vec_{name}"),
                        value: vval,
                        span: st_span,
                    });
                }
                Stmt::Set { name, value, .. } if aff.contains_key(&name) => {
                    let a = self.affine(&value, ind, &aff, scope).ok_or_else(fail)?;
                    aff.insert(name, a);
                }
                Stmt::Expr(Expr::Call {
                    op,
                    args,
                    span: m_span,
                }) if elem_for_mem_op(&op).map(|x| x.scalar) == Some(elem.scalar)
                    && op.starts_with("store.") =>
                {
                    if args.len() != 3 {
                        return Err(fail());
                    }
                    let base = match &args[0] {
                        Expr::Ident { name, .. } if scope.get(name) == Some(&Ty::Ptr) => {
                            name.clone()
                        }
                        _ => return Err(fail()),
                    };
                    let (coef, res) = self.affine(&args[1], ind, &aff, scope).ok_or_else(fail)?;
                    if coef != elem.size || store_offsets.contains_key(&base) {
                        return Err(fail());
                    }
                    if !self.validate_value(
                        &args[2],
                        &elem,
                        &scalar_temps,
                        &aff,
                        scope,
                        ind,
                        &mut loads,
                    ) {
                        return Err(fail());
                    }
                    vec_body.push(Stmt::Expr(call(
                        &format!("avx.store_{}", elem.suffix),
                        vec![
                            args[0].clone(),
                            vec_offset(ind, 0, res.clone(), &elem, m_span),
                            self.vec_value(
                                &args[2],
                                &elem,
                                &scalar_temps,
                                &aff,
                                scope,
                                ind,
                                m_span,
                            ),
                        ],
                        m_span,
                    )));
                    store_offsets.insert(base, (coef, res));
                }
                _ => return Err(fail()),
            }
        }

        // Load и store по одной базе допустимы только на идентичном смещении
        // (`y[i] = … y[i]`): итерации независимы. Любой сдвиг вроде
        // `x[i] = x[i-1] + 1` создаёт перекрёстную зависимость — отказ.
        for (base, coef, res) in &loads {
            if let Some((sc, sr)) = store_offsets.get(base) {
                if coef != sc || !same_opt_expr(res.as_ref(), sr.as_ref()) {
                    return Err(fail());
                }
            }
        }

        if vec_body.is_empty() {
            return Err(fail());
        }

        // Инвариантные broadcast-ы вычисляются один раз до цикла: codegen
        // промоутит читаемые переменные в YMM-регистры на время цикла, иначе
        // каждая итерация пересылала бы скаляр через стек (`vmovss`+`vbroadcast`).
        let mut stmts: Vec<Stmt> = Vec::with_capacity(self.bcasts.len() + 2);
        for (scalar, vname) in std::mem::take(&mut self.bcasts) {
            let vspan = scalar.span();
            stmts.push(Stmt::Let {
                name: vname,
                ty: elem.vec,
                value: call(elem.bcast, vec![scalar], vspan),
                span: vspan,
            });
        }
        // Граница инвариантна и чиста, поэтому инлайнится в условие.
        // Сравнение `(N - LANES) >= i` знаковое: при N < LANES разность
        // отрицательна и векторных итераций не выполняется.
        let mut vb = vec_body;
        vb.push(Stmt::Set {
            name: ind.to_string(),
            value: call(
                "i64.add",
                vec![ident(ind, span), int_lit(elem.lanes, span)],
                span,
            ),
            span,
        });
        stmts.push(Stmt::While {
            cond: call(
                "i64.ge",
                vec![
                    call(
                        "i64.sub",
                        vec![n_expr.clone(), int_lit(elem.lanes, span)],
                        span,
                    ),
                    ident(ind, span),
                ],
                span,
            ),
            body: vb,
            span,
        });
        // Исходный let с INIT не тронут: векторный цикл продвинул ту же
        // переменную i на кратное LANES значение, хвост доотрабатывает
        // остаток. Итоговое значение i совпадает с чисто скалярным прогоном.
        stmts.push(Stmt::While {
            cond: cond.clone(),
            body: orig_body,
            span,
        });
        Ok((stmts, Vec::new()))
    }

    /// Допустимо ли скалярное float-значение в векторизуемом теле:
    /// литерал (только f64), внешний скаляр нужного типа, темп тела,
    /// float-арифметика, конверсии инвариантов, загрузки (инвариантные
    /// и с шагом ровно elem). Смещения загрузок копятся для алиас-проверки.
    #[allow(clippy::too_many_arguments)]
    fn validate_value(
        &self,
        e: &Expr,
        elem: &Elem,
        temps: &BTreeSet<String>,
        aff: &BTreeMap<String, (i64, Option<Expr>)>,
        scope: &BTreeMap<String, Ty>,
        ind: &str,
        loads: &mut Vec<(String, i64, Option<Expr>)>,
    ) -> bool {
        match e {
            Expr::Float { .. } => elem.scalar == Ty::F64,
            Expr::Ident { name, .. } => {
                temps.contains(name) || scope.get(name) == Some(&elem.scalar)
            }
            Expr::Call { op, args, span: _ } => {
                if let Some(vop) = vec_arith_op(op) {
                    let _ = vop;
                    return args.len() == 2
                        && self.validate_value(&args[0], elem, temps, aff, scope, ind, loads)
                        && self.validate_value(&args[1], elem, temps, aff, scope, ind, loads);
                }
                if conv_result_ty(op) == Some(elem.scalar) {
                    return args.len() == 1 && conv_arg_ok(op, &args[0], scope, ind);
                }
                if op.starts_with("load.")
                    && elem_for_mem_op(op).map(|x| x.scalar) == Some(elem.scalar)
                    && args.len() == 2
                {
                    let base = match &args[0] {
                        Expr::Ident { name, .. } if scope.get(name) == Some(&Ty::Ptr) => {
                            name.clone()
                        }
                        _ => return false,
                    };
                    let Some((coef, res)) = self.affine(&args[1], ind, aff, scope) else {
                        return false;
                    };
                    // Шаг смещения — ровно elem (коэф. 0 с инвариантным
                    // остатком — инвариантная загрузка, допустима).
                    let off_ok = match coef {
                        0 => res.is_some(),
                        c if c == elem.size => true,
                        _ => false,
                    };
                    if !off_ok {
                        return false;
                    }
                    loads.push((base, coef, res));
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Переписывание скалярного float-значения в векторное. Смещения
    /// загрузок пересчитываются от той же индукционной переменной `ind`.
    fn vec_value(
        &mut self,
        e: &Expr,
        elem: &Elem,
        temps: &BTreeSet<String>,
        aff: &BTreeMap<String, (i64, Option<Expr>)>,
        scope: &BTreeMap<String, Ty>,
        ind: &str,
        _span: Span,
    ) -> Expr {
        match e {
            Expr::Ident { name, span } if temps.contains(name) => {
                ident(&format!("__vec_{name}"), *span)
            }
            Expr::Call { op, args, span } => {
                if let Some(vop) = vec_arith_op(op) {
                    return call(
                        &format!("{vop}_{}", elem.suffix),
                        vec![
                            self.vec_value(&args[0], elem, temps, aff, scope, ind, *span),
                            self.vec_value(&args[1], elem, temps, aff, scope, ind, *span),
                        ],
                        *span,
                    );
                }
                if conv_result_ty(op).is_some() {
                    // Инвариантная конверсия: одно значение на все ланки.
                    let c = call(op, args.clone(), *span);
                    return self.hoist_bcast(c);
                }
                if op.starts_with("load.") {
                    let (coef, res) = self.affine(&args[1], ind, aff, scope).unwrap_or((0, None));
                    if coef == 0 {
                        // Инвариантная загрузка: один элемент на все ланки.
                        return self.hoist_bcast(e.clone());
                    }
                    let off = vec_offset(ind, coef, res, elem, *span);
                    return call(
                        &format!("avx.load_{}", elem.suffix),
                        vec![args[0].clone(), off],
                        *span,
                    );
                }
                e.clone()
            }
            // Литерал/внешний скаляр — broadcast.
            _ => self.hoist_bcast(e.clone()),
        }
    }

    fn hoist_bcast(&mut self, scalar: Expr) -> Expr {
        if let Some((_, name)) = self.bcasts.iter().find(|(e, _)| same_expr(e, &scalar)) {
            return ident(name, scalar.span());
        }
        let name = format!("__vec_b{}", self.bcasts.len());
        let span = scalar.span();
        self.bcasts.push((scalar, name.clone()));
        ident(&name, span)
    }

    /// Аффинное выражение: коэффициент при `ind` и инвариантный остаток.
    fn affine(
        &self,
        e: &Expr,
        ind: &str,
        aff: &BTreeMap<String, (i64, Option<Expr>)>,
        scope: &BTreeMap<String, Ty>,
    ) -> Option<(i64, Option<Expr>)> {
        match e {
            Expr::Int { .. } => Some((0, Some(e.clone()))),
            Expr::Ident { name, .. } => {
                if name == ind {
                    return Some((1, None));
                }
                if let Some(a) = aff.get(name) {
                    return Some(a.clone());
                }
                if scope.get(name) == Some(&Ty::I64) {
                    return Some((0, Some(e.clone())));
                }
                None
            }
            Expr::Call { op, args, span } => match op.as_str() {
                "i64.add" | "i64.sub" if args.len() == 2 => {
                    let (ca, ra) = self.affine(&args[0], ind, aff, scope)?;
                    let (cb, rb) = self.affine(&args[1], ind, aff, scope)?;
                    let c = if op == "i64.add" {
                        ca.checked_add(cb)?
                    } else {
                        ca.checked_sub(cb)?
                    };
                    Some((c, combine_res(ra, rb, op == "i64.add", *span)))
                }
                "i64.mul" if args.len() == 2 => {
                    let (ca, ra) = self.affine(&args[0], ind, aff, scope)?;
                    let (cb, rb) = self.affine(&args[1], ind, aff, scope)?;
                    if ca != 0 && cb != 0 {
                        return None; // i²
                    }
                    if ca == 0 && cb == 0 {
                        return Some((0, combine_res(ra, rb, true, *span)));
                    }
                    let (c, r, v) = if ca != 0 {
                        let v = int_const(&args[1])?;
                        (ca.checked_mul(v)?, ra, v)
                    } else {
                        let v = int_const(&args[0])?;
                        (cb.checked_mul(v)?, rb, v)
                    };
                    Some((c, r.map(|x| mul_by(&x, v, *span))))
                }
                "i64.shl" if args.len() == 2 => {
                    let k = int_const(&args[1])?;
                    if !(0..=62).contains(&k) {
                        return None;
                    }
                    let (ca, ra) = self.affine(&args[0], ind, aff, scope)?;
                    let scale = 1_i64.checked_shl(k as u32)?;
                    Some((ca.checked_mul(scale)?, ra.map(|x| mul_by(&x, scale, *span))))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

/// Собрать scope, расширенный именами, объявленными непосредственно
/// в блоке (для спуска во вложенные тела).
fn extended_scope(scope: &BTreeMap<String, Ty>, body: &[Stmt]) -> BTreeMap<String, Ty> {
    let mut ext = scope.clone();
    for s in body {
        if let Stmt::Let { name, ty, .. } = s {
            ext.insert(name.clone(), *ty);
        }
    }
    ext
}

/// Тип элемента по первой load/store-операции в теле (обход выражений
/// любой глубины).
fn first_mem_op(body: &[Stmt]) -> Option<Elem> {
    fn scan(e: &Expr) -> Option<Elem> {
        match e {
            Expr::Call { op, args, .. } => {
                elem_for_mem_op(op).or_else(|| args.iter().find_map(scan))
            }
            _ => None,
        }
    }
    for s in body {
        let hit = match s {
            Stmt::Let { value, .. } => scan(value),
            Stmt::Set { value, .. } => scan(value),
            Stmt::Expr(e) => scan(e),
            _ => None,
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

/// Чистое i64-выражение над внешними именами: Int, внешние i64-имена
/// (кроме `ind`), вызовы `i64.*`.
fn is_i64_expr(e: &Expr, scope: &BTreeMap<String, Ty>, ind: &str) -> bool {
    match e {
        Expr::Int { .. } => true,
        Expr::Ident { name, .. } => name != ind && scope.get(name) == Some(&Ty::I64),
        Expr::Call { op, args, .. } => {
            op.starts_with("i64.") && args.iter().all(|a| is_i64_expr(a, scope, ind))
        }
        _ => false,
    }
}

/// Чистое скалярное float-выражение нужного типа (аргументы конверсий).
fn is_scalar_expr(e: &Expr, ty: Ty, scope: &BTreeMap<String, Ty>, ind: &str) -> bool {
    match e {
        Expr::Float { .. } => ty == Ty::F64,
        Expr::Ident { name, .. } => name != ind && scope.get(name) == Some(&ty),
        Expr::Call { op, args, .. } => {
            let prefix = match ty {
                Ty::F64 => "f64.",
                Ty::F32 => "f32.",
                _ => return false,
            };
            if op.starts_with(prefix) {
                return args.iter().all(|a| is_scalar_expr(a, ty, scope, ind));
            }
            conv_result_ty(op) == Some(ty)
                && args.len() == 1
                && conv_arg_ok(op, &args[0], scope, ind)
        }
        _ => false,
    }
}

/// Константный целочисленный литерал.
fn int_const(e: &Expr) -> Option<i64> {
    match e {
        Expr::Int { value, .. } => Some(*value),
        _ => None,
    }
}

fn same_opt_expr(a: Option<&Expr>, b: Option<&Expr>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => same_expr(x, y),
        _ => false,
    }
}

/// Структурное равенство выражений без учёта позиций в исходнике.
fn same_expr(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Int { value: x, .. }, Expr::Int { value: y, .. }) => x == y,
        (Expr::Float { value: x, .. }, Expr::Float { value: y, .. }) => x.to_bits() == y.to_bits(),
        (Expr::Ident { name: x, .. }, Expr::Ident { name: y, .. }) => x == y,
        (
            Expr::Call {
                op: xo, args: xa, ..
            },
            Expr::Call {
                op: yo, args: ya, ..
            },
        ) => xo == yo && xa.len() == ya.len() && xa.iter().zip(ya).all(|(u, v)| same_expr(u, v)),
        _ => false,
    }
}

/// Сложить/вычесть инвариантные остатки (None — нулевой).
fn combine_res(ra: Option<Expr>, rb: Option<Expr>, add: bool, span: Span) -> Option<Expr> {
    match (ra, rb) {
        (None, None) => None,
        (Some(x), None) => Some(x),
        (None, Some(x)) => {
            if add {
                Some(x)
            } else {
                Some(call("i64.sub", vec![int_lit(0, span), x], span))
            }
        }
        (Some(x), Some(y)) => Some(call(
            if add { "i64.add" } else { "i64.sub" },
            vec![x, y],
            span,
        )),
    }
}

/// Умножить инвариантный остаток на константу.
fn mul_by(e: &Expr, v: i64, span: Span) -> Expr {
    call("i64.mul", vec![e.clone(), int_lit(v, span)], span)
}

/// Векторное смещение: `ind * size + остаток` (коэф. при ind равен size).
fn vec_offset(ind: &str, _coef: i64, res: Option<Expr>, elem: &Elem, span: Span) -> Expr {
    let base = call(
        "i64.mul",
        vec![ident(ind, span), int_lit(elem.size, span)],
        span,
    );
    match res {
        Some(r) => call("i64.add", vec![base, r], span),
        None => base,
    }
}
