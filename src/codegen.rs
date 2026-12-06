//! Генератор ассемблера NASM (x86-64, целевая микроархитектура Sandy Bridge).
//!
//! Стратегия: «стековый» бэкенд — предсказуемый и легко проверяемый.
//! Значения трёх классов живут в разных регистрах-аккумуляторах:
//!   * целые / указатели — `rax`
//!   * скалярные f32/f64   — `xmm0`
//!   * векторы            — `xmm0` (128-бит) или `ymm0` (256-бит)
//! Промежуточные значения сохраняются в стек, локальные — в кадре `[rbp-N]`.
//!
//! Используются только инструкции Sandy Bridge: базовый x86-64, SSE2,
//! SSE4.1 (`pmulld`), AVX 1.0 (VEX-формы, включая AVX-формы SSE-инструкций).
//! 256-битные операции применяются ИСКЛЮЧИТЕЛЬНО к float/double.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};
use crate::sema;

#[derive(Clone, Debug)]
pub struct CodegenError {
    pub msg: String,
    pub span: Span,
}

impl std::fmt::Display for CodegenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (позиция {})", self.msg, self.span)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cls {
    Int,
    Float,
    Vec,
}

fn cls_of(t: Ty) -> Cls {
    match t {
        Ty::F32 | Ty::F64 => Cls::Float,
        Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d => Cls::Vec,
        _ => Cls::Int,
    }
}

fn align_up(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// Целочисленные регистры аргументов (System V AMD64 ABI).
const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];
/// Векторные/плавающие регистры аргументов.
const XMM_REGS: [&str; 8] = [
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
];

pub struct Codegen {
    out: String,
    slots: HashMap<String, (i32, Ty)>,
    label_id: usize,
    buf_id: usize,
    ro_id: usize,
    buffers: Vec<(String, usize, usize)>,
    consts: Vec<(String, String)>,
    /// Сдвиг rsp относительно выровненного кадра — нужен для `call`.
    depth: usize,
    fns: HashMap<String, (Vec<Ty>, Ty)>,
}

pub fn generate(prog: &Program) -> Result<String, Vec<CodegenError>> {
    let fns = prog
        .fns
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                (f.params.iter().map(|p| p.ty).collect::<Vec<_>>(), f.ret),
            )
        })
        .collect();

    let mut cg = Codegen {
        out: String::new(),
        slots: HashMap::new(),
        label_id: 0,
        buf_id: 0,
        ro_id: 0,
        buffers: Vec::new(),
        consts: Vec::new(),
        depth: 0,
        fns,
    };
    let mut errs = Vec::new();

    cg.emit_header(prog);
    for f in &prog.fns {
        if let Err(e) = cg.gen_fn(f) {
            errs.push(e);
        }
    }
    cg.emit_data();

    cg.out
        .push_str("\nsection .note.GNU-stack noalloc noexec nowrite progbits\n");

    if errs.is_empty() {
        Ok(cg.out)
    } else {
        Err(errs)
    }
}

fn collect_lets<'a>(body: &'a [Stmt], out: &mut Vec<(&'a str, Ty)>) {
    for s in body {
        match s {
            Stmt::Let { name, ty, .. } => out.push((name.as_str(), *ty)),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_lets(then_body, out);
                if let Some(e) = else_body {
                    collect_lets(e, out);
                }
            }
            Stmt::While { body, .. } => collect_lets(body, out),
            _ => {}
        }
    }
}

impl Codegen {
    fn ins(&mut self, s: &str) {
        let _ = writeln!(self.out, "    {s}");
    }

    fn label(&mut self, s: &str) {
        let _ = writeln!(self.out, "{s}:");
    }

    fn comment(&mut self, s: &str) {
        let _ = writeln!(self.out, "    ; {s}");
    }

    fn new_label(&mut self, kind: &str) -> String {
        self.label_id += 1;
        // Без ведущей точки: `.` в NASM делает метку локальной для
        // предшествующей метки, а нам нужны уникальные имена в файле.
        format!("lbl_{kind}_{}", self.label_id)
    }

    fn emit_header(&mut self, prog: &Program) {
        self.out
            .push_str("; Сгенерировано компилятором SandyLang\n");
        self.out
            .push_str("; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)\n");
        self.out
            .push_str("; Синтаксис: NASM, System V AMD64 ABI\n\n");
        self.out.push_str("default rel\n");
        if prog.fns.iter().any(|f| f.name == "_start") {
            self.out.push_str("global _start\n");
        }
        self.out.push_str("\nsection .text\n");
    }

    fn emit_data(&mut self) {
        if !self.consts.is_empty() {
            self.out.push_str("\nsection .rodata\n");
            let consts = std::mem::take(&mut self.consts);
            for (label, directive) in consts {
                let _ = writeln!(self.out, "alignb 8\n{label}: {directive}");
            }
        }
        if !self.buffers.is_empty() {
            self.out.push_str("\nsection .bss\n");
            let bufs = std::mem::take(&mut self.buffers);
            for (label, size, align) in bufs {
                let _ = writeln!(self.out, "alignb {align}\n{label}: resb {size}");
            }
        }
    }

    fn f64_const(&mut self, v: f64) -> String {
        self.ro_id += 1;
        let label = format!("f64c_{}", self.ro_id);
        self.consts
            .push((label.clone(), format!("dq 0x{:016x}", v.to_bits())));
        label
    }

    fn ty_of(&self, e: &Expr) -> Ty {
        match e {
            Expr::Int { .. } => Ty::I64,
            Expr::Float { .. } => Ty::F64,
            Expr::Ident { name, .. } => self.slots.get(name).map(|(_, t)| *t).unwrap_or(Ty::I64),
            Expr::Call { op, args, .. } => {
                if op == "call" {
                    if let Some(Expr::Ident { name, .. }) = args.first() {
                        return self.fns.get(name).map(|(_, r)| *r).unwrap_or(Ty::Void);
                    }
                    Ty::Void
                } else {
                    sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void)
                }
            }
        }
    }

    // ---------- сохранение промежуточных значений ----------

    fn spill(&mut self, ty: Ty) {
        match cls_of(ty) {
            Cls::Int => {
                self.ins("push rax");
                self.depth += 8;
            }
            Cls::Float => {
                self.ins("sub rsp, 16");
                if ty == Ty::F32 {
                    self.ins("vmovss [rsp], xmm0");
                } else {
                    self.ins("vmovsd [rsp], xmm0");
                }
                self.depth += 16;
            }
            Cls::Vec => {
                if ty.is_ymm() {
                    self.ins("sub rsp, 32");
                    self.ins("vmovups [rsp], ymm0");
                    self.depth += 32;
                } else {
                    self.ins("sub rsp, 16");
                    self.ins("vmovups [rsp], xmm0");
                    self.depth += 16;
                }
            }
        }
    }

    fn restore(&mut self, ty: Ty, dst: &str) {
        match cls_of(ty) {
            Cls::Int => {
                self.ins(&format!("pop {dst}"));
                self.depth -= 8;
            }
            Cls::Float => {
                if ty == Ty::F32 {
                    self.ins(&format!("vmovss {dst}, [rsp]"));
                } else {
                    self.ins(&format!("vmovsd {dst}, [rsp]"));
                }
                self.ins("add rsp, 16");
                self.depth -= 16;
            }
            Cls::Vec => {
                self.ins(&format!("vmovups {dst}, [rsp]"));
                if ty.is_ymm() {
                    self.ins("add rsp, 32");
                    self.depth -= 32;
                } else {
                    self.ins("add rsp, 16");
                    self.depth -= 16;
                }
            }
        }
    }

    // ---------- функции ----------

    fn gen_fn(&mut self, f: &FnDef) -> Result<(), CodegenError> {
        self.slots.clear();
        // `_start` получает управление сразу от ядра: его rsp выровнен по 16,
        // а после `push rbp` сдвиг составляет 8 байт. У обычной функции
        // возвратный адрес уже лежит на стеке, поэтому сдвига нет.
        self.depth = if f.name == "_start" { 8 } else { 0 };

        let mut declared: Vec<(&str, Ty)> =
            f.params.iter().map(|p| (p.name.as_str(), p.ty)).collect();
        collect_lets(&f.body, &mut declared);

        let mut offset = 0usize;
        for (name, ty) in &declared {
            let size = align_up(ty.size_bytes().max(1), 8);
            offset += size;
            self.slots
                .insert((*name).to_string(), (-(offset as i32), *ty));
        }
        let frame = align_up(offset, 16);

        let _ = write!(self.out, "\n; ---- функция {} ----\n", f.name);
        self.label(&f.name);

        self.comment("пролог: кадр стека");
        self.ins("push rbp");
        self.ins("mov rbp, rsp");
        if frame > 0 {
            self.ins(&format!("sub rsp, {frame}"));
        }

        // Перелив входящих аргументов в слоты кадра.
        let mut ints = 0usize;
        let mut vecs = 0usize;
        for p in &f.params {
            let Some((off, _)) = self.slots.get(&p.name).copied() else {
                continue;
            };
            match cls_of(p.ty) {
                Cls::Int => {
                    if ints < ARG_REGS.len() {
                        self.ins(&format!("mov [rbp{off}], {}", ARG_REGS[ints]));
                        ints += 1;
                    }
                }
                Cls::Float => {
                    if vecs < XMM_REGS.len() {
                        let m = if p.ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                        self.ins(&format!("{m} [rbp{off}], {}", XMM_REGS[vecs]));
                        vecs += 1;
                    }
                }
                Cls::Vec => {
                    if vecs < XMM_REGS.len() {
                        let reg = if p.ty.is_ymm() {
                            format!("ymm{vecs}")
                        } else {
                            format!("xmm{vecs}")
                        };
                        let m = if p.ty == Ty::Vec4i {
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

        let ended = self.gen_block(&f.body)?;

        if !ended {
            self.comment("эпилог");
            self.ins("leave");
            self.ins("ret");
        }
        Ok(())
    }

    fn gen_block(&mut self, body: &[Stmt]) -> Result<bool, CodegenError> {
        let mut ended = false;
        for s in body {
            if ended {
                break;
            }
            ended = self.gen_stmt(s)?;
        }
        Ok(ended)
    }

    fn gen_stmt(&mut self, s: &Stmt) -> Result<bool, CodegenError> {
        match s {
            Stmt::Let { name, value, .. } => {
                self.comment(&format!("(let {name} ...)"));
                self.gen_expr(value)?;
                let (off, ty) = self.slots[name];
                self.store_to_slot(off, ty);
                Ok(false)
            }
            Stmt::Set { name, value, .. } => {
                self.comment(&format!("(set {name} ...)"));
                self.gen_expr(value)?;
                let (off, ty) = self.slots[name];
                self.store_to_slot(off, ty);
                Ok(false)
            }
            Stmt::Ret { value, .. } => {
                self.comment("(ret ...)");
                if let Some(v) = value {
                    self.gen_expr(v)?;
                }
                self.ins("leave");
                self.ins("ret");
                Ok(true)
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                let else_lbl = self.new_label("else");
                let end_lbl = self.new_label("endif");
                self.comment("(if ...)");
                self.gen_expr(cond)?;
                self.ins("test rax, rax");
                self.ins(&format!("jz {else_lbl}"));
                let then_div = self.gen_block(then_body)?;
                if !then_div {
                    self.ins(&format!("jmp {end_lbl}"));
                }
                self.label(&else_lbl);
                let else_div = match else_body {
                    Some(b) => self.gen_block(b)?,
                    None => false,
                };
                self.label(&end_lbl);
                Ok(then_div && else_div && else_body.is_some())
            }
            Stmt::While { cond, body, .. } => {
                let cond_lbl = self.new_label("while_cond");
                let end_lbl = self.new_label("while_end");
                self.comment("(while ...)");
                self.label(&cond_lbl);
                self.gen_expr(cond)?;
                self.ins("test rax, rax");
                self.ins(&format!("jz {end_lbl}"));
                self.gen_block(body)?;
                self.ins(&format!("jmp {cond_lbl}"));
                self.label(&end_lbl);
                Ok(matches!(cond, Expr::Int { value, .. } if *value != 0))
            }
            Stmt::Expr(e) => {
                self.gen_expr(e)?;
                Ok(matches!(e, Expr::Call { op, .. } if op == "sys.exit"))
            }
        }
    }

    fn store_to_slot(&mut self, off: i32, ty: Ty) {
        match cls_of(ty) {
            Cls::Int => self.ins(&format!("mov [rbp{off}], rax")),
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} [rbp{off}], xmm0"));
            }
            Cls::Vec => {
                if ty.is_ymm() {
                    self.ins(&format!("vmovups [rbp{off}], ymm0"));
                } else if ty == Ty::Vec4i {
                    self.ins(&format!("vmovdqu [rbp{off}], xmm0"));
                } else {
                    self.ins(&format!("vmovups [rbp{off}], xmm0"));
                }
            }
        }
    }

    fn load_from_slot(&mut self, off: i32, ty: Ty) {
        match cls_of(ty) {
            Cls::Int => self.ins(&format!("mov rax, [rbp{off}]")),
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} xmm0, [rbp{off}]"));
            }
            Cls::Vec => {
                if ty.is_ymm() {
                    self.ins(&format!("vmovups ymm0, [rbp{off}]"));
                } else if ty == Ty::Vec4i {
                    self.ins(&format!("vmovdqu xmm0, [rbp{off}]"));
                } else {
                    self.ins(&format!("vmovups xmm0, [rbp{off}]"));
                }
            }
        }
    }

    // ---------- выражения ----------

    fn gen_expr(&mut self, e: &Expr) -> Result<(), CodegenError> {
        match e {
            Expr::Int { value, .. } => {
                self.ins(&format!("mov rax, {value}"));
                Ok(())
            }
            Expr::Float { value, .. } => {
                let label = self.f64_const(*value);
                self.comment(&format!("f64 {value}"));
                self.ins(&format!("vmovsd xmm0, [rel {label}]"));
                Ok(())
            }
            Expr::Ident { name, span } => match self.slots.get(name).copied() {
                Some((off, ty)) => {
                    self.load_from_slot(off, ty);
                    Ok(())
                }
                None => Err(CodegenError {
                    msg: format!("нет слота для `{name}`"),
                    span: *span,
                }),
            },
            Expr::Call { op, args, span } => self.gen_call(op, args, *span),
        }
    }

    fn gen_call(&mut self, op: &str, args: &[Expr], span: Span) -> Result<(), CodegenError> {
        if op == "call" {
            return self.gen_user_call(args, span);
        }

        match op {
            "i64.add" | "i64.sub" | "i64.mul" | "i64.eq" | "i64.ne" | "i64.lt" | "i64.le"
            | "i64.gt" | "i64.ge" => self.gen_int_op(op, &args[0], &args[1]),

            "f64.add" | "f64.sub" | "f64.mul" | "f64.div" => {
                self.gen_float_op(op, Ty::F64, &args[0], &args[1])
            }
            "f32.add" | "f32.sub" | "f32.mul" | "f32.div" => {
                self.gen_float_op(op, Ty::F32, &args[0], &args[1])
            }

            "i64.to_f64" => {
                self.comment("(i64.to_f64)");
                self.gen_expr(&args[0])?;
                self.ins("vcvtsi2sd xmm0, xmm0, rax");
                Ok(())
            }
            "i64.to_f32" => {
                self.comment("(i64.to_f32)");
                self.gen_expr(&args[0])?;
                self.ins("vcvtsi2ss xmm0, xmm0, rax");
                Ok(())
            }
            "f64.to_i64" => {
                self.comment("(f64.to_i64)");
                self.gen_expr(&args[0])?;
                self.ins("vcvttsd2si rax, xmm0");
                Ok(())
            }
            "f32.to_i64" => {
                self.comment("(f32.to_i64)");
                self.gen_expr(&args[0])?;
                self.ins("vcvttss2si rax, xmm0");
                Ok(())
            }

            "load.i64" | "load.f64" | "load.f32" => self.gen_load(op, &args[0], &args[1]),
            "store.i64" | "store.f64" | "store.f32" => {
                self.gen_store(op, &args[0], &args[1], &args[2])
            }

            "avx.load_ps" | "avx.load_pd" | "sse.load_ps" | "sse.load_epi32" => {
                self.gen_vec_load(op, &args[0], &args[1])
            }
            "avx.store_ps" | "avx.store_pd" | "sse.store_ps" | "sse.store_epi32" => {
                self.gen_vec_store(op, &args[0], &args[1], &args[2])
            }

            "avx.add_ps" | "avx.sub_ps" | "avx.mul_ps" | "avx.div_ps" | "avx.add_pd"
            | "avx.sub_pd" | "avx.mul_pd" | "avx.div_pd" | "sse.add_ps" | "sse.sub_ps"
            | "sse.mul_ps" | "sse.div_ps" | "sse.add_epi32" | "sse.sub_epi32" | "sse.mul_epi32" => {
                let ty = sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void);
                self.gen_vec_op(op, ty, &args[0], &args[1])
            }

            "avx.broadcast_ss" => {
                // На Sandy Bridge легальна ТОЛЬКО форма с источником в памяти:
                // регистровая форма `vbroadcastss ymm, xmm` появилась в AVX2
                // и вызывает SIGILL. Проверено на живом Xeon E3-1270.
                self.comment("(avx.broadcast_ss) — broadcast из памяти");
                self.gen_expr(&args[0])?;
                self.ins("sub rsp, 16");
                self.ins("vmovss [rsp], xmm0");
                self.ins("vbroadcastss ymm0, dword [rsp]");
                self.ins("add rsp, 16");
                Ok(())
            }
            "avx.broadcast_sd" => {
                self.comment("(avx.broadcast_sd) — broadcast из памяти");
                self.gen_expr(&args[0])?;
                self.ins("sub rsp, 16");
                self.ins("vmovsd [rsp], xmm0");
                self.ins("vbroadcastsd ymm0, qword [rsp]");
                self.ins("add rsp, 16");
                Ok(())
            }
            "sse.broadcast_ss" => {
                self.comment("(sse.broadcast_ss) — broadcast из памяти");
                self.gen_expr(&args[0])?;
                self.ins("sub rsp, 16");
                self.ins("vmovss [rsp], xmm0");
                self.ins("vbroadcastss xmm0, dword [rsp]");
                self.ins("add rsp, 16");
                Ok(())
            }
            "sse.broadcast_epi32" => {
                self.comment("(sse.broadcast_epi32)");
                self.gen_expr(&args[0])?;
                self.ins("vmovd xmm0, eax");
                self.ins("vpshufd xmm0, xmm0, 0");
                Ok(())
            }

            "alloc_aligned" => {
                let (
                    Expr::Int {
                        value: size,
                        span: sspan,
                    },
                    Expr::Int { value: align, .. },
                ) = (&args[0], &args[1])
                else {
                    return Err(CodegenError {
                        msg: "`alloc_aligned` принимает только целые константы".into(),
                        span,
                    });
                };
                let size = *size as usize;
                let align = *align as usize;
                if size == 0 || align == 0 || align & (align - 1) != 0 {
                    return Err(CodegenError {
                        msg: "`alloc_aligned`: размер > 0, выравнивание — степень двойки".into(),
                        span: *sspan,
                    });
                }
                self.buf_id += 1;
                let label = format!("buf_{}", self.buf_id);
                self.comment(&format!("(alloc_aligned {size} {align}) -> {label}"));
                self.buffers.push((label.clone(), size, align));
                self.ins(&format!("lea rax, [rel {label}]"));
                Ok(())
            }

            "sys.exit" => {
                self.comment("(sys.exit code) -> syscall 60");
                self.gen_expr(&args[0])?;
                self.ins("mov rdi, rax");
                self.ins("mov eax, 60");
                self.ins("syscall");
                Ok(())
            }

            other => Err(CodegenError {
                msg: format!("генерация для операции `{other}` не реализована"),
                span,
            }),
        }
    }

    fn gen_int_op(&mut self, op: &str, lhs: &Expr, rhs: &Expr) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        self.gen_expr(lhs)?;
        self.spill(Ty::I64);
        self.gen_expr(rhs)?;
        self.restore(Ty::I64, "rcx");
        match op {
            "i64.add" => {
                self.ins("add rcx, rax");
                self.ins("mov rax, rcx");
            }
            "i64.sub" => {
                self.ins("sub rcx, rax");
                self.ins("mov rax, rcx");
            }
            "i64.mul" => {
                self.ins("imul rcx, rax");
                self.ins("mov rax, rcx");
            }
            _ => {
                self.ins("cmp rcx, rax");
                let set = match op {
                    "i64.eq" => "sete",
                    "i64.ne" => "setne",
                    "i64.lt" => "setl",
                    "i64.le" => "setle",
                    "i64.gt" => "setg",
                    "i64.ge" => "setge",
                    _ => unreachable!(),
                };
                self.ins(&format!("{set} al"));
                self.ins("movzx rax, al");
            }
        }
        Ok(())
    }

    fn gen_float_op(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        self.gen_expr(lhs)?;
        self.spill(ty);
        self.gen_expr(rhs)?;
        self.restore(ty, "xmm1");
        let suffix = if ty == Ty::F32 { "ss" } else { "sd" };
        let base = match op.split('.').nth(1).unwrap_or("") {
            "add" => "add",
            "sub" => "sub",
            "mul" => "mul",
            "div" => "div",
            _ => {
                return Err(CodegenError {
                    msg: format!("неизвестная вещественная операция `{op}`"),
                    span: Span::default(),
                });
            }
        };
        self.ins(&format!("v{base}{suffix} xmm0, xmm1, xmm0"));
        Ok(())
    }

    fn gen_vec_op(&mut self, op: &str, ty: Ty, lhs: &Expr, rhs: &Expr) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        self.gen_expr(lhs)?;
        self.spill(ty);
        self.gen_expr(rhs)?;
        let dst = if ty.is_ymm() { "ymm0" } else { "xmm0" };
        let src = if ty.is_ymm() { "ymm1" } else { "xmm1" };
        self.restore(ty, src);

        let mnem = if ty == Ty::Vec4i {
            match op.split('.').nth(1).unwrap_or("") {
                "add_epi32" => "vpaddd",
                "sub_epi32" => "vpsubd",
                "mul_epi32" => "vpmulld",
                other => {
                    return Err(CodegenError {
                        msg: format!("неизвестная целочисленная векторная операция `{other}`"),
                        span: Span::default(),
                    });
                }
            }
        } else {
            match op.split('.').nth(1).unwrap_or("") {
                "add_ps" => "vaddps",
                "sub_ps" => "vsubps",
                "mul_ps" => "vmulps",
                "div_ps" => "vdivps",
                "add_pd" => "vaddpd",
                "sub_pd" => "vsubpd",
                "mul_pd" => "vmulpd",
                "div_pd" => "vdivpd",
                other => {
                    return Err(CodegenError {
                        msg: format!("неизвестная векторная операция `{other}`"),
                        span: Span::default(),
                    });
                }
            }
        };
        self.ins(&format!("{mnem} {dst}, {src}, {dst}"));
        Ok(())
    }

    /// Достаёт адрес `ptr + off` в `rcx`. Значение `rax` при этом теряется.
    fn gen_addr(&mut self, ptr: &Expr, off: &Expr) -> Result<(), CodegenError> {
        self.gen_expr(ptr)?;
        self.spill(Ty::Ptr);
        self.gen_expr(off)?;
        self.restore(Ty::Ptr, "rcx");
        self.ins("add rcx, rax");
        Ok(())
    }

    fn gen_load(&mut self, op: &str, ptr: &Expr, off: &Expr) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off)"));
        self.gen_addr(ptr, off)?;
        let m = match op {
            "load.i64" => "mov rax, [rcx]",
            "load.f64" => "vmovsd xmm0, [rcx]",
            "load.f32" => "vmovss xmm0, [rcx]",
            _ => unreachable!(),
        };
        self.ins(m);
        Ok(())
    }

    fn gen_store(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off value)"));
        let vty = self.ty_of(val);
        self.gen_expr(val)?;
        self.spill(vty);
        self.gen_addr(ptr, off)?;
        // Адрес в rcx; значение возвращаем из стека в его регистр.
        match cls_of(vty) {
            Cls::Int => self.restore(vty, "rax"),
            _ => self.restore(vty, "xmm0"),
        }
        let m = match op {
            "store.i64" => "mov [rcx], rax",
            "store.f64" => "vmovsd [rcx], xmm0",
            "store.f32" => "vmovss [rcx], xmm0",
            _ => unreachable!(),
        };
        self.ins(m);
        Ok(())
    }

    fn gen_vec_load(&mut self, op: &str, ptr: &Expr, off: &Expr) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off)"));
        self.gen_addr(ptr, off)?;
        let m = match op {
            "avx.load_ps" | "avx.load_pd" => "vmovups ymm0, [rcx]",
            "sse.load_ps" => "vmovups xmm0, [rcx]",
            "sse.load_epi32" => "vmovdqu xmm0, [rcx]",
            _ => unreachable!(),
        };
        self.ins(m);
        Ok(())
    }

    fn gen_vec_store(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off value)"));
        let vty = self.ty_of(val);
        self.gen_expr(val)?;
        self.spill(vty);
        self.gen_addr(ptr, off)?;
        let reg = if vty.is_ymm() { "ymm0" } else { "xmm0" };
        self.restore(vty, reg);
        let m = match op {
            "avx.store_ps" | "avx.store_pd" => "vmovups [rcx], ymm0",
            "sse.store_ps" => "vmovups [rcx], xmm0",
            "sse.store_epi32" => "vmovdqu [rcx], xmm0",
            _ => unreachable!(),
        };
        self.ins(m);
        Ok(())
    }

    fn gen_user_call(&mut self, args: &[Expr], span: Span) -> Result<(), CodegenError> {
        let Some(Expr::Ident { name, .. }) = args.first() else {
            return Err(CodegenError {
                msg: "первый аргумент `call` должен быть именем функции".into(),
                span,
            });
        };
        let Some((params, _ret)) = self.fns.get(name).cloned() else {
            return Err(CodegenError {
                msg: format!("функция `{name}` не найдена"),
                span,
            });
        };

        self.comment(&format!("(call {name} ...)"));
        let given = &args[1..];

        // 1. Вычисляем и складываем аргументы в стек в порядке объявления.
        let mut tys = Vec::with_capacity(given.len());
        for (arg, pty) in given.iter().zip(params.iter()) {
            let _ = pty;
            let t = self.ty_of(arg);
            self.gen_expr(arg)?;
            self.spill(t);
            tys.push(t);
        }

        // 2. Раздаём регистры по System V ABI: целые и векторные — независимо.
        let mut ints = 0usize;
        let mut vecs = 0usize;
        let mut dst = Vec::with_capacity(tys.len());
        for t in &tys {
            match cls_of(*t) {
                Cls::Int => {
                    if ints >= ARG_REGS.len() {
                        return Err(CodegenError {
                            msg: "слишком много целочисленных аргументов (максимум 6)".into(),
                            span,
                        });
                    }
                    dst.push(ARG_REGS[ints].to_string());
                    ints += 1;
                }
                Cls::Float | Cls::Vec => {
                    if vecs >= XMM_REGS.len() {
                        return Err(CodegenError {
                            msg: "слишком много векторных аргументов (максимум 8)".into(),
                            span,
                        });
                    }
                    let base = if t.is_ymm() { "ymm" } else { "xmm" };
                    dst.push(format!("{base}{vecs}"));
                    vecs += 1;
                }
            }
        }

        // 3. Снимаем со стека в обратном порядке.
        for i in (0..tys.len()).rev() {
            let t = tys[i];
            let d = dst[i].clone();
            self.restore(t, &d);
        }

        // 4. Выравниваем rsp по 16 байт перед call (System V AMD64 ABI).
        let pad = (16 - self.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.depth += pad;
        }
        self.ins(&format!("call {name}"));
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.depth -= pad;
        }
        Ok(())
    }
}
