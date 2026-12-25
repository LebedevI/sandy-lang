//! Понижение типизированного IR → NASM (x86-64), этап 58, E58-02.
//!
//! E58-06: текстовые пепхолы AST-кодогена (`peephole.rs`,
//! `try_deferred_increment`) здесь не используются — IR-путь от них не
//! зависит (они остаются помеченным временным этапом AST-пути до E58-07).
//!
//! Вход — `ir::Module` (после `sema` → `inline` → `vectorize` и верификатора),
//! выход — тот же формат `.asm`, что у AST-пути: заголовок, `.text` с
//! функциями, рантайм-хелперы [`Codegen::emit_runtime`], данные
//! [`Codegen::emit_data`] и `.note.GNU-stack`.
//!
//! Устройство:
//! * каждый слот IR живёт в кадре `[rbp-N]` (параметры, локальные, времена);
//! * инструкция `Assign`/`Eval` вычисляет `Rvalue` в скретч-регистр пула
//!   (через ту же эмиссию операций, что и AST-путь: [`Codegen::eval_op`]) и
//!   сохраняет результат в слот назначения — операнды читаются из слотов до
//!   записи, поэтому `dst == src` безопасен;
//! * базовые блоки — метки `__ir_bb_<fn>_<id>`, терминаторы — `jmp`/`jnz`/
//!   `leave; ret`; переход на следующий по порядку блок не эмитится;
//! * `Eval` с `sys.exit` даёт `exit_group` и `Term::Unreachable` без эпилога.
//!
//! Понижение сознательно не повторяет AST-оптимизации кодогена (промоция
//! циклов, `cmov`, отложенные нулевые аккумуляторы и т. п.) — они переносятся
//! на IR отдельными подэтапами (E58-03…E58-06). Семантика при этом совпадает:
//! порядок вычислений задан инструкциями IR, а каждая операция эмитится тем же
//! кодом, что и раньше.

use std::fmt::Write as _;

use super::{Cls, Codegen, CodegenConfig, CodegenError, align_up, cls_of, codegen_error_reason};
use crate::ast::{Expr, Span, Ty};
use crate::backend::x86_64::abi::{ARG_REGS, XMM_REGS};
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

/// Понижение `ir::Module` в NASM с теми же настройками, что у AST-кодогена.
///
/// E58-03: перед понижением к копии модуля применяются IR-проходы
/// [`crate::ir::opt::optimize`] (детерминированно, по одной функции) и
/// повторная верификация результата.
pub fn generate_ir(module: &ir::Module, cfg: CodegenConfig) -> Result<String, Vec<CodegenError>> {
    let mut module = module.clone();
    crate::ir::opt::optimize(&mut module);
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
        pinned: std::collections::BTreeMap::new(),
        zero_loop: None,
    };
    let mut errs = Vec::new();

    cg.emit_header_for(module.fns.iter().any(|f| f.name == "_start"));
    for (index, f) in module.fns.iter().enumerate() {
        if let Err(e) = cg.gen_fn_ir(f, index) {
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

/// Операнд IR как выражение для переиспользуемой эмиссии операций.
///
/// Слот — имя синтетической переменной кадра; константа — литерал AST
/// (целый/вещественный/строковый), чтобы операции вроде `str.ptr`/`str.len`/
/// `alloc_aligned`/`thread.spawn`, различающие вид аргумента, работали как на
/// исходном AST.
fn operand_expr(op: &Operand, span: Span) -> Expr {
    match op {
        Operand::Slot(id) => Expr::Ident {
            name: slot_key(*id),
            span,
        },
        Operand::Const(c) => const_expr(c, span),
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
        ConstValue::Str(value) => Expr::Str {
            value: value.clone(),
            span,
        },
    }
}

impl Codegen {
    fn slot_of(&self, id: SlotId, span: Span) -> Result<(i32, Ty), CodegenError> {
        self.slots
            .get(&slot_key(id))
            .copied()
            .ok_or_else(|| codegen_error_reason("bad_slot", format!("нет слота ${}", id.0), span))
    }

    fn gen_fn_ir(&mut self, f: &ir::Func, fn_index: usize) -> Result<(), CodegenError> {
        self.slots.clear();
        self.promoted.clear();
        self.pinned.clear();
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

        for (i, block) in f.blocks.iter().enumerate() {
            self.label(&block_label(fn_index, block.id));
            for inst in &block.insts {
                self.gen_inst_ir(inst)?;
            }
            let next = f.blocks.get(i + 1).map(|b| b.id);
            self.gen_term_ir(&block.term, f, fn_index, next)?;
        }
        Ok(())
    }

    fn gen_inst_ir(&mut self, inst: &Inst) -> Result<(), CodegenError> {
        let span = inst.span;
        match &inst.kind {
            InstKind::Assign { dst, value } => {
                let (off, ty) = self.slot_of(*dst, span)?;
                match value {
                    Rvalue::Copy(src) => {
                        if src != dst {
                            let (soff, sty) = self.slot_of(*src, span)?;
                            let d = self.alloc_or(ty, span)?;
                            self.load_slot(soff, sty, d);
                            self.store_slot(off, ty, d);
                            self.free(ty, d);
                        }
                    }
                    _ => {
                        let d = self.alloc_or(ty, span)?;
                        self.eval_rvalue_ir(value, span, d, ty)?;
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
                self.eval_rvalue_ir(value, span, d, eval_ty)?;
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
    ) -> Result<(), CodegenError> {
        match value {
            Rvalue::Const(c) => {
                let e = const_expr(c, span);
                self.eval(&e, dst, ty)
            }
            Rvalue::Copy(src) => {
                let e = operand_expr(&Operand::Slot(*src), span);
                self.eval(&e, dst, ty)
            }
            Rvalue::Builtin { op, args } => {
                let exprs: Vec<Expr> = args.iter().map(|a| operand_expr(a, span)).collect();
                self.eval_op(op, &exprs, span, dst, ty)
            }
            Rvalue::Call { callee, args } => {
                let mut exprs = Vec::with_capacity(args.len() + 1);
                exprs.push(Expr::Ident {
                    name: callee.clone(),
                    span,
                });
                exprs.extend(args.iter().map(|a| operand_expr(a, span)));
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
                    operand_expr(stack_top, span),
                    operand_expr(arg, span),
                ];
                self.eval_op("thread.spawn", &exprs, span, dst, ty)
            }
            Rvalue::Select {
                cond,
                then_value,
                else_value,
            } => {
                // cond != 0 ? then : else (только i64/u64): условие и обе
                // ветви — уже готовые операнды, поэтому сравнение и
                // безветвевой выбор из трёх регистров пула.
                let c = self.alloc_or(Ty::I64, span)?;
                let ce = operand_expr(cond, span);
                self.eval(&ce, c, Ty::I64)?;
                let ee = operand_expr(else_value, span);
                self.eval(&ee, dst, ty)?;
                let t = self.alloc_or(ty, span)?;
                let te = operand_expr(then_value, span);
                self.eval(&te, t, ty)?;
                let (cd, dd, td) = (self.rn(Ty::I64, c), self.rn(ty, dst), self.rn(ty, t));
                self.ins(&format!("test {cd}, {cd}"));
                self.ins(&format!("cmovnz {dd}, {td}"));
                self.free(ty, t);
                self.free(Ty::I64, c);
                Ok(())
            }
            Rvalue::MulAddConst { x, mul, add } => {
                let xe = operand_expr(x, span);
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

    /// Тип результата `Rvalue` (для выбора класса скретч-регистра `Eval`).
    fn rvalue_ty(&self, value: &Rvalue) -> Ty {
        match value {
            Rvalue::Const(c) => c.ty,
            Rvalue::Copy(id) => self
                .slots
                .get(&slot_key(*id))
                .map(|(_, t)| *t)
                .unwrap_or(Ty::I64),
            Rvalue::Builtin { op, .. } => sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::I64),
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
                let cond_expr = operand_expr(cond, *span);
                self.gen_cond(&cond_expr, &block_label(fn_index, *then_bb), true)?;
                if next != Some(*else_bb) {
                    self.ins(&format!("jmp {}", block_label(fn_index, *else_bb)));
                }
            }
            Term::Ret { value, span } => {
                self.comment("(ret ...)");
                if let Some(v) = value {
                    let e = operand_expr(v, *span);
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
