//! Генератор ассемблера NASM (x86-64, целевая микроархитектура Sandy Bridge).
//!
//! Стратегия кодогенерации: простой и предсказуемый «стековый» бэкенд.
//! Выражения вычисляются в `rax`, промежуточные значения складываются в стек,
//! локальные переменные живут в кадре `[rbp - N]`. Это не оптимально, но
//! корректно, легко проверяемо и не использует ничего, кроме базового x86-64
//! (плюс AVX 1.0 для векторов на Этапе 3).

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

/// Статический буфер в .bss, созданный `alloc_aligned`.
struct Buffer {
    label: String,
    size: usize,
    align: usize,
}

pub struct Codegen {
    out: String,
    slots: HashMap<String, i32>,
    label_id: usize,
    buf_id: usize,
    buffers: Vec<Buffer>,
}

fn align_up(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// Регистры первых шести целочисленных аргументов по System V AMD64 ABI.
const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

pub fn generate(prog: &Program) -> Result<String, Vec<CodegenError>> {
    let mut cg = Codegen {
        out: String::new(),
        slots: HashMap::new(),
        label_id: 0,
        buf_id: 0,
        buffers: Vec::new(),
    };
    let mut errs = Vec::new();

    cg.emit_header(prog);

    for f in &prog.fns {
        if let Err(e) = cg.gen_fn(f) {
            errs.push(e);
        }
    }

    if !cg.buffers.is_empty() {
        cg.out.push_str("\nsection .bss\n");
        // Копируем, чтобы обойти заимствование self.out.
        let bufs: Vec<(String, usize, usize)> =
            cg.buffers.iter().map(|b| (b.label.clone(), b.size, b.align)).collect();
        for (label, size, align) in bufs {
            let _ = writeln!(cg.out, "alignb {align}\n{label}: resb {size}");
        }
    }

    cg.out.push_str("\nsection .note.GNU-stack noalloc noexec nowrite progbits\n");

    if errs.is_empty() { Ok(cg.out) } else { Err(errs) }
}

fn collect_lets<'a>(body: &'a [Stmt], out: &mut Vec<(&'a str, Ty)>) {
    for s in body {
        match s {
            Stmt::Let { name, ty, .. } => out.push((name.as_str(), *ty)),
            Stmt::If { then_body, else_body, .. } => {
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

    fn new_label(&mut self, kind: &str) -> String {
        self.label_id += 1;
        // Без ведущей точки: `.` в NASM делает метку локальной для
        // предшествующей глобальной, а нам нужны уникальные имена в файле.
        format!("lbl_{kind}_{}", self.label_id)
    }

    fn gen_fn(&mut self, f: &FnDef) -> Result<(), CodegenError> {
        // --- раскладка кадра: параметры, затем все let-переменные функции ---
        self.slots.clear();
        let mut declared: Vec<(&str, Ty)> = f.params.iter().map(|p| (p.name.as_str(), p.ty)).collect();
        collect_lets(&f.body, &mut declared);

        let mut offset = 0usize;
        for (name, ty) in &declared {
            let size = align_up(ty.size_bytes().max(1), 8);
            offset += size;
            self.slots.insert((*name).to_string(), -(offset as i32));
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

        for (i, p) in f.params.iter().enumerate() {
            if i >= ARG_REGS.len() {
                break;
            }
            let off = self.slots[&p.name];
            self.ins(&format!("mov [rbp{off}], {}", ARG_REGS[i]));
        }

        let ended = self.gen_block(&f.body)?;

        if !ended {
            self.comment("эпилог");
            self.ins("leave");
            self.ins("ret");
        }

        Ok(())
    }

    /// Генерирует блок операторов. Возвращает true, если блок гарантированно
    /// завершает управление (после него код недостижим).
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
                let off = self.slots[name];
                self.ins(&format!("mov [rbp{off}], rax"));
                Ok(false)
            }
            Stmt::Set { name, value, .. } => {
                self.comment(&format!("(set {name} ...)"));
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
            Stmt::If { cond, then_body, else_body, .. } => {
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
                // Бесконечный цикл `(while 1 ...)` не возвращает управление.
                Ok(matches!(cond, Expr::Int { value, .. } if *value != 0))
            }
            Stmt::Expr(e) => {
                self.gen_expr(e)?;
                Ok(matches!(e, Expr::Call { op, .. } if op == "sys.exit"))
            }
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
                self.gen_binop(op, &args[0], &args[1])?;
                Ok(())
            }
            "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge" => {
                self.gen_cmp(op, &args[0], &args[1])?;
                Ok(())
            }
            "load.i64" => {
                self.comment("(load.i64 ptr off)");
                self.gen_expr(&args[0])?;
                self.ins("push rax");
                self.gen_expr(&args[1])?;
                self.ins("pop rcx");
                self.ins("mov rax, [rcx + rax]");
                Ok(())
            }
            "store.i64" => {
                self.comment("(store.i64 ptr off value)");
                self.gen_expr(&args[0])?;
                self.ins("push rax");
                self.gen_expr(&args[1])?;
                self.ins("push rax");
                self.gen_expr(&args[2])?;
                self.ins("pop rcx");
                self.ins("pop rdx");
                self.ins("mov [rdx + rcx], rax");
                Ok(())
            }
            "alloc_aligned" => {
                let (Expr::Int { value: size, span: sspan }, Expr::Int { value: align, .. }) = (&args[0], &args[1])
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
                self.buffers.push(Buffer { label: label.clone(), size, align });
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

    fn gen_binop(&mut self, op: &str, lhs: &Expr, rhs: &Expr) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        self.gen_expr(lhs)?;
        self.ins("push rax");
        self.gen_expr(rhs)?;
        self.ins("pop rcx");
        match op {
            "i64.add" => self.ins("add rcx, rax"),
            "i64.sub" => self.ins("sub rcx, rax"),
            "i64.mul" => self.ins("imul rcx, rax"),
            _ => unreachable!(),
        }
        self.ins("mov rax, rcx");
        Ok(())
    }

    fn gen_cmp(&mut self, op: &str, lhs: &Expr, rhs: &Expr) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...) -> 0/1"));
        self.gen_expr(lhs)?;
        self.ins("push rax");
        self.gen_expr(rhs)?;
        self.ins("pop rcx");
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
        Ok(())
    }
}
