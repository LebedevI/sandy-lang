//! Семантический анализатор и проверка типов.
//!
//! Задача модуля — жёстко пресекать всё, что не имеет смысла или не влезает
//! в набор инструкций Sandy Bridge: неизвестные операции, неверные типы,
//! обращения к необъявленным переменным, функции без `ret` и т.п.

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

/// Таблица разрешённых операций. Всё, чего здесь нет, компилятор отвергает —
/// это и есть защита от генерации кода под несуществующие расширения
/// (AVX2, FMA, BMI, AVX-512).
pub fn builtin_sig(op: &str) -> Option<Sig> {
    let sig = match op {
        "i64.add" | "i64.sub" | "i64.mul" => Sig { params: I64_I64_I64, ret: Ty::I64 },
        "sys.exit" => Sig { params: &[Ty::I64], ret: Ty::Never },
        _ => return None,
    };
    Some(sig)
}

fn hint_unsupported(op: &str) -> &'static str {
    let lower = op.to_ascii_lowercase();
    if lower.contains("avx2") || lower.contains("epi32") || lower.contains("epi64") {
        "AVX2/256-битные целочисленные операции на Sandy Bridge недопустимы"
    } else if lower.contains("fma") {
        "FMA3/FMA4 на Sandy Bridge не поддерживается"
    } else if lower.starts_with("bmi") || lower.contains("tzcnt") || lower.contains("pdep") || lower.contains("pext") {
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
    locals: HashMap<String, Ty>,
    errs: Vec<SemaError>,
}

impl<'a> FnCtx<'a> {
    fn error(&mut self, msg: impl Into<String>, span: Span) {
        self.errs.push(SemaError { msg: msg.into(), span });
    }

    fn lookup(&mut self, name: &str, span: Span) -> Option<Ty> {
        match self.locals.get(name) {
            Some(t) => Some(*t),
            None => {
                self.error(format!("переменная `{name}` не объявлена"), span);
                None
            }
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
            Expr::Call { op, args, span } => {
                let Some(sig) = builtin_sig(op) else {
                    let hint = hint_unsupported(op);
                    let msg = if hint.is_empty() {
                        format!("неизвестная операция `{op}`")
                    } else {
                        format!("операция `{op}` запрещена: {hint}")
                    };
                    self.error(msg, *span);
                    return Ty::Never;
                };

                if args.len() != sig.params.len() {
                    self.error(
                        format!(
                            "операция `{op}` ожидает {} арг., получено {}",
                            sig.params.len(),
                            args.len()
                        ),
                        *span,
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
                            format!(
                                "аргумент {} операции `{op}`: ожидался тип `{want}`, получен `{got}`",
                                i + 1
                            ),
                            arg.span(),
                        );
                    }
                }
                sig.ret
            }
        }
    }

    /// Возвращает true, если выполнение после этого оператора не продолжается.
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
                if self.locals.insert(name.clone(), *ty).is_some() {
                    self.error(format!("переменная `{name}` уже объявлена в этой функции"), *span);
                }
                false
            }
            Stmt::Ret { value, span } => {
                match (self.ret, value) {
                    (Ty::Void, None) => {}
                    (Ty::Void, Some(v)) => {
                        let vt = self.expr_ty(v);
                        self.error(format!("функция `{}` объявлена как void, но возвращает `{vt}`", self.fname), *span);
                    }
                    (ret, None) => {
                        self.error(format!("функция `{}` должна вернуть значение типа `{ret}`", self.fname), *span);
                    }
                    (ret, Some(v)) => {
                        let vt = self.expr_ty(v);
                        if vt != Ty::Never && vt != ret {
                            let literal_ok = (ret == Ty::U64 || ret == Ty::Ptr)
                                && matches!(v, Expr::Int { value, .. } if *value >= 0);
                            if !literal_ok {
                                self.error(format!("`ret`: ожидался тип `{ret}`, получен `{vt}`"), v.span());
                            }
                        }
                    }
                }
                true
            }
            Stmt::Expr(e) => {
                let t = self.expr_ty(e);
                t == Ty::Never
            }
        }
    }
}

fn check_fn(f: &FnDef, all_errs: &mut Vec<SemaError>) {
    let mut ctx = FnCtx {
        fname: &f.name,
        ret: f.ret,
        locals: HashMap::new(),
        errs: Vec::new(),
    };

    for p in &f.params {
        if matches!(p.ty, Ty::Void | Ty::Never) {
            ctx.error(format!("параметр `{}` не может иметь тип `{}`", p.name, p.ty), p.span);
        }
        if ctx.locals.insert(p.name.clone(), p.ty).is_some() {
            ctx.error(format!("параметр `{}` объявлен повторно", p.name), p.span);
        }
    }

    if f.body.is_empty() {
        ctx.error(format!("функция `{}` имеет пустое тело", f.name), f.span);
    }

    let mut diverged_at: Option<Span> = None;
    for s in &f.body {
        if let Some(prev) = diverged_at {
            ctx.error(
                format!("недостижимый код: после позиции {prev} выполнение уже завершено"),
                s.span(),
            );
            diverged_at = Some(s.span());
            continue;
        }
        if ctx.check_stmt(s) {
            diverged_at = Some(s.span());
        }
    }

    // Проверка завершённости: функция с не-void типом обязана закончиться
    // `ret` или расходящимся вызовом (sys.exit).
    if f.ret != Ty::Void && diverged_at.is_none() {
        ctx.error(
            format!("функция `{}` возвращает `{}`, но не заканчивается на `ret`", f.name, f.ret),
            f.span,
        );
    }

    all_errs.extend(ctx.errs);
}
