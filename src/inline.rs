//! Встраивание функций на уровне AST.
//!
//! Два режима:
//! 1. Явные `(inline fn ...)` — встраиваются всегда (правила проверяет sema).
//! 2. Автоинлайнинг малых функций (Этап 33) — по умолчанию включён,
//!    отключается флагом `--no-inline`. Кандидаты: не рекурсивные функции
//!    без `thread.spawn`, с одним `ret` в конце тела, размером тела не более
//!    `MAX_INLINE_STMTS` операторов; рост тела вызывающей функции ограничен
//!    бюджетом `INLINE_GROWTH_NUM ×` от исходного размера.
//!
//! Проход выполняется после `sema::check` и перед `vectorize`/`codegen`.
//! Каждый вызов `(call f a1 ... an)` встраиваемой функции `f` заменяется на
//! последовательность операторов:
//!
//! ```text
//! (let (__inl_<id>_<параметр> <тип>) <аргумент>) ...
//! <тело f с переименованными именами>
//! (let (__inl_<id>_ret <тип>) <выражение ret>)
//! ```
//!
//! а само выражение вызова — на `__inl_<id>_ret`. Отдельного кода для
//! встроенной функции не генерируется: тело живёт в кадре вызывающего, поэтому
//! исчезают `call`/`ret`, пролог/эпилог и сохранение регистров, а аллокатор
//! кодогенератора может промотировать встраиваемые переменные в регистры.
//!
//! Имена параметров и локальных переменных переименовываются с префиксом
//! `__inl_<id>_`, где `id` уникален для каждого места вызова, — так два
//! вызова одной и той же функции в одном теле не конфликтуют (затенение в
//! языке запрещено). Префикс `__inl_` зарезервирован (проверяется в sema).
//! Счётчик `id` монотонен на всём прогоне (включая все проходы обеих фаз),
//! чтобы раскрытия из поздних проходов не пересекались с именами ранних.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};

/// Максимальный размер тела автовстраиваемой функции (число операторов AST).
const MAX_INLINE_STMTS: usize = 20;

/// Рост тела вызывающей функции при автоинлайнинге не более чем
/// INLINE_GROWTH_NUM × от исходного размера (бюджет пополнения не учитывает
/// вложенные раскрытия, поэтому фактический рост всегда меньше предела).
const INLINE_GROWTH_NUM: isize = 2;

pub struct Options {
    /// Автоинлайнинг малых функций (по умолчанию включён; `--no-inline`).
    pub auto_inline: bool,
}

struct Inliner {
    /// Явные `inline fn`: встраиваются всегда, затем удаляются из программы.
    inline: BTreeMap<String, FnDef>,
    /// Кандидаты автоинлайнинга на текущий проход.
    auto: BTreeMap<String, FnDef>,
    /// Имена функций, реально раскрытых автоинлайнером (для удаления тел,
    /// у которых не осталось вызовов).
    auto_expanded: BTreeSet<String>,
    /// Остаток бюджета роста (в операторах) по вызывающим функциям.
    auto_remaining: BTreeMap<String, isize>,
    /// Имя функции, чьё тело сейчас переписывается.
    cur_fn: String,
    counter: usize,
    changed: bool,
}

/// Возвращает программу и число раскрытых вызовов (для `-v`).
pub fn run(mut prog: Program, opts: Options) -> (Program, usize) {
    let mut counter = 0;
    let mut expanded = 0;

    // Фаза 1: явные `inline fn`.
    let inline: BTreeMap<String, FnDef> = prog
        .fns
        .iter()
        .filter(|f| f.inline)
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    if !inline.is_empty() {
        let n_explicit = inline.len();
        let mut inl = Inliner {
            inline,
            auto: BTreeMap::new(),
            auto_expanded: BTreeSet::new(),
            auto_remaining: BTreeMap::new(),
            cur_fn: String::new(),
            counter,
            changed: false,
        };
        // Вложенные inline-вызовы раскрываются за несколько проходов;
        // рекурсия запрещена sema, поэтому число проходов ограничено
        // числом inline-функций.
        let max_passes = n_explicit + 2;
        for _ in 0..max_passes {
            inl.changed = false;
            for f in prog.fns.iter_mut() {
                inl.cur_fn = f.name.clone();
                let body = std::mem::take(&mut f.body);
                f.body = inl.rewrite_block(body);
            }
            if !inl.changed {
                break;
            }
        }
        expanded += inl.counter;
        counter = inl.counter;
        prog.fns.retain(|f| !f.inline);
    }

    if !opts.auto_inline || prog.fns.len() < 2 {
        return (prog, expanded);
    }

    // Фаза 2: автоинлайнинг малых функций. Вложенные вызовы раскрываются
    // за несколько проходов с общим бюджетом роста; граф кандидатов ацикличен,
    // поэтому число необходимых проходов ограничено их количеством.
    let spawned = collect_spawned(&prog);
    // Бюджет роста на функцию: INLINE_GROWTH_NUM × исходный размер тела.
    let auto_remaining: BTreeMap<String, isize> = prog
        .fns
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                INLINE_GROWTH_NUM * stmt_cost(&f.body) as isize,
            )
        })
        .collect();
    let all: BTreeMap<String, FnDef> = prog
        .fns
        .iter()
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let auto: BTreeMap<String, FnDef> = prog
        .fns
        .iter()
        .filter(|f| f.name != "_start" && !spawned.contains(&f.name))
        .filter(|f| auto_ok(f, &all))
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let mut auto_expanded: BTreeSet<String> = BTreeSet::new();
    if !auto.is_empty() {
        let before = counter;
        let mut inl = Inliner {
            inline: BTreeMap::new(),
            auto,
            auto_expanded: BTreeSet::new(),
            auto_remaining,
            cur_fn: String::new(),
            counter,
            changed: false,
        };
        let max_passes = inl.auto.len() + 2;
        for _ in 0..max_passes {
            inl.changed = false;
            for f in prog.fns.iter_mut() {
                inl.cur_fn = f.name.clone();
                let body = std::mem::take(&mut f.body);
                f.body = inl.rewrite_block(body);
            }
            if !inl.changed {
                break;
            }
        }
        counter = inl.counter;
        auto_expanded = inl.auto_expanded;
        expanded += counter - before; // раскрытия фазы 2
    }

    // Удаляем тела автоинлайннутых функций, у которых не осталось вызовов.
    let called = collect_all_callees(&prog);
    prog.fns
        .retain(|f| !auto_expanded.contains(&f.name) || called.contains(&f.name));

    (prog, expanded)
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
                // Вызов встраиваемой функции в позиции оператора: результат
                // не нужен.
                if let Expr::Call { op, args, span } = &e {
                    let fname = match (op.as_str(), args.first()) {
                        ("call", Some(Expr::Ident { name, .. }))
                            if self.inline.contains_key(name) || self.auto.contains_key(name) =>
                        {
                            Some(name.clone())
                        }
                        _ => None,
                    };
                    if let Some(fname) = fname {
                        if let Some(f) = self.callee_stmt(&fname) {
                            let span = *span;
                            let mut pre = Vec::new();
                            let mut new_args = Vec::new();
                            for a in args.iter().skip(1) {
                                let (p, a2) = self.rewrite_expr(a.clone());
                                pre.extend(p);
                                new_args.push(a2);
                            }
                            let (stmts, _) = self.expand(&f, new_args, span);
                            pre.extend(stmts);
                            self.changed = true;
                            return pre;
                        }
                    }
                }
                let (mut pre, e) = self.rewrite_expr(e);
                pre.push(Stmt::Expr(e));
                pre
            }
        }
    }

    /// Возвращает операторы, которые нужно выполнить до содержащего выражения,
    /// и само выражение с заменёнными встраиваемыми вызовами.
    fn rewrite_expr(&mut self, e: Expr) -> (Vec<Stmt>, Expr) {
        match e {
            Expr::Call { op, args, span } => {
                if op == "call" {
                    let fname = match args.first() {
                        Some(Expr::Ident { name, .. })
                            if self.inline.get(name).is_some_and(|f| f.ret != Ty::Void)
                                || (self
                                    .auto
                                    .get(name)
                                    .is_some_and(|f| matches!(f.ret, Ty::I64 | Ty::U64))
                                    && args.iter().skip(1).all(|a| {
                                        matches!(a, Expr::Ident { .. } | Expr::Int { .. })
                                    })) =>
                        {
                            Some(name.clone())
                        }
                        _ => None,
                    };
                    if let Some(fname) = fname {
                        if let Some(f) = self.callee_expr(&fname) {
                            let mut pre = Vec::new();
                            let mut new_args = Vec::new();
                            for a in args.into_iter().skip(1) {
                                let (p, a2) = self.rewrite_expr(a);
                                pre.extend(p);
                                new_args.push(a2);
                            }
                            let (stmts, val) = self.expand(&f, new_args, span);
                            pre.extend(stmts);
                            self.changed = true;
                            let val =
                                val.expect("inline fn с не-void типом обязана вернуть значение");
                            return (pre, val);
                        }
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

    /// Кого можно встроить в позиции оператора: явный `inline fn` (всегда)
    /// или авто-кандидат, если у вызывающей функции хватает бюджета роста.
    fn callee_stmt(&self, name: &str) -> Option<FnDef> {
        if let Some(f) = self.inline.get(name) {
            return Some(f.clone());
        }
        let f = self.auto.get(name)?;
        let cost = stmt_cost(&f.body) as isize + f.params.len() as isize;
        let left = self.auto_remaining.get(&self.cur_fn).copied().unwrap_or(0);
        (left >= cost).then(|| f.clone())
    }

    /// Кого можно встроить в позиции выражения: не-void функция.
    fn callee_expr(&self, name: &str) -> Option<FnDef> {
        let f = self.callee_stmt(name)?;
        (f.ret != Ty::Void).then_some(f)
    }

    /// Разворачивает один вызов встраиваемой функции в операторы.
    /// Возвращает выражение-результат (`None` для `void`).
    fn expand(&mut self, f: &FnDef, args: Vec<Expr>, span: Span) -> (Vec<Stmt>, Option<Expr>) {
        // Тратим бюджет роста только на автоинлайнинг (явные `inline fn`
        // встраиваются безусловно). Оценка вставки: тело + let'ы под
        // параметры; вычитаем 1 за убранный оператор вызова.
        if !self.inline.contains_key(&f.name) {
            let cost = stmt_cost(&f.body) as isize + f.params.len() as isize - 1;
            if let Some(left) = self.auto_remaining.get_mut(&self.cur_fn) {
                *left -= cost.max(0);
            }
            self.auto_expanded.insert(f.name.clone());
        }
        let f = f.clone();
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

// ---------- кандидаты автоинлайнинга ----------

/// Число операторов в теле (включая вложенные блоки `if`/`while`).
/// Есть ли в теле вызов `alloc_aligned` (статический буфер).
fn body_uses_alloc(body: &[Stmt]) -> bool {
    fn expr(e: &Expr) -> bool {
        match e {
            Expr::Call { op, args, .. } => op == "alloc_aligned" || args.iter().any(expr),
            _ => false,
        }
    }
    body.iter().any(|s| match s {
        Stmt::Let { value, .. } | Stmt::Set { value, .. } => expr(value),
        Stmt::Ret { value, .. } => value.as_ref().is_some_and(expr),
        Stmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => {
            expr(cond)
                || body_uses_alloc(then_body)
                || else_body.as_deref().is_some_and(body_uses_alloc)
        }
        Stmt::While { cond, body, .. } => expr(cond) || body_uses_alloc(body),
        Stmt::Expr(e) => expr(e),
    })
}

fn stmt_cost(body: &[Stmt]) -> usize {
    body.iter()
        .map(|s| match s {
            Stmt::If {
                then_body,
                else_body,
                ..
            } => 1 + stmt_cost(then_body) + else_body.as_deref().map_or(0, stmt_cost),
            Stmt::While { body, .. } => 1 + stmt_cost(body),
            _ => 1,
        })
        .sum()
}

/// Пригодна ли функция к автоинлайнингу: маленькая, один `ret` — последним
/// оператором (как у `inline fn`), без `thread.spawn`, не рекурсивна
/// (в том числе косвенно), сигнатура целочисленная (i64/u64 — параметры и
/// тип возврата: `void` или целый). Последнее ограничение держит давление
/// на пул скретч-регистров кодогенератора: встраивание ptr-/float-функций
/// в большие выражения исчерпывает пул (проверено на raytracer/http_server).
fn auto_ok(f: &FnDef, all: &BTreeMap<String, FnDef>) -> bool {
    if stmt_cost(&f.body) > MAX_INLINE_STMTS {
        return false;
    }
    let int_only = |t: Ty| matches!(t, Ty::I64 | Ty::U64);
    if !f.params.iter().all(|p| int_only(p.ty)) || !(f.ret == Ty::Void || int_only(f.ret)) {
        return false;
    }
    let mut rets = Vec::new();
    collect_rets(&f.body, &mut rets);
    let last_is_ret = matches!(f.body.last(), Some(Stmt::Ret { .. }));
    if rets.len() > 1 || (!rets.is_empty() && !last_is_ret) {
        return false;
    }
    let mut callees = Vec::new();
    collect_callees_stmts(&f.body, &mut callees);
    if callees.iter().any(|c| c == "thread.spawn") {
        return false;
    }
    // `alloc_aligned` — статический буфер на синтаксическое место вызова.
    // Встраивание размножает место вызова и, значит, буфер: два вызова
    // одной функции с `alloc_aligned` перестали бы делить память. Такие
    // функции не встраиваем (семантика важнее скорости).
    if body_uses_alloc(&f.body) {
        return false;
    }
    let mut seen = BTreeSet::new();
    seen.insert(f.name.clone());
    !reaches(&f.name, &f.name, all, &mut seen)
}

fn collect_rets(body: &[Stmt], out: &mut Vec<Span>) {
    for s in body {
        match s {
            Stmt::Ret { span, .. } => out.push(*span),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_rets(then_body, out);
                if let Some(e) = else_body {
                    collect_rets(e, out);
                }
            }
            Stmt::While { body, .. } => collect_rets(body, out),
            _ => {}
        }
    }
}

fn collect_callees_expr(e: &Expr, out: &mut Vec<String>) {
    if let Expr::Call { op, args, .. } = e {
        if op == "call" {
            if let Some(Expr::Ident { name, .. }) = args.first() {
                out.push(name.clone());
            }
        }
        for a in args {
            collect_callees_expr(a, out);
        }
    }
}

fn collect_callees_stmts(body: &[Stmt], out: &mut Vec<String>) {
    for s in body {
        match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => collect_callees_expr(value, out),
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    collect_callees_expr(v, out);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                collect_callees_expr(cond, out);
                collect_callees_stmts(then_body, out);
                if let Some(e) = else_body {
                    collect_callees_stmts(e, out);
                }
            }
            Stmt::While { cond, body, .. } => {
                collect_callees_expr(cond, out);
                collect_callees_stmts(body, out);
            }
            Stmt::Expr(e) => collect_callees_expr(e, out),
        }
    }
}

/// Достижима ли `start` из `node` по графу вызовов (DFS).
fn reaches(
    start: &str,
    node: &str,
    table: &BTreeMap<String, FnDef>,
    seen: &mut BTreeSet<String>,
) -> bool {
    let Some(f) = table.get(node) else {
        return false;
    };
    let mut callees = Vec::new();
    collect_callees_stmts(&f.body, &mut callees);
    for c in callees {
        if c == start {
            return true;
        }
        if table.contains_key(&c) && seen.insert(c.clone()) && reaches(start, &c, table, seen) {
            return true;
        }
    }
    false
}

/// Имена воркеров, переданных в `thread.spawn`: их тела нельзя встраивать
/// (spawn ищет функцию по имени символа в рантайме).
fn collect_spawned(prog: &Program) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for f in &prog.fns {
        collect_spawned_stmts(&f.body, &mut out);
    }
    out
}

fn collect_spawned_stmts(body: &[Stmt], out: &mut BTreeSet<String>) {
    for s in body {
        match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => collect_spawned_expr(value, out),
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    collect_spawned_expr(v, out);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                collect_spawned_expr(cond, out);
                collect_spawned_stmts(then_body, out);
                if let Some(e) = else_body {
                    collect_spawned_stmts(e, out);
                }
            }
            Stmt::While { cond, body, .. } => {
                collect_spawned_expr(cond, out);
                collect_spawned_stmts(body, out);
            }
            Stmt::Expr(e) => collect_spawned_expr(e, out),
        }
    }
}

fn collect_spawned_expr(e: &Expr, out: &mut BTreeSet<String>) {
    if let Expr::Call { op, args, .. } = e {
        if op == "thread.spawn" {
            for a in args.iter().skip(1) {
                if let Expr::Ident { name, .. } = a {
                    out.insert(name.clone());
                }
            }
        }
        for a in args {
            collect_spawned_expr(a, out);
        }
    }
}

/// Все имена функций, на которые остались вызовы в программе.
fn collect_all_callees(prog: &Program) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for f in &prog.fns {
        let mut callees = Vec::new();
        collect_callees_stmts(&f.body, &mut callees);
        out.extend(callees);
    }
    out
}
