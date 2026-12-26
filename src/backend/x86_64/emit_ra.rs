//! Новый эмиттер инструкций по [`RegAllocMap`](super::regalloc::RegAllocMap)
//! (этап 61, E61-04a).
//!
//! Операнды и результаты берутся из плана аллокации (`InstPlan`): локация —
//! регистр (включая callee-saved) либо слот кадра `[rbp+offset]`. Скретч-
//! регистры эмиттера — только `rcx`, `r11` (GPR) и `xmm14`, `xmm15` (XMM); они
//! никогда не выдаются аллокатором как домашние локации. Явные пересылки
//! `pre`/`post`/`entry` выполняются строго по порядку; изменение `rsp` — только
//! сбалансированные локальные `push`/`pop`/`sub rsp` вокруг guard-вызова.
//!
//! Кадр: `map.frame_size` байт под `rbp` (смещения `RegAllocMap` отрицательные,
//! кратны 16), ниже — сохранённые callee-saved по фиксированным адресам
//! `[rbp - frame_size - 8*(i+1)]`. Для обычной функции после `call`
//! `rsp ≡ 8 (mod 16)`, после `push rbp` — 0; для `_start` `rsp` на входе кратен
//! 16, поэтому кадр дополнительно резервирует 8 байт. В теле функции `rsp`
//! всегда кратен 16 (перед каждым `call` ABI соблюдён).

use super::{Cls, Codegen, CodegenConfig, CodegenError, cls_of, codegen_error_reason, vec_arch_op};
use crate::ast::{Span, Ty};
use crate::backend::x86_64::regalloc::{InstPlan, Location, RegAllocMap, RegId, Source, Transfer};
use crate::backend::x86_64::registers::vec_mnemonic;
use crate::ir::Func;
use crate::ir::block::Term;
use crate::ir::inst::{Const, ConstValue, Inst, InstKind, Operand, Rvalue, SlotId};
use crate::ir::liveness::{self, Liveness, LivenessOptions, ProgramPoint};
use crate::target::{self, PhysReg};

#[derive(Clone, Debug)]
enum Arg {
    Loc(Location),
    Const(Const),
}

fn align_u32(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

fn block_label(fn_index: usize, id: crate::ir::BlockId) -> String {
    format!("__ir_bb_{fn_index}_{}", id.0)
}

fn rbp_mem(off: i32) -> String {
    if off < 0 {
        format!("[rbp{off}]")
    } else {
        format!("[rbp+{off}]")
    }
}

fn is_const_zero(c: &Const) -> bool {
    match &c.value {
        ConstValue::Int(v) => *v == 0,
        ConstValue::Float(v) => v.to_bits() == 0,
        ConstValue::Float32(v) => v.to_bits() == 0,
        ConstValue::Str(_) => false,
    }
}

fn is_arg_const_zero(arg: &Arg) -> bool {
    matches!(arg, Arg::Const(c) if is_const_zero(c))
}

fn mem_width(op: &str) -> usize {
    match op {
        "load.u8" | "store.u8" => 1,
        "load.u16" | "store.u16" => 2,
        "load.u32" | "load.f32" | "store.u32" | "store.f32" => 4,
        _ => 8,
    }
}

fn is_int_bin_op(op: &str) -> bool {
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
    )
}

fn is_int_cmp_op(op: &str) -> bool {
    matches!(
        op,
        "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge"
    )
}

fn vec_cmp_imm(op: &str) -> &'static str {
    if op.ends_with("cmp_eq_ps") || op.ends_with("cmp_eq_pd") {
        ", 0"
    } else if op.ends_with("cmp_lt_ps") || op.ends_with("cmp_lt_pd") {
        ", 1"
    } else if op.ends_with("cmp_le_ps") || op.ends_with("cmp_le_pd") {
        ", 2"
    } else if op.ends_with("cmp_ne_ps") || op.ends_with("cmp_ne_pd") {
        ", 4"
    } else if op.ends_with("cmp_ge_ps") || op.ends_with("cmp_ge_pd") {
        ", 13"
    } else if op.ends_with("cmp_gt_ps") || op.ends_with("cmp_gt_pd") {
        ", 14"
    } else {
        ""
    }
}

/// Понижение `ir::Module` новым эмиттером (E61-04a).
pub(crate) fn emit_module_ra(
    module: &crate::ir::Module,
    cfg: &CodegenConfig,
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
        slots: std::collections::BTreeMap::new(),
        label_id: 0,
        buf_id: 0,
        ro_id: 0,
        buffers: Vec::new(),
        consts: Vec::new(),
        strings: Vec::new(),
        str_ids: std::collections::BTreeMap::new(),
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
        promoted: std::collections::BTreeMap::new(),
        exhausted_live: 0,
    };

    cg.emit_header_for(module.fns.iter().any(|f| f.name == "_start"));
    let opts = LivenessOptions {
        bounds_check: cfg.bounds_check,
    };
    let mut errs = Vec::new();
    for (index, f) in module.fns.iter().enumerate() {
        let live = liveness::analyze(f, opts);
        let map = crate::backend::x86_64::regalloc::allocate_with_liveness(f, &live);
        if let Err(message) = map.verify(f, &live) {
            errs.push(codegen_error_reason(
                "ir_verify_failed",
                format!("аллокация регистров не прошла проверку: {message}"),
                f.span,
            ));
            continue;
        }
        let mut emit = Emit {
            cg: &mut cg,
            func: f,
            map: &map,
            live: &live,
            fn_index: index,
            zero_slots: std::collections::BTreeSet::new(),
            zero_skip_points: std::collections::BTreeSet::new(),
            zero_add_points: std::collections::BTreeMap::new(),
            zero_vec_regs: std::collections::BTreeMap::new(),
            skip_points: std::collections::BTreeSet::new(),
            parity_points: std::collections::BTreeMap::new(),
            branch_fuse: std::collections::BTreeMap::new(),
            mask_cmp_points: std::collections::BTreeMap::new(),
            fold_skips: std::collections::BTreeSet::new(),
            mem_addrs: std::collections::BTreeMap::new(),
            folded_loads: std::collections::BTreeMap::new(),
        };
        if let Err(e) = emit.run() {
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

struct Emit<'a> {
    cg: &'a mut Codegen,
    func: &'a Func,
    map: &'a RegAllocMap,
    live: &'a Liveness,
    fn_index: usize,
    /// Слоты, доказуемо равные нулю (константа/копия/конверсия нуля).
    zero_slots: std::collections::BTreeSet<SlotId>,
    /// Точки-инициализации нулевого аккумулятора — пропускаются (заменяются
    /// общим нулевым вектором в прологе).
    zero_skip_points: std::collections::BTreeSet<ProgramPoint>,
    /// Точки первого сложения нулевого аккумулятора: `acc = add(acc, X)`
    /// понижается как `add(zero_reg, X)`.
    zero_add_points: std::collections::BTreeMap<ProgramPoint, (Ty, String)>,
    /// Общие нулевые векторные регистры по ширине (true — 256 бит).
    zero_vec_regs: std::collections::BTreeMap<bool, String>,
    /// Пропускаемые точки (свёрнутые в parity-select/branch/zero-add).
    skip_points: std::collections::BTreeSet<ProgramPoint>,
    /// Parity-Select: `shr x,1; cmov{,n}c dst, other`.
    parity_points: std::collections::BTreeMap<ProgramPoint, ParityEmit>,
    /// Сравнение, свёрнутое в терминатор Branch.
    branch_fuse: std::collections::BTreeMap<ProgramPoint, BranchFuse>,
    /// Сравнение `(v & K) ==/!= 0` -> `test v, K; setcc`.
    mask_cmp_points: std::collections::BTreeMap<ProgramPoint, MaskCmp>,
    /// Точки свёрнутых определений (адресные временные и загрузки),
    /// которые не эмитятся отдельно.
    fold_skips: std::collections::BTreeSet<ProgramPoint>,
    /// Готовая адресация памяти для инструкций load/store, свёрнутых в
    /// `[base + index*scale + disp]` без промежуточных временных.
    mem_addrs: std::collections::BTreeMap<ProgramPoint, MemAddr>,
    /// Загрузка, свёрнутая в memory-операнд арифметики в точке-потребителе:
    /// ключ `(точка потребителя, слот загрузки)`.
    folded_loads: std::collections::BTreeMap<(ProgramPoint, SlotId), MemAddr>,
}

/// Линейное дерево адресного выражения (результат `i64.mul`/`i64.shl`/
/// `i64.add`/`ptr.add` и копий), раскладываемое в `[base+index*scale+disp]`.
#[derive(Clone, Debug)]
enum AExpr {
    Slot(SlotId),
    Const(i64),
    Scale { inner: Box<AExpr>, shift: u32 },
    AddConst { inner: Box<AExpr>, disp: i64 },
}

/// Адресация памяти: база — слот в GPR, индекс — слот с масштабом 1/2/4/8
/// (опционально), смещение disp32.
#[derive(Clone, Debug)]
struct MemAddr {
    base: SlotId,
    index: Option<(SlotId, u8)>,
    disp: i32,
}

#[derive(Clone)]
struct FoldDefInfo {
    block: usize,
    index: usize,
    point: ProgramPoint,
    value: Rvalue,
}

#[derive(Clone, Copy)]
struct FoldEnv<'a> {
    func: &'a Func,
    map: &'a RegAllocMap,
    defs: &'a std::collections::BTreeMap<SlotId, Vec<FoldDefInfo>>,
    uses: &'a std::collections::BTreeMap<SlotId, Vec<(usize, usize)>>,
    transfer_slots: &'a std::collections::BTreeSet<SlotId>,
    special: &'a std::collections::BTreeSet<ProgramPoint>,
    read_point: ProgramPoint,
}

#[derive(Clone)]
struct ResolvedExpr {
    expr: AExpr,
    defs: Vec<(SlotId, ProgramPoint)>,
}

fn push_rvalue_slots(value: &Rvalue, out: &mut Vec<SlotId>) {
    match value {
        Rvalue::Const(_) => {}
        Rvalue::Copy(src) => out.push(*src),
        Rvalue::Builtin { args, .. } | Rvalue::Call { args, .. } => {
            for a in args {
                if let Operand::Slot(s) = a {
                    out.push(*s);
                }
            }
        }
        Rvalue::Spawn { stack_top, arg, .. } => {
            if let Operand::Slot(s) = stack_top {
                out.push(*s);
            }
            if let Operand::Slot(s) = arg {
                out.push(*s);
            }
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            for a in [cond, then_value, else_value] {
                if let Operand::Slot(s) = a {
                    out.push(*s);
                }
            }
        }
        Rvalue::MulAddConst { x, .. } => {
            if let Operand::Slot(s) = x {
                out.push(*s);
            }
        }
    }
}

fn read_home_at(map: &RegAllocMap, slot: SlotId, point: ProgramPoint) -> Option<Location> {
    let mut best: Option<((u32, u32), Location)> = None;
    for p in &map.pieces {
        if p.slot != slot || !p.segment.contains(point) {
            continue;
        }
        let key = (p.segment.end.0, p.segment.start.0);
        if best.map_or(true, |(k, _)| key < k) {
            best = Some((key, p.location));
        }
    }
    best.map(|(_, l)| l)
}

fn leaf_gpr_at(env: &FoldEnv<'_>, slot: SlotId) -> bool {
    matches!(
        read_home_at(env.map, slot, env.read_point),
        Some(Location::Reg(RegId::Gpr(_)))
    )
}

fn is_load_op(op: &str) -> bool {
    matches!(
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
            | "vec.load"
    )
}

fn is_regular_mem_op(op: &str) -> bool {
    is_load_op(op)
        || matches!(
            op,
            "store.i64"
                | "store.f64"
                | "store.f32"
                | "store.u8"
                | "store.u16"
                | "store.u32"
                | "store.ptr"
                | "avx.store_ps"
                | "avx.store_pd"
                | "sse.store_ps"
                | "sse.store_epi32"
                | "vec.store"
        )
}

/// Допустима ли свёртка memory-операнда в бинарную операцию; `Some(true)` —
/// операция коммутативна (можно переставить операнды, чтобы память была
/// вторым источником).
fn mem_fold_op_class(op: &str) -> Option<bool> {
    match op {
        "f64.add" | "f64.mul" | "f32.add" | "f32.mul" => Some(true),
        "f64.sub" | "f64.div" | "f32.sub" | "f32.div" => Some(false),
        "vec.add" | "vec.mul" => Some(true),
        "avx.add_ps" | "avx.mul_ps" | "avx.add_pd" | "avx.mul_pd" => Some(true),
        "avx.sub_ps" | "avx.div_ps" | "avx.sub_pd" | "avx.div_pd" => Some(false),
        "avx.and_ps" | "avx.or_ps" | "avx.xor_ps" | "avx.and_pd" | "avx.or_pd" | "avx.xor_pd" => {
            Some(true)
        }
        "sse.add_ps" | "sse.mul_ps" | "sse.xor_si128" | "sse.and_epi32" | "sse.add_epi32"
        | "sse.mul_epi32" => Some(true),
        "sse.sub_ps" | "sse.div_ps" | "sse.sub_epi32" => Some(false),
        _ => None,
    }
}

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

fn collect_leaves(expr: &AExpr, out: &mut std::collections::BTreeSet<SlotId>) {
    match expr {
        AExpr::Slot(s) => {
            out.insert(*s);
        }
        AExpr::Const(_) => {}
        AExpr::Scale { inner, .. } | AExpr::AddConst { inner, .. } => collect_leaves(inner, out),
    }
}

fn flatten_ptr(expr: &AExpr) -> Option<(SlotId, i64)> {
    match expr {
        AExpr::Slot(s) => Some((*s, 0)),
        AExpr::AddConst { inner, disp } => {
            let (s, d) = flatten_ptr(inner)?;
            Some((s, d.checked_add(*disp)?))
        }
        _ => None,
    }
}

fn flatten_off(expr: &AExpr) -> Option<(Option<(SlotId, u8)>, i64)> {
    match expr {
        AExpr::Const(c) => Some((None, *c)),
        AExpr::Slot(s) => Some((Some((*s, 1)), 0)),
        AExpr::AddConst { inner, disp } => {
            let (idx, d) = flatten_off(inner)?;
            Some((idx, d.checked_add(*disp)?))
        }
        AExpr::Scale { inner, shift } => match inner.as_ref() {
            AExpr::Slot(s) => {
                let scale = 1i64.checked_shl(*shift)?;
                if !matches!(scale, 1 | 2 | 4 | 8) {
                    return None;
                }
                Some((Some((*s, scale as u8)), 0))
            }
            AExpr::Const(c) => Some((None, c.checked_shl(*shift)?)),
            _ => None,
        },
    }
}

impl FoldEnv<'_> {
    fn plan_simple(&self, point: ProgramPoint) -> bool {
        self.map
            .plan(point)
            .map(|p| p.pre.is_empty() && p.post.is_empty())
            .unwrap_or(false)
    }

    fn resolve_slot(&self, slot: SlotId, bi: usize, user_idx: usize) -> ResolvedExpr {
        if let Some(res) = self.try_fold_slot(slot, bi, user_idx) {
            return res;
        }
        ResolvedExpr {
            expr: AExpr::Slot(slot),
            defs: Vec::new(),
        }
    }

    fn try_fold_slot(&self, slot: SlotId, bi: usize, user_idx: usize) -> Option<ResolvedExpr> {
        let defs = self.defs.get(&slot)?;
        if defs.len() != 1 {
            return None;
        }
        let def = &defs[0];
        if def.block != bi || def.index >= user_idx {
            return None;
        }
        if self.transfer_slots.contains(&slot) {
            return None;
        }
        let uses = self.uses.get(&slot)?;
        if uses.as_slice() != [(bi, user_idx)] {
            return None;
        }
        if self.special.contains(&def.point) || !self.plan_simple(def.point) {
            return None;
        }
        let (expr, mut defs_list) = match &def.value {
            Rvalue::Const(Const {
                value: ConstValue::Int(v),
                ..
            }) => (AExpr::Const(*v), Vec::new()),
            Rvalue::Copy(src) => {
                let r = self.resolve_slot(*src, bi, def.index);
                (r.expr, r.defs)
            }
            Rvalue::Builtin { op, args } => match op.as_str() {
                "i64.mul" if args.len() == 2 => {
                    let (slot_op, c) = match (&args[0], &args[1]) {
                        (
                            a,
                            Operand::Const(Const {
                                value: ConstValue::Int(c),
                                ..
                            }),
                        ) => (a, *c),
                        (
                            Operand::Const(Const {
                                value: ConstValue::Int(c),
                                ..
                            }),
                            b,
                        ) => (b, *c),
                        _ => return None,
                    };
                    if let (
                        Operand::Const(Const {
                            value: ConstValue::Int(a),
                            ..
                        }),
                        Operand::Const(Const {
                            value: ConstValue::Int(b),
                            ..
                        }),
                    ) = (&args[0], &args[1])
                    {
                        (AExpr::Const(a.wrapping_mul(*b)), Vec::new())
                    } else {
                        let scale = match c {
                            1 => 0u32,
                            2 => 1,
                            4 => 2,
                            8 => 3,
                            _ => return None,
                        };
                        let inner = self.resolve_operand(slot_op, bi, def.index)?;
                        let expr = if scale == 0 {
                            inner.expr
                        } else {
                            AExpr::Scale {
                                inner: Box::new(inner.expr),
                                shift: scale,
                            }
                        };
                        (expr, inner.defs)
                    }
                }
                "i64.shl" if args.len() == 2 => {
                    let Operand::Const(Const {
                        value: ConstValue::Int(n),
                        ..
                    }) = &args[1]
                    else {
                        return None;
                    };
                    if !(0..=3).contains(n) {
                        return None;
                    }
                    let inner = self.resolve_operand(&args[0], bi, def.index)?;
                    let expr = if *n == 0 {
                        inner.expr
                    } else {
                        AExpr::Scale {
                            inner: Box::new(inner.expr),
                            shift: *n as u32,
                        }
                    };
                    (expr, inner.defs)
                }
                "i64.add" | "ptr.add" if args.len() == 2 => {
                    let (slot_op, c) = match (&args[0], &args[1]) {
                        (
                            a,
                            Operand::Const(Const {
                                value: ConstValue::Int(c),
                                ..
                            }),
                        ) => (a, *c),
                        (
                            Operand::Const(Const {
                                value: ConstValue::Int(c),
                                ..
                            }),
                            b,
                        ) => (b, *c),
                        _ => return None,
                    };
                    let inner = self.resolve_operand(slot_op, bi, def.index)?;
                    let expr = AExpr::AddConst {
                        inner: Box::new(inner.expr),
                        disp: c,
                    };
                    (expr, inner.defs)
                }
                _ => return None,
            },
            _ => return None,
        };
        defs_list.push((slot, def.point));
        self.finish_expr(def, bi, user_idx, expr, defs_list, slot)
    }

    fn finish_expr(
        &self,
        def: &FoldDefInfo,
        bi: usize,
        user_idx: usize,
        expr: AExpr,
        defs: Vec<(SlotId, ProgramPoint)>,
        _slot: SlotId,
    ) -> Option<ResolvedExpr> {
        let mut leaves = std::collections::BTreeSet::new();
        collect_leaves(&expr, &mut leaves);
        for leaf in &leaves {
            for inst in &self.func.blocks[bi].insts[(def.index + 1)..user_idx] {
                if let InstKind::Assign { dst, .. } = &inst.kind {
                    if dst == leaf {
                        return None;
                    }
                }
            }
        }
        Some(ResolvedExpr { expr, defs })
    }

    fn resolve_operand(&self, op: &Operand, bi: usize, user_idx: usize) -> Option<ResolvedExpr> {
        match op {
            Operand::Const(Const {
                value: ConstValue::Int(v),
                ..
            }) => Some(ResolvedExpr {
                expr: AExpr::Const(*v),
                defs: Vec::new(),
            }),
            Operand::Const(_) => None,
            Operand::Slot(s) => Some(self.resolve_slot(*s, bi, user_idx)),
        }
    }

    fn make_mem(
        &self,
        ptr: &Operand,
        off: &Operand,
        bi: usize,
        inst_idx: usize,
        read_point: ProgramPoint,
    ) -> Option<(MemAddr, Vec<(SlotId, ProgramPoint)>, Vec<SlotId>)> {
        let pr = self.resolve_operand(ptr, bi, inst_idx)?;
        let or = self.resolve_operand(off, bi, inst_idx)?;
        let (base, pd) = flatten_ptr(&pr.expr)?;
        let (index, od) = flatten_off(&or.expr)?;
        let disp64 = pd.checked_add(od)?;
        let disp = i32::try_from(disp64).ok()?;
        let mem = MemAddr { base, index, disp };
        let mut leaves = std::collections::BTreeSet::new();
        leaves.insert(base);
        if let Some((idx, _)) = index {
            leaves.insert(idx);
        }
        // Листья читаются в точке read_point: обязаны быть в GPR.
        let sub = FoldEnv {
            read_point,
            ..*self
        };
        for leaf in &leaves {
            if !leaf_gpr_at(&sub, *leaf) {
                return None;
            }
        }
        let mut defs = pr.defs;
        defs.extend(or.defs);
        Some((mem, defs, leaves.into_iter().collect()))
    }

    fn leaf_clobbered(&self, leaves: &[SlotId], bi: usize, from: usize, to: usize) -> bool {
        leaves.iter().any(|leaf| {
            self.func.blocks[bi].insts[from..to]
                .iter()
                .any(|inst| matches!(&inst.kind, InstKind::Assign { dst, .. } if dst == leaf))
        })
    }

    #[allow(clippy::type_complexity)]
    fn load_candidate(
        &self,
        operand: &Operand,
        bi: usize,
        consumer_idx: usize,
        consumer_point: ProgramPoint,
    ) -> Option<(SlotId, ProgramPoint, MemAddr, Vec<(SlotId, ProgramPoint)>)> {
        let Operand::Slot(s) = operand else {
            return None;
        };
        let s = *s;
        let defs = self.defs.get(&s)?;
        if defs.len() != 1 {
            return None;
        }
        let def = &defs[0];
        if def.block != bi || def.index >= consumer_idx {
            return None;
        }
        if self.transfer_slots.contains(&s) {
            return None;
        }
        if self.uses.get(&s)?.as_slice() != [(bi, consumer_idx)] {
            return None;
        }
        if self.special.contains(&def.point) || !self.plan_simple(def.point) {
            return None;
        }
        let Rvalue::Builtin { op, args } = &def.value else {
            return None;
        };
        if !is_load_op(op) || args.len() < 2 {
            return None;
        }
        if self.func.blocks[bi].insts[(def.index + 1)..consumer_idx]
            .iter()
            .any(is_mem_barrier)
        {
            return None;
        }
        let (mem, addr_defs, leaves) =
            self.make_mem(&args[0], &args[1], bi, def.index, consumer_point)?;
        if self.leaf_clobbered(&leaves, bi, def.index + 1, consumer_idx) {
            return None;
        }
        // Отложенная загрузка не должна переносить чтение из-под записи
        // в ту же память: уже проверено отсутствием барьеров.
        Some((s, def.point, mem, addr_defs))
    }
}

#[derive(Clone)]
struct MaskCmp {
    eq: bool,
    k: i64,
    v: Operand,
    and_point: ProgramPoint,
}

#[derive(Clone)]
struct ParityEmit {
    dst: SlotId,
    shift_then: bool,
    cond_is_eq: bool,
    mul: i64,
    add: i64,
    other: Operand,
}

#[derive(Clone)]
struct BranchFuse {
    op: String,
    args: Vec<Operand>,
    cmp_point: ProgramPoint,
    mask: Option<(Operand, i64, ProgramPoint)>,
}

fn rvalue_mentions_slot(value: &Rvalue, slot: SlotId) -> bool {
    fn op_mentions(op: &Operand, slot: SlotId) -> bool {
        matches!(op, Operand::Slot(s) if *s == slot)
    }
    match value {
        Rvalue::Const(_) => false,
        Rvalue::Copy(src) => *src == slot,
        Rvalue::Builtin { args, .. } | Rvalue::Call { args, .. } => {
            args.iter().any(|a| op_mentions(a, slot))
        }
        Rvalue::Spawn { stack_top, arg, .. } => {
            op_mentions(stack_top, slot) || op_mentions(arg, slot)
        }
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => {
            op_mentions(cond, slot)
                || op_mentions(then_value, slot)
                || op_mentions(else_value, slot)
        }
        Rvalue::MulAddConst { x, .. } => op_mentions(x, slot),
    }
}

fn rvalue_is_zero(value: &Rvalue, known: &std::collections::BTreeSet<SlotId>) -> bool {
    let operand_zero = |op: &Operand| match op {
        Operand::Const(c) => is_const_zero(c),
        Operand::Slot(s) => known.contains(s),
    };
    match value {
        Rvalue::Const(c) => is_const_zero(c),
        Rvalue::Copy(src) => known.contains(src),
        Rvalue::Builtin { op, args } => {
            matches!(
                op.as_str(),
                "i64.to_f32" | "i64.to_f64" | "f64.to_f32" | "f32.to_f64"
            ) && args.len() == 1
                && operand_zero(&args[0])
        }
        _ => false,
    }
}

fn static_xmm(name: &str) -> &'static str {
    match name {
        "xmm0" => "xmm0",
        "xmm1" => "xmm1",
        "xmm2" => "xmm2",
        "xmm3" => "xmm3",
        "xmm4" => "xmm4",
        "xmm5" => "xmm5",
        "xmm6" => "xmm6",
        "xmm7" => "xmm7",
        "xmm8" => "xmm8",
        "xmm9" => "xmm9",
        "xmm10" => "xmm10",
        "xmm11" => "xmm11",
        "xmm12" => "xmm12",
        "xmm13" => "xmm13",
        "xmm14" => "xmm14",
        _ => "xmm15",
    }
}

fn block_contains_pt(
    block: &crate::ir::block::Block,
    live: &Liveness,
    point: ProgramPoint,
) -> bool {
    live.blocks
        .get(&block.id)
        .map(|b| b.start <= point && point <= b.terminator)
        .unwrap_or(false)
}

impl Emit<'_> {
    fn unique_def_value(&self, slot: SlotId) -> Option<Rvalue> {
        let mut found: Option<Rvalue> = None;
        for block in &self.func.blocks {
            for inst in &block.insts {
                if let InstKind::Assign { dst, value } = &inst.kind {
                    if *dst == slot {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(value.clone());
                    }
                }
            }
        }
        found
    }

    fn operand_provably_nonneg(&self, op: &Operand, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        match op {
            Operand::Const(Const {
                value: ConstValue::Int(v),
                ..
            }) => *v >= 0,
            Operand::Const(_) => false,
            Operand::Slot(s) => {
                let single_use = self
                    .live
                    .intervals
                    .get(s)
                    .map(|iv| iv.use_positions.len() == 1)
                    .unwrap_or(false);
                if !single_use {
                    return false;
                }
                match self.unique_def_value(*s) {
                    Some(v) => self.rvalue_provably_nonneg(&v, depth + 1),
                    None => false,
                }
            }
        }
    }

    fn rvalue_provably_nonneg(&self, value: &Rvalue, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        match value {
            Rvalue::Const(Const {
                value: ConstValue::Int(v),
                ..
            }) => *v >= 0,
            Rvalue::Copy(src) => match self.unique_def_value(*src) {
                Some(v) => self.rvalue_provably_nonneg(&v, depth + 1),
                None => false,
            },
            Rvalue::Builtin { op, args } => match op.as_str() {
                "i64.and" => args.iter().any(|a| match a {
                    Operand::Const(Const {
                        value: ConstValue::Int(v),
                        ..
                    }) => *v >= 0,
                    _ => false,
                }),
                "i64.shr" => matches!(
                    args.get(1),
                    Some(Operand::Const(Const {
                        value: ConstValue::Int(v),
                        ..
                    })) if *v >= 1
                ),
                "i64.mul" | "i64.add" => args
                    .iter()
                    .all(|a| self.operand_provably_nonneg(a, depth + 1)),
                _ => false,
            },
            _ => false,
        }
    }

    fn operand_is_zero(&self, op: &Operand) -> bool {
        match op {
            Operand::Const(c) => is_const_zero(c),
            Operand::Slot(s) => self.zero_slots.contains(s),
        }
    }

    fn prepare_analysis(&mut self) -> Result<(), CodegenError> {
        self.zero_slots.clear();
        self.zero_skip_points.clear();
        self.zero_add_points.clear();
        self.zero_vec_regs.clear();
        self.skip_points.clear();
        self.parity_points.clear();
        self.branch_fuse.clear();
        self.mask_cmp_points.clear();

        // Единственное определение слота: (точка, значение).
        let mut single_def: std::collections::BTreeMap<SlotId, Option<(ProgramPoint, Rvalue)>> =
            std::collections::BTreeMap::new();
        for block in &self.func.blocks {
            let bl = self
                .live
                .blocks
                .get(&block.id)
                .cloned()
                .unwrap_or_else(|| panic!("emit_ra: нет liveness блока bb{}", block.id.0));
            for (index, inst) in block.insts.iter().enumerate() {
                if let InstKind::Assign { dst, value } = &inst.kind {
                    let point = ProgramPoint(bl.start.0 + 2 * index as u32);
                    let entry = single_def.entry(*dst).or_insert(None);
                    if entry.is_none() {
                        *entry = Some((point, value.clone()));
                    } else {
                        *entry = None;
                    }
                }
            }
        }

        // Слоты-нули (транзитивно через копии и конверсии нуля).
        loop {
            let mut changed = false;
            for (slot, def) in &single_def {
                if self.zero_slots.contains(slot) {
                    continue;
                }
                if let Some((_, value)) = def {
                    if rvalue_is_zero(value, &self.zero_slots) {
                        self.zero_slots.insert(*slot);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let uses_of = |slot: SlotId| -> Vec<ProgramPoint> {
            self.live
                .intervals
                .get(&slot)
                .map(|iv| iv.use_positions.clone())
                .unwrap_or_default()
        };
        let inst_point = |block: &crate::ir::block::Block, index: usize| -> ProgramPoint {
            let start = self
                .live
                .blocks
                .get(&block.id)
                .map(|b| b.start.0)
                .unwrap_or(0);
            ProgramPoint(start + 2 * index as u32)
        };

        // Проверка, что пропускаемая инструкция простая (без pre/post).
        let point_simple = |point: ProgramPoint| -> bool {
            match self.map.plan(point) {
                Some(p) => p.pre.is_empty() && p.post.is_empty(),
                None => false,
            }
        };

        // Кандидаты нулевого аккумулятора: broadcast(0), затем acc = add(acc, X).
        let mut zero_candidates: Vec<(ProgramPoint, ProgramPoint, Ty, String)> = Vec::new();
        for block in &self.func.blocks {
            for (i, inst) in block.insts.iter().enumerate() {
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
                let ty = self.slot_ty(*acc);
                if cls_of(ty) != Cls::Vec {
                    continue;
                }
                let is_zero = match &args[0] {
                    Operand::Const(c) => is_const_zero(c),
                    Operand::Slot(s) => self.zero_slots.contains(s),
                };
                if !is_zero {
                    continue;
                }
                let mut next = None;
                for j in (i + 1)..block.insts.len() {
                    let v = match &block.insts[j].kind {
                        InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
                    };
                    if rvalue_mentions_slot(v, *acc) {
                        next = Some(j);
                        break;
                    }
                }
                let Some(j) = next else {
                    continue;
                };
                let InstKind::Assign { dst: d2, value: v2 } = &block.insts[j].kind else {
                    continue;
                };
                if d2 != acc {
                    continue;
                }
                let Rvalue::Builtin {
                    op: op2,
                    args: args2,
                } = v2
                else {
                    continue;
                };
                if !matches!(op2.as_str(), "avx.add_ps" | "avx.add_pd") || args2.len() != 2 {
                    continue;
                }
                if args2[0] != Operand::Slot(*acc) {
                    continue;
                }
                if let Operand::Slot(s) = &args2[1] {
                    if s == acc {
                        continue;
                    }
                }
                let init_pt = inst_point(block, i);
                let add_pt = inst_point(block, j);
                if !point_simple(init_pt) || !point_simple(add_pt) {
                    continue;
                }
                zero_candidates.push((init_pt, add_pt, ty, op2.clone()));
            }
        }

        // Свободные XMM-регистры для общего нулевого вектора.
        let mut used_xmm: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let add_loc = |loc: Location, set: &mut std::collections::BTreeSet<String>| {
            if let Location::Reg(RegId::Xmm(name)) = loc {
                set.insert(name.to_string());
            }
        };
        for piece in &self.map.pieces {
            add_loc(piece.location, &mut used_xmm);
        }
        let collect_plan = |plan: &InstPlan, set: &mut std::collections::BTreeSet<String>| {
            for op in &plan.operands {
                add_loc(op.location, set);
            }
            if let Some(d) = plan.dst {
                add_loc(d.location, set);
            }
            for t in plan.pre.iter().chain(plan.post.iter()) {
                add_loc(t.to, set);
                if let Source::Location(loc) = t.from {
                    add_loc(loc, set);
                }
            }
        };
        for plan in self.map.insts.values() {
            collect_plan(plan, &mut used_xmm);
        }
        for t in &self.map.entry {
            add_loc(t.to, &mut used_xmm);
            if let Source::Location(loc) = t.from {
                add_loc(loc, &mut used_xmm);
            }
        }
        // Пользовательские вызовы/потоки могут затереть любой caller-saved XMM.
        let has_calls = self.func.blocks.iter().any(|b| {
            b.insts.iter().any(|inst| {
                let v = match &inst.kind {
                    InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
                };
                matches!(v, Rvalue::Call { .. } | Rvalue::Spawn { .. })
            })
        });
        // xmm0/xmm1/xmm3 использует __rt_print_f64; не держим в них zero.
        let mut forbidden_scratch: std::collections::BTreeSet<String> =
            ["xmm0", "xmm1", "xmm3", "xmm14", "xmm15"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        for name in &used_xmm {
            forbidden_scratch.insert(name.clone());
        }
        let mut widths: std::collections::BTreeSet<bool> = std::collections::BTreeSet::new();
        for (_, _, ty, _) in &zero_candidates {
            widths.insert(ty.is_256bit());
        }
        if !has_calls {
            let mut free: Vec<String> = (0..14)
                .map(|i| format!("xmm{i}"))
                .filter(|n| !forbidden_scratch.contains(n))
                .collect();
            for width in widths {
                if let Some(reg) = free.first().cloned() {
                    free.remove(0);
                    self.zero_vec_regs.insert(width, reg);
                }
            }
        }
        for (init_pt, add_pt, ty, add_op) in zero_candidates {
            if !self.zero_vec_regs.contains_key(&ty.is_256bit()) {
                continue;
            }
            self.zero_skip_points.insert(init_pt);
            self.zero_add_points.insert(add_pt, (ty, add_op));
        }
        // Конверсии нуля, используемые только нулевыми broadcast'ами
        // (понижаются в xor), не эмитятся.
        let mut folded_bcast: std::collections::BTreeSet<ProgramPoint> =
            std::collections::BTreeSet::new();
        for block in &self.func.blocks {
            for (idx, inst) in block.insts.iter().enumerate() {
                let InstKind::Assign { value, .. } = &inst.kind else {
                    continue;
                };
                if let Rvalue::Builtin { op, args } = value {
                    if matches!(
                        op.as_str(),
                        "avx.broadcast_ss"
                            | "avx.broadcast_sd"
                            | "sse.broadcast_ss"
                            | "sse.broadcast_epi32"
                    ) && args.len() == 1
                    {
                        if let Operand::Slot(s) = &args[0] {
                            if self.zero_slots.contains(s) {
                                folded_bcast.insert(inst_point(block, idx));
                            }
                        }
                    }
                }
            }
        }
        for (slot, def) in &single_def {
            if !self.zero_slots.contains(slot) {
                continue;
            }
            let Some((pt, value)) = def else {
                continue;
            };
            let is_conv = matches!(
                value,
                Rvalue::Builtin { op, args }
                    if matches!(
                        op.as_str(),
                        "i64.to_f32" | "i64.to_f64" | "f64.to_f32" | "f32.to_f64"
                    ) && args.len() == 1
            );
            if !is_conv {
                continue;
            }
            let uses = uses_of(*slot);
            if uses.is_empty() || !uses.iter().all(|u| folded_bcast.contains(u)) {
                continue;
            }
            if point_simple(*pt) {
                self.skip_points.insert(*pt);
            }
        }

        // Parity-Select (Коллатц): select((x&1)==0, x>>1, 3x+1).
        for block in &self.func.blocks {
            let mut candidates: Vec<(ProgramPoint, ParityEmit, Vec<ProgramPoint>)> = Vec::new();
            for (ii, inst) in block.insts.iter().enumerate() {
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
                let ty = self.slot_ty(*dst);
                if !matches!(ty, Ty::I64 | Ty::U64) {
                    continue;
                }
                let Operand::Slot(cs) = cond else {
                    continue;
                };
                let sel_pt = inst_point(block, ii);
                let cs_uses = uses_of(*cs);
                if cs_uses.as_slice() != [sel_pt] {
                    continue;
                }
                let Some(Some((
                    cpt,
                    Rvalue::Builtin {
                        op: eqop,
                        args: eqargs,
                    },
                ))) = single_def.get(cs)
                else {
                    continue;
                };
                if !block_contains_pt(block, &self.live, *cpt)
                    || cpt.0 >= sel_pt.0
                    || !matches!(eqop.as_str(), "i64.eq" | "i64.ne")
                    || eqargs.len() != 2
                {
                    continue;
                }
                let and_slot = match (&eqargs[0], &eqargs[1]) {
                    (
                        Operand::Slot(s),
                        Operand::Const(Const {
                            value: ConstValue::Int(0),
                            ..
                        }),
                    )
                    | (
                        Operand::Const(Const {
                            value: ConstValue::Int(0),
                            ..
                        }),
                        Operand::Slot(s),
                    ) => *s,
                    _ => continue,
                };
                let and_uses = uses_of(and_slot);
                if and_uses.as_slice() != [*cpt] {
                    continue;
                }
                let Some(Some((
                    apt,
                    Rvalue::Builtin {
                        op: andop,
                        args: andargs,
                    },
                ))) = single_def.get(&and_slot)
                else {
                    continue;
                };
                if andop != "i64.and"
                    || andargs.len() != 2
                    || !block_contains_pt(block, &self.live, *apt)
                    || apt.0 >= cpt.0
                {
                    continue;
                }
                let x_slot = match (&andargs[0], &andargs[1]) {
                    (
                        Operand::Slot(s),
                        Operand::Const(Const {
                            value: ConstValue::Int(1),
                            ..
                        }),
                    )
                    | (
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
                let shift_def = |op: &Operand| -> Option<ProgramPoint> {
                    let Operand::Slot(s) = op else {
                        return None;
                    };
                    if uses_of(*s).as_slice() != [sel_pt] {
                        return None;
                    }
                    let Some(Some((
                        pt,
                        Rvalue::Builtin {
                            op: shop,
                            args: shargs,
                        },
                    ))) = single_def.get(s)
                    else {
                        return None;
                    };
                    if shop != "i64.shr" || shargs.len() != 2 || *pt >= sel_pt {
                        return None;
                    }
                    if !block_contains_pt(block, &self.live, *pt) {
                        return None;
                    }
                    if shargs[0] != Operand::Slot(*dst) {
                        return None;
                    }
                    match &shargs[1] {
                        Operand::Const(Const {
                            value: ConstValue::Int(1),
                            ..
                        }) => Some(*pt),
                        _ => None,
                    }
                };
                let (shift_then, tidx, other) = if let Some(pt) = shift_def(then_value) {
                    (true, pt, else_value.clone())
                } else if let Some(pt) = shift_def(else_value) {
                    (false, pt, then_value.clone())
                } else {
                    continue;
                };
                let Operand::Slot(os) = &other else {
                    continue;
                };
                if uses_of(*os).as_slice() != [sel_pt] {
                    continue;
                }
                let Some(Some((opt, Rvalue::MulAddConst { x, mul, add }))) = single_def.get(os)
                else {
                    continue;
                };
                if *opt >= sel_pt || !block_contains_pt(block, &self.live, *opt) {
                    continue;
                }
                if *x != Operand::Slot(*dst) {
                    continue;
                }
                let skip_pts = vec![*cpt, *apt, tidx, *opt];
                if skip_pts.iter().any(|p| !point_simple(*p)) {
                    continue;
                }
                // Между определениями временных и Select не должно быть
                // других записей в dst.
                let first = skip_pts.iter().map(|p| p.0).min().unwrap_or(0);
                let mut writes_dst = false;
                for (k, inst2) in block.insts.iter().enumerate() {
                    let pt = inst_point(block, k);
                    if pt.0 < first || pt.0 >= sel_pt.0 {
                        continue;
                    }
                    if skip_pts.contains(&pt) {
                        continue;
                    }
                    if let InstKind::Assign { dst: d, .. } = &inst2.kind {
                        if d == dst {
                            writes_dst = true;
                        }
                    }
                }
                if writes_dst {
                    continue;
                }
                candidates.push((
                    sel_pt,
                    ParityEmit {
                        dst: *dst,
                        shift_then,
                        cond_is_eq: eqop == "i64.eq",
                        mul: *mul,
                        add: *add,
                        other,
                    },
                    skip_pts,
                ));
            }
            for (sel_pt, plan, skip_pts) in candidates {
                if skip_pts.iter().any(|p| {
                    self.skip_points.contains(p)
                        || self.parity_points.contains_key(p)
                        || self.zero_skip_points.contains(p)
                }) {
                    continue;
                }
                for p in skip_pts {
                    self.skip_points.insert(p);
                }
                self.parity_points.insert(sel_pt, plan);
            }
        }

        // Маска `(v & K) ==/!= 0` -> `test v, K` + setcc/jcc (K в imm32).
        for block in &self.func.blocks {
            for (ii, inst) in block.insts.iter().enumerate() {
                let InstKind::Assign { value, .. } = &inst.kind else {
                    continue;
                };
                let Rvalue::Builtin { op, args } = value else {
                    continue;
                };
                if !matches!(op.as_str(), "i64.eq" | "i64.ne") || args.len() != 2 {
                    continue;
                }
                let and_slot = match (&args[0], &args[1]) {
                    (
                        Operand::Slot(s),
                        Operand::Const(Const {
                            value: ConstValue::Int(0),
                            ..
                        }),
                    )
                    | (
                        Operand::Const(Const {
                            value: ConstValue::Int(0),
                            ..
                        }),
                        Operand::Slot(s),
                    ) => *s,
                    _ => continue,
                };
                let pt = inst_point(block, ii);
                if uses_of(and_slot).as_slice() != [pt] {
                    continue;
                }
                let Some(Some((
                    apt,
                    Rvalue::Builtin {
                        op: aop,
                        args: aargs,
                    },
                ))) = single_def.get(&and_slot)
                else {
                    continue;
                };
                if aop != "i64.and"
                    || aargs.len() != 2
                    || apt.0 + 2 != pt.0
                    || !block_contains_pt(block, &self.live, *apt)
                {
                    continue;
                }
                let (v, k) = match (&aargs[0], &aargs[1]) {
                    (
                        v,
                        Operand::Const(Const {
                            value: ConstValue::Int(k),
                            ..
                        }),
                    ) => (v.clone(), *k),
                    (
                        Operand::Const(Const {
                            value: ConstValue::Int(k),
                            ..
                        }),
                        v,
                    ) => (v.clone(), *k),
                    _ => continue,
                };
                if i32::try_from(k).is_err() || !point_simple(*apt) {
                    continue;
                }
                if self.skip_points.contains(apt)
                    || self.zero_skip_points.contains(apt)
                    || self.parity_points.contains_key(apt)
                {
                    continue;
                }
                self.skip_points.insert(*apt);
                self.mask_cmp_points.insert(
                    pt,
                    MaskCmp {
                        eq: op == "i64.eq",
                        k,
                        v,
                        and_point: *apt,
                    },
                );
            }
        }

        // Свёртка сравнения в терминатор Branch (одиночное использование).
        for block in &self.func.blocks {
            let Term::Branch { cond, .. } = &block.term else {
                continue;
            };
            let Operand::Slot(cs) = cond else {
                continue;
            };
            let term_pt = inst_point(block, block.insts.len());
            if uses_of(*cs).as_slice() != [term_pt] {
                continue;
            }
            let Some((cmp_pt, value)) = single_def
                .get(cs)
                .and_then(|d| d.as_ref())
                .map(|(p, v)| (*p, v))
            else {
                continue;
            };
            let Rvalue::Builtin { op, args } = value else {
                continue;
            };
            if !matches!(
                op.as_str(),
                "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge"
            ) || args.len() != 2
            {
                continue;
            }
            if !block_contains_pt(block, &self.live, cmp_pt)
                || block.insts.len() == 0
                || inst_point(block, block.insts.len() - 1) != cmp_pt
                || !point_simple(cmp_pt)
            {
                continue;
            }
            let mask = self
                .mask_cmp_points
                .get(&cmp_pt)
                .map(|m| (m.v.clone(), m.k, m.and_point));
            self.skip_points.insert(cmp_pt);
            self.branch_fuse.insert(
                term_pt,
                BranchFuse {
                    op: op.clone(),
                    args: args.clone(),
                    cmp_point: cmp_pt,
                    mask,
                },
            );
        }
        Ok(())
    }

    fn prepare_fold(&mut self) {
        self.fold_skips.clear();
        self.mem_addrs.clear();
        self.folded_loads.clear();
        if self.cg.bounds_check {
            return;
        }
        let mut defs: std::collections::BTreeMap<SlotId, Vec<FoldDefInfo>> =
            std::collections::BTreeMap::new();
        let mut uses: std::collections::BTreeMap<SlotId, Vec<(usize, usize)>> =
            std::collections::BTreeMap::new();
        for (bi, block) in self.func.blocks.iter().enumerate() {
            let start = self
                .live
                .blocks
                .get(&block.id)
                .map(|b| b.start.0)
                .unwrap_or(0);
            for (ii, inst) in block.insts.iter().enumerate() {
                let point = ProgramPoint(start + 2 * ii as u32);
                match &inst.kind {
                    InstKind::Assign { dst, value } => {
                        let mut slots = Vec::new();
                        push_rvalue_slots(value, &mut slots);
                        for s in slots {
                            uses.entry(s).or_default().push((bi, ii));
                        }
                        defs.entry(*dst).or_default().push(FoldDefInfo {
                            block: bi,
                            index: ii,
                            point,
                            value: value.clone(),
                        });
                    }
                    InstKind::Eval { value } => {
                        let mut slots = Vec::new();
                        push_rvalue_slots(value, &mut slots);
                        for s in slots {
                            uses.entry(s).or_default().push((bi, ii));
                        }
                    }
                }
            }
            let mut tslots = Vec::new();
            match &block.term {
                Term::Branch { cond, .. } => {
                    if let Operand::Slot(s) = cond {
                        tslots.push(*s);
                    }
                }
                Term::Ret { value: Some(v), .. } => {
                    if let Operand::Slot(s) = v {
                        tslots.push(*s);
                    }
                }
                _ => {}
            }
            for s in tslots {
                uses.entry(s).or_default().push((bi, usize::MAX));
            }
        }

        let mut transfer_slots = std::collections::BTreeSet::new();
        for plan in self.map.insts.values() {
            for t in plan.pre.iter().chain(plan.post.iter()) {
                if let Some(s) = t.slot {
                    transfer_slots.insert(s);
                }
            }
        }
        for t in &self.map.entry {
            if let Some(s) = t.slot {
                transfer_slots.insert(s);
            }
        }
        let mut special: std::collections::BTreeSet<ProgramPoint> =
            std::collections::BTreeSet::new();
        special.extend(self.skip_points.iter().copied());
        special.extend(self.zero_skip_points.iter().copied());
        special.extend(self.zero_add_points.keys().copied());
        special.extend(self.parity_points.keys().copied());
        special.extend(self.mask_cmp_points.keys().copied());
        special.extend(self.branch_fuse.keys().copied());

        let map = self.map;
        let func = self.func;
        let live = self.live;
        let env = FoldEnv {
            func,
            map,
            defs: &defs,
            uses: &uses,
            transfer_slots: &transfer_slots,
            special: &special,
            read_point: ProgramPoint(0),
        };

        let mut skip_points: std::collections::BTreeSet<ProgramPoint> =
            std::collections::BTreeSet::new();
        let mut mem_addrs: std::collections::BTreeMap<ProgramPoint, MemAddr> =
            std::collections::BTreeMap::new();
        let mut folded_loads: std::collections::BTreeMap<(ProgramPoint, SlotId), MemAddr> =
            std::collections::BTreeMap::new();

        // Фаза 1: загрузка одним использованием в арифметике -> memory-операнд.
        for (bi, block) in func.blocks.iter().enumerate() {
            let start = live.blocks.get(&block.id).map(|b| b.start.0).unwrap_or(0);
            for (idx, inst) in block.insts.iter().enumerate() {
                let point = ProgramPoint(start + 2 * idx as u32);
                if special.contains(&point) || skip_points.contains(&point) {
                    continue;
                }
                if !env.plan_simple(point) {
                    continue;
                }
                let value = match &inst.kind {
                    InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
                };
                let Rvalue::Builtin { op, args } = value else {
                    continue;
                };
                let Some(comm) = mem_fold_op_class(op) else {
                    continue;
                };
                if args.len() != 2 {
                    continue;
                }
                let c1 = env.load_candidate(&args[1], bi, idx, point);
                let chosen = if let Some(c1) = c1 {
                    Some(c1)
                } else if comm {
                    env.load_candidate(&args[0], bi, idx, point)
                } else {
                    None
                };
                if let Some((slot, load_pt, mem, addr_defs)) = chosen {
                    skip_points.insert(load_pt);
                    for (_, dp) in addr_defs {
                        skip_points.insert(dp);
                    }
                    folded_loads.insert((point, slot), mem);
                }
            }
        }

        // Фаза 2: адресация оставшихся load/store без временных.
        for (bi, block) in func.blocks.iter().enumerate() {
            let start = live.blocks.get(&block.id).map(|b| b.start.0).unwrap_or(0);
            for (idx, inst) in block.insts.iter().enumerate() {
                let point = ProgramPoint(start + 2 * idx as u32);
                if special.contains(&point) || skip_points.contains(&point) {
                    continue;
                }
                if !env.plan_simple(point) {
                    continue;
                }
                let value = match &inst.kind {
                    InstKind::Assign { value, .. } | InstKind::Eval { value } => value,
                };
                let Rvalue::Builtin { op, args } = value else {
                    continue;
                };
                if !is_regular_mem_op(op) || args.len() < 2 {
                    continue;
                }
                if let Some((mem, addr_defs, _)) = env.make_mem(&args[0], &args[1], bi, idx, point)
                {
                    for (_, dp) in addr_defs {
                        skip_points.insert(dp);
                    }
                    mem_addrs.insert(point, mem);
                }
            }
        }

        self.fold_skips = skip_points;
        self.mem_addrs = mem_addrs;
        self.folded_loads = folded_loads;
    }

    fn old_home(&self, slot: SlotId, point: ProgramPoint) -> Option<Location> {
        let mut best: Option<(u32, Location)> = None;
        for p in &self.map.pieces {
            if p.slot != slot {
                continue;
            }
            if p.segment.end < point && p.segment.start < point {
                let end = p.segment.end.0;
                if best.map_or(true, |(e, _)| end > e) {
                    best = Some((end, p.location));
                }
            }
        }
        if let Some((_, loc)) = best {
            return Some(loc);
        }
        // Текущий юнит (если сегмент сквозной).
        self.read_home(slot, point)
    }

    fn emit_mask_cmp(
        &mut self,
        mc: &MaskCmp,
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let and_plan = self
            .map
            .plan(mc.and_point)
            .cloned()
            .unwrap_or_else(|| panic!("emit_ra: нет плана and {}", mc.and_point.0));
        let args = self.bind_args(std::slice::from_ref(&mc.v), &and_plan, mc.and_point, false);
        self.load_gpr_arg(&args[0], "r11", span)?;
        self.ins(&format!("test r11, {}", mc.k));
        if mc.eq {
            self.ins("sete cl");
        } else {
            self.ins("setne cl");
        }
        self.ins("movzx rcx, cl");
        self.commit_gpr(dst, "rcx");
        Ok(())
    }

    fn emit_parity(
        &mut self,
        plan: &InstPlan,
        pe: &ParityEmit,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        let dst_loc = plan.dst.map(|d| d.location);
        let ty = self.slot_ty(pe.dst);
        let work = match dst_loc {
            Some(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
            _ => "r11".to_string(),
        };
        // Старое значение x в рабочем регистре.
        if let Some(old) = self.old_home(pe.dst, point) {
            match old {
                Location::Reg(RegId::Gpr(r)) => {
                    if r.name64 != work {
                        self.ins(&format!("mov {work}, {}", r.name64));
                    }
                }
                Location::Frame(off) => {
                    self.ins(&format!("mov {work}, {}", rbp_mem(off)));
                }
                Location::Reg(RegId::Xmm(_)) => {}
            }
        }
        // other = x*3+1 и т.п. во временный rcx.
        let ro = "rcx";
        match pe.mul {
            0 => {
                self.ins(&format!("mov {ro}, {}", pe.add));
            }
            m @ (3 | 5 | 9) => {
                let scale = match m {
                    3 => 2,
                    5 => 4,
                    _ => 8,
                };
                self.ins(&format!(
                    "lea {ro}, [{work}+{work}*{scale}{}]",
                    disp(pe.add)
                ));
            }
            m => {
                self.ins(&format!("imul {ro}, {work}, {m}"));
                if pe.add != 0 {
                    self.ins(&format!("add {ro}, {}", pe.add));
                }
            }
        }
        self.ins(&format!("shr {work}, 1"));
        let cc = if pe.shift_then == pe.cond_is_eq {
            "cmovc"
        } else {
            "cmovnc"
        };
        self.ins(&format!("{cc} {work}, {ro}"));
        self.commit_gpr(dst_loc, &work);
        let _ = (ty, &pe.other);
        let _ = span;
        Ok(())
    }

    fn emit_zero_add(
        &mut self,
        op: &str,
        ty: Ty,
        plan: &InstPlan,
        point: ProgramPoint,
        dst_loc: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let zero_base = self
            .zero_vec_regs
            .get(&ty.is_256bit())
            .cloned()
            .unwrap_or_else(|| "xmm14".to_string());
        let zero_arg = Arg::Loc(Location::Reg(RegId::Xmm(static_xmm(&zero_base))));
        let args_all = self.bind_plan_args_raw(plan, point);
        let mut args = args_all;
        if !args.is_empty() {
            args[0] = zero_arg;
        }
        self.emit_vec_bin(op, ty, &args, dst_loc, None, span)
    }

    fn bind_plan_args_raw(&self, plan: &InstPlan, point: ProgramPoint) -> Vec<Arg> {
        let mut out = Vec::new();
        for op in &plan.operands {
            let loc = self.read_home(op.slot, point).unwrap_or(op.location);
            out.push(Arg::Loc(loc));
        }
        out
    }
}

impl Emit<'_> {
    fn ins(&mut self, s: &str) {
        self.cg.ins(s);
    }

    fn label(&mut self, s: &str) {
        self.cg.label(s);
    }

    fn comment(&mut self, s: &str) {
        self.cg.comment(s);
    }

    fn new_label(&mut self, kind: &str) -> String {
        self.cg.new_label(kind)
    }

    fn slot_ty(&self, id: SlotId) -> Ty {
        self.func.slots.get(id.0).map(|s| s.ty).unwrap_or(Ty::I64)
    }

    fn phys64(&self, name: &str) -> PhysReg {
        target::GPR_ALL
            .iter()
            .copied()
            .find(|r| r.name64 == name)
            .unwrap_or_else(|| panic!("emit_ra: неизвестный GPR `{name}`"))
    }

    fn gpr8(&self, name: &str) -> &'static str {
        self.phys64(name).name8
    }

    fn gpr16(&self, name: &str) -> &'static str {
        self.phys64(name).name16
    }

    fn gpr32(&self, name: &str) -> &'static str {
        self.phys64(name).name32
    }

    fn xreg(&self, base: &str, ty: Ty) -> String {
        if ty.is_256bit() {
            if let Some(rest) = base.strip_prefix("xmm") {
                format!("ymm{rest}")
            } else {
                base.to_string()
            }
        } else if let Some(rest) = base.strip_prefix("ymm") {
            format!("xmm{rest}")
        } else {
            base.to_string()
        }
    }

    fn gpr_out(&self, dst: Option<Location>) -> String {
        match dst {
            Some(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
            _ => "r11".to_string(),
        }
    }

    fn xmm_out(&self, dst: Option<Location>) -> String {
        match dst {
            Some(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => "xmm15".to_string(),
        }
    }

    fn read_home(&self, slot: SlotId, point: ProgramPoint) -> Option<Location> {
        let mut best: Option<((u32, u32), Location)> = None;
        for p in &self.map.pieces {
            if p.slot != slot || !p.segment.contains(point) {
                continue;
            }
            let key = (p.segment.end.0, p.segment.start.0);
            if best.map_or(true, |(k, _)| key < k) {
                best = Some((key, p.location));
            }
        }
        best.map(|(_, l)| l)
    }

    fn bind_args(
        &self,
        operands: &[Operand],
        plan: &InstPlan,
        point: ProgramPoint,
        pre_homes: bool,
    ) -> Vec<Arg> {
        let mut out = Vec::with_capacity(operands.len());
        let mut j = 0usize;
        for op in operands {
            match op {
                Operand::Slot(id) => {
                    let mut found = None;
                    for k in j..plan.operands.len() {
                        if plan.operands[k].slot == *id {
                            found = Some(k);
                            break;
                        }
                    }
                    let k = found.unwrap_or(j.min(plan.operands.len().saturating_sub(1)));
                    let loc = if pre_homes {
                        self.read_home(*id, point)
                            .unwrap_or(plan.operands[k].location)
                    } else {
                        plan.operands[k].location
                    };
                    j = k + 1;
                    out.push(Arg::Loc(loc));
                }
                Operand::Const(c) => out.push(Arg::Const(c.clone())),
            }
        }
        out
    }

    fn materialize_int_const(
        &mut self,
        c: &Const,
        reg: &str,
        span: Span,
    ) -> Result<(), CodegenError> {
        match &c.value {
            ConstValue::Int(v) => {
                self.ins(&format!("mov {reg}, {v}"));
                Ok(())
            }
            ConstValue::Str(s) => {
                let label = self.cg.intern_str(s);
                self.ins(&format!("lea {reg}, [rel {label}]"));
                Ok(())
            }
            _ => Err(codegen_error_reason(
                "unsupported_operation",
                "ожидалась целочисленная константа или строка",
                span,
            )
            .with_detail("operation", "const")),
        }
    }

    fn load_gpr_arg(&mut self, arg: &Arg, reg: &str, span: Span) -> Result<(), CodegenError> {
        match arg {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => {
                if r.name64 != reg {
                    self.ins(&format!("mov {reg}, {}", r.name64));
                }
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("mov {reg}, {}", rbp_mem(*off)));
            }
            Arg::Loc(Location::Reg(RegId::Xmm(_))) => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "ожидался целочисленный операнд в регистре GPR",
                    span,
                ));
            }
            Arg::Const(c) => self.materialize_int_const(c, reg, span)?,
        }
        Ok(())
    }

    fn load_loc_gpr(&mut self, loc: Location, reg: &str) {
        match loc {
            Location::Reg(RegId::Gpr(r)) => {
                if r.name64 != reg {
                    self.ins(&format!("mov {reg}, {}", r.name64));
                }
            }
            Location::Frame(off) => self.ins(&format!("mov {reg}, {}", rbp_mem(off))),
            Location::Reg(RegId::Xmm(_)) => {}
        }
    }

    fn store_gpr_frame(&mut self, off: i32, reg: &str) {
        self.ins(&format!("mov {}, {reg}", rbp_mem(off)));
    }

    fn load_frame_xmm(&mut self, off: i32, ty: Ty, dst_base: &str) {
        let dst = self.xreg(dst_base, ty);
        let m = match ty {
            Ty::F32 => "vmovss",
            Ty::F64 => "vmovsd",
            Ty::Vec4i => "vmovdqu",
            _ => "vmovups",
        };
        self.ins(&format!("{m} {dst}, {}", rbp_mem(off)));
    }

    fn store_xmm_frame(&mut self, off: i32, ty: Ty, src_base: &str) {
        let src = self.xreg(src_base, ty);
        let m = match ty {
            Ty::F32 => "vmovss",
            Ty::F64 => "vmovsd",
            Ty::Vec4i => "vmovdqu",
            _ => "vmovups",
        };
        self.ins(&format!("{m} {}, {src}", rbp_mem(off)));
    }

    fn load_xmm_arg(
        &mut self,
        arg: &Arg,
        ty: Ty,
        base: &str,
        span: Span,
    ) -> Result<(), CodegenError> {
        let dst = self.xreg(base, ty);
        match arg {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => {
                let src = self.xreg(name, ty);
                if src != dst {
                    self.ins(&format!("vmovaps {dst}, {src}"));
                }
            }
            Arg::Loc(Location::Frame(off)) => {
                let m = match ty {
                    Ty::F32 => "vmovss",
                    Ty::F64 => "vmovsd",
                    Ty::Vec4i => "vmovdqu",
                    _ => "vmovups",
                };
                self.ins(&format!("{m} {dst}, {}", rbp_mem(*off)));
            }
            Arg::Loc(Location::Reg(RegId::Gpr(_))) => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "ожидался вещественный/векторный операнд",
                    span,
                ));
            }
            Arg::Const(c) => match &c.value {
                ConstValue::Float(v) => {
                    let label = self.cg.f64_const(*v);
                    self.comment(&format!("f64 {v}"));
                    self.ins(&format!("vmovsd {dst}, [rel {label}]"));
                }
                ConstValue::Float32(v) => {
                    let label = self.cg.f32_const(*v);
                    self.comment(&format!("f32 {v}"));
                    self.ins(&format!("vmovss {dst}, [rel {label}]"));
                }
                ConstValue::Int(v) => {
                    let t = self.cg.f64_const(*v as f64);
                    self.ins(&format!("vmovsd {dst}, [rel {t}]"));
                }
                ConstValue::Str(_) => {
                    return Err(codegen_error_reason(
                        "unsupported_operation",
                        "строка не может быть вещественным операндом",
                        span,
                    ));
                }
            },
        }
        Ok(())
    }

    fn commit_gpr(&mut self, dst: Option<Location>, out: &str) {
        match dst {
            Some(Location::Reg(RegId::Gpr(r))) => {
                if r.name64 != out {
                    self.ins(&format!("mov {}, {out}", r.name64));
                }
            }
            Some(Location::Frame(off)) => self.store_gpr_frame(off, out),
            _ => {}
        }
    }

    fn commit_xmm(&mut self, dst: Option<Location>, ty: Ty, out_base: &str) {
        match dst {
            Some(Location::Reg(RegId::Xmm(name))) => {
                if name != out_base {
                    let d = self.xreg(name, ty);
                    let s = self.xreg(out_base, ty);
                    self.ins(&format!("vmovaps {d}, {s}"));
                }
            }
            Some(Location::Frame(off)) => self.store_xmm_frame(off, ty, out_base),
            _ => {}
        }
    }

    fn emit_transfer(&mut self, t: &Transfer, span: Span) -> Result<(), CodegenError> {
        let ty = match t.slot {
            Some(slot) => self.slot_ty(slot),
            None => match &t.from {
                Source::Const(c) => c.ty,
                Source::Location(Location::Reg(RegId::Gpr(_))) => Ty::I64,
                Source::Location(Location::Reg(RegId::Xmm(_))) => Ty::F64,
                Source::Location(Location::Frame(_)) => Ty::I64,
            },
        };
        match t.to {
            Location::Reg(RegId::Gpr(dst)) => match &t.from {
                Source::Location(Location::Reg(RegId::Gpr(src))) => {
                    if src.name64 != dst.name64 {
                        self.ins(&format!("mov {}, {}", dst.name64, src.name64));
                    }
                }
                Source::Location(Location::Frame(off)) => {
                    self.ins(&format!("mov {}, {}", dst.name64, rbp_mem(*off)));
                }
                Source::Location(Location::Reg(RegId::Xmm(_))) => {
                    return Err(codegen_error_reason(
                        "unsupported_operation",
                        "пересылка XMM → GPR не реализована",
                        span,
                    ));
                }
                Source::Const(c) => self.materialize_int_const(c, dst.name64, span)?,
            },
            Location::Reg(RegId::Xmm(dst_base)) => {
                let dst = self.xreg(dst_base, ty);
                match &t.from {
                    Source::Location(Location::Reg(RegId::Xmm(src_base))) => {
                        let src = self.xreg(src_base, ty);
                        if src != dst {
                            self.ins(&format!("vmovaps {dst}, {src}"));
                        }
                    }
                    Source::Location(Location::Frame(off)) => {
                        self.load_frame_xmm(*off, ty, dst_base);
                    }
                    Source::Location(Location::Reg(RegId::Gpr(_))) => {
                        return Err(codegen_error_reason(
                            "unsupported_operation",
                            "пересылка GPR → XMM не реализована",
                            span,
                        ));
                    }
                    Source::Const(c) => match &c.value {
                        ConstValue::Float(v) => {
                            let label = self.cg.f64_const(*v);
                            self.comment(&format!("f64 {v}"));
                            self.ins(&format!("vmovsd {dst}, [rel {label}]"));
                        }
                        ConstValue::Float32(v) => {
                            let label = self.cg.f32_const(*v);
                            self.comment(&format!("f32 {v}"));
                            self.ins(&format!("vmovss {dst}, [rel {label}]"));
                        }
                        _ => {
                            return Err(codegen_error_reason(
                                "unsupported_operation",
                                "неподдерживаемая константа в XMM-пересылке",
                                span,
                            ));
                        }
                    },
                }
            }
            Location::Frame(off) => match &t.from {
                Source::Location(Location::Reg(RegId::Gpr(src))) => {
                    self.store_gpr_frame(off, src.name64);
                }
                Source::Location(Location::Reg(RegId::Xmm(src_base))) => {
                    self.store_xmm_frame(off, ty, src_base);
                }
                Source::Location(Location::Frame(off2)) => match cls_of(ty) {
                    Cls::Int => {
                        self.ins(&format!("mov r11, {}", rbp_mem(*off2)));
                        self.store_gpr_frame(off, "r11");
                    }
                    _ => {
                        self.load_frame_xmm(*off2, ty, "xmm15");
                        self.store_xmm_frame(off, ty, "xmm15");
                    }
                },
                Source::Const(c) => match cls_of(c.ty) {
                    Cls::Int => {
                        self.materialize_int_const(c, "r11", span)?;
                        self.store_gpr_frame(off, "r11");
                    }
                    _ => match &c.value {
                        ConstValue::Float(v) => {
                            let label = self.cg.f64_const(*v);
                            self.ins(&format!("vmovsd xmm15, [rel {label}]"));
                            self.store_xmm_frame(off, c.ty, "xmm15");
                        }
                        ConstValue::Float32(v) => {
                            let label = self.cg.f32_const(*v);
                            self.ins(&format!("vmovss xmm15, [rel {label}]"));
                            self.store_xmm_frame(off, c.ty, "xmm15");
                        }
                        _ => {}
                    },
                },
            },
        }
        Ok(())
    }

    fn call_aligned(&mut self, label: &str) {
        let pad = (16 - self.cg.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.cg.depth += pad;
        }
        self.ins(&format!("call {label}"));
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.cg.depth -= pad;
        }
    }

    fn run(&mut self) -> Result<(), CodegenError> {
        self.cg.slots.clear();
        self.cg.promoted.clear();
        self.cg.exhausted_live = 0;
        self.cg.int_next = 0;
        self.cg.vec_next = 0;
        self.cg.depth = 0;
        self.prepare_analysis()?;
        self.prepare_fold();

        let frame_size = self.map.frame_size;
        let callee: Vec<PhysReg> = self.map.callee_saved.clone();
        let is_start = self.func.name == "_start";
        let callee_bytes = 8 * callee.len() as u32;
        let base = align_u32(frame_size + callee_bytes, 16);
        let total = base + if is_start { 8 } else { 0 };

        self.cg
            .comment(&format!("---- функция {} (IR) ----", self.func.name));
        let fname = self.func.name.clone();
        self.label(&fname);
        self.comment("пролог: кадр стека");
        self.ins("push rbp");
        self.ins("mov rbp, rsp");
        if total > 0 {
            self.ins(&format!("sub rsp, {total}"));
        }
        for (i, reg) in callee.iter().enumerate() {
            let off = -(frame_size as i32) - 8 * (i as i32 + 1);
            self.ins(&format!("mov {}, {}", rbp_mem(off), reg.name64));
        }
        if is_start {
            self.ins("lea rax, [rbp + 8]");
            self.ins("mov [rel __rt_initial_rsp], rax");
            if self.cg.bounds_check {
                self.cg.need_bounds_check = true;
                self.ins("mov rdi, rax");
                self.ins("call __rt_argv_register");
            }
        }
        let entry = self.map.entry.clone();
        for t in &entry {
            self.emit_transfer(t, self.func.span)?;
        }
        let zregs = self.zero_vec_regs.clone();
        for (is256, base) in zregs {
            let ty = if is256 { Ty::Vec8f } else { Ty::Vec4f };
            let w = self.xreg(&base, ty);
            self.comment(&format!(
                "(нулевой вектор {} бит)",
                if is256 { 256 } else { 128 }
            ));
            self.ins(&format!("vxorps {w}, {w}, {w}"));
        }

        let layout_idx = super::lower::compute_layout(self.func);
        let order: Vec<crate::ir::BlockId> =
            layout_idx.iter().map(|&i| self.func.blocks[i].id).collect();
        for (pos, &id) in order.iter().enumerate() {
            let block = self
                .func
                .blocks
                .get(id.0)
                .cloned()
                .unwrap_or_else(|| panic!("emit_ra: нет блока bb{}", id.0));
            let bl = self
                .live
                .blocks
                .get(&id)
                .cloned()
                .unwrap_or_else(|| panic!("emit_ra: нет liveness блока bb{}", id.0));
            let label = block_label(self.fn_index, id);
            self.label(&label);
            for (index, inst) in block.insts.iter().enumerate() {
                let point = ProgramPoint(bl.start.0 + 2 * index as u32);
                if self.skip_points.contains(&point)
                    || self.zero_skip_points.contains(&point)
                    || self.fold_skips.contains(&point)
                {
                    continue;
                }
                let plan = self
                    .map
                    .plan(point)
                    .cloned()
                    .unwrap_or_else(|| panic!("emit_ra: нет плана точки {}", point.0));
                self.emit_inst(inst, &plan, point)?;
            }
            let term_point = bl.terminator;
            let plan = self
                .map
                .plan(term_point)
                .cloned()
                .unwrap_or_else(|| panic!("emit_ra: нет плана терминатора {}", term_point.0));
            let next = order.get(pos + 1).copied();
            self.emit_term(&block.term, &plan, term_point, next)?;
        }
        Ok(())
    }

    fn emit_inst(
        &mut self,
        inst: &Inst,
        plan: &InstPlan,
        point: ProgramPoint,
    ) -> Result<(), CodegenError> {
        let span = inst.span;
        let (value, dst_slot) = match &inst.kind {
            InstKind::Assign { dst, value } => (value, Some(*dst)),
            InstKind::Eval { value } => (value, None),
        };
        if self.cg.bounds_check {
            self.emit_bounds_guard(value, plan, point, span)?;
        }
        for t in &plan.pre {
            self.emit_transfer(t, span)?;
        }
        let dst_loc = plan.dst.map(|d| d.location);
        if let Some(mc) = self.mask_cmp_points.get(&point).cloned() {
            self.emit_mask_cmp(&mc, plan.dst.map(|d| d.location), span)?;
            for t in &plan.post {
                self.emit_transfer(t, span)?;
            }
            return Ok(());
        }
        if let Some((ty, op)) = self.zero_add_points.get(&point).cloned() {
            self.emit_zero_add(&op, ty, plan, point, dst_loc, span)?;
            for t in &plan.post {
                self.emit_transfer(t, span)?;
            }
            return Ok(());
        }
        if let Some(pe) = self.parity_points.get(&point).cloned() {
            self.emit_parity(plan, &pe, point, span)?;
            for t in &plan.post {
                self.emit_transfer(t, span)?;
            }
            return Ok(());
        }
        match value {
            Rvalue::Const(c) => self.emit_const_assign(c, dst_loc, dst_slot, span)?,
            Rvalue::Copy(src) => self.emit_copy(*src, dst_loc, dst_slot, plan, span)?,
            Rvalue::Builtin { op, args } => {
                self.emit_builtin(op, args, plan, dst_loc, dst_slot, point, span)?
            }
            Rvalue::Call { callee, .. } => {
                self.comment(&format!("(call {callee} ...)"));
                self.call_aligned(callee);
            }
            Rvalue::Spawn {
                worker,
                stack_top,
                arg,
            } => {
                self.emit_spawn(worker, stack_top, arg, plan, point, dst_loc, span)?;
            }
            Rvalue::Select {
                cond,
                then_value,
                else_value,
            } => {
                self.emit_select(
                    cond, then_value, else_value, plan, point, dst_loc, dst_slot, span,
                )?;
            }
            Rvalue::MulAddConst { x, mul, add } => {
                self.emit_mul_add_const(x, *mul, *add, plan, point, dst_loc, span)?;
            }
        }
        for t in &plan.post {
            self.emit_transfer(t, span)?;
        }
        Ok(())
    }

    fn emit_term(
        &mut self,
        term: &Term,
        plan: &InstPlan,
        point: ProgramPoint,
        next: Option<crate::ir::BlockId>,
    ) -> Result<(), CodegenError> {
        for t in &plan.pre {
            self.emit_transfer(t, term.span())?;
        }
        match term {
            Term::Jump { target, .. } => {
                if next != Some(*target) {
                    self.ins(&format!("jmp {}", block_label(self.fn_index, *target)));
                }
            }
            Term::Branch {
                cond,
                then_bb,
                else_bb,
                span,
            } => {
                let then_lbl = block_label(self.fn_index, *then_bb);
                let else_lbl = block_label(self.fn_index, *else_bb);
                self.comment("(условие)");
                if let Some(bf) = self.branch_fuse.get(&point).cloned() {
                    let (cc, inv) = if let Some((v, k, and_pt)) = bf.mask.clone() {
                        let and_plan = self
                            .map
                            .plan(and_pt)
                            .cloned()
                            .unwrap_or_else(|| panic!("emit_ra: нет плана and {}", and_pt.0));
                        let args =
                            self.bind_args(std::slice::from_ref(&v), &and_plan, and_pt, false);
                        self.load_gpr_arg(&args[0], "r11", *span)?;
                        self.ins(&format!("test r11, {k}"));
                        if bf.op == "i64.eq" {
                            ("je", "jne")
                        } else {
                            ("jne", "je")
                        }
                    } else {
                        let cmp_plan = self.map.plan(bf.cmp_point).cloned().unwrap_or_else(|| {
                            panic!("emit_ra: нет плана сравнения {}", bf.cmp_point.0)
                        });
                        let args = self.bind_args(&bf.args, &cmp_plan, bf.cmp_point, false);
                        match (&args[0], &args[1]) {
                            (
                                Arg::Loc(Location::Reg(RegId::Gpr(lhs))),
                                Arg::Const(Const {
                                    value: ConstValue::Int(v),
                                    ..
                                }),
                            ) if i32::try_from(*v).is_ok() => {
                                self.ins(&format!("cmp {}, {v}", lhs.name64));
                            }
                            (
                                Arg::Loc(Location::Reg(RegId::Gpr(lhs))),
                                Arg::Loc(Location::Reg(RegId::Gpr(rhs))),
                            ) => {
                                self.ins(&format!("cmp {}, {}", lhs.name64, rhs.name64));
                            }
                            _ => {
                                self.load_gpr_arg(&args[0], "r11", *span)?;
                                let rhs_imm = match &args[1] {
                                    Arg::Const(Const {
                                        value: ConstValue::Int(v),
                                        ..
                                    }) if i32::try_from(*v).is_ok() => Some(*v),
                                    _ => None,
                                };
                                if let Some(v) = rhs_imm {
                                    self.ins(&format!("cmp r11, {v}"));
                                } else {
                                    self.load_gpr_arg(&args[1], "rcx", *span)?;
                                    self.ins("cmp r11, rcx");
                                }
                            }
                        }
                        match bf.op.as_str() {
                            "i64.eq" => ("je", "jne"),
                            "i64.ne" => ("jne", "je"),
                            "i64.lt" => ("jl", "jge"),
                            "i64.le" => ("jle", "jg"),
                            "i64.gt" => ("jg", "jle"),
                            _ => ("jge", "jl"),
                        }
                    };
                    if self.cg.bounds_check {
                        self.ins(&format!("{cc} {then_lbl}"));
                        self.ins(&format!("jmp {else_lbl}"));
                    } else if next == Some(*then_bb) {
                        self.ins(&format!("{inv} {else_lbl}"));
                    } else if next == Some(*else_bb) {
                        self.ins(&format!("{cc} {then_lbl}"));
                    } else {
                        self.ins(&format!("{cc} {then_lbl}"));
                        self.ins(&format!("jmp {else_lbl}"));
                    }
                    return Ok(());
                }
                match cond {
                    Operand::Const(c) => {
                        let truthy = match &c.value {
                            ConstValue::Int(v) => *v != 0,
                            ConstValue::Float(v) => *v != 0.0,
                            ConstValue::Float32(v) => *v != 0.0,
                            ConstValue::Str(_) => true,
                        };
                        let target = if truthy { *then_bb } else { *else_bb };
                        if next != Some(target) {
                            let lbl = if truthy { then_lbl } else { else_lbl };
                            self.ins(&format!("jmp {lbl}"));
                        }
                    }
                    Operand::Slot(_) => {
                        let loc = plan.operands.first().map(|op| op.location).ok_or_else(|| {
                            codegen_error_reason(
                                "unsupported_operation",
                                "нет операнда условия ветвления",
                                *span,
                            )
                        })?;
                        match loc {
                            Location::Reg(RegId::Gpr(r)) => {
                                self.ins(&format!("test {}, {}", r.name64, r.name64));
                            }
                            Location::Frame(off) => {
                                self.ins(&format!("cmp qword {}, 0", rbp_mem(off)));
                            }
                            Location::Reg(RegId::Xmm(_)) => {
                                return Err(codegen_error_reason(
                                    "unsupported_operation",
                                    "условие ветвления должно быть i64",
                                    *span,
                                ));
                            }
                        }
                        if next == Some(*else_bb) {
                            self.ins(&format!("jnz {then_lbl}"));
                        } else if next == Some(*then_bb) {
                            self.ins(&format!("jz {else_lbl}"));
                        } else {
                            self.ins(&format!("jnz {then_lbl}"));
                            self.ins(&format!("jmp {else_lbl}"));
                        }
                    }
                }
            }
            Term::Ret { .. } => {
                self.comment("(ret ...)");
                self.emit_epilogue();
            }
            Term::Unreachable { .. } => {}
        }
        Ok(())
    }

    fn emit_epilogue(&mut self) {
        let frame_size = self.map.frame_size;
        let callee: Vec<PhysReg> = self.map.callee_saved.clone();
        for (i, reg) in callee.iter().enumerate() {
            let off = -(frame_size as i32) - 8 * (i as i32 + 1);
            self.ins(&format!("mov {}, {}", reg.name64, rbp_mem(off)));
        }
        self.ins("leave");
        self.ins("ret");
    }

    // -----------------------------------------------------------------
    // Bounds-check guards (эмитятся ДО plan.pre)
    // -----------------------------------------------------------------

    fn saved_operand_regs(&self, plan: &InstPlan, point: ProgramPoint) -> Vec<PhysReg> {
        let caller = target::active().registers.caller_saved;
        let mut out: Vec<PhysReg> = Vec::new();
        for op in &plan.operands {
            let loc = self.read_home(op.slot, point).unwrap_or(op.location);
            if let Location::Reg(RegId::Gpr(reg)) = loc {
                if caller.contains(&reg) && !out.contains(&reg) {
                    out.push(reg);
                }
            }
        }
        out
    }

    fn push_saved(&mut self, regs: &[PhysReg]) {
        for reg in regs {
            self.ins(&format!("push {}", reg.name64));
            self.cg.depth += 8;
        }
    }

    fn pop_saved(&mut self, regs: &[PhysReg]) {
        for reg in regs.iter().rev() {
            self.ins(&format!("pop {}", reg.name64));
            self.cg.depth -= 8;
        }
    }

    fn bc_call_aligned(&mut self, span: Span) {
        let pad = (16 - self.cg.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.cg.depth += pad;
        }
        self.cg.bc_call(span);
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.cg.depth -= pad;
        }
    }

    fn compute_addr_r11(&mut self, ptr: &Arg, off: &Arg, span: Span) -> Result<(), CodegenError> {
        self.load_gpr_arg(ptr, "r11", span)?;
        match off {
            Arg::Const(c) => match &c.value {
                ConstValue::Int(v) => {
                    if *v != 0 {
                        if let Ok(v32) = i32::try_from(*v) {
                            self.ins(&format!("add r11, {v32}"));
                        } else {
                            self.ins(&format!("mov rcx, {v}"));
                            self.ins("add r11, rcx");
                        }
                    }
                }
                _ => {
                    return Err(codegen_error_reason(
                        "unsupported_operation",
                        "смещение адреса должно быть целым",
                        span,
                    ));
                }
            },
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => {
                self.ins(&format!("add r11, {}", r.name64));
            }
            Arg::Loc(Location::Frame(foff)) => {
                self.ins(&format!("add r11, {}", rbp_mem(*foff)));
            }
            Arg::Loc(Location::Reg(RegId::Xmm(_))) => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "смещение адреса должно быть целым",
                    span,
                ));
            }
        }
        Ok(())
    }

    fn guard_ptr_off(
        &mut self,
        ptr: &Arg,
        off: &Arg,
        width: usize,
        plan: &InstPlan,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        let saved = self.saved_operand_regs(plan, point);
        self.push_saved(&saved);
        self.compute_addr_r11(ptr, off, span)?;
        self.ins("mov rdi, r11");
        self.ins(&format!("mov esi, {width}"));
        self.bc_call_aligned(span);
        self.pop_saved(&saved);
        Ok(())
    }

    fn guard_ptr_size(
        &mut self,
        ptr: &Arg,
        size: usize,
        plan: &InstPlan,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        let zero = Arg::Const(Const::int(0, Ty::I64));
        self.guard_ptr_off(ptr, &zero, size, plan, point, span)
    }

    fn guard_ptr_len(
        &mut self,
        ptr: &Arg,
        len: &Arg,
        plan: &InstPlan,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        let saved = self.saved_operand_regs(plan, point);
        self.push_saved(&saved);
        self.compute_addr_r11(ptr, &Arg::Const(Const::int(0, Ty::I64)), span)?;
        self.load_gpr_arg(len, "rcx", span)?;
        self.ins("mov rdi, r11");
        self.ins("mov rsi, rcx");
        self.bc_call_aligned(span);
        self.pop_saved(&saved);
        Ok(())
    }

    fn guard_spawn(
        &mut self,
        top: &Arg,
        plan: &InstPlan,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        let saved = self.saved_operand_regs(plan, point);
        self.push_saved(&saved);
        self.load_gpr_arg(top, "r11", span)?;
        self.ins("and r11, -16");
        self.ins("sub r11, 16");
        self.ins("mov rdi, r11");
        self.ins("mov esi, 16");
        self.bc_call_aligned(span);
        self.pop_saved(&saved);
        Ok(())
    }

    fn guard_accept(
        &mut self,
        pargs: &[Arg],
        plan: &InstPlan,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.guard_ptr_size(&pargs[2], 4, plan, point, span)?;
        let skip = self.new_label("accept_bounds");
        // *addrlen (dword) в ecx, addr в r11
        self.load_gpr_arg(&pargs[2], "r11", span)?;
        self.ins("mov ecx, dword [r11]");
        self.load_gpr_arg(&pargs[1], "r11", span)?;
        self.ins("test r11, r11");
        self.ins(&format!("jz {skip}"));
        self.ins("test ecx, ecx");
        self.ins(&format!("jz {skip}"));
        let saved = self.saved_operand_regs(plan, point);
        self.push_saved(&saved);
        self.ins("mov rdi, r11");
        self.ins("mov rsi, rcx");
        self.bc_call_aligned(span);
        self.pop_saved(&saved);
        self.label(&skip);
        Ok(())
    }

    fn emit_bounds_guard(
        &mut self,
        value: &Rvalue,
        plan: &InstPlan,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        match value {
            Rvalue::Builtin { op, args } => {
                let pargs = self.bind_args(args, plan, point, true);
                match op.as_str() {
                    "load.i64" | "load.f64" | "load.f32" | "load.u8" | "load.u16" | "load.u32"
                    | "load.ptr" | "store.i64" | "store.f64" | "store.f32" | "store.u8"
                    | "store.u16" | "store.u32" | "store.ptr" => {
                        let width = mem_width(op);
                        self.guard_ptr_off(&pargs[0], &pargs[1], width, plan, point, span)?;
                    }
                    "atomic.load_i64" | "atomic.store_i64" | "atomic.add_i64" => {
                        self.guard_ptr_off(&pargs[0], &pargs[1], 8, plan, point, span)?;
                    }
                    "avx.load_ps" | "avx.load_pd" | "avx.store_ps" | "avx.store_pd" => {
                        self.guard_ptr_off(&pargs[0], &pargs[1], 32, plan, point, span)?;
                    }
                    "sse.load_ps" | "sse.load_epi32" | "sse.store_ps" | "sse.store_epi32" => {
                        self.guard_ptr_off(&pargs[0], &pargs[1], 16, plan, point, span)?;
                    }
                    "vec.load" => {
                        if let Some(d) = plan.dst {
                            let ty = self.slot_ty(d.slot);
                            let width = if ty.is_256bit() { 32 } else { 16 };
                            self.guard_ptr_off(&pargs[0], &pargs[1], width, plan, point, span)?;
                        }
                    }
                    "vec.store" => {
                        let ty = match args.get(2) {
                            Some(Operand::Slot(id)) => self.slot_ty(*id),
                            _ => Ty::Vec4f,
                        };
                        let width = if ty.is_256bit() { 32 } else { 16 };
                        self.guard_ptr_off(&pargs[0], &pargs[1], width, plan, point, span)?;
                    }
                    "sys.write" => {
                        self.guard_ptr_len(&pargs[1], &pargs[2], plan, point, span)?;
                    }
                    "sys.read" | "sys.connect" | "sys.bind" | "sys.getdents64" => {
                        self.guard_ptr_len(&pargs[1], &pargs[2], plan, point, span)?;
                    }
                    "sys.fstat" => {
                        self.guard_ptr_size(&pargs[1], 144, plan, point, span)?;
                    }
                    "sys.setsockopt" => {
                        self.guard_ptr_len(&pargs[3], &pargs[4], plan, point, span)?;
                    }
                    "sys.accept" => {
                        self.guard_accept(&pargs, plan, point, span)?;
                    }
                    "sys.clock_gettime" => {
                        self.guard_ptr_size(&pargs[1], 16, plan, point, span)?;
                    }
                    "sys.futex_wait" | "sys.futex_wake" => {
                        self.guard_ptr_size(&pargs[0], 4, plan, point, span)?;
                    }
                    _ => {}
                }
            }
            Rvalue::Spawn { stack_top, .. } => {
                let pargs = self.bind_args(std::slice::from_ref(stack_top), plan, point, true);
                if let Some(top) = pargs.first() {
                    self.guard_spawn(top, plan, point, span)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn align_guard_r11(&mut self) {
        self.cg.need_align_check = true;
        self.ins("push rdi");
        self.ins("lea rdi, [r11]");
        self.ins("test edi, 7");
        self.ins("jnz __rt_align_fail");
        self.ins("pop rdi");
    }

    // -----------------------------------------------------------------
    // Cпец-понижения и базовые формы
    // -----------------------------------------------------------------

    fn emit_const_assign(
        &mut self,
        c: &Const,
        dst: Option<Location>,
        dst_slot: Option<SlotId>,
        span: Span,
    ) -> Result<(), CodegenError> {
        if let Some(slot) = dst_slot {
            let ty = self.slot_ty(slot);
            match cls_of(ty) {
                Cls::Int => {
                    let out = self.gpr_out(dst);
                    self.materialize_int_const(c, &out, span)?;
                    self.commit_gpr(dst, &out);
                }
                _ => {
                    let out = self.xmm_out(dst);
                    match &c.value {
                        ConstValue::Float(v) => {
                            let label = self.cg.f64_const(*v);
                            self.comment(&format!("f64 {v}"));
                            let d = self.xreg(&out, ty);
                            self.ins(&format!("vmovsd {d}, [rel {label}]"));
                        }
                        ConstValue::Float32(v) => {
                            let label = self.cg.f32_const(*v);
                            self.comment(&format!("f32 {v}"));
                            let d = self.xreg(&out, ty);
                            self.ins(&format!("vmovss {d}, [rel {label}]"));
                        }
                        ConstValue::Int(v) => {
                            let label = self.cg.f64_const(*v as f64);
                            let d = self.xreg(&out, ty);
                            self.ins(&format!("vmovsd {d}, [rel {label}]"));
                        }
                        ConstValue::Str(_) => {}
                    }
                    self.commit_xmm(dst, ty, &out);
                }
            }
        }
        Ok(())
    }

    fn emit_copy(
        &mut self,
        src: SlotId,
        dst: Option<Location>,
        dst_slot: Option<SlotId>,
        plan: &InstPlan,
        _span: Span,
    ) -> Result<(), CodegenError> {
        let ty = dst_slot
            .map(|s| self.slot_ty(s))
            .unwrap_or_else(|| self.slot_ty(src));
        let src_loc = match plan.operands.first() {
            Some(op) => op.location,
            None => return Ok(()),
        };
        let Some(dst_loc) = dst else {
            return Ok(());
        };
        if src_loc == dst_loc {
            return Ok(());
        }
        match cls_of(ty) {
            Cls::Int => match dst_loc {
                Location::Reg(RegId::Gpr(r)) => {
                    self.load_loc_gpr(src_loc, r.name64);
                }
                Location::Frame(off) => {
                    self.load_loc_gpr(src_loc, "r11");
                    self.store_gpr_frame(off, "r11");
                }
                Location::Reg(RegId::Xmm(_)) => {}
            },
            _ => match dst_loc {
                Location::Reg(RegId::Xmm(name)) => match src_loc {
                    Location::Reg(RegId::Xmm(src_name)) => {
                        let d = self.xreg(name, ty);
                        let s = self.xreg(src_name, ty);
                        if d != s {
                            self.ins(&format!("vmovaps {d}, {s}"));
                        }
                    }
                    Location::Frame(off) => self.load_frame_xmm(off, ty, name),
                    Location::Reg(RegId::Gpr(_)) => {}
                },
                Location::Frame(off) => match src_loc {
                    Location::Reg(RegId::Xmm(name)) => {
                        self.store_xmm_frame(off, ty, name);
                    }
                    Location::Frame(src_off) => {
                        self.load_frame_xmm(src_off, ty, "xmm15");
                        self.store_xmm_frame(off, ty, "xmm15");
                    }
                    Location::Reg(RegId::Gpr(_)) => {}
                },
                Location::Reg(RegId::Gpr(_)) => {}
            },
        }
        Ok(())
    }

    fn emit_select(
        &mut self,
        cond: &Operand,
        then_value: &Operand,
        else_value: &Operand,
        plan: &InstPlan,
        point: ProgramPoint,
        dst: Option<Location>,
        dst_slot: Option<SlotId>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let ty = dst_slot.map(|s| self.slot_ty(s)).unwrap_or(Ty::I64);
        if cls_of(ty) != Cls::Int {
            return Err(codegen_error_reason(
                "unsupported_operation",
                "Select поддерживает только i64/u64",
                span,
            ));
        }
        let operands = vec![cond.clone(), then_value.clone(), else_value.clone()];
        let args = self.bind_args(&operands, plan, point, false);
        let out = self.gpr_out(dst);
        if let Arg::Const(c) = &args[0] {
            let truthy = match &c.value {
                ConstValue::Int(v) => *v != 0,
                ConstValue::Float(v) => *v != 0.0,
                ConstValue::Float32(v) => *v != 0.0,
                ConstValue::Str(_) => true,
            };
            let chosen = if truthy { &args[1] } else { &args[2] };
            self.load_gpr_arg(chosen, &out, span)?;
            self.commit_gpr(dst, &out);
            return Ok(());
        }
        // else -> rcx, then -> r11 (скретчи не пересекаются с локациями).
        self.load_gpr_arg(&args[2], "rcx", span)?;
        self.load_gpr_arg(&args[1], "r11", span)?;
        match &args[0] {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => {
                self.ins(&format!("test {}, {}", r.name64, r.name64));
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("cmp qword {}, 0", rbp_mem(*off)));
            }
            _ => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "условие Select должно быть i64",
                    span,
                ));
            }
        }
        self.ins("cmovnz rcx, r11");
        self.ins(&format!("mov {out}, rcx"));
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_mul_add_const(
        &mut self,
        x: &Operand,
        mul: i64,
        add: i64,
        plan: &InstPlan,
        point: ProgramPoint,
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let args = self.bind_args(std::slice::from_ref(x), plan, point, false);
        let xarg = &args[0];
        let out = self.gpr_out(dst);
        if let Arg::Const(Const {
            value: ConstValue::Int(v),
            ..
        }) = xarg
        {
            let result = v.wrapping_mul(mul).wrapping_add(add);
            self.ins(&format!("mov {out}, {result}"));
            self.commit_gpr(dst, &out);
            return Ok(());
        }
        self.load_gpr_arg(xarg, &out, span)?;
        match mul {
            3 => self.ins(&format!("lea {out}, [{out}+{out}*2{}]", disp(add))),
            5 => self.ins(&format!("lea {out}, [{out}+{out}*4{}]", disp(add))),
            9 => self.ins(&format!("lea {out}, [{out}+{out}*8{}]", disp(add))),
            _ => {
                self.ins(&format!("imul {out}, {out}, {mul}"));
                if add != 0 {
                    self.ins(&format!("add {out}, {add}"));
                }
            }
        }
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_spawn(
        &mut self,
        worker: &str,
        stack_top: &Operand,
        arg: &Operand,
        plan: &InstPlan,
        point: ProgramPoint,
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let operands = vec![stack_top.clone(), arg.clone()];
        let args = self.bind_args(&operands, plan, point, false);
        self.comment(&format!("(thread.spawn {worker} ...)"));
        // arg до изменения rsi (stack_top): возможен home в rsi.
        self.load_gpr_arg(&args[1], "r11", span)?;
        self.load_gpr_arg(&args[0], "rsi", span)?;
        self.ins("and rsi, -16");
        self.ins(&format!("lea rax, [rel {worker}]"));
        self.ins("mov [rsi-16], rax");
        self.ins("mov [rsi-8], r11");
        self.ins("sub rsi, 16");
        self.ins("mov edi, 0x50F00");
        self.ins("xor edx, edx");
        self.ins("xor r10d, r10d");
        self.ins("xor r8d, r8d");
        self.ins("mov eax, 56");
        self.ins("syscall");
        let child = self.new_label("spawn_child");
        let end = self.new_label("spawn_end");
        self.ins("test rax, rax");
        self.ins(&format!("jz {child}"));
        // Родитель: результат (pid/tid) из rax.
        match dst {
            Some(Location::Reg(RegId::Gpr(r))) => {
                if r.name64 != "rax" {
                    self.ins(&format!("mov {}, rax", r.name64));
                }
            }
            Some(Location::Frame(off)) => self.store_gpr_frame(off, "rax"),
            _ => {}
        }
        self.ins(&format!("jmp {end}"));
        self.label(&child);
        self.ins("mov r9, [rsp]");
        self.ins("mov rdi, [rsp+8]");
        self.ins("add rsp, 16");
        self.ins("xor ebp, ebp");
        self.ins("call r9");
        self.ins("xor edi, edi");
        self.ins("mov eax, 60");
        self.ins("syscall");
        self.label(&end);
        Ok(())
    }

    fn emit_setcc(&mut self, op: &str, reg64: &str) {
        let cc = match op {
            "i64.eq" => "sete",
            "i64.ne" => "setne",
            "i64.lt" => "setl",
            "i64.le" => "setle",
            "i64.gt" => "setg",
            "i64.ge" => "setge",
            _ => unreachable!(),
        };
        let r8 = self.gpr8(reg64).to_string();
        self.ins(&format!("{cc} {r8}"));
        self.ins(&format!("movzx {reg64}, {r8}"));
    }

    fn int_apply_rhs(
        &mut self,
        op: &str,
        out: &str,
        rhs: &Arg,
        span: Span,
    ) -> Result<(), CodegenError> {
        let is_cmp = is_int_cmp_op(op);
        let arith = match op {
            "i64.add" => "add",
            "i64.sub" => "sub",
            "i64.and" => "and",
            "i64.or" => "or",
            "i64.xor" => "xor",
            _ => "",
        };
        let mnem = if is_cmp {
            "cmp"
        } else if op == "i64.mul" {
            "imul"
        } else {
            arith
        };
        match rhs {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => {
                self.ins(&format!("{mnem} {out}, {}", r.name64));
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("{mnem} {out}, {}", rbp_mem(*off)));
            }
            Arg::Loc(Location::Reg(RegId::Xmm(_))) => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "ожидался целочисленный операнд",
                    span,
                ));
            }
            Arg::Const(c) => match &c.value {
                ConstValue::Int(v) => {
                    if is_cmp {
                        if i32::try_from(*v).is_ok() {
                            self.ins(&format!("cmp {out}, {v}"));
                        } else {
                            self.ins(&format!("mov rcx, {v}"));
                            self.ins(&format!("cmp {out}, rcx"));
                        }
                    } else if op == "i64.mul" {
                        match *v {
                            0 => self.ins(&format!("xor {out}, {out}")),
                            1 => {}
                            2 | 4 | 8 => self.ins(&format!("shl {out}, {}", v.trailing_zeros())),
                            3 => self.ins(&format!("lea {out}, [{out}+{out}*2]")),
                            5 => self.ins(&format!("lea {out}, [{out}+{out}*4]")),
                            9 => self.ins(&format!("lea {out}, [{out}+{out}*8]")),
                            _ => {
                                if i32::try_from(*v).is_ok() {
                                    self.ins(&format!("imul {out}, {out}, {v}"));
                                } else {
                                    self.ins(&format!("mov rcx, {v}"));
                                    self.ins(&format!("imul {out}, rcx"));
                                }
                            }
                        }
                    } else if i32::try_from(*v).is_ok() {
                        self.ins(&format!("{mnem} {out}, {v}"));
                    } else {
                        self.ins(&format!("mov rcx, {v}"));
                        self.ins(&format!("{mnem} {out}, rcx"));
                    }
                }
                ConstValue::Str(s) => {
                    let label = self.cg.intern_str(s);
                    self.ins(&format!("lea rcx, [rel {label}]"));
                    self.ins(&format!("{mnem} {out}, rcx"));
                }
                _ => {
                    return Err(codegen_error_reason(
                        "unsupported_operation",
                        "ожидалась целочисленная константа",
                        span,
                    ));
                }
            },
        }
        if is_cmp {
            self.emit_setcc(op, out);
        }
        Ok(())
    }

    fn emit_int_bin(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let out = self.gpr_out(dst);
        let lhs_reg = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => Some(r.name64),
            _ => None,
        };
        let rhs_reg = match &args[1] {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => Some(r.name64),
            _ => None,
        };
        if lhs_reg == Some(out.as_str()) {
            self.int_apply_rhs(op, &out, &args[1], span)?;
        } else if rhs_reg == Some(out.as_str()) {
            let tmp = if out == "r11" { "rcx" } else { "r11" };
            self.load_gpr_arg(&args[0], tmp, span)?;
            let mnem = if is_int_cmp_op(op) {
                "cmp"
            } else if op == "i64.mul" {
                "imul"
            } else {
                match op {
                    "i64.add" => "add",
                    "i64.sub" => "sub",
                    "i64.and" => "and",
                    "i64.or" => "or",
                    "i64.xor" => "xor",
                    _ => "",
                }
            };
            self.ins(&format!("{mnem} {tmp}, {out}"));
            if is_int_cmp_op(op) {
                self.emit_setcc(op, &out);
            } else {
                self.ins(&format!("mov {out}, {tmp}"));
            }
        } else {
            self.load_gpr_arg(&args[0], &out, span)?;
            self.int_apply_rhs(op, &out, &args[1], span)?;
        }
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_shift(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let mnem = match op {
            "i64.shl" => "shl",
            "i64.shr" => "shr",
            _ => "sar",
        };
        self.comment(&format!("({op} ...)"));
        let out = self.gpr_out(dst);
        self.load_gpr_arg(&args[0], &out, span)?;
        match &args[1] {
            Arg::Const(Const {
                value: ConstValue::Int(v),
                ..
            }) => {
                let n = (*v as u64) & 63;
                self.ins(&format!("{mnem} {out}, {n}"));
            }
            _ => {
                // Переменный счётчик после plan.pre уже в cl (rcx).
                self.ins(&format!("{mnem} {out}, cl"));
            }
        }
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_div(&mut self, op: &str, span: Span) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        // После pre: rax = делимое (DIV_LOW), rdx = делитель (DIV_HIGH).
        // Переносим делитель в скретч до cqo (тот затирает rdx).
        self.ins("mov r11, rdx");
        self.ins("cqo");
        self.ins("idiv r11");
        let _ = span;
        Ok(())
    }

    fn emit_ctz(
        &mut self,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(i64.ctz ...)");
        let out = self.gpr_out(dst);
        match &args[0] {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => {
                self.ins(&format!("bsf {out}, {}", r.name64));
            }
            _ => {
                self.load_gpr_arg(&args[0], "rcx", span)?;
                self.ins(&format!("bsf {out}, rcx"));
            }
        }
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_int_to_fp(
        &mut self,
        dst: Option<Location>,
        dst_ty: Ty,
        args: &[Arg],
        span: Span,
    ) -> Result<(), CodegenError> {
        let out = self.xmm_out(dst);
        let out_w = self.xreg(&out, dst_ty);
        let src = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
            _ => {
                self.load_gpr_arg(&args[0], "r11", span)?;
                "r11".to_string()
            }
        };
        let mnem = if dst_ty == Ty::F32 {
            "vcvtsi2ss"
        } else {
            "vcvtsi2sd"
        };
        self.comment(mnem);
        self.ins(&format!("{mnem} {out_w}, {out_w}, {src}"));
        self.commit_xmm(dst, dst_ty, &out);
        Ok(())
    }

    fn emit_fp_to_int(
        &mut self,
        dst: Option<Location>,
        src_ty: Ty,
        args: &[Arg],
        span: Span,
    ) -> Result<(), CodegenError> {
        let out = self.gpr_out(dst);
        let src_base = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(&args[0], src_ty, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        let src_w = self.xreg(&src_base, src_ty);
        let mnem = if src_ty == Ty::F32 {
            "vcvttss2si"
        } else {
            "vcvttsd2si"
        };
        self.comment(mnem);
        self.ins(&format!("{mnem} {out}, {src_w}"));
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_fp_convert(
        &mut self,
        dst: Option<Location>,
        src_ty: Ty,
        dst_ty: Ty,
        args: &[Arg],
        span: Span,
    ) -> Result<(), CodegenError> {
        let out = self.xmm_out(dst);
        let out_w = self.xreg(&out, dst_ty);
        let src_base = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(&args[0], src_ty, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        let src_w = self.xreg(&src_base, src_ty);
        let mnem = if dst_ty == Ty::F32 {
            "vcvtsd2ss"
        } else {
            "vcvtss2sd"
        };
        self.comment(mnem);
        self.ins(&format!("{mnem} {out_w}, {out_w}, {src_w}"));
        self.commit_xmm(dst, dst_ty, &out);
        Ok(())
    }

    fn emit_fp_bin(
        &mut self,
        op: &str,
        ty: Ty,
        args: &[Arg],
        dst: Option<Location>,
        mem: Option<(usize, &str)>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let sfx = if ty == Ty::F32 { "ss" } else { "sd" };
        let mnem = match op.split('.').nth(1).unwrap_or("") {
            "add" => format!("vadd{sfx}"),
            "sub" => format!("vsub{sfx}"),
            "mul" => format!("vmul{sfx}"),
            "div" => format!("vdiv{sfx}"),
            other => {
                return Err(codegen_error_reason(
                    "unknown_float_op",
                    format!("неизвестная вещественная операция `{other}`"),
                    span,
                )
                .with_detail("operation", other));
            }
        };
        self.comment(&format!("({op} ...)"));
        let out = self.xmm_out(dst);
        let (s1, s2) = if let Some((pos, m)) = mem {
            let other = 1 - pos;
            let other_base = match &args[other] {
                Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                _ => {
                    self.load_xmm_arg(&args[other], ty, "xmm15", span)?;
                    "xmm15".to_string()
                }
            };
            (other_base, m.to_string())
        } else {
            let s1 = match &args[0] {
                Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                _ => {
                    self.load_xmm_arg(&args[0], ty, "xmm14", span)?;
                    "xmm14".to_string()
                }
            };
            let s2 = match &args[1] {
                Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                _ => {
                    self.load_xmm_arg(&args[1], ty, "xmm15", span)?;
                    "xmm15".to_string()
                }
            };
            (s1, s2)
        };
        let out_w = self.xreg(&out, ty);
        let s1_w = self.xreg(&s1, ty);
        let s2_w = self.xreg(&s2, ty);
        self.ins(&format!("{mnem} {out_w}, {s1_w}, {s2_w}"));
        self.commit_xmm(dst, ty, &out);
        Ok(())
    }

    fn emit_fp_cmp(
        &mut self,
        op: &str,
        ty: Ty,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let sfx = if ty == Ty::F32 { "ss" } else { "sd" };
        let cmp_mnem = format!("vcomi{sfx}");
        let kind = op.split('.').nth(1).unwrap_or("");
        let swap = matches!(kind, "lt" | "le");
        let (first, second) = if swap {
            (&args[1], &args[0])
        } else {
            (&args[0], &args[1])
        };
        let first_base = match first {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(first, ty, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        let second_base = match second {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(second, ty, "xmm15", span)?;
                "xmm15".to_string()
            }
        };
        let f1 = self.xreg(&first_base, ty);
        let f2 = self.xreg(&second_base, ty);
        self.ins(&format!("{cmp_mnem} {f1}, {f2}"));
        let out = self.gpr_out(dst);
        let r8 = self.gpr8(&out).to_string();
        match kind {
            "lt" | "gt" => self.ins(&format!("seta {r8}")),
            "le" | "ge" => self.ins(&format!("setae {r8}")),
            "eq" | "ne" => {
                if kind == "eq" {
                    self.ins("setnp cl");
                    self.ins(&format!("sete {r8}"));
                    self.ins(&format!("and {r8}, cl"));
                } else {
                    self.ins("setp cl");
                    self.ins(&format!("setne {r8}"));
                    self.ins(&format!("or {r8}, cl"));
                }
            }
            _ => unreachable!(),
        }
        self.ins(&format!("movzx {out}, {r8}"));
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn vec_mnem_for(&self, op: &str, ty: Ty, span: Span) -> Result<String, CodegenError> {
        let arch: String = if op == "vec.add" || op == "vec.mul" {
            match vec_arch_op(op, ty) {
                Some(a) => a.to_string(),
                None => {
                    return Err(codegen_error_reason(
                        "unknown_vector_op",
                        format!("операция `{op}`: недопустимый тип вектора `{ty}`"),
                        span,
                    )
                    .with_detail("operation", op));
                }
            }
        } else {
            op.to_string()
        };
        let mnem = match arch.as_str() {
            "sse.cmpeq_epi8" => Some("vpcmpeqb"),
            "sse.and_epi32" => Some("vpand"),
            _ => vec_mnemonic(&arch, ty),
        };
        mnem.map(str::to_string).ok_or_else(|| {
            codegen_error_reason(
                "unknown_vector_op",
                format!(
                    "неизвестная векторная операция `{}`",
                    op.split('.').nth(1).unwrap_or("")
                ),
                span,
            )
            .with_detail("operation", op)
        })
    }

    fn emit_vec_bin(
        &mut self,
        op: &str,
        ty: Ty,
        args: &[Arg],
        dst: Option<Location>,
        mem: Option<(usize, &str)>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let mnem = self.vec_mnem_for(op, ty, span)?;
        self.comment(&format!("({mnem} ...)"));
        let imm = vec_cmp_imm(op);
        let out = self.xmm_out(dst);
        let (s1, s2) = if let Some((pos, m)) = mem {
            let other = 1 - pos;
            let other_base = match &args[other] {
                Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                _ => {
                    self.load_xmm_arg(&args[other], ty, "xmm15", span)?;
                    "xmm15".to_string()
                }
            };
            (other_base, m.to_string())
        } else {
            let s1 = match &args[0] {
                Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                _ => {
                    self.load_xmm_arg(&args[0], ty, "xmm14", span)?;
                    "xmm14".to_string()
                }
            };
            let s2 = match &args[1] {
                Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                _ => {
                    self.load_xmm_arg(&args[1], ty, "xmm15", span)?;
                    "xmm15".to_string()
                }
            };
            (s1, s2)
        };
        let out_w = self.xreg(&out, ty);
        let s1_w = self.xreg(&s1, ty);
        let s2_w = self.xreg(&s2, ty);
        self.ins(&format!("{mnem} {out_w}, {s1_w}, {s2_w}{imm}"));
        self.commit_xmm(dst, ty, &out);
        Ok(())
    }

    fn emit_shift_unary_vec(
        &mut self,
        mnem: &str,
        vty: Ty,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let out = self.xmm_out(dst);
        let src = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(&args[0], vty, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        let out_w = self.xreg(&out, vty);
        let src_w = self.xreg(&src, vty);
        self.ins(&format!("{mnem} {out_w}, {src_w}"));
        self.commit_xmm(dst, vty, &out);
        Ok(())
    }

    fn emit_movemask(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let (mnem, vty) = match op {
            "sse.movemask_epi8" => ("vpmovmskb", Ty::Vec4i),
            "avx.movemask_pd" => ("vmovmskpd", Ty::Vec4d),
            _ => ("vmovmskps", Ty::Vec8f),
        };
        self.comment(&format!("({op} ...)"));
        let src = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(&args[0], vty, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        let src_w = self.xreg(&src, vty);
        let out = self.gpr_out(dst);
        let out32 = self.gpr32(&out).to_string();
        self.ins(&format!("{mnem} {out32}, {src_w}"));
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_reduce(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        dst_ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        let (vty, sfx) = if op == "avx.reduce_add_pd" {
            (Ty::Vec4d, "pd")
        } else {
            (Ty::Vec8f, "ps")
        };
        self.comment(&format!("(avx.reduce_add_{sfx})"));
        let src = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                let w = self.xreg("xmm14", vty);
                let m = "vmovups";
                if let Arg::Loc(Location::Frame(off)) = &args[0] {
                    self.ins(&format!("{m} {w}, {}", rbp_mem(*off)));
                } else {
                    self.load_xmm_arg(&args[0], vty, "xmm14", span)?;
                }
                "xmm14".to_string()
            }
        };
        let ymm_src = self.xreg(&src, vty);
        let xmm_src = self.xreg(&src, dst_ty);
        let out_base = "xmm15".to_string();
        self.ins(&format!("vextractf128 {out_base}, {ymm_src}, 1"));
        self.ins(&format!("vadd{sfx} {out_base}, {xmm_src}, {out_base}"));
        self.ins(&format!("vhadd{sfx} {out_base}, {out_base}, {out_base}"));
        if sfx == "ps" {
            self.ins(&format!("vhadd{sfx} {out_base}, {out_base}, {out_base}"));
        }
        self.commit_xmm(dst, dst_ty, &out_base);
        Ok(())
    }

    fn emit_all_ones(&mut self, op: &str, dst: Option<Location>) -> Result<(), CodegenError> {
        let (vty, mnem) = if op == "avx.all_ones_pd" {
            (Ty::Vec4d, "vcmppd")
        } else {
            (Ty::Vec8f, "vcmpps")
        };
        self.comment(&format!("({op})"));
        let out = self.xmm_out(dst);
        let w = self.xreg(&out, vty);
        self.ins(&format!("vxorps {w}, {w}, {w}"));
        self.ins(&format!("{mnem} {w}, {w}, {w}, 15"));
        self.commit_xmm(dst, vty, &out);
        Ok(())
    }

    fn emit_blendv(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        dst_ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        let mnem = if op == "avx.blendv_pd" {
            "vblendvpd"
        } else {
            "vblendvps"
        };
        self.comment(&format!("({op} ...)"));
        let out = self.xmm_out(dst);
        // mask (args[2]) — обязательно регистр
        let mut mask_base = match &args[2] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(&args[2], dst_ty, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        if mask_base == out {
            let mw = self.xreg(&mask_base, dst_ty);
            let t = self.xreg("xmm14", dst_ty);
            self.ins(&format!("vmovaps {t}, {mw}"));
            mask_base = "xmm14".to_string();
        }
        // a (args[0]) должен быть регистром; если память — в out
        let a_base = match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            _ => {
                self.load_xmm_arg(&args[0], dst_ty, &out, span)?;
                out.clone()
            }
        };
        // b (args[1]) может быть регистром или памятью кадра
        let b_str = match &args[1] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => self.xreg(name, dst_ty),
            Arg::Loc(Location::Frame(off)) => rbp_mem(*off),
            _ => {
                self.load_xmm_arg(&args[1], dst_ty, "xmm14", span)?;
                self.xreg("xmm14", dst_ty)
            }
        };
        let out_w = self.xreg(&out, dst_ty);
        let a_w = self.xreg(&a_base, dst_ty);
        let m_w = self.xreg(&mask_base, dst_ty);
        self.ins(&format!("{mnem} {out_w}, {a_w}, {b_str}, {m_w}"));
        self.commit_xmm(dst, dst_ty, &out);
        Ok(())
    }

    fn emit_broadcast(
        &mut self,
        src: &Arg,
        dst: Option<Location>,
        dst_ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        let (mnem, elem, src_ty) = if dst_ty == Ty::Vec4d {
            ("vbroadcastsd", "qword", Ty::F64)
        } else {
            ("vbroadcastss", "dword", Ty::F32)
        };
        let out = self.xmm_out(dst);
        if is_arg_const_zero(src) {
            let zmnem = if dst_ty == Ty::Vec4d {
                "vxorpd"
            } else {
                "vxorps"
            };
            let w = self.xreg(&out, dst_ty);
            self.comment(&format!("(broadcast 0) — зануление через {zmnem}"));
            self.ins(&format!("{zmnem} {w}, {w}, {w}"));
            self.commit_xmm(dst, dst_ty, &out);
            return Ok(());
        }
        let out_w = self.xreg(&out, dst_ty);
        match src {
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("{mnem} {out_w}, {elem} {}", rbp_mem(*off)));
            }
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => {
                let m = if src_ty == Ty::F32 {
                    "vmovss"
                } else {
                    "vmovsd"
                };
                self.ins("sub rsp, 16");
                self.cg.depth += 16;
                self.ins(&format!("{m} [rsp], {name}"));
                self.ins(&format!("{mnem} {out_w}, {elem} [rsp]"));
                self.ins("add rsp, 16");
                self.cg.depth -= 16;
            }
            _ => {
                let base = match src {
                    Arg::Const(c) => match &c.value {
                        ConstValue::Float(v) => {
                            let label = self.cg.f64_const(*v);
                            self.ins(&format!("vmovsd xmm14, [rel {label}]"));
                            "xmm14".to_string()
                        }
                        ConstValue::Float32(v) => {
                            let label = self.cg.f32_const(*v);
                            self.ins(&format!("vmovss xmm14, [rel {label}]"));
                            "xmm14".to_string()
                        }
                        ConstValue::Int(v) => {
                            let label = self.cg.f64_const(*v as f32 as f64);
                            self.ins(&format!("vmovsd xmm14, [rel {label}]"));
                            "xmm14".to_string()
                        }
                        ConstValue::Str(_) => "xmm14".to_string(),
                    },
                    _ => {
                        self.load_xmm_arg(src, src_ty, "xmm14", span)?;
                        "xmm14".to_string()
                    }
                };
                let m = if src_ty == Ty::F32 {
                    "vmovss"
                } else {
                    "vmovsd"
                };
                self.ins("sub rsp, 16");
                self.cg.depth += 16;
                self.ins(&format!("{m} [rsp], {base}"));
                self.ins(&format!("{mnem} {out_w}, {elem} [rsp]"));
                self.ins("add rsp, 16");
                self.cg.depth -= 16;
            }
        }
        self.commit_xmm(dst, dst_ty, &out);
        Ok(())
    }

    fn emit_splat(
        &mut self,
        src: &Arg,
        dst: Option<Location>,
        dst_ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        if dst_ty == Ty::Vec4i {
            self.comment("(splat) — broadcast целого элемента");
            let out = self.xmm_out(dst);
            if is_arg_const_zero(src) {
                self.ins(&format!("vpxor {out}, {out}, {out}"));
                self.commit_xmm(dst, dst_ty, &out);
                return Ok(());
            }
            let src32 = match src {
                Arg::Loc(Location::Reg(RegId::Gpr(r))) => r.name32.to_string(),
                _ => {
                    self.load_gpr_arg(src, "r11", span)?;
                    self.gpr32("r11").to_string()
                }
            };
            self.ins(&format!("vmovd {out}, {src32}"));
            self.ins(&format!("vpshufd {out}, {out}, 0"));
            self.commit_xmm(dst, dst_ty, &out);
            Ok(())
        } else {
            self.emit_broadcast(src, dst, dst_ty, span)
        }
    }

    fn emit_extract_f32_0(
        &mut self,
        src: &Arg,
        dst: Option<Location>,
        dst_ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        let out = self.xmm_out(dst);
        match src {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => {
                if name != &out {
                    self.ins(&format!("vmovaps {out}, {name}"));
                }
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("vmovups {out}, {}", rbp_mem(*off)));
            }
            _ => {
                self.load_xmm_arg(src, Ty::Vec4f, &out, span)?;
            }
        }
        self.commit_xmm(dst, dst_ty, &out);
        Ok(())
    }

    fn emit_cast_f128_lo(&mut self, src: &Arg, dst: Option<Location>, dst_ty: Ty) {
        let out = self.xmm_out(dst);
        match src {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => {
                if name != &out {
                    self.ins(&format!("vmovaps {out}, {name}"));
                }
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("vmovups {out}, {}", rbp_mem(*off)));
            }
            _ => {}
        }
        self.commit_xmm(dst, dst_ty, &out);
    }

    fn emit_extract_f128_hi(
        &mut self,
        src: &Arg,
        dst: Option<Location>,
        dst_ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        let out = self.xmm_out(dst);
        let src_base = match src {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("vmovups ymm14, {}", rbp_mem(*off)));
                "xmm14".to_string()
            }
            _ => {
                self.load_xmm_arg(src, Ty::Vec8f, "xmm14", span)?;
                "xmm14".to_string()
            }
        };
        let ymm_src = self.xreg(&src_base, Ty::Vec8f);
        self.ins(&format!("vextractf128 {out}, {ymm_src}, 1"));
        self.commit_xmm(dst, dst_ty, &out);
        Ok(())
    }

    fn emit_aes_round(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let mnem = match op {
            "aes.enc" => "aesenc",
            "aes.enc_last" => "aesenclast",
            "aes.dec" => "aesdec",
            "aes.dec_last" => "aesdeclast",
            other => {
                return Err(codegen_error_reason(
                    "unknown_aes_op",
                    format!("неизвестная AES-операция `{other}`"),
                    span,
                )
                .with_detail("operation", other));
            }
        };
        self.comment(&format!("({op} ...)"));
        match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => {
                self.ins(&format!("vmovdqu xmm15, {name}"));
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("vmovdqu xmm15, {}", rbp_mem(*off)));
            }
            _ => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "AES требует векторный операнд",
                    span,
                ));
            }
        }
        let key_reg = match &args[1] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("vmovdqu xmm14, {}", rbp_mem(*off)));
                "xmm14".to_string()
            }
            _ => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "AES требует векторный ключ",
                    span,
                ));
            }
        };
        self.ins(&format!("{mnem} xmm15, {key_reg}"));
        match dst {
            Some(Location::Reg(RegId::Xmm(name))) => {
                if name != "xmm15" {
                    self.ins(&format!("vmovdqu {name}, xmm15"));
                }
            }
            Some(Location::Frame(off)) => {
                self.ins(&format!("vmovdqu {}, xmm15", rbp_mem(off)));
            }
            _ => {}
        }
        Ok(())
    }

    fn emit_aes_imc(
        &mut self,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(aes.imc)");
        match &args[0] {
            Arg::Loc(Location::Reg(RegId::Xmm(name))) => {
                self.ins(&format!("vmovdqu xmm15, {name}"));
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("vmovdqu xmm15, {}", rbp_mem(*off)));
            }
            _ => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "aes.imc требует векторный операнд",
                    span,
                ));
            }
        }
        self.ins("aesimc xmm15, xmm15");
        match dst {
            Some(Location::Reg(RegId::Xmm(name))) => {
                if name != "xmm15" {
                    self.ins(&format!("vmovdqu {name}, xmm15"));
                }
            }
            Some(Location::Frame(off)) => {
                self.ins(&format!("vmovdqu {}, xmm15", rbp_mem(off)));
            }
            _ => {}
        }
        Ok(())
    }

    fn emit_crc32(
        &mut self,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(sse4.crc32_u64)");
        self.load_gpr_arg(&args[0], "r11", span)?;
        match &args[1] {
            Arg::Loc(Location::Reg(RegId::Gpr(r))) => {
                self.ins(&format!("crc32 r11, {}", r.name64));
            }
            Arg::Loc(Location::Frame(off)) => {
                self.ins(&format!("crc32 r11, qword {}", rbp_mem(*off)));
            }
            Arg::Const(c) => {
                self.materialize_int_const(c, "rcx", span)?;
                self.ins("crc32 r11, rcx");
            }
            Arg::Loc(Location::Reg(RegId::Xmm(_))) => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "crc32 требует целочисленный операнд",
                    span,
                ));
            }
        }
        self.commit_gpr(dst, "r11");
        Ok(())
    }

    fn mem_addr_str(
        &self,
        mem: &MemAddr,
        point: ProgramPoint,
        span: Span,
    ) -> Result<String, CodegenError> {
        let base = match read_home_at(self.map, mem.base, point) {
            Some(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
            _ => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    "база адреса не в GPR при свёрнутой адресации",
                    span,
                ));
            }
        };
        let mut s = format!("[{base}");
        if let Some((idx, scale)) = mem.index {
            let idx_name = match read_home_at(self.map, idx, point) {
                Some(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
                _ => {
                    return Err(codegen_error_reason(
                        "unsupported_operation",
                        "индекс адреса не в GPR при свёрнутой адресации",
                        span,
                    ));
                }
            };
            if scale == 1 {
                s.push_str(&format!("+{idx_name}"));
            } else {
                s.push_str(&format!("+{idx_name}*{scale}"));
            }
        }
        if mem.disp > 0 {
            s.push_str(&format!("+{}", mem.disp));
        } else if mem.disp < 0 {
            s.push_str(&format!("{}", mem.disp));
        }
        s.push(']');
        Ok(s)
    }

    fn load_frame_operand(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        dst_ty: Ty,
        mem: Option<&MemAddr>,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!(
            "({} ptr off)",
            if op.starts_with("vec.") {
                "vector load"
            } else {
                op
            }
        ));
        let addr = match mem {
            Some(m) => self.mem_addr_str(m, point, span)?,
            None => {
                self.compute_addr_r11(&args[0], &args[1], span)?;
                "[r11]".to_string()
            }
        };
        if op == "atomic.load_i64" {
            self.align_guard_r11();
        }
        match cls_of(dst_ty) {
            Cls::Int => {
                let out = match dst {
                    Some(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
                    _ => "rcx".to_string(),
                };
                match op {
                    "load.i64" | "load.ptr" | "atomic.load_i64" => {
                        self.ins(&format!("mov {out}, {addr}"));
                    }
                    "load.u8" => self.ins(&format!("movzx {out}, byte {addr}")),
                    "load.u16" => self.ins(&format!("movzx {out}, word {addr}")),
                    "load.u32" => {
                        let o32 = self.gpr32(&out).to_string();
                        self.ins(&format!("mov {o32}, dword {addr}"));
                    }
                    other => {
                        return Err(codegen_error_reason(
                            "unsupported_operation",
                            format!("неизвестная загрузка `{other}`"),
                            span,
                        ));
                    }
                }
                if let Some(Location::Frame(off)) = dst {
                    self.store_gpr_frame(off, &out);
                } else if dst.is_none() {
                    // Eval-загрузка не ожидается, но код сгенерирован.
                }
            }
            _ => {
                let out = self.xmm_out(dst);
                let out_w = self.xreg(&out, dst_ty);
                let m = match op {
                    "load.f32" => "vmovss",
                    "load.f64" => "vmovsd",
                    "avx.load_ps" | "avx.load_pd" | "sse.load_ps" => "vmovups",
                    "sse.load_epi32" => "vmovdqu",
                    "vec.load" => {
                        if dst_ty == Ty::Vec4i {
                            "vmovdqu"
                        } else {
                            "vmovups"
                        }
                    }
                    other => {
                        return Err(codegen_error_reason(
                            "unsupported_operation",
                            format!("неизвестная векторная загрузка `{other}`"),
                            span,
                        ));
                    }
                };
                self.ins(&format!("{m} {out_w}, {addr}"));
                self.commit_xmm(dst, dst_ty, &out);
            }
        }
        Ok(())
    }

    fn store_frame_operand(
        &mut self,
        op: &str,
        args: &[Arg],
        vty: Ty,
        mem: Option<&MemAddr>,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!(
            "({} ptr off value)",
            if op.starts_with("vec.") {
                "vector store"
            } else {
                op
            }
        ));
        let addr = match mem {
            Some(m) => self.mem_addr_str(m, point, span)?,
            None => {
                self.compute_addr_r11(&args[0], &args[1], span)?;
                "[r11]".to_string()
            }
        };
        if op == "atomic.store_i64" {
            self.align_guard_r11();
        }
        match op {
            "store.i64" | "store.ptr" | "atomic.store_i64" | "store.u8" | "store.u16"
            | "store.u32" => {
                let val_reg = match &args[2] {
                    Arg::Loc(Location::Reg(RegId::Gpr(r))) => r.name64.to_string(),
                    _ => {
                        self.load_gpr_arg(&args[2], "rcx", span)?;
                        "rcx".to_string()
                    }
                };
                match op {
                    "store.u8" => {
                        let r8 = self.gpr8(&val_reg).to_string();
                        self.ins(&format!("mov byte {addr}, {r8}"));
                    }
                    "store.u16" => {
                        let r16 = self.gpr16(&val_reg).to_string();
                        self.ins(&format!("mov word {addr}, {r16}"));
                    }
                    "store.u32" => {
                        let r32 = self.gpr32(&val_reg).to_string();
                        self.ins(&format!("mov dword {addr}, {r32}"));
                    }
                    _ => self.ins(&format!("mov {addr}, {val_reg}")),
                }
            }
            "store.f32" | "store.f64" => {
                let base = match &args[2] {
                    Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                    _ => {
                        self.load_xmm_arg(&args[2], vty, "xmm14", span)?;
                        "xmm14".to_string()
                    }
                };
                let src = self.xreg(&base, vty);
                let m = if op == "store.f32" {
                    "vmovss"
                } else {
                    "vmovsd"
                };
                self.ins(&format!("{m} {addr}, {src}"));
            }
            "avx.store_ps" | "avx.store_pd" | "sse.store_ps" | "sse.store_epi32" | "vec.store" => {
                let base = match &args[2] {
                    Arg::Loc(Location::Reg(RegId::Xmm(name))) => name.to_string(),
                    _ => {
                        self.load_xmm_arg(&args[2], vty, "xmm14", span)?;
                        "xmm14".to_string()
                    }
                };
                let src = self.xreg(&base, vty);
                let m = match op {
                    "sse.store_epi32" => "vmovdqu",
                    "vec.store" => {
                        if vty == Ty::Vec4i {
                            "vmovdqu"
                        } else {
                            "vmovups"
                        }
                    }
                    _ => "vmovups",
                };
                self.ins(&format!("{m} {addr}, {src}"));
            }
            other => {
                return Err(codegen_error_reason(
                    "unsupported_operation",
                    format!("неизвестное сохранение `{other}`"),
                    span,
                ));
            }
        }
        Ok(())
    }

    fn emit_atomic_add(
        &mut self,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(atomic.add_i64 ...)");
        self.compute_addr_r11(&args[0], &args[1], span)?;
        self.align_guard_r11();
        self.load_gpr_arg(&args[2], "rcx", span)?;
        self.ins("lock xadd qword [r11], rcx");
        match dst {
            Some(Location::Reg(RegId::Gpr(r))) => {
                if r.name64 != "rcx" {
                    self.ins(&format!("mov {}, rcx", r.name64));
                }
            }
            Some(Location::Frame(off)) => self.store_gpr_frame(off, "rcx"),
            _ => {}
        }
        Ok(())
    }

    fn emit_builtin(
        &mut self,
        op: &str,
        operands: &[Operand],
        plan: &InstPlan,
        dst: Option<Location>,
        dst_slot: Option<SlotId>,
        point: ProgramPoint,
        span: Span,
    ) -> Result<(), CodegenError> {
        let args = self.bind_args(operands, plan, point, false);
        let dst_ty = dst_slot.map(|s| self.slot_ty(s)).unwrap_or(Ty::Void);
        // Свёрнутая загрузка в memory-операнд арифметики (не более одной).
        let mut mem_arg: Option<(usize, String)> = None;
        for (i, opnd) in operands.iter().enumerate() {
            if let Operand::Slot(s) = opnd {
                if let Some(m) = self.folded_loads.get(&(point, *s)).cloned() {
                    let text = self.mem_addr_str(&m, point, span)?;
                    mem_arg = Some((i, text));
                    break;
                }
            }
        }
        let mem_ref = mem_arg.as_ref().map(|(i, s)| (*i, s.as_str()));
        if matches!(
            op,
            "avx.broadcast_ss" | "avx.broadcast_sd" | "sse.broadcast_ss"
        ) && operands.len() == 1
            && self.operand_is_zero(&operands[0])
        {
            let mnem = if op == "avx.broadcast_sd" {
                "vxorpd"
            } else {
                "vxorps"
            };
            let out = self.xmm_out(dst);
            let w = self.xreg(&out, dst_ty);
            self.comment(&format!("({op}) — зануление через {mnem}"));
            self.ins(&format!("{mnem} {w}, {w}, {w}"));
            self.commit_xmm(dst, dst_ty, &out);
            return Ok(());
        }
        if op == "sse.broadcast_epi32" && operands.len() == 1 && self.operand_is_zero(&operands[0])
        {
            let out = self.xmm_out(dst);
            self.comment("(sse.broadcast_epi32) — зануление через vpxor");
            self.ins(&format!("vpxor {out}, {out}, {out}"));
            self.commit_xmm(dst, Ty::Vec4i, &out);
            return Ok(());
        }
        match op {
            o if is_int_bin_op(o) => self.emit_int_bin(o, &args, dst, span),
            "ptr.add" => self.emit_int_bin("i64.add", &args, dst, span),
            "i64.shl" | "i64.shr" | "i64.sar" => self.emit_shift(op, &args, dst, span),
            "i64.div" | "i64.rem" => {
                let pow2 = match operands.get(1) {
                    Some(Operand::Const(Const {
                        value: ConstValue::Int(d),
                        ..
                    })) if *d > 0 && (*d & (*d - 1)) == 0 => Some(*d),
                    _ => None,
                };
                if let (Some(d), Some(dividend)) = (pow2, operands.first()) {
                    if self.operand_provably_nonneg(dividend, 0) {
                        self.comment(&format!("({op} ...) — степень двойки"));
                        // pre уже положил делимое в rax (DIV_LOW).
                        if op == "i64.div" {
                            let shift = d.trailing_zeros();
                            if shift > 0 {
                                self.ins(&format!("shr rax, {shift}"));
                            }
                        } else {
                            let mask = d - 1;
                            self.ins("mov rdx, rax");
                            if mask == 0 {
                                self.ins("xor edx, edx");
                            } else {
                                self.ins(&format!("and rdx, {mask}"));
                            }
                        }
                        return Ok(());
                    }
                }
                self.emit_div(op, span)
            }
            "i64.ctz" => self.emit_ctz(&args, dst, span),
            "i64.to_f64" | "i64.to_f32" => {
                let ty = if op == "i64.to_f32" { Ty::F32 } else { Ty::F64 };
                self.emit_int_to_fp(dst, ty, &args, span)
            }
            "f64.to_i64" => self.emit_fp_to_int(dst, Ty::F64, &args, span),
            "f32.to_i64" => self.emit_fp_to_int(dst, Ty::F32, &args, span),
            "f32.to_f64" => self.emit_fp_convert(dst, Ty::F32, Ty::F64, &args, span),
            "f64.to_f32" => self.emit_fp_convert(dst, Ty::F64, Ty::F32, &args, span),
            "f64.add" | "f64.sub" | "f64.mul" | "f64.div" => {
                self.emit_fp_bin(op, Ty::F64, &args, dst, mem_ref, span)
            }
            "f32.add" | "f32.sub" | "f32.mul" | "f32.div" => {
                self.emit_fp_bin(op, Ty::F32, &args, dst, mem_ref, span)
            }
            "f64.eq" | "f64.ne" | "f64.lt" | "f64.le" | "f64.gt" | "f64.ge" => {
                self.emit_fp_cmp(op, Ty::F64, &args, dst, span)
            }
            "f32.eq" | "f32.ne" | "f32.lt" | "f32.le" | "f32.gt" | "f32.ge" => {
                self.emit_fp_cmp(op, Ty::F32, &args, dst, span)
            }
            "load.i64" | "load.f64" | "load.f32" | "load.u8" | "load.u16" | "load.u32"
            | "load.ptr" | "atomic.load_i64" | "avx.load_ps" | "avx.load_pd" | "sse.load_ps"
            | "sse.load_epi32" | "vec.load" => {
                let ty = if dst_slot.is_some() {
                    dst_ty
                } else {
                    sema_ret_ty(op).unwrap_or(Ty::I64)
                };
                let mem = self.mem_addrs.get(&point).cloned();
                self.load_frame_operand(op, &args, dst, ty, mem.as_ref(), point, span)
            }
            "store.i64" | "store.f64" | "store.f32" | "store.u8" | "store.u16" | "store.u32"
            | "store.ptr" | "atomic.store_i64" | "avx.store_ps" | "avx.store_pd"
            | "sse.store_ps" | "sse.store_epi32" | "vec.store" => {
                let vty = match op {
                    "store.f32" => Ty::F32,
                    "store.f64" => Ty::F64,
                    "avx.store_ps" => Ty::Vec8f,
                    "avx.store_pd" => Ty::Vec4d,
                    "sse.store_ps" => Ty::Vec4f,
                    "sse.store_epi32" => Ty::Vec4i,
                    "vec.store" => match operands.get(2) {
                        Some(Operand::Slot(id)) => self.slot_ty(*id),
                        _ => Ty::Vec4f,
                    },
                    _ => Ty::I64,
                };
                let mem = self.mem_addrs.get(&point).cloned();
                self.store_frame_operand(op, &args, vty, mem.as_ref(), point, span)
            }
            "atomic.add_i64" => self.emit_atomic_add(&args, dst, span),
            "vec.add" | "vec.mul" => self.emit_vec_bin(op, dst_ty, &args, dst, mem_ref, span),
            "vec.splat" => self.emit_splat(&args[0], dst, dst_ty, span),
            "avx.add_ps" | "avx.sub_ps" | "avx.mul_ps" | "avx.div_ps" | "avx.max_ps"
            | "avx.min_ps" | "avx.and_ps" | "avx.or_ps" | "avx.xor_ps" | "avx.cmp_lt_ps"
            | "avx.cmp_gt_ps" | "avx.cmp_le_ps" | "avx.cmp_ge_ps" | "avx.cmp_eq_ps"
            | "avx.cmp_ne_ps" | "avx.hadd_ps" | "avx.add_pd" | "avx.sub_pd" | "avx.mul_pd"
            | "avx.div_pd" | "avx.max_pd" | "avx.min_pd" | "avx.and_pd" | "avx.or_pd"
            | "avx.xor_pd" | "avx.cmp_lt_pd" | "avx.cmp_gt_pd" | "avx.cmp_le_pd"
            | "avx.cmp_ge_pd" | "avx.cmp_eq_pd" | "avx.cmp_ne_pd" | "avx.hadd_pd"
            | "sse.add_ps" | "sse.sub_ps" | "sse.mul_ps" | "sse.div_ps" | "sse.hadd_ps"
            | "sse.add_epi32" | "sse.sub_epi32" | "sse.mul_epi32" | "sse.xor_si128"
            | "sse.cmpeq_epi8" | "sse.and_epi32" => {
                self.emit_vec_bin(op, dst_ty, &args, dst, mem_ref, span)
            }
            "avx.sqrt_ps" | "avx.rsqrt_ps" | "avx.sqrt_pd" => {
                let (mnem, vty) = match op {
                    "avx.sqrt_ps" => ("vsqrtps", Ty::Vec8f),
                    "avx.rsqrt_ps" => ("vrsqrtps", Ty::Vec8f),
                    _ => ("vsqrtpd", Ty::Vec4d),
                };
                self.comment(&format!("({op})"));
                self.emit_shift_unary_vec(mnem, vty, &args, dst, span)
            }
            "avx.all_ones_ps" | "avx.all_ones_pd" => self.emit_all_ones(op, dst),
            "avx.blendv_ps" | "avx.blendv_pd" => self.emit_blendv(op, &args, dst, dst_ty, span),
            "avx.movemask_ps" | "avx.movemask_pd" | "sse.movemask_epi8" => {
                self.emit_movemask(op, &args, dst, span)
            }
            "avx.broadcast_ss" | "avx.broadcast_sd" | "sse.broadcast_ss" => {
                self.comment(&format!("({op} ...)"));
                let vty = if op == "avx.broadcast_sd" {
                    Ty::Vec4d
                } else if op == "sse.broadcast_ss" {
                    Ty::Vec4f
                } else {
                    Ty::Vec8f
                };
                self.emit_broadcast(&args[0], dst, vty, span)
            }
            "sse.broadcast_epi32" => {
                self.comment("(sse.broadcast_epi32)");
                self.emit_splat(&args[0], dst, Ty::Vec4i, span)
            }
            "sse.broadcast_u8" => {
                self.comment("(sse.broadcast_u8 ...) ");
                let out = self.xmm_out(dst);
                let src32 = match &args[0] {
                    Arg::Loc(Location::Reg(RegId::Gpr(r))) => r.name32.to_string(),
                    _ => {
                        self.load_gpr_arg(&args[0], "r11", span)?;
                        self.gpr32("r11").to_string()
                    }
                };
                self.ins(&format!("vmovd {out}, {src32}"));
                self.ins(&format!("vpunpcklbw {out}, {out}, {out}"));
                self.ins(&format!("vpunpcklwd {out}, {out}, {out}"));
                self.ins(&format!("vpshufd {out}, {out}, 0"));
                self.commit_xmm(dst, Ty::Vec4i, &out);
                Ok(())
            }
            "avx.extract_f128_hi" => {
                self.comment("(avx.extract_f128_hi)");
                self.emit_extract_f128_hi(&args[0], dst, dst_ty, span)
            }
            "avx.cast_f128_lo" => {
                self.comment("(avx.cast_f128_lo)");
                self.emit_cast_f128_lo(&args[0], dst, dst_ty);
                Ok(())
            }
            "sse.extract_f32_0" => {
                self.comment("(sse.extract_f32_0)");
                self.emit_extract_f32_0(&args[0], dst, dst_ty, span)
            }
            "avx.reduce_add_pd" | "avx.reduce_add_ps" => {
                self.emit_reduce(op, &args, dst, dst_ty, span)
            }
            "aes.enc" | "aes.enc_last" | "aes.dec" | "aes.dec_last" => {
                self.emit_aes_round(op, &args, dst, span)
            }
            "aes.imc" => self.emit_aes_imc(&args, dst, span),
            "sse4.crc32_u64" => self.emit_crc32(&args, dst, span),
            "cpu.pause" => {
                self.comment("(cpu.pause)");
                self.ins("pause");
                Ok(())
            }
            "alloc_aligned" => self.emit_alloc_aligned(&args, dst, span),
            "str.ptr" | "str.len" => self.emit_str_op(op, &args, dst, span),
            "print.i64" | "print.hex64" => {
                if op == "print.i64" {
                    self.cg.need_print_i64 = true;
                    self.comment("(call __rt_print_i64)");
                    self.call_aligned("__rt_print_i64");
                } else {
                    self.cg.need_print_hex64 = true;
                    self.comment("(call __rt_print_hex64)");
                    self.call_aligned("__rt_print_hex64");
                }
                Ok(())
            }
            "print.f64" => {
                self.cg.need_print_f64 = true;
                self.comment("(print.f64)");
                self.call_aligned("__rt_print_f64");
                Ok(())
            }
            "print.str" => self.emit_print_str(&args, span),
            "sys.argc" => {
                self.comment("(sys.argc)");
                self.ins("mov rax, [rel __rt_initial_rsp]");
                self.ins("mov rax, [rax]");
                Ok(())
            }
            "sys.argv" => {
                self.comment("(sys.argv ...)");
                self.cg.need_argv_check = true;
                let fail = self.new_label("argv_oob");
                let done = self.new_label("argv_done");
                self.ins("mov rax, [rel __rt_initial_rsp]");
                self.ins("mov rdx, [rax]");
                self.ins("test rdi, rdi");
                self.ins(&format!("js {fail}"));
                self.ins("cmp rdi, rdx");
                self.ins(&format!("jae {fail}"));
                self.ins("lea rax, [rax + rdi*8 + 8]");
                self.ins("mov rax, [rax]");
                self.ins(&format!("jmp {done}"));
                self.label(&fail);
                self.call_aligned("__rt_argv_fail");
                self.label(&done);
                Ok(())
            }
            "sys.exit" => {
                self.comment("(sys.exit code) -> syscall 231 (exit_group)");
                self.ins("mov eax, 231");
                self.ins("syscall");
                Ok(())
            }
            "sys.write" => {
                self.comment("(sys.write ...)");
                self.ins("mov eax, 1");
                self.ins("syscall");
                Ok(())
            }
            "sys.read" | "sys.close" | "sys.socket" | "sys.setsockopt" | "sys.bind"
            | "sys.connect" | "sys.listen" | "sys.accept" | "sys.open" | "sys.getuid"
            | "sys.getdents64" | "sys.fstat" => {
                let nr = match op {
                    "sys.read" => 0,
                    "sys.close" => 3,
                    "sys.socket" => 41,
                    "sys.setsockopt" => 54,
                    "sys.bind" => 49,
                    "sys.connect" => 42,
                    "sys.listen" => 50,
                    "sys.accept" => 43,
                    "sys.open" => 2,
                    "sys.getuid" => 102,
                    "sys.getdents64" => 217,
                    "sys.fstat" => 5,
                    _ => unreachable!(),
                };
                self.comment(&format!("(syscall {nr} ...)"));
                self.ins(&format!("mov eax, {nr}"));
                self.ins("syscall");
                Ok(())
            }
            "sys.clock_gettime" => {
                self.comment("(sys.clock_gettime ...)");
                self.ins("mov eax, 228");
                self.ins("syscall");
                Ok(())
            }
            "sys.sig_ignore" => {
                self.comment("(sys.sig_ignore ...)");
                self.ins("sub rsp, 32");
                self.cg.depth += 32;
                self.ins("mov qword [rsp], 1");
                self.ins("mov qword [rsp + 8], 0");
                self.ins("mov qword [rsp + 16], 0");
                self.ins("mov qword [rsp + 24], 0");
                self.ins("mov rsi, rsp");
                self.ins("xor edx, edx");
                self.ins("mov r10d, 8");
                self.ins("mov eax, 13");
                self.ins("syscall");
                self.ins("add rsp, 32");
                self.cg.depth -= 32;
                Ok(())
            }
            "sys.mmap" => {
                self.comment("(sys.mmap ...)");
                self.ins("mov eax, 9");
                self.ins("syscall");
                if self.cg.bounds_check {
                    self.cg.need_bounds_check = true;
                    self.cg.need_mmap_tbl = true;
                    let skip = self.new_label("mmap_err");
                    self.ins("test rax, rax");
                    self.ins(&format!("js {skip}"));
                    self.ins("mov rdi, rax");
                    self.call_aligned("__rt_mmap_track");
                    self.label(&skip);
                }
                Ok(())
            }
            "sys.munmap" => self.emit_munmap(span),
            "sys.futex_wait" | "sys.futex_wake" => {
                let code = if op == "sys.futex_wait" { 128 } else { 129 };
                self.comment(&format!("({op} ...)"));
                self.ins(&format!("mov esi, {code}"));
                self.ins("xor r10d, r10d");
                self.ins("xor r8d, r8d");
                self.ins("xor r9d, r9d");
                self.ins("mov eax, 202");
                self.ins("syscall");
                Ok(())
            }
            "time.now_ns" => {
                self.comment("(time.now_ns)");
                self.ins("sub rsp, 16");
                self.cg.depth += 16;
                self.ins("mov rdi, 1");
                self.ins("mov rsi, rsp");
                self.ins("mov eax, 228");
                self.ins("syscall");
                self.ins("mov rax, [rsp]");
                self.ins("imul rax, rax, 1000000000");
                self.ins("add rax, [rsp + 8]");
                self.ins("add rsp, 16");
                self.cg.depth -= 16;
                match dst {
                    Some(Location::Reg(RegId::Gpr(r))) => {
                        if r.name64 != "rax" {
                            self.ins(&format!("mov {}, rax", r.name64));
                        }
                    }
                    Some(Location::Frame(off)) => self.store_gpr_frame(off, "rax"),
                    _ => {}
                }
                Ok(())
            }
            "thread.spawn" => Err(codegen_error_reason(
                "spawn_requires_function_name",
                "thread.spawn понижается через Rvalue::Spawn",
                span,
            )),
            other => Err(codegen_error_reason(
                "unsupported_operation",
                format!("генерация для операции `{other}` не реализована"),
                span,
            )
            .with_detail("operation", other)),
        }
    }

    fn emit_alloc_aligned(
        &mut self,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let (size, align) = match (
            args.first().map(|a| match a {
                Arg::Const(c) => Some(c.clone()),
                _ => None,
            }),
            args.get(1).map(|a| match a {
                Arg::Const(c) => Some(c.clone()),
                _ => None,
            }),
        ) {
            (
                Some(Some(Const {
                    value: ConstValue::Int(s),
                    ..
                })),
                Some(Some(Const {
                    value: ConstValue::Int(a),
                    ..
                })),
            ) => (s, a),
            _ => {
                return Err(codegen_error_reason(
                    "alloc_requires_constants",
                    "`alloc_aligned` принимает только целые константы",
                    span,
                ));
            }
        };
        if size <= 0 || align <= 0 || align & (align - 1) != 0 || size < align {
            return Err(codegen_error_reason(
                "alloc_invalid_constants",
                "`alloc_aligned`: размер > 0, выравнивание — степень двойки, размер ≥ выравнивания",
                span,
            ));
        }
        self.cg.buf_id += 1;
        let label = format!("buf_{}", self.cg.buf_id);
        self.cg
            .buffers
            .push((label.clone(), size as usize, align as usize));
        let out = self.gpr_out(dst);
        self.comment(&format!("(alloc_aligned) -> {label}"));
        self.ins(&format!("lea {out}, [rel {label}]"));
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_str_op(
        &mut self,
        op: &str,
        args: &[Arg],
        dst: Option<Location>,
        span: Span,
    ) -> Result<(), CodegenError> {
        let s = match args.first() {
            Some(Arg::Const(Const {
                value: ConstValue::Str(s),
                ..
            })) => s.clone(),
            _ => {
                return Err(codegen_error_reason(
                    "string_literal_required",
                    format!("`{op}` требует строковый литерал"),
                    span,
                )
                .with_detail("operation", op));
            }
        };
        let out = self.gpr_out(dst);
        match op {
            "str.ptr" => {
                let label = self.cg.intern_str(&s);
                self.comment("(str.ptr)");
                self.ins(&format!("lea {out}, [rel {label}]"));
            }
            _ => {
                self.comment("(str.len)");
                self.ins(&format!("mov {out}, {}", s.len()));
            }
        }
        self.commit_gpr(dst, &out);
        Ok(())
    }

    fn emit_print_str(&mut self, args: &[Arg], span: Span) -> Result<(), CodegenError> {
        let s = match args.first() {
            Some(Arg::Const(Const {
                value: ConstValue::Str(s),
                ..
            })) => s.clone(),
            _ => {
                return Err(codegen_error_reason(
                    "string_literal_required",
                    "`print.str` требует строковый литерал",
                    span,
                )
                .with_detail("operation", "print.str"));
            }
        };
        let label = self.cg.intern_str(&s);
        let len = s.len();
        self.comment("(print.str)");
        self.ins("mov edi, 1");
        self.ins(&format!("lea rsi, [rel {label}]"));
        self.ins(&format!("mov edx, {len}"));
        self.ins("mov eax, 1");
        self.ins("syscall");
        Ok(())
    }

    fn emit_munmap(&mut self, span: Span) -> Result<(), CodegenError> {
        if !self.cg.bounds_check {
            self.comment("(syscall 11 ...)");
            self.ins("mov eax, 11");
            self.ins("syscall");
            return Ok(());
        }
        self.cg.need_bounds_check = true;
        self.cg.need_mmap_tbl = true;
        self.comment("(sys.munmap ...)");
        self.ins("sub rsp, 16");
        self.cg.depth += 16;
        self.ins("mov qword [rsp], 0");
        let no_prep = self.new_label("munmap_noprep");
        self.ins("test rdi, 4095");
        self.ins(&format!("jnz {no_prep}"));
        self.ins("test rsi, rsi");
        self.ins(&format!("jz {no_prep}"));
        self.ins("call __rt_unmap_prepare");
        let id = self.cg.bc_sites.len();
        let site_label = format!("bc_site_{id}");
        self.cg
            .bc_sites
            .push((site_label.clone(), span.line, span.col));
        self.label(&site_label);
        self.ins("mov [rsp], rax");
        self.label(&no_prep);
        self.ins("mov eax, 11");
        self.ins("syscall");
        let skip = self.new_label("munmap_err");
        self.ins("test rax, rax");
        self.ins(&format!("jnz {skip}"));
        self.ins("mov rdi, [rsp]");
        self.call_aligned("__rt_unmap_commit");
        self.label(&skip);
        self.ins("add rsp, 16");
        self.cg.depth -= 16;
        Ok(())
    }
}

fn sema_ret_ty(op: &str) -> Option<Ty> {
    crate::sema::builtin_sig(op).map(|s| s.ret)
}

fn disp(v: i64) -> String {
    if v == 0 {
        String::new()
    } else if v < 0 {
        format!("{v}")
    } else {
        format!("+{v}")
    }
}
