//! Анализ времени жизни (liveness) и интервалы жизни на типизированном IR
//! (этап 61, E61-01).
//!
//! Модуль готовит данные для глобального аллокатора регистров (Linear Scan,
//! E61-03): линейную нумерацию точек программы, use/def и `live_in`/`live_out`
//! базовых блоков, сегменты интервалов жизни каждого слота с учётом
//! переопределений (IR не SSA), позиции использований, признак пересечения
//! вызова/клоббера и вес для spill-эвристики по глубине цикла.
//!
//! Архитектурная нейтральность: здесь нет имён регистров и инструкций x86 —
//! только физические классы [`RegClass`] из `crate::target` (`Gpr` для
//! `i64`/`u64`/`ptr`, `Xmm` для скалярных `f32`/`f64` и всех векторов: они
//! делят один физический пул).
//!
//! Устройство точек программы ([`ProgramPoint`]): блоки обходятся в RPO
//! (обратный порядок пост-обхода; преемники в DFS обходятся в обратном
//! порядке, чтобы тело естественного цикла было непрерывным). Чётные номера —
//! инструкции и терминаторы, нечётные — точки между ними; терминатор блока
//! (`Branch` cond, `Ret` value) получает последнюю чётную позицию блока.
//!
//! Не-SSA: операнды инструкции читаются ДО записи в `dst`, поэтому одна
//! инструкция может и читать, и писать один слот (старое значение умирает в
//! этой точке, новое начинается в ней же).

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::Func;
use crate::ir::block::{Block, BlockId, Term, predecessors, reachable};
use crate::ir::inst::{Inst, InstKind, Operand, Rvalue, SlotId};
use crate::target::RegClass;

/// Точка программы: чётные номера — инструкции/терминаторы, нечётные —
/// точки между ними.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProgramPoint(pub u32);

impl ProgramPoint {
    /// Чётная точка соответствует инструкции или терминатору.
    pub fn is_instruction(self) -> bool {
        self.0 % 2 == 0
    }

    /// Числовой индекс точки.
    pub fn index(self) -> u32 {
        self.0
    }
}

/// Параметры анализа времени жизни.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LivenessOptions {
    /// Включён ли диагностический guard границ (`--bounds-check`): каждое
    /// обращение к памяти (`load.*`/`store.*`/`vec.load`/`vec.store`)
    /// становится точкой вызова/клоббера.
    pub bounds_check: bool,
}

/// Информация о базовом блоке: множества use/def, `live_in`/`live_out`,
/// глубина вложения в естественные циклы и позиции в линейной нумерации.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockLiveness {
    pub live_in: BTreeSet<SlotId>,
    pub live_out: BTreeSet<SlotId>,
    /// Восходяще-используемые слоты (использование раньше определения в блоке).
    pub uses: BTreeSet<SlotId>,
    /// Слоты, которым блок присваивает значение.
    pub defs: BTreeSet<SlotId>,
    /// Число естественных циклов, тела которых содержат этот блок.
    pub loop_depth: u32,
    /// Позиция первой инструкции (или терминатора, если инструкций нет).
    pub start: ProgramPoint,
    /// Позиция терминатора блока.
    pub terminator: ProgramPoint,
}

/// Полуоткрытый по смыслу, но замкнутый отрезок `[start, end]` живых точек
/// (обе границы — чётные позиции инструкций/терминаторов).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start: ProgramPoint,
    pub end: ProgramPoint,
}

impl Segment {
    /// Лежит ли точка внутри отрезка (включительно).
    pub fn contains(self, point: ProgramPoint) -> bool {
        self.start <= point && point <= self.end
    }
}

/// Интервал жизни слота: один или несколько сегментов (переопределение слота
/// даёт «дыры»), позиции использований, признак пересечения вызова/клоббера,
/// вес для spill-эвристики и максимальная глубина цикла.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveInterval {
    pub slot: SlotId,
    pub class: RegClass,
    pub segments: Vec<Segment>,
    /// Отсортированные позиции использований слота.
    pub use_positions: Vec<ProgramPoint>,
    /// Есть ли внутри сегмента точка вызова/клоббера строго между началом и
    /// концом (значение живёт до вызова и после него).
    pub crosses_call: bool,
    /// Σ 10^loop_depth по использованиям и определениям слота.
    pub weight: u64,
    /// Максимальная глубина цикла среди блоков, где слот живой/используется.
    pub loop_depth: u32,
}

/// Результат анализа времени жизни функции.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Liveness {
    /// Порядок блоков (RPO с непрерывными телами циклов; недостижимые —
    /// в конце по `BlockId`).
    pub order: Vec<BlockId>,
    pub blocks: BTreeMap<BlockId, BlockLiveness>,
    pub intervals: BTreeMap<SlotId, LiveInterval>,
    /// Позиции вызовов и клобберов (инструкции).
    pub call_points: BTreeSet<ProgramPoint>,
}

impl Liveness {
    /// Интервал слота (если слот не `void`/`!`).
    pub fn interval(&self, slot: SlotId) -> Option<&LiveInterval> {
        self.intervals.get(&slot)
    }
}

/// Построить liveness и интервалы жизни для функции.
pub fn analyze(func: &Func, options: LivenessOptions) -> Liveness {
    let by_id = block_map(func);
    let order = block_order(func, &by_id);
    let spans = assign_points(&order, &by_id);

    let mut uses_map: BTreeMap<BlockId, BTreeSet<SlotId>> = BTreeMap::new();
    let mut defs_map: BTreeMap<BlockId, BTreeSet<SlotId>> = BTreeMap::new();
    for id in &order {
        let block = by_id[id];
        let mut uses = BTreeSet::new();
        let mut defs = BTreeSet::new();
        for inst in &block.insts {
            for u in inst_uses(inst) {
                if !defs.contains(&u) {
                    uses.insert(u);
                }
            }
            if let InstKind::Assign { dst, .. } = &inst.kind {
                defs.insert(*dst);
            }
        }
        for u in term_uses(&block.term) {
            if !defs.contains(&u) {
                uses.insert(u);
            }
        }
        uses_map.insert(*id, uses);
        defs_map.insert(*id, defs);
    }

    let (live_in, live_out) = dataflow(&order, &by_id, &uses_map, &defs_map);
    let loops = natural_loops(func);
    let loop_depth = loop_depths(&func.blocks, &loops);

    let mut call_points: BTreeSet<ProgramPoint> = BTreeSet::new();
    for id in &order {
        let block = by_id[id];
        let span = spans[id];
        for (i, inst) in block.insts.iter().enumerate() {
            let rvalue = match &inst.kind {
                InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
            };
            if is_clobber(rvalue, options.bounds_check) {
                call_points.insert(ProgramPoint(span + 2 * i as u32));
            }
        }
    }

    let mut points: BTreeMap<SlotId, BTreeSet<ProgramPoint>> = BTreeMap::new();
    let mut use_positions: BTreeMap<SlotId, BTreeSet<ProgramPoint>> = BTreeMap::new();
    let mut weights: BTreeMap<SlotId, u64> = BTreeMap::new();
    let mut max_depth: BTreeMap<SlotId, u32> = BTreeMap::new();

    for id in &order {
        let block = by_id[id];
        let first = spans[id];
        let depth = loop_depth.get(id).copied().unwrap_or(0);
        let factor = depth_factor(depth);
        let mut touched: BTreeSet<SlotId> = BTreeSet::new();
        let mut live = live_out.get(id).cloned().unwrap_or_default();

        // Терминатор: позиция в конце блока. Сначала живые на выходе, затем
        // чтения терминатора (без записи).
        let terminator = ProgramPoint(first + 2 * block.insts.len() as u32);
        let t_uses = term_uses(&block.term);
        for u in &t_uses {
            use_positions.entry(*u).or_default().insert(terminator);
            points.entry(*u).or_default().insert(terminator);
            let w = weights.entry(*u).or_insert(0);
            *w = (*w).saturating_add(factor);
            touched.insert(*u);
        }
        for s in &live {
            points.entry(*s).or_default().insert(terminator);
            touched.insert(*s);
        }
        live.extend(t_uses);

        // Обратный проход по инструкциям блока.
        for i in (0..block.insts.len()).rev() {
            let point = ProgramPoint(first + 2 * i as u32);
            let inst = &block.insts[i];
            for s in &live {
                points.entry(*s).or_default().insert(point);
                touched.insert(*s);
            }
            let inst_use = inst_uses(inst);
            for u in &inst_use {
                use_positions.entry(*u).or_default().insert(point);
                points.entry(*u).or_default().insert(point);
                let w = weights.entry(*u).or_insert(0);
                *w = (*w).saturating_add(factor);
                touched.insert(*u);
            }
            match &inst.kind {
                InstKind::Assign { dst, .. } => {
                    points.entry(*dst).or_default().insert(point);
                    let w = weights.entry(*dst).or_insert(0);
                    *w = (*w).saturating_add(factor);
                    touched.insert(*dst);
                    let mut before = live.clone();
                    before.remove(dst);
                    before.extend(inst_use);
                    live = before;
                }
                InstKind::Eval { .. } => {
                    live.extend(inst_use);
                }
            }
        }

        for s in touched {
            let d = max_depth.entry(s).or_insert(0);
            if depth > *d {
                *d = depth;
            }
        }
    }

    // Не-SSA: значения одного слота с разных путей сходятся в блоке-join
    // (≥2 предшественника, у обоих слот живой на выходе). Старое и новое
    // значение могут одновременно участвовать в слиянии (ромб if/else с
    // переопределением в ветви, обратная дуга цикла), поэтому слоту нужна
    // одна локация на всё объединённое множество сегментов; иначе линейные
    // сегменты дают два юнита с разными регистрами, а чтение в join читает
    // не тот. Заполняем промежуток от первого до последнего сегмента у
    // таких слотов (у слотов без разрыва ничего не меняется).
    let preds = predecessors(&func.blocks);
    let mut merged_slots: BTreeSet<SlotId> = BTreeSet::new();
    for block in &func.blocks {
        let Some(in_set) = live_in.get(&block.id) else {
            continue;
        };
        let pred_list: Vec<BlockId> = preds
            .get(&block.id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|p| live_out.contains_key(p))
            .collect();
        if pred_list.len() < 2 {
            continue;
        }
        for slot in in_set {
            let incoming = pred_list
                .iter()
                .filter(|p| {
                    live_out
                        .get(p)
                        .map(|out| out.contains(slot))
                        .unwrap_or(false)
                })
                .count();
            if incoming >= 2 {
                merged_slots.insert(*slot);
            }
        }
    }
    for slot in merged_slots {
        let Some(pts) = points.get(&slot) else {
            continue;
        };
        let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else {
            continue;
        };
        if first == last {
            continue;
        }
        let mut p = first.0;
        while p <= last.0 {
            points.entry(slot).or_default().insert(ProgramPoint(p));
            p += 2;
        }
    }

    let mut intervals: BTreeMap<SlotId, LiveInterval> = BTreeMap::new();
    for slot in &func.slots {
        let Some(class) = RegClass::for_type(slot.ty) else {
            continue;
        };
        let slot_points = points.get(&slot.id).cloned().unwrap_or_default();
        let segments = segments_from_points(&slot_points);
        let uses = use_positions
            .get(&slot.id)
            .map(|set| set.iter().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        let crosses_call = segments.iter().any(|seg| {
            call_points
                .iter()
                .any(|point| seg.start.0 < point.0 && point.0 < seg.end.0)
        });
        intervals.insert(
            slot.id,
            LiveInterval {
                slot: slot.id,
                class,
                segments,
                use_positions: uses,
                crosses_call,
                weight: weights.get(&slot.id).copied().unwrap_or(0),
                loop_depth: max_depth.get(&slot.id).copied().unwrap_or(0),
            },
        );
    }

    let mut blocks = BTreeMap::new();
    for id in &order {
        let span = spans[id];
        blocks.insert(
            *id,
            BlockLiveness {
                live_in: live_in.get(id).cloned().unwrap_or_default(),
                live_out: live_out.get(id).cloned().unwrap_or_default(),
                uses: uses_map.get(id).cloned().unwrap_or_default(),
                defs: defs_map.get(id).cloned().unwrap_or_default(),
                loop_depth: loop_depth.get(id).copied().unwrap_or(0),
                start: ProgramPoint(span),
                terminator: ProgramPoint(span + 2 * by_id[id].insts.len() as u32),
            },
        );
    }

    Liveness {
        order,
        blocks,
        intervals,
        call_points,
    }
}

/// Детерминированный текстовый дамп: блоки по `BlockId`, интервалы по
/// `SlotId` (порядок ключей `BTreeMap`).
pub fn dump(func: &Func, analysis: &Liveness) -> String {
    let mut out = String::new();
    for (id, info) in &analysis.blocks {
        out.push_str(&format!(
            "block bb{}: start={} terminator={} depth={} live_in={} live_out={} uses={} defs={}\n",
            id.0,
            info.start.0,
            info.terminator.0,
            info.loop_depth,
            fmt_slots(&info.live_in),
            fmt_slots(&info.live_out),
            fmt_slots(&info.uses),
            fmt_slots(&info.defs),
        ));
    }
    for (slot, interval) in &analysis.intervals {
        let name = func
            .slots
            .get(slot.0)
            .map(|s| s.name.as_str())
            .unwrap_or("?");
        let ty = func.slots.get(slot.0).map(|s| s.ty.name()).unwrap_or("?");
        let segments = interval
            .segments
            .iter()
            .map(|seg| format!("{}..{}", seg.start.0, seg.end.0))
            .collect::<Vec<_>>()
            .join(",");
        let uses = interval
            .use_positions
            .iter()
            .map(|p| p.0.to_string())
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!(
            "interval s{} name={} ty={} class={} segments=[{}] uses=[{}] crosses_call={} weight={} depth={}\n",
            slot.0,
            name,
            ty,
            interval.class.name(),
            segments,
            uses,
            interval.crosses_call,
            interval.weight,
            interval.loop_depth,
        ));
    }
    out
}

fn fmt_slots(set: &BTreeSet<SlotId>) -> String {
    let body = set
        .iter()
        .map(|id| id.0.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!("[{body}]")
}

fn segments_from_points(points: &BTreeSet<ProgramPoint>) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut iter = points.iter().copied();
    let Some(first) = iter.next() else {
        return segments;
    };
    let mut start = first;
    let mut end = first;
    for point in iter {
        if point.0 == end.0 + 2 {
            end = point;
        } else {
            segments.push(Segment { start, end });
            start = point;
            end = point;
        }
    }
    segments.push(Segment { start, end });
    segments
}

fn depth_factor(depth: u32) -> u64 {
    let capped = depth.min(6);
    10u64.pow(capped)
}

fn block_map(func: &Func) -> BTreeMap<BlockId, &Block> {
    func.blocks.iter().map(|block| (block.id, block)).collect()
}

/// Обход блоков в RPO; преемники в DFS посещаются в обратном порядке, поэтому
/// тело естественного цикла `while` (первый преемник заголовка) идёт подряд
/// до выхода. Недостижимые блоки добавляются в конце по `BlockId`.
fn block_order(func: &Func, by_id: &BTreeMap<BlockId, &Block>) -> Vec<BlockId> {
    let mut post: Vec<BlockId> = Vec::new();
    let mut seen: BTreeSet<BlockId> = BTreeSet::new();
    if by_id.contains_key(&func.entry) {
        // Стек кадров: (блок, индекс в списке преемников в обратном порядке).
        let mut stack: Vec<(BlockId, usize)> = vec![(func.entry, 0)];
        seen.insert(func.entry);
        while let Some((id, index)) = stack.pop() {
            let succ = by_id
                .get(&id)
                .map(|block| block.successors())
                .unwrap_or_default();
            if index < succ.len() {
                stack.push((id, index + 1));
                let next = succ[succ.len() - 1 - index];
                if by_id.contains_key(&next) && seen.insert(next) {
                    stack.push((next, 0));
                }
            } else {
                post.push(id);
            }
        }
    }
    post.reverse();
    let mut order = post;
    let seen_all: BTreeSet<BlockId> = order.iter().copied().collect();
    let mut rest: Vec<BlockId> = func
        .blocks
        .iter()
        .map(|block| block.id)
        .filter(|id| !seen_all.contains(id))
        .collect();
    rest.sort();
    order.extend(rest);
    order
}

fn assign_points(order: &[BlockId], by_id: &BTreeMap<BlockId, &Block>) -> BTreeMap<BlockId, u32> {
    let mut spans: BTreeMap<BlockId, u32> = BTreeMap::new();
    let mut next: u32 = 0;
    for id in order {
        let block = by_id[id];
        spans.insert(*id, next);
        next += 2 * (block.insts.len() as u32 + 1);
    }
    spans
}

fn dataflow(
    order: &[BlockId],
    by_id: &BTreeMap<BlockId, &Block>,
    uses_map: &BTreeMap<BlockId, BTreeSet<SlotId>>,
    defs_map: &BTreeMap<BlockId, BTreeSet<SlotId>>,
) -> (
    BTreeMap<BlockId, BTreeSet<SlotId>>,
    BTreeMap<BlockId, BTreeSet<SlotId>>,
) {
    let mut live_in: BTreeMap<BlockId, BTreeSet<SlotId>> =
        order.iter().map(|id| (*id, BTreeSet::new())).collect();
    let mut live_out = live_in.clone();
    loop {
        let mut changed = false;
        for id in order.iter().rev() {
            let block = by_id[id];
            let mut out: BTreeSet<SlotId> = BTreeSet::new();
            for succ in block.successors() {
                if let Some(set) = live_in.get(&succ) {
                    out.extend(set.iter().copied());
                }
            }
            let defs = &defs_map[id];
            let mut in_set = uses_map[id].clone();
            for slot in &out {
                if !defs.contains(slot) {
                    in_set.insert(*slot);
                }
            }
            if live_out[id] != out || live_in[id] != in_set {
                live_out.insert(*id, out);
                live_in.insert(*id, in_set);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (live_in, live_out)
}

/// Естественные циклы: заголовок → множество блоков тела (включая заголовок
/// и замыкающие блоки), по доминаторам и обратным дугам.
fn natural_loops(func: &Func) -> BTreeMap<BlockId, BTreeSet<BlockId>> {
    let n = func.blocks.len();
    let reach = reachable(&func.blocks, func.entry);
    let preds = predecessors(&func.blocks);
    let mut dom: Vec<BTreeSet<BlockId>> = vec![BTreeSet::new(); n];
    for i in 0..n {
        let id = BlockId(i);
        if id == func.entry {
            dom[i].insert(id);
        } else if reach.contains(&id) {
            dom[i] = reach.clone();
        }
    }
    loop {
        let mut changed = false;
        for i in 0..n {
            let id = BlockId(i);
            if id == func.entry || !reach.contains(&id) {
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

    let mut loops: BTreeMap<BlockId, BTreeSet<BlockId>> = BTreeMap::new();
    for block in &func.blocks {
        if !reach.contains(&block.id) {
            continue;
        }
        for succ in block.successors() {
            if succ.0 >= n || !reach.contains(&succ) {
                continue;
            }
            if !dom[block.id.0].contains(&succ) {
                continue;
            }
            let mut body: BTreeSet<BlockId> = BTreeSet::new();
            body.insert(succ);
            body.insert(block.id);
            let mut work = vec![block.id];
            while let Some(node) = work.pop() {
                if node == succ {
                    continue;
                }
                if let Some(ps) = preds.get(&node) {
                    for p in ps {
                        if reach.contains(p) && body.insert(*p) {
                            work.push(*p);
                        }
                    }
                }
            }
            loops.entry(succ).or_default().extend(body);
        }
    }
    loops
}

/// Глубина вложенности блоков в естественные циклы (по доминаторам и
/// обратным дугам).
fn loop_depths(
    blocks: &[Block],
    loops: &BTreeMap<BlockId, BTreeSet<BlockId>>,
) -> BTreeMap<BlockId, u32> {
    let mut depth: BTreeMap<BlockId, u32> = blocks.iter().map(|block| (block.id, 0)).collect();
    for body in loops.values() {
        for id in body {
            if let Some(d) = depth.get_mut(id) {
                *d += 1;
            }
        }
    }
    depth
}

fn operand_uses(op: &Operand, out: &mut BTreeSet<SlotId>) {
    if let Operand::Slot(id) = op {
        out.insert(*id);
    }
}

fn rvalue_uses(value: &Rvalue) -> BTreeSet<SlotId> {
    let mut out = BTreeSet::new();
    match value {
        Rvalue::Const(_) => {}
        Rvalue::Copy(src) => {
            out.insert(*src);
        }
        Rvalue::Builtin { args, .. } | Rvalue::Call { args, .. } => {
            for arg in args {
                operand_uses(arg, &mut out);
            }
        }
        Rvalue::Spawn { stack_top, arg, .. } => {
            operand_uses(stack_top, &mut out);
            operand_uses(arg, &mut out);
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            operand_uses(cond, &mut out);
            operand_uses(then_value, &mut out);
            operand_uses(else_value, &mut out);
        }
        Rvalue::MulAddConst { x, .. } => {
            operand_uses(x, &mut out);
        }
    }
    out
}

fn inst_uses(inst: &Inst) -> BTreeSet<SlotId> {
    let value = match &inst.kind {
        InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
    };
    rvalue_uses(value)
}

fn term_uses(term: &Term) -> BTreeSet<SlotId> {
    let mut out = BTreeSet::new();
    match term {
        Term::Jump { .. } | Term::Unreachable { .. } => {}
        Term::Branch { cond, .. } => operand_uses(cond, &mut out),
        Term::Ret { value, .. } => {
            if let Some(op) = value {
                operand_uses(op, &mut out);
            }
        }
    }
    out
}

/// Точка вызова/клоббера: пользовательский вызов, `Spawn`, системные и
/// рантайм-операции (`sys.*`, `print.*`, `atomic.*`, `futex`, `mmap`/`munmap`),
/// а под `--bounds-check` — обращения к памяти, где стоит guard.
fn is_clobber(value: &Rvalue, bounds_check: bool) -> bool {
    match value {
        Rvalue::Call { .. } | Rvalue::Spawn { .. } => true,
        Rvalue::Builtin { op, .. } => {
            if op.starts_with("sys.")
                || op.starts_with("print.")
                || op.starts_with("atomic.")
                || op == "thread.spawn"
                || op == "time.now_ns"
                || op.contains("futex")
                || op.contains("mmap")
                || op.contains("munmap")
            {
                return true;
            }
            bounds_check
                && (op.starts_with("load.")
                    || op.starts_with("store.")
                    || matches!(
                        op.as_str(),
                        "vec.load"
                            | "vec.store"
                            | "avx.load_ps"
                            | "avx.load_pd"
                            | "avx.store_ps"
                            | "avx.store_pd"
                            | "sse.load_ps"
                            | "sse.load_epi32"
                            | "sse.store_ps"
                            | "sse.store_epi32"
                    ))
        }
        Rvalue::Const(_) | Rvalue::Copy(_) | Rvalue::Select { .. } | Rvalue::MulAddConst { .. } => {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Span, Ty};
    use crate::ir::block::{Block, BlockId, Term};
    use crate::ir::inst::{Const, Inst, InstKind, Operand, Rvalue, Slot, SlotKind};

    fn sp() -> Span {
        Span::new(1, 1)
    }

    fn make_func(tys: &[Ty], blocks: Vec<Block>) -> Func {
        let slots = tys
            .iter()
            .enumerate()
            .map(|(i, ty)| Slot {
                id: SlotId(i),
                name: format!("s{i}"),
                ty: *ty,
                kind: if i == 0 {
                    SlotKind::Param
                } else {
                    SlotKind::Temp
                },
                span: sp(),
            })
            .collect();
        Func {
            name: "test".to_string(),
            params: if tys.is_empty() {
                Vec::new()
            } else {
                vec![SlotId(0)]
            },
            ret: Ty::I64,
            slots,
            blocks,
            entry: BlockId(0),
            span: sp(),
            inline: false,
        }
    }

    fn s(index: usize) -> Operand {
        Operand::Slot(SlotId(index))
    }

    fn assign(dst: usize, value: Rvalue) -> Inst {
        Inst {
            kind: InstKind::Assign {
                dst: SlotId(dst),
                value,
            },
            span: sp(),
            stmt_span: None,
            arg_spans: Vec::new(),
        }
    }

    fn op(name: &str, args: &[usize]) -> Rvalue {
        Rvalue::Builtin {
            op: name.to_string(),
            args: args.iter().map(|i| s(*i)).collect(),
        }
    }

    fn block(id: usize, insts: Vec<Inst>, term: Term) -> Block {
        Block {
            id: BlockId(id),
            label: format!("bb{id}"),
            insts,
            term,
        }
    }

    fn jump(to: usize) -> Term {
        Term::Jump {
            target: BlockId(to),
            span: sp(),
        }
    }

    fn branch(cond: usize, then_bb: usize, else_bb: usize) -> Term {
        Term::Branch {
            cond: s(cond),
            then_bb: BlockId(then_bb),
            else_bb: BlockId(else_bb),
            span: sp(),
        }
    }

    fn ret(value: Option<usize>) -> Term {
        Term::Ret {
            value: value.map(s),
            span: sp(),
        }
    }

    #[test]
    fn linear_block_liveness_and_segments() {
        let f = make_func(
            &[Ty::I64, Ty::I64, Ty::I64],
            vec![block(
                0,
                vec![
                    assign(1, Rvalue::Copy(SlotId(0))),
                    assign(
                        2,
                        Rvalue::Builtin {
                            op: "i64.add".to_string(),
                            args: vec![s(1), Operand::Const(Const::int(1, Ty::I64))],
                        },
                    ),
                ],
                ret(Some(2)),
            )],
        );
        let live = analyze(&f, LivenessOptions::default());
        let i0 = live.interval(SlotId(0)).unwrap();
        assert_eq!(
            i0.segments,
            vec![Segment {
                start: ProgramPoint(0),
                end: ProgramPoint(0)
            }]
        );
        assert_eq!(i0.use_positions, vec![ProgramPoint(0)]);
        let i1 = live.interval(SlotId(1)).unwrap();
        assert_eq!(
            i1.segments,
            vec![Segment {
                start: ProgramPoint(0),
                end: ProgramPoint(2)
            }]
        );
        assert_eq!(i1.use_positions, vec![ProgramPoint(2)]);
        let i2 = live.interval(SlotId(2)).unwrap();
        assert_eq!(
            i2.segments,
            vec![Segment {
                start: ProgramPoint(2),
                end: ProgramPoint(4)
            }]
        );
        assert_eq!(i2.use_positions, vec![ProgramPoint(4)]);
        let b = &live.blocks[&BlockId(0)];
        assert_eq!(b.uses, BTreeSet::from([SlotId(0)]));
        assert_eq!(b.defs, BTreeSet::from([SlotId(1), SlotId(2)]));
        assert_eq!(b.live_in, BTreeSet::from([SlotId(0)]));
        assert!(b.live_out.is_empty());
        assert_eq!(b.start, ProgramPoint(0));
        assert_eq!(b.terminator, ProgramPoint(4));
        // Детерминизм дампа: повторный анализ даёт тот же текст.
        let again = analyze(&f, LivenessOptions::default());
        assert_eq!(dump(&f, &live), dump(&f, &again));
        let text = dump(&f, &live);
        let p1 = text.find("interval s1 ").unwrap();
        let p2 = text.find("interval s2 ").unwrap();
        assert!(p1 < p2, "дамп должен быть отсортирован по SlotId:\n{text}");
    }

    #[test]
    fn diamond_if_else_liveness_and_holes() {
        let f = make_func(
            &[Ty::I64, Ty::I64, Ty::I64, Ty::I64],
            vec![
                block(
                    0,
                    vec![assign(1, Rvalue::Const(Const::int(7, Ty::I64)))],
                    branch(0, 1, 2),
                ),
                block(1, vec![assign(2, Rvalue::Copy(SlotId(1)))], jump(3)),
                block(2, vec![assign(2, Rvalue::Copy(SlotId(1)))], jump(3)),
                block(3, vec![assign(3, Rvalue::Copy(SlotId(2)))], ret(Some(3))),
            ],
        );
        let live = analyze(&f, LivenessOptions::default());
        assert_eq!(
            live.order,
            vec![BlockId(0), BlockId(1), BlockId(2), BlockId(3)]
        );
        let bb0 = &live.blocks[&BlockId(0)];
        let bb1 = &live.blocks[&BlockId(1)];
        let bb2 = &live.blocks[&BlockId(2)];
        let bb3 = &live.blocks[&BlockId(3)];
        assert_eq!(bb1.uses, BTreeSet::from([SlotId(1)]));
        assert_eq!(bb1.defs, BTreeSet::from([SlotId(2)]));
        assert_eq!(bb1.live_in, BTreeSet::from([SlotId(1)]));
        assert_eq!(bb2.live_in, BTreeSet::from([SlotId(1)]));
        assert_eq!(bb3.live_in, BTreeSet::from([SlotId(2)]));
        assert_eq!(bb0.live_out, BTreeSet::from([SlotId(1)]));
        assert_eq!(bb0.live_in, BTreeSet::from([SlotId(0)]));
        // Ветви обрабатываются в RPO по очереди: значение s1 живо в обеих,
        // но между ними (терминатор bb1) его нет — сегмент с дырой.
        let i1 = live.interval(SlotId(1)).unwrap();
        assert_eq!(i1.segments.len(), 2);
        assert_eq!(i1.segments[0].start, ProgramPoint(0));
        assert_eq!(i1.segments[0].end, ProgramPoint(4));
        assert_eq!(i1.segments[1].start, ProgramPoint(8));
        assert_eq!(i1.segments[1].end, ProgramPoint(8));
        // s2 определён в обеих ветвях и используется в bb3.
        let i2 = live.interval(SlotId(2)).unwrap();
        assert!(i2.segments.iter().any(|seg| seg.contains(ProgramPoint(12))));
        assert!(i2.use_positions.contains(&ProgramPoint(12)));
    }

    #[test]
    fn while_loop_extends_interval_to_back_edge() {
        let f = make_func(
            &[Ty::I64, Ty::I64, Ty::I64, Ty::I64],
            vec![
                block(
                    0,
                    vec![
                        assign(1, Rvalue::Const(Const::int(0, Ty::I64))),
                        assign(2, Rvalue::Const(Const::int(0, Ty::I64))),
                    ],
                    jump(1),
                ),
                block(1, vec![assign(3, op("i64.lt", &[1, 0]))], branch(3, 2, 3)),
                block(
                    2,
                    vec![
                        assign(2, op("i64.add", &[2, 1])),
                        assign(1, op("i64.add", &[1])),
                    ],
                    jump(1),
                ),
                block(3, Vec::new(), ret(None)),
            ],
        );
        let live = analyze(&f, LivenessOptions::default());
        // Тело цикла непрерывно: bb0, bb1 (заголовок), bb2 (тело), bb3 (выход).
        assert_eq!(
            live.order,
            vec![BlockId(0), BlockId(1), BlockId(2), BlockId(3)]
        );
        let header = &live.blocks[&BlockId(1)];
        let body = &live.blocks[&BlockId(2)];
        assert_eq!(header.loop_depth, 1);
        assert_eq!(body.loop_depth, 1);
        assert_eq!(live.blocks[&BlockId(0)].loop_depth, 0);
        // Latch (терминатор тела) — позиция 14; i (слот 1) живой на обратной
        // дуге до конца тела, потому что нужен в заголовке следующей итерации.
        let latch_term = body.terminator;
        assert_eq!(latch_term, ProgramPoint(14));
        let i1 = live.interval(SlotId(1)).unwrap();
        assert_eq!(
            i1.segments.last().unwrap().end,
            latch_term,
            "интервал должен продлеваться до конца обратной дуги"
        );
        assert_eq!(i1.segments.len(), 1);
        assert_eq!(i1.loop_depth, 1);
        assert!(i1.weight >= 20, "вес с учётом глубины цикла: {}", i1.weight);
        let header_i = live.interval(SlotId(3)).unwrap();
        assert!(header_i.use_positions.contains(&header.terminator));
    }

    #[test]
    fn call_inside_interval_sets_crosses_call() {
        let f = make_func(
            &[Ty::I64, Ty::I64, Ty::I64, Ty::I64],
            vec![block(
                0,
                vec![
                    assign(1, Rvalue::Const(Const::int(5, Ty::I64))),
                    assign(
                        2,
                        Rvalue::Call {
                            callee: "f".to_string(),
                            args: vec![s(0)],
                        },
                    ),
                    assign(3, op("i64.add", &[1, 2])),
                ],
                ret(Some(3)),
            )],
        );
        let live = analyze(&f, LivenessOptions::default());
        assert!(live.call_points.contains(&ProgramPoint(2)));
        let i1 = live.interval(SlotId(1)).unwrap();
        assert!(i1.crosses_call, "s1 живёт через вызов");
        let i2 = live.interval(SlotId(2)).unwrap();
        assert!(!i2.crosses_call, "результат вызова не живёт до вызова");
        let i3 = live.interval(SlotId(3)).unwrap();
        assert!(!i3.crosses_call);
    }

    #[test]
    fn bounds_check_guard_is_a_clobber_point() {
        let f = make_func(
            &[Ty::I64, Ty::I64, Ty::I64],
            vec![block(
                0,
                vec![
                    assign(1, Rvalue::Const(Const::int(5, Ty::I64))),
                    assign(2, op("load.i64", &[0, 1])),
                    assign(1, op("i64.add", &[1, 2])),
                ],
                ret(Some(1)),
            )],
        );
        let plain = analyze(&f, LivenessOptions::default());
        assert!(!plain.call_points.contains(&ProgramPoint(2)));
        let checked = analyze(&f, LivenessOptions { bounds_check: true });
        assert!(checked.call_points.contains(&ProgramPoint(2)));
        // s1 живёт от определения до использования после загрузки: под guard
        // интервал пересекает точку клоббера, без guard — нет.
        assert!(checked.interval(SlotId(1)).unwrap().crosses_call);
        assert!(!plain.interval(SlotId(1)).unwrap().crosses_call);
    }

    #[test]
    fn slot_redefinition_splits_segments_with_hole() {
        let f = make_func(
            &[Ty::I64, Ty::I64, Ty::I64, Ty::I64],
            vec![block(
                0,
                vec![
                    assign(1, Rvalue::Const(Const::int(1, Ty::I64))),
                    assign(2, Rvalue::Copy(SlotId(1))),
                    assign(3, Rvalue::Const(Const::int(2, Ty::I64))),
                    assign(1, Rvalue::Const(Const::int(3, Ty::I64))),
                    assign(2, Rvalue::Copy(SlotId(1))),
                ],
                ret(Some(2)),
            )],
        );
        let live = analyze(&f, LivenessOptions::default());
        let i1 = live.interval(SlotId(1)).unwrap();
        assert_eq!(i1.segments.len(), 2, "{:?}", i1.segments);
        assert_eq!(i1.segments[0].start, ProgramPoint(0));
        assert_eq!(i1.segments[0].end, ProgramPoint(2));
        assert_eq!(i1.segments[1].start, ProgramPoint(6));
        assert_eq!(i1.segments[1].end, ProgramPoint(8));
        assert!(i1.segments[0].end.0 + 2 < i1.segments[1].start.0);
        assert_eq!(
            i1.use_positions,
            vec![ProgramPoint(2), ProgramPoint(8)],
            "обе точки использования переопределяемого слота"
        );
    }

    #[test]
    fn read_and_write_same_slot_in_one_instruction() {
        let f = make_func(
            &[Ty::I64, Ty::I64],
            vec![block(
                0,
                vec![
                    assign(1, Rvalue::Const(Const::int(1, Ty::I64))),
                    assign(
                        1,
                        Rvalue::Builtin {
                            op: "i64.add".to_string(),
                            args: vec![s(1), Operand::Const(Const::int(1, Ty::I64))],
                        },
                    ),
                    assign(0, Rvalue::Copy(SlotId(1))),
                ],
                ret(Some(0)),
            )],
        );
        let live = analyze(&f, LivenessOptions::default());
        let i1 = live.interval(SlotId(1)).unwrap();
        assert_eq!(
            i1.segments,
            vec![Segment {
                start: ProgramPoint(0),
                end: ProgramPoint(4)
            }]
        );
        assert!(i1.use_positions.contains(&ProgramPoint(2)));
    }

    #[test]
    fn scalar_float_and_wide_vector_share_vector_class() {
        let f = make_func(
            &[
                Ty::F64,
                Ty::Vec8f,
                Ty::I64,
                Ty::F32,
                Ty::Vec4i,
                Ty::U64,
                Ty::Ptr,
            ],
            vec![block(0, Vec::new(), ret(None))],
        );
        let live = analyze(&f, LivenessOptions::default());
        let scalar = live.interval(SlotId(0)).unwrap();
        let wide = live.interval(SlotId(1)).unwrap();
        assert_eq!(scalar.class, wide.class);
        assert_ne!(scalar.class, RegClass::Gpr);
        assert_eq!(live.interval(SlotId(2)).unwrap().class, RegClass::Gpr);
        assert_eq!(live.interval(SlotId(3)).unwrap().class, scalar.class);
        assert_eq!(live.interval(SlotId(4)).unwrap().class, scalar.class);
        assert_eq!(live.interval(SlotId(5)).unwrap().class, RegClass::Gpr);
        assert_eq!(live.interval(SlotId(6)).unwrap().class, RegClass::Gpr);
    }

    #[test]
    fn terminators_branch_and_ret_count_as_uses() {
        let f = make_func(
            &[Ty::I64, Ty::I64],
            vec![
                block(
                    0,
                    vec![assign(1, Rvalue::Const(Const::int(1, Ty::I64)))],
                    branch(0, 1, 2),
                ),
                block(1, Vec::new(), jump(2)),
                block(2, Vec::new(), ret(Some(1))),
            ],
        );
        let live = analyze(&f, LivenessOptions::default());
        let cond = live.interval(SlotId(0)).unwrap();
        let bb0_term = live.blocks[&BlockId(0)].terminator;
        assert_eq!(bb0_term, ProgramPoint(2));
        assert_eq!(cond.use_positions, vec![bb0_term]);
        assert!(cond.segments.iter().any(|seg| seg.contains(bb0_term)));
        assert!(live.blocks[&BlockId(0)].live_in.contains(&SlotId(0)));
        assert!(live.blocks[&BlockId(0)].uses.contains(&SlotId(0)));
        assert!(!live.blocks[&BlockId(0)].defs.contains(&SlotId(0)));
        let value = live.interval(SlotId(1)).unwrap();
        let bb2_term = live.blocks[&BlockId(2)].terminator;
        assert!(value.use_positions.contains(&bb2_term));
        assert!(value.segments.iter().any(|seg| seg.contains(bb2_term)));
        assert!(live.blocks[&BlockId(2)].live_in.contains(&SlotId(1)));
    }

    #[test]
    fn void_slots_have_no_interval() {
        let f = make_func(
            &[Ty::I64, Ty::Void, Ty::I64],
            vec![block(0, Vec::new(), ret(None))],
        );
        let live = analyze(&f, LivenessOptions::default());
        assert!(live.interval(SlotId(1)).is_none());
        assert!(live.interval(SlotId(0)).is_some());
        assert!(live.interval(SlotId(2)).is_some());
    }
}
