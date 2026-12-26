//! Анализ циклов и понижение векторного плана на типизированном IR
//! (этап 58, E58-05).
//!
//! Заменяет AST-проход `vectorize` на пути `--ir`: модуль IR (после
//! `sema`→`ir::inline`) разбирается на естественные циклы (`while` из
//! блочного CFG builder'а), тело цикла восстанавливается в IR-выражения
//! (`Val`) и операторы (`StmtIr`), а [`crate::ir::plan`] выбирает стратегию и
//! отклоняет небезопасные формы с теми же причинами/`span`, что прежний
//! AST-проход.
//!
//! Успешный план раскладывается обратно в IR (`lower_plan`): в preheader
//! добавляются broadcast-ы/нулевые аккумуляторы/all-ones и guard, затем
//! создаются блоки векторного цикла (`vec_enter`/`vec_header`/`vec_body`/
//! `vec_exit` и финализация редукции), которые используют те же `avx.*`
//! операции языка; исходный цикл остаётся скалярным хвостом. Порядок
//! вычислений и trap-поведение сохраняются, IR остаётся архитектурно
//! нейтральным (никаких имён регистров и инструкций x86).

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Span, Ty};
use crate::ir::block::{Block, BlockId, Term, predecessors, reachable};
use crate::ir::inst::{Const, ConstValue, Inst, InstKind, Operand, Rvalue, Slot, SlotId, SlotKind};
use crate::ir::plan::{self, Elem, Plan, PlanOutcome, REDUCE_ACCS};
use crate::ir::{Func, Module};
use crate::optnote::{OptimizationNote, OptimizationReason, OptimizationStatus};
use crate::sema;
use crate::target::TargetDescription;

// ---------- модель IR-выражений и операторов тела цикла ----------

/// Выражение IR-модели тела цикла: константа, слот (переменная/параметр) или
/// встроенная операция над аргументами (включая `load.*`/`call`).
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Const {
        value: Const,
        span: Span,
    },
    Slot {
        id: SlotId,
        ty: Ty,
        span: Span,
    },
    Op {
        op: String,
        args: Vec<Val>,
        span: Span,
    },
}

impl Val {
    pub fn span(&self) -> Span {
        match self {
            Val::Const { span, .. } | Val::Slot { span, .. } | Val::Op { span, .. } => *span,
        }
    }

    pub fn is_slot(&self, id: SlotId) -> bool {
        matches!(self, Val::Slot { id: x, .. } if *x == id)
    }
}

/// Структурный оператор тела цикла, восстановленный из блоков CFG.
#[derive(Clone, Debug)]
pub enum StmtIr {
    Let {
        dst: SlotId,
        value: Val,
        span: Span,
    },
    Set {
        dst: SlotId,
        value: Val,
        span: Span,
    },
    Expr {
        value: Val,
        span: Span,
    },
    Ret {
        value: Option<Val>,
        span: Span,
    },
    If {
        cond: Val,
        then_ops: Vec<StmtIr>,
        else_ops: Vec<StmtIr>,
        span: Span,
    },
    While {
        cond: Val,
        body: Vec<StmtIr>,
        span: Span,
    },
}

impl StmtIr {
    pub fn span(&self) -> Span {
        match self {
            StmtIr::Let { span, .. }
            | StmtIr::Set { span, .. }
            | StmtIr::Expr { span, .. }
            | StmtIr::Ret { span, .. }
            | StmtIr::If { span, .. }
            | StmtIr::While { span, .. } => *span,
        }
    }
}

/// Проверенная операция векторного тела (порт `vectorize::BodyOp`).
#[derive(Clone, Debug)]
pub enum BodyOp {
    LetTemp {
        dst: SlotId,
        value: Val,
        span: Span,
    },
    SetTemp {
        dst: SlotId,
        value: Val,
        span: Span,
    },
    Store {
        base: Val,
        res: Option<Val>,
        value: Val,
        span: Span,
    },
    Reduce {
        acc: SlotId,
        value: Val,
        span: Span,
    },
    IfMask {
        cond: Val,
        then_ops: Vec<BodyOp>,
        else_ops: Vec<BodyOp>,
        span: Span,
    },
}

impl BodyOp {
    pub fn span(&self) -> Span {
        match self {
            BodyOp::LetTemp { span, .. }
            | BodyOp::SetTemp { span, .. }
            | BodyOp::Store { span, .. }
            | BodyOp::Reduce { span, .. }
            | BodyOp::IfMask { span, .. } => *span,
        }
    }
}

/// Описание обращения к памяти для алиас-проверки.
#[derive(Clone)]
pub struct Access {
    pub base: SlotId,
    pub coef: i64,
    pub res: Option<Val>,
    pub span: Span,
}

/// Модель одного цикла для планирования.
#[derive(Clone, Debug)]
pub struct LoopInfo {
    pub header: BlockId,
    pub latch: BlockId,
    pub preheader: BlockId,
    pub body_start: BlockId,
    pub exit: BlockId,
    pub ind: SlotId,
    pub init: Val,
    pub cond: Val,
    pub loop_span: Span,
    pub stmts: Vec<StmtIr>,
    pub scope: BTreeMap<SlotId, Ty>,
}

/// Параметры IR-векторизации.
#[derive(Clone, Copy, Default)]
pub struct Options {
    /// Разрешить реассоциацию сумм f64/f32 в редукциях (`--vec-reduce`).
    pub vec_reduce: bool,
}

// ---------- естественные циклы ----------

#[derive(Clone)]
struct NaturalLoop {
    header: BlockId,
    latch: BlockId,
    body_start: BlockId,
    exit: BlockId,
    blocks: BTreeSet<BlockId>,
    span: Span,
}

fn dominators(f: &Func) -> Vec<BTreeSet<BlockId>> {
    let n = f.blocks.len();
    let reach = reachable(&f.blocks, f.entry);
    let preds = predecessors(&f.blocks);
    let mut dom = vec![BTreeSet::new(); n];
    for i in 0..n {
        let id = BlockId(i);
        if id == f.entry {
            dom[i].insert(id);
        } else if reach.contains(&id) {
            dom[i] = reach.clone();
        }
    }
    loop {
        let mut changed = false;
        for i in 0..n {
            let id = BlockId(i);
            if id == f.entry || !reach.contains(&id) {
                continue;
            }
            let pred_list: Vec<BlockId> = preds
                .get(&id)
                .into_iter()
                .flatten()
                .copied()
                .filter(|p| reach.contains(p))
                .collect();
            let Some((first, rest)) = pred_list.split_first() else {
                continue;
            };
            let mut new_dom = dom[first.0].clone();
            for p in rest {
                new_dom = new_dom.intersection(&dom[p.0]).copied().collect();
            }
            new_dom.insert(id);
            if new_dom != dom[i] {
                dom[i] = new_dom;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    dom
}

fn natural_loops(f: &Func) -> Vec<NaturalLoop> {
    let reach = reachable(&f.blocks, f.entry);
    let preds = predecessors(&f.blocks);
    let dom = dominators(f);
    let mut by_header: BTreeMap<BlockId, NaturalLoop> = BTreeMap::new();
    for block in &f.blocks {
        if !reach.contains(&block.id) {
            continue;
        }
        for succ in block.successors() {
            if succ.0 >= f.blocks.len() {
                continue;
            }
            if !dom.get(block.id.0).is_some_and(|set| set.contains(&succ)) {
                continue;
            }
            let header = succ;
            let Some(hb) = f.blocks.get(header.0) else {
                continue;
            };
            let Term::Branch {
                then_bb,
                else_bb,
                span,
                ..
            } = &hb.term
            else {
                continue;
            };
            // Тело естественного цикла: обратный обход предшественников от
            // latch до header.
            let mut set = BTreeSet::new();
            set.insert(header);
            set.insert(block.id);
            let mut work = vec![block.id];
            while let Some(node) = work.pop() {
                if let Some(ps) = preds.get(&node) {
                    for p in ps {
                        if reach.contains(p) && set.insert(*p) {
                            work.push(*p);
                        }
                    }
                }
            }
            // Несколько обратных дуг к одному заголовку (структурированный
            // `while` builder'а даёт одну) — не пытаемся векторизовать.
            if by_header.contains_key(&header) {
                by_header.remove(&header);
                continue;
            }
            by_header.insert(
                header,
                NaturalLoop {
                    header,
                    latch: block.id,
                    body_start: *then_bb,
                    exit: *else_bb,
                    blocks: set,
                    span: *span,
                },
            );
        }
    }
    let mut out: Vec<NaturalLoop> = by_header.into_values().collect();
    out.sort_by_key(|nl| nl.header.0);
    out
}

// ---------- восстановление выражений из инструкций IR ----------

fn slot_ty(func: &Func, id: SlotId) -> Ty {
    func.slots.get(id.0).map(|s| s.ty).unwrap_or(Ty::Void)
}

fn operand_val(op: &Operand, span: Span, env: &BTreeMap<SlotId, Val>, func: &Func) -> Val {
    match op {
        Operand::Const(c) => Val::Const {
            value: c.clone(),
            span,
        },
        Operand::Slot(id) => {
            if let Some(v) = env.get(id) {
                return v.clone();
            }
            Val::Slot {
                id: *id,
                ty: slot_ty(func, *id),
                span,
            }
        }
    }
}

fn rvalue_val(rv: &Rvalue, inst: &Inst, env: &BTreeMap<SlotId, Val>, func: &Func) -> Val {
    match rv {
        Rvalue::Const(c) => Val::Const {
            value: c.clone(),
            span: inst.span,
        },
        Rvalue::Copy(src) => operand_val(&Operand::Slot(*src), inst.span, env, func),
        Rvalue::Builtin { op, args } => {
            let args = args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let sp = inst.arg_spans.get(i).copied().unwrap_or(inst.span);
                    operand_val(a, sp, env, func)
                })
                .collect();
            Val::Op {
                op: op.clone(),
                args,
                span: inst.span,
            }
        }
        Rvalue::Call { callee, args } => {
            let mut vals = vec![Val::Const {
                value: Const::str(callee.clone()),
                span: inst.span,
            }];
            for (i, a) in args.iter().enumerate() {
                let sp = inst.arg_spans.get(i).copied().unwrap_or(inst.span);
                vals.push(operand_val(a, sp, env, func));
            }
            Val::Op {
                op: "call".to_string(),
                args: vals,
                span: inst.span,
            }
        }
        Rvalue::Spawn { stack_top, arg, .. } => Val::Op {
            op: "thread.spawn".to_string(),
            args: vec![
                operand_val(stack_top, inst.span, env, func),
                operand_val(arg, inst.span, env, func),
            ],
            span: inst.span,
        },
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => Val::Op {
            op: "select".to_string(),
            args: vec![
                operand_val(cond, inst.span, env, func),
                operand_val(then_value, inst.span, env, func),
                operand_val(else_value, inst.span, env, func),
            ],
            span: inst.span,
        },
        Rvalue::MulAddConst { x, mul, add } => Val::Op {
            op: "muladd".to_string(),
            args: vec![
                operand_val(x, inst.span, env, func),
                Val::Const {
                    value: Const::int(*mul, Ty::I64),
                    span: inst.span,
                },
                Val::Const {
                    value: Const::int(*add, Ty::I64),
                    span: inst.span,
                },
            ],
            span: inst.span,
        },
    }
}

fn build_env(insts: &[Inst], func: &Func) -> BTreeMap<SlotId, Val> {
    let mut env: BTreeMap<SlotId, Val> = BTreeMap::new();
    for inst in insts {
        if let InstKind::Assign { dst, value } = &inst.kind {
            if func.slots.get(dst.0).map(|s| s.kind) == Some(SlotKind::Temp) {
                let val = rvalue_val(value, inst, &env, func);
                env.insert(*dst, val);
            }
        }
    }
    env
}

fn reconstruct_cond(func: &Func, block: &Block) -> Option<Val> {
    let Term::Branch { cond, span, .. } = &block.term else {
        return None;
    };
    let env = build_env(&block.insts, func);
    Some(operand_val(cond, *span, &env, func))
}

#[derive(Clone, Copy)]
enum End {
    Target(BlockId),
    Diverge,
}

struct RegionParser<'a> {
    func: &'a Func,
    loops: &'a BTreeMap<BlockId, NaturalLoop>,
}

impl<'a> RegionParser<'a> {
    fn parse_loop_stmts(
        &self,
        nl: &NaturalLoop,
        covered: &mut BTreeSet<BlockId>,
        depth: usize,
    ) -> Result<(Val, Vec<StmtIr>), ()> {
        let header = self.func.blocks.get(nl.header.0).ok_or(())?;
        let cond = reconstruct_cond(self.func, header).ok_or(())?;
        let (stmts, end) = self.parse_from(
            nl.body_start,
            BTreeMap::new(),
            Some(nl.header),
            nl.header,
            covered,
            false,
            depth + 1,
        )?;
        match end {
            End::Target(t) if t == nl.header => Ok((cond, stmts)),
            _ => Err(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn parse_from(
        &self,
        mut bid: BlockId,
        mut env: BTreeMap<SlotId, Val>,
        stop: Option<BlockId>,
        owner: BlockId,
        covered: &mut BTreeSet<BlockId>,
        arm: bool,
        depth: usize,
    ) -> Result<(Vec<StmtIr>, End), ()> {
        if depth > 512 {
            return Err(());
        }
        let mut stmts: Vec<StmtIr> = Vec::new();
        loop {
            if bid.0 >= self.func.blocks.len() {
                return Err(());
            }
            if !covered.insert(bid) {
                return Err(());
            }
            // Вложенный цикл: описание While для внешних сканов + разбор тела.
            if bid != owner && self.loops.contains_key(&bid) {
                let inner = self.loops.get(&bid).unwrap().clone();
                let (cond, body) = self.parse_loop_stmts(&inner, covered, depth + 1)?;
                stmts.push(StmtIr::While {
                    cond,
                    body,
                    span: inner.span,
                });
                bid = inner.exit;
                continue;
            }
            let block = &self.func.blocks[bid.0];
            for inst in &block.insts {
                let val = rvalue_val_inst(&inst.kind, inst, &env, self.func);
                match &inst.kind {
                    InstKind::Assign { dst, .. } => {
                        let Some(slot) = self.func.slots.get(dst.0) else {
                            return Err(());
                        };
                        if slot.kind == SlotKind::Temp && inst.stmt_span.is_none() {
                            env.insert(*dst, val);
                            continue;
                        }
                        if slot.kind == SlotKind::Temp {
                            // Выражение в позиции оператора, результат отброшен.
                            stmts.push(StmtIr::Expr {
                                value: val,
                                span: inst.span,
                            });
                            continue;
                        }
                        let span = inst.stmt_span.unwrap_or(inst.span);
                        let is_let =
                            slot.kind == SlotKind::Local && inst.stmt_span == Some(slot.span);
                        if is_let {
                            stmts.push(StmtIr::Let {
                                dst: *dst,
                                value: val,
                                span,
                            });
                        } else {
                            stmts.push(StmtIr::Set {
                                dst: *dst,
                                value: val,
                                span,
                            });
                        }
                    }
                    InstKind::Eval { .. } => {
                        stmts.push(StmtIr::Expr {
                            value: val,
                            span: inst.span,
                        });
                    }
                }
            }
            match &block.term {
                Term::Jump { target, .. } => {
                    let is_inner_header = *target != owner && self.loops.contains_key(target);
                    if Some(*target) == stop || (arm && !is_inner_header) {
                        return Ok((stmts, End::Target(*target)));
                    }
                    bid = *target;
                }
                Term::Branch {
                    cond,
                    then_bb,
                    else_bb,
                    span,
                } => {
                    let cond_val = operand_val(cond, *span, &env, self.func);
                    let (then_ops, then_end) = self.parse_from(
                        *then_bb,
                        env.clone(),
                        None,
                        owner,
                        covered,
                        true,
                        depth + 1,
                    )?;
                    let merge: Option<BlockId>;
                    let else_ops: Vec<StmtIr>;
                    if let End::Target(t) = then_end {
                        if t == *else_bb {
                            // if без else: else_bb — сразу точка слияния.
                            merge = Some(t);
                            else_ops = Vec::new();
                        } else {
                            let (e_ops, e_end) = self.parse_from(
                                *else_bb,
                                env.clone(),
                                None,
                                owner,
                                covered,
                                true,
                                depth + 1,
                            )?;
                            match e_end {
                                End::Target(te) if te == t => merge = Some(t),
                                End::Diverge => merge = Some(t),
                                _ => return Err(()),
                            }
                            else_ops = e_ops;
                        }
                    } else {
                        // then расходится: else без else_bb — слияние, если
                        // else_bb выделен сразу за then_bb.
                        if *else_bb == BlockId(then_bb.0 + 1) {
                            merge = Some(*else_bb);
                            else_ops = Vec::new();
                        } else {
                            let (e_ops, e_end) = self.parse_from(
                                *else_bb,
                                env.clone(),
                                None,
                                owner,
                                covered,
                                true,
                                depth + 1,
                            )?;
                            match e_end {
                                End::Target(t) => merge = Some(t),
                                End::Diverge => merge = None,
                            }
                            else_ops = e_ops;
                        }
                    }
                    stmts.push(StmtIr::If {
                        cond: cond_val,
                        then_ops,
                        else_ops,
                        span: *span,
                    });
                    match merge {
                        Some(m) => bid = m,
                        None => return Ok((stmts, End::Diverge)),
                    }
                }
                Term::Ret { value, span } => {
                    let val = value
                        .as_ref()
                        .map(|op| operand_val(op, *span, &env, self.func));
                    stmts.push(StmtIr::Ret {
                        value: val,
                        span: *span,
                    });
                    return Ok((stmts, End::Diverge));
                }
                Term::Unreachable { .. } => return Ok((stmts, End::Diverge)),
            }
        }
    }
}

fn rvalue_val_inst(kind: &InstKind, inst: &Inst, env: &BTreeMap<SlotId, Val>, func: &Func) -> Val {
    match kind {
        InstKind::Assign { value, .. } | InstKind::Eval { value } => {
            rvalue_val(value, inst, env, func)
        }
    }
}

fn build_loop_info(func: &Func, nl: &NaturalLoop) -> Option<LoopInfo> {
    let preds = predecessors(&func.blocks);
    let outside: Vec<BlockId> = preds
        .get(&nl.header)
        .into_iter()
        .flatten()
        .copied()
        .filter(|p| !nl.blocks.contains(p))
        .collect();
    if outside.len() != 1 {
        return None;
    }
    let preheader = outside[0];
    let Some(pb) = func.blocks.get(preheader.0) else {
        return None;
    };
    let Term::Jump { target, .. } = &pb.term else {
        return None;
    };
    if *target != nl.header {
        return None;
    }
    let Some(last) = pb.insts.last() else {
        return None;
    };
    let InstKind::Assign { dst: ind, value } = &last.kind else {
        return None;
    };
    let Some(slot) = func.slots.get(ind.0) else {
        return None;
    };
    if slot.kind != SlotKind::Local || slot.ty != Ty::I64 {
        return None;
    }
    if last.stmt_span != Some(slot.span) {
        return None;
    }
    let env = build_env(&pb.insts[..pb.insts.len() - 1], func);
    let init = rvalue_val(value, last, &env, func);
    let header = func.blocks.get(nl.header.0)?;
    let cond = reconstruct_cond(func, header)?;

    // Scope: слоты, определённые вне тела цикла (присваивание вне блоков
    // цикла) и параметры; локальные переменные тела — вне scope.
    let mut outside_assigned: BTreeSet<SlotId> = BTreeSet::new();
    for block in &func.blocks {
        if nl.blocks.contains(&block.id) {
            continue;
        }
        for inst in &block.insts {
            if let InstKind::Assign { dst, .. } = &inst.kind {
                outside_assigned.insert(*dst);
            }
        }
    }
    let mut scope = BTreeMap::new();
    for (i, slot) in func.slots.iter().enumerate() {
        if slot.kind == SlotKind::Temp {
            continue;
        }
        if slot.kind == SlotKind::Param || outside_assigned.contains(&SlotId(i)) {
            scope.insert(SlotId(i), slot.ty);
        }
    }

    let loops_map: BTreeMap<BlockId, NaturalLoop> = natural_loops(func)
        .into_iter()
        .map(|l| (l.header, l))
        .collect();
    let parser = RegionParser {
        func,
        loops: &loops_map,
    };
    let mut covered = BTreeSet::new();
    let (cond2, stmts) = parser.parse_loop_stmts(nl, &mut covered, 0).ok()?;
    let _ = cond;
    let cond = cond2;
    let mut expected = nl.blocks.clone();
    expected.remove(&nl.header);
    if covered != expected {
        return None;
    }
    Some(LoopInfo {
        header: nl.header,
        latch: nl.latch,
        preheader,
        body_start: nl.body_start,
        exit: nl.exit,
        ind: *ind,
        init,
        cond,
        loop_span: nl.span,
        stmts,
        scope,
    })
}

// ---------- анализ и применение ----------

struct Accepted {
    header: BlockId,
    preheader: BlockId,
    plan: Plan,
}

/// Полное объяснение кандидата автовекторизации (этап 51, E51-01): заметка
/// `OptimizationNote` плюс затронутые операции исходника, фактические целевые
/// формы (языковые `avx.*`/`sse.*` операции, созданные понижением) и
/// результат проверки алиасинга. На компиляцию не влияет.
#[derive(Clone, Debug)]
pub struct LoopExplanation {
    pub note: OptimizationNote,
    /// Операции языка тела цикла в порядке IR (пары `(операция, span)` без
    /// дублей; без каркаса индукции — см. [`collect_affected`]).
    pub affected: Vec<(String, Span)>,
    /// Имена операций `avx.*`/`sse.*`, реально созданных `lower_plan` для
    /// этого кандидата (в порядке появления, без дублей); у отклонённых — пусто.
    pub target_forms: Vec<String>,
    /// `proven_independent` | `may_alias` | `not_applicable` | `not_evaluated`.
    pub alias: &'static str,
    /// Выполнялась ли проверка независимости пар load/store.
    pub alias_checked: bool,
}

/// Белый список затронутых операций (этап 51, E51-01): память любого типа,
/// арифметика/сравнения/конверсии `f32.*`/`f64.*` и конверсии `i64 → f32/f64`.
/// Каркас индукции (`i64.lt`, `i64.add i 1`) в него не входит.
fn is_affected_op(op: &str) -> bool {
    op.starts_with("load.")
        || op.starts_with("store.")
        || op.starts_with("f32.")
        || op.starts_with("f64.")
        || op == "i64.to_f32"
        || op == "i64.to_f64"
}

/// Затронутые операции тела цикла: инструкции `Rvalue::Builtin` из блоков
/// natural loop с точными `span` исходника; пары `(операция, span)`
/// дедуплицируются в порядке появления.
fn collect_affected(f: &Func, blocks: &BTreeSet<BlockId>) -> Vec<(String, Span)> {
    let mut out: Vec<(String, Span)> = Vec::new();
    for block in &f.blocks {
        if !blocks.contains(&block.id) {
            continue;
        }
        for inst in &block.insts {
            let value = match &inst.kind {
                InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
            };
            if let Rvalue::Builtin { op, .. } = value {
                if is_affected_op(op) {
                    let pair = (op.clone(), inst.span);
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
        }
    }
    out
}

/// Только анализ: заметки оптимизаций без изменения модуля.
pub fn analyze(
    module: &Module,
    target: &TargetDescription,
    opts: Options,
) -> Vec<OptimizationNote> {
    let mut copy = module.clone();
    analyze_module(&mut copy, target, opts, false, false)
        .into_iter()
        .map(|explanation| explanation.note)
        .collect()
}

/// Анализ с полными объяснениями (этап 51, E51-01). Модуль вызывающего не
/// изменяется: понижение выполняется на внутренней копии, поэтому
/// `target_forms` заполнены и у применённых кандидатов.
pub fn analyze_explained(
    module: &Module,
    target: &TargetDescription,
    opts: Options,
) -> Vec<LoopExplanation> {
    let mut copy = module.clone();
    analyze_module(&mut copy, target, opts, true, true)
}

/// Анализ и векторизация IR-циклов; возвращает заметки в порядке обхода.
pub fn run(
    module: &mut Module,
    target: &TargetDescription,
    opts: Options,
) -> Vec<OptimizationNote> {
    analyze_module(module, target, opts, true, false)
        .into_iter()
        .map(|explanation| explanation.note)
        .collect()
}

/// Анализ и векторизация с полными объяснениями (этап 51, E51-01): то же
/// изменение модуля, что у [`run`], плюс `affected`/`target_forms`/`alias`.
pub fn run_explained(
    module: &mut Module,
    target: &TargetDescription,
    opts: Options,
) -> Vec<LoopExplanation> {
    analyze_module(module, target, opts, true, true)
}

fn analyze_module(
    module: &mut Module,
    target: &TargetDescription,
    opts: Options,
    apply: bool,
    explain: bool,
) -> Vec<LoopExplanation> {
    let mut explanations: Vec<LoopExplanation> = Vec::new();
    for f in module.fns.iter_mut() {
        let loops = natural_loops(f);
        let loops_map: BTreeMap<BlockId, NaturalLoop> =
            loops.iter().cloned().map(|l| (l.header, l)).collect();
        let mut accepted: Vec<(usize, Accepted)> = Vec::new();
        for nl in &loops {
            let affected = if explain {
                collect_affected(f, &nl.blocks)
            } else {
                Vec::new()
            };
            let Some(info) = build_loop_info(f, nl) else {
                // Цикл не разобран как канонический while-регион (ret в теле,
                // неизвестная форма и т. п.) — как и AST-векторизатор,
                // фиксируем машинный отказ, а не молчим.
                explanations.push(LoopExplanation {
                    note: OptimizationNote {
                        function: f.name.clone(),
                        span: nl.span,
                        loop_span: nl.span,
                        pass: "vectorize",
                        status: OptimizationStatus::Rejected,
                        reason: OptimizationReason::UnsupportedExpression,
                    },
                    affected,
                    target_forms: Vec::new(),
                    alias: "not_evaluated",
                    alias_checked: false,
                });
                continue;
            };
            let _ = &loops_map;
            match plan::plan_loop(f, &info, target, opts.vec_reduce) {
                PlanOutcome::Applied(plan) => {
                    let alias_checked = plan.alias_checked;
                    let alias = if alias_checked {
                        "proven_independent"
                    } else {
                        "not_applicable"
                    };
                    explanations.push(LoopExplanation {
                        note: OptimizationNote {
                            function: f.name.clone(),
                            span: plan.applied_span,
                            loop_span: info.loop_span,
                            pass: "vectorize",
                            status: OptimizationStatus::Applied,
                            reason: plan.strategy.reason(),
                        },
                        affected,
                        target_forms: Vec::new(),
                        alias,
                        alias_checked,
                    });
                    accepted.push((
                        explanations.len() - 1,
                        Accepted {
                            header: nl.header,
                            preheader: info.preheader,
                            plan,
                        },
                    ));
                }
                PlanOutcome::Rejected(rej) => {
                    let alias_checked = rej.reason == OptimizationReason::PossibleAlias;
                    explanations.push(LoopExplanation {
                        note: OptimizationNote {
                            function: f.name.clone(),
                            span: rej.span,
                            loop_span: info.loop_span,
                            pass: "vectorize",
                            status: OptimizationStatus::Rejected,
                            reason: rej.reason,
                        },
                        affected,
                        target_forms: Vec::new(),
                        alias: if alias_checked {
                            "may_alias"
                        } else {
                            "not_evaluated"
                        },
                        alias_checked,
                    });
                }
                PlanOutcome::Ignored => {}
            }
        }
        if apply {
            for (index, acc) in accepted {
                let forms = lower_plan(f, &acc, explain);
                if explain {
                    explanations[index].target_forms = forms;
                }
            }
        }
    }
    explanations
}

// ---------- понижение плана обратно в IR ----------

fn unique_name(func: &Func, base: &str) -> String {
    if func.slots.iter().all(|s| s.name != base) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if func.slots.iter().all(|s| s.name != candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn alloc_slot(func: &mut Func, base: &str, ty: Ty, kind: SlotKind, span: Span) -> SlotId {
    let name = unique_name(func, base);
    let id = SlotId(func.slots.len());
    func.slots.push(Slot {
        id,
        name,
        ty,
        kind,
        span,
    });
    id
}

fn inst(kind: InstKind, span: Span, arg_spans: Vec<Span>) -> Inst {
    Inst {
        kind,
        span,
        stmt_span: None,
        arg_spans,
    }
}

struct VecEmitter<'a> {
    func: &'a mut Func,
    plan: &'a Plan,
    temp_counter: usize,
    vec_temp: BTreeMap<SlotId, SlotId>,
    bcasts: Vec<(Val, SlotId)>,
    all_ones: Option<SlotId>,
    acc_vec: Vec<SlotId>,
    vec_iv: SlotId,
}

impl<'a> VecEmitter<'a> {
    fn fresh_temp(&mut self, ty: Ty, span: Span) -> SlotId {
        loop {
            let name = format!("$v{}", self.temp_counter);
            self.temp_counter += 1;
            if self.func.slots.iter().all(|s| s.name != name) {
                let id = SlotId(self.func.slots.len());
                self.func.slots.push(Slot {
                    id,
                    name,
                    ty,
                    kind: SlotKind::Temp,
                    span,
                });
                return id;
            }
        }
    }

    fn vec_temp_slot(&mut self, orig: SlotId, elem: Elem, span: Span) -> SlotId {
        if let Some(id) = self.vec_temp.get(&orig) {
            return *id;
        }
        let name = self
            .func
            .slots
            .get(orig.0)
            .map(|s| format!("__vec_{}", s.name))
            .unwrap_or_else(|| format!("__vec_t{}", orig.0));
        let id = alloc_slot(self.func, &name, elem.vec, SlotKind::Local, span);
        self.vec_temp.insert(orig, id);
        id
    }

    fn neg_zero_val(&self, span: Span) -> Val {
        let lit = Val::Const {
            value: Const::float(-0.0),
            span,
        };
        match self.plan.elem.scalar {
            Ty::F64 => lit,
            Ty::F32 => Val::Op {
                op: "f64.to_f32".to_string(),
                args: vec![lit],
                span,
            },
            _ => lit,
        }
    }

    fn hoist_bcast(&mut self, scalar: Val) -> Val {
        if let Some((_, id)) = self
            .bcasts
            .iter()
            .find(|(e, _)| plan::same_expr(e, &scalar))
        {
            return Val::Slot {
                id: *id,
                ty: self.plan.elem.vec,
                span: scalar.span(),
            };
        }
        let base = format!("__vec_b{}", self.bcasts.len());
        let span = scalar.span();
        let id = alloc_slot(self.func, &base, self.plan.elem.vec, SlotKind::Local, span);
        self.bcasts.push((scalar.clone(), id));
        Val::Slot {
            id,
            ty: self.plan.elem.vec,
            span,
        }
    }

    fn emit_operand(&mut self, out: &mut Vec<Inst>, val: &Val) -> Operand {
        match val {
            Val::Const { value, .. } => Operand::Const(value.clone()),
            Val::Slot { id, .. } => Operand::Slot(*id),
            Val::Op { op, args, span } => {
                let mut operands = Vec::with_capacity(args.len());
                let mut spans = Vec::with_capacity(args.len());
                for a in args {
                    spans.push(a.span());
                    operands.push(self.emit_operand(out, a));
                }
                let ret = sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void);
                if matches!(ret, Ty::Void | Ty::Never) {
                    out.push(inst(
                        InstKind::Eval {
                            value: Rvalue::Builtin {
                                op: op.clone(),
                                args: operands,
                            },
                        },
                        *span,
                        spans,
                    ));
                    Operand::Const(Const::int(0, Ty::I64))
                } else {
                    let t = self.fresh_temp(ret, *span);
                    out.push(inst(
                        InstKind::Assign {
                            dst: t,
                            value: Rvalue::Builtin {
                                op: op.clone(),
                                args: operands,
                            },
                        },
                        *span,
                        spans,
                    ));
                    Operand::Slot(t)
                }
            }
        }
    }

    fn emit_assign(
        &mut self,
        out: &mut Vec<Inst>,
        dst: SlotId,
        val: &Val,
        span_override: Option<Span>,
    ) {
        match val {
            Val::Const { value, span } => {
                out.push(inst(
                    InstKind::Assign {
                        dst,
                        value: Rvalue::Const(value.clone()),
                    },
                    span_override.unwrap_or(*span),
                    Vec::new(),
                ));
            }
            Val::Slot { id, span, .. } => {
                if *id != dst {
                    out.push(inst(
                        InstKind::Assign {
                            dst,
                            value: Rvalue::Copy(*id),
                        },
                        span_override.unwrap_or(*span),
                        Vec::new(),
                    ));
                }
            }
            Val::Op { op, args, span } => {
                let mut operands = Vec::with_capacity(args.len());
                let mut spans = Vec::with_capacity(args.len());
                for a in args {
                    spans.push(a.span());
                    operands.push(self.emit_operand(out, a));
                }
                let ret = sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void);
                let sp = span_override.unwrap_or(*span);
                if matches!(ret, Ty::Void | Ty::Never) {
                    out.push(inst(
                        InstKind::Eval {
                            value: Rvalue::Builtin {
                                op: op.clone(),
                                args: operands,
                            },
                        },
                        sp,
                        spans,
                    ));
                } else {
                    out.push(inst(
                        InstKind::Assign {
                            dst,
                            value: Rvalue::Builtin {
                                op: op.clone(),
                                args: operands,
                            },
                        },
                        sp,
                        spans,
                    ));
                }
            }
        }
    }

    fn emit_eval(&mut self, out: &mut Vec<Inst>, op: &str, args: &[Val], span: Span) {
        let mut operands = Vec::with_capacity(args.len());
        let mut spans = Vec::with_capacity(args.len());
        for a in args {
            spans.push(a.span());
            operands.push(self.emit_operand(out, a));
        }
        out.push(inst(
            InstKind::Eval {
                value: Rvalue::Builtin {
                    op: op.to_string(),
                    args: operands,
                },
            },
            span,
            spans,
        ));
    }

    fn vec_offset(&self, res: Option<&Val>, shift: i64, span: Span) -> Val {
        let elem = self.plan.elem;
        let base = Val::Op {
            op: "i64.mul".to_string(),
            args: vec![
                Val::Slot {
                    id: self.vec_iv,
                    ty: Ty::I64,
                    span,
                },
                plan::int_val(elem.size, span),
            ],
            span,
        };
        match (res, shift) {
            (None, 0) => base,
            (Some(r), 0) => Val::Op {
                op: "i64.add".to_string(),
                args: vec![base, r.clone()],
                span,
            },
            (None, s) => Val::Op {
                op: "i64.add".to_string(),
                args: vec![base, plan::int_val(s, span)],
                span,
            },
            (Some(r), s) => Val::Op {
                op: "i64.add".to_string(),
                args: vec![
                    base,
                    Val::Op {
                        op: "i64.add".to_string(),
                        args: vec![r.clone(), plan::int_val(s, span)],
                        span,
                    },
                ],
                span,
            },
        }
    }

    fn vec_value(&mut self, e: &Val, cur: &BTreeMap<SlotId, Val>, shift: i64) -> Val {
        let elem = self.plan.elem;
        match e {
            Val::Slot { id, span, .. } => {
                if let Some(v) = cur.get(id) {
                    return v.clone();
                }
                if self.plan.temps.contains(id) {
                    if let Some(vec) = self.vec_temp.get(id) {
                        return Val::Slot {
                            id: *vec,
                            ty: elem.vec,
                            span: *span,
                        };
                    }
                    return self.hoist_bcast(e.clone());
                }
                self.hoist_bcast(e.clone())
            }
            Val::Op { op, args, span } => {
                if let Some(vop) = plan::vec_arith_op(op) {
                    if args.len() == 2 {
                        let a = self.vec_value(&args[0], cur, shift);
                        let b = self.vec_value(&args[1], cur, shift);
                        return Val::Op {
                            op: format!("{vop}_{}", elem.suffix),
                            args: vec![a, b],
                            span: *span,
                        };
                    }
                    return e.clone();
                }
                if plan::conv_result_ty(op).is_some() {
                    let conv = Val::Op {
                        op: op.clone(),
                        args: args.clone(),
                        span: *span,
                    };
                    return self.hoist_bcast(conv);
                }
                if op.starts_with("load.") && args.len() == 2 {
                    let (coef, res) =
                        plan::affine(&args[1], self.plan.ind, &self.plan.aff, &self.plan.scope)
                            .unwrap_or((0, None));
                    if coef == 0 {
                        // Инвариантная загрузка: broadcast на месте
                        // использования; смещение — разрешённый остаток
                        // (без ссылок на локальные i64-переменные тела).
                        let offset = res.clone().unwrap_or(Val::Const {
                            value: Const::int(0, Ty::I64),
                            span: *span,
                        });
                        let load = Val::Op {
                            op: op.clone(),
                            args: vec![args[0].clone(), offset],
                            span: *span,
                        };
                        return Val::Op {
                            op: elem.bcast.to_string(),
                            args: vec![load],
                            span: *span,
                        };
                    }
                    let off = self.vec_offset(res.as_ref(), shift, *span);
                    return Val::Op {
                        op: format!("avx.load_{}", elem.suffix),
                        args: vec![args[0].clone(), off],
                        span: *span,
                    };
                }
                e.clone()
            }
            Val::Const { .. } => self.hoist_bcast(e.clone()),
        }
    }

    fn vec_mask(
        &mut self,
        e: &Val,
        cur: &BTreeMap<SlotId, Val>,
        shift: i64,
        all_ones: &Val,
    ) -> Val {
        let elem = self.plan.elem;
        let Val::Op { op, args, span } = e else {
            unreachable!("validate_mask гарантирует Op")
        };
        if let Some(pred) = plan::float_cmp_pred(op) {
            let a = self.vec_value(&args[0], cur, shift);
            let b = self.vec_value(&args[1], cur, shift);
            return Val::Op {
                op: format!("avx.cmp_{pred}_{}", elem.suffix),
                args: vec![a, b],
                span: *span,
            };
        }
        if op == "i64.and" || op == "i64.or" {
            let a = self.vec_mask(&args[0], cur, shift, all_ones);
            let b = self.vec_mask(&args[1], cur, shift, all_ones);
            let vop = if op == "i64.and" { "and" } else { "or" };
            return Val::Op {
                op: format!("avx.{vop}_{}", elem.suffix),
                args: vec![a, b],
                span: *span,
            };
        }
        let inner = if matches!(
            args.get(1),
            Some(Val::Const { value, .. }) if matches!(value.value, ConstValue::Int(0))
        ) {
            &args[0]
        } else {
            &args[1]
        };
        let m = self.vec_mask(inner, cur, shift, all_ones);
        Val::Op {
            op: format!("avx.xor_{}", elem.suffix),
            args: vec![m, all_ones.clone()],
            span: *span,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_ops(
        &mut self,
        ops: &[BodyOp],
        shift: i64,
        in_branch: bool,
        all_ones: &Val,
        cur: &mut BTreeMap<SlotId, Val>,
        acc_delta: &mut Option<Val>,
        out: &mut Vec<Inst>,
        acc_idx: i64,
    ) {
        let elem = self.plan.elem;
        for op in ops {
            match op {
                BodyOp::LetTemp { dst, value, span } => {
                    let v = self.vec_value(value, cur, shift);
                    let slot = self.vec_temp_slot(*dst, elem, *span);
                    self.emit_assign(out, slot, &v, None);
                }
                BodyOp::SetTemp { dst, value, span } => {
                    let v = self.vec_value(value, cur, shift);
                    if in_branch {
                        cur.insert(*dst, v);
                    } else {
                        let slot = self.vec_temp_slot(*dst, elem, *span);
                        self.emit_assign(out, slot, &v, None);
                    }
                }
                BodyOp::Store {
                    base,
                    res,
                    value,
                    span,
                } => {
                    let off = self.vec_offset(res.as_ref(), shift, *span);
                    let val = self.vec_value(value, cur, shift);
                    let base_v = base.clone();
                    let op_name = format!("avx.store_{}", elem.suffix);
                    self.emit_eval(out, &op_name, &[base_v, off, val], *span);
                }
                BodyOp::Reduce { acc, value, span } => {
                    let v = self.vec_value(value, cur, shift);
                    if in_branch {
                        *acc_delta = Some(v);
                    } else {
                        let aname = self.acc_vec[acc_idx as usize];
                        let add = Val::Op {
                            op: format!("avx.add_{}", elem.suffix),
                            args: vec![
                                Val::Slot {
                                    id: aname,
                                    ty: elem.vec,
                                    span: *span,
                                },
                                v,
                            ],
                            span: *span,
                        };
                        self.emit_assign(out, aname, &add, Some(*span));
                        let _ = acc;
                    }
                }
                BodyOp::IfMask {
                    cond,
                    then_ops,
                    else_ops,
                    span,
                } => {
                    let mask = self.vec_mask(cond, cur, shift, all_ones);
                    let mut t_cur = cur.clone();
                    let mut e_cur = cur.clone();
                    let mut t_delta = None;
                    let mut e_delta = None;
                    self.emit_ops(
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
                        if let (Some(acc), Some(delta)) = (self.plan.reduce_acc, t_delta) {
                            let aname = self.acc_vec[acc_idx as usize];
                            let negzero = self.neg_zero_val(*span);
                            let negzero = self.hoist_bcast(negzero);
                            let masked = Val::Op {
                                op: format!("avx.blendv_{}", elem.suffix),
                                args: vec![negzero, delta, mask],
                                span: *span,
                            };
                            let add = Val::Op {
                                op: format!("avx.add_{}", elem.suffix),
                                args: vec![
                                    Val::Slot {
                                        id: aname,
                                        ty: elem.vec,
                                        span: *span,
                                    },
                                    masked,
                                ],
                                span: *span,
                            };
                            self.emit_assign(out, aname, &add, Some(*span));
                            let _ = acc;
                        }
                        continue;
                    }
                    let mut names: BTreeSet<SlotId> = BTreeSet::new();
                    names.extend(t_cur.keys().copied());
                    names.extend(e_cur.keys().copied());
                    for name in names {
                        let fallback = || {
                            let id = *self.vec_temp.get(&name).unwrap_or(&name);
                            Val::Slot {
                                id,
                                ty: elem.vec,
                                span: *span,
                            }
                        };
                        let a = t_cur.get(&name).cloned().unwrap_or_else(fallback);
                        let b = e_cur.get(&name).cloned().unwrap_or_else(fallback);
                        let blend = Val::Op {
                            op: format!("avx.blendv_{}", elem.suffix),
                            args: vec![b, a, mask.clone()],
                            span: *span,
                        };
                        if in_branch {
                            cur.insert(name, blend);
                        } else {
                            let slot = self.vec_temp_slot(name, elem, *span);
                            self.emit_assign(out, slot, &blend, None);
                        }
                    }
                }
            }
        }
    }
}

fn parse_widening_i64(val: &Val) -> Option<i64> {
    match val {
        Val::Const { value, .. } => match &value.value {
            ConstValue::Int(v) => Some(*v),
            _ => None,
        },
        _ => None,
    }
}

/// Разложить успешный план обратно в IR-блоки (нижний уровень E58-05).
fn lower_plan(f: &mut Func, acc: &Accepted, collect_forms: bool) -> Vec<String> {
    let plan = &acc.plan;
    let elem = plan.elem;
    let loop_span = plan.loop_span;
    // Границы изменений preheader и новых блоков: по ним collect_vector_forms
    // находит операции, созданные именно этим понижением (этап 51, E51-01).
    let pre_start = if collect_forms {
        f.blocks
            .get(acc.preheader.0)
            .map(|b| b.insts.len())
            .unwrap_or(0)
    } else {
        0
    };

    // Предварительно распределяем слоты, которые нужны ссылками в теле.
    let all_ones_slot = if plan.needs_all_ones {
        Some(alloc_slot(
            f,
            &format!(
                "__vec_allones_{}",
                f.slots
                    .get(plan.ind.0)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| plan.ind.0.to_string())
            ),
            elem.vec,
            SlotKind::Local,
            loop_span,
        ))
    } else {
        None
    };
    let acc_vec: Vec<SlotId> = if let Some(acc_slot) = plan.reduce_acc {
        let base = f
            .slots
            .get(acc_slot.0)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| acc_slot.0.to_string());
        (0..plan.n_accs)
            .map(|k| {
                let name = if REDUCE_ACCS == 1 {
                    format!("__vec_acc_{base}")
                } else {
                    format!("__vec_acc_{base}_{k}")
                };
                alloc_slot(f, &name, elem.vec, SlotKind::Local, loop_span)
            })
            .collect()
    } else {
        Vec::new()
    };
    let vec_iv = alloc_slot(
        f,
        &format!(
            "__vec_iv_{}",
            f.slots
                .get(plan.ind.0)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| plan.ind.0.to_string())
        ),
        Ty::I64,
        SlotKind::Local,
        loop_span,
    );

    let base_blocks = f.blocks.len();
    let vec_enter_id = BlockId(base_blocks);
    let vec_header_id = BlockId(base_blocks + 1);
    let vec_body_id = BlockId(base_blocks + 2);
    let vec_exit_id = BlockId(base_blocks + 3);
    let finalize_id = plan.reduce_acc.map(|_| BlockId(base_blocks + 4));

    let mut emitter = VecEmitter {
        func: f,
        plan,
        temp_counter: 0,
        vec_temp: BTreeMap::new(),
        bcasts: Vec::new(),
        all_ones: all_ones_slot,
        acc_vec,
        vec_iv,
    };

    let all_ones_val = Val::Slot {
        id: emitter.all_ones.unwrap_or(emitter.vec_iv),
        ty: elem.vec,
        span: loop_span,
    };
    let mut body_insts: Vec<Inst> = Vec::new();
    for k in 0..plan.n_accs {
        let shift = k * elem.lanes * elem.size;
        let mut cur = BTreeMap::new();
        let mut acc_delta = None;
        emitter.emit_ops(
            &plan.ops,
            shift,
            false,
            &all_ones_val,
            &mut cur,
            &mut acc_delta,
            &mut body_insts,
            k,
        );
    }
    // Инкремент индукционной переменной векторного цикла.
    let inc = Val::Op {
        op: "i64.add".to_string(),
        args: vec![
            Val::Slot {
                id: emitter.vec_iv,
                ty: Ty::I64,
                span: loop_span,
            },
            plan::int_val(plan.step, loop_span),
        ],
        span: loop_span,
    };
    emitter.emit_assign(&mut body_insts, emitter.vec_iv, &inc, Some(loop_span));

    // Preheader: all-ones, нулевые векторные аккумуляторы, broadcast-ы,
    // guard `N >= i64::MIN + step`.
    let mut pre_insts: Vec<Inst> = Vec::new();
    if let Some(slot) = emitter.all_ones {
        let allones_op = if elem.suffix == "pd" {
            "avx.all_ones_pd"
        } else {
            "avx.all_ones_ps"
        };
        let val = Val::Op {
            op: allones_op.to_string(),
            args: Vec::new(),
            span: loop_span,
        };
        emitter.emit_assign(&mut pre_insts, slot, &val, Some(loop_span));
    }
    let negzero = emitter.neg_zero_val(loop_span);
    for k in 0..emitter.acc_vec.len() {
        let slot = emitter.acc_vec[k];
        let val = Val::Op {
            op: elem.bcast.to_string(),
            args: vec![negzero.clone()],
            span: loop_span,
        };
        emitter.emit_assign(&mut pre_insts, slot, &val, Some(loop_span));
    }
    let bcasts = std::mem::take(&mut emitter.bcasts);
    for (scalar, slot) in bcasts {
        let span = scalar.span();
        let val = Val::Op {
            op: elem.bcast.to_string(),
            args: vec![scalar],
            span,
        };
        emitter.emit_assign(&mut pre_insts, slot, &val, Some(span));
    }
    let guard = Val::Op {
        op: "i64.ge".to_string(),
        args: vec![
            plan.n_expr.clone(),
            plan::int_val(i64::MIN + plan.step, loop_span),
        ],
        span: loop_span,
    };
    let guard_operand = emitter.emit_operand(&mut pre_insts, &guard);

    // Новые блоки: vec_enter, vec_header, vec_body, vec_exit, [finalize].

    let mut enter_insts = Vec::new();
    enter_insts.push(inst(
        InstKind::Assign {
            dst: vec_iv,
            value: Rvalue::Copy(plan.ind),
        },
        loop_span,
        Vec::new(),
    ));

    let mut header_insts = Vec::new();
    let bound = match parse_widening_i64(&plan.n_expr).and_then(|n| n.checked_sub(plan.step)) {
        Some(b) => plan::int_val(b, loop_span),
        None => Val::Op {
            op: "i64.sub".to_string(),
            args: vec![plan.n_expr.clone(), plan::int_val(plan.step, loop_span)],
            span: loop_span,
        },
    };
    let bound_op = emitter.emit_operand(&mut header_insts, &bound);
    let cond = Val::Op {
        op: "i64.le".to_string(),
        args: vec![
            Val::Slot {
                id: vec_iv,
                ty: Ty::I64,
                span: loop_span,
            },
            match bound_op {
                Operand::Const(c) => Val::Const {
                    value: c,
                    span: loop_span,
                },
                Operand::Slot(id) => Val::Slot {
                    id,
                    ty: Ty::I64,
                    span: loop_span,
                },
            },
        ],
        span: loop_span,
    };
    let cond_operand = emitter.emit_operand(&mut header_insts, &cond);

    let mut exit_insts = Vec::new();
    exit_insts.push(inst(
        InstKind::Assign {
            dst: plan.ind,
            value: Rvalue::Copy(vec_iv),
        },
        loop_span,
        Vec::new(),
    ));

    let mut finalize_insts = Vec::new();
    if plan.reduce_acc.is_some() {
        let tree = tree_sum(&emitter.acc_vec, elem.suffix, loop_span);
        let red = Val::Op {
            op: format!("avx.reduce_add_{}", elem.suffix),
            args: vec![tree],
            span: loop_span,
        };
        let add_op = if elem.scalar == Ty::F64 {
            "f64.add"
        } else {
            "f32.add"
        };
        let acc_slot = plan.reduce_acc.unwrap();
        let root = Val::Op {
            op: add_op.to_string(),
            args: vec![
                Val::Slot {
                    id: acc_slot,
                    ty: elem.scalar,
                    span: loop_span,
                },
                red,
            ],
            span: loop_span,
        };
        emitter.emit_assign(&mut finalize_insts, acc_slot, &root, Some(loop_span));
    }

    // Обновляем preheader: добавляем prelude и guard-ветвление.
    let func = emitter.func;
    if let Some(pb) = func.blocks.get_mut(acc.preheader.0) {
        pb.insts.extend(pre_insts);
        pb.term = Term::Branch {
            cond: guard_operand,
            then_bb: vec_enter_id,
            else_bb: finalize_id.unwrap_or(BlockId(acc.header.0)),
            span: loop_span,
        };
    }

    let after_vector = finalize_id.unwrap_or(BlockId(acc.header.0));
    let term = |target: BlockId| Term::Jump {
        target,
        span: loop_span,
    };
    let mut new_blocks = vec![
        Block {
            id: vec_enter_id,
            label: format!("bb{}", vec_enter_id.0),
            insts: enter_insts,
            term: term(vec_header_id),
        },
        Block {
            id: vec_header_id,
            label: format!("bb{}", vec_header_id.0),
            insts: header_insts,
            term: Term::Branch {
                cond: cond_operand,
                then_bb: vec_body_id,
                else_bb: vec_exit_id,
                span: loop_span,
            },
        },
        Block {
            id: vec_body_id,
            label: format!("bb{}", vec_body_id.0),
            insts: body_insts,
            term: term(vec_header_id),
        },
        Block {
            id: vec_exit_id,
            label: format!("bb{}", vec_exit_id.0),
            insts: exit_insts,
            term: term(after_vector),
        },
    ];
    if let Some(fid) = finalize_id {
        new_blocks.push(Block {
            id: fid,
            label: format!("bb{}", fid.0),
            insts: finalize_insts,
            term: term(BlockId(acc.header.0)),
        });
    }
    func.blocks.extend(new_blocks);
    let mut forms = Vec::new();
    if collect_forms {
        collect_vector_forms(f, acc.preheader, pre_start, base_blocks, &mut forms);
    }
    forms
}

/// Имена операций `avx.*`/`sse.*`, реально созданных понижением плана:
/// добавленные инструкции preheader и новые блоки (с `base_blocks`), в
/// порядке появления, без дублей.
fn collect_vector_forms(
    f: &Func,
    preheader: BlockId,
    pre_start: usize,
    base_blocks: usize,
    out: &mut Vec<String>,
) {
    let mut record = |op: &str| {
        if (op.starts_with("avx.") || op.starts_with("sse.")) && !out.iter().any(|seen| seen == op)
        {
            out.push(op.to_string());
        }
    };
    if let Some(block) = f.blocks.get(preheader.0) {
        for inst in block.insts.iter().skip(pre_start) {
            if let Rvalue::Builtin { op, .. } = inst_value(inst) {
                record(op);
            }
        }
    }
    for block in f.blocks.iter().skip(base_blocks) {
        for inst in &block.insts {
            if let Rvalue::Builtin { op, .. } = inst_value(inst) {
                record(op);
            }
        }
    }
}

fn inst_value(inst: &Inst) -> &Rvalue {
    match &inst.kind {
        InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
    }
}

fn tree_sum(names: &[SlotId], sfx: &str, span: Span) -> Val {
    if names.len() == 1 {
        return Val::Slot {
            id: names[0],
            ty: if sfx == "pd" { Ty::Vec4d } else { Ty::Vec8f },
            span,
        };
    }
    let mid = names.len() / 2;
    Val::Op {
        op: format!("avx.add_{sfx}"),
        args: vec![
            tree_sum(&names[..mid], sfx, span),
            tree_sum(&names[mid..], sfx, span),
        ],
        span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::optnote::OptimizationReason;
    use crate::target;

    fn module(src: &str) -> Module {
        let tokens = crate::lexer::tokenize(src).expect("лексер");
        let prog = crate::parser::parse(&tokens).expect("парсер");
        crate::sema::check(&prog).expect("sema");
        crate::ir::build(&prog).expect("build")
    }

    const ELEMENTWISE: &str = "(fn _start () void\n\
      (let (p ptr) (alloc_aligned 64 64))\n\
      (let (i i64) 0)\n\
      (while (i64.lt i 8)\n\
        (store.f64 p (i64.mul i 8)\n\
          (f64.add (load.f64 p (i64.mul i 8)) 1.0))\n\
        (set i (i64.add i 1)))\n\
      (sys.exit 0))\n";

    #[test]
    fn lowers_elementwise_loop_to_vector_ir_and_is_deterministic() {
        let mut m = module(ELEMENTWISE);
        let before = crate::ir::dump(&m);
        let notes = run(&mut m, target::active(), Options::default());
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].status, OptimizationStatus::Applied);
        assert_eq!(notes[0].reason, OptimizationReason::AppliedElementwise);
        crate::ir::verify(&m, target::active()).expect("verify после векторизации");
        let after = crate::ir::dump(&m);
        assert_ne!(before, after);
        for needle in ["avx.load_pd", "avx.store_pd", "i64.ge", "i64.le"] {
            assert!(after.contains(needle), "в дампе нет {needle}:\n{after}");
        }
        let mut m2 = module(ELEMENTWISE);
        let notes2 = run(&mut m2, target::active(), Options::default());
        assert_eq!(
            notes
                .iter()
                .map(|n| (n.span, n.loop_span, n.reason))
                .collect::<Vec<_>>(),
            notes2
                .iter()
                .map(|n| (n.span, n.loop_span, n.reason))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            after,
            crate::ir::dump(&m2),
            "векторизация недетерминирована"
        );
    }

    #[test]
    fn plan_masked_and_reduction_loops_emit_masks_and_reduce() {
        let masked = "(fn _start () void\n\
          (let (x ptr) (alloc_aligned 64 64))\n\
          (let (i i64) 0)\n\
          (while (i64.lt i 8)\n\
            (let (v f64) (load.f64 x (i64.mul i 8)))\n\
            (let (r f64) 0.0)\n\
            (if (f64.gt v 0.0) (set r v))\n\
            (store.f64 x (i64.mul i 8) r)\n\
            (set i (i64.add i 1)))\n\
          (sys.exit 0))\n";
        let mut m = module(masked);
        let notes = run(&mut m, target::active(), Options::default());
        assert_eq!(notes[0].reason, OptimizationReason::AppliedMasked);
        crate::ir::verify(&m, target::active()).expect("verify masked");
        let dump = crate::ir::dump(&m);
        assert!(dump.contains("avx.blendv_pd"), "{dump}");
        assert!(dump.contains("avx.cmp_gt_pd"), "{dump}");

        let reduction = "(fn _start () void\n\
          (let (x ptr) (alloc_aligned 64 64))\n\
          (let (acc f64) 0.0)\n\
          (let (i i64) 0)\n\
          (while (i64.lt i 8)\n\
            (set acc (f64.add acc (load.f64 x (i64.mul i 8))))\n\
            (set i (i64.add i 1)))\n\
          (sys.exit 0))\n";
        let mut m = module(reduction);
        let notes = run(&mut m, target::active(), Options { vec_reduce: true });
        assert_eq!(notes[0].reason, OptimizationReason::AppliedReduction);
        crate::ir::verify(&m, target::active()).expect("verify reduction");
        let dump = crate::ir::dump(&m);
        assert!(dump.contains("avx.reduce_add_pd"), "{dump}");
        // Без --vec-reduce — отказ с прежней причиной, IR не меняется.
        let mut m = module(reduction);
        let before = crate::ir::dump(&m);
        let notes = run(&mut m, target::active(), Options::default());
        assert_eq!(notes[0].status, OptimizationStatus::Rejected);
        assert_eq!(
            notes[0].reason,
            OptimizationReason::FloatReassociationDisabled
        );
        assert_eq!(before, crate::ir::dump(&m));
    }

    #[test]
    fn alias_reject_leaves_ir_unchanged() {
        let src = "(fn _start () void\n\
          (let (x ptr) (alloc_aligned 64 64))\n\
          (let (i i64) 0)\n\
          (while (i64.lt i 8)\n\
            (store.f64 x (i64.mul i 8)\n\
              (load.f64 x (i64.mul (i64.sub i 1) 8)))\n\
            (set i (i64.add i 1)))\n\
          (sys.exit 0))\n";
        let mut m = module(src);
        let before = crate::ir::dump(&m);
        let notes = run(&mut m, target::active(), Options::default());
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].reason, OptimizationReason::PossibleAlias);
        assert_eq!(before, crate::ir::dump(&m));
    }

    #[test]
    fn run_explained_reports_forms_affected_and_alias() {
        let m = module(ELEMENTWISE);
        let before = crate::ir::dump(&m);
        let explained = analyze_explained(&m, target::active(), Options::default());
        assert_eq!(
            before,
            crate::ir::dump(&m),
            "analyze_explained не меняет модуль"
        );
        assert_eq!(explained.len(), 1);
        let e = &explained[0];
        assert_eq!(e.note.status, OptimizationStatus::Applied);
        assert_eq!(e.alias, "proven_independent");
        assert!(e.alias_checked);
        let ops: Vec<&str> = e.affected.iter().map(|(op, _)| op.as_str()).collect();
        for expected in ["load.f64", "f64.add", "store.f64"] {
            assert!(ops.contains(&expected), "нет {expected} в {ops:?}");
        }
        assert!(
            !ops.iter().any(|op| *op == "i64.lt" || *op == "i64.add"),
            "каркас индукции не должен попадать в affected: {ops:?}"
        );
        for (op, span) in &e.affected {
            assert!(span.line >= 1 && span.col >= 1, "{op}: {span:?}");
        }
        for form in ["avx.load_pd", "avx.add_pd", "avx.store_pd"] {
            assert!(
                e.target_forms.iter().any(|f| f == form),
                "нет {form}: {:?}",
                e.target_forms
            );
        }
        let forms = e.target_forms.clone();
        let mut m1 = module(ELEMENTWISE);
        let mut m2 = module(ELEMENTWISE);
        let ex = run_explained(&mut m1, target::active(), Options::default());
        let notes = run(&mut m2, target::active(), Options::default());
        assert_eq!(ex.len(), notes.len());
        assert_eq!(ex[0].note.span, notes[0].span);
        assert_eq!(ex[0].note.reason, notes[0].reason);
        assert_eq!(ex[0].target_forms, forms);
        assert_eq!(crate::ir::dump(&m1), crate::ir::dump(&m2));
    }

    #[test]
    fn explained_rejections_have_alias_and_empty_forms() {
        let alias = "(fn _start () void\n\
          (let (x ptr) (alloc_aligned 64 64))\n\
          (let (i i64) 0)\n\
          (while (i64.lt i 8)\n\
            (store.f64 x (i64.mul i 8)\n\
              (load.f64 x (i64.mul (i64.sub i 1) 8)))\n\
            (set i (i64.add i 1)))\n\
          (sys.exit 0))\n";
        let explained = analyze_explained(&module(alias), target::active(), Options::default());
        assert_eq!(explained.len(), 1);
        assert_eq!(explained[0].note.reason, OptimizationReason::PossibleAlias);
        assert_eq!(explained[0].alias, "may_alias");
        assert!(explained[0].alias_checked);
        assert!(explained[0].target_forms.is_empty());
        assert!(!explained[0].affected.is_empty());

        let reduction = "(fn _start () void\n\
          (let (x ptr) (alloc_aligned 64 64))\n\
          (let (acc f64) 0.0)\n\
          (let (i i64) 0)\n\
          (while (i64.lt i 8)\n\
            (set acc (f64.add acc (load.f64 x (i64.mul i 8))))\n\
            (set i (i64.add i 1)))\n\
          (sys.exit 0))\n";
        let explained = analyze_explained(&module(reduction), target::active(), Options::default());
        assert_eq!(
            explained[0].note.reason,
            OptimizationReason::FloatReassociationDisabled
        );
        assert_eq!(explained[0].alias, "not_evaluated");
        assert!(!explained[0].alias_checked);
        assert!(explained[0].target_forms.is_empty());

        let explained = analyze_explained(
            &module(reduction),
            target::active(),
            Options { vec_reduce: true },
        );
        assert_eq!(explained[0].note.status, OptimizationStatus::Applied);
        assert_eq!(explained[0].alias, "not_applicable");
        assert!(!explained[0].alias_checked);
        assert!(
            explained[0]
                .target_forms
                .iter()
                .any(|f| f == "avx.reduce_add_pd"),
            "{:?}",
            explained[0].target_forms
        );

        let masked = "(fn _start () void\n\
          (let (x ptr) (alloc_aligned 64 64))\n\
          (let (i i64) 0)\n\
          (while (i64.lt i 8)\n\
            (let (v f64) (load.f64 x (i64.mul i 8)))\n\
            (let (r f64) 0.0)\n\
            (if (f64.gt v 0.0) (set r v))\n\
            (store.f64 x (i64.mul i 8) r)\n\
            (set i (i64.add i 1)))\n\
          (sys.exit 0))\n";
        let explained = analyze_explained(&module(masked), target::active(), Options::default());
        assert_eq!(explained[0].note.reason, OptimizationReason::AppliedMasked);
        assert_eq!(explained[0].alias, "proven_independent");
        for form in ["avx.cmp_gt_pd", "avx.blendv_pd"] {
            assert!(
                explained[0].target_forms.iter().any(|f| f == form),
                "нет {form}: {:?}",
                explained[0].target_forms
            );
        }
    }
}
