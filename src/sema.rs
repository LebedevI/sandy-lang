//! Семантический анализатор и проверка типов.
//!
//! Задача модуля — жёстко пресекать всё, что не имеет смысла или не влезает
//! в набор инструкций Sandy Bridge: неизвестные операции, неверные типы,
//! обращения к необъявленным переменным, функции без `ret` и т.п.
//!
//! Таблица `builtin_sig` — единственный источник истины о допустимых
//! операциях. Всё, чего в ней нет (AVX2, FMA, BMI, AVX-512, ...), отвергается
//! с диагностикой, объясняющей причину.

use std::collections::{HashMap, HashSet};

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};

#[derive(Clone, Debug)]
pub struct SemaError {
    pub msg: String,
    pub span: Span,
}

impl std::fmt::Display for SemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (позиция {})", self.msg, self.span)
    }
}

/// Сигнатура встроенной операции.
pub struct Sig {
    pub params: &'static [Ty],
    pub ret: Ty,
}

const I64_I64_I64: &[Ty] = &[Ty::I64, Ty::I64];

pub fn builtin_sig(op: &str) -> Option<Sig> {
    let sig = match op {
        // --- целочисленная арифметика (Этап 1) ---
        "i64.add" | "i64.sub" | "i64.mul" => Sig { params: I64_I64_I64, ret: Ty::I64 },
        // --- сравнения (Этап 2): результат 0/1 в i64 ---
        "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge" => {
            Sig { params: I64_I64_I64, ret: Ty::I64 }
        }
        // --- память (Этап 2) ---
        "load.i64" => Sig { params: &[Ty::Ptr, Ty::I64], ret: Ty::I64 },
        "store.i64" => Sig { params: &[Ty::Ptr, Ty::I64, Ty::I64], ret: Ty::Void },
        "alloc_aligned" => Sig { params: &[Ty::I64, Ty::I64], ret: Ty::Ptr },
        // --- системные вызовы ---
        "sys.exit" => Sig { params: &[Ty::I64], ret: Ty::Never },
        _ => return None,
    };
    Some(sig)
}

fn hint_unsupported(op: &str) -> &'static str {
    let lower = op.to_ascii_lowercase();
    if lower.contains("avx2") || lower.contains("epi32") || lower.contains("epi64") {
        "AVX2 и 256-битные целочисленные операции на Sandy Bridge недопустимы"
    } else if lower.contains("fma") {
        "FMA3/FMA4 на Sandy Bridge не поддерживается"
    } else if lower.starts_with("bmi")
        || lower.contains("tzcnt")
        || lower.contains("lzcnt")
        || lower.contains("pdep")
        || lower.contains("pext")
        || lower.contains("shlx")
        || lower.contains("shrx")
    {
        "BMI1/BMI2 на Sandy Bridge не поддерживается"
    } else if lower.contains("avx512") || lower.contains("zmm") {
        "AVX-512 на Sandy Bridge не поддерживается"
    } else {
        ""
    }
}

pub fn check(prog: &Program) -> Result<(), Vec<SemaError>> {
    let mut errs = Vec::new();

    let mut seen: HashSet<&str> = HashSet::new();
    for f in &prog.fns {
        if !seen.insert(f.name.as_str()) {
            errs.push(SemaError {
                msg: format!("функция `{}` объявлена повторно", f.name),
                span: f.span,
            });
        }
    }
    if !seen.contains("_start") {
        errs.push(SemaError {
            msg: "нет точки входа: требуется функция `(fn _start () void ...)`".into(),
            span: Span::new(0, 0),
        });
    }

    for f in &prog.fns {
        check_fn(f, &mut errs);
    }

    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

struct FnCtx<'a> {
    fname: &'a str,
    ret: Ty,
    /// Стек областей видимости: параметры + каждый блок.
    scopes: Vec<HashMap<String, Ty>>,
    /// Все имена в функции: затенение запрещено, чтобы слоты в кадре
    /// однозначно соответствовали именам.
    names: HashSet<String>,
    errs: Vec<SemaError>,
}

impl<'a> FnCtx<'a> {
    fn error(&mut self, msg: impl Into<String>, span: Span) {
        self.errs.push(SemaError { msg: msg.into(), span });
    }

    fn lookup(&mut self, name: &str, span: Span) -> Option<Ty> {
        for scope in self.scopes.iter().rev() {
            if let Some(t) = scope.get(name) {
                return Some(*t);
            }
        }
        self.error(format!("переменная `{name}` не объявлена"), span);
        None
    }

    fn declare(&mut self, name: &str, ty: Ty, span: Span) {
        if !self.names.insert(name.to_string()) {
            self.error(format!("переменная `{name}` уже объявлена в этой функции"), span);
            return;
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), ty);
        }
    }

    fn expr_ty(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Int { .. } => Ty::I64,
            Expr::Float { span, .. } => {
                self.error("вещественные литералы появятся на Этапе 3; используйте целые", *span);
                Ty::F64
            }
            Expr::Ident { name, span } => self.lookup(name, *span).unwrap_or(Ty::Never),
            Expr::Call { op, args, span } => self.call_ty(op, args, *span),
        }
    }

    fn call_ty(&mut self, op: &str, args: &[Expr], span: Span) -> Ty {
        let Some(sig) = builtin_sig(op) else {
            let hint = hint_unsupported(op);
            let msg = if hint.is_empty() {
                format!("неизвестная операция `{op}`")
            } else {
                format!("операция `{op}` запрещена: {hint}")
            };
            self.error(msg, span);
            return Ty::Never;
        };

        if args.len() != sig.params.len() {
            self.error(
                format!("операция `{op}` ожидает {} арг., получено {}", sig.params.len(), args.len()),
                span,
            );
            return sig.ret;
        }

        for (i, (arg, want)) in args.iter().zip(sig.params.iter()).enumerate() {
            let got = self.expr_ty(arg);
            if got == Ty::Never {
                continue; // ошибка уже зафиксирована
            }
            let ok = got == *want
                || (*want == Ty::U64 || *want == Ty::Ptr)
                    && matches!(arg, Expr::Int { value, .. } if *value >= 0);
            if !ok {
                self.error(
                    format!("аргумент {} операции `{op}`: ожидался тип `{want}`, получен `{got}`", i + 1),
                    arg.span(),
                );
            }
        }

        // alloc_aligned требует константных размера и выравнивания.
        if op == "alloc_aligned" {
            for (i, arg) in args.iter().enumerate() {
                match arg {
                    Expr::Int { value, .. } if *value > 0 => {}
                    Expr::Int { value, span } => {
                        self.error(format!("аргумент {} `alloc_aligned` должен быть > 0, получено {value}", i + 1), *span);
                    }
                    other => {
                        self.error("`alloc_aligned` принимает только целые константы", other.span());
                    }
                }
            }
            if let (Expr::Int { value: size, .. }, Expr::Int { value: align, .. }) = (&args[0], &args[1]) {
                if align & (align - 1) != 0 {
                    self.error(format!("выравнивание {align} должно быть степенью двойки"), span);
                }
                if size < align {
                    self.error(format!("размер буфера {size} меньше выравнивания {align}"), span);
                }
            }
        }

        sig.ret
    }

    /// Проверяет блок операторов в новой области видимости.
    /// Возвращает true, если выполнение после блока не продолжается.
    fn check_block(&mut self, body: &[Stmt]) -> bool {
        self.scopes.push(HashMap::new());
        let mut diverged_at: Option<Span> = None;

        for s in body {
            if let Some(prev) = diverged_at {
                self.error(
                    format!("недостижимый код: после позиции {prev} выполнение уже завершено"),
                    s.span(),
                );
            } else if self.check_stmt(s) {
                diverged_at = Some(s.span());
            }
        }

        self.scopes.pop();
        diverged_at.is_some()
    }

    /// Возвращает true, если после этого оператора управление не продолжается.
    fn check_stmt(&mut self, s: &Stmt) -> bool {
        match s {
            Stmt::Let { name, ty, value, span } => {
                if matches!(ty, Ty::Void | Ty::Never) {
                    self.error(format!("нельзя объявить переменную типа `{ty}`"), *span);
                }
                let vty = self.expr_ty(value);
                if vty != Ty::Never && vty != *ty {
                    let literal_ok = (*ty == Ty::U64 || *ty == Ty::Ptr)
                        && matches!(value, Expr::Int { value, .. } if *value >= 0);
                    if !literal_ok {
                        self.error(
                            format!("`let {name}: {ty}`: инициализатор имеет тип `{vty}`"),
                            value.span(),
                        );
                    }
                }
                self.declare(name, *ty, *span);
                false
            }
            Stmt::Set { name, value, span } => {
                let target = self.lookup(name, *span);
                let vty = self.expr_ty(value);
                if let Some(t) = target {
                    if vty != Ty::Never && vty != t {
                        let literal_ok = (t == Ty::U64 || t == Ty::Ptr)
                            && matches!(value, Expr::Int { value, .. } if *value >= 0);
                        if !literal_ok {
                            self.error(format!("`set {name}`: ожидался тип `{t}`, получен `{vty}`"), value.span());
                        }
                    }
                }
                false
            }
            Stmt::Ret { value, span } => {
                match (self.ret, value) {
                    (Ty::Void, None) => {}
                    (Ty::Void, Some(v)) => {
                        let vt = self.expr_ty(v);
                        if vt != Ty::Never {
                            self.error(
                                format!("функция `{}` объявлена как void, но возвращает `{vt}`", self.fname),
                                *span,
                            );
                        }
                    }
                    (ret, None) => {
                        self.error(format!("функция `{}` должна вернуть значение типа `{ret}`", self.fname), *span);
                    }
                    (ret, Some(v)) => {
                        let vt = self.expr_ty(v);
                        if vt != Ty::Never && vt != ret {
                            let literal_ok =
                                (ret == Ty::U64 || ret == Ty::Ptr) && matches!(v, Expr::Int { value, .. } if *value >= 0);
                            if !literal_ok {
                                self.error(format!("`ret`: ожидался тип `{ret}`, получен `{vt}`"), v.span());
                            }
                        }
                    }
                }
                true
            }
            Stmt::If { cond, then_body, else_body, span } => {
                self.check_cond(cond, "if");
                let then_div = self.check_block(then_body);
                let else_div = match else_body {
                    Some(b) => self.check_block(b),
                    None => false,
                };
                if then_body.is_empty() && else_body.is_none() {
                    self.error("пустая форма `if`: нет ни одной ветви", *span);
                }
                then_div && else_div && else_body.is_some()
            }
            Stmt::While { cond, body, span } => {
                self.check_cond(cond, "while");
                if body.is_empty() {
                    self.error("пустое тело `while`", *span);
                }
                self.check_block(body);
                // `while` с заведомо ненулевым условием не завершается штатно.
                matches!(cond, Expr::Int { value, .. } if *value != 0)
            }
            Stmt::Expr(e) => self.expr_ty(e) == Ty::Never,
        }
    }

    fn check_cond(&mut self, cond: &Expr, form: &str) {
        let t = self.expr_ty(cond);
        if t != Ty::Never && t != Ty::I64 {
            self.error(format!("условие `{form}` должно иметь тип `i64`, получен `{t}`"), cond.span());
        }
    }
}

fn check_fn(f: &FnDef, all_errs: &mut Vec<SemaError>) {
    let mut ctx = FnCtx {
        fname: &f.name,
        ret: f.ret,
        scopes: vec![HashMap::new()],
        names: HashSet::new(),
        errs: Vec::new(),
    };

    for p in &f.params {
        if matches!(p.ty, Ty::Void | Ty::Never) {
            ctx.error(format!("параметр `{}` не может иметь тип `{}`", p.name, p.ty), p.span);
        }
        ctx.declare(&p.name, p.ty, p.span);
    }

    if f.body.is_empty() {
        ctx.error(format!("функция `{}` имеет пустое тело", f.name), f.span);
    }

    let diverts = ctx.check_block(&f.body);

    // Функция с не-void типом обязана закончиться `ret` или расходящимся
    // вызовом (sys.exit / бесконечный цикл).
    if f.ret != Ty::Void && !diverts {
        ctx.error(
            format!("функция `{}` возвращает `{}`, но не заканчивается на `ret`", f.name, f.ret),
            f.span,
        );
    }

    all_errs.extend(ctx.errs);
}
