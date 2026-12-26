//! Глобальный аллокатор регистров x86-64: Linear Scan с «дырами», spill и
//! фиксированными ограничениями (этап 61, E61-03).
//!
//! Модуль работает на типизированном IR и данных [`liveness`](crate::ir::liveness)
//! (E61-01) и использует только метаданные цели (`target::active().registers`,
//! `abi::*` — E61-02): имён регистров в обход профиля здесь нет.
//!
//! # Алгоритм
//!
//! Это **расширение Poletto–Sarkar с «дырами»** (hole-aware Linear Scan), а не
//! классический Linear Scan: IR не SSA, и интервал одного слота может состоять
//! из нескольких сегментов `[start, end]` с разрывами (переопределение слота
//! или артефакт линейного порядка блоков). Поэтому:
//!
//! * интервалы (единицы аллокации — «юниты») сортируются по `start`, при
//!   равенстве — по `SlotId`;
//! * поддерживаются два списка занятых регистров: `active` (сегмент содержит
//!   текущую точку) и `inactive` (юнит держит регистр, но его текущий сегмент
//!   ещё не начался или уже кончился — «дыра»); регистр освобождается только
//!   когда у юнита не осталось будущих сегментов;
//! * пересечение юнитов проверяется по всем сегментам (с учётом дыр): два
//!   отрезка конфликтуют, если перекрываются, кроме касания в одной граничной
//!   точке `a.end == b.start`, когда оба — нетривиальные отрезки (`start < end`).
//!   Это разрешает коалесцирование `dst = Copy(src)` и переиспользование
//!   регистра под результат инструкции (`src` умирает в точке, `dst`
//!   рождается в ней же — железо читает операнды до записи `dst`);
//! * отдельные проходы для [`RegClass::Gpr`] и [`RegClass::Xmm`] (скалярные
//!   float и все векторы делят один пул xmm/ymm).
//!
//! Юнит — группа сегментов одного слота, которая обязана жить в одной локации:
//! новый юнит начинается только там, где сегмент стартует в точке определения
//! слота (`Assign { dst }` — новое значение, старое мертво). «Дыра» без
//! определения (ромб `if`/`else`, обратная дуга) остаётся внутри юнита: значение
//! переносится по CFG, и менять ему локацию без пересылок на каждом пути нельзя.
//!
//! # Клобберы и `crosses_call`
//!
//! Точки клоббера — `Liveness::call_points` (E61-01): `Call`, `Spawn`,
//! `sys.*`, `print.*`, `atomic.*`, futex/mmap-хелперы и guard `--bounds-check`.
//! Консервативная модель E61-02: такая точка затирает ВСЕ caller-saved GPR
//! (`abi::CALL_GPR_CLOBBERS`, включая скретч `rcx`/`r11`) и ВСЕ XMM/YMM
//! (`abi::CALL_VEC_CLOBBERS`).
//!
//! Инвариант (проверяется [`RegAllocMap::verify`] и тестами): в любой точке
//! клоббера `P` значение, живое после `P` (сегмент `seg.start <= P && P < seg.end`),
//! находится НЕ в caller-saved регистре — только callee-saved GPR (`rbx`,
//! `r12`–`r15`), слот кадра или не живо вовсе. Поэтому эмиттеру E61-04 не нужен
//! механизм `save_live_for_call`/`restore_live` вокруг call/syscall/spawn.
//! Правила размещения:
//!
//! * юнит, живой через клоббер-точку (или рождающийся в ней, `seg.start == P`),
//!   получает приоритетно callee-saved GPR; если их не хватило — целиком
//!   уходит в слот кадра (интервал НЕ «спасается» save/restore вокруг call);
//! * XMM/YMM все caller-saved → любой float/вектор, живой через клоббер-точку,
//!   целиком уходит в слот кадра (рематериализация — вне объёма этапа);
//! * инструкции с фиксированными регистрами, не являющиеся точками клоббера
//!   (`idiv` — `rax`/`rdx`, переменный сдвиг — `cl`), запрещают свои
//!   затираемые регистры как домашнюю локацию для чужих значений, живущих
//!   через эту инструкцию.
//!
//! # Spill-эвристика
//!
//! Если свободного регистра нет, вытесняется занятый интерферирующий юнит с
//! наибольшим `end`, при равенстве — с наименьшим весом использований
//! (`LiveInterval::weight`, уже с учётом глубины цикла), далее — с наибольшим
//! `SlotId` (детерминизм). Вытеснение переносит юнит в слот кадра на весь его
//! диапазон. Слоты кадра: 8 Б (`i64`/`u64`/`ptr`/`f64`/`f32`), 16 Б
//! (`vec4i`/`vec4f`), 32 Б (`vec8f`/`vec4d`); выравнивание — [`FRAME_ALIGN`]
//! (16 Б), смещение кратно 16 относительно `rbp`, слот занимает
//! `[rbp + offset, rbp + offset + size)`. 32-байтные векторы читаются/пишутся
//! невыровненными `vmovups`/`vmovdqu` (открытое решение 3 плана: выравнивание
//! `rbp`/`rsp` по 32 не меняется).
//!
//! # Фиксированные ограничения и параллельные пересылки
//!
//! Ограничения берутся из `abi` (`ARG_REGS`, `XMM_REGS`, `INT_RETURN`,
//! `VEC_RETURN`, `DIV_LOW`/`DIV_HIGH`, `SHIFT_COUNT`, `SYSCALL_ARG_REGS`,
//! `SYSCALL_RETURN`, `SPAWN_REGS`). Для каждого операнда/результата с
//! фиксированным регистром `F` в [`InstPlan::pre`]/[`InstPlan::post`]
//! записывается **явная последовательность пересылок**: копия
//! `домашняя локация → F`, копия результата `F → домашняя локация`, либо
//! материализация константы прямо в `F`. Набор пересылок в одну точку —
//! параллельный: циклы разрешаются через скретч-регистры класса (GPR:
//! `rcx`/`r11`, XMM: `xmm14`/`xmm15` из `Registers::scratch`/`vec_scratch`).
//! Если домашняя локация уже совпадает с `F`, пересылка не нужна
//! (коалесцирование). Коалесцирование `Copy` и аргументов/результатов `Call`,
//! аддитивных операндов `idiv`, счётчика сдвига и возвращаемого значения `Ret`
//! достигается подсказками при выборе регистра.
//!
//! # Контракт для эмиттера (E61-04)
//!
//! [`RegAllocMap`] содержит по плану на каждую инструкцию и терминатор
//! (`BTreeMap<ProgramPoint, InstPlan>`): локации слотов-операндов при чтении
//! (`operands`, в порядке появления слотов в IR; констант там нет, кроме
//! фиксированных — они материализуются в `pre`), локацию результата при
//! записи (`dst`) и упорядоченные пересылки `pre`/`post`. Обычный операнд в
//! `Location::Frame(offset)` эмиттер читает как память кадра (или
//! перезагружает своим скретчем, если форма операции не допускает
//! память-операнд); результат в `Location::Frame(offset)` эмиттер сохраняет в
//! кадр после вычисления. Явные пересылки `pre`/`post` выполняются строго по
//! порядку до/после инструкции; `entry` — пересылки входа в функцию после
//! пролога (входящие ABI-регистры параметров → их домашние локации).
//!
//! Вытесненные значения и смена локации между юнитами не нуждаются в
//! неявных догадках: всё, что эмиттер обязан сделать сам, перечислено в
//! `entry`/`pre`/`post`, остальное адресуется через локации плана.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::ops::Bound;

use crate::ast::Ty;
use crate::backend::x86_64::abi;
use crate::ir::block::Term;
use crate::ir::inst::{Const, ConstValue, InstKind, Operand, Rvalue, SlotId};
use crate::ir::liveness::{self, Liveness, LivenessOptions, ProgramPoint, Segment};
use crate::ir::{BlockId, Func};
use crate::target::{self, PhysReg, RegClass};

/// Выравнивание слотов кадра (байт): смещение слота кратно 16 относительно
/// `rbp`; кадр — кратно 16.
pub const FRAME_ALIGN: u32 = 16;

/// Размер слота кадра под значение типа `ty` (байт).
pub fn spill_slot_size(ty: Ty) -> u32 {
    match ty {
        Ty::I64 | Ty::U64 | Ty::Ptr | Ty::F64 | Ty::F32 => 8,
        Ty::Vec4i | Ty::Vec4f => 16,
        Ty::Vec8f | Ty::Vec4d => 32,
        Ty::Void | Ty::Never => 8,
    }
}

/// Физический регистр аллокатора: GPR (`PhysReg` цели) либо XMM/YMM (имя из
/// профиля цели, всегда `xmmN`; `ymmN` для 256-битных значений эмиттер
/// получает заменой префикса по типу).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RegId {
    /// Целочисленный регистр цели.
    Gpr(PhysReg),
    /// Векторный регистр (`xmm0`–`xmm15`).
    Xmm(&'static str),
}

impl RegId {
    /// 64-битное имя регистра (для XMM — имя `xmmN`).
    pub fn name(self) -> &'static str {
        match self {
            RegId::Gpr(reg) => reg.name64,
            RegId::Xmm(name) => name,
        }
    }

    /// Класс регистра.
    pub fn class(self) -> RegClass {
        match self {
            RegId::Gpr(_) => RegClass::Gpr,
            RegId::Xmm(_) => RegClass::Xmm,
        }
    }
}

/// Локация значения: регистр либо слот кадра.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Location {
    /// Регистр.
    Reg(RegId),
    /// Слот кадра: смещение относительно `rbp` (отрицательное, кратно 16),
    /// слот занимает `[rbp + offset, rbp + offset + size)`.
    Frame(i32),
}

impl Location {
    /// Текстовое описание для дампа.
    pub fn describe(self) -> String {
        match self {
            Location::Reg(reg) => format!("reg:{}", reg.name()),
            Location::Frame(offset) => format!("frame:{offset}"),
        }
    }
}

/// Источник пересылки: локация или константа (материализуется прямо в
/// целевой регистр).
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Значение из локации (регистр или слот кадра).
    Location(Location),
    /// Константа IR.
    Const(Const),
}

impl Source {
    /// Текстовое описание для дампа.
    pub fn describe(&self) -> String {
        match self {
            Source::Location(loc) => loc.describe(),
            Source::Const(c) => format!("const:{}", const_text(c)),
        }
    }
}

/// Фаза пересылки относительно инструкции в точке `point`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    /// До инструкции (reload из кадра, копии в фиксированные регистры).
    Before,
    /// После инструкции (сохранение в кадр, копия результата из
    /// фиксированного регистра).
    After,
}

impl Phase {
    /// Имя фазы для дампа.
    pub fn name(self) -> &'static str {
        match self {
            Phase::Before => "pre",
            Phase::After => "post",
        }
    }
}

/// Вид пересылки (выводится из `from`/`to`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TransferKind {
    /// `Frame → Reg`: загрузка из слота кадра.
    Reload,
    /// `* → Frame`: сохранение в слот кадра.
    Store,
    /// `Reg → Reg`: копия регистра (в т.ч. через скретч при разрешении цикла).
    Move,
    /// `Const → Reg`: материализация константы.
    Const,
}

impl TransferKind {
    /// Имя вида для дампа.
    pub fn name(self) -> &'static str {
        match self {
            TransferKind::Reload => "reload",
            TransferKind::Store => "store",
            TransferKind::Move => "move",
            TransferKind::Const => "const",
        }
    }
}

/// Явная пересылка `to <- from` (одно перемещение; последовательность в
/// [`InstPlan::pre`]/[`InstPlan::post`] уже упорядочена с учётом зависимостей
/// и циклов).
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    /// Фаза относительно инструкции.
    pub phase: Phase,
    /// Точка программы (инструкция/терминатор), которой принадлежит пересылка.
    pub point: ProgramPoint,
    /// Слот, значение которого перемещается (`None` — материализация
    /// константы в фиксированный регистр).
    pub slot: Option<SlotId>,
    /// Источник.
    pub from: Source,
    /// Назначение (всегда регистр).
    pub to: Location,
    /// Вид пересылки.
    pub kind: TransferKind,
}

/// Локация слота-операнда при чтении.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperandLoc {
    /// Слот.
    pub slot: SlotId,
    /// Номер вхождения слота среди слотов-операндов инструкции (0 для первого;
    /// нужен, если один слот передан дважды, например `f(x, x)`).
    pub occurrence: usize,
    /// Локация при чтении (фиксированный регистр, если инструкция его требует).
    pub location: Location,
}

/// Результат инструкции: слот и локация при записи (может отличаться от
/// локации чтения, если слот переопределяется в этой же инструкции).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DstPlan {
    /// Слот-результат.
    pub slot: SlotId,
    /// Локация при записи.
    pub location: Location,
}

/// План одной инструкции или терминатора блока.
#[derive(Clone, Debug, PartialEq)]
pub struct InstPlan {
    /// Точка программы (чётная).
    pub point: ProgramPoint,
    /// Блок.
    pub block: BlockId,
    /// Индекс инструкции в `Block::insts`; для терминатора равен
    /// `insts.len()`.
    pub index: usize,
    /// Терминатор блока (`Ret`/`Branch`/…).
    pub is_term: bool,
    /// Слоты-операнды в порядке появления в IR (константы отсутствуют).
    pub operands: Vec<OperandLoc>,
    /// Результат (`None` у `Eval`/не-`Assign`).
    pub dst: Option<DstPlan>,
    /// Пересылки до инструкции (reload, параллельные копии в фиксированные
    /// регистры, материализация констант) — выполнять по порядку.
    pub pre: Vec<Transfer>,
    /// Пересылки после инструкции (копия результата из фиксированного
    /// регистра, сохранение в кадр) — выполнять по порядку.
    pub post: Vec<Transfer>,
}

impl InstPlan {
    /// Локация первого вхождения слота среди операндов.
    pub fn operand(&self, slot: SlotId) -> Option<Location> {
        self.operands
            .iter()
            .find(|op| op.slot == slot)
            .map(|op| op.location)
    }
}

/// Сегмент жизни слота с назначенной локацией (фрагмент юнита).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    /// Слот.
    pub slot: SlotId,
    /// Класс регистра.
    pub class: RegClass,
    /// Отрезок `[start, end]` живых точек.
    pub segment: Segment,
    /// Домашняя локация на этом отрезке.
    pub location: Location,
}

/// Слот кадра под вытесненный слот IR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpillSlot {
    /// Слот IR.
    pub slot: SlotId,
    /// Смещение относительно `rbp` (отрицательное, кратно [`FRAME_ALIGN`]).
    pub offset: i32,
    /// Размер в байтах.
    pub size: u32,
    /// Выравнивание в байтах ([`FRAME_ALIGN`]).
    pub align: u32,
}

/// Результат аллокации функции: планы инструкций, локации, кадр, callee-saved
/// и явные пересылки.
#[derive(Clone, Debug, PartialEq)]
pub struct RegAllocMap {
    /// Имя функции.
    pub fn_name: String,
    /// План каждой инструкции и терминатора (ключ — точка программы).
    pub insts: BTreeMap<ProgramPoint, InstPlan>,
    /// Сегменты с локациями (детерминированный порядок: слот, затем сегмент).
    pub pieces: Vec<Piece>,
    /// Использованные callee-saved GPR в порядке профиля цели (для
    /// пролога/эпилога).
    pub callee_saved: Vec<PhysReg>,
    /// Размер кадра в байтах (кратно 16, дополнительно к сохранённым
    /// callee-saved).
    pub frame_size: u32,
    /// Выравнивание кадра ([`FRAME_ALIGN`]).
    pub frame_align: u32,
    /// Слоты кадра вытесненных слотов (порядок — по `SlotId`).
    pub spill_slots: Vec<SpillSlot>,
    /// Пересылки на входе функции (входящие ABI-регистры параметров → их
    /// домашние локации); выполнять после пролога, до первой инструкции.
    pub entry: Vec<Transfer>,
    /// Точки вызова/клоббера (из `Liveness::call_points`).
    pub call_points: BTreeSet<ProgramPoint>,
}

impl RegAllocMap {
    /// Домашняя локация слота в точке (по `pieces`); `None`, если слот в этой
    /// точке не живой. Если точка — граница двух юнитов (переопределение),
    /// предпочитается юнит, живой после точки.
    pub fn location_at(&self, slot: SlotId, point: ProgramPoint) -> Option<Location> {
        let mut best: Option<(bool, u32, Location)> = None;
        for piece in &self.pieces {
            if piece.slot != slot || !piece.segment.contains(point) {
                continue;
            }
            let after = piece.segment.end > point;
            let take = match best {
                None => true,
                Some((b_after, b_start, _)) => (!after, piece.segment.start.0) < (b_after, b_start),
            };
            if take {
                best = Some((after, piece.segment.start.0, piece.location));
            }
        }
        best.map(|(_, _, loc)| loc)
    }

    /// План инструкции/терминатора в точке.
    pub fn plan(&self, point: ProgramPoint) -> Option<&InstPlan> {
        self.insts.get(&point)
    }

    /// Детерминированный ASCII-дамп (для тестов и `-v`).
    pub fn dump(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "regalloc fn={} frame={} align={} callee_saved=[{}] spills=[{}]",
            self.fn_name,
            self.frame_size,
            self.frame_align,
            self.callee_saved
                .iter()
                .map(|reg| reg.name64)
                .collect::<Vec<_>>()
                .join(","),
            self.spill_slots
                .iter()
                .map(|sp| format!("s{}:{}:{}", sp.slot.0, sp.offset, sp.size))
                .collect::<Vec<_>>()
                .join(" "),
        );
        for t in &self.entry {
            let _ = writeln!(
                out,
                "entry {} slot={} {}->{} kind={}",
                t.phase.name(),
                t.slot
                    .map(|s| s.0.to_string())
                    .unwrap_or_else(|| "-".into()),
                t.from.describe(),
                t.to.describe(),
                t.kind.name(),
            );
        }
        for piece in &self.pieces {
            let _ = writeln!(
                out,
                "piece s{} class={} seg={}..{} loc={}",
                piece.slot.0,
                piece.class.name(),
                piece.segment.start.0,
                piece.segment.end.0,
                piece.location.describe(),
            );
        }
        for (point, plan) in &self.insts {
            let ops = plan
                .operands
                .iter()
                .map(|op| format!("s{}@{}", op.slot.0, op.location.describe()))
                .collect::<Vec<_>>()
                .join(" ");
            let dst = match &plan.dst {
                Some(d) => format!("s{}@{}", d.slot.0, d.location.describe()),
                None => "-".to_string(),
            };
            let pre = plan
                .pre
                .iter()
                .map(fmt_transfer)
                .collect::<Vec<_>>()
                .join(" ");
            let post = plan
                .post
                .iter()
                .map(fmt_transfer)
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                out,
                "p={} bb={} i={}{} dst={} ops=[{}] pre=[{}] post=[{}]",
                point.0,
                plan.block.0,
                plan.index,
                if plan.is_term { " term" } else { "" },
                dst,
                ops,
                pre,
                post,
            );
        }
        out
    }

    /// Проверка инвариантов результата аллокации (для тестов и отладки
    /// эмиттера): покрытие операндов/результатов, инвариант клоббера,
    /// отсутствие конфликтов регистров, корректность кадра и пересылок.
    pub fn verify(&self, func: &Func, live: &Liveness) -> Result<(), String> {
        let pools = Pools::new();
        let infos = point_infos(func, live, &pools);
        let def_points = def_points(func, live);

        // 1. Планы: каждая инструкция и терминатор покрыты, операнды и
        // результат совпадают с IR, локации не скретч.
        for id in &live.order {
            let Some(block) = func.blocks.get(id.0) else {
                continue;
            };
            let Some(bl) = live.blocks.get(id) else {
                continue;
            };
            for index in 0..=block.insts.len() {
                let point = ProgramPoint(bl.start.0 + 2 * index as u32);
                let Some(plan) = self.insts.get(&point) else {
                    return Err(format!(
                        "нет плана для точки {} (bb{}, i={})",
                        point.0, id.0, index
                    ));
                };
                if plan.point != point || plan.block != *id || plan.index != index {
                    return Err(format!("план точки {} не согласован с IR", point.0));
                }
                let is_term = index == block.insts.len();
                if plan.is_term != is_term {
                    return Err(format!(
                        "план точки {}: неверный признак терминатора",
                        point.0
                    ));
                }
                let (mut slots, dst) = if is_term {
                    (Vec::new(), None)
                } else {
                    let inst = &block.insts[index];
                    let dst = match &inst.kind {
                        InstKind::Assign { dst, .. } => Some(*dst),
                        InstKind::Eval { .. } => None,
                    };
                    let value = match &inst.kind {
                        InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
                    };
                    (slots_of_rvalue(value), dst)
                };
                if is_term {
                    term_operand_slots(&block.term, &mut slots);
                }
                if plan.operands.len() != slots.len() {
                    return Err(format!(
                        "план точки {}: {} операндов вместо {}",
                        point.0,
                        plan.operands.len(),
                        slots.len()
                    ));
                }
                let mut seen: BTreeMap<SlotId, usize> = BTreeMap::new();
                for (op, slot) in plan.operands.iter().zip(slots.iter()) {
                    let occurrence = *seen.get(slot).unwrap_or(&0);
                    seen.insert(*slot, occurrence + 1);
                    if op.slot != *slot || op.occurrence != occurrence {
                        return Err(format!(
                            "план точки {}: операнд s{} не совпадает с IR",
                            point.0, op.slot.0
                        ));
                    }
                    let fixed_here = infos
                        .get(&point)
                        .map(|info| info.fixed_regs(*slot))
                        .unwrap_or_default();
                    let allow_scratch = match op.location {
                        Location::Reg(reg) if fixed_here.contains(&reg) => Some(reg),
                        _ => None,
                    };
                    self.check_location(op.location, &pools, &spill_offsets(self), allow_scratch)?;
                }
                match (&plan.dst, dst) {
                    (Some(d), Some(slot)) if d.slot == slot => {
                        let allow_scratch = infos.get(&point).and_then(|info| info.fixed_dst);
                        self.check_location(
                            d.location,
                            &pools,
                            &spill_offsets(self),
                            allow_scratch,
                        )?;
                    }
                    (None, None) => {}
                    _ => {
                        return Err(format!(
                            "план точки {}: результат не совпадает с IR",
                            point.0
                        ));
                    }
                }
                // Фиксированные операнды должны стоять в требуемых регистрах.
                if let Some(info) = infos.get(&point) {
                    for (slot, reg) in &info.fixed_operands {
                        let found = plan
                            .operands
                            .iter()
                            .any(|op| op.slot == *slot && op.location == Location::Reg(*reg));
                        if !found {
                            return Err(format!(
                                "точка {}: операнд s{} не в фиксированном регистре {}",
                                point.0,
                                slot.0,
                                reg.name()
                            ));
                        }
                    }
                    for t in &plan.pre {
                        if t.phase != Phase::Before || t.point != point {
                            return Err(format!(
                                "точка {}: pre-пересылка не в своей фазе",
                                point.0
                            ));
                        }
                        self.check_transfer(t, &spill_offsets(self))?;
                    }
                    for t in &plan.post {
                        if t.phase != Phase::After || t.point != point {
                            return Err(format!(
                                "точка {}: post-пересылка не в своей фазе",
                                point.0
                            ));
                        }
                        self.check_transfer(t, &spill_offsets(self))?;
                    }
                }
            }
        }
        for t in &self.entry {
            self.check_transfer(t, &spill_offsets(self))?;
        }

        // 2. Инвариант клоббера: значение, живое после точки клоббера, не в
        // caller-saved регистре.
        for point in &live.call_points {
            for (slot, interval) in &live.intervals {
                for seg in &interval.segments {
                    if seg.start <= *point && *point < seg.end {
                        match self.location_at(*slot, *point) {
                            Some(Location::Reg(reg)) => {
                                if pools.caller_saved.contains(&reg) {
                                    return Err(format!(
                                        "инвариант клоббера нарушен: s{} в {} в точке {}",
                                        slot.0,
                                        reg.name(),
                                        point.0
                                    ));
                                }
                            }
                            Some(Location::Frame(_)) => {}
                            None => {
                                return Err(format!(
                                    "слот s{} жив после точки {}, но локации нет",
                                    slot.0, point.0
                                ));
                            }
                        }
                    }
                }
            }
        }

        // 3. Конфликты регистров и запреты клобберов по сегментам.
        let regs: Vec<&Piece> = self
            .pieces
            .iter()
            .filter(|p| matches!(p.location, Location::Reg(_)))
            .collect();
        for i in 0..regs.len() {
            for j in (i + 1)..regs.len() {
                let a = regs[i];
                let b = regs[j];
                if a.location != b.location {
                    continue;
                }
                if segs_interfere(&[a.segment], &[b.segment]) {
                    return Err(format!(
                        "конфликт регистра {}: s{} {}..{} и s{} {}..{}",
                        a.location.describe(),
                        a.slot.0,
                        a.segment.start.0,
                        a.segment.end.0,
                        b.slot.0,
                        b.segment.start.0,
                        b.segment.end.0
                    ));
                }
            }
        }
        for piece in &self.pieces {
            let Location::Reg(reg) = piece.location else {
                continue;
            };
            if pools.is_scratch(reg) {
                return Err(format!(
                    "скретч-регистр {} выдан слоту s{}",
                    reg.name(),
                    piece.slot.0
                ));
            }
            let forbidden = forbidden_for_piece(piece, func, &infos, &def_points);
            if forbidden.contains(&reg) {
                return Err(format!(
                    "слот s{} в {} затирается инструкцией на {}..{}",
                    piece.slot.0,
                    reg.name(),
                    piece.segment.start.0,
                    piece.segment.end.0
                ));
            }
        }

        // 4. Кадр: кратность 16, слоты внутри кадра и не пересекаются.
        if self.frame_align != FRAME_ALIGN {
            return Err(format!(
                "выравнивание кадра {} != {}",
                self.frame_align, FRAME_ALIGN
            ));
        }
        if self.frame_size % FRAME_ALIGN != 0 {
            return Err(format!("размер кадра {} не кратен 16", self.frame_size));
        }
        for sp in &self.spill_slots {
            if sp.align != FRAME_ALIGN || sp.offset % FRAME_ALIGN as i32 != 0 {
                return Err(format!("слот s{} не выровнен по 16", sp.slot.0));
            }
            if sp.size != spill_slot_size(slot_ty(func, sp.slot)) {
                return Err(format!(
                    "слот s{}: размер {} не по типу",
                    sp.slot.0, sp.size
                ));
            }
            if sp.offset + sp.size as i32 > 0 || sp.offset + (self.frame_size as i32) < 0 {
                return Err(format!("слот s{} вне кадра", sp.slot.0));
            }
        }
        for i in 0..self.spill_slots.len() {
            for j in (i + 1)..self.spill_slots.len() {
                let a = &self.spill_slots[i];
                let b = &self.spill_slots[j];
                let a_end = a.offset + a.size as i32;
                let b_end = b.offset + b.size as i32;
                if a.offset < b_end && b.offset < a_end {
                    return Err(format!(
                        "слоты кадра s{} и s{} пересекаются",
                        a.slot.0, b.slot.0
                    ));
                }
            }
        }
        // Пересылки не должны адресовать несуществующие слоты кадра.
        let offsets = spill_offsets(self);
        for (point, plan) in &self.insts {
            for t in plan.pre.iter().chain(plan.post.iter()) {
                if let Source::Location(Location::Frame(off)) = t.from {
                    if !offsets.contains_key(&off) {
                        return Err(format!("пересылка в точке {}: кадра {off} нет", point.0));
                    }
                }
                if let Location::Frame(off) = t.to {
                    if !offsets.contains_key(&off) {
                        return Err(format!("пересылка в точке {}: кадра {off} нет", point.0));
                    }
                }
                if let Some(slot) = t.slot {
                    if slot.0 >= func.slots.len() {
                        return Err(format!(
                            "пересылка в точке {}: нет слота s{}",
                            point.0, slot.0
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn check_location(
        &self,
        loc: Location,
        pools: &Pools,
        offsets: &BTreeMap<i32, u32>,
        allow_scratch: Option<RegId>,
    ) -> Result<(), String> {
        match loc {
            Location::Reg(reg) => {
                // Скретч-регистр допустим только как фиксированный регистр
                // инструкции (например, `rcx` — 4-й целочисленный аргумент
                // вызова и `cl` для переменного сдвига).
                if pools.is_scratch(reg) && allow_scratch != Some(reg) {
                    return Err(format!("скретч-регистр {} в плане", reg.name()));
                }
                Ok(())
            }
            Location::Frame(off) => {
                if !offsets.contains_key(&off) {
                    return Err(format!("локация кадра {off} не описана слотом"));
                }
                Ok(())
            }
        }
    }

    fn check_transfer(&self, t: &Transfer, offsets: &BTreeMap<i32, u32>) -> Result<(), String> {
        // Приёмник — всегда регистр; скретч-регистр допустим: это либо шаг
        // разрешения цикла, либо фиксированный регистр инструкции.
        if !matches!(t.to, Location::Reg(_)) {
            return Err("назначение пересылки не регистр".to_string());
        }
        if let Source::Location(Location::Frame(off)) = t.from {
            if !offsets.contains_key(&off) {
                return Err(format!("пересылка из несуществующего кадра {off}"));
            }
        }
        if let Location::Frame(off) = t.to {
            if !offsets.contains_key(&off) {
                return Err(format!("пересылка в несуществующий кадр {off}"));
            }
        }
        Ok(())
    }
}

/// Аллокация без явно переданного liveness: анализ выполняется внутри с
/// заданными параметрами (`bounds_check` влияет на точки клоббера).
pub fn allocate(func: &Func, options: LivenessOptions) -> RegAllocMap {
    let live = liveness::analyze(func, options);
    allocate_with_liveness(func, &live)
}

/// Аллокация по готовому liveness (E61-01).
pub fn allocate_with_liveness(func: &Func, live: &Liveness) -> RegAllocMap {
    let pools = Pools::new();
    let infos = point_infos(func, live, &pools);
    let def_points = def_points(func, live);
    let mut units = collect_units(func, live, &pools, &infos, &def_points);
    ensure_coverage(func, live, &infos, &def_points, &mut units, &pools);
    compute_hints(func, live, &infos, &def_points, &mut units);

    allocate_class(&mut units, RegClass::Gpr, &pools, &infos, &def_points);
    allocate_class(&mut units, RegClass::Xmm, &pools, &infos, &def_points);

    // Раскладка слотов кадра для вытесненных юнитов.
    let spilled: BTreeSet<SlotId> = units
        .iter()
        .filter(|u| u.loc == UnitLoc::Spill)
        .map(|u| u.slot)
        .collect();
    let mut spill_slots: Vec<SpillSlot> = Vec::new();
    let mut offsets: BTreeMap<SlotId, i32> = BTreeMap::new();
    let mut cursor: u32 = 0;
    for slot in &spilled {
        let ty = units
            .iter()
            .find(|u| u.slot == *slot)
            .map(|u| u.ty)
            .unwrap_or_else(|| slot_ty(func, *slot));
        let size = spill_slot_size(ty);
        cursor += size;
        cursor = align_up(cursor, FRAME_ALIGN);
        let offset = -(cursor as i32);
        offsets.insert(*slot, offset);
        spill_slots.push(SpillSlot {
            slot: *slot,
            offset,
            size,
            align: FRAME_ALIGN,
        });
    }
    let frame_size = align_up(cursor, FRAME_ALIGN);
    for unit in units.iter_mut() {
        if unit.loc == UnitLoc::Spill {
            let offset = *offsets
                .get(&unit.slot)
                .expect("вытесненный слот должен иметь место в кадре");
            unit.loc = UnitLoc::Frame(offset);
        }
    }

    // Куски (сегменты с локациями).
    let mut pieces: Vec<Piece> = Vec::new();
    for unit in &units {
        let location = match unit.loc {
            UnitLoc::Reg(reg) => Location::Reg(reg),
            UnitLoc::Frame(offset) => Location::Frame(offset),
            UnitLoc::Spill | UnitLoc::Unassigned => {
                panic!("regalloc: юнит слота s{} без локации", unit.slot.0)
            }
        };
        for seg in &unit.segs {
            pieces.push(Piece {
                slot: unit.slot,
                class: unit.class,
                segment: *seg,
                location,
            });
        }
    }
    pieces.sort_by_key(|p| (p.slot.0, p.segment.start.0, p.segment.end.0));

    // Планы инструкций и терминаторов.
    let mut insts: BTreeMap<ProgramPoint, InstPlan> = BTreeMap::new();
    for id in &live.order {
        let Some(block) = func.blocks.get(id.0) else {
            continue;
        };
        let Some(bl) = live.blocks.get(id) else {
            continue;
        };
        for (index, inst) in block.insts.iter().enumerate() {
            let point = ProgramPoint(bl.start.0 + 2 * index as u32);
            let info = infos.get(&point).cloned().unwrap_or_default();
            let (value, dst) = match &inst.kind {
                InstKind::Assign { dst, value } => (value, Some(*dst)),
                InstKind::Eval { value } => (value, None),
            };
            let slots = slots_of_rvalue(value);
            let operands = operand_locs(&slots, &info, point, &units);
            let dst_plan = dst.map(|slot| DstPlan {
                slot,
                location: write_location(slot, point, &info, &units),
            });
            let pre = build_pre(&info, point, &units, &pools);
            let post = build_post(&info, point, dst, &units);
            insts.insert(
                point,
                InstPlan {
                    point,
                    block: *id,
                    index,
                    is_term: false,
                    operands,
                    dst: dst_plan,
                    pre,
                    post,
                },
            );
        }
        let point = bl.terminator;
        let info = infos.get(&point).cloned().unwrap_or_default();
        let mut slots = Vec::new();
        term_operand_slots(&block.term, &mut slots);
        let operands = operand_locs(&slots, &info, point, &units);
        let pre = build_pre(&info, point, &units, &pools);
        insts.insert(
            point,
            InstPlan {
                point,
                block: *id,
                index: block.insts.len(),
                is_term: true,
                operands,
                dst: None,
                pre,
                post: Vec::new(),
            },
        );
    }

    // Пересылки входа: входящие ABI-регистры параметров → их домашние локации.
    let entry_start = live
        .blocks
        .get(&func.entry)
        .map(|b| b.start)
        .unwrap_or(ProgramPoint(0));
    let mut entry_moves: Vec<RawMove> = Vec::new();
    for (slot, reg) in param_regs(func) {
        let Some(home) = find_home(slot, entry_start, &units, Side::Read) else {
            continue;
        };
        if home == Location::Reg(reg) {
            continue;
        }
        entry_moves.push(RawMove {
            dst: home,
            src: Source::Location(Location::Reg(reg)),
            slot: Some(slot),
        });
    }
    let entry = resolve_by_class(&entry_moves, &pools, Phase::Before, entry_start);

    // Использованные callee-saved — в порядке профиля цели.
    let used_callee: BTreeSet<PhysReg> = units
        .iter()
        .filter_map(|u| match u.loc {
            UnitLoc::Reg(RegId::Gpr(reg)) if pools.callee_saved.contains(&reg) => Some(reg),
            _ => None,
        })
        .collect();
    let callee_saved: Vec<PhysReg> = pools
        .callee_saved
        .iter()
        .copied()
        .filter(|reg| used_callee.contains(reg))
        .collect();

    RegAllocMap {
        fn_name: func.name.clone(),
        insts,
        pieces,
        callee_saved,
        frame_size,
        frame_align: FRAME_ALIGN,
        spill_slots,
        entry,
        call_points: live.call_points.clone(),
    }
}

/// Детерминированный дамп результата аллокации (обёртка над
/// [`RegAllocMap::dump`]).
pub fn dump(map: &RegAllocMap) -> String {
    map.dump()
}

// ---------------------------------------------------------------------------
// Пул регистров цели
// ---------------------------------------------------------------------------

struct Pools {
    /// Аллоцируемые caller-saved GPR (без скретча), порядок профиля.
    gpr_caller: Vec<RegId>,
    /// Callee-saved GPR, порядок профиля.
    gpr_callee: Vec<RegId>,
    /// Скретч GPR (для разрешения параллельных пересылок).
    gpr_scratch: Vec<RegId>,
    /// Аллоцируемые XMM (без скретча), порядок профиля.
    xmm: Vec<RegId>,
    /// Скретч XMM.
    xmm_scratch: Vec<RegId>,
    /// Все caller-saved регистры цели (GPR и все XMM, включая скретч).
    caller_saved: BTreeSet<RegId>,
    /// Консервативный клоббер вызова/хелпера/guard (E61-02).
    call_clobbers: BTreeSet<RegId>,
    /// Callee-saved GPR в порядке профиля.
    callee_saved: Vec<PhysReg>,
    /// Все скретч-регистры (GPR + XMM).
    scratch: BTreeSet<RegId>,
}

impl Pools {
    fn new() -> Pools {
        let regs = target::active().registers;
        let gpr_scratch: Vec<RegId> = regs.scratch.iter().map(|r| RegId::Gpr(*r)).collect();
        let gpr_scratch_set: BTreeSet<PhysReg> = regs.scratch.iter().copied().collect();
        let gpr_caller: Vec<RegId> = regs
            .caller_saved
            .iter()
            .copied()
            .filter(|r| !gpr_scratch_set.contains(r))
            .map(RegId::Gpr)
            .collect();
        let gpr_callee: Vec<RegId> = regs.callee_saved.iter().map(|r| RegId::Gpr(*r)).collect();
        let xmm_scratch: Vec<RegId> = regs.vec_scratch.iter().map(|n| RegId::Xmm(*n)).collect();
        let xmm: Vec<RegId> = target::VEC_CALLER_SAVED
            .iter()
            .copied()
            .filter(|n| !regs.vec_scratch.contains(n))
            .map(RegId::Xmm)
            .collect();
        let mut caller_saved: BTreeSet<RegId> = BTreeSet::new();
        for reg in regs.caller_saved {
            caller_saved.insert(RegId::Gpr(*reg));
        }
        for name in target::VEC_CALLER_SAVED {
            caller_saved.insert(RegId::Xmm(name));
        }
        let mut call_clobbers: BTreeSet<RegId> = BTreeSet::new();
        for reg in abi::CALL_GPR_CLOBBERS {
            call_clobbers.insert(RegId::Gpr(*reg));
        }
        for name in abi::CALL_VEC_CLOBBERS {
            call_clobbers.insert(RegId::Xmm(*name));
        }
        let mut scratch: BTreeSet<RegId> = BTreeSet::new();
        scratch.extend(gpr_scratch.iter().copied());
        scratch.extend(xmm_scratch.iter().copied());
        Pools {
            gpr_caller,
            gpr_callee,
            gpr_scratch,
            xmm,
            xmm_scratch,
            caller_saved,
            call_clobbers,
            callee_saved: regs.callee_saved.to_vec(),
            scratch,
        }
    }

    fn is_scratch(&self, reg: RegId) -> bool {
        self.scratch.contains(&reg)
    }
}

fn abi_gpr(name: &str) -> RegId {
    RegId::Gpr(
        target::GPR_ALL
            .iter()
            .copied()
            .find(|reg| reg.name64 == name)
            .unwrap_or_else(|| panic!("regalloc: регистр `{name}` отсутствует в профиле цели")),
    )
}

fn abi_gpr_by8(name: &str) -> RegId {
    RegId::Gpr(
        target::GPR_ALL
            .iter()
            .copied()
            .find(|reg| reg.name8 == name)
            .unwrap_or_else(|| {
                panic!("regalloc: 8-битная форма `{name}` отсутствует в профиле цели")
            }),
    )
}

fn abi_xmm(name: &str) -> RegId {
    RegId::Xmm(
        target::VEC_CALLER_SAVED
            .iter()
            .copied()
            .find(|reg| *reg == name)
            .unwrap_or_else(|| {
                panic!("regalloc: векторный регистр `{name}` отсутствует в профиле цели")
            }),
    )
}

fn align_up(value: u32, align: u32) -> u32 {
    (value + align - 1) / align * align
}

fn slot_ty(func: &Func, slot: SlotId) -> Ty {
    func.slots.get(slot.0).map(|s| s.ty).unwrap_or(Ty::I64)
}

fn class_of_type(ty: Ty) -> RegClass {
    RegClass::for_type(ty).unwrap_or(RegClass::Gpr)
}

/// Регистр возврата функции типа `ty` (по ABI).
fn return_reg(ty: Ty) -> Option<RegId> {
    RegClass::for_type(ty).map(|class| match class {
        RegClass::Gpr => abi_gpr(abi::INT_RETURN),
        RegClass::Xmm => abi_xmm(abi::VEC_RETURN),
    })
}

fn param_regs(func: &Func) -> BTreeMap<SlotId, RegId> {
    let mut out = BTreeMap::new();
    let mut ints = 0usize;
    let mut vecs = 0usize;
    for slot in &func.params {
        let ty = slot_ty(func, *slot);
        match RegClass::for_type(ty) {
            Some(RegClass::Gpr) => {
                if let Some(name) = abi::ARG_REGS.get(ints).copied() {
                    out.insert(*slot, abi_gpr(name));
                    ints += 1;
                }
            }
            Some(RegClass::Xmm) => {
                if let Some(name) = abi::XMM_REGS.get(vecs).copied() {
                    out.insert(*slot, abi_xmm(name));
                    vecs += 1;
                }
            }
            None => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Операнды IR
// ---------------------------------------------------------------------------

fn push_slot(op: &Operand, out: &mut Vec<SlotId>) {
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
                push_slot(arg, out);
            }
        }
        Rvalue::Spawn { stack_top, arg, .. } => {
            push_slot(stack_top, out);
            push_slot(arg, out);
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            push_slot(cond, out);
            push_slot(then_value, out);
            push_slot(else_value, out);
        }
        Rvalue::MulAddConst { x, .. } => push_slot(x, out),
    }
}

fn slots_of_rvalue(value: &Rvalue) -> Vec<SlotId> {
    let mut out = Vec::new();
    rvalue_operand_slots(value, &mut out);
    out
}

fn term_operand_slots(term: &Term, out: &mut Vec<SlotId>) {
    match term {
        Term::Jump { .. } | Term::Unreachable { .. } => {}
        Term::Branch { cond, .. } => push_slot(cond, out),
        Term::Ret { value, .. } => {
            if let Some(op) = value {
                push_slot(op, out);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ограничения точек (фиксированные регистры и клобберы)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct PointInfo {
    /// Точка входит в `Liveness::call_points`.
    is_call: bool,
    /// Слот → обязательный регистр при чтении (в порядке аргументов; один слот
    /// может встретиться несколько раз, напр. `f(x, x)`).
    fixed_operands: Vec<(SlotId, RegId)>,
    /// Константные аргументы, материализуемые прямо в фиксированный регистр.
    fixed_const_args: Vec<(RegId, Const)>,
    /// Обязательный регистр результата.
    fixed_dst: Option<RegId>,
    /// Регистры, затираемые/занимаемые инструкцией (для чужих значений,
    /// живущих через неё).
    clobbers: BTreeSet<RegId>,
    /// Слоты-операнды в порядке появления в IR.
    operand_slots: Vec<SlotId>,
}

impl PointInfo {
    /// Все фиксированные регистры слота в порядке аргументов.
    fn fixed_regs(&self, slot: SlotId) -> Vec<RegId> {
        self.fixed_operands
            .iter()
            .filter(|(s, _)| *s == slot)
            .map(|(_, r)| *r)
            .collect()
    }

    fn has_fixed(&self, slot: SlotId) -> bool {
        self.fixed_operands.iter().any(|(s, _)| *s == slot)
    }
}

fn is_div_op(op: &str) -> bool {
    op == "i64.div" || op == "i64.rem"
}

fn is_shift_op(op: &str) -> bool {
    op == "i64.shl" || op == "i64.shr" || op == "i64.sar"
}

fn point_infos(func: &Func, live: &Liveness, pools: &Pools) -> BTreeMap<ProgramPoint, PointInfo> {
    let mut infos: BTreeMap<ProgramPoint, PointInfo> = BTreeMap::new();
    for id in &live.order {
        let Some(block) = func.blocks.get(id.0) else {
            continue;
        };
        let Some(bl) = live.blocks.get(id) else {
            continue;
        };
        for (index, inst) in block.insts.iter().enumerate() {
            let point = ProgramPoint(bl.start.0 + 2 * index as u32);
            let (value, dst) = match &inst.kind {
                InstKind::Assign { dst, value } => (value, Some(*dst)),
                InstKind::Eval { value } => (value, None),
            };
            let is_call = live.call_points.contains(&point);
            let info = build_info(func, value, dst, is_call, pools);
            infos.insert(point, info);
        }
        let point = bl.terminator;
        let mut info = PointInfo::default();
        term_operand_slots(&block.term, &mut info.operand_slots);
        if let Term::Ret {
            value: Some(op), ..
        } = &block.term
        {
            if let Some(reg) = return_reg(func.ret) {
                match op {
                    Operand::Slot(id) => info.fixed_operands.push((*id, reg)),
                    Operand::Const(c) => info.fixed_const_args.push((reg, c.clone())),
                }
            }
        }
        infos.insert(point, info);
    }
    infos
}

fn build_info(
    func: &Func,
    value: &Rvalue,
    dst: Option<SlotId>,
    is_call: bool,
    pools: &Pools,
) -> PointInfo {
    let mut info = PointInfo::default();
    info.is_call = is_call;
    rvalue_operand_slots(value, &mut info.operand_slots);
    if is_call {
        info.clobbers.extend(pools.call_clobbers.iter().copied());
    }
    let operand_class = |op: &Operand| -> Option<RegClass> {
        match op {
            Operand::Slot(id) => RegClass::for_type(slot_ty(func, *id)),
            Operand::Const(c) => RegClass::for_type(c.ty),
        }
    };
    let push_arg = |op: &Operand, reg: RegId, info: &mut PointInfo| match op {
        Operand::Slot(id) => info.fixed_operands.push((*id, reg)),
        Operand::Const(c) => info.fixed_const_args.push((reg, c.clone())),
    };
    match value {
        Rvalue::Call { args, .. } => {
            let mut ints = 0usize;
            let mut vecs = 0usize;
            for arg in args {
                match operand_class(arg) {
                    Some(RegClass::Gpr) => {
                        if let Some(name) = abi::ARG_REGS.get(ints).copied() {
                            push_arg(arg, abi_gpr(name), &mut info);
                        }
                        ints += 1;
                    }
                    Some(RegClass::Xmm) => {
                        if let Some(name) = abi::XMM_REGS.get(vecs).copied() {
                            push_arg(arg, abi_xmm(name), &mut info);
                        }
                        vecs += 1;
                    }
                    None => {}
                }
            }
            if let Some(slot) = dst {
                info.fixed_dst = return_reg(slot_ty(func, slot));
            }
        }
        Rvalue::Spawn { stack_top, .. } => {
            // clone: вершина детского стека — второй аргумент (`SPAWN_REGS[1]`).
            push_arg(stack_top, abi_gpr(abi::SPAWN_REGS[1]), &mut info);
            if dst.is_some() {
                info.fixed_dst = Some(abi_gpr(abi::INT_RETURN));
            }
        }
        Rvalue::Builtin { op, args } => {
            if op.starts_with("sys.") {
                if op == "sys.futex_wait" || op == "sys.futex_wake" {
                    // futex: адрес → rdi (`SYSCALL_ARG_REGS[0]`), значение → rdx
                    // (`SYSCALL_ARG_REGS[2]`); rsi занят кодом операции.
                    for (index, arg) in args.iter().enumerate() {
                        let idx = match index {
                            0 => 0,
                            1 => 2,
                            _ => break,
                        };
                        if let Some(name) = abi::SYSCALL_ARG_REGS.get(idx).copied() {
                            push_arg(arg, abi_gpr(name), &mut info);
                        }
                    }
                } else {
                    for (index, arg) in args.iter().enumerate() {
                        if let Some(name) = abi::SYSCALL_ARG_REGS.get(index).copied() {
                            push_arg(arg, abi_gpr(name), &mut info);
                        }
                    }
                }
                if dst.is_some() {
                    info.fixed_dst = Some(abi_gpr(abi::SYSCALL_RETURN));
                }
            } else if op == "thread.spawn" {
                for (index, arg) in args.iter().enumerate() {
                    // args[0] — имя воркера (не значение); args[1] — stack_top
                    // → `SPAWN_REGS[1]`; args[2] — arg (без фиксированного
                    // регистра, его кладёт в стек сам эмиттер).
                    if index == 1 {
                        push_arg(arg, abi_gpr(abi::SPAWN_REGS[1]), &mut info);
                    }
                }
                if dst.is_some() {
                    info.fixed_dst = Some(abi_gpr(abi::INT_RETURN));
                }
            } else if op.starts_with("print.") {
                if let Some(arg) = args.first() {
                    let reg = match operand_class(arg) {
                        Some(RegClass::Xmm) => abi_xmm(abi::XMM_REGS[0]),
                        _ => abi_gpr(abi::ARG_REGS[0]),
                    };
                    push_arg(arg, reg, &mut info);
                }
            } else if is_div_op(op) {
                let low = abi_gpr(abi::DIV_LOW);
                let high = abi_gpr(abi::DIV_HIGH);
                info.clobbers.insert(low);
                info.clobbers.insert(high);
                if let Some(arg) = args.first() {
                    push_arg(arg, low, &mut info);
                }
                if let Some(arg) = args.get(1) {
                    match arg {
                        Operand::Slot(_) | Operand::Const(_) => {
                            push_arg(arg, high, &mut info);
                        }
                    }
                }
                if dst.is_some() {
                    info.fixed_dst = Some(if op == "i64.rem" { high } else { low });
                }
            } else if is_shift_op(op) && args.len() == 2 {
                if matches!(args.get(1), Some(Operand::Slot(_))) {
                    let reg = abi_gpr_by8(abi::SHIFT_COUNT);
                    push_arg(&args[1], reg, &mut info);
                    info.clobbers.insert(reg);
                }
            }
        }
        _ => {}
    }
    info
}

fn def_points(func: &Func, live: &Liveness) -> BTreeMap<ProgramPoint, SlotId> {
    let mut out = BTreeMap::new();
    for id in &live.order {
        let Some(block) = func.blocks.get(id.0) else {
            continue;
        };
        let Some(bl) = live.blocks.get(id) else {
            continue;
        };
        for (index, inst) in block.insts.iter().enumerate() {
            if let InstKind::Assign { dst, .. } = &inst.kind {
                out.insert(ProgramPoint(bl.start.0 + 2 * index as u32), *dst);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Юниты аллокации
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnitLoc {
    Unassigned,
    Reg(RegId),
    Spill,
    Frame(i32),
}

#[derive(Clone, Debug)]
struct Unit {
    slot: SlotId,
    ty: Ty,
    class: RegClass,
    segs: Vec<Segment>,
    weight: u64,
    #[allow(dead_code)]
    loop_depth: u32,
    /// Значение живо через клоббер-точку или рождается в ней: домашняя локация
    /// не может быть caller-saved.
    crosses: bool,
    /// Статические подсказки регистров.
    hints: Vec<RegId>,
    /// Слот-источник `Copy`, если первая точка юнита — `dst = Copy(src)`.
    copy_src: Option<SlotId>,
    loc: UnitLoc,
}

impl Unit {
    fn start(&self) -> ProgramPoint {
        self.segs[0].start
    }

    fn end(&self) -> ProgramPoint {
        self.segs[self.segs.len() - 1].end
    }
}

#[derive(Clone, Copy, Debug)]
struct Hold {
    unit: usize,
    reg: RegId,
    seg_idx: usize,
}

fn collect_units(
    func: &Func,
    live: &Liveness,
    pools: &Pools,
    _infos: &BTreeMap<ProgramPoint, PointInfo>,
    def_points: &BTreeMap<ProgramPoint, SlotId>,
) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    for (slot_id, interval) in &live.intervals {
        if interval.segments.is_empty() {
            continue;
        }
        let ty = slot_ty(func, *slot_id);
        // Группировка сегментов в юниты: новый юнит — если сегмент стартует в
        // точке определения этого слота (новое значение, старое мертво).
        let mut groups: Vec<Vec<Segment>> = Vec::new();
        for seg in &interval.segments {
            let new_def = !groups.is_empty() && def_points.get(&seg.start) == Some(slot_id);
            if groups.is_empty() || new_def {
                groups.push(vec![*seg]);
            } else if let Some(last) = groups.last_mut() {
                last.push(*seg);
            }
        }
        for segs in groups {
            let crosses = segs.iter().any(|seg| {
                live.call_points.iter().any(|point| {
                    (seg.start < *point && *point < seg.end)
                        || (seg.start == *point && seg.end > *point)
                })
            });
            units.push(Unit {
                slot: *slot_id,
                ty,
                class: interval.class,
                segs,
                weight: interval.weight,
                loop_depth: interval.loop_depth,
                crosses,
                hints: Vec::new(),
                copy_src: None,
                loc: UnitLoc::Unassigned,
            });
        }
    }
    units.sort_by_key(|u| (u.start().0, u.slot.0));
    let _ = pools;
    units
}

/// Гарантирует, что каждый слот-операнд и результат каждой инструкции покрыты
/// юнитом (страховка от несогласованного liveness; для корректного IR это
/// ничего не добавляет).
fn ensure_coverage(
    func: &Func,
    live: &Liveness,
    infos: &BTreeMap<ProgramPoint, PointInfo>,
    def_points: &BTreeMap<ProgramPoint, SlotId>,
    units: &mut Vec<Unit>,
    _pools: &Pools,
) {
    let mut missing: BTreeSet<(SlotId, ProgramPoint)> = BTreeSet::new();
    for (point, info) in infos {
        for slot in &info.operand_slots {
            if !units
                .iter()
                .any(|u| u.slot == *slot && u.segs.iter().any(|s| s.contains(*point)))
            {
                missing.insert((*slot, *point));
            }
        }
    }
    for (point, slot) in def_points {
        if !units
            .iter()
            .any(|u| u.slot == *slot && u.segs.iter().any(|s| s.contains(*point)))
        {
            missing.insert((*slot, *point));
        }
    }
    for (slot, point) in missing {
        let ty = slot_ty(func, slot);
        let class = class_of_type(ty);
        let crosses = live.call_points.contains(&point);
        units.push(Unit {
            slot,
            ty,
            class,
            segs: vec![Segment {
                start: point,
                end: point,
            }],
            weight: 1,
            loop_depth: 0,
            crosses,
            hints: Vec::new(),
            copy_src: None,
            loc: UnitLoc::Unassigned,
        });
    }
    units.sort_by_key(|u| (u.start().0, u.slot.0, u.segs[0].end.0));
}

fn compute_hints(
    func: &Func,
    live: &Liveness,
    infos: &BTreeMap<ProgramPoint, PointInfo>,
    def_points: &BTreeMap<ProgramPoint, SlotId>,
    units: &mut [Unit],
) {
    // Подсказки от фиксированных операндов/результатов.
    let mut use_hints: BTreeMap<SlotId, Vec<(ProgramPoint, RegId)>> = BTreeMap::new();
    let mut def_hints: BTreeMap<SlotId, Vec<(ProgramPoint, RegId)>> = BTreeMap::new();
    for (point, info) in infos {
        for (slot, reg) in &info.fixed_operands {
            use_hints.entry(*slot).or_default().push((*point, *reg));
        }
        if let Some(reg) = info.fixed_dst {
            if let Some(slot) = def_points.get(point) {
                def_hints.entry(*slot).or_default().push((*point, reg));
            }
        }
    }
    // Точки `dst = Copy(src)` для коалесцирования копий.
    let mut copy_at: BTreeMap<ProgramPoint, SlotId> = BTreeMap::new();
    for id in &live.order {
        let Some(block) = func.blocks.get(id.0) else {
            continue;
        };
        let Some(bl) = live.blocks.get(id) else {
            continue;
        };
        for (index, inst) in block.insts.iter().enumerate() {
            if let InstKind::Assign {
                value: Rvalue::Copy(src),
                dst,
            } = &inst.kind
            {
                let point = ProgramPoint(bl.start.0 + 2 * index as u32);
                copy_at.insert(point, *src);
                let _ = dst;
            }
        }
    }
    let entry_start = live
        .blocks
        .get(&func.entry)
        .map(|b| b.start)
        .unwrap_or(ProgramPoint(0));
    let params = param_regs(func);

    for unit in units.iter_mut() {
        let mut hints: Vec<RegId> = Vec::new();
        if let Some(list) = use_hints.get(&unit.slot) {
            for (point, reg) in list {
                // Операнд читается этим юнитом и умирает в точке — фиксированный
                // регистр может стать домашним (коалесцирование).
                if unit
                    .segs
                    .iter()
                    .any(|s| s.contains(*point) && s.end == *point)
                {
                    push_unique(&mut hints, *reg);
                }
            }
        }
        if let Some(list) = def_hints.get(&unit.slot) {
            for (point, reg) in list {
                if unit
                    .segs
                    .iter()
                    .any(|s| s.contains(*point) && s.start == *point)
                {
                    push_unique(&mut hints, *reg);
                }
            }
        }
        if let Some(reg) = params.get(&unit.slot) {
            if unit.start() == entry_start {
                push_unique(&mut hints, *reg);
            }
        }
        unit.hints = hints;
        if let Some(src) = copy_at.get(&unit.start()) {
            unit.copy_src = Some(*src);
        }
    }
}

fn push_unique(list: &mut Vec<RegId>, reg: RegId) {
    if !list.contains(&reg) {
        list.push(reg);
    }
}

// ---------------------------------------------------------------------------
// Алгоритм Linear Scan с дырами
// ---------------------------------------------------------------------------

/// Конфликт двух наборов сегментов: перекрытие, кроме касания в одной
/// граничной точке нетривиальных отрезков (`a.end == b.start`, оба
/// `start < end`).
fn segs_interfere(a: &[Segment], b: &[Segment]) -> bool {
    for s1 in a {
        for s2 in b {
            if s1.end < s2.start || s2.end < s1.start {
                continue;
            }
            if s1.end == s2.start || s2.end == s1.start {
                if s1.start < s1.end && s2.start < s2.end {
                    continue;
                }
            }
            return true;
        }
    }
    false
}

fn update_holds(
    active: &mut Vec<Hold>,
    inactive: &mut Vec<Hold>,
    units: &[Unit],
    pos: ProgramPoint,
) {
    let mut i = 0;
    while i < active.len() {
        let h = active[i];
        let u = &units[h.unit];
        let mut seg_idx = h.seg_idx;
        while seg_idx < u.segs.len() && u.segs[seg_idx].end < pos {
            seg_idx += 1;
        }
        if seg_idx >= u.segs.len() {
            active.remove(i);
            continue;
        }
        if u.segs[seg_idx].start <= pos {
            active[i] = Hold { seg_idx, ..h };
            i += 1;
        } else {
            active.remove(i);
            inactive.push(Hold { seg_idx, ..h });
        }
    }
    let mut j = 0;
    while j < inactive.len() {
        let h = inactive[j];
        let u = &units[h.unit];
        let mut seg_idx = h.seg_idx;
        while seg_idx < u.segs.len() && u.segs[seg_idx].end < pos {
            seg_idx += 1;
        }
        if seg_idx >= u.segs.len() {
            inactive.remove(j);
            continue;
        }
        if u.segs[seg_idx].start <= pos {
            inactive.remove(j);
            active.push(Hold { seg_idx, ..h });
            continue;
        }
        inactive[j] = Hold { seg_idx, ..h };
        j += 1;
    }
}

/// Регистры, запрещённые как домашняя локация: затираемые инструкциями,
/// через которые значение живёт, и на границах, где оно не защищено
/// фиксированным регистром.
fn forbidden_homes(
    unit: &Unit,
    infos: &BTreeMap<ProgramPoint, PointInfo>,
    def_points: &BTreeMap<ProgramPoint, SlotId>,
) -> BTreeSet<RegId> {
    let mut out = BTreeSet::new();
    for seg in &unit.segs {
        if seg.end.0 > seg.start.0 {
            for (_, info) in infos.range((Bound::Excluded(seg.start), Bound::Excluded(seg.end))) {
                out.extend(info.clobbers.iter().copied());
            }
        }
        if let Some(info) = infos.get(&seg.start) {
            let defined_here = def_points.get(&seg.start) == Some(&unit.slot);
            // Одноточечный отрезок: значение только читается (или определено)
            // здесь; фиксированный операнд читается до клоббера инструкции.
            let single = seg.start == seg.end;
            if !defined_here && !(single && info.has_fixed(unit.slot)) {
                out.extend(info.clobbers.iter().copied());
            }
        }
        if seg.end != seg.start {
            if let Some(info) = infos.get(&seg.end) {
                if !info.has_fixed(unit.slot) {
                    out.extend(info.clobbers.iter().copied());
                }
            }
        }
    }
    out
}

fn forbidden_for_piece(
    piece: &Piece,
    func: &Func,
    infos: &BTreeMap<ProgramPoint, PointInfo>,
    def_points: &BTreeMap<ProgramPoint, SlotId>,
) -> BTreeSet<RegId> {
    let unit = Unit {
        slot: piece.slot,
        ty: slot_ty(func, piece.slot),
        class: piece.class,
        segs: vec![piece.segment],
        weight: 0,
        loop_depth: 0,
        crosses: false,
        hints: Vec::new(),
        copy_src: None,
        loc: UnitLoc::Unassigned,
    };
    forbidden_homes(&unit, infos, def_points)
}

fn copy_partner_reg(units: &[Unit], ui: usize, src: SlotId) -> Option<RegId> {
    let start = units[ui].start();
    for (i, unit) in units.iter().enumerate() {
        if i == ui || unit.slot != src {
            continue;
        }
        if let UnitLoc::Reg(reg) = unit.loc {
            if unit
                .segs
                .iter()
                .any(|s| s.contains(start) && s.end == start)
            {
                return Some(reg);
            }
        }
    }
    None
}

fn allocate_class(
    units: &mut [Unit],
    class: RegClass,
    pools: &Pools,
    infos: &BTreeMap<ProgramPoint, PointInfo>,
    def_points: &BTreeMap<ProgramPoint, SlotId>,
) {
    let mut order: Vec<usize> = (0..units.len())
        .filter(|&i| units[i].class == class)
        .collect();
    order.sort_by_key(|&i| (units[i].start().0, units[i].slot.0));

    let base_pool: Vec<RegId> = match class {
        RegClass::Gpr => pools
            .gpr_caller
            .iter()
            .chain(pools.gpr_callee.iter())
            .copied()
            .collect(),
        RegClass::Xmm => pools.xmm.clone(),
    };
    let restricted_pool: Vec<RegId> = match class {
        RegClass::Gpr => pools.gpr_callee.clone(),
        RegClass::Xmm => Vec::new(),
    };

    let mut active: Vec<Hold> = Vec::new();
    let mut inactive: Vec<Hold> = Vec::new();

    for &ui in &order {
        let start = units[ui].start();
        update_holds(&mut active, &mut inactive, units, start);

        let unit = units[ui].clone();
        let forbidden = forbidden_homes(&unit, infos, def_points);
        let allowed: &[RegId] = if unit.crosses {
            &restricted_pool
        } else {
            &base_pool
        };

        // Занятые регистры и кандидаты на вытеснение.
        let mut holds: Vec<(bool, usize, usize, RegId)> = Vec::new();
        for (pos, h) in active.iter().enumerate() {
            holds.push((true, pos, h.unit, h.reg));
        }
        for (pos, h) in inactive.iter().enumerate() {
            holds.push((false, pos, h.unit, h.reg));
        }
        let mut busy: BTreeSet<RegId> = BTreeSet::new();
        // Занятые регистры интерферирующих юнитов и их число: вытеснить можно
        // только единственного владельца регистра.
        let mut busy_users: BTreeMap<RegId, usize> = BTreeMap::new();
        for (_, _, vunit, reg) in &holds {
            if segs_interfere(&unit.segs, &units[*vunit].segs) {
                busy.insert(*reg);
                *busy_users.entry(*reg).or_insert(0) += 1;
            }
        }

        // 1. Подсказки (фиксированные регистры, параметры, коалесцирование).
        let mut hints: Vec<RegId> = unit.hints.clone();
        if let Some(src) = unit.copy_src {
            if let Some(reg) = copy_partner_reg(units, ui, src) {
                hints.insert(0, reg);
            }
        }
        let mut choice: Option<RegId> = None;
        for reg in &hints {
            if allowed.contains(reg) && !busy.contains(reg) && !forbidden.contains(reg) {
                choice = Some(*reg);
                break;
            }
        }
        // 2. Первый свободный регистр пула.
        if choice.is_none() {
            for reg in allowed {
                if !busy.contains(reg) && !forbidden.contains(reg) {
                    choice = Some(*reg);
                    break;
                }
            }
        }
        if let Some(reg) = choice {
            units[ui].loc = UnitLoc::Reg(reg);
            active.push(Hold {
                unit: ui,
                reg,
                seg_idx: 0,
            });
            continue;
        }

        // 3. Вытеснение: жертва с наибольшим end, наименьшим весом, наибольшим
        //    SlotId (детерминизм).
        let mut victim: Option<(usize, RegId, bool, usize)> = None;
        let mut best_key: Option<(u32, std::cmp::Reverse<u64>, usize, usize)> = None;
        for (is_active, pos, vunit, reg) in &holds {
            if !segs_interfere(&unit.segs, &units[*vunit].segs) {
                continue;
            }
            if !allowed.contains(reg) || forbidden.contains(reg) {
                continue;
            }
            // Регистр делят несколько интерферирующих юнитов (касание на
            // границе) — вытеснение одного освободит его не полностью.
            if busy_users.get(reg).copied().unwrap_or(0) != 1 {
                continue;
            }
            let v = &units[*vunit];
            let key = (v.end().0, std::cmp::Reverse(v.weight), v.slot.0, *vunit);
            if best_key.map_or(true, |b| key > b) {
                best_key = Some(key);
                victim = Some((*vunit, *reg, *is_active, *pos));
            }
        }
        let mut assigned = false;
        if let Some((vunit, reg, is_active, pos)) = victim {
            let v_end = units[vunit].end();
            let u_end = unit.end();
            let better = v_end > u_end || (v_end == u_end && units[vunit].weight < unit.weight);
            if better {
                units[vunit].loc = UnitLoc::Spill;
                if is_active {
                    active.remove(pos);
                } else {
                    inactive.remove(pos);
                }
                units[ui].loc = UnitLoc::Reg(reg);
                active.push(Hold {
                    unit: ui,
                    reg,
                    seg_idx: 0,
                });
                assigned = true;
            }
        }
        if !assigned {
            units[ui].loc = UnitLoc::Spill;
        }
    }
}

// ---------------------------------------------------------------------------
// Планы инструкций, пересылки
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Read,
    Write,
}

fn resolved_loc(unit: &Unit) -> Location {
    match unit.loc {
        UnitLoc::Reg(reg) => Location::Reg(reg),
        UnitLoc::Frame(offset) => Location::Frame(offset),
        UnitLoc::Spill | UnitLoc::Unassigned => {
            panic!("regalloc: юнит слота s{} без локации", unit.slot.0)
        }
    }
}

fn find_home(slot: SlotId, point: ProgramPoint, units: &[Unit], side: Side) -> Option<Location> {
    let mut best: Option<((u32, u32), Location)> = None;
    for unit in units {
        if unit.slot != slot {
            continue;
        }
        for seg in &unit.segs {
            if !seg.contains(point) {
                continue;
            }
            let key = match side {
                Side::Read => (seg.end.0, seg.start.0),
                Side::Write => (u32::MAX - seg.start.0, seg.end.0),
            };
            if best.map_or(true, |(k, _)| key < k) {
                best = Some((key, resolved_loc(unit)));
            }
        }
    }
    best.map(|(_, loc)| loc)
}

fn home_location(slot: SlotId, point: ProgramPoint, units: &[Unit], side: Side) -> Location {
    find_home(slot, point, units, side).unwrap_or_else(|| {
        panic!(
            "regalloc: нет локации слота s{} в точке {}",
            slot.0, point.0
        )
    })
}

fn operand_locs(
    slots: &[SlotId],
    info: &PointInfo,
    point: ProgramPoint,
    units: &[Unit],
) -> Vec<OperandLoc> {
    let mut seen: BTreeMap<SlotId, usize> = BTreeMap::new();
    let mut out: Vec<OperandLoc> = Vec::with_capacity(slots.len());
    for slot in slots {
        let occurrence = *seen.get(slot).unwrap_or(&0);
        seen.insert(*slot, occurrence + 1);
        let fixed = info.fixed_regs(*slot);
        let location = match fixed.get(occurrence) {
            Some(reg) => Location::Reg(*reg),
            None => home_location(*slot, point, units, Side::Read),
        };
        out.push(OperandLoc {
            slot: *slot,
            occurrence,
            location,
        });
    }
    out
}

fn write_location(slot: SlotId, point: ProgramPoint, info: &PointInfo, units: &[Unit]) -> Location {
    if let Some(reg) = info.fixed_dst {
        return Location::Reg(reg);
    }
    home_location(slot, point, units, Side::Write)
}

fn build_pre(
    info: &PointInfo,
    point: ProgramPoint,
    units: &[Unit],
    pools: &Pools,
) -> Vec<Transfer> {
    if info.fixed_operands.is_empty() && info.fixed_const_args.is_empty() {
        return Vec::new();
    }
    let mut raw: Vec<RawMove> = Vec::new();
    for (slot, reg) in &info.fixed_operands {
        let home = home_location(*slot, point, units, Side::Read);
        if home == Location::Reg(*reg) {
            continue; // коалесцировано: значение уже в целевом регистре
        }
        raw.push(RawMove {
            dst: Location::Reg(*reg),
            src: Source::Location(home),
            slot: Some(*slot),
        });
    }
    for (reg, value) in &info.fixed_const_args {
        raw.push(RawMove {
            dst: Location::Reg(*reg),
            src: Source::Const(value.clone()),
            slot: None,
        });
    }
    resolve_by_class(&raw, pools, Phase::Before, point)
}

fn build_post(
    info: &PointInfo,
    point: ProgramPoint,
    dst: Option<SlotId>,
    units: &[Unit],
) -> Vec<Transfer> {
    let (Some(fixed), Some(slot)) = (info.fixed_dst, dst) else {
        return Vec::new();
    };
    let home = home_location(slot, point, units, Side::Write);
    if home == Location::Reg(fixed) {
        return Vec::new();
    }
    let from = Source::Location(Location::Reg(fixed));
    let kind = match home {
        Location::Frame(_) => TransferKind::Store,
        Location::Reg(_) => TransferKind::Move,
    };
    vec![Transfer {
        phase: Phase::After,
        point,
        slot: Some(slot),
        from,
        to: home,
        kind,
    }]
}

#[derive(Clone, Debug)]
struct RawMove {
    dst: Location,
    src: Source,
    slot: Option<SlotId>,
}

fn is_noop(m: &RawMove) -> bool {
    match (&m.src, &m.dst) {
        (Source::Location(a), b) => a == b,
        _ => false,
    }
}

/// Разрешение набора параллельных пересылок: раздельно по классам (GPR и XMM
/// независимы), затем — топологический порядок с разрывом циклов через скретч
/// класса.
fn resolve_by_class(
    moves: &[RawMove],
    pools: &Pools,
    phase: Phase,
    point: ProgramPoint,
) -> Vec<Transfer> {
    let gpr: Vec<RawMove> = moves
        .iter()
        .filter(|m| dst_class(&m.dst) == RegClass::Gpr)
        .cloned()
        .collect();
    let xmm: Vec<RawMove> = moves
        .iter()
        .filter(|m| dst_class(&m.dst) == RegClass::Xmm)
        .cloned()
        .collect();
    let mut out = resolve_parallel(&gpr, &pools.gpr_scratch, phase, point);
    out.extend(resolve_parallel(&xmm, &pools.xmm_scratch, phase, point));
    out
}

fn dst_class(dst: &Location) -> RegClass {
    match dst {
        Location::Reg(reg) => reg.class(),
        Location::Frame(_) => RegClass::Gpr,
    }
}

fn resolve_parallel(
    moves: &[RawMove],
    scratch: &[RegId],
    phase: Phase,
    point: ProgramPoint,
) -> Vec<Transfer> {
    let mut pending: Vec<RawMove> = moves.iter().filter(|m| !is_noop(m)).cloned().collect();
    let mut out: Vec<Transfer> = Vec::new();
    while !pending.is_empty() {
        // Готовое перемещение: его регистр-назначение не читается оставшимися
        // (запись в него уничтожит старое значение, которое ещё нужно).
        let ready = pending.iter().position(|m| match m.dst {
            Location::Reg(d) => !pending
                .iter()
                .any(|o| matches!(o.src, Source::Location(Location::Reg(r)) if r == d)),
            Location::Frame(_) => true,
        });
        if let Some(index) = ready {
            let m = pending.remove(index);
            out.push(make_transfer(&m, phase, point));
            continue;
        }
        // Цикл: сохраняем значение назначения первого перемещения в скретч и
        // перенаправляем чтения этого регистра на скретч.
        let first = pending[0].clone();
        let Location::Reg(dst_reg) = first.dst else {
            let m = pending.remove(0);
            out.push(make_transfer(&m, phase, point));
            continue;
        };
        let mut used: BTreeSet<RegId> = BTreeSet::new();
        for m in &pending {
            if let Location::Reg(reg) = m.dst {
                used.insert(reg);
            }
            if let Source::Location(Location::Reg(reg)) = &m.src {
                used.insert(*reg);
            }
        }
        let scratch_reg = scratch.iter().copied().find(|r| !used.contains(r));
        let Some(scratch_reg) = scratch_reg else {
            // Свободного скретча нет (не достигается при двух скретчах класса):
            // выдаём перемещение как есть, чтобы не зациклиться.
            let m = pending.remove(0);
            out.push(make_transfer(&m, phase, point));
            continue;
        };
        out.push(Transfer {
            phase,
            point,
            slot: first.slot,
            from: Source::Location(Location::Reg(dst_reg)),
            to: Location::Reg(scratch_reg),
            kind: TransferKind::Move,
        });
        for m in pending.iter_mut() {
            if let Source::Location(Location::Reg(reg)) = &mut m.src {
                if *reg == dst_reg {
                    *reg = scratch_reg;
                }
            }
        }
    }
    out
}

fn make_transfer(m: &RawMove, phase: Phase, point: ProgramPoint) -> Transfer {
    let kind = match (&m.src, &m.dst) {
        (_, Location::Frame(_)) => TransferKind::Store,
        (Source::Const(_), _) => TransferKind::Const,
        (Source::Location(Location::Frame(_)), _) => TransferKind::Reload,
        _ => TransferKind::Move,
    };
    Transfer {
        phase,
        point,
        slot: m.slot,
        from: m.src.clone(),
        to: m.dst,
        kind,
    }
}

// ---------------------------------------------------------------------------
// Вспомогательные функции дампа/проверки
// ---------------------------------------------------------------------------

fn const_text(c: &Const) -> String {
    match &c.value {
        ConstValue::Int(v) => v.to_string(),
        ConstValue::Float(v) => format!("{v:?}"),
        ConstValue::Float32(v) => format!("{v:?}"),
        // Текст строки может содержать переводы строк — печатаем только длину,
        // чтобы дамп оставался построчным ASCII.
        ConstValue::Str(s) => format!("str[{}]", s.len()),
    }
}

fn fmt_transfer(t: &Transfer) -> String {
    format!(
        "{}:{}->{}",
        t.slot
            .map(|s| s.0.to_string())
            .unwrap_or_else(|| "-".into()),
        t.from.describe(),
        t.to.describe()
    )
}

fn spill_offsets(map: &RegAllocMap) -> BTreeMap<i32, u32> {
    map.spill_slots
        .iter()
        .map(|sp| (sp.offset, sp.size))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Span;
    use crate::ir::block::Block;
    use crate::ir::inst::{Inst, Slot, SlotKind};

    fn sp() -> Span {
        Span::new(1, 1)
    }

    fn make_func(ret: Ty, tys: &[Ty], params: &[usize], blocks: Vec<Block>) -> Func {
        let slots = tys
            .iter()
            .enumerate()
            .map(|(index, ty)| Slot {
                id: SlotId(index),
                name: format!("s{index}"),
                ty: *ty,
                kind: if params.contains(&index) {
                    SlotKind::Param
                } else {
                    SlotKind::Local
                },
                span: sp(),
            })
            .collect();
        Func {
            name: "test".to_string(),
            params: params.iter().map(|i| SlotId(*i)).collect(),
            ret,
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

    fn const_op(value: i64) -> Operand {
        Operand::Const(Const::int(value, Ty::I64))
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

    fn konst(dst: usize, value: i64) -> Inst {
        assign(dst, Rvalue::Const(Const::int(value, Ty::I64)))
    }

    fn op(name: &str, args: &[usize]) -> Rvalue {
        Rvalue::Builtin {
            op: name.to_string(),
            args: args.iter().map(|i| s(*i)).collect(),
        }
    }

    fn op_ops(name: &str, args: Vec<Operand>) -> Rvalue {
        Rvalue::Builtin {
            op: name.to_string(),
            args,
        }
    }

    fn copy(src: usize) -> Rvalue {
        Rvalue::Copy(SlotId(src))
    }

    fn call(callee: &str, args: &[usize]) -> Rvalue {
        Rvalue::Call {
            callee: callee.to_string(),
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

    /// Аллокация + проверка инвариантов (`verify`) + базовые инварианты
    /// клоббера на каждом прогоне.
    fn run_opts(func: &Func, options: LivenessOptions) -> (RegAllocMap, Liveness) {
        let live = liveness::analyze(func, options);
        let map = allocate_with_liveness(func, &live);
        map.verify(func, &live)
            .unwrap_or_else(|e| panic!("verify: {e}\n{}", map.dump()));
        assert_clobber_invariant(&map, &live);
        (map, live)
    }

    fn run(func: &Func) -> (RegAllocMap, Liveness) {
        run_opts(func, LivenessOptions::default())
    }

    fn assert_clobber_invariant(map: &RegAllocMap, live: &Liveness) {
        let pools = Pools::new();
        for point in &live.call_points {
            for (slot, interval) in &live.intervals {
                for seg in &interval.segments {
                    if seg.start <= *point && *point < seg.end {
                        match map.location_at(*slot, *point) {
                            Some(Location::Reg(reg)) => assert!(
                                !pools.caller_saved.contains(&reg),
                                "s{} в caller-saved {} в точке клоббера {}",
                                slot.0,
                                reg.name(),
                                point.0
                            ),
                            Some(Location::Frame(_)) => {}
                            None => {
                                panic!("s{} жив после точки {}, но локации нет", slot.0, point.0)
                            }
                        }
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------
    // 1. >15 живых целых: spill/reload, размеры и выравнивание слотов
    // -----------------------------------------------------------------
    #[test]
    fn more_than_fifteen_live_integers_spill_with_aligned_frame_slots() {
        let n = 18usize;
        let acc = n;
        let out = n + 1;
        let mut tys = vec![Ty::I64; n + 2];
        tys[acc] = Ty::I64;
        tys[out] = Ty::I64;
        let mut insts: Vec<Inst> = Vec::new();
        for i in 0..n {
            insts.push(konst(i, i as i64 + 1));
        }
        insts.push(assign(acc, op("i64.add", &[0, 1])));
        for i in 2..n {
            insts.push(assign(acc, op("i64.add", &[acc, i])));
        }
        insts.push(assign(out, copy(acc)));
        let f = make_func(Ty::I64, &tys, &[], vec![block(0, insts, ret(Some(out)))]);
        let (map, _) = run(&f);

        assert!(
            map.spill_slots.len() >= 3,
            "ожидались spill-слоты (>15 живых целых): {}",
            map.dump()
        );
        assert_eq!(map.frame_align, FRAME_ALIGN);
        assert_eq!(map.frame_size % FRAME_ALIGN, 0);
        assert!(map.frame_size >= 16);
        for sp_ in &map.spill_slots {
            assert_eq!(sp_.size, 8, "i64-слот должен быть 8 Б");
            assert_eq!(sp_.align, 16);
            assert_eq!(sp_.offset % 16, 0, "смещение слота кратно 16");
            assert!(sp_.offset <= -8);
            assert!(sp_.offset + sp_.size as i32 <= 0);
            assert!(sp_.offset + map.frame_size as i32 >= 0);
        }
        // Реальные обращения к кадру: чтение вытесненного слота или запись в него.
        let mut frame_accesses = 0usize;
        for plan in map.insts.values() {
            for op in &plan.operands {
                if matches!(op.location, Location::Frame(_)) {
                    frame_accesses += 1;
                }
            }
            if let Some(d) = &plan.dst {
                if matches!(d.location, Location::Frame(_)) {
                    frame_accesses += 1;
                }
            }
        }
        assert!(frame_accesses > 0, "нет ни одного обращения к кадру");
        // Часть значений остаётся в регистрах (аллокатор не спилит всё).
        let reg_pieces = map
            .pieces
            .iter()
            .filter(|p| matches!(p.location, Location::Reg(_)))
            .count();
        assert!(reg_pieces > 0);
    }

    // -----------------------------------------------------------------
    // 2. Вызов внутри цикла: callee-saved для crosses_call, spill для избытка
    // -----------------------------------------------------------------
    fn loop_with_call() -> Func {
        // s0=i, s1=limit, s2=acc, s3=cond, s4=результат вызова, s5=1,
        // s6..s12 — ещё 7 значений, живых через вызов в теле цикла.
        let n = 13usize;
        let tys = vec![Ty::I64; n];
        let mut pre = vec![konst(0, 0), konst(1, 10), konst(2, 0), konst(5, 1)];
        for k in 6..n {
            pre.push(konst(k, k as i64));
        }
        let bb0 = block(0, pre, jump(1));
        let bb1 = block(1, vec![assign(3, op("i64.lt", &[0, 1]))], branch(3, 2, 3));
        let mut body = vec![assign(4, call("g", &[0]))];
        body.push(assign(2, op("i64.add", &[2, 4])));
        for k in 6..n {
            body.push(assign(2, op("i64.add", &[2, k])));
        }
        body.push(assign(0, op("i64.add", &[0, 5])));
        let bb2 = block(2, body, jump(1));
        let bb3 = block(3, Vec::new(), ret(Some(2)));
        make_func(Ty::I64, &tys, &[], vec![bb0, bb1, bb2, bb3])
    }

    #[test]
    fn call_in_loop_uses_callee_saved_and_spills_excess() {
        let f = loop_with_call();
        let (map, live) = run(&f);
        assert_eq!(live.call_points.len(), 1);
        let call_point = *live.call_points.iter().next().unwrap();
        assert!(
            map.spill_slots.len() >= 4,
            "избыток crosses_call-интервалов должен уйти в кадр: {}",
            map.dump()
        );
        // Все 5 callee-saved GPR задействованы (порядок профиля цели).
        let profile = target::active().registers.callee_saved;
        assert_eq!(map.callee_saved.len(), profile.len());
        for (used, expected) in map.callee_saved.iter().zip(profile.iter()) {
            assert_eq!(used, expected);
        }
        // Значения, живые через вызов: s0 (i), s1 (limit), s2 (acc), s5, s6..s12.
        for slot in [0usize, 1, 2, 5, 6, 7, 8, 9, 10, 11, 12] {
            let loc = map
                .location_at(SlotId(slot), call_point)
                .unwrap_or_else(|| panic!("s{slot} без локации в точке вызова"));
            match loc {
                Location::Reg(RegId::Gpr(reg)) => assert!(
                    profile.contains(&reg) || map.callee_saved.contains(&reg),
                    "s{slot} в caller-saved {} на точке вызова",
                    reg.name()
                ),
                Location::Reg(RegId::Xmm(name)) => panic!("s{slot} в XMM {name} через вызов"),
                Location::Frame(_) => {}
            }
        }
        // Аргумент вызова (s0) читается из фиксированного rdi, домашняя
        // локация иная → явная pre-пересылка.
        let plan = map.plan(call_point).unwrap();
        let rdi = Location::Reg(abi_gpr(abi::ARG_REGS[0]));
        assert_eq!(plan.operand(SlotId(0)), Some(rdi));
        assert!(
            plan.pre
                .iter()
                .any(|t| t.to == rdi && t.slot == Some(SlotId(0)))
        );
    }

    // -----------------------------------------------------------------
    // 3. 16+ живых vec8f: спилы без потерь, XMM-клобберы учтены
    // -----------------------------------------------------------------
    #[test]
    fn sixteen_live_vec8f_spill_across_call() {
        let n = 18usize;
        let mut tys = vec![Ty::Vec8f; n];
        tys.push(Ty::I64); // s18 — аргумент и результат вызова
        tys.push(Ty::I64); // s19 — константа-аргумент
        tys.push(Ty::Vec8f); // s20 — аккумулятор
        tys.push(Ty::F32); // s21 — результат редукции
        let mut insts: Vec<Inst> = vec![konst(19, 3)];
        for i in 0..n {
            insts.push(assign(
                i,
                op_ops("vec.splat", vec![Operand::Const(Const::float32(1.0))]),
            ));
        }
        insts.push(assign(18, call("g", &[19])));
        insts.push(assign(20, op("vec.add", &[0, 1])));
        for i in 2..n {
            insts.push(assign(20, op("vec.add", &[20, i])));
        }
        insts.push(assign(21, op("avx.reduce_add_ps", &[20])));
        let f = make_func(Ty::I64, &tys, &[], vec![block(0, insts, ret(Some(18)))]);
        let (map, live) = run(&f);

        assert_eq!(live.call_points.len(), 1);
        // Все 18 векторов живы через вызов → каждый в слот кадра.
        let spilled: BTreeSet<SlotId> = map.spill_slots.iter().map(|sp| sp.slot).collect();
        for i in 0..n {
            assert!(
                spilled.contains(&SlotId(i)),
                "vec8f s{i} не спилит через вызов\r\n{}",
                map.dump()
            );
        }
        for sp_ in &map.spill_slots {
            if sp_.slot.0 < n {
                assert_eq!(sp_.size, 32, "vec8f-слот — 32 Б");
            }
            assert_eq!(sp_.align, 16);
            assert_eq!(sp_.offset % 16, 0);
        }
        assert_eq!(map.frame_size % 16, 0);
        assert!(map.frame_size >= 32 * n as u32);
        // В точке вызова ни один вектор не в регистре.
        let call_point = *live.call_points.iter().next().unwrap();
        for i in 0..n {
            let loc = map.location_at(SlotId(i), call_point).unwrap();
            assert!(
                matches!(loc, Location::Frame(_)),
                "vec8f s{i} в {loc:?} на точке вызова"
            );
        }
    }

    #[test]
    fn sixteen_live_vec8f_fit_xmm_pool_and_spill_excess() {
        let n = 16usize;
        let acc = n;
        let red = n + 1;
        let mut tys = vec![Ty::Vec8f; n + 1];
        tys.push(Ty::F32);
        let mut insts: Vec<Inst> = Vec::new();
        for i in 0..n {
            insts.push(assign(
                i,
                op_ops("vec.splat", vec![Operand::Const(Const::float32(1.0))]),
            ));
        }
        insts.push(assign(acc, op("vec.add", &[0, 1])));
        for i in 2..n {
            insts.push(assign(acc, op("vec.add", &[acc, i])));
        }
        insts.push(assign(red, op("avx.reduce_add_ps", &[acc])));
        let f = make_func(Ty::Void, &tys, &[], vec![block(0, insts, ret(None))]);
        let (map, _) = run(&f);

        let registers = target::active().registers;
        let mut used: BTreeSet<&'static str> = BTreeSet::new();
        for piece in &map.pieces {
            if let Location::Reg(RegId::Xmm(name)) = piece.location {
                assert!(
                    !registers.vec_scratch.contains(&name),
                    "скретч {name} выдан слоту s{}",
                    piece.slot.0
                );
                if piece.slot.0 < n {
                    used.insert(name);
                }
            }
        }
        assert_eq!(
            used.len(),
            registers.allocatable_vec(),
            "весь аллоцируемый XMM-пул должен быть занят: {}",
            map.dump()
        );
        assert!(
            map.spill_slots.len() >= 2,
            "16+ живых vec8f обязаны дать spill: {}",
            map.dump()
        );
        for sp_ in &map.spill_slots {
            if sp_.slot.0 < n {
                assert_eq!(sp_.size, 32);
            }
        }
        assert_eq!(map.frame_size % 16, 0);
    }

    // -----------------------------------------------------------------
    // 4. Интервал с дырой (не-SSA переопределение) и переносы при смене места
    // -----------------------------------------------------------------
    #[test]
    fn hole_interval_redefinition_creates_separate_units_and_reload() {
        // s0 переопределяется; между двумя кусками — дыра. Второй кусок живёт
        // под давлением 18 значений и вытесняется в кадр; вызов в конце
        // требует явной pre-пересылки Reload из кадра в rdi.
        let n = 18usize;
        let mut tys = vec![Ty::I64];
        tys.push(Ty::I64); // s1 — первое использование
        tys.extend(std::iter::repeat(Ty::I64).take(n)); // s2..s19 — константы
        tys.push(Ty::I64); // s20 — аккумулятор
        tys.push(Ty::I64); // s21 — результат вызова
        let mut insts: Vec<Inst> = vec![konst(0, 1), assign(1, copy(0))];
        for i in 0..n {
            insts.push(konst(2 + i, i as i64 + 2));
        }
        insts.push(konst(0, 2)); // переопределение s0 (новый кусок)
        insts.push(assign(20, op("i64.add", &[0, 2])));
        for i in 1..n {
            insts.push(assign(20, op("i64.add", &[20, 2 + i])));
        }
        insts.push(assign(21, call("g", &[0])));
        let f = make_func(Ty::I64, &tys, &[], vec![block(0, insts, ret(Some(21)))]);
        let (map, live) = run(&f);

        let s0_pieces: Vec<Piece> = map
            .pieces
            .iter()
            .copied()
            .filter(|p| p.slot == SlotId(0))
            .collect();
        assert_eq!(s0_pieces.len(), 2, "{}", map.dump());
        assert_eq!(
            s0_pieces[0].segment.end.0 + 2 < s0_pieces[1].segment.start.0,
            true
        );
        assert!(matches!(s0_pieces[0].location, Location::Reg(_)));

        // Второй кусок вытеснен в кадр (давление 18 живых целых).
        let piece2 = s0_pieces[1].location;
        assert!(
            matches!(piece2, Location::Frame(_)),
            "второй кусок s0 ожидался в кадре: {}",
            map.dump()
        );
        let first_def = s0_pieces[1].segment.start;
        let plan = map.plan(first_def).unwrap();
        assert_eq!(plan.dst.unwrap().slot, SlotId(0));
        assert_eq!(plan.dst.unwrap().location, piece2);

        // Использование второго куска читается из кадра.
        let use_point = ProgramPoint(first_def.0 + 2);
        let plan_use = map.plan(use_point).unwrap();
        assert_eq!(plan_use.operand(SlotId(0)), Some(piece2));

        // Явный Reload из кадра в фиксированный rdi на вызове.
        let call_point = *live.call_points.iter().next().unwrap();
        let plan_call = map.plan(call_point).unwrap();
        let rdi = Location::Reg(abi_gpr(abi::ARG_REGS[0]));
        assert_eq!(plan_call.operand(SlotId(0)), Some(rdi));
        let reload = plan_call
            .pre
            .iter()
            .find(|t| t.slot == Some(SlotId(0)))
            .expect("нет pre-пересылки для s0");
        assert_eq!(reload.kind, TransferKind::Reload);
        assert_eq!(reload.from, Source::Location(piece2));
        assert_eq!(reload.to, rdi);
    }

    #[test]
    fn hole_without_definition_keeps_same_location() {
        // Ромб if/else: s1 жив в обеих ветвях, между ними — дыра; значение
        // одно и то же (переносится по CFG), локация обязана совпадать.
        let tys = vec![Ty::I64, Ty::I64, Ty::I64, Ty::I64];
        let f = make_func(
            Ty::I64,
            &tys,
            &[0],
            vec![
                block(0, vec![konst(1, 9)], branch(0, 1, 2)),
                block(1, vec![assign(2, copy(1))], jump(3)),
                block(2, vec![assign(2, copy(1))], jump(3)),
                block(3, vec![assign(3, copy(2))], ret(Some(3))),
            ],
        );
        let (map, live) = run(&f);
        let s1: Vec<Piece> = map
            .pieces
            .iter()
            .copied()
            .filter(|p| p.slot == SlotId(1))
            .collect();
        assert_eq!(s1.len(), 2, "у s1 ожидались два сегмента с дырой");
        assert_eq!(s1[0].location, s1[1].location);
        assert!(live.interval(SlotId(1)).unwrap().segments.len() == 2);
    }

    // -----------------------------------------------------------------
    // 5. Переопределение слота (не-SSA) и точное чтение/запись
    // -----------------------------------------------------------------
    #[test]
    fn slot_redefinition_reflects_read_and_write_locations() {
        let tys = vec![Ty::I64, Ty::I64, Ty::I64, Ty::I64];
        // s0 определён, прочитан, затем мёртв (дыра) и переопределён.
        let f = make_func(
            Ty::I64,
            &tys,
            &[],
            vec![block(
                0,
                vec![
                    konst(0, 1),        // p0: s0 = 1
                    assign(1, copy(0)), // p2: чтение s0
                    assign(1, copy(1)), // p4: s0 мёртв (дыра)
                    konst(0, 2),        // p6: переопределение s0
                    assign(2, copy(0)), // p8: чтение нового s0
                    assign(3, copy(2)), // p10
                ],
                ret(Some(3)),
            )],
        );
        let (map, _) = run(&f);
        let pieces: Vec<Piece> = map
            .pieces
            .iter()
            .copied()
            .filter(|p| p.slot == SlotId(0))
            .collect();
        assert_eq!(pieces.len(), 2, "{}", map.dump());
        let read1 = map
            .plan(ProgramPoint(2))
            .unwrap()
            .operand(SlotId(0))
            .unwrap();
        let read2 = map
            .plan(ProgramPoint(8))
            .unwrap()
            .operand(SlotId(0))
            .unwrap();
        assert_eq!(read1, pieces[0].location);
        assert_eq!(read2, pieces[1].location);
        let def2 = map.plan(ProgramPoint(6)).unwrap();
        assert_eq!(def2.dst.unwrap().slot, SlotId(0));
        assert_eq!(def2.dst.unwrap().location, pieces[1].location);

        // Чтение-запись одного слота в одной инструкции: локации чтения и
        // записи совпадают (один непрерывный сегмент).
        let f2 = make_func(
            Ty::I64,
            &tys,
            &[],
            vec![block(
                0,
                vec![
                    konst(0, 1),
                    assign(1, copy(0)),
                    assign(0, op("i64.add", &[0, 1])),
                    assign(2, copy(0)),
                ],
                ret(Some(2)),
            )],
        );
        let (map2, _) = run(&f2);
        let rmw = map2.plan(ProgramPoint(4)).unwrap();
        assert_eq!(rmw.operand(SlotId(0)), Some(rmw.dst.unwrap().location));
        // Сегмент слота непрерывен (чтение-запись в одной точке) — один кусок.
        let s0: Vec<Piece> = map2
            .pieces
            .iter()
            .copied()
            .filter(|p| p.slot == SlotId(0))
            .collect();
        assert_eq!(s0.len(), 1, "{}", map2.dump());
    }

    // -----------------------------------------------------------------
    // 6. Живые rax/rdx вокруг idiv
    // -----------------------------------------------------------------
    #[test]
    fn live_values_across_idiv_avoid_rax_rdx() {
        let tys = vec![Ty::I64; 7];
        // params: s0=a, s1=b, s2=c; s0 и s1 используются после деления.
        let f = make_func(
            Ty::I64,
            &tys,
            &[0, 1, 2],
            vec![block(
                0,
                vec![
                    assign(3, op("i64.div", &[0, 1])), // p0
                    assign(4, op("i64.add", &[2, 3])), // p2
                    assign(5, op("i64.add", &[0, 1])), // p4
                    assign(6, op("i64.add", &[4, 5])), // p6
                ],
                ret(Some(6)),
            )],
        );
        let (map, _) = run(&f);
        let low = abi_gpr(abi::DIV_LOW);
        let high = abi_gpr(abi::DIV_HIGH);
        let div_plan = map.plan(ProgramPoint(0)).unwrap();
        assert_eq!(div_plan.operand(SlotId(0)), Some(Location::Reg(low)));
        assert_eq!(div_plan.operand(SlotId(1)), Some(Location::Reg(high)));
        // Результат рождается в rax и (при совпадении) остаётся в нём.
        assert_eq!(div_plan.dst.unwrap().location, Location::Reg(low));
        assert!(div_plan.post.is_empty());
        // Домашние локации значений, живых через деление, — не rax/rdx.
        for slot in [0usize, 1, 2] {
            match map.location_at(SlotId(slot), ProgramPoint(0)).unwrap() {
                Location::Reg(reg) => assert!(
                    reg != low && reg != high,
                    "s{slot} жив через idiv, но в {}",
                    reg.name()
                ),
                Location::Frame(_) => {}
            }
        }
        // Явные pre-пересылки в rax и rdx для операндов деления.
        let targets: Vec<Location> = div_plan.pre.iter().map(|t| t.to).collect();
        assert!(targets.contains(&Location::Reg(low)), "{:?}", div_plan.pre);
        assert!(targets.contains(&Location::Reg(high)), "{:?}", div_plan.pre);
        // Старшая половина в rdx не занята чужим живым значением.
        for slot in [0usize, 1, 2] {
            if let Some(Location::Reg(reg)) = map.location_at(SlotId(slot), ProgramPoint(0)) {
                assert_ne!(reg, high);
            }
        }
    }

    // -----------------------------------------------------------------
    // 7. Переменный сдвиг: счётчик в cl, живое в rcx не теряется
    // -----------------------------------------------------------------
    #[test]
    fn variable_shift_uses_cl_and_keeps_live_values_intact() {
        let tys = vec![Ty::I64; 8];
        let f = make_func(
            Ty::I64,
            &tys,
            &[0, 1, 2],
            vec![block(
                0,
                vec![
                    assign(3, op("i64.shl", &[0, 1])),   // p0
                    assign(4, op("i64.add", &[3, 2])),   // p2
                    assign(5, op("i64.add", &[2, 0])),   // p4
                    assign(6, call("f", &[0, 1, 2, 3])), // p6: 4 аргумента
                    assign(7, op("i64.add", &[5, 6])),   // p8
                ],
                ret(Some(7)),
            )],
        );
        let (map, _) = run(&f);
        let cl = abi_gpr_by8(abi::SHIFT_COUNT);
        let shift = map.plan(ProgramPoint(0)).unwrap();
        assert_eq!(shift.operand(SlotId(1)), Some(Location::Reg(cl)));
        assert!(
            shift
                .pre
                .iter()
                .any(|t| t.to == Location::Reg(cl) && t.slot == Some(SlotId(1))),
            "счётчик сдвига должен попасть в cl пересылкой: {:?}",
            shift.pre
        );
        // Живые через сдвиг значения (s0 — значение, s1 — счётчик, s2) не в rcx.
        for slot in [0usize, 1, 2] {
            if let Some(loc) = map.location_at(SlotId(slot), ProgramPoint(0)) {
                if let Location::Reg(reg) = loc {
                    assert_ne!(reg, cl, "s{slot} в rcx во время сдвига");
                }
            }
        }
        // Скретч-регистры пула не выданы ни одному слоту.
        let pools = Pools::new();
        for piece in &map.pieces {
            if let Location::Reg(reg) = piece.location {
                assert!(
                    !pools.is_scratch(reg),
                    "слоту s{} выдан скретч {}",
                    piece.slot.0,
                    reg.name()
                );
            }
        }
        // Вызов с 4 целыми аргументами: rdi, rsi, rdx, rcx.
        let call_plan = map.plan(ProgramPoint(6)).unwrap();
        for (index, slot) in [0usize, 1, 2, 3].iter().enumerate() {
            let reg = abi_gpr(abi::ARG_REGS[index]);
            assert_eq!(
                call_plan.operand(SlotId(*slot)),
                Some(Location::Reg(reg)),
                "аргумент {} должен быть в {}",
                index,
                reg.name()
            );
        }
        assert!(
            call_plan
                .pre
                .iter()
                .any(|t| t.to == Location::Reg(abi_gpr(abi::ARG_REGS[3]))),
            "4-й аргумент (rcx) должен ставиться пересылкой: {:?}",
            call_plan.pre
        );
    }

    // -----------------------------------------------------------------
    // 8. Коалесцирование Copy
    // -----------------------------------------------------------------
    #[test]
    fn copy_is_coalesced_when_intervals_do_not_overlap() {
        let tys = vec![Ty::I64, Ty::I64, Ty::I64];
        let f = make_func(
            Ty::I64,
            &tys,
            &[],
            vec![block(
                0,
                vec![
                    konst(0, 5),
                    assign(1, copy(0)),
                    assign(2, op_ops("i64.add", vec![s(1), const_op(1)])),
                ],
                ret(Some(2)),
            )],
        );
        let (map, _) = run(&f);
        let plan = map.plan(ProgramPoint(2)).unwrap();
        let dst = plan.dst.unwrap();
        let src_loc = plan.operand(SlotId(0)).unwrap();
        assert!(matches!(dst.location, Location::Reg(_)));
        assert_eq!(
            dst.location,
            src_loc,
            "копия должна коалесцироваться: {}",
            map.dump()
        );
        assert!(plan.pre.is_empty() && plan.post.is_empty());

        // Если источник жив после копии — интервалы пересекаются, регистры разные.
        let f2 = make_func(
            Ty::I64,
            &tys,
            &[],
            vec![block(
                0,
                vec![
                    konst(0, 5),
                    assign(1, copy(0)),
                    assign(2, op("i64.add", &[1, 0])),
                ],
                ret(Some(2)),
            )],
        );
        let (map2, _) = run(&f2);
        let plan2 = map2.plan(ProgramPoint(2)).unwrap();
        assert_ne!(
            plan2.dst.unwrap().location,
            plan2.operand(SlotId(0)).unwrap(),
            "пересекающиеся интервалы не коалесцируются"
        );
    }

    // -----------------------------------------------------------------
    // 9. Детерминизм
    // -----------------------------------------------------------------
    #[test]
    fn allocation_is_byte_deterministic() {
        let f = loop_with_call();
        let (map1, live1) = run(&f);
        let (map2, live2) = run(&f);
        let dump1 = map1.dump();
        let dump2 = map2.dump();
        assert_eq!(dump1, dump2, "два прогона дали разные дампы");
        assert_eq!(live1, live2, "liveness детерминирован");
        assert_eq!(dump1, dump(&map1));
        assert!(!dump1.is_empty());
        assert!(dump1.contains("regalloc fn=test"));
        // Дамп — построчный ASCII с планами, отсортированными по точке (BTreeMap).
        let mut last_point: Option<u32> = None;
        for line in dump1.lines() {
            assert!(line.is_ascii(), "не-ASCII в дампе: {line}");
            if let Some(rest) = line.strip_prefix("p=") {
                let value: u32 = rest
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse()
                    .expect("номер точки в дампе");
                if let Some(prev) = last_point {
                    assert!(value > prev, "планы не отсортированы по точке");
                }
                last_point = Some(value);
            }
        }
    }

    // -----------------------------------------------------------------
    // Параллельные пересылки: циклы через скретч, константы в аргументах
    // -----------------------------------------------------------------
    #[test]
    fn parallel_moves_resolve_cycles_with_scratch() {
        let pools = Pools::new();
        let scratch = pools.gpr_scratch.clone();
        assert_eq!(scratch.len(), 2);
        let rdi = abi_gpr(abi::ARG_REGS[0]);
        let rsi = abi_gpr(abi::ARG_REGS[1]);
        let point = ProgramPoint(0);
        // Обмен rdi <-> rsi: нужен скретч.
        let moves = vec![
            RawMove {
                dst: Location::Reg(rdi),
                src: Source::Location(Location::Reg(rsi)),
                slot: None,
            },
            RawMove {
                dst: Location::Reg(rsi),
                src: Source::Location(Location::Reg(rdi)),
                slot: None,
            },
        ];
        let out = resolve_parallel(&moves, &scratch, Phase::Before, point);
        assert_eq!(out.len(), 3, "{out:?}");
        // Цикл разорван через скретч класса.
        assert!(
            out.iter()
                .any(|t| matches!(t.to, Location::Reg(reg) if scratch.contains(&reg))),
            "цикл должен разрешаться через скретч: {out:?}"
        );
        let init: BTreeMap<RegId, i64> = [(rdi, 1), (rsi, 2), (scratch[0], 90), (scratch[1], 91)]
            .into_iter()
            .collect();
        let state = apply_transfers(&init, &out);
        assert_eq!(state[&rdi], 2, "rdi должен получить старое rsi");
        assert_eq!(state[&rsi], 1, "rsi должен получить старое rdi");
        // Скретч-резерв не хранит живых значений, его старое значение не важно.

        // Цепочка rsi <- rdi, rdi <- rax: rsi должен быть записан первым.
        let rax = abi_gpr(abi::INT_RETURN);
        let chain = vec![
            RawMove {
                dst: Location::Reg(rdi),
                src: Source::Location(Location::Reg(rax)),
                slot: None,
            },
            RawMove {
                dst: Location::Reg(rsi),
                src: Source::Location(Location::Reg(rdi)),
                slot: None,
            },
        ];
        let out = resolve_parallel(&chain, &scratch, Phase::Before, point);
        assert_eq!(out.len(), 2, "{out:?}");
        // rsi читает старое rdi, поэтому rsi<-rdi обязан идти до rdi<-rax.
        assert_eq!(out[0].to, Location::Reg(rsi));
        assert_eq!(out[0].from, Source::Location(Location::Reg(rdi)));
        assert_eq!(out[1].to, Location::Reg(rdi));
        assert_eq!(out[1].from, Source::Location(Location::Reg(rax)));
        let init: BTreeMap<RegId, i64> = [(rdi, 10), (rsi, 20), (rax, 30)].into_iter().collect();
        let state = apply_transfers(&init, &out);
        assert_eq!(state[&rdi], 30);
        assert_eq!(state[&rsi], 10);
    }

    /// Семантическая проверка последовательности пересылок регистр-регистр:
    /// применяет их по порядку к начальным значениям.
    fn apply_transfers(
        init: &BTreeMap<RegId, i64>,
        transfers: &[Transfer],
    ) -> BTreeMap<RegId, i64> {
        let mut state = init.clone();
        for t in transfers {
            let Location::Reg(dst) = t.to else {
                panic!("ожидался регистр-назначение: {t:?}");
            };
            let Source::Location(Location::Reg(src)) = &t.from else {
                panic!("ожидался регистр-источник: {t:?}");
            };
            let value = *state
                .get(src)
                .unwrap_or_else(|| panic!("нет значения в {}", src.name()));
            state.insert(dst, value);
        }
        state
    }

    #[test]
    fn call_constant_argument_is_materialized_into_arg_register() {
        let tys = vec![Ty::I64; 3];
        let f = make_func(
            Ty::I64,
            &tys,
            &[1],
            vec![block(
                0,
                vec![assign(
                    2,
                    Rvalue::Call {
                        callee: "f".to_string(),
                        args: vec![const_op(7), s(1)],
                    },
                )],
                ret(Some(2)),
            )],
        );
        let (map, _) = run(&f);
        let plan = map.plan(ProgramPoint(0)).unwrap();
        let rdi = Location::Reg(abi_gpr(abi::ARG_REGS[0]));
        let rsi = Location::Reg(abi_gpr(abi::ARG_REGS[1]));
        assert_eq!(plan.operand(SlotId(1)), Some(rsi));
        let mat = plan
            .pre
            .iter()
            .find(|t| t.kind == TransferKind::Const)
            .expect("константа должна материализоваться в аргумент");
        assert_eq!(mat.to, rdi);
        assert_eq!(
            mat.from,
            Source::Const(Const::int(7, Ty::I64)),
            "константа без изменений"
        );
        // Параметр s1 уже в rsi (коалесцирован) — пересылки для него нет.
        assert!(
            !plan.pre.iter().any(|t| t.slot == Some(SlotId(1))),
            "pre={:?}\n{}",
            plan.pre,
            map.dump()
        );
        // Результат приходит в rax и пересылается в домашнюю локацию.
        assert_eq!(
            plan.dst.unwrap().location,
            Location::Reg(abi_gpr(abi::INT_RETURN))
        );
    }

    #[test]
    fn syscall_fixed_registers_and_clobber_invariant() {
        let tys = vec![Ty::I64, Ty::Ptr, Ty::I64, Ty::I64, Ty::I64];
        // s0=fd, s1=buf, s2=len; s3=результат sys.write; s4=сумма с s0.
        let f = make_func(
            Ty::I64,
            &tys,
            &[0, 1, 2],
            vec![block(
                0,
                vec![
                    assign(3, op("sys.write", &[0, 1, 2])),
                    assign(4, op("i64.add", &[3, 0])),
                ],
                ret(Some(4)),
            )],
        );
        let (map, live) = run(&f);
        let plan = map.plan(ProgramPoint(0)).unwrap();
        for (index, slot) in [0usize, 1, 2].iter().enumerate() {
            let reg = abi_gpr(abi::SYSCALL_ARG_REGS[index]);
            assert_eq!(plan.operand(SlotId(*slot)), Some(Location::Reg(reg)));
        }
        assert_eq!(
            plan.dst.unwrap().location,
            Location::Reg(abi_gpr(abi::SYSCALL_RETURN))
        );
        // s0 жив через syscall (используется после) → не caller-saved.
        let loc = map.location_at(SlotId(0), ProgramPoint(0)).unwrap();
        match loc {
            Location::Reg(RegId::Gpr(reg)) => {
                assert!(
                    map.callee_saved.contains(&reg),
                    "s0 в caller-saved {}",
                    reg.name()
                )
            }
            Location::Frame(_) => {}
            other => panic!("неожидаемая локация s0: {other:?}"),
        }
        assert!(!map.callee_saved.is_empty());
        assert!(live.call_points.contains(&ProgramPoint(0)));
        // Явная pre-пересылка s0 в rdi.
        let rdi = Location::Reg(abi_gpr(abi::SYSCALL_ARG_REGS[0]));
        assert!(
            plan.pre
                .iter()
                .any(|t| t.to == rdi && t.slot == Some(SlotId(0)))
        );
    }

    #[test]
    fn entry_parameter_in_callee_saved_gets_entry_transfer() {
        let tys = vec![Ty::I64, Ty::I64, Ty::I64];
        let f = make_func(
            Ty::I64,
            &tys,
            &[0],
            vec![block(
                0,
                vec![
                    assign(1, call("g", &[0])),
                    assign(2, op("i64.add", &[1, 0])),
                ],
                ret(Some(2)),
            )],
        );
        let (map, _) = run(&f);
        let rdi = abi_gpr(abi::ARG_REGS[0]);
        let home = map.location_at(SlotId(0), ProgramPoint(0)).unwrap();
        let Location::Reg(RegId::Gpr(home_reg)) = home else {
            panic!("s0 ожидался в callee-saved регистре, а не {home:?}");
        };
        assert_ne!(RegId::Gpr(home_reg), rdi);
        assert!(map.callee_saved.contains(&home_reg));
        assert_eq!(map.entry.len(), 1, "{:?}", map.entry);
        let t = &map.entry[0];
        assert_eq!(t.slot, Some(SlotId(0)));
        assert_eq!(t.from, Source::Location(Location::Reg(rdi)));
        assert_eq!(t.to, Location::Reg(RegId::Gpr(home_reg)));
        assert_eq!(t.phase, Phase::Before);
        assert_eq!(t.kind, TransferKind::Move);
    }

    #[test]
    fn spawn_uses_fixed_stack_top_register() {
        let tys = vec![Ty::Ptr, Ty::Ptr, Ty::I64];
        let f = make_func(
            Ty::I64,
            &tys,
            &[0, 1],
            vec![block(
                0,
                vec![assign(
                    2,
                    Rvalue::Spawn {
                        worker: "w".to_string(),
                        stack_top: s(0),
                        arg: s(1),
                    },
                )],
                ret(Some(2)),
            )],
        );
        let (map, _) = run(&f);
        let plan = map.plan(ProgramPoint(0)).unwrap();
        let stack_reg = Location::Reg(abi_gpr(abi::SPAWN_REGS[1]));
        assert_eq!(plan.operand(SlotId(0)), Some(stack_reg));
        assert_eq!(
            plan.dst.unwrap().location,
            Location::Reg(abi_gpr(abi::INT_RETURN))
        );
        assert!(plan.operand(SlotId(1)).is_some());
        // s0 умирает на этой точке и уже в rsi (коалесцировано подсказкой) —
        // пересылка не нужна.
        assert_eq!(
            map.location_at(SlotId(0), ProgramPoint(0)),
            Some(stack_reg),
            "{}",
            map.dump()
        );
        assert!(!plan.pre.iter().any(|t| t.slot == Some(SlotId(0))));
    }

    #[test]
    fn return_value_is_placed_in_return_register() {
        // Целочисленный возврат — rax.
        let tys = vec![Ty::I64];
        let f = make_func(
            Ty::I64,
            &tys,
            &[],
            vec![block(0, vec![konst(0, 5)], ret(Some(0)))],
        );
        let (map, _) = run(&f);
        let term = map.plan(ProgramPoint(2)).unwrap();
        assert!(term.is_term);
        assert_eq!(
            term.operand(SlotId(0)),
            Some(Location::Reg(abi_gpr(abi::INT_RETURN)))
        );
        assert!(term.pre.is_empty(), "значение уже в rax: {:?}", term.pre);

        // Вещественный возврат — xmm0.
        let tys = vec![Ty::F64];
        let f2 = make_func(
            Ty::F64,
            &tys,
            &[],
            vec![block(
                0,
                vec![assign(0, Rvalue::Const(Const::float(1.5)))],
                ret(Some(0)),
            )],
        );
        let (map2, _) = run(&f2);
        let term2 = map2.plan(ProgramPoint(2)).unwrap();
        assert_eq!(
            term2.operand(SlotId(0)),
            Some(Location::Reg(abi_xmm(abi::VEC_RETURN)))
        );
        // Входной параметр-f64 получает xmm0 при входе и не копируется.
        let f3 = make_func(
            Ty::F64,
            &tys,
            &[0],
            vec![block(0, Vec::new(), ret(Some(0)))],
        );
        let (map3, _) = run(&f3);
        assert!(map3.entry.is_empty(), "{:?}", map3.entry);
        assert_eq!(
            map3.plan(ProgramPoint(0)).unwrap().operand(SlotId(0)),
            Some(Location::Reg(abi_xmm(abi::XMM_REGS[0])))
        );
    }

    #[test]
    fn bounds_check_guard_is_clobber_point_for_allocator() {
        let tys = vec![Ty::I64, Ty::I64, Ty::I64];
        // s0=ptr(param), s1 — значение, живое через load.i64 (guard).
        let f = make_func(
            Ty::I64,
            &tys,
            &[0],
            vec![block(
                0,
                vec![
                    konst(1, 5),
                    assign(2, op("load.i64", &[0, 1])),
                    assign(1, op("i64.add", &[1, 2])),
                ],
                ret(Some(1)),
            )],
        );
        let (plain, _) = run_opts(&f, LivenessOptions::default());
        assert!(plain.call_points.is_empty());
        let (checked, live) = run_opts(&f, LivenessOptions { bounds_check: true });
        assert!(live.call_points.contains(&ProgramPoint(2)));
        // s1 жив через guard → не caller-saved.
        match checked.location_at(SlotId(1), ProgramPoint(2)).unwrap() {
            Location::Reg(RegId::Gpr(reg)) => {
                assert!(checked.callee_saved.contains(&reg));
            }
            Location::Frame(_) => {}
            other => panic!("s1: {other:?}"),
        }
    }

    #[test]
    fn report_mentions_frame_and_spills_for_dump() {
        // Дамп содержит кадр, callee-saved, слоты и планы инструкций.
        let f = loop_with_call();
        let (map, _) = run(&f);
        let text = map.dump();
        assert!(text.contains("regalloc fn=test"));
        assert!(text.contains("callee_saved=[rbx"));
        assert!(text.contains("spills=["));
        assert!(text.contains("piece s"));
        assert!(text.contains("pre=["));
        // Каждый план имеет ровно одну строку на инструкцию/терминатор.
        let points: BTreeSet<u32> = map.insts.keys().map(|p| p.0).collect();
        let lines = text.lines().filter(|l| l.starts_with("p=")).count();
        assert_eq!(lines, points.len());
    }
}
