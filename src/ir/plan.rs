//! Планирование автовекторизации на типизированном IR (этап 58, E58-05).
//!
//! Анализ цикла (`ir::loops`) отдаёт [`LoopInfo`], а этот модуль проверяет
//! тело по правилам прежнего AST-векторизатора и выбирает стратегию под
//! профиль цели:
//!
//! * `applied_elementwise` — поэлементные циклы (стратегия `avx_256`);
//! * `applied_masked` — ветвления через маски (`masked`);
//! * `applied_reduction` — редукция сумм f64/f32 под `--vec-reduce`
//!   (`reduction`, 4 независимых аккумулятора);
//! * 9 причин отказа `rejected_*`/`unsupported_*` (`OptimizationReason`)
//!   с точными `span` исходника — теми же, что были у AST-прохода.
//!
//! Ширина вектора и допустимость `vec4d`/`vec8f` берутся из
//! [`TargetDescription`] (`vector_width_bits`), имена операций языка
//! (`avx.*`) — из `sema::builtin_sig`; новых операций и типов не вводится.
//! Валидация консервативна: сомнительный цикл отклоняется, а не
//! векторизуется.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Span, Ty};
use crate::ir::Func;
use crate::ir::inst::{ConstValue, SlotId};
use crate::ir::loops::{Access, BodyOp, LoopInfo, StmtIr, Val};
use crate::ir::types;
use crate::optnote::OptimizationReason;
use crate::target::TargetDescription;

/// Число независимых векторных аккумуляторов в редукции (`--vec-reduce`).
/// Подбирается замером b6_dot_f64 на Sandy Bridge (латентность vaddpd = 3 такта).
pub const REDUCE_ACCS: i64 = 4;

/// Параметры векторизации для скалярного типа.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Elem {
    pub scalar: Ty,
    pub vec: Ty,
    pub size: i64,
    pub lanes: i64,
    pub suffix: &'static str,
    pub bcast: &'static str,
}

/// Элемент по операции доступа к памяти (`load.f64`/`store.f64`/...).
pub fn elem_for_mem_op(op: &str) -> Option<Elem> {
    match op {
        "load.f64" | "store.f64" => Some(Elem {
            scalar: Ty::F64,
            vec: Ty::Vec4d,
            size: 8,
            lanes: 4,
            suffix: "pd",
            bcast: "avx.broadcast_sd",
        }),
        "load.f32" | "store.f32" => Some(Elem {
            scalar: Ty::F32,
            vec: Ty::Vec8f,
            size: 4,
            lanes: 8,
            suffix: "ps",
            bcast: "avx.broadcast_ss",
        }),
        _ => None,
    }
}

/// Элемент для скалярного типа с учётом ширины вектора цели (E58-05).
/// Допустимы только цели, на которых `vec4d`/`vec8f` поддержаны профилем и
/// ширина совпадает с числом ланок типа.
pub fn elem_for_scalar(scalar: Ty, target: &TargetDescription) -> Option<Elem> {
    let base = match scalar {
        Ty::F64 => Elem {
            scalar: Ty::F64,
            vec: Ty::Vec4d,
            size: 8,
            lanes: 4,
            suffix: "pd",
            bcast: "avx.broadcast_sd",
        },
        Ty::F32 => Elem {
            scalar: Ty::F32,
            vec: Ty::Vec8f,
            size: 4,
            lanes: 8,
            suffix: "ps",
            bcast: "avx.broadcast_ss",
        },
        _ => return None,
    };
    let want_bits = (base.lanes * base.size * 8) as u32;
    if target.vector_width_bits == want_bits && types::type_supported_on_target(base.vec, target) {
        Some(base)
    } else {
        None
    }
}

/// Векторный аналог скалярной float-операции.
pub fn vec_arith_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "f64.add" | "f32.add" => "avx.add",
        "f64.sub" | "f32.sub" => "avx.sub",
        "f64.mul" | "f32.mul" => "avx.mul",
        "f64.div" | "f32.div" => "avx.div",
        _ => return None,
    })
}

/// Скалярное сравнение float -> предикат `avx.cmp_<pred>_<pd|ps>`.
pub fn float_cmp_pred(op: &str) -> Option<&'static str> {
    let (ty, pred) = op.split_once('.')?;
    if !matches!(ty, "f64" | "f32") {
        return None;
    }
    match pred {
        "lt" => Some("lt"),
        "le" => Some("le"),
        "gt" => Some("gt"),
        "ge" => Some("ge"),
        "eq" => Some("eq"),
        "ne" => Some("ne"),
        _ => None,
    }
}

/// Конверсия в скалярный float-тип: имя операции -> тип результата.
pub fn conv_result_ty(op: &str) -> Option<Ty> {
    Some(match op {
        "i64.to_f64" | "f32.to_f64" => Ty::F64,
        "i64.to_f32" | "f64.to_f32" => Ty::F32,
        _ => return None,
    })
}

/// Выбранная стратегия (стабильные имена — `--opt-report`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    Elementwise,
    Masked,
    Reduction,
}

impl Strategy {
    pub fn reason(self) -> OptimizationReason {
        match self {
            Strategy::Elementwise => OptimizationReason::AppliedElementwise,
            Strategy::Masked => OptimizationReason::AppliedMasked,
            Strategy::Reduction => OptimizationReason::AppliedReduction,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Strategy::Elementwise => "avx_256",
            Strategy::Masked => "masked",
            Strategy::Reduction => "reduction",
        }
    }
}

/// Отказ с точной позицией виновного узла.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reject {
    pub reason: OptimizationReason,
    pub span: Span,
}

impl Reject {
    pub fn new(reason: OptimizationReason, span: Span) -> Self {
        Self { reason, span }
    }
}

/// Успешный план векторизации цикла.
#[derive(Clone, Debug)]
pub struct Plan {
    pub strategy: Strategy,
    pub elem: Elem,
    pub ops: Vec<BodyOp>,
    pub reduce_acc: Option<SlotId>,
    pub n_accs: i64,
    pub step: i64,
    pub applied_span: Span,
    pub loop_span: Span,
    pub ind: SlotId,
    pub init: Val,
    pub n_expr: Val,
    pub cond: Val,
    pub needs_all_ones: bool,
    pub aff: Affine,
    pub temps: BTreeSet<SlotId>,
    pub scope: BTreeMap<SlotId, Ty>,
    /// Проверялись ли пары load/store на независимость (`independent_access`):
    /// `true`, если в теле есть и загрузки, и записи (этап 51, E51-01).
    pub alias_checked: bool,
}

/// Итог планирования одного цикла.
pub enum PlanOutcome {
    Applied(Plan),
    Rejected(Reject),
    /// Цикл не кандидат и специального отказа для него нет — заметка не
    /// создаётся (как `Err(None)` AST-прохода).
    Ignored,
}

// ---------- разбор выражений IR-модели ----------

fn int_const(v: &Val) -> Option<i64> {
    match v {
        Val::Const { value, .. } => match &value.value {
            ConstValue::Int(x) => Some(*x),
            _ => None,
        },
        _ => None,
    }
}

pub fn same_expr(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Const { value: x, .. }, Val::Const { value: y, .. }) => match (&x.value, &y.value) {
            (ConstValue::Int(u), ConstValue::Int(v)) => u == v,
            (ConstValue::Float(u), ConstValue::Float(v)) => u.to_bits() == v.to_bits(),
            (ConstValue::Float32(u), ConstValue::Float32(v)) => u.to_bits() == v.to_bits(),
            (ConstValue::Str(u), ConstValue::Str(v)) => u == v,
            _ => false,
        },
        (Val::Slot { id: x, .. }, Val::Slot { id: y, .. }) => x == y,
        (
            Val::Op {
                op: xo, args: xa, ..
            },
            Val::Op {
                op: yo, args: ya, ..
            },
        ) => xo == yo && xa.len() == ya.len() && xa.iter().zip(ya).all(|(u, v)| same_expr(u, v)),
        _ => false,
    }
}

fn same_opt_expr(a: Option<&Val>, b: Option<&Val>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => same_expr(x, y),
        _ => false,
    }
}

fn expr_mentions(e: &Val, slot: SlotId) -> bool {
    match e {
        Val::Slot { id, .. } => *id == slot,
        Val::Op { args, .. } => args.iter().any(|a| expr_mentions(a, slot)),
        Val::Const { .. } => false,
    }
}

fn is_i64_expr(e: &Val, scope: &BTreeMap<SlotId, Ty>, ind: SlotId) -> bool {
    match e {
        Val::Const { value, .. } => matches!(value.value, ConstValue::Int(_)),
        Val::Slot { id, .. } => *id != ind && scope.get(id) == Some(&Ty::I64),
        Val::Op { op, args, .. } => {
            op.starts_with("i64.") && args.iter().all(|a| is_i64_expr(a, scope, ind))
        }
    }
}

fn is_nontrapping_i64_expr(e: &Val, scope: &BTreeMap<SlotId, Ty>, ind: SlotId) -> bool {
    match e {
        Val::Const { value, .. } => matches!(value.value, ConstValue::Int(_)),
        Val::Slot { id, .. } => *id != ind && scope.get(id) == Some(&Ty::I64),
        Val::Op { op, args, .. } => {
            op.starts_with("i64.")
                && !matches!(op.as_str(), "i64.div" | "i64.rem")
                && args.iter().all(|a| is_nontrapping_i64_expr(a, scope, ind))
        }
    }
}

fn conv_arg_ok(op: &str, arg: &Val, scope: &BTreeMap<SlotId, Ty>, ind: SlotId) -> bool {
    match op {
        "i64.to_f64" | "i64.to_f32" => is_nontrapping_i64_expr(arg, scope, ind),
        "f32.to_f64" => is_scalar_expr(arg, Ty::F32, scope, ind),
        "f64.to_f32" => is_scalar_expr(arg, Ty::F64, scope, ind),
        _ => false,
    }
}

fn is_scalar_expr(e: &Val, ty: Ty, scope: &BTreeMap<SlotId, Ty>, ind: SlotId) -> bool {
    match e {
        Val::Const { value, .. } => match ty {
            Ty::F64 => matches!(value.value, ConstValue::Float(_)),
            Ty::F32 => matches!(value.value, ConstValue::Float32(_)),
            _ => false,
        },
        Val::Slot { id, .. } => *id != ind && scope.get(id) == Some(&ty),
        Val::Op { op, args, .. } => {
            let prefix = match ty {
                Ty::F64 => "f64.",
                Ty::F32 => "f32.",
                _ => return false,
            };
            if op.starts_with(prefix) {
                return args.iter().all(|a| is_scalar_expr(a, ty, scope, ind));
            }
            conv_result_ty(op) == Some(ty)
                && args.len() == 1
                && conv_arg_ok(op, &args[0], scope, ind)
        }
    }
}

fn float_to_int_span(e: &Val, scalar: Ty) -> Option<Span> {
    let want = match scalar {
        Ty::F64 => "f64.to_i64",
        Ty::F32 => "f32.to_i64",
        _ => return None,
    };
    fn scan(e: &Val, want: &str) -> Option<Span> {
        match e {
            Val::Op { op, args, span } => {
                if op == want {
                    return Some(*span);
                }
                args.iter().find_map(|a| scan(a, want))
            }
            _ => None,
        }
    }
    scan(e, want)
}

fn expr_fail(e: &Val, scalar: Ty) -> Reject {
    if let Some(span) = float_to_int_span(e, scalar) {
        Reject::new(OptimizationReason::NotImplementedFloatToInt, span)
    } else {
        Reject::new(OptimizationReason::UnsupportedExpression, e.span())
    }
}

// ---------- сканы тела (порт AST-помощников) ----------

fn first_mem_op_val(e: &Val) -> Option<Elem> {
    match e {
        Val::Op { op, args, .. } => {
            elem_for_mem_op(op).or_else(|| args.iter().find_map(first_mem_op_val))
        }
        _ => None,
    }
}

fn first_mem_op(stmts: &[StmtIr]) -> Option<Elem> {
    for s in stmts {
        let hit = match s {
            StmtIr::Let { value, .. } | StmtIr::Set { value, .. } => first_mem_op_val(value),
            StmtIr::Expr { value, .. } => first_mem_op_val(value),
            StmtIr::Ret { value, .. } => value.as_ref().and_then(first_mem_op_val),
            StmtIr::If {
                cond,
                then_ops,
                else_ops,
                ..
            } => first_mem_op_val(cond)
                .or_else(|| first_mem_op(then_ops))
                .or_else(|| first_mem_op(else_ops)),
            StmtIr::While { cond, body, .. } => {
                first_mem_op_val(cond).or_else(|| first_mem_op(body))
            }
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

fn float_reduction_span(stmts: &[StmtIr], scope: &BTreeMap<SlotId, Ty>) -> Option<Span> {
    for stmt in stmts {
        match stmt {
            StmtIr::Set { dst, value, span } => {
                let Some(ty) = scope.get(dst) else {
                    continue;
                };
                let expected = match ty {
                    Ty::F64 => "f64.add",
                    Ty::F32 => "f32.add",
                    _ => continue,
                };
                if let Val::Op { op, args, .. } = value {
                    if op == expected
                        && args.len() == 2
                        && matches!(&args[0], Val::Slot { id, .. } if id == dst)
                    {
                        return Some(*span);
                    }
                }
            }
            StmtIr::If {
                then_ops, else_ops, ..
            } => {
                if let Some(span) = float_reduction_span(then_ops, scope)
                    .or_else(|| float_reduction_span(else_ops, scope))
                {
                    return Some(span);
                }
            }
            _ => {}
        }
    }
    None
}

fn has_float_reduction(stmts: &[StmtIr], scope: &BTreeMap<SlotId, Ty>) -> bool {
    float_reduction_span(stmts, scope).is_some()
}

fn find_acc_sets(
    stmts: &[StmtIr],
    scope: &BTreeMap<SlotId, Ty>,
    elem: &Elem,
    ind: SlotId,
) -> Vec<(SlotId, Span)> {
    fn push(out: &mut Vec<(SlotId, Span)>, id: SlotId, span: Span) {
        if !out.iter().any(|(n, _)| *n == id) {
            out.push((id, span));
        }
    }
    let mut out = Vec::new();
    for s in stmts {
        match s {
            StmtIr::Set { dst, span, .. }
                if *dst != ind && scope.get(dst) == Some(&elem.scalar) =>
            {
                push(&mut out, *dst, *span);
            }
            StmtIr::If {
                then_ops, else_ops, ..
            } => {
                for (n, sp) in find_acc_sets(then_ops, scope, elem, ind) {
                    push(&mut out, n, sp);
                }
                for (n, sp) in find_acc_sets(else_ops, scope, elem, ind) {
                    push(&mut out, n, sp);
                }
            }
            _ => {}
        }
    }
    out
}

fn val_is_store(e: &Val) -> Option<Span> {
    match e {
        Val::Op { op, span, .. } if op.starts_with("store.") => Some(*span),
        _ => None,
    }
}

fn has_conditional_store(stmts: &[StmtIr]) -> Option<Span> {
    fn scan(stmts: &[StmtIr], conditional: bool) -> Option<Span> {
        for stmt in stmts {
            let hit = match stmt {
                StmtIr::Expr { value, .. } if conditional => val_is_store(value),
                StmtIr::If {
                    then_ops, else_ops, ..
                } => scan(then_ops, true).or_else(|| scan(else_ops, true)),
                StmtIr::While { body, .. } => scan(body, true),
                _ => None,
            };
            if hit.is_some() {
                return hit;
            }
        }
        None
    }
    scan(stmts, false)
}

fn first_load_span(e: &Val) -> Option<Span> {
    match e {
        Val::Op { op, args, span } => {
            if op.starts_with("load.") {
                Some(*span)
            } else {
                args.iter().find_map(first_load_span)
            }
        }
        _ => None,
    }
}

fn has_conditional_load(stmts: &[StmtIr]) -> Option<Span> {
    fn scan(stmts: &[StmtIr], conditional: bool) -> Option<Span> {
        for stmt in stmts {
            let hit = match stmt {
                StmtIr::Let { value, .. } | StmtIr::Set { value, .. } => {
                    if conditional {
                        first_load_span(value)
                    } else {
                        None
                    }
                }
                StmtIr::Expr { value, .. } => {
                    if conditional {
                        first_load_span(value)
                    } else {
                        None
                    }
                }
                StmtIr::Ret { value, .. } => {
                    if conditional {
                        value.as_ref().and_then(first_load_span)
                    } else {
                        None
                    }
                }
                StmtIr::If {
                    cond,
                    then_ops,
                    else_ops,
                    ..
                } => {
                    let c = if conditional {
                        first_load_span(cond)
                    } else {
                        None
                    };
                    c.or_else(|| scan(then_ops, true))
                        .or_else(|| scan(else_ops, true))
                }
                StmtIr::While { cond, body, .. } => {
                    if conditional {
                        first_load_span(cond).or_else(|| scan(body, true))
                    } else {
                        None
                    }
                }
            };
            if hit.is_some() {
                return hit;
            }
        }
        None
    }
    scan(stmts, false)
}

fn first_int_mem_span(e: &Val) -> Option<Span> {
    match e {
        Val::Op { op, args, span } => {
            if matches!(op.as_str(), "load.i64" | "store.i64") {
                Some(*span)
            } else {
                args.iter().find_map(first_int_mem_span)
            }
        }
        _ => None,
    }
}

fn first_int_mem_stmt_span(stmts: &[StmtIr]) -> Option<Span> {
    for s in stmts {
        let hit = match s {
            StmtIr::Let { value, .. } | StmtIr::Set { value, .. } => first_int_mem_span(value),
            StmtIr::Expr { value, .. } => first_int_mem_span(value),
            StmtIr::Ret { value, .. } => value.as_ref().and_then(first_int_mem_span),
            StmtIr::If {
                cond,
                then_ops,
                else_ops,
                ..
            } => first_int_mem_span(cond)
                .or_else(|| first_int_mem_stmt_span(then_ops))
                .or_else(|| first_int_mem_stmt_span(else_ops)),
            StmtIr::While { cond, body, .. } => {
                first_int_mem_span(cond).or_else(|| first_int_mem_stmt_span(body))
            }
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

fn detect_int_elementwise_span(
    ind: SlotId,
    init: &Val,
    cond: &Val,
    stmts: &[StmtIr],
    scope: &BTreeMap<SlotId, Ty>,
) -> Option<Span> {
    let Val::Op {
        op: c_op,
        args: c_args,
        ..
    } = cond
    else {
        return None;
    };
    if c_op != "i64.lt" || c_args.len() != 2 {
        return None;
    }
    let n_expr = match &c_args[0] {
        Val::Slot { id, .. } if *id == ind => &c_args[1],
        _ => return None,
    };
    if !is_i64_expr(n_expr, scope, ind) || !is_i64_expr(init, scope, ind) {
        return None;
    }
    let Some(StmtIr::Set { dst, value, .. }) = stmts.last() else {
        return None;
    };
    if *dst != ind {
        return None;
    }
    let Val::Op {
        op: i_op,
        args: i_args,
        ..
    } = value
    else {
        return None;
    };
    let inc_ok = i_op == "i64.add"
        && i_args.len() == 2
        && match (&i_args[0], &i_args[1]) {
            (Val::Slot { id, .. }, Val::Const { value, .. })
            | (Val::Const { value, .. }, Val::Slot { id, .. }) => {
                *id == ind && matches!(&value.value, ConstValue::Int(1))
            }
            _ => false,
        };
    if !inc_ok {
        return None;
    }
    first_int_mem_stmt_span(stmts)
}

fn ops_have_if(ops: &[BodyOp]) -> bool {
    ops.iter().any(|o| matches!(o, BodyOp::IfMask { .. }))
}

// ---------- указатели и алиасинг ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtrOrigin {
    Unknown,
    Alloc {
        id: Span,
        size: Option<i64>,
        offset: Option<i64>,
    },
}

fn operand_int_const(op: &crate::ir::Operand) -> Option<i64> {
    match op {
        crate::ir::Operand::Const(c) => match &c.value {
            ConstValue::Int(v) => Some(*v),
            _ => None,
        },
        _ => None,
    }
}

fn is_let_inst(inst: &crate::ir::Inst, func: &Func, dst: SlotId) -> bool {
    let slot = &func.slots[dst.0];
    slot.kind == crate::ir::SlotKind::Local && inst.stmt_span == Some(slot.span)
}

/// Происхождение указателей функции по IR (аналог `pointer_origins` AST).
pub fn pointer_origins(func: &Func) -> BTreeMap<SlotId, PtrOrigin> {
    let mut lets: BTreeMap<SlotId, crate::ir::Inst> = BTreeMap::new();
    let mut assigned: BTreeSet<SlotId> = BTreeSet::new();
    for block in &func.blocks {
        for inst in &block.insts {
            if let crate::ir::InstKind::Assign { dst, .. } = &inst.kind {
                if func.slots.get(dst.0).map(|s| s.ty) != Some(Ty::Ptr) {
                    continue;
                }
                if is_let_inst(inst, func, *dst) {
                    lets.insert(*dst, inst.clone());
                } else {
                    assigned.insert(*dst);
                }
            }
        }
    }
    let mut names: BTreeSet<SlotId> = BTreeSet::new();
    for (i, slot) in func.slots.iter().enumerate() {
        if slot.ty == Ty::Ptr {
            names.insert(SlotId(i));
        }
    }
    let mut out = BTreeMap::new();
    for id in names {
        let origin = resolve_ptr(id, &lets, &assigned, &mut BTreeSet::new());
        out.insert(id, origin);
    }
    out
}

fn resolve_ptr(
    id: SlotId,
    lets: &BTreeMap<SlotId, crate::ir::Inst>,
    assigned: &BTreeSet<SlotId>,
    visiting: &mut BTreeSet<SlotId>,
) -> PtrOrigin {
    if assigned.contains(&id) || !visiting.insert(id) {
        return PtrOrigin::Unknown;
    }
    let origin = match lets.get(&id) {
        Some(inst) => match &inst.kind {
            crate::ir::InstKind::Assign {
                value: crate::ir::Rvalue::Copy(src),
                ..
            } => resolve_ptr(*src, lets, assigned, visiting),
            crate::ir::InstKind::Assign {
                value: crate::ir::Rvalue::Builtin { op, args },
                ..
            } => resolve_ptr_builtin(op, args, inst.span, lets, assigned, visiting),
            _ => PtrOrigin::Unknown,
        },
        None => PtrOrigin::Unknown,
    };
    visiting.remove(&id);
    origin
}

fn resolve_ptr_builtin(
    op: &str,
    args: &[crate::ir::Operand],
    span: Span,
    lets: &BTreeMap<SlotId, crate::ir::Inst>,
    assigned: &BTreeSet<SlotId>,
    visiting: &mut BTreeSet<SlotId>,
) -> PtrOrigin {
    if op == "alloc_aligned" && args.len() == 2 {
        return PtrOrigin::Alloc {
            id: span,
            size: operand_int_const(&args[0]),
            offset: Some(0),
        };
    }
    if op == "ptr.add" && args.len() == 2 {
        let delta = operand_int_const(&args[1]);
        let Some(crate::ir::Operand::Slot(src)) = args.first() else {
            return PtrOrigin::Unknown;
        };
        return match (resolve_ptr(*src, lets, assigned, visiting), delta) {
            (PtrOrigin::Alloc { id, size, offset }, Some(delta)) => PtrOrigin::Alloc {
                id,
                size,
                offset: offset.and_then(|offset| offset.checked_add(delta)),
            },
            _ => PtrOrigin::Unknown,
        };
    }
    PtrOrigin::Unknown
}

fn access_range(
    base: i64,
    coef: i64,
    res: Option<&Val>,
    init: &Val,
    n: &Val,
    size: i64,
    elem_size: i64,
) -> Option<(i128, i128)> {
    let init = int_const(init)? as i128;
    let n = int_const(n)? as i128;
    let res = match res {
        Some(e) => int_const(e)? as i128,
        None => 0,
    };
    let first = base as i128 + init * coef as i128 + res;
    let last = base as i128 + (n - 1) * coef as i128 + res;
    let start = first.min(last);
    let end = first.max(last) + elem_size as i128;
    (start >= 0 && end <= size as i128).then_some((start, end))
}

// ---------- аффинные выражения (порт AST-версии) ----------

pub type Affine = BTreeMap<SlotId, (i64, Option<Val>)>;

pub(crate) fn int_val(v: i64, span: Span) -> Val {
    Val::Const {
        value: crate::ir::Const::int(v, Ty::I64),
        span,
    }
}

fn combine_res(ra: Option<Val>, rb: Option<Val>, add: bool, span: Span) -> Option<Val> {
    match (ra, rb) {
        (None, None) => None,
        (Some(x), None) => Some(x),
        (None, Some(x)) => {
            if add {
                Some(x)
            } else {
                Some(Val::Op {
                    op: "i64.sub".to_string(),
                    args: vec![int_val(0, span), x],
                    span,
                })
            }
        }
        (Some(x), Some(y)) => Some(Val::Op {
            op: if add { "i64.add" } else { "i64.sub" }.to_string(),
            args: vec![x, y],
            span,
        }),
    }
}

fn mul_by(e: &Val, v: i64, span: Span) -> Val {
    Val::Op {
        op: "i64.mul".to_string(),
        args: vec![e.clone(), int_val(v, span)],
        span,
    }
}

pub fn affine(
    e: &Val,
    ind: SlotId,
    aff: &Affine,
    scope: &BTreeMap<SlotId, Ty>,
) -> Option<(i64, Option<Val>)> {
    match e {
        Val::Const { value, .. } => {
            if matches!(value.value, ConstValue::Int(_)) {
                Some((0, Some(e.clone())))
            } else {
                None
            }
        }
        Val::Slot { id, .. } => {
            if *id == ind {
                return Some((1, None));
            }
            if let Some(a) = aff.get(id) {
                return Some(a.clone());
            }
            if scope.get(id) == Some(&Ty::I64) {
                return Some((0, Some(e.clone())));
            }
            None
        }
        Val::Op { op, args, span } => match op.as_str() {
            "i64.add" | "i64.sub" if args.len() == 2 => {
                let (ca, ra) = affine(&args[0], ind, aff, scope)?;
                let (cb, rb) = affine(&args[1], ind, aff, scope)?;
                let c = if op == "i64.add" {
                    ca.checked_add(cb)?
                } else {
                    ca.checked_sub(cb)?
                };
                Some((c, combine_res(ra, rb, op == "i64.add", *span)))
            }
            "i64.mul" if args.len() == 2 => {
                let (ca, ra) = affine(&args[0], ind, aff, scope)?;
                let (cb, rb) = affine(&args[1], ind, aff, scope)?;
                if ca != 0 && cb != 0 {
                    return None;
                }
                if ca == 0 && cb == 0 {
                    let res = match (ra, rb) {
                        (Some(x), Some(y)) => Some(Val::Op {
                            op: "i64.mul".to_string(),
                            args: vec![x, y],
                            span: *span,
                        }),
                        _ => None,
                    };
                    return Some((0, res));
                }
                let (c, r, v) = if ca != 0 {
                    let v = int_const(&args[1])?;
                    (ca.checked_mul(v)?, ra, v)
                } else {
                    let v = int_const(&args[0])?;
                    (cb.checked_mul(v)?, rb, v)
                };
                Some((c, r.map(|x| mul_by(&x, v, *span))))
            }
            "i64.shl" if args.len() == 2 => {
                let k = int_const(&args[1])?;
                if !(0..=62).contains(&k) {
                    return None;
                }
                let (ca, ra) = affine(&args[0], ind, aff, scope)?;
                let scale = 1_i64.checked_shl(k as u32)?;
                Some((ca.checked_mul(scale)?, ra.map(|x| mul_by(&x, scale, *span))))
            }
            _ => None,
        },
    }
}

// ---------- парсер тела цикла (порт LoopParser AST-версии) ----------

#[derive(Clone, Copy, PartialEq)]
enum BranchPos {
    Top,
    Branch { depth: usize },
}

struct LoopParser<'a> {
    func: &'a Func,
    elem: Elem,
    ind: SlotId,
    scope: &'a BTreeMap<SlotId, Ty>,
    acc: Option<SlotId>,
    temps: BTreeSet<SlotId>,
    aff: Affine,
    loads: Vec<Access>,
    store_offsets: BTreeMap<SlotId, Access>,
    found_reduce: Option<SlotId>,
}

impl<'a> LoopParser<'a> {
    fn new(
        func: &'a Func,
        elem: Elem,
        ind: SlotId,
        scope: &'a BTreeMap<SlotId, Ty>,
        acc: Option<SlotId>,
    ) -> Self {
        Self {
            func,
            elem,
            ind,
            scope,
            acc,
            temps: BTreeSet::new(),
            aff: BTreeMap::new(),
            loads: Vec::new(),
            store_offsets: BTreeMap::new(),
            found_reduce: None,
        }
    }

    fn slot_ty(&self, id: SlotId) -> Ty {
        self.func.slots.get(id.0).map(|s| s.ty).unwrap_or(Ty::Void)
    }

    fn parse_ops(&mut self, stmts: &[StmtIr], pos: BranchPos) -> Result<Vec<BodyOp>, Reject> {
        let mut out = Vec::with_capacity(stmts.len());
        let mut modified: BTreeSet<SlotId> = BTreeSet::new();
        for s in stmts {
            match s {
                StmtIr::Let { dst, value, span } if self.slot_ty(*dst) == self.elem.scalar => {
                    if Some(*dst) == self.acc {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(value)?;
                    self.temps.insert(*dst);
                    if pos != BranchPos::Top && !modified.insert(*dst) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    out.push(BodyOp::LetTemp {
                        dst: *dst,
                        value: value.clone(),
                        span: *span,
                    });
                }
                StmtIr::Let { dst, value, span }
                    if self.slot_ty(*dst) == Ty::I64 && pos == BranchPos::Top =>
                {
                    let Some(a) = affine(value, self.ind, &self.aff, self.scope) else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    };
                    self.aff.insert(*dst, a);
                }
                StmtIr::Set { dst, value, span } if self.temps.contains(dst) => {
                    if pos != BranchPos::Top && !modified.insert(*dst) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(value)?;
                    out.push(BodyOp::SetTemp {
                        dst: *dst,
                        value: value.clone(),
                        span: *span,
                    });
                }
                StmtIr::Set { dst, value, span } if Some(*dst) == self.acc => {
                    if self.found_reduce.is_some()
                        || matches!(pos, BranchPos::Branch { depth } if depth > 1)
                    {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    let Val::Op {
                        op,
                        args,
                        span: vspan,
                    } = value
                    else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    };
                    let prefix = if self.elem.scalar == Ty::F64 {
                        "f64.add"
                    } else {
                        "f32.add"
                    };
                    if op != prefix || args.len() != 2 {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *vspan,
                        ));
                    }
                    if !matches!(&args[0], Val::Slot { id, .. } if *id == *dst)
                        || expr_mentions(&args[1], *dst)
                    {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(&args[1])?;
                    self.found_reduce = Some(*dst);
                    out.push(BodyOp::Reduce {
                        acc: *dst,
                        value: args[1].clone(),
                        span: *span,
                    });
                }
                StmtIr::Set {
                    dst, value, span, ..
                } if pos == BranchPos::Top && self.aff.contains_key(dst) => {
                    let Some(a) = affine(value, self.ind, &self.aff, self.scope) else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            value.span(),
                        ));
                    };
                    self.aff.insert(*dst, a);
                    let _ = span;
                }
                StmtIr::Expr { value, span } => {
                    let is_store = matches!(
                        value,
                        Val::Op { op, .. } if pos == BranchPos::Top
                            && op.starts_with("store.")
                            && elem_for_mem_op(op).map(|x| x.scalar)
                                == Some(self.elem.scalar)
                    );
                    if !is_store {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    let Val::Op {
                        args, span: vspan, ..
                    } = value
                    else {
                        unreachable!()
                    };
                    if args.len() != 3 {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *vspan,
                        ));
                    }
                    let base = match &args[0] {
                        Val::Slot { id, .. } if self.scope.get(id) == Some(&Ty::Ptr) => *id,
                        _ => {
                            return Err(Reject::new(
                                OptimizationReason::UnsupportedExpression,
                                args[0].span(),
                            ));
                        }
                    };
                    let Some((coef, res)) = affine(&args[1], self.ind, &self.aff, self.scope)
                    else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            args[1].span(),
                        ));
                    };
                    if coef != self.elem.size || self.store_offsets.contains_key(&base) {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *vspan,
                        ));
                    }
                    self.validate_value(&args[2])?;
                    self.store_offsets.insert(
                        base,
                        Access {
                            base,
                            coef,
                            res: res.clone(),
                            span: *vspan,
                        },
                    );
                    out.push(BodyOp::Store {
                        base: args[0].clone(),
                        res,
                        value: args[2].clone(),
                        span: *vspan,
                    });
                }
                StmtIr::If {
                    cond,
                    then_ops,
                    else_ops,
                    span,
                } => {
                    self.validate_mask(cond)?;
                    let depth = match pos {
                        BranchPos::Top => 1,
                        BranchPos::Branch { depth } => depth + 1,
                    };
                    let next = BranchPos::Branch { depth };
                    let t_len = then_ops.len();
                    let e_len = else_ops.len();
                    let then_parsed = self.parse_ops(then_ops, next)?;
                    let else_parsed = self.parse_ops(else_ops, next)?;
                    let then_reduces = then_parsed
                        .iter()
                        .filter(|o| matches!(o, BodyOp::Reduce { .. }))
                        .count();
                    if let Some(op) = else_parsed
                        .iter()
                        .find(|o| matches!(o, BodyOp::Reduce { .. }))
                    {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            op.span(),
                        ));
                    }
                    if then_reduces > 1 {
                        let op = then_parsed
                            .iter()
                            .filter(|o| matches!(o, BodyOp::Reduce { .. }))
                            .nth(1)
                            .map(BodyOp::span)
                            .unwrap_or(*span);
                        return Err(Reject::new(OptimizationReason::UnsupportedExpression, op));
                    }
                    if then_reduces == 1
                        && (t_len != 1
                            || e_len != 0
                            || depth != 1
                            || !matches!(then_parsed[0], BodyOp::Reduce { .. }))
                    {
                        let sp = if t_len != 1 {
                            then_ops.get(1).map(StmtIr::span).unwrap_or(*span)
                        } else if e_len != 0 {
                            else_ops.first().map(StmtIr::span).unwrap_or(*span)
                        } else if depth != 1 {
                            *span
                        } else {
                            then_parsed.first().map(BodyOp::span).unwrap_or(*span)
                        };
                        return Err(Reject::new(OptimizationReason::UnsupportedExpression, sp));
                    }
                    out.push(BodyOp::IfMask {
                        cond: cond.clone(),
                        then_ops: then_parsed,
                        else_ops: else_parsed,
                        span: *span,
                    });
                }
                _ => {
                    return Err(Reject::new(
                        OptimizationReason::UnsupportedExpression,
                        s.span(),
                    ));
                }
            }
        }
        Ok(out)
    }

    fn validate_value(&mut self, e: &Val) -> Result<(), Reject> {
        let scalar = self.elem.scalar;
        match e {
            Val::Const { value, span } => {
                let scalar_ok = match scalar {
                    Ty::F64 => matches!(value.value, ConstValue::Float(_)),
                    Ty::F32 => matches!(value.value, ConstValue::Float32(_)),
                    _ => false,
                };
                if scalar_ok {
                    Ok(())
                } else {
                    Err(expr_fail(
                        &Val::Const {
                            value: value.clone(),
                            span: *span,
                        },
                        scalar,
                    ))
                }
            }
            Val::Slot { id, span, .. } => {
                if Some(*id) != self.acc
                    && (self.temps.contains(id) || self.scope.get(id) == Some(&scalar))
                {
                    Ok(())
                } else {
                    Err(expr_fail(
                        &Val::Slot {
                            id: *id,
                            ty: self.slot_ty(*id),
                            span: *span,
                        },
                        scalar,
                    ))
                }
            }
            Val::Op { op, args, span } => {
                if vec_arith_op(op).is_some() {
                    if args.len() != 2 {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.validate_value(&args[0])?;
                    self.validate_value(&args[1])?;
                    return Ok(());
                }
                if conv_result_ty(op) == Some(scalar) {
                    if args.len() != 1 || !conv_arg_ok(op, &args[0], self.scope, self.ind) {
                        return Err(expr_fail(e, scalar));
                    }
                    return Ok(());
                }
                if op.starts_with("load.")
                    && elem_for_mem_op(op).map(|x| x.scalar) == Some(scalar)
                    && args.len() == 2
                {
                    let base = match &args[0] {
                        Val::Slot { id, .. } if self.scope.get(id) == Some(&Ty::Ptr) => *id,
                        _ => {
                            return Err(Reject::new(
                                OptimizationReason::UnsupportedExpression,
                                args[0].span(),
                            ));
                        }
                    };
                    let Some((coef, res)) = affine(&args[1], self.ind, &self.aff, self.scope)
                    else {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            args[1].span(),
                        ));
                    };
                    let off_ok = match coef {
                        0 => res.is_some(),
                        c if c == self.elem.size => true,
                        _ => false,
                    };
                    if !off_ok {
                        return Err(Reject::new(
                            OptimizationReason::UnsupportedExpression,
                            *span,
                        ));
                    }
                    self.loads.push(Access {
                        base,
                        coef,
                        res,
                        span: *span,
                    });
                    return Ok(());
                }
                Err(expr_fail(e, scalar))
            }
        }
    }

    fn validate_mask(&mut self, e: &Val) -> Result<(), Reject> {
        let Val::Op { op, args, span } = e else {
            return Err(Reject::new(
                OptimizationReason::UnsupportedExpression,
                e.span(),
            ));
        };
        if float_cmp_pred(op).is_some() {
            if args.len() != 2 {
                return Err(Reject::new(
                    OptimizationReason::UnsupportedExpression,
                    *span,
                ));
            }
            let ty_ok = (op.starts_with("f64.") && self.elem.scalar == Ty::F64)
                || (op.starts_with("f32.") && self.elem.scalar == Ty::F32);
            if !ty_ok {
                return Err(Reject::new(
                    OptimizationReason::UnsupportedExpression,
                    *span,
                ));
            }
            self.validate_value(&args[0])?;
            self.validate_value(&args[1])?;
            return Ok(());
        }
        if (op == "i64.and" || op == "i64.or") && args.len() == 2 {
            self.validate_mask(&args[0])?;
            self.validate_mask(&args[1])?;
            return Ok(());
        }
        if op == "i64.eq" && args.len() == 2 {
            if matches!(&args[1], Val::Const { value, .. } if matches!(value.value, ConstValue::Int(0)))
            {
                return self.validate_mask(&args[0]);
            }
            if matches!(&args[0], Val::Const { value, .. } if matches!(value.value, ConstValue::Int(0)))
            {
                return self.validate_mask(&args[1]);
            }
        }
        Err(Reject::new(
            OptimizationReason::UnsupportedExpression,
            *span,
        ))
    }
}

fn independent_access(
    ptrs: &BTreeMap<SlotId, PtrOrigin>,
    a: SlotId,
    ac: i64,
    ar: Option<&Val>,
    b: SlotId,
    bc: i64,
    br: Option<&Val>,
    init: &Val,
    n: &Val,
    elem: &Elem,
) -> bool {
    if let (Some(init), Some(n)) = (int_const(init), int_const(n)) {
        if init >= n {
            return true;
        }
    }
    let ao = ptrs.get(&a).unwrap_or(&PtrOrigin::Unknown);
    let bo = ptrs.get(&b).unwrap_or(&PtrOrigin::Unknown);
    let same_base = a == b
        || match (ao, bo) {
            (
                PtrOrigin::Alloc {
                    id: ai, offset: ao, ..
                },
                PtrOrigin::Alloc {
                    id: bi, offset: bo, ..
                },
            ) => ai == bi && ao.is_some() && ao == bo,
            _ => false,
        };
    if same_base {
        return ac == bc && same_opt_expr(ar, br);
    }
    if let (
        PtrOrigin::Alloc {
            id: ai,
            size: asize,
            offset: aoff,
        },
        PtrOrigin::Alloc {
            id: bi,
            offset: boff,
            ..
        },
    ) = (ao, bo)
    {
        if ai != bi {
            return true;
        }
        if let (Some(size), Some(aoff), Some(boff)) = (*asize, *aoff, *boff) {
            let arange = access_range(aoff, ac, ar, init, n, size, elem.size);
            let brange = access_range(boff, bc, br, init, n, size, elem.size);
            if let (Some((a0, a1)), Some((b0, b1))) = (arange, brange) {
                return a1 <= b0 || b1 <= a0;
            }
        }
    }
    false
}

/// Спланировать векторизацию одного цикла по его IR-модели.
pub fn plan_loop(
    func: &Func,
    info: &LoopInfo,
    target: &TargetDescription,
    vec_reduce: bool,
) -> PlanOutcome {
    let mut mid = info.stmts.clone();
    let candidate = first_mem_op(&mid).is_some() || has_float_reduction(&mid, &info.scope);
    if !candidate {
        if let Some(sp) =
            detect_int_elementwise_span(info.ind, &info.init, &info.cond, &mid, &info.scope)
        {
            return PlanOutcome::Rejected(Reject::new(
                OptimizationReason::NotImplementedIntegerElementwise,
                sp,
            ));
        }
        return PlanOutcome::Ignored;
    }
    let reject = |reason, span| PlanOutcome::Rejected(Reject::new(reason, span));

    // (while (i64.lt i N) ...)
    let Val::Op {
        op: c_op,
        args: c_args,
        span: c_span,
    } = &info.cond
    else {
        return reject(OptimizationReason::UnsupportedLoopForm, info.cond.span());
    };
    if c_op != "i64.lt" || c_args.len() != 2 {
        return reject(OptimizationReason::UnsupportedLoopForm, *c_span);
    }
    let n_expr = match &c_args[0] {
        Val::Slot { id, .. } if *id == info.ind => &c_args[1],
        _ => {
            return reject(OptimizationReason::UnsupportedLoopForm, c_args[0].span());
        }
    };
    if !is_i64_expr(n_expr, &info.scope, info.ind) {
        return reject(OptimizationReason::UnsupportedLoopForm, n_expr.span());
    }
    if !is_i64_expr(&info.init, &info.scope, info.ind) {
        return reject(OptimizationReason::UnsupportedLoopForm, info.init.span());
    }

    // Последний оператор — (set i (i64.add i 1)).
    let last_span = mid.last().map(StmtIr::span).unwrap_or(info.loop_span);
    let Some(StmtIr::Set {
        dst: s_dst,
        value: s_val,
        span: set_span,
    }) = mid.pop()
    else {
        return reject(OptimizationReason::UnsupportedLoopForm, last_span);
    };
    if s_dst != info.ind {
        return reject(OptimizationReason::UnsupportedLoopForm, set_span);
    }
    let Val::Op {
        op: i_op,
        args: i_args,
        ..
    } = &s_val
    else {
        return reject(OptimizationReason::UnsupportedLoopForm, s_val.span());
    };
    let inc_ok = i_op == "i64.add"
        && i_args.len() == 2
        && match (&i_args[0], &i_args[1]) {
            (Val::Slot { id, .. }, Val::Const { value, .. })
            | (Val::Const { value, .. }, Val::Slot { id, .. }) => {
                *id == info.ind && matches!(&value.value, ConstValue::Int(1))
            }
            _ => false,
        };
    if !inc_ok {
        return reject(OptimizationReason::UnsupportedLoopForm, s_val.span());
    }

    // Тип элемента — по первой памятной операции в теле.
    let Some(elem_base) = first_mem_op(&mid) else {
        let sp = float_reduction_span(&mid, &info.scope)
            .or_else(|| mid.first().map(StmtIr::span))
            .unwrap_or(info.loop_span);
        return reject(OptimizationReason::UnsupportedExpression, sp);
    };
    let Some(elem) = elem_for_scalar(elem_base.scalar, target) else {
        let sp = first_mem_op(&mid)
            .map(|_| {
                mid.iter()
                    .find_map(|s| match s {
                        StmtIr::Let { value, .. } | StmtIr::Set { value, .. } => {
                            first_mem_op_val(value).map(|_| value.span())
                        }
                        StmtIr::Expr { value, .. } => first_mem_op_val(value).map(|_| value.span()),
                        _ => None,
                    })
                    .unwrap_or(info.loop_span)
            })
            .unwrap_or(info.loop_span);
        return reject(OptimizationReason::UnsupportedExpression, sp);
    };

    let external_accs = find_acc_sets(&mid, &info.scope, &elem, info.ind);
    if !vec_reduce && !external_accs.is_empty() {
        let (reason, sp) = if let Some(reduction_span) = float_reduction_span(&mid, &info.scope) {
            (
                OptimizationReason::FloatReassociationDisabled,
                reduction_span,
            )
        } else {
            (OptimizationReason::ExternalAccumulator, external_accs[0].1)
        };
        return reject(reason, sp);
    }
    if let Some(sp) = has_conditional_store(&mid) {
        return reject(OptimizationReason::ConditionalStore, sp);
    }
    if let Some(sp) = has_conditional_load(&mid) {
        return reject(OptimizationReason::ConditionalLoad, sp);
    }

    let acc_candidate = if vec_reduce {
        external_accs.into_iter().next().map(|(id, _)| id)
    } else {
        None
    };

    let mut parser = LoopParser::new(func, elem, info.ind, &info.scope, acc_candidate);
    let ops = match parser.parse_ops(&mid, BranchPos::Top) {
        Ok(ops) => ops,
        Err(r) => return PlanOutcome::Rejected(r),
    };

    let ptrs = pointer_origins(func);
    for load in &parser.loads {
        for store in parser.store_offsets.values() {
            if !independent_access(
                &ptrs,
                load.base,
                load.coef,
                load.res.as_ref(),
                store.base,
                store.coef,
                store.res.as_ref(),
                &info.init,
                n_expr,
                &elem,
            ) {
                return PlanOutcome::Rejected(Reject::new(
                    OptimizationReason::PossibleAlias,
                    store.span,
                ));
            }
        }
    }
    let stores: Vec<_> = parser.store_offsets.values().collect();
    for (i, a) in stores.iter().enumerate() {
        for b in stores.iter().skip(i + 1) {
            if !independent_access(
                &ptrs,
                a.base,
                a.coef,
                a.res.as_ref(),
                b.base,
                b.coef,
                b.res.as_ref(),
                &info.init,
                n_expr,
                &elem,
            ) {
                return PlanOutcome::Rejected(Reject::new(
                    OptimizationReason::PossibleAlias,
                    b.span,
                ));
            }
        }
    }

    let has_store = ops.iter().any(|o| matches!(o, BodyOp::Store { .. }));
    let alias_checked = !parser.loads.is_empty() && !parser.store_offsets.is_empty();
    let reduce_acc = parser.found_reduce;
    let aff = parser.aff.clone();
    let temps = parser.temps.clone();
    if !has_store && reduce_acc.is_none() {
        let sp = ops.first().map(BodyOp::span).unwrap_or(info.loop_span);
        return reject(OptimizationReason::UnsupportedExpression, sp);
    }
    let strategy = if reduce_acc.is_some() {
        Strategy::Reduction
    } else if ops_have_if(&ops) {
        Strategy::Masked
    } else {
        Strategy::Elementwise
    };
    let applied_span = ops.first().map(BodyOp::span).unwrap_or(info.loop_span);
    let needs_all_ones = ops_have_if(&ops);
    let n_accs = if reduce_acc.is_some() { REDUCE_ACCS } else { 1 };
    let step = elem.lanes * n_accs;
    PlanOutcome::Applied(Plan {
        strategy,
        elem,
        ops,
        reduce_acc,
        n_accs,
        step,
        applied_span,
        loop_span: info.loop_span,
        ind: info.ind,
        init: info.init.clone(),
        n_expr: n_expr.clone(),
        cond: info.cond.clone(),
        needs_all_ones,
        aff,
        temps,
        scope: info.scope.clone(),
        alias_checked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Span;

    fn span(line: u32, col: u32) -> Span {
        Span::new(line, col)
    }

    #[test]
    fn elem_for_scalar_respects_target_width() {
        let target = crate::target::active();
        let e64 = elem_for_scalar(Ty::F64, target).expect("f64 на 256-битной цели");
        assert_eq!((e64.lanes, e64.suffix), (4, "pd"));
        let e32 = elem_for_scalar(Ty::F32, target).expect("f32 на 256-битной цели");
        assert_eq!((e32.lanes, e32.suffix), (8, "ps"));
        let mut narrow = target.clone();
        narrow.vector_width_bits = 128;
        assert!(elem_for_scalar(Ty::F64, &narrow).is_none());
        assert!(elem_for_scalar(Ty::F32, &narrow).is_none());
    }

    #[test]
    fn affine_folds_induction_scale_and_residual() {
        let ind = SlotId(0);
        let ext = SlotId(1);
        let mut scope = BTreeMap::new();
        scope.insert(ext, Ty::I64);
        let aff = BTreeMap::new();
        let s = span(3, 5);
        let e = Val::Op {
            op: "i64.mul".to_string(),
            args: vec![
                Val::Op {
                    op: "i64.add".to_string(),
                    args: vec![
                        Val::Slot {
                            id: ind,
                            ty: Ty::I64,
                            span: s,
                        },
                        Val::Slot {
                            id: ext,
                            ty: Ty::I64,
                            span: s,
                        },
                    ],
                    span: s,
                },
                Val::Const {
                    value: crate::ir::Const::int(8, Ty::I64),
                    span: s,
                },
            ],
            span: s,
        };
        let (coef, res) = affine(&e, ind, &aff, &scope).expect("аффинное выражение");
        assert_eq!(coef, 8);
        assert!(res.is_some());
        // i*i не аффинно.
        let sq = Val::Op {
            op: "i64.mul".to_string(),
            args: vec![
                Val::Slot {
                    id: ind,
                    ty: Ty::I64,
                    span: s,
                },
                Val::Slot {
                    id: ind,
                    ty: Ty::I64,
                    span: s,
                },
            ],
            span: s,
        };
        assert!(affine(&sq, ind, &aff, &scope).is_none());
    }
}
