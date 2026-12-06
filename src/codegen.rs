//! Генератор ассемблера NASM (x86-64, целевая микроархитектура Sandy Bridge).
//!
//! Стратегия кодогенерации: простой и предсказуемый «стековый» бэкенд.
//! Выражения вычисляются в `rax`, промежуточные значения складываются в стек,
//! локальные переменные живут в кадре `[rbp - N]`. Это не оптимально, но
//! корректно, легко проверяемо и не использует ничего, кроме базового x86-64.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};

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

pub struct Codegen {
    out: String,
    slots: HashMap<String, i32>,
    label_id: usize,
    /// Насколько сдвинут rsp относительно выровненного кадра (для call).
    depth: usize,
}

fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) / a * a
}

/// Регистры для первых шести целочисленных аргументов по System V AMD64 ABI.
const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

pub fn generate(prog: &Program) -> Result<String, Vec<CodegenError>> {
    let mut cg = Codegen {
        out: String::new(),
        slots: HashMap::new(),
        label_id: 0,
        depth: 0,
    };
    let mut errs = Vec::new();

    cg.emit_header(prog);

    for f in &prog.fns {
        if let Err(e) = cg.gen_fn(f) {
            errs.push(e);
        }
    }

    cg.out.push_str("\nsection .note.GNU-stack noalloc noexec nowrite progbits\n");

    if errs.is_empty() { Ok(cg.out) } else { Err(errs) }
}

impl Codegen {
    fn emit_header(&mut self, prog: &Program) {
        self.out.push_str("; Сгенерировано компилятором SandyLang\n");
        self.out.push_str("; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)\n");
        self.out.push_str("; Синтаксис: NASM, System V AMD64 ABI\n\n");
        self.out.push_str("default rel\n");
        if prog.fns.iter().any(|f| f.name == "_start") {
            self.out.push_str("global _start\n");
        }
        self.out.push_str("\nsection .text\n");
    }

    fn ins(&mut self, s: &str) {
        let _ = writeln!(self.out, "    {s}");
    }

    fn label(&mut self, s: &str) {
        let _ = writeln!(self.out, "{s}:");
    }

    fn comment(&mut self, s: &str) {
        let _ = writeln!(self.out, "    ; {s}");
    }

    fn gen_fn(&mut self, f: &FnDef) -> Result<(), CodegenError> {
        // --- раскладка кадра: сначала параметры, затем let-переменные ---
        self.slots.clear();
        let mut offset = 0usize;
        let mut ordered: Vec<(&String, Ty)> = Vec::new();
        for p in &f.params {
            ordered.push((&p.name, p.ty));
        }
        for s in &f.body {
            if let Stmt::Let { name, ty, .. } = s {
                ordered.push((name, *ty));
            }
        }
        for (name, ty) in &ordered {
            let size = align_up(ty.size_bytes().max(1), 8);
            offset += size;
            self.slots.insert((*name).clone(), -(offset as i32));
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

        // Перелив входящих аргументов из регистров в их слоты.
        for (i, p) in f.params.iter().enumerate() {
            if i >= ARG_REGS.len() {
                break;
            }
            if let Some(off) = self.slots.get(&p.name) {
                self.ins(&format!("mov [rbp{off}], {}", ARG_REGS[i]));
            }
        }

        let mut ended = false;
        for s in &f.body {
            if ended {
                break;
            }
            ended = self.gen_stmt(s)?;
        }

        // Если функция «проваливается» в конец, закрываем кадр аккуратно.
        if !ended {
            self.comment("эпилог");
            self.ins("leave");
            self.ins("ret");
        }

        Ok(())
    }

    /// Возвращает true, если управление после оператора не продолжается.
    fn gen_stmt(&mut self, s: &Stmt) -> Result<bool, CodegenError> {
        match s {
            Stmt::Let { name, value, .. } => {
                self.comment(&format!("(let {name} ...)"));
                self.gen_expr(value)?;
                let off = self.slots[name];
                self.ins(&format!("mov [rbp{off}], rax"));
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
            Stmt::Expr(e) => self.gen_expr(e).map(|_| matches!(e, Expr::Call { op, .. } if op == "sys.exit")),
        }
    }

    /// Генерирует выражение; результат оказывается в `rax`.
    fn gen_expr(&mut self, e: &Expr) -> Result<(), CodegenError> {
        match e {
            Expr::Int { value, .. } => {
                self.ins(&format!("mov rax, {value}"));
                Ok(())
            }
            Expr::Float { span, .. } => Err(CodegenError {
                msg: "вещественные литералы будут поддержаны на Этапе 3".into(),
                span: *span,
            }),
            Expr::Ident { name, span } => match self.slots.get(name) {
                Some(off) => {
                    self.ins(&format!("mov rax, [rbp{off}]"));
                    Ok(())
                }
                None => Err(CodegenError { msg: format!("нет слота для `{name}`"), span: *span }),
            },
            Expr::Call { op, args, span } => self.gen_call(op, args, *span),
        }
    }

    fn gen_call(&mut self, op: &str, args: &[Expr], span: Span) -> Result<(), CodegenError> {
        match op {
            "i64.add" | "i64.sub" | "i64.mul" => {
                self.comment(&format!("({op} ...)"));
                self.gen_expr(&args[0])?;
                self.ins("push rax");
                self.depth += 8;
                self.gen_expr(&args[1])?;
                self.ins("pop rcx");
                self.depth -= 8;
                match op {
                    "i64.add" => self.ins("add rcx, rax"),
                    "i64.sub" => self.ins("sub rcx, rax"),
                    "i64.mul" => self.ins("imul rcx, rax"),
                    _ => unreachable!(),
                }
                self.ins("mov rax, rcx");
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
}
