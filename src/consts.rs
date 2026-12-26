//! Целочисленные константы верхнего уровня (этап 54, E54-04).
//!
//! Синтаксис: `(const <имя> <int-литерал>)` — только литерал, без выражений
//! и ссылок на другие константы (просто и однозначно для `alloc_aligned`).
//! Проход выполняется до sema: проверяет глобальное пространство имён
//! (константы, функции, параметры и локальные переменные не могут совпадать)
//! и подставляет `Ident` константы в `Expr::Int` в позициях выражений.
//!
//! Не подставляются: имя в `(let ...)`/`(set <имя> ...)`, имя функции-
//! первого аргумента `(call <fn> ...)` и `(thread.spawn <fn> ...)`, а также
//! голова вызова операции `(op ...)`.

use std::collections::BTreeMap;

use crate::ast::{Expr, Program, Span, Stmt};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};

type ConstError = Diagnostic;

fn span_lt(a: Span, b: Span) -> bool {
    // Порядок объявлений в объединённом модуле (E54-05): файл входа (0),
    // затем импорты в порядке загрузки; внутри файла — строка/колонка.
    (a.file_id, a.line, a.col) < (b.file_id, b.line, b.col)
}

fn duplicate(span: Span, name: &str, namespace: &str, first: Span) -> ConstError {
    Diagnostic::source(
        DiagnosticCode::SemaDuplicateName,
        Stage::Sema,
        span,
        format!("имя `{name}` уже объявлено в этой области видимости"),
    )
    .with_detail("name", name)
    .with_detail("namespace", namespace)
    .with_detail("first_line", first.line.to_string())
    .with_detail("first_column", first.col.to_string())
}

fn pair_error(a: Span, a_ns: &str, b: Span, b_ns: &str, name: &str) -> ConstError {
    let (first, later, later_ns) = if span_lt(a, b) {
        (a, b, b_ns)
    } else {
        (b, a, a_ns)
    };
    duplicate(later, name, later_ns, first)
}

fn check_local_collisions(
    prog: &Program,
    consts: &BTreeMap<&str, Span>,
    errs: &mut Vec<ConstError>,
) {
    for f in &prog.fns {
        for p in &f.params {
            if let Some(&cspan) = consts.get(p.name.as_str()) {
                errs.push(pair_error(cspan, "const", p.span, "parameter", &p.name));
            }
        }
        check_stmt_collisions(&f.body, consts, errs);
    }
}

fn check_stmt_collisions(
    stmts: &[Stmt],
    consts: &BTreeMap<&str, Span>,
    errs: &mut Vec<ConstError>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { name, span, .. } => {
                if let Some(&cspan) = consts.get(name.as_str()) {
                    errs.push(pair_error(cspan, "const", *span, "variable", name));
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                check_stmt_collisions(then_body, consts, errs);
                if let Some(body) = else_body {
                    check_stmt_collisions(body, consts, errs);
                }
            }
            Stmt::While { body, .. } => check_stmt_collisions(body, consts, errs),
            Stmt::Set { .. } | Stmt::Ret { .. } | Stmt::Expr(_) => {}
        }
    }
}

/// Проверить коллизии имён и подставить константы в выражения.
///
/// Вызывается до `sema::check`: при ошибке возвращает диагностики sema
/// (E_SEMA_DUPLICATE_NAME) и AST не меняет.
pub fn resolve(prog: &mut Program) -> Result<(), Vec<ConstError>> {
    let mut errs: Vec<ConstError> = Vec::new();

    // 1. Повтор среди самих констант.
    let mut const_spans: BTreeMap<&str, Span> = BTreeMap::new();
    for c in &prog.consts {
        if let Some(&first) = const_spans.get(c.name.as_str()) {
            errs.push(duplicate(c.span, &c.name, "const", first));
        } else {
            const_spans.insert(c.name.as_str(), c.span);
        }
    }

    // 2. Константа и функция: глобальное пространство имён.
    for c in &prog.consts {
        for f in &prog.fns {
            if c.name == f.name {
                errs.push(pair_error(c.span, "const", f.span, "function", &c.name));
            }
        }
    }

    // 3. Константа и параметр/локальная переменная.
    if !const_spans.is_empty() {
        check_local_collisions(prog, &const_spans, &mut errs);
    }

    if !errs.is_empty() {
        return Err(errs);
    }
    if prog.consts.is_empty() {
        return Ok(());
    }

    let map: BTreeMap<String, i64> = prog
        .consts
        .iter()
        .map(|c| (c.name.clone(), c.value))
        .collect();
    for f in &mut prog.fns {
        subst_stmts(&mut f.body, &map);
    }
    Ok(())
}

fn subst_stmts(stmts: &mut [Stmt], map: &BTreeMap<String, i64>) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { value, .. } => subst_expr(value, map),
            Stmt::Set { value, .. } => subst_expr(value, map),
            Stmt::Ret { value, .. } => {
                if let Some(expr) = value {
                    subst_expr(expr, map);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                subst_expr(cond, map);
                subst_stmts(then_body, map);
                if let Some(body) = else_body {
                    subst_stmts(body, map);
                }
            }
            Stmt::While { cond, body, .. } => {
                subst_expr(cond, map);
                subst_stmts(body, map);
            }
            Stmt::Expr(expr) => subst_expr(expr, map),
        }
    }
}

fn subst_expr(expr: &mut Expr, map: &BTreeMap<String, i64>) {
    match expr {
        Expr::Ident { name, span } => {
            if let Some(&value) = map.get(name.as_str()) {
                *expr = Expr::Int { value, span: *span };
            }
        }
        Expr::Call { op, args, .. } => {
            // Имя функции в `(call <fn> ...)` / `(thread.spawn <fn> ...)` —
            // не выражение: константа с тем же именем уже была бы коллизией,
            // а без коллизии подстановка сломала бы форму.
            let skip_first = op == "call" || op == "thread.spawn";
            for (index, arg) in args.iter_mut().enumerate() {
                if skip_first && index == 0 {
                    continue;
                }
                subst_expr(arg, map);
            }
        }
        Expr::Int { .. } | Expr::Float { .. } | Expr::Float32 { .. } | Expr::Str { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Ty;
    use crate::lexer;
    use crate::parser;
    use crate::sema;

    fn parse(src: &str) -> Result<Program, Vec<Diagnostic>> {
        let tokens = lexer::tokenize(src).expect("лексер");
        parser::parse(&tokens)
    }

    fn full(src: &str) -> Result<Program, Vec<Diagnostic>> {
        let mut prog = parse(src)?;
        resolve(&mut prog)?;
        sema::check(&prog)?;
        Ok(prog)
    }

    #[test]
    fn substitutes_const_in_expr_and_not_set_target() {
        let prog = full(
            "(const N 10)\n(fn _start () void\n  (let (x i64) 0)\n  (set x (i64.add N 1))\n  (sys.exit x))\n",
        )
        .expect("программа с константой должна проходить");
        match &prog.fns[0].body[1] {
            Stmt::Set { name, value, .. } => {
                assert_eq!(name, "x");
                match value {
                    Expr::Call { op, args, .. } => {
                        assert_eq!(op, "i64.add");
                        assert!(matches!(args[0], Expr::Int { value: 10, .. }));
                    }
                    other => panic!("ожидался вызов i64.add, получено {other:?}"),
                }
            }
            other => panic!("ожидался set, получено {other:?}"),
        }
        assert_eq!(prog.fns[0].ret, Ty::Void);
    }

    #[test]
    fn skips_function_name_in_call_and_keeps_expression_args() {
        let prog = full(
            "(const N 7)\n(fn f ((x i64)) i64 (ret (i64.add x N)))\n(fn _start () void (sys.exit (call f N)))\n",
        )
        .expect("константа в аргументе call допустима");
        match &prog.fns[1].body[0] {
            Stmt::Expr(Expr::Call { op, args, .. }) => {
                assert_eq!(op, "sys.exit");
                match &args[0] {
                    Expr::Call { op, args, .. } => {
                        assert_eq!(op, "call");
                        assert!(matches!(&args[0], Expr::Ident { name, .. } if name == "f"));
                        assert!(matches!(args[1], Expr::Int { value: 7, .. }));
                    }
                    other => panic!("ожидался call, получено {other:?}"),
                }
            }
            other => panic!("ожидался sys.exit, получено {other:?}"),
        }
    }

    #[test]
    fn rejects_collisions_with_function_param_and_local() {
        for (src, expect_line) in [
            (
                "(const N 1)\n(const N 2)\n(fn _start () void (sys.exit N))\n",
                "1",
            ),
            (
                "(const N 1)\n(fn N () void (ret))\n(fn _start () void (sys.exit N))\n",
                "1",
            ),
            (
                "(const N 1)\n(fn f ((N i64)) void (ret))\n(fn _start () void (sys.exit N))\n",
                "1",
            ),
            (
                "(const N 1)\n(fn _start () void (let (N i64) 0) (sys.exit N))\n",
                "1",
            ),
        ] {
            let mut prog = parse(src).expect("парсер");
            let errs = resolve(&mut prog).expect_err("ожидалась коллизия");
            assert_eq!(errs.len(), 1, "{src}: {errs:?}");
            assert_eq!(errs[0].code, DiagnosticCode::SemaDuplicateName);
            let first_line = errs[0]
                .details
                .get("first_line")
                .expect("first_line")
                .as_str();
            assert_eq!(first_line, expect_line, "{src}: {errs:?}");
            assert_eq!(errs[0].details.get("name").map(String::as_str), Some("N"));
        }
    }
}
