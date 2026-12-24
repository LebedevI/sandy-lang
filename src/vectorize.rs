//! Авто­векторизация элемент-wise циклов, редукций сумм и ветвлений-масок
//! (Этапы 31–32).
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
//! Гарантии: элемент-wise циклы и ветвления через маски (`vblendvps/pd`)
//! бит-точны — каждый элемент вычисляется теми же операциями в том же порядке.
//! Редукции сумм (`set acc (f64.add acc X)` / f32) включаются только флагом
//! `--vec-reduce`: они реассоциируют сложение float (4 независимых YMM-
//! аккумулятора по 4/8 ланок, финальное дерево сложений и `avx.reduce_add_*`,
//! затем `INIT_ACC + reduce + хвост`). Вызовы, вложенные циклы и обращения
//! к памяти с недоказанной независимостью запрещены (консервативно: ложный
//! отказ, не ложный прогон).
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

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};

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

/// Число независимых векторных аккумуляторов в редукции (`--vec-reduce`).
/// Подбирается замером b6_dot_f64 на Sandy Bridge (латентность vaddpd = 3 такта).
const REDUCE_ACCS: i64 = 4;

/// Скалярное сравнение float -> предикат `avx.cmp_<pred>_<pd|ps>`.
fn float_cmp_pred(op: &str) -> Option<&'static str> {
    let (ty, pred) = op.split_once('.')?;
    if !matches!(ty, "f64" | "f32") {
        return None;
    }
    match pred {
        "lt" => Some("lt"),
        "le" => Some("le"),
        "gt" => Some("gt"),
        "ge" => Some("ge"),
        "eq" => Some("eq"),
        "ne" => Some("ne"),
        _ => None,
    }
}

/// Проверенное тело векторизуемого цикла: адресные i64-темпы уже свёрнуты
/// в смещения load/store, остальные операции эмитятся в AVX 1.0.
enum BodyOp {
    LetTemp {
        name: String,
        value: Expr,
        span: Span,
    },
    SetTemp {
        name: String,
        value: Expr,
        span: Span,
    },
    Store {
        base: Expr,
        res: Option<Expr>,
        value: Expr,
        span: Span,
    },
    Reduce {
        acc: String,
        value: Expr,
        span: Span,
    },
    IfMask {
        cond: Expr,
        then_ops: Vec<BodyOp>,
        else_ops: Vec<BodyOp>,
        span: Span,
    },
}

impl BodyOp {
    fn span(&self) -> Span {
        match self {
            BodyOp::LetTemp { span, .. }
            | BodyOp::SetTemp { span, .. }
            | BodyOp::Store { span, .. }
            | BodyOp::Reduce { span, .. }
            | BodyOp::IfMask { span, .. } => *span,
        }
    }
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
///
/// Аргумент `i64.to_f64`/`i64.to_f32` раскрывается broadcast-ом до цикла,
/// поэтому в нём нет операций, способных дать trap (`i64.div`/`i64.rem`):
/// иначе цикл с нулём итераций (или нетакнутая ветвь маски) получил бы
/// SIGFPE раньше скалярного кода.
fn conv_arg_ok(op: &str, arg: &Expr, scope: &BTreeMap<String, Ty>, ind: &str) -> bool {
    match op {
        "i64.to_f64" | "i64.to_f32" => is_nontrapping_i64_expr(arg, scope, ind),
        "f32.to_f64" => is_scalar_expr(arg, Ty::F32, scope, ind),
        "f64.to_f32" => is_scalar_expr(arg, Ty::F64, scope, ind),
        _ => false,
    }
}

/// Чистое i64-выражение без trap-операций (`i64.div`/`i64.rem`): годится
/// для hoist-конверсии в broadcast.
fn is_nontrapping_i64_expr(e: &Expr, scope: &BTreeMap<String, Ty>, ind: &str) -> bool {
    match e {
        Expr::Int { .. } => true,
        Expr::Ident { name, .. } => name != ind && scope.get(name) == Some(&Ty::I64),
        Expr::Call { op, args, .. } => {
            op.starts_with("i64.")
                && !matches!(op.as_str(), "i64.div" | "i64.rem")
                && args.iter().all(|a| is_nontrapping_i64_expr(a, scope, ind))
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationStatus {
    Applied,
    Rejected,
}

impl OptimizationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            OptimizationStatus::Applied => "applied",
            OptimizationStatus::Rejected => "rejected",
        }
    }
}

/// Смысловая группа причины оптимизации (этап 43, пункт 4). Стабильные
/// строковые коды причин не меняются; категория делает отчёт машинно
/// читаемым без разбора `reason` по префиксам.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationCategory {
    Applied,
    Unsafe,
    Unsupported,
    NotImplemented,
}

impl OptimizationCategory {
    pub const ALL: &'static [OptimizationCategory] = &[
        OptimizationCategory::Applied,
        OptimizationCategory::Unsafe,
        OptimizationCategory::Unsupported,
        OptimizationCategory::NotImplemented,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OptimizationCategory::Applied => "applied",
            OptimizationCategory::Unsafe => "unsafe",
            OptimizationCategory::Unsupported => "unsupported",
            OptimizationCategory::NotImplemented => "not_implemented",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationReason {
    AppliedElementwise,
    AppliedMasked,
    AppliedReduction,
    UnsupportedLoopForm,
    UnsupportedExpression,
    PossibleAlias,
    ConditionalStore,
    ConditionalLoad,
    ExternalAccumulator,
    FloatReassociationDisabled,
    NotImplementedIntegerElementwise,
    NotImplementedFloatToInt,
}

impl OptimizationReason {
    pub const ALL: &'static [OptimizationReason] = &[
        OptimizationReason::AppliedElementwise,
        OptimizationReason::AppliedMasked,
        OptimizationReason::AppliedReduction,
        OptimizationReason::UnsupportedLoopForm,
        OptimizationReason::UnsupportedExpression,
        OptimizationReason::PossibleAlias,
        OptimizationReason::ConditionalStore,
        OptimizationReason::ConditionalLoad,
        OptimizationReason::ExternalAccumulator,
        OptimizationReason::FloatReassociationDisabled,
        OptimizationReason::NotImplementedIntegerElementwise,
        OptimizationReason::NotImplementedFloatToInt,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OptimizationReason::AppliedElementwise => "applied_elementwise",
            OptimizationReason::AppliedMasked => "applied_masked",
            OptimizationReason::AppliedReduction => "applied_reduction",
            OptimizationReason::UnsupportedLoopForm => "unsupported_loop_form",
            OptimizationReason::UnsupportedExpression => "unsupported_expression",
            OptimizationReason::PossibleAlias => "possible_alias",
            OptimizationReason::ConditionalStore => "conditional_store",
            OptimizationReason::ConditionalLoad => "conditional_load",
            OptimizationReason::ExternalAccumulator => "external_accumulator",
            OptimizationReason::FloatReassociationDisabled => "float_reassociation_disabled",
            OptimizationReason::NotImplementedIntegerElementwise => {
                "not_implemented_integer_elementwise"
            }
            OptimizationReason::NotImplementedFloatToInt => "not_implemented_float_to_int",
        }
    }

    pub fn category(self) -> OptimizationCategory {
        match self {
            OptimizationReason::AppliedElementwise
            | OptimizationReason::AppliedMasked
            | OptimizationReason::AppliedReduction => OptimizationCategory::Applied,
            OptimizationReason::PossibleAlias
            | OptimizationReason::ConditionalStore
            | OptimizationReason::ConditionalLoad
            | OptimizationReason::ExternalAccumulator
            | OptimizationReason::FloatReassociationDisabled => OptimizationCategory::Unsafe,
            OptimizationReason::UnsupportedLoopForm | OptimizationReason::UnsupportedExpression => {
                OptimizationCategory::Unsupported
            }
            OptimizationReason::NotImplementedIntegerElementwise
            | OptimizationReason::NotImplementedFloatToInt => OptimizationCategory::NotImplemented,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Reject {
    reason: OptimizationReason,
    span: Span,
}

impl Reject {
    fn new(reason: OptimizationReason, span: Span) -> Self {
        Self { reason, span }
    }
}

#[derive(Clone, Debug)]
pub struct OptimizationNote {
    pub function: String,
    /// Точная позиция операции/выражения внутри цикла (для применённого
    /// преобразования — первая операция тела; для отказа — виновный узел).
    pub span: Span,
    /// Позиция самого `while` (сохранена для совместимости и контекста).
    pub loop_span: Span,
    pub pass: &'static str,
    pub status: OptimizationStatus,
    pub reason: OptimizationReason,
}

impl OptimizationNote {
    pub fn category(&self) -> OptimizationCategory {
        self.reason.category()
    }
}

#[derive(Clone, Copy, Default)]
pub struct Options {
    /// Разрешить реассоциацию сумм f64/f32 в редукциях (`--vec-reduce`).
    pub vec_reduce: bool,
}

pub fn run(mut prog: Program, opts: Options) -> (Program, Vec<OptimizationNote>) {
    let mut notes = Vec::new();
    for f in prog.fns.iter_mut() {
        let mut scope: BTreeMap<String, Ty> = BTreeMap::new();
        for p in &f.params {
            scope.insert(p.name.clone(), p.ty);
        }
        let mut v = VecFn {
            bcasts: Vec::new(),
            ptrs: BTreeMap::new(),
            emit_ind: String::new(),
            opts,
            function: f.name.clone(),
            notes: Vec::new(),
        };
        v.ptrs = pointer_origins(f);
        let body = std::mem::take(&mut f.body);
        f.body = v.rewrite_block(body, &scope);
        notes.extend(v.notes);
    }
    (prog, notes)
}

#[derive(Clone)]
enum PtrOrigin {
    Unknown,
    Alloc {
        id: Span,
        size: Option<i64>,
        offset: Option<i64>,
    },
}

struct VecFn {
    /// Инвариантные скалярные выражения текущего цикла, вынесенные в
    /// broadcast-регистры перед векторным `while`: `(выражение, имя __vec_bK)`.
    bcasts: Vec<(Expr, String)>,
    ptrs: BTreeMap<String, PtrOrigin>,
    /// Имя индукционной переменной в эмитируемом векторном теле. Обычно
    /// совпадает с исходным `ind`, но под внешним guard-`if` это локальная
    /// копия `__vec_iv_<ind>`: копия объявлена внутри ветки и потому
    /// промоутится в регистр, не упираясь в резерв пула (см. Этап 37).
    emit_ind: String,
    opts: Options,
    function: String,
    notes: Vec<OptimizationNote>,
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
                    Ok((stmts, names, reason, op_span)) => {
                        for n in names {
                            scope.insert(n, Ty::I64);
                        }
                        self.notes.push(OptimizationNote {
                            function: self.function.clone(),
                            span: op_span,
                            loop_span: span,
                            pass: "vectorize",
                            status: OptimizationStatus::Applied,
                            reason,
                        });
                        out.extend(stmts);
                    }
                    Err((cond, wbody, reject)) => {
                        if let Some(reject) = reject {
                            self.notes.push(OptimizationNote {
                                function: self.function.clone(),
                                span: reject.span,
                                loop_span: span,
                                pass: "vectorize",
                                status: OptimizationStatus::Rejected,
                                reason: reject.reason,
                            });
                        }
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
    /// исходные cond/body для обычной рекурсии во вложенные тела и точную
    /// позицию виновного узла (причина + span).
    fn try_vectorize(
        &mut self,
        ind: &str,
        init: &Expr,
        cond: &Expr,
        body: Vec<Stmt>,
        scope: &BTreeMap<String, Ty>,
        span: Span,
    ) -> Result<(Vec<Stmt>, Vec<String>, OptimizationReason, Span), (Expr, Vec<Stmt>, Option<Reject>)>
    {
        let mut mid = body;
        let orig_body = mid.clone();
        let candidate = first_mem_op(&mid).is_some() || has_float_reduction(&mid, scope);
        if !candidate {
            if let Some(sp) = detect_int_elementwise_span(ind, init, cond, &mid, scope) {
                return Err((
                    cond.clone(),
                    orig_body.clone(),
                    Some(Reject::new(
                        OptimizationReason::NotImplementedIntegerElementwise,
                        sp,
                    )),
                ));
            }
        }
        let fail = |reason, span| {
            (
                cond.clone(),
                orig_body.clone(),
                candidate.then_some(Reject::new(reason, span)),
            )
        };
        self.bcasts.clear();

        // (while (i64.lt i N) ...)
        let Expr::Call {
            op: c_op,
            args: c_args,
            ..
        } = cond
        else {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, cond.span()));
        };
        if c_op != "i64.lt" || c_args.len() != 2 {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, cond.span()));
        }
        let n_expr = match &c_args[0] {
            Expr::Ident { name, .. } if name == ind => &c_args[1],
            _ => {
                return Err(fail(
                    OptimizationReason::UnsupportedLoopForm,
                    c_args[0].span(),
                ));
            }
        };
        if !is_i64_expr(n_expr, scope, ind) {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, n_expr.span()));
        }
        if !is_i64_expr(init, scope, ind) {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, init.span()));
        }

        // Последний оператор — (set i (i64.add i 1)) (допускается `1 i`).
        let last_span = mid.last().map(Stmt::span).unwrap_or(span);
        let Some(Stmt::Set {
            name: s_name,
            value: s_val,
            span: set_span,
        }) = mid.pop()
        else {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, last_span));
        };
        if s_name != ind {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, set_span));
        }
        let Expr::Call {
            op: i_op,
            args: i_args,
            ..
        } = &s_val
        else {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, s_val.span()));
        };
        let inc_ok = i_op == "i64.add"
            && i_args.len() == 2
            && match (&i_args[0], &i_args[1]) {
                (Expr::Ident { name, .. }, Expr::Int { value: 1, .. })
                | (Expr::Int { value: 1, .. }, Expr::Ident { name, .. }) => name == ind,
                _ => false,
            };
        if !inc_ok {
            return Err(fail(OptimizationReason::UnsupportedLoopForm, s_val.span()));
        }

        // Тип элемента — по первой памятной операции в теле (любой глубины).
        let Some(elem) = first_mem_op(&mid) else {
            let sp = float_reduction_span(&mid, scope)
                .or_else(|| mid.first().map(Stmt::span))
                .unwrap_or(span);
            return Err(fail(OptimizationReason::UnsupportedExpression, sp));
        };

        let external_accs = find_acc_sets(&mid, scope, &elem, ind);
        if !self.opts.vec_reduce && !external_accs.is_empty() {
            let (reason, sp) = if let Some(reduction_span) = float_reduction_span(&mid, scope) {
                (
                    OptimizationReason::FloatReassociationDisabled,
                    reduction_span,
                )
            } else {
                (OptimizationReason::ExternalAccumulator, external_accs[0].1)
            };
            return Err(fail(reason, sp));
        }
        if let Some(sp) = has_conditional_store(&mid) {
            return Err(fail(OptimizationReason::ConditionalStore, sp));
        }
        // Ветка `if` исполняется спекулятивно для всех ланок векторного шага:
        // загрузка внутри неё прочитала бы адреса ланок, для которых скалярный
        // код её не выполнял (возможен выход за границу буфера). Загрузки в
        // условии верхнего уровня `if` исполняются и скаляром, поэтому
        // допустимы; вложенные условия и тела ветвей — нет.
        if let Some(sp) = has_conditional_load(&mid) {
            return Err(fail(OptimizationReason::ConditionalLoad, sp));
        }

        // Редукция возможна только по внешнему f64/f32 аккумулятору и только
        // под --vec-reduce (перестановка сумм меняет округление float).
        let acc_candidate = if self.opts.vec_reduce {
            external_accs.into_iter().next().map(|(name, _)| name)
        } else {
            None
        };

        let mut parser = LoopParser::new(&elem, ind, scope, acc_candidate.as_deref());
        let ops = match parser.parse_ops(&mid, BranchPos::Top) {
            Ok(ops) => ops,
            Err(reject) => return Err(fail(reject.reason, reject.span)),
        };

        // Разные имена указателей недостаточны для доказательства независимости:
        // они могут содержать один адрес. Допустимы обращения к разным
        // allocation, к одному адресу с идентичным смещением и к доказуемо
        // непересекающимся диапазонам одного allocation.
        for load in &parser.loads {
            for store in parser.store_offsets.values() {
                if !self.independent_access(
                    &load.base,
                    load.coef,
                    load.res.as_ref(),
                    &store.base,
                    store.coef,
                    store.res.as_ref(),
                    init,
                    n_expr,
                    &elem,
                ) {
                    return Err(fail(OptimizationReason::PossibleAlias, store.span));
                }
            }
        }
        let stores: Vec<_> = parser.store_offsets.values().collect();
        for (i, a) in stores.iter().enumerate() {
            for b in stores.iter().skip(i + 1) {
                if !self.independent_access(
                    &a.base,
                    a.coef,
                    a.res.as_ref(),
                    &b.base,
                    b.coef,
                    b.res.as_ref(),
                    init,
                    n_expr,
                    &elem,
                ) {
                    return Err(fail(OptimizationReason::PossibleAlias, b.span));
                }
            }
        }

        let has_store = ops.iter().any(|o| matches!(o, BodyOp::Store { .. }));
        let reduce_acc = parser.found_reduce.clone();
        if !has_store && reduce_acc.is_none() {
            let sp = ops.first().map(BodyOp::span).unwrap_or(span);
            return Err(fail(OptimizationReason::UnsupportedExpression, sp));
        }
        let applied_reason = if reduce_acc.is_some() {
            OptimizationReason::AppliedReduction
        } else if ops_have_if(&ops) {
            OptimizationReason::AppliedMasked
        } else {
            OptimizationReason::AppliedElementwise
        };
        let applied_span = ops.first().map(BodyOp::span).unwrap_or(span);

        let n_accs = if reduce_acc.is_some() { REDUCE_ACCS } else { 1 };
        let step = elem.lanes * n_accs;
        let needs_all_ones = ops_have_if(&ops);
        let all_ones_name = format!("__vec_allones_{ind}");
        let vid = format!("__vec_iv_{ind}");
        self.emit_ind = vid.clone();

        let mut vec_body: Vec<Stmt> = Vec::new();
        for k in 0..n_accs {
            let shift = k * elem.lanes * elem.size;
            let mut cur: BTreeMap<String, Expr> = BTreeMap::new();
            let mut acc_delta = None;
            self.emit_ops(
                &parser,
                &ops,
                shift,
                false,
                &ident(&all_ones_name, span),
                &mut cur,
                &mut acc_delta,
                &mut vec_body,
                k,
            );
        }

        // Инвариантные broadcast-ы и all-ones вычисляются один раз до цикла:
        // codegen промоутит их в YMM-регистры на время цикла.
        let mut stmts: Vec<Stmt> = Vec::with_capacity(self.bcasts.len() + 4 + n_accs as usize);
        if needs_all_ones {
            stmts.push(Stmt::Let {
                name: all_ones_name,
                ty: elem.vec,
                value: call(
                    if elem.suffix == "pd" {
                        "avx.all_ones_pd"
                    } else {
                        "avx.all_ones_ps"
                    },
                    vec![],
                    span,
                ),
                span,
            });
        }
        if let Some(acc) = &reduce_acc {
            // Аддитивная единица IEEE-754, сохраняющая знак нуля: -0.0 + x
            // побитово равен x (включая x = -0.0 и +0.0), тогда как +0.0
            // превращает -0.0 в +0.0. Без этого сумма всех -0.0 и пустая
            // редукция теряли знак нуля, инактивный с точки зрения скаляра.
            for k in 0..n_accs {
                stmts.push(Stmt::Let {
                    name: acc_vec_name(acc, k),
                    ty: elem.vec,
                    value: call(elem.bcast, vec![float_neg_zero(span, elem.scalar)], span),
                    span,
                });
            }
        }
        for (scalar, vname) in std::mem::take(&mut self.bcasts) {
            let vspan = scalar.span();
            stmts.push(Stmt::Let {
                name: vname,
                ty: elem.vec,
                value: call(elem.bcast, vec![scalar], vspan),
                span: vspan,
            });
        }

        // При N < MIN + step даже диапазон от MIN содержит меньше одного
        // векторного шага. Внешняя проверка не даёт N - step переполниться.
        // Для остальных N прежнее знаковое сравнение безопасно: при N < step
        // разность отрицательна и векторных итераций не выполняется.
        // Счётчик векторной части — локальная копия внутри ветки: `if` перед
        // циклом сбрасывает прижатые значения, а копия, объявленная веткой,
        // снова прижимается/промоутится и не теряет регистр в плотных функциях.
        vec_body.push(Stmt::Set {
            name: vid.clone(),
            value: call(
                "i64.add",
                vec![ident(&vid, span), int_lit(step, span)],
                span,
            ),
            span,
        });
        // При константном N границу `N - step` считаем на компиляции:
        // иначе codegen эмитит `mov r10, N; sub r10, step` на каждой итерации
        // (4 инструкции в условии вместо cmp/jcc). Для переменного N и при
        // переполнении (N < i64::MIN + step — внешний guard тогда ложен)
        // остаётся прежнее выражение.
        let bound = match int_const(n_expr).and_then(|n| n.checked_sub(step)) {
            Some(b) => int_lit(b, span),
            None => call("i64.sub", vec![n_expr.clone(), int_lit(step, span)], span),
        };
        stmts.push(Stmt::If {
            cond: call(
                "i64.ge",
                vec![n_expr.clone(), int_lit(i64::MIN + step, span)],
                span,
            ),
            then_body: vec![
                Stmt::Let {
                    name: vid.clone(),
                    ty: Ty::I64,
                    value: ident(ind, span),
                    span,
                },
                Stmt::While {
                    cond: call("i64.le", vec![ident(&vid, span), bound], span),
                    body: vec_body,
                    span,
                },
                Stmt::Set {
                    name: ind.to_string(),
                    value: ident(&vid, span),
                    span,
                },
            ],
            else_body: None,
            span,
        });
        self.emit_ind.clear();

        // Финальная свёртка аккумуляторов и редукция ланок:
        // строго `INIT_ACC + reduce(lane_sums)`, затем скалярный хвост.
        if let Some(acc) = &reduce_acc {
            let names: Vec<String> = (0..n_accs).map(|k| acc_vec_name(acc, k)).collect();
            let tree = tree_sum(&names, elem.suffix, span);
            let red = call(&format!("avx.reduce_add_{}", elem.suffix), vec![tree], span);
            let acc_add = if elem.scalar == Ty::F64 {
                "f64.add"
            } else {
                "f32.add"
            };
            stmts.push(Stmt::Set {
                name: acc.clone(),
                value: call(acc_add, vec![ident(acc, span), red], span),
                span,
            });
        }

        // Исходный let с INIT не тронут: векторный цикл продвинул ту же
        // переменную i на кратное step значение, хвост доотрабатывает
        // остаток. Итоговое значение i совпадает с чисто скалярным прогоном.
        stmts.push(Stmt::While {
            cond: cond.clone(),
            body: orig_body,
            span,
        });
        Ok((stmts, Vec::new(), applied_reason, applied_span))
    }

    fn independent_access(
        &self,
        a: &str,
        ac: i64,
        ar: Option<&Expr>,
        b: &str,
        bc: i64,
        br: Option<&Expr>,
        init: &Expr,
        n: &Expr,
        elem: &Elem,
    ) -> bool {
        if let (Some(init), Some(n)) = (int_const(init), int_const(n)) {
            if init >= n {
                return true;
            }
        }
        let ao = self.ptrs.get(a).unwrap_or(&PtrOrigin::Unknown);
        let bo = self.ptrs.get(b).unwrap_or(&PtrOrigin::Unknown);
        let same_base = a == b
            || match (ao, bo) {
                (
                    PtrOrigin::Alloc {
                        id: ai, offset: ao, ..
                    },
                    PtrOrigin::Alloc {
                        id: bi, offset: bo, ..
                    },
                ) => ai == bi && ao.is_some() && ao == bo,
                _ => false,
            };
        if same_base {
            return ac == bc && same_opt_expr(ar, br);
        }
        if let (
            PtrOrigin::Alloc {
                id: ai,
                size: asize,
                offset: aoff,
            },
            PtrOrigin::Alloc {
                id: bi,
                offset: boff,
                ..
            },
        ) = (ao, bo)
        {
            if ai != bi {
                return true;
            }
            if let (Some(size), Some(aoff), Some(boff)) = (*asize, *aoff, *boff) {
                let arange = access_range(aoff, ac, ar, init, n, size, elem.size);
                let brange = access_range(boff, bc, br, init, n, size, elem.size);
                if let (Some((a0, a1)), Some((b0, b1))) = (arange, brange) {
                    return a1 <= b0 || b1 <= a0;
                }
            }
        }
        false
    }

    /// Эмит векторных инструкций для проверенных операций тела цикла.
    /// `cur` — текущие значения изменённых в ветке темпов (SSA-подстановка);
    /// `shift` — смещение в байтах для k-го аккумулятора редукции.
    #[allow(clippy::too_many_arguments)]
    fn emit_ops(
        &mut self,
        p: &LoopParser<'_>,
        ops: &[BodyOp],
        shift: i64,
        in_branch: bool,
        all_ones: &Expr,
        cur: &mut BTreeMap<String, Expr>,
        acc_delta: &mut Option<Expr>,
        out: &mut Vec<Stmt>,
        acc_idx: i64,
    ) {
        let elem = &p.elem;
        let ind = self.emit_ind.clone();
        let ind = ind.as_str();
        for op in ops {
            match op {
                BodyOp::LetTemp { name, value, span } => {
                    let v = self.vec_value(p, value, cur, shift, *span);
                    out.push(Stmt::Let {
                        name: format!("__vec_{name}"),
                        ty: elem.vec,
                        value: v,
                        span: *span,
                    });
                }
                BodyOp::SetTemp { name, value, span } => {
                    let v = self.vec_value(p, value, cur, shift, *span);
                    if in_branch {
                        cur.insert(name.clone(), v);
                    } else {
                        out.push(Stmt::Set {
                            name: format!("__vec_{name}"),
                            value: v,
                            span: *span,
                        });
                    }
                }
                BodyOp::Store {
                    base,
                    res,
                    value,
                    span,
                } => {
                    let off = vec_offset(ind, 0, res.clone(), elem, shift, *span);
                    let val = self.vec_value(p, value, cur, shift, *span);
                    out.push(Stmt::Expr(call(
                        &format!("avx.store_{}", elem.suffix),
                        vec![base.clone(), off, val],
                        *span,
                    )));
                }
                BodyOp::Reduce { acc, value, span } => {
                    let v = self.vec_value(p, value, cur, shift, *span);
                    if in_branch {
                        *acc_delta = Some(v);
                    } else {
                        let aname = acc_vec_name(acc, acc_idx);
                        out.push(Stmt::Set {
                            name: aname.clone(),
                            value: call(
                                &format!("avx.add_{}", elem.suffix),
                                vec![ident(&aname, *span), v],
                                *span,
                            ),
                            span: *span,
                        });
                    }
                }
                BodyOp::IfMask {
                    cond,
                    then_ops,
                    else_ops,
                    span,
                } => {
                    let mask = self.vec_mask(p, cond, cur, shift, all_ones);
                    let mut t_cur = cur.clone();
                    let mut e_cur = cur.clone();
                    let mut t_delta = None;
                    let mut e_delta = None;
                    self.emit_ops(
                        p,
                        then_ops,
                        shift,
                        true,
                        all_ones,
                        &mut t_cur,
                        &mut t_delta,
                        out,
                        acc_idx,
                    );
                    self.emit_ops(
                        p,
                        else_ops,
                        shift,
                        true,
                        all_ones,
                        &mut e_cur,
                        &mut e_delta,
                        out,
                        acc_idx,
                    );
                    if then_ops.len() == 1
                        && matches!(then_ops[0], BodyOp::Reduce { .. })
                        && else_ops.is_empty()
                    {
                        if let (Some(acc), Some(delta)) = (p.acc, t_delta) {
                            let aname = acc_vec_name(acc, acc_idx);
                            // В неактивных ланках прибавляем -0.0 (аддитивную
                            // единицу, сохраняющую знак нуля), а не +0.0 из
                            // `and(delta, mask)`: иначе пропущенное ветвью
                            // прибавление меняло бы -0.0 аккумулятора на +0.0.
                            let negzero = self.hoist_bcast(float_neg_zero(*span, elem.scalar));
                            let masked = call(
                                &format!("avx.blendv_{}", elem.suffix),
                                vec![negzero, delta, mask],
                                *span,
                            );
                            out.push(Stmt::Set {
                                name: aname.clone(),
                                value: call(
                                    &format!("avx.add_{}", elem.suffix),
                                    vec![ident(&aname, *span), masked],
                                    *span,
                                ),
                                span: *span,
                            });
                        }
                        continue;
                    }
                    let mut names: Vec<&String> = t_cur.keys().chain(e_cur.keys()).collect();
                    names.sort();
                    names.dedup();
                    for name in names {
                        let fallback = || ident(&format!("__vec_{name}"), *span);
                        let a = t_cur.get(name).cloned().unwrap_or_else(fallback);
                        let b = e_cur.get(name).cloned().unwrap_or_else(fallback);
                        let blend = call(
                            &format!("avx.blendv_{}", elem.suffix),
                            vec![b, a, mask.clone()],
                            *span,
                        );
                        if in_branch {
                            cur.insert(name.clone(), blend);
                        } else {
                            out.push(Stmt::Set {
                                name: format!("__vec_{name}"),
                                value: blend,
                                span: *span,
                            });
                        }
                    }
                }
            }
        }
    }

    /// Векторное float-выражение. Смещения загрузок пересчитываются от той
    /// же индукционной переменной `ind` плюс `shift` (для K аккумуляторов).
    fn vec_value(
        &mut self,
        p: &LoopParser<'_>,
        e: &Expr,
        cur: &BTreeMap<String, Expr>,
        shift: i64,
        _span: Span,
    ) -> Expr {
        let elem = &p.elem;
        match e {
            Expr::Ident { name, span } if cur.contains_key(name) => cur[name].clone(),
            Expr::Ident { name, span } if p.temps.contains(name) => {
                ident(&format!("__vec_{name}"), *span)
            }
            Expr::Call { op, args, span } => {
                if let Some(vop) = vec_arith_op(op) {
                    return call(
                        &format!("{vop}_{}", elem.suffix),
                        vec![
                            self.vec_value(p, &args[0], cur, shift, *span),
                            self.vec_value(p, &args[1], cur, shift, *span),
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
                    let (coef, res) = affine(&args[1], p.ind, &p.aff, p.scope).unwrap_or((0, None));
                    if coef == 0 {
                        // Инвариантная загрузка: broadcast на месте использования
                        // внутри векторного тела. Выносить её до цикла нельзя:
                        // цикл может не выполнить ни одной векторной итерации
                        // (INIT >= N, N < step), и тогда скалярный код не читал
                        // бы этот адрес вовсе (возможен SIGSEGV на границе).
                        return call(elem.bcast, vec![e.clone()], *span);
                    }
                    let off = vec_offset(&self.emit_ind, coef, res, elem, shift, *span);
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

    /// Векторная маска all-ones/0 из скалярного float-условия.
    fn vec_mask(
        &mut self,
        p: &LoopParser<'_>,
        e: &Expr,
        cur: &BTreeMap<String, Expr>,
        shift: i64,
        all_ones: &Expr,
    ) -> Expr {
        let Expr::Call { op, args, span } = e else {
            unreachable!()
        };
        if let Some(pred) = float_cmp_pred(op) {
            let a = self.vec_value(p, &args[0], cur, shift, *span);
            let b = self.vec_value(p, &args[1], cur, shift, *span);
            return call(
                &format!("avx.cmp_{pred}_{}", p.elem.suffix),
                vec![a, b],
                *span,
            );
        }
        if op == "i64.and" || op == "i64.or" {
            let a = self.vec_mask(p, &args[0], cur, shift, all_ones);
            let b = self.vec_mask(p, &args[1], cur, shift, all_ones);
            let vop = if op == "i64.and" { "and" } else { "or" };
            return call(&format!("avx.{vop}_{}", p.elem.suffix), vec![a, b], *span);
        }
        // i64.eq c 0 / i64.eq 0 c — инверсия маски через xor с all-ones.
        let inner = if matches!(&args[1], Expr::Int { value: 0, .. }) {
            &args[0]
        } else {
            &args[1]
        };
        let m = self.vec_mask(p, inner, cur, shift, all_ones);
        call(
            &format!("avx.xor_{}", p.elem.suffix),
            vec![m, all_ones.clone()],
            *span,
        )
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
}

/// Аффинное выражение: коэффициент при `ind` и инвариантный остаток.
fn affine(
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
                let (ca, ra) = affine(&args[0], ind, aff, scope)?;
                let (cb, rb) = affine(&args[1], ind, aff, scope)?;
                let c = if op == "i64.add" {
                    ca.checked_add(cb)?
                } else {
                    ca.checked_sub(cb)?
                };
                Some((c, combine_res(ra, rb, op == "i64.add", *span)))
            }
            "i64.mul" if args.len() == 2 => {
                let (ca, ra) = affine(&args[0], ind, aff, scope)?;
                let (cb, rb) = affine(&args[1], ind, aff, scope)?;
                if ca != 0 && cb != 0 {
                    return None; // i²
                }
                if ca == 0 && cb == 0 {
                    // Произведение инвариантных остатков обязано остаться
                    // умножением (а не сложением): иначе `(i64.mul 2^32 2^32)`
                    // в адресе считалось бы как 2*2^32 и адрес уезжал.
                    let res = match (ra, rb) {
                        (Some(x), Some(y)) => Some(call("i64.mul", vec![x, y], *span)),
                        _ => None,
                    };
                    return Some((0, res));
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
                let (ca, ra) = affine(&args[0], ind, aff, scope)?;
                let scale = 1_i64.checked_shl(k as u32)?;
                Some((ca.checked_mul(scale)?, ra.map(|x| mul_by(&x, scale, *span))))
            }
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum BranchPos {
    Top,
    Branch { depth: usize },
}

/// Описание обращения к памяти для алиас-проверки (с точной позицией
/// операции загрузки/записи).
#[derive(Clone)]
struct Access {
    base: String,
    coef: i64,
    res: Option<Expr>,
    span: Span,
}

/// Парсер и валидатор тела одного цикла: собирает `BodyOp`, таблицу
/// аффинных смещений, load/store для алиас-проверки и имя аккумулятора.
struct LoopParser<'a> {
    elem: &'a Elem,
    ind: &'a str,
    scope: &'a BTreeMap<String, Ty>,
    acc: Option<&'a str>,
    temps: BTreeSet<String>,
    aff: BTreeMap<String, (i64, Option<Expr>)>,
    loads: Vec<Access>,
    store_offsets: BTreeMap<String, Access>,
    found_reduce: Option<String>,
}

impl<'a> LoopParser<'a> {
    fn new(
        elem: &'a Elem,
        ind: &'a str,
        scope: &'a BTreeMap<String, Ty>,
        acc: Option<&'a str>,
    ) -> Self {
        Self {
            elem,
            ind,
            scope,
            acc,
            temps: BTreeSet::new(),
            aff: BTreeMap::new(),
            loads: Vec::new(),
            store_offsets: BTreeMap::new(),
            found_reduce: None,
        }
    }

    fn parse_ops(&mut self, stmts: &[Stmt], pos: BranchPos) -> Result<Vec<BodyOp>, Reject> {
        let mut out = Vec::with_capacity(stmts.len());
        let mut modified: BTreeSet<String> = BTreeSet::new();
        for s in stmts {
            match s {
                Stmt::Let {
                    name,
                    ty,
                    value,
                    span,
                } if *ty == self.elem.scalar => {
                    if Some(name.as_str()) == self.acc {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(value)?;
                    self.temps.insert(name.clone());
                    if pos != BranchPos::Top && !modified.insert(name.clone()) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    out.push(BodyOp::LetTemp {
                        name: name.clone(),
                        value: value.clone(),
                        span: *span,
                    });
                }
                Stmt::Let {
                    name,
                    ty: Ty::I64,
                    value,
                    ..
                } if pos == BranchPos::Top => {
                    let Some(a) = self.affine(value, &self.aff) else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    };
                    self.aff.insert(name.clone(), a);
                }
                Stmt::Set { name, value, span } if self.temps.contains(name) => {
                    if pos != BranchPos::Top && !modified.insert(name.clone()) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(value)?;
                    out.push(BodyOp::SetTemp {
                        name: name.clone(),
                        value: value.clone(),
                        span: *span,
                    });
                }
                Stmt::Set { name, value, span } if Some(name.as_str()) == self.acc => {
                    if self.found_reduce.is_some()
                        || matches!(pos, BranchPos::Branch { depth } if depth > 1)
                    {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    let Expr::Call { op, args, .. } = value else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    };
                    let prefix = if self.elem.scalar == Ty::F64 {
                        "f64.add"
                    } else {
                        "f32.add"
                    };
                    if *op != prefix || args.len() != 2 {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    }
                    if !matches!(&args[0], Expr::Ident { name: n, .. } if n == name)
                        || expr_mentions(&args[1], name)
                    {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(&args[1])?;
                    self.found_reduce = Some(name.clone());
                    out.push(BodyOp::Reduce {
                        acc: name.clone(),
                        value: args[1].clone(),
                        span: *span,
                    });
                }
                Stmt::Set { name, value, .. }
                    if pos == BranchPos::Top && self.aff.contains_key(name) =>
                {
                    let Some(a) = self.affine(value, &self.aff) else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    };
                    self.aff.insert(name.clone(), a);
                }
                Stmt::Expr(Expr::Call { op, args, span })
                    if pos == BranchPos::Top
                        && op.starts_with("store.")
                        && elem_for_mem_op(op).map(|x| x.scalar) == Some(self.elem.scalar) =>
                {
                    if args.len() != 3 {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    let base = match &args[0] {
                        Expr::Ident { name, .. } if self.scope.get(name) == Some(&Ty::Ptr) => {
                            name.clone()
                        }
                        _ => {
                            return Err(Reject::new(
                                OptimizationReason::UnsupportedExpression,
                                args[0].span(),
                            ));
                        }
                    };
                    let Some((coef, res)) = self.affine(&args[1], &self.aff) else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            args[1].span(),
                        ));
                    };
                    if coef != self.elem.size || self.store_offsets.contains_key(&base) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(&args[2])?;
                    self.store_offsets.insert(
                        base.clone(),
                        Access {
                            base,
                            coef,
                            res: res.clone(),
                            span: *span,
                        },
                    );
                    out.push(BodyOp::Store {
                        base: args[0].clone(),
                        res,
                        value: args[2].clone(),
                        span: *span,
                    });
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                    span,
                } => {
                    self.validate_mask(cond)?;
                    let depth = match pos {
                        BranchPos::Top => 1,
                        BranchPos::Branch { depth } => depth + 1,
                    };
                    let next = BranchPos::Branch { depth };
                    let t_len = then_body.len();
                    let e_len = else_body.as_ref().map_or(0, |b| b.len());
                    let then_ops = self.parse_ops(then_body, next)?;
                    let else_ops = match else_body {
                        Some(b) => self.parse_ops(b, next)?,
                        None => Vec::new(),
                    };
                    let then_reduces = then_ops
                        .iter()
                        .filter(|o| matches!(o, BodyOp::Reduce { .. }))
                        .count();
                    if let Some(op) = else_ops.iter().find(|o| matches!(o, BodyOp::Reduce { .. })) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            op.span(),
                        ));
                    }
                    if then_reduces > 1 {
                        let op = then_ops
                            .iter()
                            .filter(|o| matches!(o, BodyOp::Reduce { .. }))
                            .nth(1)
                            .map(BodyOp::span)
                            .unwrap_or(*span);
                        return Err(Reject::new(OptimizationReason::UnsupportedExpression, op));
                    }
                    // Условная редукция реализована только для ровно одного
                    // `Reduce` в then-ветви верхнего уровня `if` (маскированное
                    // прибавление через `avx.and`). Любые дополнительные
                    // операции в ветви дали бы молча потерянное обновление
                    // аккумулятора в векторизованном коде — отказ.
                    if then_reduces == 1
                        && (t_len != 1
                            || e_len != 0
                            || depth != 1
                            || !matches!(then_ops[0], BodyOp::Reduce { .. }))
                    {
                        let sp = if t_len != 1 {
                            then_body.get(1).map(Stmt::span).unwrap_or(*span)
                        } else if e_len != 0 {
                            else_body
                                .as_deref()
                                .and_then(|b| b.first())
                                .map(Stmt::span)
                                .unwrap_or(*span)
                        } else if depth != 1 {
                            *span
                        } else {
                            then_ops.first().map(BodyOp::span).unwrap_or(*span)
                        };
                        return Err(Reject::new(OptimizationReason::UnsupportedExpression, sp));
                    }
                    out.push(BodyOp::IfMask {
                        cond: cond.clone(),
                        then_ops,
                        else_ops,
                        span: *span,
                    });
                }
                _ => {
                    return Err(Reject::new(
                        OptimizationReason::UnsupportedExpression,
                        s.span(),
                    ));
                }
            }
        }
        Ok(out)
    }

    fn validate_value(&mut self, e: &Expr) -> Result<(), Reject> {
        let scalar = self.elem.scalar;
        match e {
            Expr::Float { .. } => {
                if scalar == Ty::F64 {
                    Ok(())
                } else {
                    Err(expr_fail(e, scalar))
                }
            }
            Expr::Ident { name, .. } => {
                if Some(name.as_str()) != self.acc
                    && (self.temps.contains(name) || self.scope.get(name) == Some(&scalar))
                {
                    Ok(())
                } else {
                    Err(expr_fail(e, scalar))
                }
            }
            Expr::Call { op, args, span } => {
                if vec_arith_op(op).is_some() {
                    if args.len() != 2 {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(&args[0])?;
                    self.validate_value(&args[1])?;
                    return Ok(());
                }
                if conv_result_ty(op) == Some(scalar) {
                    if args.len() != 1 || !conv_arg_ok(op, &args[0], self.scope, self.ind) {
                        return Err(expr_fail(e, scalar));
                    }
                    return Ok(());
                }
                if op.starts_with("load.")
                    && elem_for_mem_op(op).map(|x| x.scalar) == Some(scalar)
                    && args.len() == 2
                {
                    let base = match &args[0] {
                        Expr::Ident { name, .. } if self.scope.get(name) == Some(&Ty::Ptr) => {
                            name.clone()
                        }
                        _ => {
                            return Err(Reject::new(
                                OptimizationReason::UnsupportedExpression,
                                args[0].span(),
                            ));
                        }
                    };
                    let Some((coef, res)) = self.affine(&args[1], &self.aff) else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            args[1].span(),
                        ));
                    };
                    let off_ok = match coef {
                        0 => res.is_some(),
                        c if c == self.elem.size => true,
                        _ => false,
                    };
                    if !off_ok {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.loads.push(Access {
                        base,
                        coef,
                        res,
                        span: *span,
                    });
                    return Ok(());
                }
                Err(expr_fail(e, scalar))
            }
            _ => Err(expr_fail(e, scalar)),
        }
    }

    fn validate_mask(&mut self, e: &Expr) -> Result<(), Reject> {
        let Expr::Call { op, args, span } = e else {
            return Err(Reject::new(
                OptimizationReason::UnsupportedExpression,
                e.span(),
            ));
        };
        if float_cmp_pred(op).is_some() {
            if args.len() != 2 {
                return Err(Reject::new(
                    OptimizationReason::UnsupportedExpression,
                    *span,
                ));
            }
            let ty_ok = (op.starts_with("f64.") && self.elem.scalar == Ty::F64)
                || (op.starts_with("f32.") && self.elem.scalar == Ty::F32);
            if !ty_ok {
                return Err(Reject::new(
                    OptimizationReason::UnsupportedExpression,
                    *span,
                ));
            }
            self.validate_value(&args[0])?;
            self.validate_value(&args[1])?;
            return Ok(());
        }
        if (op == "i64.and" || op == "i64.or") && args.len() == 2 {
            self.validate_mask(&args[0])?;
            self.validate_mask(&args[1])?;
            return Ok(());
        }
        if op == "i64.eq" && args.len() == 2 {
            if matches!(&args[1], Expr::Int { value: 0, .. }) {
                return self.validate_mask(&args[0]);
            }
            if matches!(&args[0], Expr::Int { value: 0, .. }) {
                return self.validate_mask(&args[1]);
            }
        }
        Err(Reject::new(
            OptimizationReason::UnsupportedExpression,
            *span,
        ))
    }

    fn affine(
        &self,
        e: &Expr,
        aff: &BTreeMap<String, (i64, Option<Expr>)>,
    ) -> Option<(i64, Option<Expr>)> {
        affine(e, self.ind, aff, self.scope)
    }
}

/// Отказ валидации значения: если внутри есть известная операция языка,
/// которую векторизатор ещё не реализует (пока только float -> i64), это
/// `not_implemented_float_to_int` с точной позицией конверсии; иначе
/// `unsupported_expression` с позицией выражения.
fn expr_fail(e: &Expr, scalar: Ty) -> Reject {
    if let Some(span) = float_to_int_span(e, scalar) {
        Reject::new(OptimizationReason::NotImplementedFloatToInt, span)
    } else {
        Reject::new(OptimizationReason::UnsupportedExpression, e.span())
    }
}

fn float_to_int_span(e: &Expr, scalar: Ty) -> Option<Span> {
    let want = match scalar {
        Ty::F64 => "f64.to_i64",
        Ty::F32 => "f32.to_i64",
        _ => return None,
    };
    fn scan(e: &Expr, want: &str) -> Option<Span> {
        match e {
            Expr::Call { op, args, span } => {
                if op == want {
                    return Some(*span);
                }
                args.iter().find_map(|a| scan(a, want))
            }
            _ => None,
        }
    }
    scan(e, want)
}

fn float_reduction_span(body: &[Stmt], scope: &BTreeMap<String, Ty>) -> Option<Span> {
    for stmt in body {
        match stmt {
            Stmt::Set { name, value, span } => {
                let Some(ty) = scope.get(name) else {
                    continue;
                };
                let expected = match ty {
                    Ty::F64 => "f64.add",
                    Ty::F32 => "f32.add",
                    _ => continue,
                };
                if matches!(
                    value,
                    Expr::Call { op, args, .. }
                        if op == expected
                            && args.len() == 2
                            && matches!(&args[0], Expr::Ident { name: acc, .. } if acc == name)
                ) {
                    return Some(*span);
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                if let Some(span) = float_reduction_span(then_body, scope).or_else(|| {
                    else_body
                        .as_deref()
                        .and_then(|body| float_reduction_span(body, scope))
                }) {
                    return Some(span);
                }
            }
            _ => {}
        }
    }
    None
}

fn has_float_reduction(body: &[Stmt], scope: &BTreeMap<String, Ty>) -> bool {
    float_reduction_span(body, scope).is_some()
}

/// Первая условная запись (в then/else любого `if` или вложенном `while`)
/// с точной позицией `store.*`.
fn has_conditional_store(body: &[Stmt]) -> Option<Span> {
    fn scan(body: &[Stmt], conditional: bool) -> Option<Span> {
        for stmt in body {
            let hit = match stmt {
                Stmt::Expr(Expr::Call { op, span, .. })
                    if conditional && op.starts_with("store.") =>
                {
                    Some(*span)
                }
                Stmt::If {
                    then_body,
                    else_body,
                    ..
                } => scan(then_body, true)
                    .or_else(|| else_body.as_deref().and_then(|body| scan(body, true))),
                Stmt::While { body, .. } => scan(body, true),
                _ => None,
            };
            if hit.is_some() {
                return hit;
            }
        }
        None
    }
    scan(body, false)
}

fn first_load_span(e: &Expr) -> Option<Span> {
    match e {
        Expr::Call { op, args, span } => {
            if op.starts_with("load.") {
                Some(*span)
            } else {
                args.iter().find_map(first_load_span)
            }
        }
        _ => None,
    }
}

/// Загрузка памяти в условно исполняемой ветви (then/else любого `if`
/// или условие вложенного `if`). Векторная маска исполняет ветвь для всех
/// ланок, поэтому такую загрузку нельзя спекулировать; условие верхнего
/// уровня `if` исполняется скаляром на каждой итерации и безопасно.
/// Возвращает точную позицию первой такой загрузки.
fn has_conditional_load(body: &[Stmt]) -> Option<Span> {
    fn scan(body: &[Stmt], conditional: bool) -> Option<Span> {
        for stmt in body {
            let hit = match stmt {
                Stmt::Let { value, .. } | Stmt::Set { value, .. } => {
                    if conditional {
                        first_load_span(value)
                    } else {
                        None
                    }
                }
                Stmt::Expr(e) => {
                    if conditional {
                        first_load_span(e)
                    } else {
                        None
                    }
                }
                Stmt::Ret { value, .. } => {
                    if conditional {
                        value.as_ref().and_then(first_load_span)
                    } else {
                        None
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                    ..
                } => if conditional {
                    first_load_span(cond)
                } else {
                    None
                }
                .or_else(|| scan(then_body, true))
                .or_else(|| else_body.as_deref().and_then(|b| scan(b, true))),
                Stmt::While { cond, body, .. } => {
                    if conditional {
                        first_load_span(cond).or_else(|| scan(body, true))
                    } else {
                        None
                    }
                }
            };
            if hit.is_some() {
                return hit;
            }
        }
        None
    }
    scan(body, false)
}

/// Внешние float-переменные, которым присваивают в теле цикла, вместе с
/// позицией первого `set` (для точного span отказа).
fn find_acc_sets(
    body: &[Stmt],
    scope: &BTreeMap<String, Ty>,
    elem: &Elem,
    ind: &str,
) -> Vec<(String, Span)> {
    fn push(out: &mut Vec<(String, Span)>, name: &str, span: Span) {
        if !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), span));
        }
    }
    let mut out = Vec::new();
    for s in body {
        match s {
            Stmt::Set { name, span, .. }
                if name != ind && scope.get(name) == Some(&elem.scalar) =>
            {
                push(&mut out, name, *span);
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                for (n, sp) in find_acc_sets(then_body, scope, elem, ind) {
                    push(&mut out, &n, sp);
                }
                if let Some(eb) = else_body {
                    for (n, sp) in find_acc_sets(eb, scope, elem, ind) {
                        push(&mut out, &n, sp);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn first_int_mem_span(e: &Expr) -> Option<Span> {
    match e {
        Expr::Call { op, args, span } => {
            if matches!(op.as_str(), "load.i64" | "store.i64") {
                Some(*span)
            } else {
                args.iter().find_map(first_int_mem_span)
            }
        }
        _ => None,
    }
}

fn first_int_mem_stmt_span(body: &[Stmt]) -> Option<Span> {
    for s in body {
        let hit = match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => first_int_mem_span(value),
            Stmt::Expr(e) => first_int_mem_span(e),
            Stmt::Ret { value, .. } => value.as_ref().and_then(first_int_mem_span),
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => first_int_mem_span(cond)
                .or_else(|| first_int_mem_stmt_span(then_body))
                .or_else(|| else_body.as_deref().and_then(first_int_mem_stmt_span)),
            Stmt::While { cond, body, .. } => {
                first_int_mem_span(cond).or_else(|| first_int_mem_stmt_span(body))
            }
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

/// Узнаваемый целочисленный элемент-wise цикл по массивам (`load.i64`/
/// `store.i64`): векторизация i64 ещё не реализована (этап 43, пункт 4).
/// Возвращает позицию первой операции доступа к памяти — для отказа
/// `not_implemented_integer_elementwise`.
fn detect_int_elementwise_span(
    ind: &str,
    init: &Expr,
    cond: &Expr,
    body: &[Stmt],
    scope: &BTreeMap<String, Ty>,
) -> Option<Span> {
    let Expr::Call {
        op: c_op,
        args: c_args,
        ..
    } = cond
    else {
        return None;
    };
    if c_op != "i64.lt" || c_args.len() != 2 {
        return None;
    }
    let n_expr = match &c_args[0] {
        Expr::Ident { name, .. } if name == ind => &c_args[1],
        _ => return None,
    };
    if !is_i64_expr(n_expr, scope, ind) || !is_i64_expr(init, scope, ind) {
        return None;
    }
    let Stmt::Set { name, value, .. } = body.last()? else {
        return None;
    };
    if name != ind {
        return None;
    }
    let Expr::Call {
        op: i_op,
        args: i_args,
        ..
    } = value
    else {
        return None;
    };
    let inc_ok = i_op == "i64.add"
        && i_args.len() == 2
        && match (&i_args[0], &i_args[1]) {
            (Expr::Ident { name, .. }, Expr::Int { value: 1, .. })
            | (Expr::Int { value: 1, .. }, Expr::Ident { name, .. }) => name == ind,
            _ => false,
        };
    if !inc_ok {
        return None;
    }
    first_int_mem_stmt_span(body)
}

fn ops_have_if(ops: &[BodyOp]) -> bool {
    ops.iter().any(|o| matches!(o, BodyOp::IfMask { .. }))
}

fn acc_vec_name(acc: &str, idx: i64) -> String {
    if REDUCE_ACCS == 1 {
        format!("__vec_acc_{acc}")
    } else {
        format!("__vec_acc_{acc}_{idx}")
    }
}

/// Сбалансированное дерево сложений аккумуляторов одним выражением (без
/// промежуточных `let`, которые удерживали бы YMM-регистры в pinned).
fn tree_sum(names: &[String], sfx: &str, span: Span) -> Expr {
    if names.len() == 1 {
        return ident(&names[0], span);
    }
    let mid = names.len() / 2;
    call(
        &format!("avx.add_{sfx}"),
        vec![
            tree_sum(&names[..mid], sfx, span),
            tree_sum(&names[mid..], sfx, span),
        ],
        span,
    )
}

/// Скалярный `-0.0` нужного типа: литерал для f64 и `f64.to_f32 -0.0` для
/// f32 (низкие 32 бита f64-литерала `-0.0` — нули, поэтому прямой Float в
/// `avx.broadcast_ss` дал бы +0.0).
fn float_neg_zero(span: Span, scalar: Ty) -> Expr {
    let lit = Expr::Float { value: -0.0, span };
    match scalar {
        Ty::F64 => lit,
        Ty::F32 => call("f64.to_f32", vec![lit], span),
        _ => unreachable!(),
    }
}

fn pointer_origins(f: &FnDef) -> BTreeMap<String, PtrOrigin> {
    let mut lets = BTreeMap::new();
    let mut assigned = BTreeSet::new();
    collect_pointer_facts(&f.body, &mut lets, &mut assigned);
    let mut names: BTreeSet<String> = f
        .params
        .iter()
        .filter(|p| p.ty == Ty::Ptr)
        .map(|p| p.name.clone())
        .collect();
    names.extend(
        lets.iter()
            .filter(|(_, (ty, _))| *ty == Ty::Ptr)
            .map(|(name, _)| name.clone()),
    );
    names
        .into_iter()
        .map(|name| {
            let origin = resolve_ptr(&name, &lets, &assigned, &mut BTreeSet::new());
            (name, origin)
        })
        .collect()
}

fn collect_pointer_facts<'a>(
    body: &'a [Stmt],
    lets: &mut BTreeMap<String, (Ty, &'a Expr)>,
    assigned: &mut BTreeSet<String>,
) {
    for s in body {
        match s {
            Stmt::Let {
                name, ty, value, ..
            } => {
                lets.insert(name.clone(), (*ty, value));
            }
            Stmt::Set { name, .. } => {
                assigned.insert(name.clone());
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_pointer_facts(then_body, lets, assigned);
                if let Some(body) = else_body {
                    collect_pointer_facts(body, lets, assigned);
                }
            }
            Stmt::While { body, .. } => collect_pointer_facts(body, lets, assigned),
            Stmt::Ret { .. } | Stmt::Expr(_) => {}
        }
    }
}

fn resolve_ptr(
    name: &str,
    lets: &BTreeMap<String, (Ty, &Expr)>,
    assigned: &BTreeSet<String>,
    visiting: &mut BTreeSet<String>,
) -> PtrOrigin {
    if assigned.contains(name) || !visiting.insert(name.to_string()) {
        return PtrOrigin::Unknown;
    }
    let origin = match lets.get(name) {
        Some((Ty::Ptr, value)) => resolve_ptr_expr(value, lets, assigned, visiting),
        _ => PtrOrigin::Unknown,
    };
    visiting.remove(name);
    origin
}

fn resolve_ptr_expr(
    e: &Expr,
    lets: &BTreeMap<String, (Ty, &Expr)>,
    assigned: &BTreeSet<String>,
    visiting: &mut BTreeSet<String>,
) -> PtrOrigin {
    match e {
        Expr::Ident { name, .. } => resolve_ptr(name, lets, assigned, visiting),
        Expr::Call { op, args, span } if op == "alloc_aligned" && args.len() == 2 => {
            PtrOrigin::Alloc {
                id: *span,
                size: int_const(&args[0]),
                offset: Some(0),
            }
        }
        Expr::Call { op, args, .. } if op == "ptr.add" && args.len() == 2 => {
            let delta = int_const(&args[1]);
            match (resolve_ptr_expr(&args[0], lets, assigned, visiting), delta) {
                (PtrOrigin::Alloc { id, size, offset }, Some(delta)) => PtrOrigin::Alloc {
                    id,
                    size,
                    offset: offset.and_then(|offset| offset.checked_add(delta)),
                },
                _ => PtrOrigin::Unknown,
            }
        }
        _ => PtrOrigin::Unknown,
    }
}

fn access_range(
    base: i64,
    coef: i64,
    res: Option<&Expr>,
    init: &Expr,
    n: &Expr,
    size: i64,
    elem_size: i64,
) -> Option<(i128, i128)> {
    let init = int_const(init)? as i128;
    let n = int_const(n)? as i128;
    let res = match res {
        Some(e) => int_const(e)? as i128,
        None => 0,
    };
    let first = base as i128 + init * coef as i128 + res;
    let last = base as i128 + (n - 1) * coef as i128 + res;
    let start = first.min(last);
    let end = first.max(last) + elem_size as i128;
    (start >= 0 && end <= size as i128).then_some((start, end))
}

fn expr_mentions(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Ident { name: n, .. } => n == name,
        Expr::Call { args, .. } => args.iter().any(|a| expr_mentions(a, name)),
        Expr::Int { .. } | Expr::Float { .. } | Expr::Str { .. } => false,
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
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => scan(cond)
                .or_else(|| first_mem_op(then_body))
                .or_else(|| else_body.as_deref().and_then(first_mem_op)),
            Stmt::While { cond, body, .. } => scan(cond).or_else(|| first_mem_op(body)),
            Stmt::Ret { value, .. } => value.as_ref().and_then(scan),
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

/// Векторное смещение: `ind * size + остаток + shift` (для k-го аккумулятора).
fn vec_offset(
    ind: &str,
    _coef: i64,
    res: Option<Expr>,
    elem: &Elem,
    shift: i64,
    span: Span,
) -> Expr {
    let base = call(
        "i64.mul",
        vec![ident(ind, span), int_lit(elem.size, span)],
        span,
    );
    let total = match (res, shift) {
        (None, 0) => base,
        (Some(r), 0) => call("i64.add", vec![base, r], span),
        (None, s) => call("i64.add", vec![base, int_lit(s, span)], span),
        (Some(r), s) => call(
            "i64.add",
            vec![base, call("i64.add", vec![r, int_lit(s, span)], span)],
            span,
        ),
    };
    total
}
