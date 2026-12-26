//! Области видимости и уникальные внутренние имена (этап 54, E54-03).
//!
//! Sema разрешает одинаковые имена локальных переменных в непересекающихся
//! областях (ветки одного `if` и другие соседние блоки): привязка из
//! закрытого блока не видна, поэтому это не затенение. IR, lowering и
//! эталонная модель хранят имена в плоской таблице функции, поэтому после
//! успешной sema этот проход переименовывает повторные привязки в уникальные
//! внутренние имена `имя#<id>` (символ `#` нелексируем — пользователь так
//! написать не может) и правит ссылки в пределах своей области.
//!
//! Проход детерминирован: первое объявление имени в функции сохраняет имя
//! без суффикса, каждое следующее (в непересекающейся области) получает
//! `#1`, `#2`, … в порядке исходника. Программы без повторных имён
//! (`два объявления в разных ветках`) не меняются вовсе.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Expr, FnDef, Program, Stmt};

/// Переименовать конфликтующие привязки в непересекающихся областях.
///
/// Вызывается только после `sema::check` вернул `Ok`: видимые дубликаты и
/// затенение к этому моменту уже отвергнуты, поэтому каждое повторное имя
/// принадлежит закрытой/соседней области.
pub fn resolve(prog: &mut Program) {
    for f in &mut prog.fns {
        resolve_fn(f);
    }
}

fn resolve_fn(f: &mut FnDef) {
    let mut r = Resolver {
        scopes: vec![BTreeMap::new()],
        used: BTreeSet::new(),
        next_id: 1,
    };
    for p in &f.params {
        r.used.insert(p.name.clone());
        r.scopes[0].insert(p.name.clone(), p.name.clone());
    }
    r.block(&mut f.body);
}

struct Resolver {
    /// Стек областей: исходное имя → внутреннее имя.
    scopes: Vec<BTreeMap<String, String>>,
    /// Все занятые внутренние имена функции (параметры и все `let`).
    used: BTreeSet<String>,
    next_id: u32,
}

impl Resolver {
    fn lookup(&self, name: &str) -> Option<String> {
        for scope in self.scopes.iter().rev() {
            if let Some(unique) = scope.get(name) {
                return Some(unique.clone());
            }
        }
        None
    }

    /// Внутреннее имя для нового объявления: первое в функции остаётся как
    /// есть, повторное получает суффикс `#<id>`.
    fn fresh(&mut self, name: &str) -> String {
        if !self.used.contains(name) {
            self.used.insert(name.to_string());
            return name.to_string();
        }
        loop {
            let candidate = format!("{name}#{}", self.next_id);
            self.next_id += 1;
            if self.used.insert(candidate.clone()) {
                return candidate;
            }
        }
    }

    fn block(&mut self, body: &mut [Stmt]) {
        self.scopes.push(BTreeMap::new());
        self.stmts(body);
        self.scopes.pop();
    }

    fn stmts(&mut self, body: &mut [Stmt]) {
        for stmt in body {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        match stmt {
            Stmt::Let {
                name, value, span, ..
            } => {
                // Инициализатор видит область ДО объявления (как в sema).
                self.expr(value);
                let source = name.clone();
                let unique = self.fresh(&source);
                *name = unique.clone();
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(source, unique);
                }
                let _ = span;
            }
            Stmt::Set { name, value, .. } => {
                self.expr(value);
                if let Some(unique) = self.lookup(name) {
                    *name = unique;
                }
            }
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    self.expr(v);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                self.expr(cond);
                self.block(then_body);
                if let Some(body) = else_body {
                    self.block(body);
                }
            }
            Stmt::While { cond, body, .. } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::Expr(e) => self.expr(e),
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Ident { name, .. } => {
                if let Some(unique) = self.lookup(name) {
                    *name = unique;
                }
            }
            Expr::Call { args, .. } => {
                for arg in args.iter_mut() {
                    self.expr(arg);
                }
            }
            Expr::Int { .. } | Expr::Float { .. } | Expr::Float32 { .. } | Expr::Str { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer;
    use crate::parser;
    use crate::sema;

    fn resolve_src(src: &str) -> Program {
        let tokens = lexer::tokenize(src).expect("лексер");
        let mut prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        resolve(&mut prog);
        prog
    }

    fn let_names(body: &[Stmt]) -> Vec<String> {
        let mut out = Vec::new();
        for s in body {
            match s {
                Stmt::Let { name, .. } => out.push(name.clone()),
                Stmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    out.extend(let_names(then_body));
                    if let Some(b) = else_body {
                        out.extend(let_names(b));
                    }
                }
                Stmt::While { body, .. } => out.extend(let_names(body)),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn renames_duplicate_branch_bindings() {
        let src = "(fn _start () void
          (let (c i64) 1)
          (if c
            (let (x i64) 5)
            (else (let (x i64) 7)))
          (sys.exit 0))";
        let prog = resolve_src(src);
        let names = let_names(&prog.fns[0].body);
        assert_eq!(names, vec!["c", "x", "x#1"]);
    }

    #[test]
    fn first_binding_keeps_name_even_in_else() {
        let src = "(fn _start () void
          (let (c i64) 0)
          (if c
            (else (let (x i64) 7)))
          (sys.exit 0))";
        let prog = resolve_src(src);
        let names = let_names(&prog.fns[0].body);
        assert_eq!(names, vec!["c", "x"]);
    }

    #[test]
    fn rewrites_references_inside_branches_only() {
        let src = "(fn _start () void
          (let (c i64) 0)
          (if c
            (let (x i64) 5)
            (else (let (x i64) (i64.add 1 2))))
          ; после if имя `x` не видно — в программе его нет
          (sys.exit 0))";
        let prog = resolve_src(src);
        let body = &prog.fns[0].body;
        let Stmt::If { else_body, .. } = &body[1] else {
            panic!("нет if");
        };
        let else_body = else_body.as_ref().expect("else");
        let Stmt::Let { name, value, .. } = &else_body[0] else {
            panic!("нет let");
        };
        assert_eq!(name, "x#1");
        // инициализатор не ссылается на x
        assert!(matches!(value, Expr::Call { .. }));
    }
}
