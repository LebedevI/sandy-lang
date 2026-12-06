//! Встраивание `(inline fn ...)` на уровне AST.
//!
//! Проход выполняется после `sema::check` и перед `codegen::generate`.
//! Каждый вызов `(call f a1 ... an)` для inline-функции `f` заменяется на
//! последовательность операторов:
//!
//! ```text
//! (let (__inl_<id>_<параметр> <тип>) <аргумент>) ...
//! <тело f с переименованными именами>
//! (let (__inl_<id>_ret <тип>) <выражение ret>)
//! ```
//!
//! а само выражение вызова — на `__inl_<id>_ret`. Отдельного кода для
//! inline-функции не генерируется: тело живёт в кадре вызывающего, поэтому
//! исчезают `call`/`ret`, пролог/эпилог и сохранение регистров, а аллокатор
//! кодогенератора может промотировать встраиваемые переменные в регистры.
//!
//! Имена параметров и локальных переменных переименовываются с префиксом
//! `__inl_<id>_`, где `id` уникален для каждого места вызова, — так два
//! вызова одной и той же функции в одном теле не конфликтуют (затенение в
//! языке запрещено). Префикс `__inl_` зарезервирован (проверяется в sema).

use std::collections::BTreeMap;

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};

struct Inliner {
    inline: BTreeMap<String, FnDef>,
    counter: usize,
    changed: bool,
}

pub fn run(mut prog: Program) -> Program {
    let inline: BTreeMap<String, FnDef> = prog
        .fns
        .iter()
        .filter(|f| f.inline)
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    if inline.is_empty() {
        return prog;
    }

    let mut inl = Inliner {
        inline,
        counter: 0,
        changed: false,
    };

    // Вложенные inline-вызовы (inline-функция вызывает другую inline-функцию)
    // раскрываются за несколько проходов; рекурсия запрещена sema, поэтому
    // число проходов ограничено числом inline-функций.
    let max_passes = prog.fns.iter().filter(|f| f.inline).count() + 2;
    for _ in 0..max_passes {
        inl.changed = false;
        for f in prog.fns.iter_mut() {
            let body = std::mem::take(&mut f.body);
            f.body = inl.rewrite_block(body);
        }
        if !inl.changed {
            break;
        }
    }

    prog.fns.retain(|f| !f.inline);
    prog
}

impl Inliner {
    fn rewrite_block(&mut self, body: Vec<Stmt>) -> Vec<Stmt> {
        let mut out = Vec::with_capacity(body.len());
        for s in body {
            out.extend(self.rewrite_stmt(s));
        }
        out
    }

    fn rewrite_stmt(&mut self, s: Stmt) -> Vec<Stmt> {
        match s {
            Stmt::Let {
                name,
                ty,
                value,
                span,
            } => {
                let (mut pre, value) = self.rewrite_expr(value);
                pre.push(Stmt::Let {
                    name,
                    ty,
                    value,
                    span,
                });
                pre
            }
            Stmt::Set { name, value, span } => {
                let (mut pre, value) = self.rewrite_expr(value);
                pre.push(Stmt::Set { name, value, span });
                pre
            }
            Stmt::Ret { value, span } => match value {
                Some(v) => {
                    let (mut pre, v) = self.rewrite_expr(v);
                    pre.push(Stmt::Ret {
                        value: Some(v),
                        span,
                    });
                    pre
                }
                None => vec![Stmt::Ret { value: None, span }],
            },
            Stmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                let (mut pre, cond) = self.rewrite_expr(cond);
                let then_body = self.rewrite_block(then_body);
                let else_body = else_body.map(|b| self.rewrite_block(b));
                pre.push(Stmt::If {
                    cond,
                    then_body,
                    else_body,
                    span,
                });
                pre
            }
            Stmt::While { cond, body, span } => {
                // sema гарантирует отсутствие inline-вызовов в условии:
                // встраивать туда операторы нельзя, не меняя семантику.
                let body = self.rewrite_block(body);
                vec![Stmt::While { cond, body, span }]
            }
            Stmt::Expr(e) => {
                // Вызов inline-функции в позиции оператора: результат не нужен.
                if let Expr::Call { op, args, span } = &e {
                    let fname = match (op.as_str(), args.first()) {
                        ("call", Some(Expr::Ident { name, .. }))
                            if self.inline.contains_key(name) =>
                        {
                            Some(name.clone())
                        }
                        _ => None,
                    };
                    if let Some(fname) = fname {
                        let span = *span;
                        let mut pre = Vec::new();
                        let mut new_args = Vec::new();
                        for a in args.iter().skip(1) {
                            let (p, a2) = self.rewrite_expr(a.clone());
                            pre.extend(p);
                            new_args.push(a2);
                        }
                        let (stmts, _) = self.expand(&fname, new_args, span);
                        pre.extend(stmts);
                        self.changed = true;
                        return pre;
                    }
                }
                let (mut pre, e) = self.rewrite_expr(e);
                pre.push(Stmt::Expr(e));
                pre
            }
        }
    }

    /// Возвращает операторы, которые нужно выполнить до содержащего выражения,
    /// и само выражение с заменёнными inline-вызовами.
    fn rewrite_expr(&mut self, e: Expr) -> (Vec<Stmt>, Expr) {
        match e {
            Expr::Call { op, args, span } => {
                if op == "call" {
                    let fname = match args.first() {
                        Some(Expr::Ident { name, .. })
                            if self.inline.get(name).is_some_and(|f| f.ret != Ty::Void) =>
                        {
                            Some(name.clone())
                        }
                        _ => None,
                    };
                    if let Some(fname) = fname {
                        let mut pre = Vec::new();
                        let mut new_args = Vec::new();
                        for a in args.into_iter().skip(1) {
                            let (p, a2) = self.rewrite_expr(a);
                            pre.extend(p);
                            new_args.push(a2);
                        }
                        let (stmts, val) = self.expand(&fname, new_args, span);
                        pre.extend(stmts);
                        self.changed = true;
                        let val = val.expect("inline fn с не-void типом обязана вернуть значение");
                        return (pre, val);
                    }
                }

                // Обычный вызов/операция: имя функции в `(call f ...)` не трогаем.
                let is_call = op == "call";
                let mut pre = Vec::new();
                let mut new_args = Vec::with_capacity(args.len());
                for (i, a) in args.into_iter().enumerate() {
                    if is_call && i == 0 {
                        new_args.push(a);
                        continue;
                    }
                    let (p, a2) = self.rewrite_expr(a);
                    pre.extend(p);
                    new_args.push(a2);
                }
                (
                    pre,
                    Expr::Call {
                        op,
                        args: new_args,
                        span,
                    },
                )
            }
            other => (Vec::new(), other),
        }
    }

    /// Разворачивает один вызов inline-функции в операторы.
    /// Возвращает выражение-результат (`None` для `void`).
    fn expand(&mut self, fname: &str, args: Vec<Expr>, span: Span) -> (Vec<Stmt>, Option<Expr>) {
        let f = self
            .inline
            .get(fname)
            .expect("inline-функция должна быть в таблице")
            .clone();
        let id = self.counter;
        self.counter += 1;
        let pfx = format!("__inl_{id}_");

        let mut map: BTreeMap<String, String> = BTreeMap::new();
        for p in &f.params {
            map.insert(p.name.clone(), format!("{pfx}{}", p.name));
        }
        let mut locals = Vec::new();
        collect_names(&f.body, &mut locals);
        for n in locals {
            map.entry(n.clone()).or_insert_with(|| format!("{pfx}{n}"));
        }

        let mut stmts: Vec<Stmt> = Vec::with_capacity(args.len() + f.body.len() + 1);
        for (p, a) in f.params.iter().zip(args) {
            stmts.push(Stmt::Let {
                name: map[&p.name].clone(),
                ty: p.ty,
                value: a,
                span,
            });
        }

        let mut body = f.body;
        let final_ret = if matches!(body.last(), Some(Stmt::Ret { .. })) {
            body.pop()
        } else {
            None
        };
        rename_stmts(&mut body, &map);
        stmts.extend(body);

        let val = match (f.ret, final_ret) {
            (Ty::Void, _) => None,
            (
                ret_ty,
                Some(Stmt::Ret {
                    value: Some(v),
                    span: rspan,
                }),
            ) => {
                let mut v = v;
                rename_expr(&mut v, &map);
                let name = format!("{pfx}ret");
                stmts.push(Stmt::Let {
                    name: name.clone(),
                    ty: ret_ty,
                    value: v,
                    span: rspan,
                });
                Some(Expr::Ident { name, span })
            }
            _ => None,
        };

        (stmts, val)
    }
}

fn collect_names(body: &[Stmt], out: &mut Vec<String>) {
    for s in body {
        match s {
            Stmt::Let { name, .. } => out.push(name.clone()),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_names(then_body, out);
                if let Some(b) = else_body {
                    collect_names(b, out);
                }
            }
            Stmt::While { body, .. } => collect_names(body, out),
            _ => {}
        }
    }
}

fn rename_stmts(body: &mut [Stmt], map: &BTreeMap<String, String>) {
    for s in body {
        match s {
            Stmt::Let { name, value, .. } => {
                if let Some(n) = map.get(name) {
                    *name = n.clone();
                }
                rename_expr(value, map);
            }
            Stmt::Set { name, value, .. } => {
                if let Some(n) = map.get(name) {
                    *name = n.clone();
                }
                rename_expr(value, map);
            }
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    rename_expr(v, map);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                rename_expr(cond, map);
                rename_stmts(then_body, map);
                if let Some(b) = else_body {
                    rename_stmts(b, map);
                }
            }
            Stmt::While { cond, body, .. } => {
                rename_expr(cond, map);
                rename_stmts(body, map);
            }
            Stmt::Expr(e) => rename_expr(e, map),
        }
    }
}

fn rename_expr(e: &mut Expr, map: &BTreeMap<String, String>) {
    match e {
        Expr::Ident { name, .. } => {
            if let Some(n) = map.get(name) {
                *name = n.clone();
            }
        }
        Expr::Call { op, args, .. } => {
            let skip_first = op == "call";
            for (i, a) in args.iter_mut().enumerate() {
                if skip_first && i == 0 {
                    continue;
                }
                rename_expr(a, map);
            }
        }
        _ => {}
    }
}
