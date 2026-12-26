//! Встраивание функций на уровне типизированного IR (этап 58, E58-04).
//!
//! Заменяет AST-проход `inline` на пути `--ir`: модуль строится из AST после
//! `sema`/`vectorize` (без AST-инлайна), затем проход раскрывает вызовы
//! `Rvalue::Call` в самом IR. Правила те же, что у AST-версии:
//! 1. явные `(inline fn ...)` (`Func::inline`) встраиваются всегда и
//!    удаляются из модуля (sema уже проверил: один `ret`, без `alloc_aligned`,
//!    без рекурсии, не `_start`, не воркер);
//! 2. автоинлайнинг малых функций (отключается `--no-inline`): кандидаты —
//!    не `_start`, не воркеры `thread.spawn`, не рекурсивные (в т. ч.
//!    косвенно), без `thread.spawn`/`alloc_aligned`, с целочисленной
//!    сигнатурой (`i64`/`u64` параметры; возврат `void`/`i64`/`u64`), не
//!    более одного `ret` и оценкой размера тела `body_cost ≤
//!    MAX_INLINE_STMTS`; рост вызывающей функции ограничен бюджетом
//!    `INLINE_GROWTH_NUM ×` от её исходной оценки.
//!
//! Раскрытие устроено без копирования AST: слоты и блоки вызываемой функции
//! клонируются в вызывающую с префиксом `__inl_<id>_` (id монотонен на весь
//! прогон), параметры получают копии фактических аргументов, `Term::Ret`
//! заменяется копией возврата в приёмник вызова и переходом в блок
//! продолжения (инструкции после вызова). Блоки, ставшие недостижимыми
//! (вызов функции, которая не возвращает управление), удаляются с
//! перенумерацией.
//!
//! Все обходы детерминированы (`BTreeMap`/`BTreeSet`, порядок блоков и
//! инструкций), новых типов и семантики не вводится.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::Ty;
use crate::ir::block::{Block, BlockId, Term, reachable};
use crate::ir::inst::{Inst, InstKind, Operand, Rvalue, Slot, SlotId, SlotKind};
use crate::ir::{Func, Module};

/// Максимальный размер тела автовстраиваемой функции (оценка в операторах).
const MAX_INLINE_STMTS: usize = 20;

/// Рост тела вызывающей функции при автоинлайнинге не более чем
/// `INLINE_GROWTH_NUM ×` от исходной оценки.
const INLINE_GROWTH_NUM: isize = 2;

pub struct Options {
    /// Автоинлайнинг малых функций (по умолчанию включён; `--no-inline`).
    pub auto_inline: bool,
}

/// Стабильный идентификатор прохода инлайна в объяснениях (этап 51, E51-01).
pub const PASS_INLINE: &str = "inline";

/// Сайт встраивания (этап 51, E51-01): вызывающая функция, `span` вызова в
/// исходнике, имя встраиваемой функции и вид встраивания (`explicit`/`auto`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineSite {
    pub function: String,
    pub span: crate::ast::Span,
    pub callee: String,
    pub kind: &'static str,
}

/// Раскрыть встраиваемые вызовы в модуле; возвращает число раскрытий.
pub fn run(module: &mut Module, opts: Options) -> usize {
    run_impl(module, opts, false).0
}

/// То же, что [`run`], плюс журнал сайтов встраивания в порядке обхода
/// (этап 51, E51-01): `sites.len()` равен возвращаемому числу раскрытий.
/// При `log = false` журнал не собирается (никаких лишних аллокаций).
pub fn run_logged(module: &mut Module, opts: Options) -> (usize, Vec<InlineSite>) {
    run_impl(module, opts, true)
}

fn run_impl(module: &mut Module, opts: Options, log: bool) -> (usize, Vec<InlineSite>) {
    let mut counter = 0usize;
    let mut expanded = 0usize;
    let mut sites: Vec<InlineSite> = Vec::new();

    // Фаза 1: явные `inline fn`. Вложенные вызовы раскрываются за несколько
    // проходов; рекурсия запрещена sema.
    let explicit: BTreeMap<String, Func> = module
        .fns
        .iter()
        .filter(|f| f.inline)
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    if !explicit.is_empty() {
        let n_explicit = explicit.len();
        let mut inl = Inliner {
            explicit,
            auto: BTreeMap::new(),
            auto_expanded: BTreeSet::new(),
            remaining: BTreeMap::new(),
            cur_fn: String::new(),
            counter,
            changed: false,
            log_sites: log,
            sites: Vec::new(),
        };
        let max_passes = n_explicit + 2;
        for f in module.fns.iter_mut() {
            inl.cur_fn = f.name.clone();
            for _ in 0..max_passes {
                inl.changed = false;
                inl.rewrite_func(f);
                prune_unreachable(f);
                if !inl.changed {
                    break;
                }
            }
        }
        expanded += inl.counter;
        counter = inl.counter;
        if log {
            sites.append(&mut inl.sites);
        }
        module.fns.retain(|f| !f.inline);
    }

    if !opts.auto_inline || module.fns.len() < 2 {
        return (expanded, sites);
    }

    // Фаза 2: автоинлайнинг малых функций.
    let spawned = collect_spawned(module);
    let remaining: BTreeMap<String, isize> = module
        .fns
        .iter()
        .map(|f| (f.name.clone(), INLINE_GROWTH_NUM * body_cost(f) as isize))
        .collect();
    let all: BTreeMap<String, Func> = module
        .fns
        .iter()
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let auto: BTreeMap<String, Func> = module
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
            explicit: BTreeMap::new(),
            auto,
            auto_expanded: BTreeSet::new(),
            remaining,
            cur_fn: String::new(),
            counter,
            changed: false,
            log_sites: log,
            sites: Vec::new(),
        };
        let max_passes = inl.auto.len() + 2;
        for f in module.fns.iter_mut() {
            inl.cur_fn = f.name.clone();
            for _ in 0..max_passes {
                inl.changed = false;
                inl.rewrite_func(f);
                prune_unreachable(f);
                if !inl.changed {
                    break;
                }
            }
        }
        counter = inl.counter;
        auto_expanded = inl.auto_expanded;
        expanded += counter - before;
        if log {
            sites.append(&mut inl.sites);
        }
    }

    // Удаляем тела автоинлайннутых функций, у которых не осталось вызовов.
    let called = collect_all_callees(module);
    module
        .fns
        .retain(|f| !auto_expanded.contains(&f.name) || called.contains(&f.name));

    (expanded, sites)
}

struct Inliner {
    explicit: BTreeMap<String, Func>,
    auto: BTreeMap<String, Func>,
    auto_expanded: BTreeSet<String>,
    remaining: BTreeMap<String, isize>,
    cur_fn: String,
    counter: usize,
    changed: bool,
    log_sites: bool,
    sites: Vec<InlineSite>,
}

impl Inliner {
    /// Кого можно встроить в текущей функции: явный `inline fn` (всегда) или
    /// авто-кандидат при достаточном бюджете роста.
    fn callee(&mut self, name: &str) -> Option<Func> {
        if let Some(f) = self.explicit.get(name) {
            return Some(f.clone());
        }
        let f = self.auto.get(name)?.clone();
        let cost = body_cost(&f) as isize + f.params.len() as isize;
        let left = self.remaining.get(&self.cur_fn).copied().unwrap_or(0);
        if left < cost {
            return None;
        }
        let spent = (cost - 1).max(0);
        if let Some(slot) = self.remaining.get_mut(&self.cur_fn) {
            *slot -= spent;
        }
        self.auto_expanded.insert(name.to_string());
        Some(f)
    }

    /// Раскрывает все встраиваемые вызовы в функции за один обход блоков
    /// (новые блоки дописываются в конец и тоже просматриваются).
    fn rewrite_func(&mut self, f: &mut Func) {
        let mut bi = 0usize;
        while bi < f.blocks.len() {
            let mut ii = 0usize;
            while ii < f.blocks[bi].insts.len() {
                let call = {
                    let inst = &f.blocks[bi].insts[ii];
                    match &inst.kind {
                        InstKind::Assign {
                            dst,
                            value: Rvalue::Call { callee, args },
                        } => Some((Some(*dst), callee.clone(), args.clone(), inst.span)),
                        InstKind::Eval {
                            value: Rvalue::Call { callee, args },
                        } => Some((None, callee.clone(), args.clone(), inst.span)),
                        _ => None,
                    }
                };
                let Some((dst, name, args, span)) = call else {
                    ii += 1;
                    continue;
                };
                let explicit = self.explicit.contains_key(&name);
                let Some(callee) = self.callee(&name) else {
                    ii += 1;
                    continue;
                };
                self.inline_call(f, bi, ii, &callee, dst, &args, span);
                if self.log_sites {
                    self.sites.push(InlineSite {
                        function: self.cur_fn.clone(),
                        span,
                        callee: name,
                        kind: if explicit { "explicit" } else { "auto" },
                    });
                }
                self.changed = true;
                // Блок разрезан: префикс завершается переходом в копию
                // вызываемой функции, хвост ушёл в блок продолжения.
                break;
            }
            bi += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn inline_call(
        &mut self,
        f: &mut Func,
        bid: usize,
        idx: usize,
        callee: &Func,
        dst: Option<SlotId>,
        args: &[Operand],
        span: crate::ast::Span,
    ) {
        let id = self.counter;
        self.counter += 1;
        let pfx = format!("__inl_{id}_");

        // Слоты вызываемой функции получают новые id в вызывающей.
        let mut slot_map: Vec<SlotId> = Vec::with_capacity(callee.slots.len());
        for slot in &callee.slots {
            let new_id = SlotId(f.slots.len());
            let kind = match slot.kind {
                SlotKind::Temp => SlotKind::Temp,
                SlotKind::Param | SlotKind::Local => SlotKind::Local,
            };
            f.slots.push(Slot {
                id: new_id,
                name: format!("{pfx}{}", slot.name),
                ty: slot.ty,
                kind,
                span: slot.span,
            });
            slot_map.push(new_id);
        }

        // Новые id блоков: копии блоков вызываемой функции, затем продолжение.
        let first_new = f.blocks.len();
        let mut block_map: BTreeMap<BlockId, BlockId> = BTreeMap::new();
        for (index, block) in callee.blocks.iter().enumerate() {
            block_map.insert(block.id, BlockId(first_new + index));
        }
        let cont_id = BlockId(first_new + callee.blocks.len());

        // Привязка фактических аргументов к клонам параметров.
        let old_term = f.blocks[bid].term.clone();
        f.blocks[bid].insts.remove(idx);
        let tail = f.blocks[bid].insts.split_off(idx);
        for (param, arg) in callee.params.iter().zip(args.iter()) {
            let dst_slot = slot_map[param.0];
            let value = match arg {
                Operand::Slot(slot) => Rvalue::Copy(*slot),
                Operand::Const(c) => Rvalue::Const(c.clone()),
            };
            f.blocks[bid].insts.push(Inst {
                kind: InstKind::Assign {
                    dst: dst_slot,
                    value,
                },
                span,
                stmt_span: None,
                arg_spans: Vec::new(),
            });
        }
        f.blocks[bid].term = Term::Jump {
            target: block_map[&callee.entry],
            span,
        };

        // Копии блоков тела с заменой слотов/блоков и возврата.
        for (index, block) in callee.blocks.iter().enumerate() {
            let new_id = BlockId(first_new + index);
            let mut insts: Vec<Inst> = block
                .insts
                .iter()
                .map(|inst| remap_inst(inst, &slot_map))
                .collect();
            let term = match &block.term {
                Term::Jump { target, span } => Term::Jump {
                    target: block_map[target],
                    span: *span,
                },
                Term::Branch {
                    cond,
                    then_bb,
                    else_bb,
                    span,
                } => Term::Branch {
                    cond: remap_operand(cond, &slot_map),
                    then_bb: block_map[then_bb],
                    else_bb: block_map[else_bb],
                    span: *span,
                },
                Term::Ret { value, span } => {
                    if let (Some(dst_slot), Some(val)) = (dst, value) {
                        let value = match remap_operand(val, &slot_map) {
                            Operand::Slot(slot) => Rvalue::Copy(slot),
                            Operand::Const(c) => Rvalue::Const(c),
                        };
                        insts.push(Inst {
                            kind: InstKind::Assign {
                                dst: dst_slot,
                                value,
                            },
                            span: *span,
                            stmt_span: None,
                            arg_spans: Vec::new(),
                        });
                    }
                    Term::Jump {
                        target: cont_id,
                        span: *span,
                    }
                }
                Term::Unreachable { span } => Term::Unreachable { span: *span },
            };
            debug_assert_eq!(f.blocks.len(), new_id.0);
            f.blocks.push(Block {
                id: new_id,
                label: format!("bb{}", new_id.0),
                insts,
                term,
            });
        }

        // Блок продолжения: хвост исходного блока и его терминатор.
        debug_assert_eq!(f.blocks.len(), cont_id.0);
        f.blocks.push(Block {
            id: cont_id,
            label: format!("bb{}", cont_id.0),
            insts: tail,
            term: old_term,
        });
    }
}

fn remap_operand(op: &Operand, map: &[SlotId]) -> Operand {
    match op {
        Operand::Slot(slot) => Operand::Slot(map[slot.0]),
        Operand::Const(c) => Operand::Const(c.clone()),
    }
}

fn remap_rvalue(value: &Rvalue, map: &[SlotId]) -> Rvalue {
    match value {
        Rvalue::Const(c) => Rvalue::Const(c.clone()),
        Rvalue::Copy(slot) => Rvalue::Copy(map[slot.0]),
        Rvalue::Builtin { op, args } => Rvalue::Builtin {
            op: op.clone(),
            args: args.iter().map(|a| remap_operand(a, map)).collect(),
        },
        Rvalue::Call { callee, args } => Rvalue::Call {
            callee: callee.clone(),
            args: args.iter().map(|a| remap_operand(a, map)).collect(),
        },
        Rvalue::Spawn {
            worker,
            stack_top,
            arg,
        } => Rvalue::Spawn {
            worker: worker.clone(),
            stack_top: remap_operand(stack_top, map),
            arg: remap_operand(arg, map),
        },
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => Rvalue::Select {
            cond: remap_operand(cond, map),
            then_value: remap_operand(then_value, map),
            else_value: remap_operand(else_value, map),
        },
        Rvalue::MulAddConst { x, mul, add } => Rvalue::MulAddConst {
            x: remap_operand(x, map),
            mul: *mul,
            add: *add,
        },
    }
}

fn remap_inst(inst: &Inst, map: &[SlotId]) -> Inst {
    let kind = match &inst.kind {
        InstKind::Assign { dst, value } => InstKind::Assign {
            dst: map[dst.0],
            value: remap_rvalue(value, map),
        },
        InstKind::Eval { value } => InstKind::Eval {
            value: remap_rvalue(value, map),
        },
    };
    Inst {
        kind,
        span: inst.span,
        stmt_span: inst.stmt_span,
        arg_spans: inst.arg_spans.clone(),
    }
}

fn remap_term(term: &Term, map: &BTreeMap<BlockId, BlockId>) -> Term {
    match term {
        Term::Jump { target, span } => Term::Jump {
            target: map[target],
            span: *span,
        },
        Term::Branch {
            cond,
            then_bb,
            else_bb,
            span,
        } => Term::Branch {
            cond: cond.clone(),
            then_bb: map[then_bb],
            else_bb: map[else_bb],
            span: *span,
        },
        other => other.clone(),
    }
}

/// Удаляет блоки, недостижимые из точки входа (например, продолжение после
/// вызова функции, которая не возвращает управление), и плотно перенумерует
/// оставшиеся.
fn prune_unreachable(f: &mut Func) {
    let live = reachable(&f.blocks, f.entry);
    if live.len() == f.blocks.len() {
        return;
    }
    let old = std::mem::take(&mut f.blocks);
    let mut map: BTreeMap<BlockId, BlockId> = BTreeMap::new();
    let mut kept: Vec<Block> = Vec::with_capacity(live.len());
    for block in old {
        if live.contains(&block.id) {
            let new_id = BlockId(kept.len());
            map.insert(block.id, new_id);
            kept.push(block);
        }
    }
    for block in &mut kept {
        let new_id = map[&block.id];
        block.id = new_id;
        block.label = format!("bb{}", new_id.0);
        block.term = remap_term(&block.term, &map);
    }
    f.entry = map[&f.entry];
    f.blocks = kept;
}

/// Оценка размера тела в «операторах» (аналог `stmt_cost` AST-версии):
/// присваивания локальным слотам/параметрам, `Eval`, `Branch` и `Ret`.
/// Присваивания временным слотам — часть выражения, не оператор.
fn body_cost(f: &Func) -> usize {
    let mut cost = 0usize;
    for block in &f.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Assign { dst, .. } => {
                    if f.slots.get(dst.0).is_some_and(|s| s.kind != SlotKind::Temp) {
                        cost += 1;
                    }
                }
                InstKind::Eval { .. } => cost += 1,
            }
        }
        match &block.term {
            Term::Branch { .. } | Term::Ret { .. } => cost += 1,
            Term::Jump { .. } | Term::Unreachable { .. } => {}
        }
    }
    cost
}

fn each_rvalue<'a>(f: &'a Func, mut visit: impl FnMut(&'a Rvalue)) {
    for block in &f.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Assign { value, .. } | InstKind::Eval { value } => visit(value),
            }
        }
    }
}

fn uses_alloc(f: &Func) -> bool {
    let mut found = false;
    each_rvalue(f, |value| {
        if matches!(value, Rvalue::Builtin { op, .. } if op == "alloc_aligned") {
            found = true;
        }
    });
    found
}

fn has_spawn(f: &Func) -> bool {
    let mut found = false;
    each_rvalue(f, |value| {
        if matches!(value, Rvalue::Spawn { .. }) {
            found = true;
        }
    });
    found
}

fn callees_of(f: &Func) -> Vec<String> {
    let mut out = Vec::new();
    each_rvalue(f, |value| {
        if let Rvalue::Call { callee, .. } = value {
            out.push(callee.clone());
        }
    });
    out
}

/// Пригодна ли функция к автоинлайнингу (те же правила, что у AST-версии,
/// но оценка размера и число `ret` считаются по IR).
fn auto_ok(f: &Func, all: &BTreeMap<String, Func>) -> bool {
    if body_cost(f) > MAX_INLINE_STMTS {
        return false;
    }
    let int_only = |t: Ty| matches!(t, Ty::I64 | Ty::U64);
    if !f
        .params
        .iter()
        .all(|p| f.slots.get(p.0).is_some_and(|s| int_only(s.ty)))
    {
        return false;
    }
    if !(f.ret == Ty::Void || int_only(f.ret)) {
        return false;
    }
    let rets = f
        .blocks
        .iter()
        .filter(|b| matches!(b.term, Term::Ret { .. }))
        .count();
    if rets > 1 {
        return false;
    }
    if has_spawn(f) || uses_alloc(f) {
        return false;
    }
    !reaches_self(&f.name, all)
}

/// Достижима ли функция `start` из неё самой по графу вызовов.
fn reaches_self(start: &str, all: &BTreeMap<String, Func>) -> bool {
    let Some(root) = all.get(start) else {
        return false;
    };
    let mut stack = callees_of(root);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    while let Some(node) = stack.pop() {
        if node == start {
            return true;
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        if let Some(f) = all.get(&node) {
            stack.extend(callees_of(f));
        }
    }
    false
}

fn collect_spawned(module: &Module) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for f in &module.fns {
        each_rvalue(f, |value| {
            if let Rvalue::Spawn { worker, .. } = value {
                out.insert(worker.clone());
            }
        });
    }
    out
}

fn collect_all_callees(module: &Module) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for f in &module.fns {
        for c in callees_of(f) {
            out.insert(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{build, dump, verify};
    use crate::target;
    use crate::{lexer, parser, sema};

    fn parse(src: &str) -> crate::ast::Program {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        prog
    }

    fn build_module(src: &str) -> Module {
        let module = build(&parse(src)).expect("build");
        verify(&module, target::active()).expect("verify");
        module
    }

    const SAMPLE: &str = "(fn add3 ((a i64) (b i64) (c i64)) i64\n\
        (ret (i64.add (i64.add a b) c)))\n\
        (inline fn sq ((x i64)) i64 (ret (i64.mul x x)))\n\
        (fn _start () void\n\
          (print.i64 (call add3 1 2 3))\n\
          (print.i64 (call sq 7))\n\
          (sys.exit 0))\n";

    #[test]
    fn inlines_auto_and_explicit_and_removes_callees() {
        let mut module = build_module(SAMPLE);
        let expanded = run(&mut module, Options { auto_inline: true });
        assert_eq!(expanded, 2, "add3 + sq");
        verify(&module, target::active()).expect("verify после inline");
        let names: Vec<&str> = module.fns.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["_start"], "add3 и sq должны исчезнуть");
        let text = dump(&module);
        assert!(!text.contains("call add3"), "{text}");
        assert!(!text.contains("call sq"), "{text}");
        assert!(text.contains("__inl_0_"), "{text}");
        assert!(text.contains("__inl_1_"), "{text}");
    }

    #[test]
    fn run_logged_records_sites_matching_count() {
        let mut logged = build_module(SAMPLE);
        let mut plain = build_module(SAMPLE);
        let (n, sites) = run_logged(&mut logged, Options { auto_inline: true });
        let plain_n = run(&mut plain, Options { auto_inline: true });
        assert_eq!(n, plain_n, "число раскрытий не изменилось");
        assert_eq!(n, 2, "add3 + sq");
        assert_eq!(sites.len(), n, "один сайт на раскрытие");
        assert_eq!(dump(&logged), dump(&plain), "журнал не меняет IR");
        // Фаза 1 (явный inline fn) идёт раньше фазы 2 (автоинлайн).
        assert_eq!(sites[0].callee, "sq");
        assert_eq!(sites[0].kind, "explicit");
        assert_eq!(sites[0].function, "_start");
        assert_eq!(
            sites[0].span.line, 6,
            "строка (call sq 7): {:?}",
            sites[0].span
        );
        assert_eq!(sites[1].callee, "add3");
        assert_eq!(sites[1].kind, "auto");
        assert_eq!(sites[1].function, "_start");
        assert_eq!(
            sites[1].span.line, 5,
            "строка (call add3 1 2 3): {:?}",
            sites[1].span
        );
        assert!(sites[0].span.col >= 1 && sites[1].span.col >= 1);

        let mut logged = build_module(SAMPLE);
        let (n, sites) = run_logged(&mut logged, Options { auto_inline: false });
        assert_eq!(n, 1, "только явный inline fn");
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].kind, "explicit");
        assert_eq!(sites[0].callee, "sq");
    }

    #[test]
    fn no_inline_keeps_auto_calls_but_expands_explicit() {
        let mut module = build_module(SAMPLE);
        let expanded = run(&mut module, Options { auto_inline: false });
        assert_eq!(expanded, 1, "только явный inline fn");
        verify(&module, target::active()).expect("verify после inline");
        let names: Vec<&str> = module.fns.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["add3", "_start"]);
        let text = dump(&module);
        assert!(text.contains("call add3"), "{text}");
        assert!(!text.contains("call sq"), "{text}");
    }

    #[test]
    fn auto_inline_skips_recursive_alloc_large_and_non_int() {
        let src = "(fn rec ((n i64)) i64\n\
             (let (r i64) 0)\n\
             (if (i64.lt n 1) (set r 0) (else (set r (call rec (i64.sub n 1)))))\n\
             (ret r))\n\
             (fn withalloc ((x i64)) i64\n\
             (let (p ptr) (alloc_aligned 64 64))\n\
             (ret (i64.add x (load.i64 p 0))))\n\
             (fn big ((x i64)) i64\n\
             (let (a i64) 0)\n\
             (set a (i64.add a x)) (set a (i64.add a x)) (set a (i64.add a x))\n\
             (set a (i64.add a x)) (set a (i64.add a x)) (set a (i64.add a x))\n\
             (set a (i64.add a x)) (set a (i64.add a x)) (set a (i64.add a x))\n\
             (set a (i64.add a x)) (set a (i64.add a x)) (set a (i64.add a x))\n\
             (set a (i64.add a x)) (set a (i64.add a x)) (set a (i64.add a x))\n\
             (set a (i64.add a x)) (set a (i64.add a x)) (set a (i64.add a x))\n\
             (set a (i64.add a x)) (set a (i64.add a x))\n\
             (ret a))\n\
             (fn vadd ((a vec8f)) vec8f (ret (avx.add_ps a a)))\n\
             (fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (print.i64 (call rec 3))\n\
               (print.i64 (call withalloc 1))\n\
               (print.i64 (call big 1))\n\
               (let (v vec8f) (avx.load_ps p 0))\n\
               (avx.store_ps p 0 (call vadd v))\n\
               (sys.exit 0))\n";
        let mut module = build_module(src);
        let expanded = run(&mut module, Options { auto_inline: true });
        assert_eq!(expanded, 0, "ни одна функция не должна встроиться");
        verify(&module, target::active()).expect("verify после inline");
        let text = dump(&module);
        for needle in ["call rec", "call withalloc", "call big", "call vadd"] {
            assert!(text.contains(needle), "нет `{needle}`:\n{text}");
        }
    }

    #[test]
    fn recursive_inlining_is_deterministic_and_handles_nested_calls() {
        let src = "(fn leaf ((x i64)) i64 (ret (i64.add x 1)))\n\
             (fn mid ((x i64)) i64 (ret (call leaf (i64.mul x 2))))\n\
             (fn _start () void\n\
               (let (s i64) 0)\n\
               (let (i i64) 0)\n\
               (while (i64.lt i 4)\n\
                 (set s (i64.add s (call mid i)))\n\
                 (set i (i64.add i 1)))\n\
               (print.i64 s)\n\
               (sys.exit 0))\n";
        let first = {
            let mut module = build_module(src);
            let n = run(&mut module, Options { auto_inline: true });
            verify(&module, target::active()).expect("verify");
            (n, dump(&module))
        };
        let second = {
            let mut module = build_module(src);
            let n = run(&mut module, Options { auto_inline: true });
            verify(&module, target::active()).expect("verify");
            (n, dump(&module))
        };
        assert_eq!(first, second, "инлайн недетерминирован");
        assert!(first.0 >= 3, "mid + leaf + вложенный leaf: {}", first.0);
        assert!(!first.1.contains("call "), "{}", first.1);
        assert!(first.1.contains("__inl_"), "{}", first.1);
    }
}
