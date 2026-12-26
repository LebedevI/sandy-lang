//! Понижение типизированного IR → NASM (x86-64), этап 58.
//!
//! Вход — `ir::Module` (после `sema` → IR-инлайн → IR-векторизация и
//! верификатора), выход — `.asm`: заголовок, `.text` с функциями,
//! рантайм-хелперы [`Codegen::emit_runtime`], данные [`Codegen::emit_data`] и
//! `.note.GNU-stack`.
//!
//! E58-02…E58-05: базовая эмиссия операций (`Codegen::eval_op`), блоки
//! `__ir_bb_<fn>_<id>`, слоты в кадре `[rbp-N]`.
//!
//! E58-07: качество кода доведено до уровня прежнего AST-кодогена (он удалён)
//! без изменения IR:
//! * **свёртка временных слотов** — одно-определённый слот с единственным
//!   использованием в том же блоке не эмитится отдельной инструкцией, а
//!   встраивается выражением в потребителя (загрузки — только если между
//!   определением и использованием нет обращений к памяти/вызовов);
//! * **продвижение слотов в регистры** — горячие слоты (вес по числу
//!   обращений × глубина цикла) занимают постоянные регистры пула на всю
//!   функцию; операнды и результат читаются/пишутся прямо в них, вызовы и
//!   syscall'ы сохраняют/восстанавливают весь занятый пул;
//! * **нулевые аккумуляторы** — `acc = broadcast(0); acc = add(acc, X)` без
//!   чтения `acc` между ними: broadcast убирается, первое сложение берёт
//!   общий нулевой вектор (инициализируется `vxorps` в прологе);
//! * **чётность Коллатца** — `select ((x & 1) == 0) ? (x >> 1) : f(x)`
//!   понижается в `shr x, 1; cmovc x, ro` (как прежний `gen_cmov_select`);
//! * **отложенный инкремент** счётчика цикла делает IR-проход
//!   `ir::opt::defer_latch_increment`.
//!
//! Поэтому старые AST-копии оптимизаций (`zero_add_arms`, `cmov_rombus`,
//! `mul_scale`, `vec_swap`, `left_spine_only`, `int_pure`,
//! `try_deferred_increment`, `peephole`) не нужны и удалены.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::{Cls, Codegen, CodegenConfig, CodegenError, align_up, cls_of, codegen_error_reason};
use crate::ast::{Expr, Span, Ty};
use crate::backend::x86_64::abi::{ARG_REGS, XMM_REGS};
use crate::ir::block::reachable;
use crate::ir::{self, BlockId, Const, ConstValue, Inst, InstKind, Operand, Rvalue, SlotId, Term};
use crate::sema;

/// Ключ слота IR в таблице слотов кадра кодогена (уникален в функции).
fn slot_key(id: SlotId) -> String {
    format!("__ir_slot_{}", id.0)
}

/// Метка базового блока в `.asm` (не локальная для NASM: внутри функции
/// эмитируются и служебные метки `lbl_*`, которые сменили бы область `.L`).
fn block_label(fn_index: usize, id: BlockId) -> String {
    format!("__ir_bb_{fn_index}_{}", id.0)
}

/// Имя синтетического нулевого векторного слота для типа `ty`.
fn zero_key(ty: Ty) -> String {
    format!("__ir_zero_{ty:?}")
}

/// Пределы продвижения слотов в регистры: пул 9 GPR / 16 XMM-YMM, остальное
/// остаётся скретч-регистрами для эмиссии выражений. Если функции не хватает
/// скретч-регистров, `generate_ir` повторяет её с меньшими пределами.
const CAP_SCHEDULE: &[(usize, usize)] = &[
    (5, 10),
    (4, 9),
    (3, 8),
    (2, 7),
    (1, 6),
    (0, 5),
    (0, 3),
    (0, 0),
];

// ---------- анализ функции перед понижением ----------

fn slot_ty(f: &ir::Func, id: SlotId) -> Ty {
    f.slots.get(id.0).map(|s| s.ty).unwrap_or(Ty::Void)
}

fn operand_slot(op: &Operand, out: &mut Vec<SlotId>) {
    if let Operand::Slot(id) = op {
        out.push(*id);
    }
}

fn rvalue_operand_slots(value: &Rvalue, out: &mut Vec<SlotId>) {
    match value {
        Rvalue::Const(_) => {}
        Rvalue::Copy(src) => out.push(*src),
        Rvalue::Builtin { args, .. } | Rvalue::Call { args, .. } => {
            for arg in args {
                operand_slot(arg, out);
            }
        }
        Rvalue::Spawn { stack_top, arg, .. } => {
            operand_slot(stack_top, out);
            operand_slot(arg, out);
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            operand_slot(cond, out);
            operand_slot(then_value, out);
            operand_slot(else_value, out);
        }
        Rvalue::MulAddConst { x, .. } => operand_slot(x, out),
    }
}

fn term_slots(term: &Term, out: &mut Vec<SlotId>) {
    match term {
        Term::Branch { cond, .. } => operand_slot(cond, out),
        Term::Ret {
            value: Some(op), ..
        } => operand_slot(op, out),
        _ => {}
    }
}

fn const_expr(c: &Const, span: Span) -> Expr {
    match &c.value {
        ConstValue::Int(value) => Expr::Int {
            value: *value,
            span,
        },
        ConstValue::Float(value) => Expr::Float {
            value: *value,
            span,
        },
        ConstValue::Float32(value) => Expr::Float32 {
            value: *value,
            span,
        },
        ConstValue::Str(value) => Expr::Str {
            value: value.clone(),
            span,
        },
    }
}

fn expr_mentions_name(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Ident { name: n, .. } => n == name,
        Expr::Call { args, .. } => args.iter().any(|a| expr_mentions_name(a, name)),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FoldKind {
    Pure,
    Load,
}

fn builtin_fold_class(op: &str) -> Option<FoldKind> {
    if op.starts_with("store.")
        || op.starts_with("vec.")
        || op.starts_with("print.")
        || op.starts_with("sys.")
        || op.starts_with("atomic.")
        || op.starts_with("cpu.")
        || op.starts_with("thread.")
        || op == "time.now_ns"
        || op == "alloc_aligned"
    {
        return None;
    }
    if op == "i64.div" || op == "i64.rem" {
        return None;
    }
    if matches!(
        op,
        "load.i64"
            | "load.f64"
            | "load.f32"
            | "load.u8"
            | "load.u16"
            | "load.u32"
            | "load.ptr"
            | "avx.load_ps"
            | "avx.load_pd"
            | "sse.load_ps"
            | "sse.load_epi32"
    ) {
        return Some(FoldKind::Load);
    }
    Some(FoldKind::Pure)
}

fn value_fold_class(value: &Rvalue) -> Option<FoldKind> {
    match value {
        Rvalue::Const(_) | Rvalue::Copy(_) => Some(FoldKind::Pure),
        Rvalue::Builtin { op, .. } => builtin_fold_class(op),
        Rvalue::Call { .. } | Rvalue::Spawn { .. } => None,
        Rvalue::Select { .. } | Rvalue::MulAddConst { .. } => None,
    }
}

/// Может ли инструкция обращаться к памяти/иметь эффекты (барьер для свёртки
/// загрузок).
fn is_mem_barrier(inst: &Inst) -> bool {
    match &inst.kind {
        InstKind::Eval { .. } => true,
        InstKind::Assign { value, .. } => match value {
            Rvalue::Call { .. } | Rvalue::Spawn { .. } => true,
            Rvalue::Builtin { op, .. } => {
                op.starts_with("store.")
                    || op.starts_with("atomic.")
                    || op.starts_with("sys.")
                    || op.starts_with("print.")
                    || op.starts_with("thread.")
                    || op == "alloc_aligned"
            }
            _ => false,
        },
    }
}

/// Одно-определённый слот с единственным использованием в том же блоке:
/// значение встраивается выражением в потребителя.
#[derive(Clone)]
struct FoldDef {
    expr: Expr,
    ops: Vec<SlotId>,
    /// Всё дерево — чистые нетрапящие операции (без загрузок/вызовов).
    pure: bool,
}

struct ZeroCandidate {
    block: usize,
    init: usize,
    add: usize,
    acc: SlotId,
    ty: Ty,
}

struct ParityCandidate {
    block: usize,
    select: usize,
    dst: SlotId,
    shift_then: bool,
    cond_is_eq: bool,
    other: Operand,
    other_def: Option<usize>,
    skip: Vec<usize>,
}

struct Analysis {
    fold: Vec<BTreeMap<SlotId, FoldDef>>,
    skip_fold: Vec<BTreeSet<usize>>,
    skip_dead: Vec<BTreeSet<usize>>,
    zero_candidates: Vec<ZeroCandidate>,
    parity_candidates: Vec<ParityCandidate>,
    zero_widths: BTreeSet<bool>,
    promoted: Vec<SlotId>,
}

fn rvalue_is_zero(value: &Rvalue, known: &BTreeSet<SlotId>) -> bool {
    fn operand_zero(op: &Operand, known: &BTreeSet<SlotId>) -> bool {
        match op {
            Operand::Const(c) => const_is_zero(c),
            Operand::Slot(id) => known.contains(id),
        }
    }
    match value {
        Rvalue::Const(c) => const_is_zero(c),
        Rvalue::Copy(src) => known.contains(src),
        Rvalue::Builtin { op, args } => {
            matches!(
                op.as_str(),
                "i64.to_f32" | "i64.to_f64" | "f64.to_f32" | "f32.to_f64"
            ) && args.len() == 1
                && operand_zero(&args[0], known)
        }
        _ => false,
    }
}

fn const_is_zero(c: &Const) -> bool {
    match &c.value {
        ConstValue::Int(v) => *v == 0,
        ConstValue::Float(v) => v.to_bits() == 0,
        ConstValue::Float32(v) => v.to_bits() == 0,
        ConstValue::Str(_) => false,
    }
}

fn slot_mentions_rec(
    slot: SlotId,
    target: SlotId,
    fold: &BTreeMap<SlotId, FoldDef>,
    seen: &mut BTreeSet<SlotId>,
) -> bool {
    if slot == target {
        return true;
    }
    if !seen.insert(slot) {
        return false;
    }
    match fold.get(&slot) {
        Some(def) => def
            .ops
            .iter()
            .any(|op| slot_mentions_rec(*op, target, fold, seen)),
        None => false,
    }
}

fn operand_mentions_rec(op: &Operand, target: SlotId, fold: &BTreeMap<SlotId, FoldDef>) -> bool {
    match op {
        Operand::Const(_) => false,
        Operand::Slot(s) => {
            let mut seen = BTreeSet::new();
            slot_mentions_rec(*s, target, fold, &mut seen)
        }
    }
}

/// Все реально читаемые слоты операнда (раскрывая свёрнутые определения).
fn collect_refs_slot(slot: SlotId, fold: &BTreeMap<SlotId, FoldDef>, out: &mut Vec<SlotId>) {
    match fold.get(&slot) {
        Some(def) => {
            for o in &def.ops {
                collect_refs_slot(*o, fold, out);
            }
        }
        None => out.push(slot),
    }
}

fn operand_tree_pure(op: &Operand, fold: &BTreeMap<SlotId, FoldDef>) -> bool {
    match op {
        Operand::Const(_) => true,
        Operand::Slot(s) => fold.get(s).is_none_or(|d| d.pure),
    }
}

fn value_tree_pure(value: &Rvalue, fold: &BTreeMap<SlotId, FoldDef>) -> bool {
    match value {
        Rvalue::Const(_) => true,
        Rvalue::Copy(src) => fold.get(src).is_none_or(|d| d.pure),
        Rvalue::Builtin { op, args } => {
            builtin_fold_class(op) == Some(FoldKind::Pure)
                && args.iter().all(|a| operand_tree_pure(a, fold))
        }
        _ => false,
    }
}

fn collect_refs_slot_set(
    slot: SlotId,
    fold: &BTreeMap<SlotId, FoldDef>,
    out: &mut BTreeSet<SlotId>,
) {
    match fold.get(&slot) {
        Some(def) => {
            for o in &def.ops {
                collect_refs_slot_set(*o, fold, out);
            }
        }
        None => {
            out.insert(slot);
        }
    }
}

fn inst_mentions_slot(inst: &Inst, target: SlotId, fold: &BTreeMap<SlotId, FoldDef>) -> bool {
    match &inst.kind {
        InstKind::Assign { dst, value } => {
            if *dst == target {
                return true;
            }
            let mut slots = Vec::new();
            rvalue_operand_slots(value, &mut slots);
            slots
                .iter()
                .any(|s| slot_mentions_rec(*s, target, fold, &mut BTreeSet::new()))
        }
        InstKind::Eval { value } => {
            let mut slots = Vec::new();
            rvalue_operand_slots(value, &mut slots);
            slots
                .iter()
                .any(|s| slot_mentions_rec(*s, target, fold, &mut BTreeSet::new()))
        }
    }
}

/// Глубина вложенности естественных циклов для каждого блока (вес продвижения).
fn loop_depths(f: &ir::Func) -> Vec<usize> {
    use crate::ir::block::predecessors;
    let n = f.blocks.len();
    let mut depths = vec![0usize; n];
    // Доминаторы (итеративно, как в `ir::opt`).
    let reach = reachable(&f.blocks, f.entry);
    let mut dom: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for b in &f.blocks {
        if !reach.contains(&b.id) {
            continue;
        }
        if b.id == f.entry {
            dom[b.id.0].insert(b.id.0);
        } else {
            for other in &f.blocks {
                if reach.contains(&other.id) {
                    dom[b.id.0].insert(other.id.0);
                }
            }
        }
    }
    let preds = predecessors(&f.blocks);
    loop {
        let mut changed = false;
        for b in &f.blocks {
            if !reach.contains(&b.id) || b.id == f.entry {
                continue;
            }
            let mut new: Option<BTreeSet<usize>> = None;
            if let Some(ps) = preds.get(&b.id) {
                for p in ps {
                    if !reach.contains(p) {
                        continue;
                    }
                    new = Some(match new {
                        None => dom[p.0].clone(),
                        Some(cur) => cur.intersection(&dom[p.0]).copied().collect(),
                    });
                }
            }
            let mut new = new.unwrap_or_default();
            new.insert(b.id.0);
            if new != dom[b.id.0] {
                dom[b.id.0] = new;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut loops: Vec<BTreeSet<BlockId>> = Vec::new();
    for b in &f.blocks {
        if !reach.contains(&b.id) {
            continue;
        }
        for succ in b.successors() {
            if dom[b.id.0].contains(&succ.0) && succ != b.id {
                let mut set = BTreeSet::new();
                set.insert(succ);
                set.insert(b.id);
                let mut work = vec![b.id];
                while let Some(node) = work.pop() {
                    if let Some(ps) = preds.get(&node) {
                        for p in ps {
                            if reach.contains(p) && set.insert(*p) {
                                work.push(*p);
                            }
                        }
                    }
                }
                loops.push(set);
            }
        }
    }
    for set in loops {
        for id in set {
            if let Some(slot) = depths.get_mut(id.0) {
                *slot += 1;
            }
        }
    }
    depths
}

fn analyze(f: &ir::Func, int_max: usize, vec_max: usize) -> Analysis {
    let nblocks = f.blocks.len();
    let mut defs: BTreeMap<SlotId, Vec<(usize, usize)>> = BTreeMap::new();
    let mut uses: BTreeMap<SlotId, Vec<(usize, usize)>> = BTreeMap::new();
    for (bi, block) in f.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            match &inst.kind {
                InstKind::Assign { dst, value } => {
                    defs.entry(*dst).or_default().push((bi, ii));
                    let mut slots = Vec::new();
                    rvalue_operand_slots(value, &mut slots);
                    for s in slots {
                        uses.entry(s).or_default().push((bi, ii));
                    }
                }
                InstKind::Eval { value } => {
                    let mut slots = Vec::new();
                    rvalue_operand_slots(value, &mut slots);
                    for s in slots {
                        uses.entry(s).or_default().push((bi, ii));
                    }
                }
            }
        }
        let mut slots = Vec::new();
        term_slots(&block.term, &mut slots);
        for s in slots {
            uses.entry(s).or_default().push((bi, usize::MAX));
        }
    }

    // Слоты, про которые доказуемо известно, что они равны нулю (литерал 0,
    // конверсия нуля, копия нуля; у слота все определения нулевые).
    let mut zero_slots: BTreeSet<SlotId> = BTreeSet::new();
    loop {
        let mut changed = false;
        for (dst, locs) in &defs {
            if zero_slots.contains(dst) || locs.is_empty() {
                continue;
            }
            let mut all_zero = true;
            for (bi, ii) in locs {
                if let InstKind::Assign { value, .. } = &f.blocks[*bi].insts[*ii].kind {
                    if !rvalue_is_zero(value, &zero_slots) {
                        all_zero = false;
                        break;
                    }
                }
            }
            if all_zero {
                zero_slots.insert(*dst);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Свёртка временных слотов.
    let mut fold: Vec<BTreeMap<SlotId, FoldDef>> = vec![BTreeMap::new(); nblocks];
    let mut skip_fold: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nblocks];
    for bi in 0..nblocks {
        let len = f.blocks[bi].insts.len();
        for ii in 0..len {
            let inst = &f.blocks[bi].insts[ii];
            let InstKind::Assign { dst, value } = &inst.kind else {
                continue;
            };
            let Some(def_locs) = defs.get(dst) else {
                continue;
            };
            if def_locs.len() != 1 {
                continue;
            }
            let Some(use_locs) = uses.get(dst) else {
                continue;
            };
            if use_locs.len() != 1 {
                continue;
            }
            let (ub, up) = use_locs[0];
            if ub != bi || (up != usize::MAX && up <= ii) {
                continue;
            }
            let Some(kind) = value_fold_class(value) else {
                continue;
            };
            let end = if up == usize::MAX { len } else { up };
            if kind == FoldKind::Load
                && f.blocks[bi].insts[(ii + 1)..end].iter().any(is_mem_barrier)
            {
                continue;
            }
            let mut ops = Vec::new();
            rvalue_operand_slots(value, &mut ops);
            // Листья дерева (после раскрытия уже свёрнутых слотов) не должны
            // переписываться между определением и использованием: иначе
            // перенос выражения за запись изменит читаемое значение.
            let mut leaves: BTreeSet<SlotId> = BTreeSet::new();
            for op in &ops {
                collect_refs_slot_set(*op, &fold[bi], &mut leaves);
            }
            let clobbered = f.blocks[bi].insts[(ii + 1)..end].iter().any(
                |other| matches!(&other.kind, InstKind::Assign { dst, .. } if leaves.contains(dst)),
            );
            if clobbered {
                continue;
            }
            let expr = match value {
                Rvalue::Const(c) => const_expr(c, inst.span),
                Rvalue::Copy(src) => resolve_slot_expr(*src, &fold[bi], inst.span),
                Rvalue::Builtin { op, args } => {
                    let mut exprs = Vec::with_capacity(args.len());
                    for a in args {
                        exprs.push(resolve_operand_expr(a, &fold[bi], inst.span));
                    }
                    Expr::Call {
                        op: op.clone(),
                        args: exprs,
                        span: inst.span,
                    }
                }
                _ => continue,
            };
            let pure = match value {
                Rvalue::Const(_) => true,
                Rvalue::Copy(src) => fold[bi].get(src).is_none_or(|d| d.pure),
                Rvalue::Builtin { op, args } => {
                    builtin_fold_class(op) == Some(FoldKind::Pure)
                        && args.iter().all(|a| operand_tree_pure(a, &fold[bi]))
                }
                _ => false,
            };
            fold[bi].insert(*dst, FoldDef { expr, ops, pure });
            skip_fold[bi].insert(ii);
        }
    }

    // Мёртвые чистые присваивания (без использований).
    let mut skip_dead: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nblocks];
    for bi in 0..nblocks {
        for (ii, inst) in f.blocks[bi].insts.iter().enumerate() {
            if skip_fold[bi].contains(&ii) {
                continue;
            }
            let InstKind::Assign { dst, value } = &inst.kind else {
                continue;
            };
            let unused = uses.get(dst).is_none_or(|locs| locs.is_empty());
            if unused && value_tree_pure(value, &fold[bi]) {
                skip_dead[bi].insert(ii);
            }
        }
    }

    // Нулевые аккумуляторы: broadcast(0), затем первое упоминание — add(acc, X).
    let mut zero_candidates = Vec::new();
    for bi in 0..nblocks {
        let len = f.blocks[bi].insts.len();
        for ii in 0..len {
            if skip_fold[bi].contains(&ii) || skip_dead[bi].contains(&ii) {
                continue;
            }
            let inst = &f.blocks[bi].insts[ii];
            let InstKind::Assign { dst: acc, value } = &inst.kind else {
                continue;
            };
            let Rvalue::Builtin { op, args } = value else {
                continue;
            };
            if !matches!(
                op.as_str(),
                "avx.broadcast_ss" | "avx.broadcast_sd" | "sse.broadcast_ss"
            ) || args.len() != 1
            {
                continue;
            }
            let ty = slot_ty(f, *acc);
            if cls_of(ty) != Cls::Vec {
                continue;
            }
            let is_zero = match &args[0] {
                Operand::Const(c) => const_is_zero(c),
                Operand::Slot(s) => zero_slots.contains(s),
            };
            if !is_zero {
                continue;
            }
            let mut next = None;
            for j in (ii + 1)..len {
                if inst_mentions_slot(&f.blocks[bi].insts[j], *acc, &fold[bi]) {
                    next = Some(j);
                    break;
                }
            }
            let Some(j) = next else {
                continue;
            };
            let add_inst = &f.blocks[bi].insts[j];
            let InstKind::Assign { dst: d2, value } = &add_inst.kind else {
                continue;
            };
            if d2 != acc {
                continue;
            }
            let Rvalue::Builtin {
                op: op2,
                args: args2,
            } = value
            else {
                continue;
            };
            if !matches!(op2.as_str(), "avx.add_ps" | "avx.add_pd") || args2.len() != 2 {
                continue;
            }
            if args2[0] != Operand::Slot(*acc) {
                continue;
            }
            if operand_mentions_rec(&args2[1], *acc, &fold[bi]) {
                continue;
            }
            zero_candidates.push(ZeroCandidate {
                block: bi,
                init: ii,
                add: j,
                acc: *acc,
                ty,
            });
        }
    }
    let mut zero_widths: BTreeSet<bool> = BTreeSet::new();
    for c in &zero_candidates {
        zero_widths.insert(c.ty.is_256bit());
    }

    // Чётность Коллатца: select ((x & 1) == 0) ? (x >> 1) : other.
    let mut parity_candidates = Vec::new();
    for bi in 0..nblocks {
        let len = f.blocks[bi].insts.len();
        let find_def = |slot: SlotId, before: usize| -> Option<usize> {
            let locs = defs.get(&slot)?;
            if locs.len() != 1 {
                return None;
            }
            let (b, idx) = locs[0];
            if b == bi && idx < before {
                Some(idx)
            } else {
                None
            }
        };
        for ii in 0..len {
            let inst = &f.blocks[bi].insts[ii];
            let InstKind::Assign { dst, value } = &inst.kind else {
                continue;
            };
            let Rvalue::Select {
                cond,
                then_value,
                else_value,
            } = value
            else {
                continue;
            };
            let ty = slot_ty(f, *dst);
            if !matches!(ty, Ty::I64 | Ty::U64) {
                continue;
            }
            let Operand::Slot(cs) = cond else {
                continue;
            };
            if uses.get(cs).map(|l| l.len()) != Some(1) {
                continue;
            }
            let Some(cidx) = find_def(*cs, ii) else {
                continue;
            };
            let InstKind::Assign {
                value:
                    Rvalue::Builtin {
                        op: eqop,
                        args: eqargs,
                    },
                ..
            } = &f.blocks[bi].insts[cidx].kind
            else {
                continue;
            };
            if !matches!(eqop.as_str(), "i64.eq" | "i64.ne") || eqargs.len() != 2 {
                continue;
            }
            let and_slot = match (&eqargs[0], &eqargs[1]) {
                (
                    Operand::Slot(s),
                    Operand::Const(Const {
                        value: ConstValue::Int(0),
                        ..
                    }),
                ) => *s,
                (
                    Operand::Const(Const {
                        value: ConstValue::Int(0),
                        ..
                    }),
                    Operand::Slot(s),
                ) => *s,
                _ => continue,
            };
            if uses.get(&and_slot).map(|l| l.len()) != Some(1) {
                continue;
            }
            let Some(aidx) = find_def(and_slot, ii) else {
                continue;
            };
            let InstKind::Assign {
                value:
                    Rvalue::Builtin {
                        op: andop,
                        args: andargs,
                    },
                ..
            } = &f.blocks[bi].insts[aidx].kind
            else {
                continue;
            };
            if andop != "i64.and" || andargs.len() != 2 {
                continue;
            }
            let x_slot = match (&andargs[0], &andargs[1]) {
                (
                    Operand::Slot(s),
                    Operand::Const(Const {
                        value: ConstValue::Int(1),
                        ..
                    }),
                ) => *s,
                (
                    Operand::Const(Const {
                        value: ConstValue::Int(1),
                        ..
                    }),
                    Operand::Slot(s),
                ) => *s,
                _ => continue,
            };
            if x_slot != *dst {
                continue;
            }
            let shift_def = |op: &Operand, before: usize| -> Option<usize> {
                let Operand::Slot(s) = op else {
                    return None;
                };
                if uses.get(s).map(|l| l.len()) != Some(1) {
                    return None;
                }
                let idx = find_def(*s, before)?;
                let InstKind::Assign {
                    value:
                        Rvalue::Builtin {
                            op: shop,
                            args: shargs,
                        },
                    ..
                } = &f.blocks[bi].insts[idx].kind
                else {
                    return None;
                };
                if shop != "i64.shr" || shargs.len() != 2 {
                    return None;
                }
                if shargs[0] != Operand::Slot(*dst) {
                    return None;
                }
                match &shargs[1] {
                    Operand::Const(Const {
                        value: ConstValue::Int(1),
                        ..
                    }) => Some(idx),
                    _ => None,
                }
            };
            let (shift_then, tidx, other) = if let Some(t) = shift_def(then_value, ii) {
                (true, t, else_value.clone())
            } else if let Some(t) = shift_def(else_value, ii) {
                (false, t, then_value.clone())
            } else {
                continue;
            };
            if cidx == aidx || cidx == tidx || aidx == tidx {
                continue;
            }
            let mut skip = vec![cidx, aidx, tidx];
            let mut other_def = None;
            if let Operand::Slot(os) = &other {
                if let Some(oidx) = find_def(*os, ii) {
                    if oidx != cidx
                        && oidx != aidx
                        && oidx != tidx
                        && uses.get(os).map(|l| l.len()) == Some(1)
                    {
                        if let InstKind::Assign {
                            value: Rvalue::MulAddConst { .. },
                            ..
                        } = &f.blocks[bi].insts[oidx].kind
                        {
                            skip.push(oidx);
                            other_def = Some(oidx);
                        }
                    }
                }
            }
            parity_candidates.push(ParityCandidate {
                block: bi,
                select: ii,
                dst: *dst,
                shift_then,
                cond_is_eq: eqop == "i64.eq",
                other,
                other_def,
                skip,
            });
        }
    }

    // Предварительное множество пропусков для оценки веса обращений.
    let mut pre_skip: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nblocks];
    for bi in 0..nblocks {
        pre_skip[bi].extend(skip_fold[bi].iter().copied());
        pre_skip[bi].extend(skip_dead[bi].iter().copied());
    }
    for c in &zero_candidates {
        pre_skip[c.block].insert(c.init);
    }
    for p in &parity_candidates {
        for idx in &p.skip {
            pre_skip[p.block].insert(*idx);
        }
    }

    // Эффективные обращения (после свёртки/удаления) с весом по глубине цикла.
    let depths = loop_depths(f);
    let mut weights: BTreeMap<SlotId, u64> = BTreeMap::new();
    let is_mem_op = |op: &str| -> bool {
        op.starts_with("load.")
            || op.starts_with("store.")
            || op.starts_with("avx.load_")
            || op.starts_with("avx.store_")
            || op.starts_with("sse.load_")
            || op.starts_with("sse.store_")
    };
    for bi in 0..nblocks {
        let w = 1 + 5 * depths[bi] as u64;
        let block = &f.blocks[bi];
        for (ii, inst) in block.insts.iter().enumerate() {
            if pre_skip[bi].contains(&ii) {
                continue;
            }
            if let Some(p) = parity_candidates
                .iter()
                .find(|p| p.block == bi && p.select == ii)
            {
                *weights.entry(p.dst).or_insert(0) += w;
                if let Operand::Slot(s) = &p.other {
                    let mut out = Vec::new();
                    collect_refs_slot(*s, &fold[bi], &mut out);
                    for x in out {
                        *weights.entry(x).or_insert(0) += w;
                    }
                }
                if let Some(oidx) = p.other_def {
                    if let InstKind::Assign { value, .. } = &block.insts[oidx].kind {
                        let mut ops = Vec::new();
                        rvalue_operand_slots(value, &mut ops);
                        let mut out = Vec::new();
                        for s in ops {
                            collect_refs_slot(s, &fold[bi], &mut out);
                        }
                        for x in out {
                            *weights.entry(x).or_insert(0) += w;
                        }
                    }
                }
                continue;
            }
            if let Some(c) = zero_candidates
                .iter()
                .find(|c| c.block == bi && c.add == ii)
            {
                *weights.entry(c.acc).or_insert(0) += w;
                if let InstKind::Assign {
                    value: Rvalue::Builtin { args, .. },
                    ..
                } = &inst.kind
                {
                    for a in args.iter().skip(1) {
                        if let Operand::Slot(s) = a {
                            let mut out = Vec::new();
                            collect_refs_slot(*s, &fold[bi], &mut out);
                            for x in out {
                                *weights.entry(x).or_insert(0) += w;
                            }
                        }
                    }
                }
                continue;
            }
            match &inst.kind {
                InstKind::Assign { dst, value } => {
                    *weights.entry(*dst).or_insert(0) += w;
                    let mut ops = Vec::new();
                    rvalue_operand_slots(value, &mut ops);
                    let mut out = Vec::new();
                    for s in ops {
                        collect_refs_slot(s, &fold[bi], &mut out);
                    }
                    for x in out {
                        *weights.entry(x).or_insert(0) += w;
                    }
                }
                InstKind::Eval { value } => {
                    let mut ops = Vec::new();
                    rvalue_operand_slots(value, &mut ops);
                    let mut out = Vec::new();
                    for s in ops {
                        collect_refs_slot(s, &fold[bi], &mut out);
                    }
                    for x in out {
                        *weights.entry(x).or_insert(0) += w;
                    }
                }
            }
        }
        let mut slots = Vec::new();
        term_slots(&block.term, &mut slots);
        let mut out = Vec::new();
        for s in slots {
            collect_refs_slot(s, &fold[bi], &mut out);
        }
        for x in out {
            *weights.entry(x).or_insert(0) += w;
        }
    }

    // Бонус слотам-указателям, используемым как база памяти: без регистра
    // свёртка `load`/`store` в операнд-память невозможна.
    for bi in 0..nblocks {
        let w = 1 + 5 * depths[bi] as u64;
        for inst in &f.blocks[bi].insts {
            let value = match &inst.kind {
                InstKind::Assign { value, .. } => value,
                InstKind::Eval { value } => value,
            };
            if let Rvalue::Builtin { op, args } = value {
                if is_mem_op(op) {
                    if let Some(Operand::Slot(s)) = args.first() {
                        if slot_ty(f, *s) == Ty::Ptr || slot_ty(f, *s) == Ty::I64 {
                            *weights.entry(*s).or_insert(0) += w * 8;
                        }
                    }
                }
            }
        }
    }

    // Выбор продвигаемых слотов: вес ↓, затем id ↑ (детерминированно).
    let mut candidates: Vec<(SlotId, u64)> = weights
        .into_iter()
        .filter(|(id, w)| *w > 0 && !matches!(slot_ty(f, *id), Ty::Void | Ty::Never))
        .collect();
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)).then(a.0.cmp(&b.0)));
    let vec_cap = vec_max.saturating_sub(zero_widths.len());
    let mut int_count = 0usize;
    let mut vec_count = 0usize;
    let mut promoted = Vec::new();
    for (id, _) in candidates.iter().copied() {
        let ty = slot_ty(f, id);
        match cls_of(ty) {
            Cls::Int => {
                if int_count < int_max {
                    int_count += 1;
                    promoted.push(id);
                }
            }
            _ => {
                if vec_count < vec_cap {
                    vec_count += 1;
                    promoted.push(id);
                }
            }
        }
    }
    promoted.sort();

    Analysis {
        fold,
        skip_fold,
        skip_dead,
        zero_candidates,
        parity_candidates,
        zero_widths,
        promoted,
    }
}

fn resolve_slot_expr(id: SlotId, fold: &BTreeMap<SlotId, FoldDef>, span: Span) -> Expr {
    match fold.get(&id) {
        Some(def) => def.expr.clone(),
        None => Expr::Ident {
            name: slot_key(id),
            span,
        },
    }
}

fn resolve_operand_expr(op: &Operand, fold: &BTreeMap<SlotId, FoldDef>, span: Span) -> Expr {
    match op {
        Operand::Slot(id) => resolve_slot_expr(*id, fold, span),
        Operand::Const(c) => const_expr(c, span),
    }
}

/// Контекст понижения одного базового блока.
struct BlockCtx<'a> {
    fold: &'a BTreeMap<SlotId, FoldDef>,
    promoted_slots: &'a BTreeMap<SlotId, (usize, Ty)>,
    parity: &'a BTreeMap<usize, ParityPlan>,
    zero_add: &'a BTreeMap<usize, String>,
}

impl BlockCtx<'_> {
    fn operand(&self, op: &Operand, span: Span) -> Expr {
        resolve_operand_expr(op, self.fold, span)
    }

    fn mentions(&self, op: &Operand, id: SlotId) -> bool {
        let name = slot_key(id);
        let e = self.operand(op, Span::new(1, 1));
        expr_mentions_name(&e, &name)
    }
}

#[derive(Clone)]
struct ParityPlan {
    dst: SlotId,
    shift_then: bool,
    cond_is_eq: bool,
    other: Operand,
    other_rvalue: Option<Rvalue>,
    other_span: Span,
}

/// Порядок эмиссии блоков: вход в цикл идёт через заголовок (однако тело
/// размещается перед заголовком), поэтому горячее тело проваливается в
/// условие без безусловного перехода — как во вращённом AST-цикле.
fn compute_layout(f: &ir::Func) -> Vec<usize> {
    use crate::ir::block::predecessors;
    let n = f.blocks.len();
    let index_of = |id: BlockId| -> Option<usize> { f.blocks.iter().position(|b| b.id == id) };
    // Естественные циклы: заголовок -> (множество блоков, вход тела, выход).
    let reach = reachable(&f.blocks, f.entry);
    let preds = predecessors(&f.blocks);
    // Доминаторы.
    let mut dom: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for b in &f.blocks {
        if !reach.contains(&b.id) {
            continue;
        }
        if b.id == f.entry {
            dom[b.id.0].insert(b.id.0);
        } else {
            for other in &f.blocks {
                if reach.contains(&other.id) {
                    dom[b.id.0].insert(other.id.0);
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for b in &f.blocks {
            if !reach.contains(&b.id) || b.id == f.entry {
                continue;
            }
            let mut new: Option<BTreeSet<usize>> = None;
            if let Some(ps) = preds.get(&b.id) {
                for p in ps {
                    if !reach.contains(p) {
                        continue;
                    }
                    new = Some(match new {
                        None => dom[p.0].clone(),
                        Some(cur) => cur.intersection(&dom[p.0]).copied().collect(),
                    });
                }
            }
            let mut new = new.unwrap_or_default();
            new.insert(b.id.0);
            if new != dom[b.id.0] {
                dom[b.id.0] = new;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    struct LoopInfo {
        set: BTreeSet<usize>,
        body: Option<usize>,
    }
    let mut headers: BTreeMap<usize, LoopInfo> = BTreeMap::new();
    for b in &f.blocks {
        if !reach.contains(&b.id) {
            continue;
        }
        for succ in b.successors() {
            if dom[b.id.0].contains(&succ.0) && succ != b.id {
                let mut set = BTreeSet::new();
                set.insert(succ.0);
                set.insert(b.id.0);
                let mut work = vec![b.id];
                while let Some(node) = work.pop() {
                    if let Some(ps) = preds.get(&node) {
                        for p in ps {
                            if reach.contains(p) && set.insert(p.0) {
                                work.push(*p);
                            }
                        }
                    }
                }
                let header_idx = succ.0;
                let body = match &f.blocks[header_idx].term {
                    Term::Branch {
                        then_bb, else_bb, ..
                    } => {
                        let then_idx = index_of(*then_bb);
                        let else_idx = index_of(*else_bb);
                        let cand = [then_idx, else_idx]
                            .into_iter()
                            .flatten()
                            .find(|c| set.contains(c) && *c != header_idx);
                        cand
                    }
                    _ => None,
                };
                match headers.get_mut(&header_idx) {
                    Some(info) => {
                        if set.len() > info.set.len() {
                            info.set = set;
                            info.body = body;
                        }
                    }
                    None => {
                        headers.insert(header_idx, LoopInfo { set, body });
                    }
                }
            }
        }
    }
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut visited = vec![false; n];
    fn place(
        idx: usize,
        f: &ir::Func,
        headers: &BTreeMap<usize, LoopInfo>,
        visited: &mut Vec<bool>,
        order: &mut Vec<usize>,
    ) {
        if visited[idx] {
            return;
        }
        visited[idx] = true;
        order.push(idx);
        let this_in_loop_of = |h: usize| headers.get(&h).is_some_and(|lp| lp.set.contains(&idx));
        let mut targets: Vec<usize> = Vec::new();
        match &f.blocks[idx].term {
            Term::Jump { target, .. } => {
                if let Some(t) = f.blocks.iter().position(|b| b.id == *target) {
                    targets.push(t);
                }
            }
            Term::Branch {
                then_bb, else_bb, ..
            } => {
                if let Some(t) = f.blocks.iter().position(|b| b.id == *then_bb) {
                    targets.push(t);
                }
                if let Some(t) = f.blocks.iter().position(|b| b.id == *else_bb) {
                    targets.push(t);
                }
            }
            _ => {}
        }
        for t in targets {
            if visited[t] {
                continue;
            }
            if let Some(lp) = headers.get(&t) {
                if !this_in_loop_of(t) {
                    // Вход в цикл снаружи: сначала тело, затем заголовок.
                    if let Some(body) = lp.body {
                        let body = body;
                        if !visited[body] && body != t {
                            place(body, f, headers, visited, order);
                        }
                    }
                }
            }
            place(t, f, headers, visited, order);
        }
    }
    let entry_idx = index_of(f.entry).unwrap_or(0);
    place(entry_idx, f, &headers, &mut visited, &mut order);
    for idx in 0..n {
        if !visited[idx] {
            place(idx, f, &headers, &mut visited, &mut order);
        }
    }
    order
}

/// Понижение `ir::Module` в NASM с теми же настройками, что у прежнего
/// AST-кодогена.
///
/// Перед понижением к копии модуля применяются IR-проходы
/// [`crate::ir::opt::optimize_opts`] (детерминированно, по одной функции) и
/// повторная верификация результата.
pub fn generate_ir(module: &ir::Module, cfg: CodegenConfig) -> Result<String, Vec<CodegenError>> {
    let mut module = module.clone();
    crate::ir::opt::optimize_opts(
        &mut module,
        crate::ir::opt::OptOptions {
            bounds_check: cfg.bounds_check,
        },
    );
    if let Err(errors) = crate::ir::verify(&module, crate::target::active()) {
        let error = &errors[0];
        return Err(vec![codegen_error_reason(
            "ir_verify_failed",
            format!(
                "IR после оптимизации не прошёл верификацию: {}",
                error.message
            ),
            error.span.unwrap_or_else(|| Span::new(1, 1)),
        )]);
    }
    let mut last = Vec::new();
    for &(int_cap, vec_cap) in CAP_SCHEDULE {
        match emit_module_with_caps(&module, &cfg, int_cap, vec_cap) {
            Ok(asm) => return Ok(asm),
            Err(errors) => {
                let exhausted = errors.iter().any(|e| {
                    e.details.get("reason").map(String::as_str) == Some("scratch_exhausted")
                });
                last = errors;
                if !exhausted {
                    return Err(last);
                }
            }
        }
    }
    Err(last)
}

fn emit_module_with_caps(
    module: &ir::Module,
    cfg: &CodegenConfig,
    int_cap: usize,
    vec_cap: usize,
) -> Result<String, Vec<CodegenError>> {
    let fns = module
        .fns
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                (
                    f.params.iter().map(|p| f.slots[p.0].ty).collect::<Vec<_>>(),
                    f.ret,
                ),
            )
        })
        .collect();

    let mut cg = Codegen {
        out: String::new(),
        slots: BTreeMap::new(),
        label_id: 0,
        buf_id: 0,
        ro_id: 0,
        buffers: Vec::new(),
        consts: Vec::new(),
        strings: Vec::new(),
        str_ids: BTreeMap::new(),
        bounds_check: cfg.bounds_check,
        need_bounds_check: false,
        source_path: cfg
            .source_path
            .clone()
            .unwrap_or_else(|| "<input>".to_string()),
        bc_sites: Vec::new(),
        need_align_check: false,
        need_argv_check: false,
        need_mmap_tbl: false,
        need_print_i64: false,
        need_print_hex64: false,
        need_print_f64: false,
        depth: 0,
        fns,
        int_next: 0,
        vec_next: 0,
        int_ty: [Ty::I64; 9],
        vec_ty: [Ty::Void; crate::target::VEC_POOL],
        promoted: BTreeMap::new(),
        exhausted_live: 0,
    };
    let mut errs = Vec::new();

    cg.emit_header_for(module.fns.iter().any(|f| f.name == "_start"));
    for (index, f) in module.fns.iter().enumerate() {
        if let Err(mut e) = cg.gen_fn_ir(f, index, int_cap, vec_cap) {
            if e.details.get("reason").map(String::as_str) == Some("scratch_exhausted") {
                e = e
                    .with_detail("function", f.name.clone())
                    .with_detail("live", cg.exhausted_live.to_string());
            }
            errs.push(e);
        }
    }
    cg.emit_runtime();
    cg.emit_data();
    cg.out
        .push_str("\nsection .note.GNU-stack noalloc noexec nowrite progbits\n");

    if errs.is_empty() {
        Ok(cg.out)
    } else {
        Err(errs)
    }
}

impl Codegen {
    fn slot_of(&self, id: SlotId, span: Span) -> Result<(i32, Ty), CodegenError> {
        self.slots
            .get(&slot_key(id))
            .copied()
            .ok_or_else(|| codegen_error_reason("bad_slot", format!("нет слота ${}", id.0), span))
    }

    fn gen_fn_ir(
        &mut self,
        f: &ir::Func,
        fn_index: usize,
        int_cap: usize,
        vec_cap: usize,
    ) -> Result<(), CodegenError> {
        self.slots.clear();
        self.promoted.clear();
        self.exhausted_live = 0;
        self.int_next = 0;
        self.vec_next = 0;
        // _start получает управление от ядра: rsp выровнен по 16, после
        // `push rbp` сдвиг 8 байт (как в AST-пути).
        self.depth = if f.name == "_start" { 8 } else { 0 };

        let mut offset = 0usize;
        // Выравнивание векторных слотов: у `_start` rbp ≡ 8 (mod 16), у
        // обычной функции — 0 (mod 16); offset подобран так, чтобы `[rbp-off]`
        // был 16-байтно выровнен — этого требуют legacy-формы AES-NI с
        // операндом-памятью (`aesenc xmm, m128`). VEX-формы (AVX/SSE-в-VEX)
        // допускают невыровненную память, поэтому 16 байт достаточно.
        let rbp_mod16 = if f.name == "_start" { 8 } else { 0 };
        for slot in &f.slots {
            let size = align_up(slot.ty.size_bytes().max(1), 8);
            if matches!(slot.ty, Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d) {
                while offset % 16 != rbp_mod16 {
                    offset += 8;
                }
            }
            offset += size;
            self.slots
                .insert(slot_key(slot.id), (-(offset as i32), slot.ty));
        }
        let frame = align_up(offset, 16);

        let analysis = analyze(f, int_cap, vec_cap);

        // Нулевые векторные регистры (общие на функцию) — по одному на ширину.
        let mut zero_slots: BTreeMap<bool, (usize, Ty)> = BTreeMap::new();
        for width in &analysis.zero_widths {
            let ty_rep = if *width { Ty::Vec8f } else { Ty::Vec4f };
            let Some(idx) = self.alloc(ty_rep) else {
                continue;
            };
            zero_slots.insert(*width, (idx, ty_rep));
        }

        // Продвижение слотов в регистры пула (постоянно на функцию).
        let mut promoted_slots: BTreeMap<SlotId, (usize, Ty)> = BTreeMap::new();
        for sid in &analysis.promoted {
            let ty = slot_ty(f, *sid);
            let Some(idx) = self.alloc(ty) else {
                continue;
            };
            self.promoted.insert(slot_key(*sid), (idx, ty));
            promoted_slots.insert(*sid, (idx, ty));
        }

        // Разрешить нулевые аккумуляторы и parity-select'ы, чьи слоты попали в
        // регистры; прочие остаются обычными инструкциями.
        let nblocks = f.blocks.len();
        let mut skipped: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nblocks];
        let mut zero_add: Vec<BTreeMap<usize, String>> = vec![BTreeMap::new(); nblocks];
        let mut parity: Vec<BTreeMap<usize, ParityPlan>> = vec![BTreeMap::new(); nblocks];
        for bi in 0..nblocks {
            skipped[bi].extend(analysis.skip_fold[bi].iter().copied());
            skipped[bi].extend(analysis.skip_dead[bi].iter().copied());
        }
        for c in &analysis.zero_candidates {
            if !promoted_slots.contains_key(&c.acc) {
                continue;
            }
            let Some((idx, ty_rep)) = zero_slots.get(&c.ty.is_256bit()).copied() else {
                continue;
            };
            let key = zero_key(c.ty);
            // Регистрируем имена нулевого слота для всех типов той же ширины.
            for ty in [Ty::Vec4f, Ty::Vec8f, Ty::Vec4d, Ty::Vec4i, Ty::F32, Ty::F64] {
                if ty.is_256bit() == c.ty.is_256bit() && (ty == c.ty || cls_of(ty) == Cls::Vec) {
                    let name = zero_key(ty);
                    self.promoted.insert(name.clone(), (idx, ty));
                    self.slots.insert(name, (0, ty));
                }
            }
            let _ = (ty_rep, key);
            skipped[c.block].insert(c.init);
            zero_add[c.block].insert(c.add, zero_key(c.ty));
        }
        for p in &analysis.parity_candidates {
            if !promoted_slots.contains_key(&p.dst) {
                continue;
            }
            for idx in &p.skip {
                skipped[p.block].insert(*idx);
            }
            let other_rvalue =
                p.other_def
                    .and_then(|oidx| match &f.blocks[p.block].insts[oidx].kind {
                        InstKind::Assign { value, .. } => Some(value.clone()),
                        _ => None,
                    });
            parity[p.block].insert(
                p.select,
                ParityPlan {
                    dst: p.dst,
                    shift_then: p.shift_then,
                    cond_is_eq: p.cond_is_eq,
                    other: p.other.clone(),
                    other_rvalue,
                    other_span: f.blocks[p.block].insts[p.select].span,
                },
            );
        }

        let _ = write!(self.out, "\n; ---- функция {} (IR) ----\n", f.name);
        self.label(&f.name);

        self.comment("пролог: кадр стека");
        self.ins("push rbp");
        self.ins("mov rbp, rsp");
        if frame > 0 {
            self.ins(&format!("sub rsp, {frame}"));
        }
        if f.name == "_start" {
            self.ins("lea rax, [rbp + 8]");
            self.ins("mov [rel __rt_initial_rsp], rax");
            if self.bounds_check {
                self.need_bounds_check = true;
                self.ins("mov rdi, rax");
                self.ins("call __rt_argv_register");
            }
        }

        // Перелив входящих аргументов в слоты кадра.
        let mut ints = 0usize;
        let mut vecs = 0usize;
        for p in &f.params {
            let (off, ty) = self.slot_of(*p, f.span)?;
            match cls_of(ty) {
                Cls::Int => {
                    if ints < ARG_REGS.len() {
                        self.ins(&format!("mov [rbp{off}], {}", ARG_REGS[ints]));
                        ints += 1;
                    }
                }
                Cls::Float => {
                    if vecs < XMM_REGS.len() {
                        let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                        self.ins(&format!("{m} [rbp{off}], {}", XMM_REGS[vecs]));
                        vecs += 1;
                    }
                }
                Cls::Vec => {
                    if vecs < XMM_REGS.len() {
                        let reg = if ty.is_256bit() {
                            format!("ymm{vecs}")
                        } else {
                            format!("xmm{vecs}")
                        };
                        let m = if ty == Ty::Vec4i {
                            "vmovdqu"
                        } else {
                            "vmovups"
                        };
                        self.ins(&format!("{m} [rbp{off}], {reg}"));
                        vecs += 1;
                    }
                }
            }
        }

        // Продвинутые параметры — из слота кадра в их постоянный регистр.
        for p in &f.params {
            if let Some((idx, _)) = promoted_slots.get(p).copied() {
                let (off, ty) = self.slot_of(*p, f.span)?;
                self.load_slot(off, ty, idx);
            }
        }

        // Общие нулевые векторы: один vxorps на функцию и ширину.
        for (width, (idx, ty_rep)) in zero_slots.clone() {
            let r = self.rn(ty_rep, idx);
            self.comment(&format!(
                "(нулевой вектор {} бит)",
                if width { 256 } else { 128 }
            ));
            self.ins(&format!("vxorps {r}, {r}, {r}"));
        }

        let layout = compute_layout(f);
        for (pos, &bi) in layout.iter().enumerate() {
            let block = &f.blocks[bi];
            let ctx = BlockCtx {
                fold: &analysis.fold[bi],
                promoted_slots: &promoted_slots,
                parity: &parity[bi],
                zero_add: &zero_add[bi],
            };
            self.label(&block_label(fn_index, block.id));
            for (ii, inst) in block.insts.iter().enumerate() {
                if skipped[bi].contains(&ii) {
                    continue;
                }
                self.gen_inst_ir(inst, ii, &ctx)?;
            }
            let next = layout.get(pos + 1).map(|&nbi| f.blocks[nbi].id);
            self.gen_term_ir(&block.term, f, fn_index, next, &ctx)?;
        }
        Ok(())
    }

    fn gen_inst_ir(
        &mut self,
        inst: &Inst,
        index: usize,
        ctx: &BlockCtx,
    ) -> Result<(), CodegenError> {
        let span = inst.span;
        match &inst.kind {
            InstKind::Assign { dst, value } => {
                let (off, ty) = self.slot_of(*dst, span)?;
                let promoted = ctx.promoted_slots.get(dst).copied();
                if let (Some(zkey), Rvalue::Builtin { op, args }) =
                    (ctx.zero_add.get(&index), value)
                {
                    // Нулевой аккумулятор: acc = 0 + X (первое сложение).
                    let Some((d, _)) = promoted else {
                        return Err(codegen_error_reason(
                            "bad_zero_acc",
                            "нулевой аккумулятор не в регистре",
                            span,
                        ));
                    };
                    let mut exprs = Vec::with_capacity(args.len());
                    exprs.push(Expr::Ident {
                        name: zkey.clone(),
                        span,
                    });
                    for a in args.iter().skip(1) {
                        exprs.push(ctx.operand(a, span));
                    }
                    self.eval_op(op, &exprs, span, d, ty)?;
                    return Ok(());
                }
                if let Rvalue::Select {
                    cond,
                    then_value,
                    else_value,
                } = value
                {
                    if let (Some(plan), Some((d, _))) = (ctx.parity.get(&index), promoted) {
                        return self.gen_parity_select(plan, span, d, ty, ctx);
                    }
                    if let Some((d, _)) = promoted {
                        return self.gen_select_ir(cond, then_value, else_value, span, d, ty, ctx);
                    }
                    let t = self.alloc_or(ty, span)?;
                    self.gen_select_ir(cond, then_value, else_value, span, t, ty, ctx)?;
                    self.store_slot(off, ty, t);
                    self.free(ty, t);
                    return Ok(());
                }
                match promoted {
                    Some((d, _)) => {
                        let dst_name = slot_key(*dst);
                        let direct = match value {
                            Rvalue::Select { .. } => false,
                            Rvalue::Copy(src) => {
                                if *src == *dst {
                                    return Ok(());
                                }
                                let e = ctx.operand(&Operand::Slot(*src), span);
                                !expr_mentions_name(&e, &dst_name)
                                    || expr_in_place_safe(&e, &dst_name)
                            }
                            Rvalue::Const(_) => true,
                            Rvalue::MulAddConst { x, .. } => {
                                let e = ctx.operand(x, span);
                                !expr_mentions_name(&e, &dst_name)
                                    || expr_in_place_safe(&e, &dst_name)
                            }
                            Rvalue::Builtin { op, args } => {
                                value_in_place_safe(op, args, &dst_name, ctx, span)
                            }
                            Rvalue::Call { .. } | Rvalue::Spawn { .. } => true,
                        };
                        if direct {
                            self.eval_rvalue_ir(value, span, d, ty, ctx)?;
                        } else {
                            let t = self.alloc_or(ty, span)?;
                            self.eval_rvalue_ir(value, span, t, ty, ctx)?;
                            if t != d {
                                let (src, dst_r) = (self.rn(ty, t), self.rn(ty, d));
                                match cls_of(ty) {
                                    Cls::Int => self.ins(&format!("mov {dst_r}, {src}")),
                                    _ => self.ins(&format!("vmovaps {dst_r}, {src}")),
                                }
                            }
                            self.free(ty, t);
                        }
                    }
                    None => {
                        if let Rvalue::Copy(src) = value {
                            if src == dst {
                                return Ok(());
                            }
                        }
                        let d = self.alloc_or(ty, span)?;
                        self.eval_rvalue_ir(value, span, d, ty, ctx)?;
                        self.store_slot(off, ty, d);
                        self.free(ty, d);
                    }
                }
            }
            InstKind::Eval { value } => {
                // Как `Stmt::Expr` AST-пути: результат `void`/`!` считаем в
                // целочисленный скретч (у `sys.exit` это аргумент).
                let rty = self.rvalue_ty(value);
                let (alloc_ty, eval_ty) = if matches!(rty, Ty::Void | Ty::Never) {
                    (Ty::I64, Ty::I64)
                } else {
                    (rty, rty)
                };
                let d = self.alloc_or(alloc_ty, span)?;
                self.eval_rvalue_ir(value, span, d, eval_ty, ctx)?;
                self.free(alloc_ty, d);
            }
        }
        Ok(())
    }

    fn eval_rvalue_ir(
        &mut self,
        value: &Rvalue,
        span: Span,
        dst: usize,
        ty: Ty,
        ctx: &BlockCtx,
    ) -> Result<(), CodegenError> {
        match value {
            Rvalue::Const(c) => {
                let e = const_expr(c, span);
                self.eval(&e, dst, ty)
            }
            Rvalue::Copy(src) => {
                let e = ctx.operand(&Operand::Slot(*src), span);
                self.eval(&e, dst, ty)
            }
            Rvalue::Builtin { op, args } => {
                let exprs: Vec<Expr> = args.iter().map(|a| ctx.operand(a, span)).collect();
                self.eval_op(op, &exprs, span, dst, ty)
            }
            Rvalue::Call { callee, args } => {
                let mut exprs = Vec::with_capacity(args.len() + 1);
                exprs.push(Expr::Ident {
                    name: callee.clone(),
                    span,
                });
                exprs.extend(args.iter().map(|a| ctx.operand(a, span)));
                self.eval_op("call", &exprs, span, dst, ty)
            }
            Rvalue::Spawn {
                worker,
                stack_top,
                arg,
            } => {
                let exprs = vec![
                    Expr::Ident {
                        name: worker.clone(),
                        span,
                    },
                    ctx.operand(stack_top, span),
                    ctx.operand(arg, span),
                ];
                self.eval_op("thread.spawn", &exprs, span, dst, ty)
            }
            Rvalue::Select { .. } => Err(codegen_error_reason(
                "bad_select",
                "Select понижается отдельной веткой",
                span,
            )),
            Rvalue::MulAddConst { x, mul, add } => {
                let xe = ctx.operand(x, span);
                // `lea dst, [rs+rs*s+add]` напрямую, если x уже в регистре.
                if let Expr::Ident { name, .. } = &xe {
                    if let Some(ri) = self.reg_of_var(name, ty) {
                        if ri != dst && matches!(*mul, 3 | 5 | 9) {
                            let rd = self.rn(ty, dst);
                            let rs = self.rn(ty, ri);
                            let s = match *mul {
                                3 => 2,
                                5 => 4,
                                _ => 8,
                            };
                            self.ins(&format!("lea {rd}, [{rs}+{rs}*{s}+{add}]"));
                            return Ok(());
                        }
                    }
                }
                self.eval(&xe, dst, ty)?;
                let rd = self.rn(ty, dst);
                match *mul {
                    3 => self.ins(&format!("lea {rd}, [{rd}+{rd}*2+{add}]")),
                    5 => self.ins(&format!("lea {rd}, [{rd}+{rd}*4+{add}]")),
                    9 => self.ins(&format!("lea {rd}, [{rd}+{rd}*8+{add}]")),
                    _ => {
                        self.ins(&format!("imul {rd}, {rd}, {mul}"));
                        self.ins(&format!("add {rd}, {add}"));
                    }
                }
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_select_ir(
        &mut self,
        cond: &Operand,
        then_value: &Operand,
        else_value: &Operand,
        span: Span,
        dst: usize,
        ty: Ty,
        ctx: &BlockCtx,
    ) -> Result<(), CodegenError> {
        let ee = ctx.operand(else_value, span);
        let t_else = self.alloc_or(ty, span)?;
        self.eval(&ee, t_else, ty)?;
        let te = ctx.operand(then_value, span);
        let t_then = self.alloc_or(ty, span)?;
        self.eval(&te, t_then, ty)?;
        let ce = ctx.operand(cond, span);
        let c = self.alloc_or(Ty::I64, span)?;
        self.eval(&ce, c, Ty::I64)?;
        let (cd, de, dt) = (
            self.rn(Ty::I64, c),
            self.rn(ty, t_else),
            self.rn(ty, t_then),
        );
        self.ins(&format!("test {cd}, {cd}"));
        self.ins(&format!("cmovnz {de}, {dt}"));
        self.free(Ty::I64, c);
        self.free(ty, t_then);
        let d = self.rn(ty, dst);
        if d != de {
            match cls_of(ty) {
                Cls::Int => self.ins(&format!("mov {d}, {de}")),
                _ => self.ins(&format!("vmovaps {d}, {de}")),
            }
        }
        self.free(ty, t_else);
        Ok(())
    }

    fn gen_parity_select(
        &mut self,
        plan: &ParityPlan,
        span: Span,
        dst: usize,
        ty: Ty,
        ctx: &BlockCtx,
    ) -> Result<(), CodegenError> {
        let ro = self.alloc_or(ty, span)?;
        match &plan.other_rvalue {
            Some(rv) => self.eval_rvalue_ir(rv, plan.other_span, ro, ty, ctx)?,
            None => {
                let other = ctx.operand(&plan.other, plan.other_span);
                self.eval(&other, ro, ty)?;
            }
        }
        let rx = self.rn(ty, dst);
        let ro_reg = self.rn(ty, ro);
        self.ins(&format!("shr {rx}, 1"));
        let cc = if plan.shift_then == plan.cond_is_eq {
            "cmovc"
        } else {
            "cmovnc"
        };
        self.ins(&format!("{cc} {rx}, {ro_reg}"));
        self.free(ty, ro);
        let _ = plan.dst;
        Ok(())
    }

    /// Тип результата `Rvalue` (для выбора класса скретч-регистра `Eval`).
    fn rvalue_ty(&self, value: &Rvalue) -> Ty {
        match value {
            Rvalue::Const(c) => c.ty,
            Rvalue::Copy(id) => self
                .slots
                .get(&slot_key(*id))
                .map(|(_, t)| *t)
                .unwrap_or(Ty::I64),
            Rvalue::Builtin { op, args } => {
                if let Some(kind) = crate::vec::vec_op(op) {
                    use crate::vec::VecOp;
                    let slot_ty = |i: usize| {
                        args.get(i).and_then(|a| match a {
                            Operand::Slot(id) => self.slots.get(&slot_key(*id)).map(|(_, t)| *t),
                            Operand::Const(c) => Some(c.ty),
                        })
                    };
                    let resolved = match kind {
                        VecOp::Store => Some(Ty::Void),
                        VecOp::Add | VecOp::Mul => slot_ty(0)
                            .filter(|t| crate::vec::is_vec_ty(*t))
                            .or_else(|| slot_ty(1).filter(|t| crate::vec::is_vec_ty(*t))),
                        VecOp::Load => slot_ty(2),
                        VecOp::Splat => slot_ty(0).and_then(crate::vec::vec_ty_for_scalar),
                    };
                    if let Some(ty) = resolved {
                        return ty;
                    }
                }
                sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::I64)
            }
            Rvalue::Call { callee, .. } => {
                self.fns.get(callee).map(|(_, r)| *r).unwrap_or(Ty::Void)
            }
            Rvalue::Spawn { .. } => Ty::I64,
            Rvalue::Select { then_value, .. } => match then_value {
                Operand::Slot(id) => self
                    .slots
                    .get(&slot_key(*id))
                    .map(|(_, t)| *t)
                    .unwrap_or(Ty::I64),
                Operand::Const(c) => c.ty,
            },
            Rvalue::MulAddConst { .. } => Ty::I64,
        }
    }

    fn gen_term_ir(
        &mut self,
        term: &Term,
        f: &ir::Func,
        fn_index: usize,
        next: Option<BlockId>,
        ctx: &BlockCtx,
    ) -> Result<(), CodegenError> {
        match term {
            Term::Jump { target, .. } => {
                if next != Some(*target) {
                    self.ins(&format!("jmp {}", block_label(fn_index, *target)));
                }
            }
            Term::Branch {
                cond,
                then_bb,
                else_bb,
                span,
            } => {
                let cond_expr = ctx.operand(cond, *span);
                self.gen_cond(&cond_expr, &block_label(fn_index, *then_bb), true)?;
                if next != Some(*else_bb) {
                    self.ins(&format!("jmp {}", block_label(fn_index, *else_bb)));
                }
            }
            Term::Ret { value, span } => {
                self.comment("(ret ...)");
                if let Some(v) = value {
                    let e = ctx.operand(v, *span);
                    let ty = f.ret;
                    let idx = self.alloc_or(ty, *span)?;
                    self.eval(&e, idx, ty)?;
                    if idx != 0 {
                        let (src, dst) = (self.rn(ty, idx), self.rn(ty, 0));
                        match cls_of(ty) {
                            Cls::Int => self.ins(&format!("mov {dst}, {src}")),
                            _ => self.ins(&format!("vmovaps {dst}, {src}")),
                        }
                    }
                    self.free(ty, idx);
                }
                self.ins("leave");
                self.ins("ret");
            }
            // После `Eval` операции с результатом `!` (sys.exit): код выхода
            // уже испущен эмиссией операции, эпилог не нужен.
            Term::Unreachable { .. } => {}
        }
        Ok(())
    }
}

/// Может ли выражение быть вычислено прямо в регистр переменной `name`
/// (левая цепочка операций с переменной первым операндом, остальные операнды
/// её не упоминают).
fn expr_in_place_safe(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Ident { name: n, .. } => n == name,
        Expr::Call { op, args, .. } => {
            in_place_op(op)
                && !args.is_empty()
                && expr_in_place_safe(&args[0], name)
                && args[1..].iter().all(|a| !expr_mentions_name(a, name))
        }
        _ => false,
    }
}

fn in_place_op(op: &str) -> bool {
    matches!(
        op,
        "i64.add"
            | "i64.sub"
            | "i64.mul"
            | "i64.and"
            | "i64.or"
            | "i64.xor"
            | "i64.eq"
            | "i64.ne"
            | "i64.lt"
            | "i64.le"
            | "i64.gt"
            | "i64.ge"
            | "i64.shl"
            | "i64.shr"
            | "i64.sar"
            | "f64.add"
            | "f64.sub"
            | "f64.mul"
            | "f64.div"
            | "f32.add"
            | "f32.sub"
            | "f32.mul"
            | "f32.div"
            | "ptr.add"
            | "avx.add_ps"
            | "vec.add"
            | "vec.mul"
            | "avx.sub_ps"
            | "avx.mul_ps"
            | "avx.div_ps"
            | "avx.max_ps"
            | "avx.min_ps"
            | "avx.and_ps"
            | "avx.or_ps"
            | "avx.xor_ps"
            | "avx.cmp_lt_ps"
            | "avx.cmp_gt_ps"
            | "avx.cmp_le_ps"
            | "avx.cmp_ge_ps"
            | "avx.cmp_eq_ps"
            | "avx.cmp_ne_ps"
            | "avx.hadd_ps"
            | "avx.add_pd"
            | "avx.sub_pd"
            | "avx.mul_pd"
            | "avx.div_pd"
            | "avx.max_pd"
            | "avx.min_pd"
            | "avx.and_pd"
            | "avx.or_pd"
            | "avx.xor_pd"
            | "avx.cmp_lt_pd"
            | "avx.cmp_gt_pd"
            | "avx.cmp_le_pd"
            | "avx.cmp_ge_pd"
            | "avx.cmp_eq_pd"
            | "avx.cmp_ne_pd"
            | "avx.hadd_pd"
            | "avx.blendv_ps"
            | "avx.blendv_pd"
            | "sse.add_ps"
            | "sse.sub_ps"
            | "sse.mul_ps"
            | "sse.div_ps"
            | "sse.hadd_ps"
            | "sse.add_epi32"
            | "sse.sub_epi32"
            | "sse.mul_epi32"
            | "sse.xor_si128"
    )
}

fn value_in_place_safe(
    op: &str,
    args: &[Operand],
    dst_name: &str,
    ctx: &BlockCtx,
    span: Span,
) -> bool {
    if op == "call"
        || op.starts_with("i64.to_")
        || op.starts_with("f64.to_")
        || op.starts_with("f32.to_")
    {
        return true;
    }
    if args.is_empty() {
        return true;
    }
    if !in_place_op(op) {
        // По умолчанию считаем, что dst пишется в конце: аргументы читаются
        // до записи (load/gen_load, broadcast, cmp и т. п.).
        return true;
    }
    let first = ctx.operand(&args[0], span);
    let first_mentions = expr_mentions_name(&first, dst_name);
    (!first_mentions || expr_in_place_safe(&first, dst_name))
        && args[1..]
            .iter()
            .all(|a| !ctx.mentions(a, slot_id_from_name(dst_name)))
}

fn slot_id_from_name(name: &str) -> SlotId {
    let n = name
        .strip_prefix("__ir_slot_")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    SlotId(n)
}
