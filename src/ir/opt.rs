//! IR-проходы оптимизаций (этап 58, E58-03).
//!
//! Переносит AST-оптимизации кодогена в архитектурно-нейтральные проходы по
//! типизированному IR. Проходы детерминированы (векторы и
//! `BTreeMap`/`BTreeSet`), не вводят новых операций языка и не меняют
//! семантику порядка вычислений:
//!
//! * [`canonicalize_commutative`] — аналог `vec_swap`: у коммутативной
//!   векторной операции `dst = op(a, dst)` операнды меняются местами, чтобы
//!   приёмник читался первым;
//! * [`fuse_mul_add`] — аналог `mul_scale`: `t = i64.mul(x, K); d = i64.add(t, C)`
//!   (`K ∈ {3,5,9}`, `C` влезает в imm32) сворачивается в `MulAddConst`;
//! * [`coalesce_left_spine`] — аналог `left_spine_only`: цепочка
//!   `t = op(v, a); v = op2(t, b)` переписывается в последовательные
//!   in-place присваивания `v = op(v, a); v = op2(v, b)`;
//! * [`select_diamonds`] — аналог `cmov_rombus`: ромб `if/else` из двух
//!   чистых целочисленных ветвей с общим приёмником превращается в
//!   `Rvalue::Select` (безветвевой выбор);
//! * [`hoist_loop_invariants`] — аналог `zero_add_arms`: цикло-инвариантные
//!   чистые нетрапящие инструкции (включая нулевой broadcast) поднимаются в
//!   preheader цикла.
//! * [`fold_constants`] — локальная (в пределах базового блока) свёртка
//!   целочисленных `i64`-операций с константными операндами через эталонный
//!   `interp::eval`; свёртка только при `Ok` (trap-операции остаются как есть).
//! * [`algebraic_simplify`] — безсостоятельные алгебраические тождества `i64`
//!   (`x + 0`, `x - 0`, `x * 1`, `x | 0`, `x ^ 0`, `x & -1`, `x << 0`,
//!   `x >> 0`, `x / 1` → `Copy(x)`, `x % 1` → `Const 0`); операнды в IR уже
//!   вычислены, поэтому замена не убирает вычисление аргумента.
//! * [`copy_propagation`] — локальное (в пределах базового блока)
//!   распространение копий: чтения слота из `dst = Copy(src)` заменяются на
//!   канонический корень цепочки копий; таблица `rep` сбрасывается на входе
//!   каждого блока и инвалидируется при любой записи в слот.
//! * [`dead_code_elimination`] — итеративное до неподвижной точки удаление
//!   мёртвых чистых присваиваний (`dst` нигде не читается в функции, значение
//!   побочно-свободно и не трапает); `Eval`, `Call`, `Spawn`, `load.*`,
//!   `div`/`rem` и операции с побочными эффектами никогда не удаляются.
//!
//! Предикат `int_pure` из кодогена живёт здесь как [`rvalue_is_pure_int`]
//! (используется `select_diamonds`).

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::Ty;
use crate::interp;
use crate::ir::block::{Block, BlockId, Term, predecessors, reachable};
use crate::ir::inst::{Const, ConstValue, Inst, InstKind, Operand, Rvalue, Slot, SlotId, SlotKind};
use crate::ir::{Func, Module};

/// Счётчики срабатываний проходов (для тестов и диагностики).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// `canonicalize_commutative` (аналог `vec_swap`).
    pub vec_swap: usize,
    /// `fuse_mul_add` (аналог `mul_scale`).
    pub mul_scale: usize,
    /// `coalesce_left_spine` (аналог `left_spine_only`).
    pub left_spine: usize,
    /// `select_diamonds` (аналог `cmov_rombus`).
    pub cmov_rombus: usize,
    /// `hoist_loop_invariants` (аналог `zero_add_arms`).
    pub zero_hoist: usize,
    /// `defer_latch_increment` (аналог отложенного инкремента счётчика цикла).
    pub latch_defer: usize,
    /// `constant_folding` — число инструкций `Assign Builtin`, свёрнутых в
    /// `Rvalue::Const` (ровно по одному сайту `PassLog` на счётчик).
    pub const_fold: usize,
    /// `algebraic_simplification` — число инструкций `Assign Builtin`, сведённых
    /// алгебраическим тождеством к `Rvalue::Copy`/`Rvalue::Const` (ровно по
    /// одному сайту `PassLog` на счётчик).
    pub algebraic: usize,
    /// `copy_propagation` — число инструкций и терминаторов, в которых
    /// подстановка из таблицы копий изменила хотя бы один читаемый слот (ровно
    /// по одному сайту `PassLog` на счётчик).
    pub copy_prop: usize,
    /// `dead_code_elimination` — число удалённых мёртвых инструкций `Assign`
    /// (ровно по одному сайту `PassLog` на удалённую инструкцию).
    pub dce: usize,
}

/// Стабильные идентификаторы проходов в объяснениях (этап 51, E51-01).
pub const PASS_COMMUTATIVE: &str = "commutative_canonicalization";
pub const PASS_MUL_ADD: &str = "mul_add_fusion";
pub const PASS_LEFT_SPINE: &str = "left_spine_coalescing";
pub const PASS_SELECT_DIAMOND: &str = "select_diamond";
pub const PASS_HOIST: &str = "loop_invariant_hoisting";
pub const PASS_LATCH: &str = "latch_increment_deferral";
pub const PASS_CONST_FOLD: &str = "constant_folding";
pub const PASS_ALGEBRAIC: &str = "algebraic_simplification";
pub const PASS_COPY_PROP: &str = "copy_propagation";
pub const PASS_DCE: &str = "dead_code_elimination";

/// Сайт применённого IR-прохода (этап 51, E51-01): функция, стабильный id
/// прохода и точная позиция операции в исходнике.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassSite {
    pub function: String,
    pub pass: &'static str,
    pub span: crate::ast::Span,
}

/// Настройки проходов IR, зависящие от режима сборки.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OptOptions {
    /// С `--bounds-check` ромбы `if/else` не сворачиваются в `Select`
    /// (как и в прежнем AST-кодогене: под флагом остаются обычные переходы).
    pub bounds_check: bool,
}

/// Журнал сайтов IR-проходов (этап 51, E51-01). Когда журнал не запрошен
/// (`sites: None`), проходы не делают лишних аллокаций и клонов.
pub(crate) struct PassLog<'a> {
    sites: Option<&'a mut Vec<PassSite>>,
}

impl<'a> PassLog<'a> {
    pub(crate) fn new(sites: Option<&'a mut Vec<PassSite>>) -> Self {
        Self { sites }
    }

    fn enabled(&self) -> bool {
        self.sites.is_some()
    }

    fn record(&mut self, function: &str, pass: &'static str, span: crate::ast::Span) {
        if let Some(sites) = self.sites.as_deref_mut() {
            sites.push(PassSite {
                function: function.to_string(),
                pass,
                span,
            });
        }
    }
}

/// Применить все проходы оптимизации ко всем функциям модуля.
pub fn optimize(module: &mut Module) -> Stats {
    optimize_opts(module, OptOptions::default())
}

/// То же с настройками режима сборки (`--bounds-check`).
pub fn optimize_opts(module: &mut Module, opts: OptOptions) -> Stats {
    optimize_impl(module, opts, None)
}

/// То же, что [`optimize_opts`], плюс журнал применённых сайтов в порядке
/// выполнения проходов (этап 51, E51-01): `sites.len()` равен сумме счётчиков
/// `Stats`; решения и IR совпадают с проходами без журнала.
pub fn optimize_logged(module: &mut Module, opts: OptOptions) -> (Stats, Vec<PassSite>) {
    let mut sites: Vec<PassSite> = Vec::new();
    let stats = optimize_impl(module, opts, Some(&mut sites));
    (stats, sites)
}

fn optimize_impl(
    module: &mut Module,
    opts: OptOptions,
    sites: Option<&mut Vec<PassSite>>,
) -> Stats {
    // Единый конвейер (E62-01): те же проходы в порядке `PASS_ORDER`,
    // функция-за-функцией; `verify_each_pass=false` не возвращает ошибок.
    let pipeline_opts = crate::ir::pipeline::PipelineOptions {
        bounds_check: opts.bounds_check,
        disabled: BTreeSet::new(),
        verify_each_pass: false,
    };
    crate::ir::pipeline::optimize_module(module, &pipeline_opts, sites)
        .expect("verify_each_pass=false не возвращает ошибок верификатора")
}

/// Выполнить один именованный проход `pass_id` над функцией `f`
/// (реестр пасов для [`crate::ir::pipeline::optimize_module`], E62-01).
pub(crate) fn run_named_pass(
    f: &mut Func,
    pass_id: &str,
    stats: &mut Stats,
    log: &mut PassLog<'_>,
) {
    match pass_id {
        PASS_COMMUTATIVE => canonicalize_commutative(f, stats, log),
        PASS_MUL_ADD => fuse_mul_add(f, stats, log),
        PASS_LEFT_SPINE => coalesce_left_spine(f, stats, log),
        PASS_SELECT_DIAMOND => select_diamonds(f, stats, log),
        PASS_HOIST => hoist_loop_invariants(f, stats, log),
        PASS_LATCH => defer_latch_increment(f, stats, log),
        PASS_CONST_FOLD => fold_constants(f, stats, log),
        PASS_ALGEBRAIC => algebraic_simplify(f, stats, log),
        PASS_COPY_PROP => copy_propagation(f, stats, log),
        PASS_DCE => dead_code_elimination(f, stats, log),
        _ => {}
    }
}

// ---------- общие помощники над IR ----------

fn push_operand_slot(op: &Operand, out: &mut Vec<SlotId>) {
    if let Operand::Slot(id) = op {
        out.push(*id);
    }
}

/// Слоты-операнды `Rvalue` (в порядке появления).
fn rvalue_operand_slots(value: &Rvalue, out: &mut Vec<SlotId>) {
    match value {
        Rvalue::Const(_) => {}
        Rvalue::Copy(src) => out.push(*src),
        Rvalue::Builtin { args, .. } | Rvalue::Call { args, .. } => {
            for arg in args {
                push_operand_slot(arg, out);
            }
        }
        Rvalue::Spawn { stack_top, arg, .. } => {
            push_operand_slot(stack_top, out);
            push_operand_slot(arg, out);
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            push_operand_slot(cond, out);
            push_operand_slot(then_value, out);
            push_operand_slot(else_value, out);
        }
        Rvalue::MulAddConst { x, .. } => push_operand_slot(x, out),
    }
}

fn term_operand_slots(term: &Term, out: &mut Vec<SlotId>) {
    match term {
        Term::Branch { cond, .. } => push_operand_slot(cond, out),
        Term::Ret {
            value: Some(op), ..
        } => push_operand_slot(op, out),
        _ => {}
    }
}

/// Все использования слотов: `(блок, индекс инструкции)`; для терминатора
/// индекс — `usize::MAX`.
fn use_map(f: &Func) -> BTreeMap<SlotId, Vec<(BlockId, usize)>> {
    let mut map: BTreeMap<SlotId, Vec<(BlockId, usize)>> = BTreeMap::new();
    for block in &f.blocks {
        for (index, inst) in block.insts.iter().enumerate() {
            let value = match &inst.kind {
                InstKind::Assign { value, .. } => value,
                InstKind::Eval { value } => value,
            };
            let mut slots = Vec::new();
            rvalue_operand_slots(value, &mut slots);
            for slot in slots {
                map.entry(slot).or_default().push((block.id, index));
            }
        }
        let mut slots = Vec::new();
        term_operand_slots(&block.term, &mut slots);
        for slot in slots {
            map.entry(slot).or_default().push((block.id, usize::MAX));
        }
    }
    map
}

fn assign_counts(f: &Func) -> BTreeMap<SlotId, usize> {
    let mut map = BTreeMap::new();
    for block in &f.blocks {
        for inst in &block.insts {
            if let InstKind::Assign { dst, .. } = &inst.kind {
                *map.entry(*dst).or_insert(0) += 1;
            }
        }
    }
    map
}

fn slot_kinds(f: &Func) -> Vec<SlotKind> {
    f.slots.iter().map(|slot| slot.kind).collect()
}

fn slot_ty(f: &Func, id: SlotId) -> Option<Ty> {
    f.slots.get(id.0).map(|slot| slot.ty)
}

fn operand_is_slot(op: &Operand, id: SlotId) -> bool {
    matches!(op, Operand::Slot(slot) if *slot == id)
}

/// Вторая составляющая имени операции (`avx.mul_ps` → `mul_ps`).
fn op_tail(op: &str) -> &str {
    op.split('.').nth(1).unwrap_or("")
}

/// Коммутативные бинарные векторные операции (как `vec_commutative` кодогена).
fn is_vec_commutative_op(op: &str) -> bool {
    matches!(
        op_tail(op),
        "add_ps"
            | "mul_ps"
            | "min_ps"
            | "max_ps"
            | "and_ps"
            | "or_ps"
            | "xor_ps"
            | "add_pd"
            | "mul_pd"
            | "max_pd"
            | "min_pd"
            | "and_pd"
            | "or_pd"
            | "xor_pd"
            | "add_epi32"
            | "mul_epi32"
            | "xor_si128"
    )
}

/// Бинарные векторные операции (как `is_vec_bin_op` кодогена).
fn is_vec_bin_op(op: &str) -> bool {
    matches!(
        op_tail(op),
        "add_ps"
            | "sub_ps"
            | "mul_ps"
            | "div_ps"
            | "max_ps"
            | "min_ps"
            | "and_ps"
            | "or_ps"
            | "xor_ps"
            | "cmp_lt_ps"
            | "cmp_gt_ps"
            | "cmp_le_ps"
            | "cmp_ge_ps"
            | "cmp_eq_ps"
            | "cmp_ne_ps"
            | "hadd_ps"
            | "add_pd"
            | "sub_pd"
            | "mul_pd"
            | "div_pd"
            | "max_pd"
            | "min_pd"
            | "and_pd"
            | "or_pd"
            | "xor_pd"
            | "cmp_lt_pd"
            | "cmp_gt_pd"
            | "cmp_le_pd"
            | "cmp_ge_pd"
            | "cmp_eq_pd"
            | "cmp_ne_pd"
            | "hadd_pd"
            | "add_epi32"
            | "sub_epi32"
            | "mul_epi32"
            | "xor_si128"
    )
}

/// Чистая целочисленная операция без деления/остатка (как `int_pure`).
fn is_pure_int_op(op: &str) -> bool {
    (op.starts_with("i64.") || op.starts_with("u64.")) && !matches!(op_tail(op), "div" | "rem")
}

/// Чистая нетрапящая операция IR (без памяти, системных вызовов, деления).
fn is_pure_nontrapping_op(op: &str) -> bool {
    let lower = op.to_ascii_lowercase();
    let tail = op_tail(&lower);
    if lower.starts_with("load.")
        || lower.starts_with("store.")
        || lower.starts_with("sys.")
        || lower.starts_with("print.")
        || lower.starts_with("atomic.")
        || lower.starts_with("futex.")
        || lower.starts_with("thread.")
        || lower.starts_with("time.")
        || lower.starts_with("str.")
        || lower.starts_with("call")
        || lower == "alloc_aligned"
    {
        return false;
    }
    if tail.contains("load") || tail.contains("store") {
        return false;
    }
    !matches!(tail, "div" | "rem")
}

// ---------- constant_folding (свёртка i64-констант в блоке) ----------

/// Белый список чистых скалярных `i64`-операций, сворачиваемых проходом.
/// Деление/остаток включены: свёртка выполняется только при `Ok` от
/// `interp::eval` (trap `DivByZero`/`DivOverflow` оставляет инструкцию как есть).
fn is_const_fold_i64_op(op: &str) -> bool {
    matches!(
        op,
        "i64.add"
            | "i64.sub"
            | "i64.mul"
            | "i64.and"
            | "i64.or"
            | "i64.xor"
            | "i64.shl"
            | "i64.shr"
            | "i64.sar"
            | "i64.eq"
            | "i64.ne"
            | "i64.lt"
            | "i64.le"
            | "i64.gt"
            | "i64.ge"
            | "i64.div"
            | "i64.rem"
    )
}

/// Этап 62 (E62-02a): локальное (внутри базового блока) распространение
/// известных `i64`-констант и свёртка `Assign { dst, Builtin }` в
/// `Assign { dst, Const }` через эталонный evaluator `interp::eval`.
///
/// Таблица `known` сбрасывается на входе каждого блока (без межблочного
/// merge). Инструкция свёртывается только если `op` в белом списке, все её
/// аргументы уже константы `Ty::I64`/`ConstValue::Int`, `interp::eval` вернула
/// `Ok(Value::I64(_))` и тип слота `dst` — `i64`; при `Err` (trap) инструкция
/// и её аргументы не меняются, а `known[dst]` удаляется. Счётчик
/// `stats.const_fold` и сайт журнала — ровно по одному на изменённую
/// инструкцию.
fn fold_constants(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let slot_tys: Vec<Ty> = f.slots.iter().map(|slot| slot.ty).collect();
    for block in &mut f.blocks {
        let mut known: BTreeMap<SlotId, Const> = BTreeMap::new();
        for inst in &mut block.insts {
            let span = inst.span;
            let InstKind::Assign { dst, value } = &mut inst.kind else {
                continue; // `Eval` не пишет слоты и `known` не меняет.
            };
            let dst = *dst;
            let dst_is_i64 = slot_tys.get(dst.0) == Some(&Ty::I64);
            let mut folded: Option<Const> = None;
            let next: Option<Const>;
            match &*value {
                Rvalue::Builtin { op, args } if is_const_fold_i64_op(op) => {
                    let mut resolved = None;
                    if dst_is_i64 {
                        let mut vals: Vec<interp::Value> = Vec::with_capacity(args.len());
                        let mut all_const = true;
                        for arg in args {
                            let constant = match arg {
                                Operand::Const(c) => Some(c),
                                Operand::Slot(id) => known.get(id),
                            };
                            match constant {
                                Some(Const {
                                    ty: Ty::I64,
                                    value: ConstValue::Int(n),
                                }) => vals.push(interp::Value::I64(*n)),
                                _ => {
                                    all_const = false;
                                    break;
                                }
                            }
                        }
                        if all_const {
                            if let Ok(interp::Value::I64(res)) = interp::eval(op, &vals) {
                                resolved = Some(Const::int(res, Ty::I64));
                            }
                        }
                    }
                    if let Some(c) = resolved {
                        folded = Some(c.clone());
                        next = Some(c);
                    } else {
                        next = None;
                    }
                }
                Rvalue::Const(c) if c.ty == Ty::I64 && matches!(c.value, ConstValue::Int(_)) => {
                    next = Some(c.clone());
                }
                Rvalue::Copy(src) => next = known.get(src).cloned(),
                _ => next = None,
            }
            if let Some(c) = folded {
                *value = Rvalue::Const(c);
                stats.const_fold += 1;
                if let Some(function) = &function {
                    log.record(function, PASS_CONST_FOLD, span);
                }
            }
            match next {
                Some(c) => {
                    known.insert(dst, c);
                }
                None => {
                    known.remove(&dst);
                }
            }
        }
    }
}

// ---------- algebraic_simplification (тождества i64 в блоке, E62-02b) ----------

/// Целая константа `i64` со значением ровно `n`.
fn is_int_const(op: &Operand, n: i64) -> bool {
    matches!(
        op,
        Operand::Const(Const {
            ty: Ty::I64,
            value: ConstValue::Int(v),
        }) if *v == n
    )
}

/// Операнд как `Rvalue` для переписывания тождества: слот типа `i64` →
/// `Rvalue::Copy`, целая константа `i64` → `Rvalue::Const`; любое другое
/// (иной тип слота, нецелая константа) — `None`.
fn as_value_of(op: &Operand, slot_tys: &[Ty]) -> Option<Rvalue> {
    match op {
        Operand::Slot(id) if slot_tys.get(id.0) == Some(&Ty::I64) => Some(Rvalue::Copy(*id)),
        Operand::Const(c) if c.ty == Ty::I64 && matches!(c.value, ConstValue::Int(_)) => {
            Some(Rvalue::Const(c.clone()))
        }
        _ => None,
    }
}

/// Белый список алгебраических тождеств `i64` (ровно два аргумента).
///
/// Операнды в трёхадресном IR уже вычислены предыдущими инструкциями, поэтому
/// замена `dst = op(x, K)` на `dst = Copy(x)` не убирает вычисление `x` и не
/// меняет порядок побочных эффектов/trap'ов. Сознательно НЕ упрощаются:
/// `0 - x`, `x * 0`, `x & 0`, `x - x`, `x % x`, `x / 0`, `x >> 1`, `x % 2` —
/// и любые операции вне `i64`/с арностью ≠ 2.
fn algebraic_rewrite(op: &str, args: &[Operand], slot_tys: &[Ty]) -> Option<Rvalue> {
    if args.len() != 2 {
        return None;
    }
    let (lhs, rhs) = (&args[0], &args[1]);
    match op {
        "i64.add" => {
            if is_int_const(rhs, 0) {
                as_value_of(lhs, slot_tys)
            } else if is_int_const(lhs, 0) {
                as_value_of(rhs, slot_tys)
            } else {
                None
            }
        }
        // `0 - x` не тождество: только `x - 0`.
        "i64.sub" => {
            if is_int_const(rhs, 0) {
                as_value_of(lhs, slot_tys)
            } else {
                None
            }
        }
        "i64.mul" => {
            if is_int_const(rhs, 1) {
                as_value_of(lhs, slot_tys)
            } else if is_int_const(lhs, 1) {
                as_value_of(rhs, slot_tys)
            } else {
                None
            }
        }
        "i64.or" | "i64.xor" => {
            if is_int_const(rhs, 0) {
                as_value_of(lhs, slot_tys)
            } else if is_int_const(lhs, 0) {
                as_value_of(rhs, slot_tys)
            } else {
                None
            }
        }
        // Маска всех единиц `i64` — `-1`.
        "i64.and" => {
            if is_int_const(rhs, -1) {
                as_value_of(lhs, slot_tys)
            } else if is_int_const(lhs, -1) {
                as_value_of(rhs, slot_tys)
            } else {
                None
            }
        }
        "i64.shl" | "i64.shr" | "i64.sar" => {
            if is_int_const(rhs, 0) {
                as_value_of(lhs, slot_tys)
            } else {
                None
            }
        }
        // `x / 1` не трапает никогда (включая `i64::MIN / 1 == i64::MIN`).
        "i64.div" => {
            if is_int_const(rhs, 1) {
                as_value_of(lhs, slot_tys)
            } else {
                None
            }
        }
        // `x % 1 == 0` без trap при любом `x` (включая `i64::MIN`).
        "i64.rem" => {
            if is_int_const(rhs, 1) {
                Some(Rvalue::Const(Const::int(0, Ty::I64)))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Этап 62 (E62-02b): безсостоятельные алгебраические тождества `i64`.
///
/// Проход не требует таблицы `known` и рассматривает каждую инструкцию
/// независимо: `Assign { dst, Builtin }` с типом слота `dst == i64` и `op`/`args`
/// из белого списка [`algebraic_rewrite`] переписывается в
/// `Assign { dst, Copy }` или `Assign { dst, Const }`. Счётчик
/// `stats.algebraic` и сайт журнала — ровно по одному на изменённую
/// инструкцию; прочие инструкции не меняются.
fn algebraic_simplify(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let slot_tys: Vec<Ty> = f.slots.iter().map(|slot| slot.ty).collect();
    for block in &mut f.blocks {
        for inst in &mut block.insts {
            let span = inst.span;
            let InstKind::Assign { dst, value } = &mut inst.kind else {
                continue;
            };
            if slot_tys.get(dst.0) != Some(&Ty::I64) {
                continue;
            }
            let replacement = match &*value {
                Rvalue::Builtin { op, args } => algebraic_rewrite(op, args, &slot_tys),
                _ => None,
            };
            if let Some(new_value) = replacement {
                *value = new_value;
                stats.algebraic += 1;
                if let Some(function) = &function {
                    log.record(function, PASS_ALGEBRAIC, span);
                }
            }
        }
    }
}

// ---------- copy_propagation (локальные копии в блоке, E62-03a) ----------

/// Канонический корень цепочки копий: идём по `rep` от `slot` до слота,
/// которого нет среди ключей. На корректной таблице (инвалидация при записи и
/// вставка только разрешённого корня) цикл невозможен; `visited` — дешёвая
/// защита от зацикливания на любых неожиданных данных.
fn resolve_copy(rep: &BTreeMap<SlotId, SlotId>, mut slot: SlotId) -> SlotId {
    let mut visited: BTreeSet<SlotId> = BTreeSet::new();
    while let Some(&next) = rep.get(&slot) {
        if !visited.insert(slot) {
            break;
        }
        slot = next;
    }
    slot
}

/// Заменить слот `id` на его корень из `rep`, если корень отличается и типы
/// слотов совпадают (`None` — подстановки нет). Слот `excluded` (обычно `dst`
/// инструкции) не подменяется — см. [`copy_propagation`].
fn subst_slot(
    id: SlotId,
    rep: &BTreeMap<SlotId, SlotId>,
    slot_tys: &[Ty],
    excluded: Option<SlotId>,
) -> Option<SlotId> {
    if excluded == Some(id) {
        return None;
    }
    let root = resolve_copy(rep, id);
    if root == id {
        return None;
    }
    match (slot_tys.get(root.0), slot_tys.get(id.0)) {
        (Some(root_ty), Some(id_ty)) if root_ty == id_ty => Some(root),
        _ => None,
    }
}

/// Подставить слот-операнд через `rep` (`Const` и несмещённые слоты — `None`).
fn subst_operand_op(
    op: &Operand,
    rep: &BTreeMap<SlotId, SlotId>,
    slot_tys: &[Ty],
    excluded: Option<SlotId>,
) -> Option<Operand> {
    match op {
        Operand::Slot(id) => subst_slot(*id, rep, slot_tys, excluded).map(Operand::Slot),
        Operand::Const(_) => None,
    }
}

fn subst_operands(
    args: &[Operand],
    rep: &BTreeMap<SlotId, SlotId>,
    slot_tys: &[Ty],
    excluded: Option<SlotId>,
) -> Option<Vec<Operand>> {
    let mut out = Vec::with_capacity(args.len());
    let mut changed = false;
    for arg in args {
        match subst_operand_op(arg, rep, slot_tys, excluded) {
            Some(new_arg) => {
                changed = true;
                out.push(new_arg);
            }
            None => out.push(arg.clone()),
        }
    }
    changed.then_some(out)
}

/// Переписать читаемые операнды `value` через `rep` (по старой таблице блока);
/// `None`, если ни один читаемый слот не изменился. Слот `excluded` (`dst`
/// инструкции `Assign`) не подставляется. Имена `op`/`callee`/`worker` и
/// `span`/`arg_spans` инструкции не трогаются.
fn rewrite_copies(
    value: &Rvalue,
    rep: &BTreeMap<SlotId, SlotId>,
    slot_tys: &[Ty],
    excluded: Option<SlotId>,
) -> Option<Rvalue> {
    match value {
        Rvalue::Const(_) => None,
        Rvalue::Copy(src) => subst_slot(*src, rep, slot_tys, excluded).map(Rvalue::Copy),
        Rvalue::Builtin { op, args } => {
            subst_operands(args, rep, slot_tys, excluded).map(|args| Rvalue::Builtin {
                op: op.clone(),
                args,
            })
        }
        Rvalue::Call { callee, args } => {
            subst_operands(args, rep, slot_tys, excluded).map(|args| Rvalue::Call {
                callee: callee.clone(),
                args,
            })
        }
        Rvalue::Spawn {
            worker,
            stack_top,
            arg,
        } => {
            let new_stack = subst_operand_op(stack_top, rep, slot_tys, excluded);
            let new_arg = subst_operand_op(arg, rep, slot_tys, excluded);
            if new_stack.is_none() && new_arg.is_none() {
                None
            } else {
                Some(Rvalue::Spawn {
                    worker: worker.clone(),
                    stack_top: new_stack.unwrap_or_else(|| stack_top.clone()),
                    arg: new_arg.unwrap_or_else(|| arg.clone()),
                })
            }
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            let new_cond = subst_operand_op(cond, rep, slot_tys, excluded);
            let new_then = subst_operand_op(then_value, rep, slot_tys, excluded);
            let new_else = subst_operand_op(else_value, rep, slot_tys, excluded);
            if new_cond.is_none() && new_then.is_none() && new_else.is_none() {
                None
            } else {
                Some(Rvalue::Select {
                    cond: new_cond.unwrap_or_else(|| cond.clone()),
                    then_value: new_then.unwrap_or_else(|| then_value.clone()),
                    else_value: new_else.unwrap_or_else(|| else_value.clone()),
                })
            }
        }
        Rvalue::MulAddConst { x, mul, add } => {
            subst_operand_op(x, rep, slot_tys, excluded).map(|x| Rvalue::MulAddConst {
                x,
                mul: *mul,
                add: *add,
            })
        }
    }
}

/// Этап 62 (E62-03a): локальное в пределах базового блока распространение
/// копий.
///
/// Для каждого блока заново заводится таблица `rep: BTreeMap<SlotId, SlotId>`
/// (никогда не переносится между блоками). Для инструкции строго в таком
/// порядке: (1) подстановка читаемых операндов по СТАРОЙ таблице
/// ([`rewrite_copies`]), причём в `Assign` слот `dst` исключён из подстановки
/// (самоперезапись `x = op(..., x, ...)` обновляет слот на месте: подстановка
/// его исходного корня обошла бы слот аккумулятора и оставила инициализирующее
/// `x = Copy(root)` неиспользованным на этом пути, растянув живучесть `root` —
/// замеренный регресс `b7_mask_f32` +9,1 % инструкций на `avx.blendv_ps`);
/// (2) при `Assign` инвалидация всех пар `rep`, где `dst` — ключ или значение;
/// (3) если записанное значение — `Copy(src)` с разрешённым уже корнем
/// `src != dst` и тем же типом, `rep[dst] = src`. `Eval` таблицу не меняет и
/// подставляет все слоты. В конце блока та же таблица подставляется в
/// `Term::Branch.cond` и `Term::Ret.value`. Самоудаление копий проход не
/// делает (только перенацеливает чтения). Счётчик `stats.copy_prop` и сайт
/// журнала — ровно по одному на изменённую инструкцию/терминатор.
fn copy_propagation(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let slot_tys: Vec<Ty> = f.slots.iter().map(|slot| slot.ty).collect();
    for block in &mut f.blocks {
        let mut rep: BTreeMap<SlotId, SlotId> = BTreeMap::new();
        for inst in &mut block.insts {
            let span = inst.span;
            let (dst, value) = match &mut inst.kind {
                InstKind::Assign { dst, value } => (Some(*dst), value),
                InstKind::Eval { value } => (None, value),
            };
            // 1) Сначала читаем RHS по старой таблице этого блока; `dst` не
            //    подставляется, чтобы не растягивать живучесть его корня.
            if let Some(new_value) = rewrite_copies(value, &rep, &slot_tys, dst) {
                *value = new_value;
                stats.copy_prop += 1;
                if let Some(function) = &function {
                    log.record(function, PASS_COPY_PROP, span);
                }
            }
            let Some(dst) = dst else {
                // `Eval` не пишет слоты и таблицу `rep` не меняет.
                continue;
            };
            // 2) Любая запись в `dst` рвёт и прямые, и обратные ссылки на него.
            rep.retain(|key, val| *key != dst && *val != dst);
            // 3) Новая копия: источник — уже разрешённый корень из `Copy`.
            if let Rvalue::Copy(src) = value {
                let src = *src;
                if src != dst {
                    if let (Some(dst_ty), Some(src_ty)) = (slot_tys.get(dst.0), slot_tys.get(src.0))
                    {
                        if dst_ty == src_ty {
                            rep.insert(dst, src);
                        }
                    }
                }
            }
        }
        // Терминатор блока — по той же таблице `rep` этого блока.
        let mut term_changed = false;
        match &mut block.term {
            Term::Branch { cond, .. } => {
                if let Some(new_cond) = subst_operand_op(cond, &rep, &slot_tys, None) {
                    *cond = new_cond;
                    term_changed = true;
                }
            }
            Term::Ret {
                value: Some(operand),
                ..
            } => {
                if let Some(new_operand) = subst_operand_op(operand, &rep, &slot_tys, None) {
                    *operand = new_operand;
                    term_changed = true;
                }
            }
            _ => {}
        }
        if term_changed {
            stats.copy_prop += 1;
            if let Some(function) = &function {
                log.record(function, PASS_COPY_PROP, block.term.span());
            }
        }
    }
}

// ---------- dead_code_elimination (мёртвые чистые присваивания, E62-03b) ----------

/// Побочно-свободное и нетрапящее ли значение `Rvalue` (для DCE).
///
/// Исчерпывающий `match` по всем вариантам: новые варианты `Rvalue` не
/// компилируются без явного решения о чистоте.
fn is_dce_removable_rvalue(value: &Rvalue) -> bool {
    match value {
        Rvalue::Const(_) | Rvalue::Copy(_) | Rvalue::MulAddConst { .. } | Rvalue::Select { .. } => {
            true
        }
        Rvalue::Builtin { op, .. } => {
            let lower = op.to_ascii_lowercase();
            is_pure_nontrapping_op(op) && !lower.contains("div") && !lower.contains("rem")
        }
        Rvalue::Call { .. } | Rvalue::Spawn { .. } => false,
    }
}

/// Все слоты, читаемые хоть где-то в функции (инструкции `Assign`/`Eval` и
/// терминаторы всех блоков). Запись `dst` сама по себе чтением не считается.
fn used_slots_of(f: &Func) -> BTreeSet<SlotId> {
    let mut used = BTreeSet::new();
    let mut slots: Vec<SlotId> = Vec::new();
    for block in &f.blocks {
        for inst in &block.insts {
            let value = match &inst.kind {
                InstKind::Assign { value, .. } => value,
                InstKind::Eval { value } => value,
            };
            slots.clear();
            rvalue_operand_slots(value, &mut slots);
            used.extend(slots.iter().copied());
        }
        slots.clear();
        term_operand_slots(&block.term, &mut slots);
        used.extend(slots.iter().copied());
    }
    used
}

/// Этап 62 (E62-03b): итеративное до неподвижной точки удаление мёртвых
/// чистых инструкций `Assign { dst, value }`.
///
/// За раунд: собирается множество всех читаемых слотов функции
/// ([`used_slots_of`] — по всей функции, не только по блоку), затем в каждом
/// блоке удаляются `Assign`, у которых `dst` не читается нигде в функции и
/// значение удовлетворяет [`is_dce_removable_rvalue`]. Множество `used`
/// фиксируется на начало раунда, поэтому каскад мёртвых инструкций удаляется
/// за несколько раундов внутри одного вызова прохода (каждый раунд с
/// продолжением удаляет хотя бы одну инструкцию — сходимость гарантирована).
/// `Eval`, `Call`, `Spawn`, `load.*`, `div`/`rem` и операции с побочными
/// эффектами не удаляются никогда; CFG и терминаторы не меняются. Счётчик
/// `stats.dce` и сайты журнала — ровно по одному на удалённую инструкцию
/// (`span` удалённой инструкции; порядок: раунды, затем блоки `f.blocks` и
/// инструкции в блоке).
fn dead_code_elimination(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let mut removed_spans: Vec<crate::ast::Span> = Vec::new();
    loop {
        let used = used_slots_of(f);
        let mut removed_this_round = 0usize;
        for block in &mut f.blocks {
            let old = std::mem::take(&mut block.insts);
            let mut kept = Vec::with_capacity(old.len());
            for inst in old {
                let removable = match &inst.kind {
                    InstKind::Assign { dst, value } => {
                        !used.contains(dst) && is_dce_removable_rvalue(value)
                    }
                    InstKind::Eval { .. } => false,
                };
                if removable {
                    removed_spans.push(inst.span);
                    removed_this_round += 1;
                } else {
                    kept.push(inst);
                }
            }
            block.insts = kept;
        }
        if removed_this_round == 0 {
            break;
        }
    }
    stats.dce += removed_spans.len();
    if let Some(function) = &function {
        for span in removed_spans {
            log.record(function, PASS_DCE, span);
        }
    }
}

// ---------- vec_swap → canonicalize_commutative ----------

fn canonicalize_commutative(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    for block in &mut f.blocks {
        for inst in &mut block.insts {
            if let InstKind::Assign {
                dst,
                value: Rvalue::Builtin { op, args },
            } = &mut inst.kind
            {
                if args.len() == 2 && is_vec_commutative_op(op) {
                    let left_is_dst = operand_is_slot(&args[0], *dst);
                    let right_is_dst = operand_is_slot(&args[1], *dst);
                    if right_is_dst && !left_is_dst {
                        args.swap(0, 1);
                        stats.vec_swap += 1;
                        let span = inst.span;
                        if let Some(function) = &function {
                            log.record(function, PASS_COMMUTATIVE, span);
                        }
                    }
                }
            }
        }
    }
}

// ---------- mul_scale → fuse_mul_add ----------

fn mul_const_operand(args: &[Operand]) -> Option<(Operand, i64)> {
    let scale = |k: i64| matches!(k, 3 | 5 | 9).then_some(k);
    let int_const = |op: &Operand| match op {
        Operand::Const(c) => match (&c.value, c.ty) {
            (ConstValue::Int(k), Ty::I64) => scale(*k),
            _ => None,
        },
        _ => None,
    };
    match (int_const(&args[0]), int_const(&args[1])) {
        (None, Some(k)) => Some((args[0].clone(), k)),
        (Some(k), None) => Some((args[1].clone(), k)),
        _ => None,
    }
}

fn fuse_mul_add(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let uses = use_map(f);
    let kinds = slot_kinds(f);
    for block in &mut f.blocks {
        let mut i = 0;
        while i + 1 < block.insts.len() {
            let mut matched: Option<(SlotId, Operand, i64, i64)> = None;
            if let InstKind::Assign {
                dst: t,
                value: Rvalue::Builtin { op, args },
            } = &block.insts[i].kind
            {
                if op == "i64.mul"
                    && args.len() == 2
                    && kinds.get(t.0) == Some(&SlotKind::Temp)
                    && uses.get(t).map(Vec::len).unwrap_or(0) == 1
                {
                    if let Some((x, mul)) = mul_const_operand(args) {
                        if let InstKind::Assign {
                            dst: d,
                            value:
                                Rvalue::Builtin {
                                    op: op2,
                                    args: args2,
                                },
                        } = &block.insts[i + 1].kind
                        {
                            if op2 == "i64.add" && args2.len() == 2 {
                                if let (Operand::Slot(s), Operand::Const(c)) =
                                    (&args2[0], &args2[1])
                                {
                                    if s == t {
                                        if let (ConstValue::Int(add), Ty::I64) = (&c.value, c.ty) {
                                            if i32::try_from(*add).is_ok() {
                                                matched = Some((*d, x, mul, *add));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some((dst, x, mul, add)) = matched {
                let span = block.insts[i + 1].span;
                block.insts[i + 1].kind = InstKind::Assign {
                    dst,
                    value: Rvalue::MulAddConst { x, mul, add },
                };
                block.insts.remove(i);
                stats.mul_scale += 1;
                if let Some(function) = &function {
                    log.record(function, PASS_MUL_ADD, span);
                }
            } else {
                i += 1;
            }
        }
    }
}

// ---------- left_spine_only → coalesce_left_spine ----------

fn coalesce_left_spine(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let uses = use_map(f);
    let kinds = slot_kinds(f);
    for block in &mut f.blocks {
        let mut i = 0;
        while i + 1 < block.insts.len() {
            let mut matched: Option<(SlotId, SlotId)> = None;
            if let InstKind::Assign {
                dst: t,
                value:
                    Rvalue::Builtin {
                        op: op1,
                        args: args1,
                    },
            } = &block.insts[i].kind
            {
                if kinds.get(t.0) == Some(&SlotKind::Temp)
                    && uses.get(t).map(Vec::len).unwrap_or(0) == 1
                    && args1.len() == 2
                    && is_vec_bin_op(op1)
                {
                    if let Operand::Slot(v) = &args1[0] {
                        let v = *v;
                        if v != *t
                            && kinds.get(v.0) != Some(&SlotKind::Temp)
                            && !operand_is_slot(&args1[1], v)
                        {
                            if let InstKind::Assign {
                                dst: dset,
                                value:
                                    Rvalue::Builtin {
                                        op: op2,
                                        args: args2,
                                    },
                            } = &block.insts[i + 1].kind
                            {
                                if dset == &v
                                    && args2.len() == 2
                                    && is_vec_bin_op(op2)
                                    && operand_is_slot(&args2[0], *t)
                                    && !operand_is_slot(&args2[1], v)
                                    && !operand_is_slot(&args2[1], *t)
                                {
                                    matched = Some((*t, v));
                                }
                            }
                        }
                    }
                }
            }
            if let Some((_t, v)) = matched {
                let span = block.insts[i + 1].span;
                if let InstKind::Assign { dst, .. } = &mut block.insts[i].kind {
                    *dst = v;
                }
                if let InstKind::Assign {
                    value: Rvalue::Builtin { args, .. },
                    ..
                } = &mut block.insts[i + 1].kind
                {
                    args[0] = Operand::Slot(v);
                }
                stats.left_spine += 1;
                if let Some(function) = &function {
                    log.record(function, PASS_LEFT_SPINE, span);
                }
            }
            i += 1;
        }
    }
}

// ---------- int_pure + cmov_rombus → select_diamonds ----------

/// Чистое целочисленное значение IR: литерал, копия или операция
/// `i64.*`/`u64.*` (без `div`/`rem`), все слоты-операнды — из `allowed`.
fn rvalue_is_pure_int(value: &Rvalue, allowed: &BTreeSet<SlotId>) -> bool {
    let slot_ok = |op: &Operand| match op {
        Operand::Const(_) => true,
        Operand::Slot(id) => allowed.contains(id),
    };
    match value {
        Rvalue::Const(_) => true,
        Rvalue::Copy(src) => allowed.contains(src),
        Rvalue::Builtin { op, args } => is_pure_int_op(op) && args.iter().all(slot_ok),
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => slot_ok(cond) && slot_ok(then_value) && slot_ok(else_value),
        Rvalue::MulAddConst { x, .. } => slot_ok(x),
        Rvalue::Call { .. } | Rvalue::Spawn { .. } => false,
    }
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

/// Слоты, гарантированно определённые до входа в блок `b` (параметры и
/// присваивания в блоках, доминирующих `b`, включая сам `b`).
fn available_before(f: &Func, dom: &[BTreeSet<BlockId>], b: BlockId) -> BTreeSet<SlotId> {
    let mut out: BTreeSet<SlotId> = f.params.iter().copied().collect();
    for d in &f.blocks {
        if dom.get(b.0).is_some_and(|set| set.contains(&d.id)) {
            for inst in &d.insts {
                if let InstKind::Assign { dst, .. } = &inst.kind {
                    out.insert(*dst);
                }
            }
        }
    }
    out
}

/// Проверить, что блок-ветвь — чистые целочисленные присваивания с общим
/// приёмником `x` в последней инструкции; вернуть `(x, инструкции)`.
fn pure_int_branch(
    f: &Func,
    block: &Block,
    available: &BTreeSet<SlotId>,
    uses: &BTreeMap<SlotId, Vec<(BlockId, usize)>>,
    assigns: &BTreeMap<SlotId, usize>,
) -> Option<(SlotId, Vec<Inst>)> {
    let last = block.insts.last()?;
    let InstKind::Assign { dst: x, .. } = &last.kind else {
        return None;
    };
    let x = *x;
    let kinds = slot_kinds(f);
    if kinds.get(x.0) == Some(&SlotKind::Temp) {
        return None;
    }
    let ty = slot_ty(f, x)?;
    if !matches!(ty, Ty::I64 | Ty::U64) {
        return None;
    }
    let mut allowed = available.clone();
    let mut temps = Vec::new();
    for (index, inst) in block.insts.iter().enumerate() {
        let InstKind::Assign { dst, value } = &inst.kind else {
            return None;
        };
        if !rvalue_is_pure_int(value, &allowed) {
            return None;
        }
        let is_last = index + 1 == block.insts.len();
        if is_last {
            if *dst != x {
                return None;
            }
        } else {
            if *dst == x || kinds.get(dst.0) != Some(&SlotKind::Temp) {
                return None;
            }
            if assigns.get(dst).copied().unwrap_or(0) != 1 {
                return None;
            }
            let locations = uses.get(dst)?;
            if locations.is_empty() || locations.iter().any(|(bid, _)| *bid != block.id) {
                return None;
            }
            temps.push(*dst);
            allowed.insert(*dst);
        }
    }
    Some((x, block.insts.clone()))
}

struct Diamond {
    branch: BlockId,
    then_bb: BlockId,
    else_bb: BlockId,
    merge: BlockId,
    x: SlotId,
    cond: Operand,
    span: crate::ast::Span,
    then_insts: Vec<Inst>,
    else_insts: Vec<Inst>,
}

fn find_diamond(
    f: &Func,
    uses: &BTreeMap<SlotId, Vec<(BlockId, usize)>>,
    assigns: &BTreeMap<SlotId, usize>,
) -> Option<Diamond> {
    let preds = predecessors(&f.blocks);
    let dom = dominators(f);
    for block in &f.blocks {
        let Term::Branch {
            cond,
            then_bb,
            else_bb,
            span,
        } = &block.term
        else {
            continue;
        };
        if then_bb == else_bb || *then_bb == block.id || *else_bb == block.id {
            continue;
        }
        let then_preds: Vec<BlockId> = preds.get(then_bb).cloned().unwrap_or_default();
        let else_preds: Vec<BlockId> = preds.get(else_bb).cloned().unwrap_or_default();
        if then_preds != vec![block.id] || else_preds != vec![block.id] {
            continue;
        }
        let (Some(tb), Some(eb)) = (f.blocks.get(then_bb.0), f.blocks.get(else_bb.0)) else {
            continue;
        };
        let (Term::Jump { target: m_then, .. }, Term::Jump { target: m_else, .. }) =
            (&tb.term, &eb.term)
        else {
            continue;
        };
        if m_then != m_else || *m_then == *then_bb || *m_then == *else_bb {
            continue;
        }
        let available = available_before(f, &dom, block.id);
        let then_raw = pure_int_branch(f, tb, &available, uses, assigns);
        let else_raw = pure_int_branch(f, eb, &available, uses, assigns);
        // Пустая ветвь (например, `(else (set x x))` после коалесценции
        // самокопии) — тождество: значение `x` остаётся прежним.
        let (x_then, then_insts, else_insts) = match (then_raw, else_raw) {
            (Some((x, a)), Some((y, b))) if x == y => (x, a, b),
            (Some((x, a)), None) if eb.insts.is_empty() => (x, a, Vec::new()),
            (None, Some((y, b))) if tb.insts.is_empty() => (y, Vec::new(), b),
            _ => continue,
        };
        // Времена ветвей не должны пересекаться.
        let then_temps: BTreeSet<SlotId> = then_insts
            .iter()
            .filter_map(|inst| match &inst.kind {
                InstKind::Assign { dst, .. } if *dst != x_then => Some(*dst),
                _ => None,
            })
            .collect();
        let clash = else_insts.iter().any(|inst| match &inst.kind {
            InstKind::Assign { dst, .. } if *dst != x_then => then_temps.contains(dst),
            _ => false,
        });
        if clash {
            continue;
        }
        return Some(Diamond {
            branch: block.id,
            then_bb: *then_bb,
            else_bb: *else_bb,
            merge: *m_then,
            x: x_then,
            cond: cond.clone(),
            span: *span,
            then_insts,
            else_insts,
        });
    }
    None
}

fn new_temp_slot(f: &mut Func, ty: Ty, span: crate::ast::Span) -> SlotId {
    let mut index = f.slots.len();
    loop {
        let name = format!("$opt{index}");
        if f.slots.iter().all(|slot| slot.name != name) {
            let id = SlotId(f.slots.len());
            f.slots.push(Slot {
                id,
                name,
                ty,
                kind: SlotKind::Temp,
                span,
            });
            return id;
        }
        index += 1;
    }
}

/// Перенумеровать блоки плотно по порядку и переписать метки/цели переходов.
/// Вызывается после удаления блоков-ветвей (ссылок на них уже не осталось).
fn renumber_blocks(f: &mut Func) {
    let mut map: BTreeMap<BlockId, BlockId> = BTreeMap::new();
    for (index, block) in f.blocks.iter().enumerate() {
        map.insert(block.id, BlockId(index));
    }
    for (index, block) in f.blocks.iter_mut().enumerate() {
        let new_id = BlockId(index);
        block.id = new_id;
        block.label = format!("bb{}", new_id.0);
        block.term = match &block.term {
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
        };
    }
    f.entry = map[&f.entry];
}

fn select_diamonds(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    loop {
        let uses = use_map(f);
        let assigns = assign_counts(f);
        let Some(plan) = find_diamond(f, &uses, &assigns) else {
            break;
        };
        let span = plan.span;
        let ty = slot_ty(f, plan.x).unwrap_or(Ty::I64);
        let then_temp = new_temp_slot(f, ty, plan.span);
        let else_temp = new_temp_slot(f, ty, plan.span);
        let mut then_insts = plan.then_insts;
        let mut else_insts = plan.else_insts;
        if then_insts.is_empty() {
            then_insts.push(Inst {
                kind: InstKind::Assign {
                    dst: plan.x,
                    value: Rvalue::Copy(plan.x),
                },
                span: plan.span,
                stmt_span: None,
                arg_spans: Vec::new(),
            });
        }
        if else_insts.is_empty() {
            else_insts.push(Inst {
                kind: InstKind::Assign {
                    dst: plan.x,
                    value: Rvalue::Copy(plan.x),
                },
                span: plan.span,
                stmt_span: None,
                arg_spans: Vec::new(),
            });
        }
        if let Some(last) = then_insts.last_mut() {
            if let InstKind::Assign { dst, .. } = &mut last.kind {
                *dst = then_temp;
            }
        }
        if let Some(last) = else_insts.last_mut() {
            if let InstKind::Assign { dst, .. } = &mut last.kind {
                *dst = else_temp;
            }
        }
        let select = Inst {
            kind: InstKind::Assign {
                dst: plan.x,
                value: Rvalue::Select {
                    cond: plan.cond,
                    then_value: Operand::Slot(then_temp),
                    else_value: Operand::Slot(else_temp),
                },
            },
            span: plan.span,
            stmt_span: None,
            arg_spans: Vec::new(),
        };
        if let Some(branch) = f.blocks.get_mut(plan.branch.0) {
            branch.insts.extend(then_insts);
            branch.insts.extend(else_insts);
            branch.insts.push(select);
            branch.term = Term::Jump {
                target: plan.merge,
                span: plan.span,
            };
        }
        f.blocks
            .retain(|b| b.id != plan.then_bb && b.id != plan.else_bb);
        renumber_blocks(f);
        stats.cmov_rombus += 1;
        if let Some(function) = &function {
            log.record(function, PASS_SELECT_DIAMOND, span);
        }
    }
}

// ---------- zero_add_arms → hoist_loop_invariants ----------

fn rvalue_is_invariant(
    value: &Rvalue,
    loop_written: &BTreeSet<SlotId>,
    invariant_slots: &BTreeSet<SlotId>,
) -> bool {
    let slot_ok = |id: &SlotId| !loop_written.contains(id) || invariant_slots.contains(id);
    let op_ok = |op: &Operand| match op {
        Operand::Const(_) => true,
        Operand::Slot(id) => slot_ok(id),
    };
    match value {
        Rvalue::Const(_) => true,
        Rvalue::Copy(src) => slot_ok(src),
        Rvalue::Builtin { op, args } => is_pure_nontrapping_op(op) && args.iter().all(op_ok),
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => op_ok(cond) && op_ok(then_value) && op_ok(else_value),
        Rvalue::MulAddConst { x, .. } => op_ok(x),
        Rvalue::Call { .. } | Rvalue::Spawn { .. } => false,
    }
}

fn hoist_loop_invariants(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let dom = dominators(f);
    let preds = predecessors(&f.blocks);
    let reach = reachable(&f.blocks, f.entry);

    // Найти обратные дуги и естественные циклы.
    let mut loops: Vec<(BlockId, BTreeSet<BlockId>)> = Vec::new();
    for block in &f.blocks {
        if !reach.contains(&block.id) {
            continue;
        }
        for succ in block.successors() {
            if !dom.get(block.id.0).is_some_and(|set| set.contains(&succ)) {
                continue;
            }
            let header = succ;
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
            loops.push((header, set));
        }
    }
    // Сначала внешние (более крупные) циклы, затем вложенные.
    loops.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));

    for (header, loop_set) in loops {
        // Карта использований пересчитывается на каждый цикл: предыдущий
        // мог перенести инструкции в его preheader.
        let uses = use_map(f);
        let assign_counts = assign_counts(f);
        let outside: Vec<BlockId> = preds
            .get(&header)
            .into_iter()
            .flatten()
            .copied()
            .filter(|p| !loop_set.contains(p))
            .collect();
        if outside.len() != 1 {
            continue;
        }
        let preheader = outside[0];
        if !reach.contains(&preheader) {
            continue;
        }

        let mut loop_written: BTreeSet<SlotId> = BTreeSet::new();
        let mut loop_assign: BTreeMap<SlotId, usize> = BTreeMap::new();
        for id in &loop_set {
            if let Some(block) = f.blocks.get(id.0) {
                for inst in &block.insts {
                    if let InstKind::Assign { dst, .. } = &inst.kind {
                        loop_written.insert(*dst);
                        *loop_assign.entry(*dst).or_insert(0) += 1;
                    }
                }
            }
        }

        // Блоки-источники: заголовок и блоки с единственным предшественником
        // заголовком (тело цикла без вложенного ветвления).
        let mut candidates: Vec<BlockId> = Vec::new();
        if loop_set.contains(&header) {
            candidates.push(header);
        }
        for id in &loop_set {
            if *id == header {
                continue;
            }
            let ps = preds.get(id).cloned().unwrap_or_default();
            if ps.len() == 1 && ps[0] == header {
                candidates.push(*id);
            }
        }
        candidates.sort();
        candidates.dedup();

        let mut hoisted: Vec<Inst> = Vec::new();
        for cand in candidates {
            let Some(block) = f.blocks.get(cand.0) else {
                continue;
            };
            let snapshot = block.insts.clone();
            let mut invariant_slots: BTreeSet<SlotId> = BTreeSet::new();
            let mut remove: Vec<usize> = Vec::new();
            for (index, inst) in snapshot.iter().enumerate() {
                let InstKind::Assign { dst, value } = &inst.kind else {
                    continue;
                };
                if assign_counts.get(dst).copied().unwrap_or(0) != 1
                    || loop_assign.get(dst).copied().unwrap_or(0) != 1
                {
                    continue;
                }
                if !rvalue_is_invariant(value, &loop_written, &invariant_slots) {
                    continue;
                }
                let Some(locations) = uses.get(dst) else {
                    continue;
                };
                if locations.is_empty() {
                    continue;
                }
                let all_later_in_block = locations
                    .iter()
                    .all(|(bid, pos)| *bid == cand && *pos > index);
                if !all_later_in_block {
                    continue;
                }
                invariant_slots.insert(*dst);
                remove.push(index);
                hoisted.push(inst.clone());
            }
            if !remove.is_empty() {
                if let Some(block) = f.blocks.get_mut(cand.0) {
                    let mut cursor = 0usize;
                    block.insts.retain(|_| {
                        let keep = !remove.contains(&cursor);
                        cursor += 1;
                        keep
                    });
                }
            }
        }
        if !hoisted.is_empty() {
            if let Some(block) = f.blocks.get_mut(preheader.0) {
                block.insts.extend(hoisted.iter().cloned());
                stats.zero_hoist += hoisted.len();
            }
            if let Some(function) = &function {
                for inst in &hoisted {
                    log.record(function, PASS_HOIST, inst.span);
                }
            }
        }
    }
}

// ---------- defer_latch_increment (отложенный инкремент счётчика цикла) ----------

/// Этап 58 (E58-07): аналог AST-оптимизации `try_deferred_increment`.
///
/// Если последняя инструкция latch-блока цикла — `c = i64.add|sub(c, K)`
/// (`c` — целочисленный слот, `K` влезает в imm32), то прибавка переносится
/// на позицию сразу после последнего упоминания `c` в этом блоке. Это не
/// меняет семантику (между старой и новой позицией `c` никто не читает и не
/// пишет), но снимает ожидание результата выражения цикла перед `cmp`
/// условия: на Sandy Bridge `b1_int` это даёт ~20 % тактов.
fn defer_latch_increment(f: &mut Func, stats: &mut Stats, log: &mut PassLog<'_>) {
    let function = log.enabled().then(|| f.name.clone());
    let dom = dominators(f);
    let reach = reachable(&f.blocks, f.entry);
    let mut latches: BTreeSet<BlockId> = BTreeSet::new();
    for block in &f.blocks {
        if !reach.contains(&block.id) {
            continue;
        }
        for succ in block.successors() {
            if dom.get(block.id.0).is_some_and(|set| set.contains(&succ)) && succ != block.id {
                latches.insert(block.id);
            }
        }
    }
    for latch in latches {
        let Some(bi) = f.blocks.iter().position(|b| b.id == latch) else {
            continue;
        };
        let block = &f.blocks[bi];
        let Some(last_index) = block.insts.len().checked_sub(1) else {
            continue;
        };
        let InstKind::Assign { dst, value } = &block.insts[last_index].kind else {
            continue;
        };
        let dst = *dst;
        if slot_ty(f, dst) != Some(Ty::I64) {
            continue;
        }
        let Rvalue::Builtin { op, args } = value else {
            continue;
        };
        if !matches!(op.as_str(), "i64.add" | "i64.sub") || args.len() != 2 {
            continue;
        }
        let Operand::Slot(src) = args[0] else {
            continue;
        };
        if src != dst {
            continue;
        }
        let Operand::Const(Const { ty, value }) = &args[1] else {
            continue;
        };
        let ConstValue::Int(k) = value else {
            continue;
        };
        if *ty != Ty::I64 || i32::try_from(*k).is_err() {
            continue;
        }
        if term_mentions_slot(&block.term, dst) {
            continue;
        }
        // Только чисто целочисленные прямолинейные тела (как в b1_int):
        // перенос инкремента сквозь векторные загрузки/записи ломает свёртку
        // адресов и память-операнды в lowering, а выигрыша там нет.
        let pure_int_latch = block
            .insts
            .iter()
            .take(last_index)
            .all(|inst| match &inst.kind {
                InstKind::Assign { dst, value } => {
                    slot_ty(f, *dst) == Some(Ty::I64)
                        && match value {
                            Rvalue::Builtin { op, .. } => {
                                op.starts_with("i64.") || op.starts_with("u64.")
                            }
                            Rvalue::Const(_) | Rvalue::Copy(_) | Rvalue::MulAddConst { .. } => true,
                            _ => false,
                        }
                }
                InstKind::Eval { .. } => false,
            });
        if !pure_int_latch {
            continue;
        }
        let mut last_mention: Option<usize> = None;
        for (idx, inst) in block.insts.iter().enumerate().take(last_index) {
            if inst_mentions_slot(inst, dst) {
                last_mention = Some(idx);
            }
        }
        let Some(q) = last_mention else {
            continue;
        };
        if q + 1 == last_index {
            continue;
        }
        // Не вклиниваем инкремент между `and`-маской и сравнением с нулём:
        // такую пару lowering сворачивает в `test`/`setcc`, и перенос
        // инкремента делает маску «переписанной» (fold её не трогает).
        let mut pos = q + 1;
        if let InstKind::Assign { dst: tmp, value } = &block.insts[q].kind {
            let mask_def = matches!(
                value,
                Rvalue::Builtin { op, args }
                    if op == "i64.and"
                        && args.iter().any(|a| matches!(a, Operand::Const(_)))
                        && args.iter().any(|a| matches!(a, Operand::Slot(_)))
            );
            if mask_def {
                let use_idx = block.insts[(q + 1)..last_index].iter().position(|inst| {
                    matches!(
                        &inst.kind,
                        InstKind::Assign { value: Rvalue::Builtin { op, args }, .. }
                            if matches!(op.as_str(), "i64.eq" | "i64.ne")
                                && args.contains(&Operand::Slot(*tmp))
                                && args.iter().any(|a| matches!(a, Operand::Const(_)))
                    )
                });
                if let Some(rel) = use_idx {
                    pos = q + 1 + rel + 1;
                }
            }
        }
        if pos >= last_index {
            continue;
        }
        let block = &mut f.blocks[bi];
        let inc = block.insts.remove(last_index);
        let span = inc.span;
        block.insts.insert(pos, inc);
        stats.latch_defer += 1;
        if let Some(function) = &function {
            log.record(function, PASS_LATCH, span);
        }
    }
}

fn inst_mentions_slot(inst: &Inst, slot: SlotId) -> bool {
    match &inst.kind {
        InstKind::Assign { dst, value } => *dst == slot || rvalue_mentions_slot(value, slot),
        InstKind::Eval { value } => rvalue_mentions_slot(value, slot),
    }
}

fn rvalue_mentions_slot(value: &Rvalue, slot: SlotId) -> bool {
    let mut slots = Vec::new();
    rvalue_operand_slots(value, &mut slots);
    slots.contains(&slot)
}

fn term_mentions_slot(term: &Term, slot: SlotId) -> bool {
    let mut slots = Vec::new();
    term_operand_slots(term, &mut slots);
    slots.contains(&slot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Span;
    use crate::ir::{build, dump, verify};
    use crate::target;
    use crate::{lexer, parser, sema};

    fn module_raw(src: &str) -> Module {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        let module = build(&prog).expect("build");
        verify(&module, target::active()).expect("verify до оптимизации");
        module
    }

    fn module(src: &str) -> (Module, Stats) {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        let mut module = build(&prog).expect("build");
        verify(&module, target::active()).expect("verify до оптимизации");
        let stats = optimize(&mut module);
        verify(&module, target::active()).expect("verify после оптимизации");
        (module, stats)
    }

    #[test]
    fn canonicalize_commutative_swaps_dst_to_left() {
        let (module, stats) = module(
            "(fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (let (a vec8f) (avx.broadcast_ss (i64.to_f32 1)))\n\
               (set a (avx.add_ps a a))\n\
               (let (b vec8f) (avx.broadcast_ss (i64.to_f32 2)))\n\
               (set a (avx.mul_ps b a))\n\
               (avx.store_ps p 0 a)\n\
               (sys.exit 0))",
        );
        assert_eq!(stats.vec_swap, 1, "{}", dump(&module));
        let text = dump(&module);
        assert!(
            text.contains("builtin avx.mul_ps ($"),
            "после канонизации приёмник слева:\n{text}"
        );
    }

    #[test]
    fn fuse_mul_add_finds_lea_pattern() {
        let (module, stats) = module(
            "(fn f ((n i64)) i64 (ret (i64.add (i64.mul n 3) 1)))\n\
             (fn _start () void (sys.exit (call f 7)))",
        );
        assert_eq!(stats.mul_scale, 1, "{}", dump(&module));
        assert!(dump(&module).contains("muladd $0 * 3 + 1"));
    }

    #[test]
    fn coalesce_left_spine_removes_temp() {
        let (module, stats) = module(
            "(fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (let (a vec8f) (avx.load_ps p 0))\n\
               (let (b vec8f) (avx.broadcast_ss (i64.to_f32 1)))\n\
               (set a (avx.add_ps (avx.mul_ps a b) b))\n\
               (avx.store_ps p 0 a)\n\
               (sys.exit 0))",
        );
        assert_eq!(stats.left_spine, 1, "{}", dump(&module));
    }

    #[test]
    fn select_diamonds_turns_cmov_diamond_into_select() {
        let (module, stats) = module(
            "(fn f ((n i64)) i64\n\
               (if (i64.eq (i64.and n 1) 0)\n\
                 (set n (i64.shr n 1))\n\
                 (else (set n (i64.add (i64.mul n 3) 1))))\n\
               (ret n))\n\
             (fn _start () void (sys.exit (call f 3)))",
        );
        assert_eq!(stats.cmov_rombus, 1, "{}", dump(&module));
        assert!(dump(&module).contains("select "));
    }

    #[test]
    fn hoist_loop_invariants_hoists_zero_broadcast() {
        let (module, stats) = module(
            "(fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (let (i i64) 0)\n\
               (while (i64.lt i 4)\n\
                 (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))\n\
                 (set acc (avx.add_ps acc (avx.load_ps p 0)))\n\
                 (avx.store_ps p 0 acc)\n\
                 (set i (i64.add i 1)))\n\
               (sys.exit 0))",
        );
        assert!(stats.zero_hoist >= 1, "{}", dump(&module));
    }

    #[test]
    fn optimize_logged_fuse_mul_add_site_has_source_span() {
        let src = "(fn f ((n i64)) i64 (ret (i64.add (i64.mul n 3) 1)))\n\
                   (fn _start () void (sys.exit (call f 7)))";
        let mut m = module_raw(src);
        let (stats, sites) = optimize_logged(&mut m, OptOptions::default());
        assert_eq!(stats.mul_scale, 1, "{}", dump(&m));
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!(sites[0].function, "f");
        assert_eq!(sites[0].pass, PASS_MUL_ADD);
        assert_eq!(sites[0].span.line, 1, "span исходника: {:?}", sites[0].span);
        assert!(sites[0].span.col >= 1);
        assert!(sites[0].span != Span::default());
    }

    #[test]
    fn optimize_logged_matches_stats_and_plain_optimize() {
        let sources = [
            "(fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (let (a vec8f) (avx.broadcast_ss (i64.to_f32 1)))\n\
               (set a (avx.add_ps a a))\n\
               (let (b vec8f) (avx.broadcast_ss (i64.to_f32 2)))\n\
               (set a (avx.mul_ps b a))\n\
               (avx.store_ps p 0 a)\n\
               (sys.exit 0))",
            "(fn f ((n i64)) i64 (ret (i64.add (i64.mul n 3) 1)))\n\
             (fn _start () void (sys.exit (call f 7)))",
            "(fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (let (a vec8f) (avx.load_ps p 0))\n\
               (let (b vec8f) (avx.broadcast_ss (i64.to_f32 1)))\n\
               (set a (avx.add_ps (avx.mul_ps a b) b))\n\
               (avx.store_ps p 0 a)\n\
               (sys.exit 0))",
            "(fn f ((n i64)) i64\n\
               (if (i64.eq (i64.and n 1) 0)\n\
                 (set n (i64.shr n 1))\n\
                 (else (set n (i64.add (i64.mul n 3) 1))))\n\
               (ret n))\n\
             (fn _start () void (sys.exit (call f 3)))",
            "(fn _start () void\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (let (i i64) 0)\n\
               (while (i64.lt i 4)\n\
                 (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))\n\
                 (set acc (avx.add_ps acc (avx.load_ps p 0)))\n\
                 (avx.store_ps p 0 acc)\n\
                 (set i (i64.add i 1)))\n\
               (sys.exit 0))",
            "(fn _start () void\n\
               (let (i i64) 0)\n\
               (let (a i64) 0)\n\
               (let (b i64) 1)\n\
               (while (i64.lt i 10)\n\
                 (set a (i64.add a i))\n\
                 (set b (i64.mul b 3))\n\
                 (set i (i64.add i 1)))\n\
               (sys.exit b))",
            "(fn _start () void\n\
               (let (a i64) (i64.add 20 22))\n\
               (set a (i64.mul a 5))\n\
               (sys.exit a))",
            "(fn f ((n i64)) i64 (ret (i64.add n 0)))\n\
             (fn _start () void (sys.exit (call f 7)))",
        ];
        let allowed = [
            PASS_COMMUTATIVE,
            PASS_MUL_ADD,
            PASS_LEFT_SPINE,
            PASS_SELECT_DIAMOND,
            PASS_HOIST,
            PASS_LATCH,
            PASS_CONST_FOLD,
            PASS_ALGEBRAIC,
            PASS_COPY_PROP,
            PASS_DCE,
        ];
        let mut seen = BTreeSet::new();
        let mut total_sites = 0usize;
        for src in sources {
            let mut logged = module_raw(src);
            let mut plain = module_raw(src);
            let (stats, sites) = optimize_logged(&mut logged, OptOptions::default());
            let plain_stats = optimize_opts(&mut plain, OptOptions::default());
            assert_eq!(stats, plain_stats, "журнал изменил счётчики");
            assert_eq!(dump(&logged), dump(&plain), "журнал изменил IR");
            let sum = stats.vec_swap
                + stats.mul_scale
                + stats.left_spine
                + stats.cmov_rombus
                + stats.zero_hoist
                + stats.latch_defer
                + stats.const_fold
                + stats.algebraic
                + stats.copy_prop
                + stats.dce;
            assert_eq!(sites.len(), sum, "sites.len() != сумма счётчиков");
            total_sites += sites.len();
            for site in &sites {
                assert!(
                    allowed.contains(&site.pass),
                    "неизвестный pass {}",
                    site.pass
                );
                assert!(!site.function.is_empty());
                assert!(site.span.line >= 1 && site.span.col >= 1, "{site:?}");
                seen.insert(site.pass);
            }
        }
        assert!(total_sites > 0);
        for pass in [
            PASS_COMMUTATIVE,
            PASS_MUL_ADD,
            PASS_LEFT_SPINE,
            PASS_SELECT_DIAMOND,
            PASS_HOIST,
            PASS_LATCH,
            PASS_CONST_FOLD,
            PASS_ALGEBRAIC,
        ] {
            assert!(seen.contains(pass), "проход {pass} не встретился");
        }
    }

    // ---------- constant_folding (E62-02a) ----------

    fn fold_only(src: &str) -> (Module, Stats, Vec<PassSite>) {
        let mut module = module_raw(src);
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            for f in &mut module.fns {
                fold_constants(f, &mut stats, &mut log);
            }
        }
        verify(&module, target::active()).expect("verify после constant_folding");
        assert_eq!(sites.len(), stats.const_fold, "sites != stats.const_fold");
        (module, stats, sites)
    }

    fn last_const_of(module: &Module, fn_name: &str, slot_name: &str) -> Option<Const> {
        let f = module
            .fns
            .iter()
            .find(|f| f.name == fn_name)
            .unwrap_or_else(|| panic!("нет функции {fn_name}"));
        let slot = f
            .slots
            .iter()
            .find(|s| s.name == slot_name)
            .unwrap_or_else(|| panic!("нет слота {slot_name}"));
        let mut found = None;
        for block in &f.blocks {
            for inst in &block.insts {
                if let InstKind::Assign {
                    dst,
                    value: Rvalue::Const(c),
                } = &inst.kind
                {
                    if *dst == slot.id {
                        found = Some(c.clone());
                    }
                }
            }
        }
        found
    }

    #[test]
    fn const_fold_chain_in_block() {
        let (module, stats, sites) = fold_only(
            "(fn _start () void\n\
               (let (a i64) (i64.add 20 22))\n\
               (let (b i64) (i64.mul a 5))\n\
               (sys.exit b))",
        );
        assert_eq!(stats.const_fold, 2, "{}", dump(&module));
        assert_eq!(sites.len(), 2);
        for (site, line) in sites.iter().zip([2, 3]) {
            assert_eq!(site.pass, PASS_CONST_FOLD);
            assert_eq!(site.function, "_start");
            assert_eq!(site.span.line, line);
        }
        assert_eq!(
            last_const_of(&module, "_start", "a"),
            Some(Const::int(42, Ty::I64))
        );
        assert_eq!(
            last_const_of(&module, "_start", "b"),
            Some(Const::int(210, Ty::I64))
        );
        let text = dump(&module);
        assert!(!text.contains("builtin i64.add"), "{text}");
        assert!(!text.contains("builtin i64.mul"), "{text}");
        assert!(text.contains("i64 42"), "{text}");
        assert!(text.contains("i64 210"), "{text}");
    }

    #[test]
    fn const_fold_wrapping_overflow_matches_model() {
        let (module, stats, _) = fold_only(
            "(fn _start () void (let (x i64) (i64.add 9223372036854775807 1)) (sys.exit x))",
        );
        assert_eq!(stats.const_fold, 1, "{}", dump(&module));
        let expected = interp::eval(
            "i64.add",
            &[interp::Value::I64(i64::MAX), interp::Value::I64(1)],
        )
        .unwrap();
        assert_eq!(expected, interp::Value::I64(i64::MIN));
        assert_eq!(
            last_const_of(&module, "_start", "x"),
            Some(Const::int(i64::MIN, Ty::I64))
        );
        assert!(dump(&module).contains("-9223372036854775808"));
    }

    #[test]
    fn const_fold_shift_uses_mask_63_like_model() {
        let src = "(fn _start () void (let (x i64) (i64.shl 1 65)) (sys.exit x))";
        let (module, stats, _) = fold_only(src);
        assert_eq!(stats.const_fold, 1, "{}", dump(&module));
        let expected =
            interp::eval("i64.shl", &[interp::Value::I64(1), interp::Value::I64(65)]).unwrap();
        assert_eq!(expected, interp::Value::I64(2));
        assert_eq!(
            last_const_of(&module, "_start", "x"),
            Some(Const::int(2, Ty::I64))
        );

        let (module, _, _) =
            fold_only("(fn _start () void (let (x i64) (i64.sar -8 65)) (sys.exit x))");
        let expected =
            interp::eval("i64.sar", &[interp::Value::I64(-8), interp::Value::I64(65)]).unwrap();
        assert_eq!(expected, interp::Value::I64(-4));
        assert_eq!(
            last_const_of(&module, "_start", "x"),
            Some(Const::int(-4, Ty::I64))
        );
    }

    #[test]
    fn const_fold_keeps_div_by_zero_and_invalidates_dst() {
        let (module, stats, sites) = fold_only(
            "(fn _start () void\n\
               (let (x i64) (i64.div 7 0))\n\
               (let (y i64) (i64.add x 1))\n\
               (sys.exit y))",
        );
        assert_eq!(stats.const_fold, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        let text = dump(&module);
        assert!(text.contains("builtin i64.div (i64 7, i64 0)"), "{text}");
        assert!(text.contains("builtin i64.add ($"), "{text}");
        assert_eq!(last_const_of(&module, "_start", "x"), None);
        assert_eq!(last_const_of(&module, "_start", "y"), None);
    }

    #[test]
    fn const_fold_keeps_div_overflow_min_by_minus_one() {
        assert!(matches!(
            interp::eval(
                "i64.div",
                &[interp::Value::I64(i64::MIN), interp::Value::I64(-1)]
            ),
            Err(interp::ModelError::Trap(interp::Trap::DivOverflow))
        ));
        let (module, stats, _) = fold_only(
            "(fn _start () void\n\
               (let (m i64) (i64.sub -9223372036854775807 1))\n\
               (let (q i64) (i64.div m -1))\n\
               (sys.exit q))",
        );
        assert_eq!(stats.const_fold, 1, "{}", dump(&module));
        assert_eq!(
            last_const_of(&module, "_start", "m"),
            Some(Const::int(i64::MIN, Ty::I64))
        );
        assert_eq!(last_const_of(&module, "_start", "q"), None);
        assert!(
            dump(&module).contains("builtin i64.div ("),
            "{}",
            dump(&module)
        );
    }

    #[test]
    fn const_fold_non_ssa_reassignment_uses_old_then_new_value() {
        let (module, stats, _) = fold_only(
            "(fn _start () void\n\
               (let (x i64) 4)\n\
               (set x (i64.add x 3))\n\
               (let (y i64) (i64.add x 1))\n\
               (sys.exit y))",
        );
        assert_eq!(stats.const_fold, 2, "{}", dump(&module));
        assert_eq!(
            last_const_of(&module, "_start", "x"),
            Some(Const::int(7, Ty::I64))
        );
        assert_eq!(
            last_const_of(&module, "_start", "y"),
            Some(Const::int(8, Ty::I64))
        );
    }

    #[test]
    fn const_fold_known_resets_on_unknown_assign_and_copy_propagates() {
        let (module, stats, _) = fold_only(
            "(fn id ((v i64)) i64 (ret v))\n\
             (fn _start () void\n\
               (let (a i64) 5)\n\
               (let (b i64) a)\n\
               (let (c i64) (i64.add b 1))\n\
               (set a (call id 9))\n\
               (let (d i64) (i64.add a 1))\n\
               (sys.exit (i64.add c d)))",
        );
        // `b = Copy(a)` переносит 5, `c = b + 1` даёт 6; после `a = call` и
        // `d = a + 1`, и финальный `c + d` не сворачиваются.
        assert_eq!(stats.const_fold, 1, "{}", dump(&module));
        assert_eq!(
            last_const_of(&module, "_start", "c"),
            Some(Const::int(6, Ty::I64))
        );
        assert_eq!(last_const_of(&module, "_start", "d"), None);
    }

    #[test]
    fn const_fold_does_not_cross_block_boundary() {
        let (module, stats, _) = fold_only(
            "(fn f ((n i64)) i64\n\
               (let (x i64) 0)\n\
               (if (i64.eq n 0)\n\
                 (set x 1)\n\
                 (else (set x 2)))\n\
               (ret (i64.add x 1)))\n\
             (fn _start () void (sys.exit (call f 0)))",
        );
        assert_eq!(stats.const_fold, 0, "{}", dump(&module));
        let text = dump(&module);
        assert!(text.contains("builtin i64.add ($"), "{text}");
        assert!(text.contains("builtin i64.eq ($"), "{text}");
    }

    #[test]
    fn const_fold_ignores_non_whitelisted_ops() {
        let (module, stats, _) = fold_only(
            "(fn _start () void\n\
               (let (x i64) (str.len \"abc\"))\n\
               (let (y f64) (f64.add 1.0 2.0))\n\
               (sys.exit (i64.add x (f64.to_i64 y))))",
        );
        assert_eq!(stats.const_fold, 0, "{}", dump(&module));
        let text = dump(&module);
        assert!(text.contains("builtin str.len"), "{text}");
        assert!(text.contains("builtin f64.add"), "{text}");
        assert!(text.contains("builtin f64.to_i64"), "{text}");
    }

    // ---------- algebraic_simplification (E62-02b) ----------

    fn algebraic_only(src: &str) -> (Module, Stats, Vec<PassSite>) {
        let mut module = module_raw(src);
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            for f in &mut module.fns {
                algebraic_simplify(f, &mut stats, &mut log);
            }
        }
        verify(&module, target::active()).expect("verify после algebraic_simplification");
        assert_eq!(sites.len(), stats.algebraic, "sites != stats.algebraic");
        (module, stats, sites)
    }

    fn slot_id_of(module: &Module, fn_name: &str, slot_name: &str) -> SlotId {
        let f = module
            .fns
            .iter()
            .find(|f| f.name == fn_name)
            .unwrap_or_else(|| panic!("нет функции {fn_name}"));
        f.slots
            .iter()
            .find(|s| s.name == slot_name)
            .unwrap_or_else(|| panic!("нет слота {slot_name}"))
            .id
    }

    fn rvalue_of(module: &Module, fn_name: &str, slot_name: &str) -> Option<Rvalue> {
        let f = module
            .fns
            .iter()
            .find(|f| f.name == fn_name)
            .unwrap_or_else(|| panic!("нет функции {fn_name}"));
        let slot = f
            .slots
            .iter()
            .find(|s| s.name == slot_name)
            .unwrap_or_else(|| panic!("нет слота {slot_name}"));
        let mut found = None;
        for block in &f.blocks {
            for inst in &block.insts {
                if let InstKind::Assign { dst, value } = &inst.kind {
                    if *dst == slot.id {
                        found = Some(value.clone());
                    }
                }
            }
        }
        found
    }

    #[test]
    fn algebraic_rewrites_each_identity_rule() {
        let (module, stats, sites) = algebraic_only(
            "(fn f ((n i64)) i64\n\
               (let (a i64) (i64.add n 0))\n\
               (let (b i64) (i64.add 0 n))\n\
               (let (c i64) (i64.sub n 0))\n\
               (let (d i64) (i64.mul n 1))\n\
               (let (e i64) (i64.mul 1 n))\n\
               (let (g i64) (i64.or n 0))\n\
               (let (h i64) (i64.xor 0 n))\n\
               (let (j i64) (i64.and n -1))\n\
               (let (k i64) (i64.and -1 n))\n\
               (let (l i64) (i64.shl n 0))\n\
               (let (m i64) (i64.shr n 0))\n\
               (let (o i64) (i64.sar n 0))\n\
               (let (q i64) (i64.div n 1))\n\
               (let (r i64) (i64.rem n 1))\n\
               (ret r))\n\
             (fn _start () void (sys.exit (call f 7)))",
        );
        assert_eq!(stats.algebraic, 14, "{}", dump(&module));
        assert_eq!(sites.len(), 14);
        assert!(sites.iter().all(|site| site.pass == PASS_ALGEBRAIC));
        assert!(sites.iter().all(|site| site.function == "f"));
        let n = slot_id_of(&module, "f", "n");
        for name in [
            "a", "b", "c", "d", "e", "g", "h", "j", "k", "l", "m", "o", "q",
        ] {
            assert_eq!(
                rvalue_of(&module, "f", name),
                Some(Rvalue::Copy(n)),
                "слот {name}: {}",
                dump(&module)
            );
        }
        assert_eq!(
            rvalue_of(&module, "f", "r"),
            Some(Rvalue::Const(Const::int(0, Ty::I64)))
        );
    }

    #[test]
    fn algebraic_keeps_non_identity_forms() {
        let (module, stats, sites) = algebraic_only(
            "(fn f ((n i64)) i64\n\
               (let (a i64) (i64.sub 0 n))\n\
               (let (b i64) (i64.mul n 0))\n\
               (let (c i64) (i64.add n 2))\n\
               (let (d i64) (i64.mul n 2))\n\
               (let (e i64) (i64.shr n 1))\n\
               (let (g i64) (i64.rem n 2))\n\
               (let (h i64) (i64.rem n 0))\n\
               (let (j i64) (i64.and n 0))\n\
               (let (k i64) (i64.div n 0))\n\
               (ret (i64.add a (i64.add b (i64.add c (i64.add d (i64.add e (i64.add g (i64.add h (i64.add j k))))))))))\n\
             (fn _start () void (sys.exit (call f 1)))",
        );
        assert_eq!(stats.algebraic, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        let text = dump(&module);
        for name in ["a", "b", "c", "d", "e", "g", "h", "j", "k"] {
            assert!(
                matches!(rvalue_of(&module, "f", name), Some(Rvalue::Builtin { .. })),
                "слот {name} не должен упрощаться:\n{text}"
            );
        }
        assert!(text.contains("builtin i64.sub"), "{text}");
        assert!(text.contains("builtin i64.mul"), "{text}");
        assert!(text.contains("builtin i64.rem"), "{text}");
        assert!(text.contains("builtin i64.div"), "{text}");
    }

    #[test]
    fn algebraic_rewrites_constant_operands() {
        let (module, stats, _) = algebraic_only(
            "(fn _start () void\n\
               (let (x i64) (i64.add 5 0))\n\
               (let (y i64) (i64.mul 1 9))\n\
               (let (z i64) (i64.sub 7 0))\n\
               (sys.exit (i64.add x (i64.add y z))))",
        );
        assert_eq!(stats.algebraic, 3, "{}", dump(&module));
        assert_eq!(
            rvalue_of(&module, "_start", "x"),
            Some(Rvalue::Const(Const::int(5, Ty::I64)))
        );
        assert_eq!(
            rvalue_of(&module, "_start", "y"),
            Some(Rvalue::Const(Const::int(9, Ty::I64)))
        );
        assert_eq!(
            rvalue_of(&module, "_start", "z"),
            Some(Rvalue::Const(Const::int(7, Ty::I64)))
        );
    }

    #[test]
    fn algebraic_min_div_and_rem_by_one() {
        let (module, stats, _) = algebraic_only(
            "(fn _start () void\n\
               (let (m i64) (i64.sub -9223372036854775807 1))\n\
               (let (q i64) (i64.div m 1))\n\
               (let (r i64) (i64.rem m 1))\n\
               (sys.exit (i64.add q r)))",
        );
        assert_eq!(stats.algebraic, 2, "{}", dump(&module));
        let m = slot_id_of(&module, "_start", "m");
        assert_eq!(rvalue_of(&module, "_start", "q"), Some(Rvalue::Copy(m)));
        assert_eq!(
            rvalue_of(&module, "_start", "r"),
            Some(Rvalue::Const(Const::int(0, Ty::I64)))
        );

        // `MIN / -1` (trap) и `MIN / 0` (trap) обязаны остаться `Builtin`.
        let (module, stats, _) = algebraic_only(
            "(fn _start () void\n\
               (let (m i64) (i64.sub -9223372036854775807 1))\n\
               (let (q i64) (i64.div m -1))\n\
               (let (r i64) (i64.div m 0))\n\
               (sys.exit (i64.add q r)))",
        );
        assert_eq!(stats.algebraic, 0, "{}", dump(&module));
        assert!(
            dump(&module).contains("builtin i64.div"),
            "{}",
            dump(&module)
        );
    }

    #[test]
    fn algebraic_self_copy_passes_verify() {
        let (module, stats, _) = algebraic_only(
            "(fn f ((v i64)) i64\n\
               (let (x i64) v)\n\
               (set x (i64.add x 0))\n\
               (ret x))\n\
             (fn _start () void (sys.exit (call f 5)))",
        );
        assert_eq!(stats.algebraic, 1, "{}", dump(&module));
        let x = slot_id_of(&module, "f", "x");
        assert_eq!(
            rvalue_of(&module, "f", "x"),
            Some(Rvalue::Copy(x)),
            "{}",
            dump(&module)
        );
    }

    // ---------- copy_propagation (E62-03a) ----------

    fn copy_prop_only(src: &str) -> (Module, Stats, Vec<PassSite>) {
        let src = format!("{src}\n(fn _start () void (sys.exit 0))");
        let mut module = module_raw(&src);
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            for f in &mut module.fns {
                copy_propagation(f, &mut stats, &mut log);
            }
        }
        verify(&module, target::active()).expect("verify после copy_propagation");
        assert_eq!(sites.len(), stats.copy_prop, "sites != stats.copy_prop");
        (module, stats, sites)
    }

    #[test]
    fn copy_prop_basic_substitution_and_site_span() {
        let (module, stats, sites) = copy_prop_only(
            "(fn f ((b i64)) i64\n\
               (let (a i64) b)\n\
               (let (c i64) (i64.add a 1))\n\
               (ret c))",
        );
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].function, "f");
        assert_eq!(sites[0].pass, PASS_COPY_PROP);
        assert_eq!(sites[0].span.line, 3, "{:?}", sites[0].span);
        let b = slot_id_of(&module, "f", "b");
        assert_eq!(rvalue_of(&module, "f", "a"), Some(Rvalue::Copy(b)));
        assert_eq!(
            rvalue_of(&module, "f", "c"),
            Some(Rvalue::Builtin {
                op: "i64.add".to_string(),
                args: vec![Operand::Slot(b), Operand::Const(Const::int(1, Ty::I64))],
            }),
            "{}",
            dump(&module)
        );
    }

    #[test]
    fn copy_prop_chain_of_copies_resolves_to_root() {
        let (module, stats, sites) = copy_prop_only(
            "(fn f ((b i64)) void\n\
               (let (a i64) b)\n\
               (let (c i64) a)\n\
               (let (d i64) c))",
        );
        assert_eq!(stats.copy_prop, 2, "{}", dump(&module));
        assert_eq!(sites.len(), 2);
        for (site, line) in sites.iter().zip([3, 4]) {
            assert_eq!(site.pass, PASS_COPY_PROP);
            assert_eq!(site.function, "f");
            assert_eq!(site.span.line, line);
        }
        let b = slot_id_of(&module, "f", "b");
        assert_eq!(rvalue_of(&module, "f", "a"), Some(Rvalue::Copy(b)));
        assert_eq!(rvalue_of(&module, "f", "c"), Some(Rvalue::Copy(b)));
        assert_eq!(rvalue_of(&module, "f", "d"), Some(Rvalue::Copy(b)));
    }

    #[test]
    fn copy_prop_invalidates_value_pairs_on_write() {
        // Критический случай: `a=b; c=a; b=5; d=c` — после записи в `b`
        // инвалидация удаляет и `a→b`, и `c→b`; `d` читает `c`, а не новый `b`.
        let (module, stats, sites) = copy_prop_only(
            "(fn f ((b i64)) i64\n\
               (let (a i64) b)\n\
               (let (c i64) a)\n\
               (set b 5)\n\
               (let (d i64) c)\n\
               (ret d))",
        );
        assert_eq!(stats.copy_prop, 2, "{}", dump(&module));
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].span.line, 3);
        assert_eq!(sites[1].span.line, 6, "терминатор `ret d` → `ret c`");
        let b = slot_id_of(&module, "f", "b");
        let c = slot_id_of(&module, "f", "c");
        assert_eq!(rvalue_of(&module, "f", "a"), Some(Rvalue::Copy(b)));
        assert_eq!(rvalue_of(&module, "f", "c"), Some(Rvalue::Copy(b)));
        assert_eq!(
            rvalue_of(&module, "f", "d"),
            Some(Rvalue::Copy(c)),
            "{}",
            dump(&module)
        );
    }

    #[test]
    fn copy_prop_invalidates_key_and_refs_on_plain_set() {
        // `b=c` (Copy с другим источником) инвалидирует `a→b` по значению:
        // последующее чтение `a` не заменяется на `c`.
        let (module, stats, sites) = copy_prop_only(
            "(fn f ((b i64) (c i64)) void\n\
               (let (a i64) b)\n\
               (set b c)\n\
               (let (d i64) a))",
        );
        assert_eq!(stats.copy_prop, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        let a = slot_id_of(&module, "f", "a");
        let c = slot_id_of(&module, "f", "c");
        assert_eq!(rvalue_of(&module, "f", "b"), Some(Rvalue::Copy(c)));
        assert_eq!(rvalue_of(&module, "f", "d"), Some(Rvalue::Copy(a)));
    }

    #[test]
    fn copy_prop_self_copy_and_cycle_terminate() {
        let (module, stats, _) = copy_prop_only(
            "(fn f ((x i64)) void\n\
               (set x x)\n\
               (let (a i64) x)\n\
               (set x a))",
        );
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        let x = slot_id_of(&module, "f", "x");
        assert_eq!(rvalue_of(&module, "f", "x"), Some(Rvalue::Copy(x)));

        let (module, stats, _) = copy_prop_only(
            "(fn f ((b i64)) void\n\
               (let (a i64) b)\n\
               (set b a))",
        );
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        let b = slot_id_of(&module, "f", "b");
        assert_eq!(rvalue_of(&module, "f", "b"), Some(Rvalue::Copy(b)));

        // Прямая проверка защиты `resolve_copy` от цикла в таблице.
        let mut cyclic = BTreeMap::new();
        cyclic.insert(SlotId(0), SlotId(1));
        cyclic.insert(SlotId(1), SlotId(0));
        let root = resolve_copy(&cyclic, SlotId(0));
        assert!(root == SlotId(0) || root == SlotId(1));
    }

    #[test]
    fn copy_prop_rewrites_rhs_before_invalidating_dst() {
        // Порядок «сначала RHS по старой таблице, затем инвалидация dst», но
        // сам `dst` в RHS не подставляется: `a = i64.add a 1` остаётся с `a`,
        // а следующее чтение `a` уже НЕ заменяется на `b` — `a` инвалидирован.
        let (module, stats, sites) = copy_prop_only(
            "(fn f ((b i64)) void\n\
               (let (a i64) b)\n\
               (let (y i64) a)\n\
               (set a (i64.add a 1))\n\
               (let (z i64) a)\n\
               (let (w i64) (i64.add a 2)))",
        );
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].span.line, 3);
        let a = slot_id_of(&module, "f", "a");
        let b = slot_id_of(&module, "f", "b");
        assert_eq!(rvalue_of(&module, "f", "y"), Some(Rvalue::Copy(b)));
        assert_eq!(
            rvalue_of(&module, "f", "a"),
            Some(Rvalue::Builtin {
                op: "i64.add".to_string(),
                args: vec![Operand::Slot(a), Operand::Const(Const::int(1, Ty::I64))],
            }),
            "самоперезапись слота `a` не подставляет его корень: {}",
            dump(&module)
        );
        assert_eq!(
            rvalue_of(&module, "f", "z"),
            Some(Rvalue::Copy(a)),
            "после инвалидации `a` читается напрямую"
        );
        assert_eq!(
            rvalue_of(&module, "f", "w"),
            Some(Rvalue::Builtin {
                op: "i64.add".to_string(),
                args: vec![Operand::Slot(a), Operand::Const(Const::int(2, Ty::I64))],
            }),
            "{}",
            dump(&module)
        );
    }

    #[test]
    fn copy_prop_does_not_substitute_dst_self_overwrite() {
        // Цепочка `a = Copy(b); a = i64.add a 1; c = i64.add a 2`: первая
        // самоперезапись не меняется, вторая читает уже новый `a` (он
        // инвалидирован записью); но чтение `a` ДРУГОЙ инструкцией при живом
        // `rep[a] = b` по-прежнему заменяется на `b`.
        let (module, stats, _) = copy_prop_only(
            "(fn f ((b i64)) void\n\
               (let (a i64) b)\n\
               (let (d i64) (i64.add a 3))\n\
               (set a (i64.add a 1))\n\
               (let (c i64) (i64.add a 2)))",
        );
        let a = slot_id_of(&module, "f", "a");
        let b = slot_id_of(&module, "f", "b");
        assert_eq!(
            rvalue_of(&module, "f", "a"),
            Some(Rvalue::Builtin {
                op: "i64.add".to_string(),
                args: vec![Operand::Slot(a), Operand::Const(Const::int(1, Ty::I64))],
            }),
            "{}",
            dump(&module)
        );
        assert_eq!(
            rvalue_of(&module, "f", "c"),
            Some(Rvalue::Builtin {
                op: "i64.add".to_string(),
                args: vec![Operand::Slot(a), Operand::Const(Const::int(2, Ty::I64))],
            }),
            "{}",
            dump(&module)
        );

        // Контроль: `d` пишется, а читается `a` (живой `rep[a] = b`, `a != d`),
        // поэтому чтение `a` подставляется в `b`; счётчик сайтов ненулевой.
        assert_eq!(
            rvalue_of(&module, "f", "d"),
            Some(Rvalue::Builtin {
                op: "i64.add".to_string(),
                args: vec![Operand::Slot(b), Operand::Const(Const::int(3, Ty::I64))],
            }),
            "{}",
            dump(&module)
        );
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
    }

    #[test]
    fn copy_prop_rewrites_branch_and_ret_with_term_span() {
        let src = "(fn f ((b i64)) i64\n\
                   (let (a i64) b)\n\
                   (if a\n\
                     (ret 1)\n\
                     (else (ret 2))))\n\
                 (fn _start () void (sys.exit 0))";
        let mut module = module_raw(src);
        let expected_span = module.fns[0].blocks[0].term.span();
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            copy_propagation(&mut module.fns[0], &mut stats, &mut log);
        }
        verify(&module, target::active()).expect("verify после copy_propagation");
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].span, expected_span);
        let b = slot_id_of(&module, "f", "b");
        match &module.fns[0].blocks[0].term {
            Term::Branch { cond, .. } => assert_eq!(*cond, Operand::Slot(b)),
            other => panic!("ожидался Branch: {other:?}"),
        }

        let src = "(fn f ((b i64)) i64\n\
                   (let (a i64) b)\n\
                   (ret a))\n\
                 (fn _start () void (sys.exit 0))";
        let mut module = module_raw(src);
        let expected_span = module.fns[0].blocks[0].term.span();
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            copy_propagation(&mut module.fns[0], &mut stats, &mut log);
        }
        verify(&module, target::active()).expect("verify после copy_propagation");
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].span, expected_span);
        let b = slot_id_of(&module, "f", "b");
        assert_eq!(
            module.fns[0].blocks[0].term,
            Term::Ret {
                value: Some(Operand::Slot(b)),
                span: expected_span,
            }
        );
    }

    #[test]
    fn copy_prop_rewrites_eval_args_without_touching_rep() {
        let (module, stats, sites) = copy_prop_only(
            "(fn g ((v i64)) void (print.i64 v))\n\
             (fn f ((b i64)) void\n\
               (let (a i64) b)\n\
               (call g a)\n\
               (print.i64 a)\n\
               (let (c i64) a)\n\
               (sys.exit 0))",
        );
        assert_eq!(stats.copy_prop, 3, "{}", dump(&module));
        assert_eq!(sites.len(), 3);
        let b = slot_id_of(&module, "f", "b");
        let f = module.fns.iter().find(|f| f.name == "f").unwrap();
        let mut saw_call = false;
        let mut saw_print = false;
        for block in &f.blocks {
            for inst in &block.insts {
                if let InstKind::Eval { value } = &inst.kind {
                    match value {
                        Rvalue::Call { callee, args } if callee == "g" => {
                            saw_call = true;
                            assert_eq!(args, &vec![Operand::Slot(b)]);
                        }
                        Rvalue::Builtin { op, args } if op == "print.i64" => {
                            saw_print = true;
                            assert_eq!(args, &vec![Operand::Slot(b)]);
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(saw_call && saw_print, "{}", dump(&module));
        // `Eval` не создаёт записей `rep`: `a→b` переживает `call`/`print`.
        assert_eq!(rvalue_of(&module, "f", "c"), Some(Rvalue::Copy(b)));
    }

    #[test]
    fn copy_prop_table_does_not_cross_block_boundary() {
        let (module, stats, sites) = copy_prop_only(
            "(fn f ((b i64)) i64\n\
               (let (a i64) b)\n\
               (if a\n\
                 (let (c i64) a)\n\
                 (else (let (d i64) a)))\n\
               (ret 0))",
        );
        assert!(module.fns[0].blocks.len() > 1, "{}", dump(&module));
        assert_eq!(stats.copy_prop, 1, "{}", dump(&module));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].span.line, 3);
        let a = slot_id_of(&module, "f", "a");
        assert_eq!(rvalue_of(&module, "f", "c"), Some(Rvalue::Copy(a)));
        assert_eq!(rvalue_of(&module, "f", "d"), Some(Rvalue::Copy(a)));
    }

    #[test]
    fn copy_prop_type_guard_rejects_other_type() {
        let mut rep = BTreeMap::new();
        rep.insert(SlotId(0), SlotId(1));
        let mixed = [Ty::I64, Ty::Ptr];
        assert_eq!(subst_slot(SlotId(0), &rep, &mixed, None), None);
        assert_eq!(
            subst_operand_op(&Operand::Slot(SlotId(0)), &rep, &mixed, None),
            None
        );
        let same = [Ty::I64, Ty::I64];
        assert_eq!(subst_slot(SlotId(0), &rep, &same, None), Some(SlotId(1)));
        assert_eq!(
            subst_operand_op(&Operand::Slot(SlotId(0)), &rep, &same, None),
            Some(Operand::Slot(SlotId(1)))
        );
        assert_eq!(
            subst_operand_op(&Operand::Slot(SlotId(0)), &rep, &same, Some(SlotId(0))),
            None,
            "исключённый слот не подставляется"
        );
        assert_eq!(
            subst_operand_op(&Operand::Const(Const::int(1, Ty::I64)), &rep, &same, None),
            None
        );
    }

    // ---------- dead_code_elimination (E62-03b) ----------

    fn dce_only(src: &str) -> (Module, Stats, Vec<PassSite>) {
        let src = format!("{src}\n(fn _start () void (sys.exit 0))");
        let mut module = module_raw(&src);
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            for f in &mut module.fns {
                dead_code_elimination(f, &mut stats, &mut log);
            }
        }
        verify(&module, target::active()).expect("verify после dead_code_elimination");
        assert_eq!(sites.len(), stats.dce, "sites != stats.dce");
        (module, stats, sites)
    }

    fn assign_span(module: &Module, fn_name: &str, slot_name: &str) -> Span {
        let f = module
            .fns
            .iter()
            .find(|f| f.name == fn_name)
            .unwrap_or_else(|| panic!("нет функции {fn_name}"));
        let id = f
            .slots
            .iter()
            .find(|s| s.name == slot_name)
            .unwrap_or_else(|| panic!("нет слота {slot_name}"))
            .id;
        let mut found = None;
        for block in &f.blocks {
            for inst in &block.insts {
                if let InstKind::Assign { dst, .. } = &inst.kind {
                    if *dst == id {
                        found = Some(inst.span);
                    }
                }
            }
        }
        found.unwrap_or_else(|| panic!("нет Assign для {slot_name}"))
    }

    #[test]
    fn dce_cascade_removes_chain_in_one_call_with_exact_spans() {
        const SRC: &str = "(fn f ((x i64)) i64\n\
            (let (a i64) (i64.add x 1))\n\
            (let (b i64) (i64.mul a 2))\n\
            (let (c i64) b)\n\
            (ret 7))";
        let raw = module_raw(&format!("{SRC}\n(fn _start () void (sys.exit 0))"));
        let span_a = assign_span(&raw, "f", "a");
        let span_b = assign_span(&raw, "f", "b");
        let span_c = assign_span(&raw, "f", "c");

        let (module, stats, sites) = dce_only(SRC);
        assert_eq!(stats.dce, 3, "{}", dump(&module));
        assert_eq!(sites.len(), 3);
        // Раунды: сначала `c`, затем `b`, затем `a`; порядок детерминирован.
        assert_eq!(sites[0].span, span_c);
        assert_eq!(sites[1].span, span_b);
        assert_eq!(sites[2].span, span_a);
        for site in &sites {
            assert_eq!(site.function, "f");
            assert_eq!(site.pass, PASS_DCE);
        }
        for name in ["a", "b", "c"] {
            assert_eq!(
                rvalue_of(&module, "f", name),
                None,
                "{name} должна быть удалена: {}",
                dump(&module)
            );
        }
        let text = dump(&module);
        assert!(!text.contains("builtin i64.add"), "{text}");
        assert!(!text.contains("builtin i64.mul"), "{text}");
    }

    #[test]
    fn dce_keeps_live_slots_in_assign_eval_branch_and_ret() {
        const SRC: &str = "(fn id ((v i64)) i64 (ret v))\n\
            (fn assign ((x i64)) i64\n\
              (let (a i64) (i64.add x 1))\n\
              (let (b i64) (i64.add a 2))\n\
              (let (c i64) (call id b))\n\
              (ret c))\n\
            (fn eval_use ((x i64)) i64\n\
              (let (a i64) (i64.add x 1))\n\
              (print.i64 a)\n\
              (ret 0))\n\
            (fn branch_use ((x i64)) i64\n\
              (let (a i64) (i64.add x 1))\n\
              (if a (ret 1) (else (ret 2))))\n\
            (fn ret_use ((x i64)) i64\n\
              (let (a i64) (i64.add x 1))\n\
              (ret a))";
        let (module, stats, sites) = dce_only(SRC);
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        for (func, slot) in [
            ("assign", "a"),
            ("assign", "b"),
            ("assign", "c"),
            ("eval_use", "a"),
            ("branch_use", "a"),
            ("ret_use", "a"),
        ] {
            assert!(
                rvalue_of(&module, func, slot).is_some(),
                "{func}.{slot} удалена, а слот живой: {}",
                dump(&module)
            );
        }
    }

    #[test]
    fn dce_keeps_slot_used_by_select_arm() {
        let src = "(fn f ((x i64)) i64\n\
            (let (a i64) (i64.add x 1))\n\
            (let (b i64) (i64.add x 2))\n\
            (ret b))\n\
            (fn _start () void (sys.exit 0))";
        let mut module = module_raw(src);
        let a = slot_id_of(&module, "f", "a");
        let x = slot_id_of(&module, "f", "x");
        let b = slot_id_of(&module, "f", "b");
        let f = module.fns.iter_mut().find(|f| f.name == "f").unwrap();
        let mut saw_select = false;
        for block in &mut f.blocks {
            for inst in &mut block.insts {
                if let InstKind::Assign { dst, value } = &mut inst.kind {
                    if *dst == b {
                        *value = Rvalue::Select {
                            cond: Operand::Slot(x),
                            then_value: Operand::Slot(a),
                            else_value: Operand::Slot(x),
                        };
                        saw_select = true;
                    }
                }
            }
        }
        assert!(saw_select);
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            for f in &mut module.fns {
                dead_code_elimination(f, &mut stats, &mut log);
            }
        }
        verify(&module, target::active()).expect("verify после dead_code_elimination");
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        assert!(rvalue_of(&module, "f", "a").is_some(), "{}", dump(&module));
        assert!(matches!(
            rvalue_of(&module, "f", "b"),
            Some(Rvalue::Select { .. })
        ));
    }

    #[test]
    fn dce_keeps_slot_used_in_other_basic_block() {
        let (module, stats, sites) = dce_only(
            "(fn f ((x i64)) i64\n\
               (let (a i64) (i64.add x 1))\n\
               (if (i64.lt x 0)\n\
                 (ret a)\n\
                 (else (ret a))))",
        );
        let f = module.fns.iter().find(|f| f.name == "f").unwrap();
        assert!(f.blocks.len() > 1, "{}", dump(&module));
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        assert!(rvalue_of(&module, "f", "a").is_some(), "{}", dump(&module));
    }

    #[test]
    fn dce_removes_pure_assigns_including_select_and_muladd() {
        let src = "(fn f ((x i64)) i64\n\
            (let (s i64) (i64.add x 2))\n\
            (let (m i64) (i64.mul x 3))\n\
            (ret 0))\n\
            (fn _start () void (sys.exit 0))";
        let mut module = module_raw(src);
        let x = slot_id_of(&module, "f", "x");
        let s = slot_id_of(&module, "f", "s");
        let m = slot_id_of(&module, "f", "m");
        let f = module.fns.iter_mut().find(|f| f.name == "f").unwrap();
        for block in &mut f.blocks {
            for inst in &mut block.insts {
                if let InstKind::Assign { dst, value } = &mut inst.kind {
                    if *dst == s {
                        *value = Rvalue::Select {
                            cond: Operand::Slot(x),
                            then_value: Operand::Const(Const::int(1, Ty::I64)),
                            else_value: Operand::Slot(x),
                        };
                    }
                    if *dst == m {
                        *value = Rvalue::MulAddConst {
                            x: Operand::Slot(x),
                            mul: 3,
                            add: 1,
                        };
                    }
                }
            }
        }
        let mut stats = Stats::default();
        let mut sites = Vec::new();
        {
            let mut log = PassLog::new(Some(&mut sites));
            for f in &mut module.fns {
                dead_code_elimination(f, &mut stats, &mut log);
            }
        }
        verify(&module, target::active()).expect("verify после dead_code_elimination");
        assert_eq!(stats.dce, 2, "{}", dump(&module));
        assert_eq!(sites.len(), 2);
        assert!(sites.iter().all(|site| site.pass == PASS_DCE));
        assert_eq!(rvalue_of(&module, "f", "s"), None);
        assert_eq!(rvalue_of(&module, "f", "m"), None);
    }

    #[test]
    fn dce_removes_dead_const_copy_and_arithmetic() {
        let (module, stats, sites) = dce_only(
            "(fn f ((x i64)) i64\n\
               (let (a i64) 5)\n\
               (let (b i64) x)\n\
               (let (c i64) (i64.mul x 2))\n\
               (ret 0))",
        );
        assert_eq!(stats.dce, 3, "{}", dump(&module));
        assert_eq!(sites.len(), 3);
        for (site, line) in sites.iter().zip([2, 3, 4]) {
            assert_eq!(site.pass, PASS_DCE);
            assert_eq!(site.function, "f");
            assert_eq!(site.span.line, line);
        }
        for name in ["a", "b", "c"] {
            assert_eq!(rvalue_of(&module, "f", name), None, "{}", dump(&module));
        }
    }

    #[test]
    fn dce_keeps_div_rem_and_load_alloc_and_call_spawn() {
        // div/rem (включая константный `x / 1` и `x / 0`), avx.div_ps.
        let (module, stats, sites) = dce_only(
            "(fn f ((x i64) (y i64) (p ptr)) i64\n\
               (let (q i64) (i64.div x y))\n\
               (let (r i64) (i64.rem x y))\n\
               (let (q1 i64) (i64.div x 1))\n\
               (let (r1 i64) (i64.rem x 1))\n\
               (let (q0 i64) (i64.div x 0))\n\
               (ret 0))",
        );
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        for name in ["q", "r", "q1", "r1", "q0"] {
            assert!(
                rvalue_of(&module, "f", name).is_some(),
                "div/rem {name} нельзя удалять: {}",
                dump(&module)
            );
        }

        let (module, stats, _) = dce_only(
            "(fn f ((p ptr)) i64\n\
               (let (a vec8f) (avx.broadcast_ss (i64.to_f32 1)))\n\
               (let (b vec8f) (avx.div_ps a a))\n\
               (ret 0))",
        );
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(
            rvalue_of(&module, "f", "b").is_some(),
            "avx.div_ps нельзя удалять: {}",
            dump(&module)
        );

        // load.i64 и alloc_aligned не удаляются.
        let (module, stats, _) = dce_only(
            "(fn f ((p ptr)) i64\n\
               (let (a i64) (load.i64 p 0))\n\
               (let (buf ptr) (alloc_aligned 64 64))\n\
               (ret 0))",
        );
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(rvalue_of(&module, "f", "a").is_some(), "{}", dump(&module));
        assert!(
            rvalue_of(&module, "f", "buf").is_some(),
            "{}",
            dump(&module)
        );

        // Rvalue::Call и Rvalue::Spawn в Assign с неиспользуемым dst остаются.
        let (module, stats, _) = dce_only(
            "(fn id ((v i64)) i64 (ret v))\n\
             (fn worker ((arg ptr)) void (ret))\n\
             (fn f ((x i64)) i64\n\
               (let (r i64) (call id x))\n\
               (let (buf ptr) (alloc_aligned 128 64))\n\
               (let (st ptr) (ptr.add buf 64))\n\
               (let (sp i64) (thread.spawn worker st buf))\n\
               (ret 0))",
        );
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(
            matches!(rvalue_of(&module, "f", "r"), Some(Rvalue::Call { .. })),
            "{}",
            dump(&module)
        );
        assert!(
            matches!(rvalue_of(&module, "f", "sp"), Some(Rvalue::Spawn { .. })),
            "{}",
            dump(&module)
        );
    }

    #[test]
    fn dce_never_removes_eval_with_pure_builtin() {
        // `cpu.pause` — void-builtin, проходящий предикат чистоты, но `Eval`
        // не удаляется никогда.
        let (module, stats, sites) = dce_only(
            "(fn f () i64\n\
               (cpu.pause)\n\
               (ret 0))",
        );
        assert_eq!(stats.dce, 0, "{}", dump(&module));
        assert!(sites.is_empty());
        let f = module.fns.iter().find(|f| f.name == "f").unwrap();
        let mut saw_eval = false;
        for block in &f.blocks {
            for inst in &block.insts {
                if let InstKind::Eval { value } = &inst.kind {
                    if matches!(value, Rvalue::Builtin { op, .. } if op.as_str() == "cpu.pause") {
                        assert!(is_dce_removable_rvalue(value));
                        saw_eval = true;
                    }
                }
            }
        }
        assert!(
            saw_eval,
            "Eval cpu.pause должна остаться: {}",
            dump(&module)
        );
    }
}
