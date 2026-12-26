//! Генератор ассемблера NASM (x86-64, целевая микроархитектура Sandy Bridge).
//!
//! Стратегия: выражения вычисляются регистровым аллокатором со стековой
//! дисциплиной. Промежуточные значения живут в скретч-регистрах своего класса:
//!   * целые / указатели — `rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`–`r11`;
//!   * float и векторы   — `xmm0`–`xmm15` / `ymm0`–`ymm15` (общий пул: на
//!     Sandy Bridge это одни и те же 16 физических регистров).
//! Все они caller-saved, поэтому внутри функции их не нужно сохранять;
//! стек используется только при исчерпании пула (>9 целых / >16 векторных
//! одновременно живых значений) и на границе `call`.
//! Локальные переменные — в кадре `[rbp-N]`.
//!
//! Используются только инструкции Sandy Bridge: базовый x86-64, SSE2,
//! SSE4.1 (`pmulld`), AVX 1.0 (VEX-формы, включая AVX-формы SSE-инструкций).
//! 256-битные операции применяются ИСКЛЮЧИТЕЛЬНО к float/double.
//!
//! Этап 56: модуль перенесён из `src/codegen.rs` 1:1 (backend `x86_64`).
//! Вынесенные блоки: `abi.rs` (таблицы ABI), `registers.rs` (мнемоники
//! векторных операций), `runtime.rs` (asm-хелперы рантайма). Пул регистров и
//! остальные факты цели — в `crate::target`.
//!
//! E58-07: здесь остались только эмиттеры операций/рантайма и регистровый
//! аллокатор; понижение IR — в `lower.rs`. Прежний AST-кодоген (обход
//! `Stmt`/`Expr`, AST-оптимизации `cmov`/`zero_add`/`mul_scale`/`vec_swap`/
//! `left_spine`, отложенный инкремент и текстовый пепхол) удалён.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::abi::{ARG_REGS, XMM_REGS};
use super::registers::{vec_commutative, vec_mnemonic};
pub use super::runtime::MMAP_CAP;
use super::runtime::{
    RT_ALIGN_FAIL, RT_ARGV_FAIL, RT_CHECK_BOUNDS_HEAD, RT_MMAP_TABLE, RT_PRINT_F64, RT_PRINT_HEX64,
    RT_PRINT_I64,
};
use crate::ast::{Expr, Span, Ty};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::sema;
use crate::target;
use crate::target::{INT_POOL, INT_POOL8, INT_POOL16, INT_POOL32, VEC_POOL};

pub type CodegenError = Diagnostic;

fn codegen_error(message: impl Into<String>, span: Span) -> CodegenError {
    Diagnostic::source(DiagnosticCode::Codegen, Stage::Codegen, span, message)
}

/// Диагностика кодогенерации с машинной причиной (этап 49, схема отчёта 3).
fn codegen_error_reason(
    reason: &'static str,
    message: impl Into<String>,
    span: Span,
) -> CodegenError {
    codegen_error(message, span).with_detail("reason", reason)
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

/// Атомарная операция над 8 байтами: адрес обязан быть кратен 8, иначе
/// `mov` перестаёт быть атомарным (доступ через границу кэш-линии), а
/// `lock`-операция превращается в split lock.
fn is_atomic(op: &str) -> bool {
    matches!(op, "atomic.load_i64" | "atomic.store_i64")
}

fn align_up(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// Константный ноль в аргументе broadcast: `0`, `+0.0` или `(i64.to_f32 0)`.
/// Такой broadcast на Sandy Bridge заменяется на `vxorps`/`vxorpd`/`vpxor` —
/// идиому нулевой латентности без обращения к памяти. `-0.0` сюда НЕ входит:
/// он отличается знаком бита и не должен превращаться в +0.0.
fn is_const_zero(e: &Expr) -> bool {
    match e {
        Expr::Int { value, .. } => *value == 0,
        Expr::Float { value, .. } => value.to_bits() == 0,
        Expr::Float32 { value, .. } => value.to_bits() == 0,
        Expr::Call { op, args, .. } => {
            matches!(op.as_str(), "i64.to_f32" | "i64.to_f64")
                && matches!(args.as_slice(), [Expr::Int { value: 0, .. }])
        }
        _ => false,
    }
}

pub struct Codegen {
    out: String,
    slots: BTreeMap<String, (i32, Ty)>,
    label_id: usize,
    buf_id: usize,
    ro_id: usize,
    buffers: Vec<(String, usize, usize)>,
    consts: Vec<(String, String)>,
    /// Строки в `.rodata`: метка и байты.
    strings: Vec<(String, Vec<u8>)>,
    str_ids: BTreeMap<String, String>,
    /// `--bounds-check`: вставлять проверки границ перед каждым доступом.
    bounds_check: bool,
    /// Проверки реально вставлены — значит, нужен рантайм-хелпер и таблица.
    need_bounds_check: bool,
    /// Путь файла входа для строк `site=<file>:<line>:<col>`.
    source_path: String,
    /// Сайты guard-вызовов: метка возврата, строка и колонка AST-узла.
    bc_sites: Vec<(String, u32, u32)>,
    /// Есть атомарные операции — нужен рантайм-хелпер невыровненного доступа.
    need_align_check: bool,
    /// Используется `sys.argv` — нужен рантайм-хелпер выхода за argc.
    need_argv_check: bool,
    /// Таблица динамических отображений (`sys.mmap`/`sys.munmap`) занята.
    need_mmap_tbl: bool,
    /// Нужно ли печатать число: рантайм-хелперы добавляются только тогда.
    need_print_i64: bool,
    need_print_hex64: bool,
    need_print_f64: bool,
    /// Сдвиг rsp относительно выровненного кадра — нужен для `call`.
    depth: usize,
    fns: BTreeMap<String, (Vec<Ty>, Ty)>,
    /// Занятые регистры. Стековая дисциплина: живые — индексы `0..next`.
    int_next: usize,
    vec_next: usize,
    int_ty: [Ty; 9],
    vec_ty: [Ty; VEC_POOL],
    /// Слоты/переменные, постоянно живущие в регистрах пула (IR-lowering:
    /// продвижение слотов; ключ — имя слота, как в `slots`).
    promoted: BTreeMap<String, (usize, Ty)>,
    /// Число одновременно занятых регистров пула (продвинутые слоты +
    /// временные) в точке последнего отказа `alloc_or` по исчерпанию пула.
    /// Сохраняется для совместимости старого пути.
    exhausted_live: usize,
}

/// Настройки кодогенератора (флаг CLI `--bounds-check`).
#[derive(Clone, Default, Debug)]
pub struct CodegenConfig {
    /// Проверять границы каждого обращения к памяти через `__rt_check_bounds`.
    pub bounds_check: bool,
    /// Путь файла входа в том виде, как передан в CLI (для сообщений PANIC).
    pub source_path: Option<String>,
}

/// `(i64.eq X 0)` / `(i64.ne X 0)`, где `X` — `(i64.and v K)` с `K`, влезающим
/// в imm32. `test v, K` выставляет ZF в значение `((v & K) == 0)` — в точности
/// как `and` + `cmp ..., 0`, но это две инструкции вместо четырёх (`mov`/`and`/
/// `cmp` + переход) и без промежуточного регистра. С `i64.or` такая замена
/// неверна: `(v | K) == 0` выполняется только при `v == 0` И `K == 0`, а
/// `test v, K` даёт `ZF=1` всегда, когда у `v` и `K` нет общих бит.
fn mask_vs_zero<'a>(op: &str, lhs: &'a Expr, rhs: &'a Expr) -> Option<(&'a Expr, i64)> {
    if !matches!(op, "i64.eq" | "i64.ne") {
        return None;
    }
    let x = match (lhs, rhs) {
        (x, Expr::Int { value: 0, .. }) => x,
        (Expr::Int { value: 0, .. }, x) => x,
        _ => return None,
    };
    let Expr::Call { op: mop, args, .. } = x else {
        return None;
    };
    if mop.as_str() != "i64.and" || args.len() != 2 {
        return None;
    }
    // `and`/`or` коммутативны: константа может стоять с любой стороны.
    let (v, k) = match (&args[0], &args[1]) {
        (v, Expr::Int { value, .. }) => (v, *value),
        (Expr::Int { value, .. }, v) => (v, *value),
        _ => return None,
    };
    // `test r64, imm32` — единственная доступная форма.
    if i32::try_from(k).is_err() {
        return None;
    }
    Some((v, k))
}

/// `(i64.mul X K)` с `K ∈ {3,5,9}` — операнд и масштаб для lea `[X+X*K]`.
fn mul_scale(e: &Expr) -> Option<(&Expr, i32)> {
    let Expr::Call { op, args, .. } = e else {
        return None;
    };
    if op != "i64.mul" || args.len() != 2 {
        return None;
    }
    let scale = |k: i64| -> Option<i32> {
        match k {
            3 => Some(2),
            5 => Some(4),
            9 => Some(8),
            _ => None,
        }
    };
    match (&args[0], &args[1]) {
        (x, Expr::Int { value, .. }) => Some((x, scale(*value)?)),
        (Expr::Int { value, .. }, x) => Some((x, scale(*value)?)),
        _ => None,
    }
}

/// Доказуемо неотрицательное значение (Этап 30): константа ≥ 0, `and` с
/// неотрицательной маской, беззнаковый сдвиг вправо на ≥ 1, произведение и
/// сумма неотрицательных. Только для них `div/rem` на степень двойки можно
/// заменять `shr/and` — для отрицательных знаковое деление округляет к нулю,
/// а `shr` дал бы огромное положительное.
fn provably_non_negative(e: &Expr) -> bool {
    match e {
        Expr::Int { value, .. } => *value >= 0,
        Expr::Call { op, args, .. } => match op.as_str() {
            "i64.and" => args
                .iter()
                .any(|a| matches!(a, Expr::Int { value, .. } if *value >= 0)),
            "i64.shr" => matches!(&args[1], Expr::Int { value, .. } if *value >= 1),
            "i64.mul" | "i64.add" => args.iter().all(provably_non_negative),
            _ => false,
        },
        _ => false,
    }
}

/// Понижение переносимой операции `vec.add`/`vec.mul` в архитектурную форму
/// цели Sandy Bridge по типу вектора `ty` (E59-02).
fn vec_arch_op(op: &str, ty: Ty) -> Option<&'static str> {
    use crate::vec::VecOp;
    let kind = crate::vec::vec_op(op)?;
    Some(match (kind, ty) {
        (VecOp::Add, Ty::Vec4i) => "sse.add_epi32",
        (VecOp::Add, Ty::Vec4f) => "sse.add_ps",
        (VecOp::Add, Ty::Vec8f) => "avx.add_ps",
        (VecOp::Add, Ty::Vec4d) => "avx.add_pd",
        (VecOp::Mul, Ty::Vec4i) => "sse.mul_epi32",
        (VecOp::Mul, Ty::Vec4f) => "sse.mul_ps",
        (VecOp::Mul, Ty::Vec8f) => "avx.mul_ps",
        (VecOp::Mul, Ty::Vec4d) => "avx.mul_pd",
        _ => return None,
    })
}

/// Прямое условие для `cmp` + переход «если истина».
fn direct_cc(op: &str) -> Option<&'static str> {
    Some(match op {
        "i64.eq" => "je",
        "i64.ne" => "jne",
        "i64.lt" => "jl",
        "i64.le" => "jle",
        "i64.gt" => "jg",
        "i64.ge" => "jge",
        _ => return None,
    })
}

/// Инвертированное условие для `cmp` + переход «если ложь».
fn invert_cc(op: &str) -> Option<&'static str> {
    Some(match op {
        "i64.eq" => "jne",
        "i64.ne" => "je",
        "i64.lt" => "jge",
        "i64.le" => "jg",
        "i64.gt" => "jle",
        "i64.ge" => "jl",
        _ => return None,
    })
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

    /// Заголовок `.asm`: тот же, что у AST-пути, но признак `_start` задан
    /// явно — IR-lowering (этап 58, E58-02) работает без `Program`.
    fn emit_header_for(&mut self, has_start: bool) {
        let target = target::active();
        self.out
            .push_str("; Сгенерировано компилятором SandyLang\n");
        self.out.push_str(target.asm_target_comment);
        self.out.push('\n');
        let _ = writeln!(
            self.out,
            "; Синтаксис: {}, {}\n",
            target.asm_syntax, target.abi
        );
        self.out.push_str("default rel\n");
        if has_start {
            self.out.push_str("global _start\n");
        }
        self.out.push_str("\nsection .text\n");
    }

    /// Рантайм-хелперы добавляются только если ими пользуются.
    fn emit_runtime(&mut self) {
        if self.need_print_i64 {
            self.out.push_str(RT_PRINT_I64);
        }
        if self.need_print_hex64 {
            self.out.push_str(RT_PRINT_HEX64);
        }
        if self.need_print_f64 {
            self.out.push_str(RT_PRINT_F64);
        }
        if self.need_bounds_check {
            self.out.push_str(RT_CHECK_BOUNDS_HEAD);
        }
        if self.need_mmap_tbl {
            self.out.push_str(RT_MMAP_TABLE);
        }
        if self.need_align_check {
            self.out.push_str(RT_ALIGN_FAIL);
        }
        if self.need_argv_check {
            self.out.push_str(RT_ARGV_FAIL);
        }
    }

    fn emit_data(&mut self) {
        let consts = std::mem::take(&mut self.consts);
        let strings = std::mem::take(&mut self.strings);
        let bufs = std::mem::take(&mut self.buffers);
        if !consts.is_empty() || !strings.is_empty() {
            self.out.push_str("\nsection .rodata\n");
            for (label, directive) in consts {
                let _ = writeln!(self.out, "alignb 8\n{label}: {directive}");
            }
            for (label, bytes) in &strings {
                let _ = writeln!(self.out, "{label}:");
                if bytes.is_empty() {
                    let _ = writeln!(self.out, "    db 0");
                } else {
                    for chunk in bytes.chunks(16) {
                        let list: Vec<String> =
                            chunk.iter().map(|b| format!("0x{b:02x}")).collect();
                        let _ = writeln!(self.out, "    db {}", list.join(", "));
                    }
                    // C-строка: `sys.open`/libc-подобные вызовы ждут \0,
                    // а длина литерала для `print.str`/`sys.write` известна
                    // компилятору и от этого байта не зависит.
                    let _ = writeln!(self.out, "    db 0");
                }
            }
        }
        // Сообщения PANIC попадают в `.rodata` только если их рантайм реально
        // вставлен — иначе в бинарнике остаются мёртвые строки.
        let mut msgs: Vec<(&str, &[u8])> = Vec::new();
        if self.need_bounds_check {
            // Таблица дескрипторов «адрес, размер» в .data: адреса буферов и
            // строк известны линкеру, два слота argv заполняет
            // __rt_argv_register в `_start`, а отображения mmap живут в
            // отдельной динамической таблице.
            let _ = writeln!(self.out, "\nsection .data");
            let n_total = bufs.len() + strings.len() + 2;
            let _ = writeln!(self.out, "__rt_nbufs equ {n_total}");
            let _ = writeln!(self.out, "__rt_mmap_cap equ {MMAP_CAP}");
            self.out.push_str("alignb 16\n__rt_bufs:\n");
            for (label, size, _) in &bufs {
                let _ = writeln!(self.out, "    dq {label}\n    dq {size}");
            }
            for (label, bytes) in &strings {
                // +1 — завершающий \0 в .rodata: сканирование литерала как
                // C-строки (strlen-цикл, пути для sys.open) обязано быть
                // законным, иначе под --bounds-check такие программы падают
                // ложным PANIC на последнем байте.
                let _ = writeln!(self.out, "    dq {label}\n    dq {}", bytes.len() + 1);
            }
            self.out.push_str(
                "__rt_argv_slot:\n    dq 0\n    dq 0\n__rt_argv_str_slot:\n    dq 0\n    dq 0\n",
            );
            msgs.push((
                "__rt_oob_msg",
                b"[sandyc] PANIC: memory out-of-bounds access",
            ));
            msgs.push(("__rt_oob_addr_pre", b" addr=0x"));
            msgs.push(("__rt_oob_size_pre", b" size=0x"));
            msgs.push(("__rt_oob_tid_pre", b" tid=0x"));
            msgs.push(("__rt_oob_site_pre", b" site="));
            msgs.push(("__rt_oob_site_unk", b"?"));
            msgs.push(("__rt_oob_colon", b":"));
            msgs.push(("__rt_oob_nl", b"\n"));
        }
        if self.need_align_check {
            msgs.push((
                "__rt_align_msg",
                b"[sandyc] PANIC: unaligned atomic access (8-byte alignment required)\n",
            ));
        }
        if self.need_argv_check {
            msgs.push((
                "__rt_argv_msg",
                b"[sandyc] PANIC: argv index out of range\n",
            ));
        }
        if self.need_mmap_tbl {
            msgs.push((
                "__rt_mmap_full_msg",
                b"[sandyc] PANIC: too many memory mappings (limit 64, munmap unused)\n",
            ));
        }
        if !msgs.is_empty() {
            self.out.push_str("\nsection .rodata\n");
            for (label, bytes) in msgs {
                let _ = writeln!(self.out, "{label}_len equ {}", bytes.len());
                let _ = writeln!(self.out, "{label}:");
                for chunk in bytes.chunks(16) {
                    let list: Vec<String> = chunk.iter().map(|b| format!("0x{b:02x}")).collect();
                    let _ = writeln!(self.out, "    db {}", list.join(", "));
                }
            }
        }
        if self.need_bounds_check {
            let sites = std::mem::take(&mut self.bc_sites);
            self.out.push_str("\nsection .rodata\n");
            let _ = writeln!(self.out, "__rt_bc_file_len equ {}", self.source_path.len());
            self.out.push_str("__rt_bc_file:\n");
            if self.source_path.is_empty() {
                self.out.push_str("    db 0\n");
            } else {
                for chunk in self.source_path.as_bytes().chunks(16) {
                    let list: Vec<String> = chunk.iter().map(|b| format!("0x{b:02x}")).collect();
                    let _ = writeln!(self.out, "    db {}", list.join(", "));
                }
            }
            self.out.push_str("alignb 8\n__rt_bc_sites:\n");
            for (label, line, col) in &sites {
                let _ = writeln!(self.out, "    dd {label}");
                let _ = writeln!(self.out, "    dw {}", (*line).min(u16::MAX as u32));
                let _ = writeln!(self.out, "    dw {}", (*col).min(u16::MAX as u32));
            }
            let _ = writeln!(self.out, "__rt_nbc_sites equ {}", sites.len());
        }
        self.out.push_str("\nsection .bss\n");
        self.out.push_str("alignb 8\n__rt_initial_rsp: resq 1");
        if self.need_bounds_check {
            let _ = writeln!(self.out, "\n__rt_nmmap: resq 1");
            let _ = writeln!(self.out, "__rt_mmap_lock: resq 1");
            let _ = writeln!(self.out, "__rt_mmap_seq: resq 1");
            let _ = writeln!(self.out, "__rt_mmap_next_id: resq 1");
            let _ = writeln!(self.out, "alignb 16\n__rt_mmap_tbl: resq {}", MMAP_CAP * 2);
            let _ = writeln!(self.out, "__rt_mmap_ids: resq {}", MMAP_CAP);
        }
        if !bufs.is_empty() {
            self.out.push('\n');
            for (label, size, align) in bufs {
                let _ = writeln!(self.out, "alignb {align}\n{label}: resb {size}");
            }
        } else {
            self.out.push('\n');
        }
    }

    /// Метка строки в `.rodata`; одинаковые литералы переиспользуют метку.
    fn intern_str(&mut self, s: &str) -> String {
        if let Some(label) = self.str_ids.get(s) {
            return label.clone();
        }
        let label = format!("str_{}", self.str_ids.len());
        self.str_ids.insert(s.to_string(), label.clone());
        self.strings.push((label.clone(), s.as_bytes().to_vec()));
        label
    }

    fn f64_const(&mut self, v: f64) -> String {
        self.ro_id += 1;
        let label = format!("f64c_{}", self.ro_id);
        self.consts
            .push((label.clone(), format!("dq 0x{:016x}", v.to_bits())));
        label
    }

    fn f32_const(&mut self, v: f32) -> String {
        self.ro_id += 1;
        let label = format!("f32c_{}", self.ro_id);
        self.consts
            .push((label.clone(), format!("dd 0x{:08x}", v.to_bits())));
        label
    }

    fn ty_of(&self, e: &Expr) -> Ty {
        match e {
            Expr::Int { .. } => Ty::I64,
            Expr::Float { .. } => Ty::F64,
            Expr::Float32 { .. } => Ty::F32,
            Expr::Str { .. } => Ty::Ptr,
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

    // ---------- регистровый аллокатор ----------

    fn rn(&self, ty: Ty, idx: usize) -> String {
        match cls_of(ty) {
            Cls::Int => INT_POOL[idx].to_string(),
            Cls::Float => format!("xmm{idx}"),
            Cls::Vec => {
                if ty.is_256bit() {
                    format!("ymm{idx}")
                } else {
                    format!("xmm{idx}")
                }
            }
        }
    }

    fn alloc(&mut self, ty: Ty) -> Option<usize> {
        let r = match cls_of(ty) {
            Cls::Int => {
                if self.int_next >= INT_POOL.len() {
                    None
                } else {
                    let i = self.int_next;
                    self.int_next += 1;
                    self.int_ty[i] = ty;
                    Some(i)
                }
            }
            _ => {
                if self.vec_next >= VEC_POOL {
                    None
                } else {
                    let i = self.vec_next;
                    self.vec_next += 1;
                    self.vec_ty[i] = ty;
                    Some(i)
                }
            }
        };
        r
    }

    fn alloc_or(&mut self, ty: Ty, span: Span) -> Result<usize, CodegenError> {
        match self.alloc(ty) {
            Some(idx) => Ok(idx),
            None => {
                self.exhausted_live = self.int_next + self.vec_next;
                Err(codegen_error_reason(
                    "unsupported_operation",
                    "выражение слишком сложное: исчерпан пул регистров",
                    span,
                ))
            }
        }
    }

    fn free(&mut self, ty: Ty, idx: usize) {
        match cls_of(ty) {
            Cls::Int => {
                debug_assert_eq!(idx + 1, self.int_next, "несоблюдён стековый порядок");
                self.int_next = idx;
            }
            _ => {
                debug_assert_eq!(idx + 1, self.vec_next, "несоблюдён стековый порядок");
                self.vec_next = idx;
            }
        }
    }

    // ---------- стек только для переполнения пула и границ `call` ----------

    fn spill_reg(&mut self, ty: Ty, idx: usize) {
        let r = self.rn(ty, idx);
        self.spill_named(ty, &r);
    }

    fn spill_named(&mut self, ty: Ty, r: &str) {
        match cls_of(ty) {
            Cls::Int => {
                self.ins(&format!("push {r}"));
                self.depth += 8;
            }
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins("sub rsp, 16");
                self.ins(&format!("{m} [rsp], {r}"));
                self.depth += 16;
            }
            Cls::Vec => {
                let (sz, m) = if ty.is_256bit() {
                    (32, "vmovups")
                } else if ty == Ty::Vec4i {
                    (16, "vmovdqu")
                } else {
                    (16, "vmovups")
                };
                self.ins(&format!("sub rsp, {sz}"));
                self.ins(&format!("{m} [rsp], {r}"));
                self.depth += sz;
            }
        }
    }

    fn restore_named(&mut self, ty: Ty, r: &str) {
        match cls_of(ty) {
            Cls::Int => {
                self.ins(&format!("pop {r}"));
                self.depth -= 8;
            }
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} {r}, [rsp]"));
                self.ins("add rsp, 16");
                self.depth -= 16;
            }
            Cls::Vec => {
                let (sz, m) = if ty.is_256bit() {
                    (32, "vmovups")
                } else if ty == Ty::Vec4i {
                    (16, "vmovdqu")
                } else {
                    (16, "vmovups")
                };
                self.ins(&format!("{m} {r}, [rsp]"));
                self.ins(&format!("add rsp, {sz}"));
                self.depth -= sz;
            }
        }
    }

    fn drop_spill(&mut self, ty: Ty) {
        let sz = match cls_of(ty) {
            Cls::Int => 8,
            Cls::Float => 16,
            Cls::Vec => {
                if ty.is_256bit() {
                    32
                } else {
                    16
                }
            }
        };
        self.ins(&format!("add rsp, {sz}"));
        self.depth -= sz;
    }

    // ---------- доступ к слотам кадра ----------

    /// Операнд значения переменной из кадра (для непродвинутых слотов).
    fn slot_or_pin(&self, name: &str) -> String {
        let (off, _) = self.slots[name];
        if cls_of(self.slots[name].1) == Cls::Int {
            format!("qword [rbp{off}]")
        } else {
            format!("[rbp{off}]")
        }
    }

    fn load_slot(&mut self, off: i32, ty: Ty, idx: usize) {
        let r = self.rn(ty, idx);
        match cls_of(ty) {
            Cls::Int => self.ins(&format!("mov {r}, [rbp{off}]")),
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} {r}, [rbp{off}]"));
            }
            Cls::Vec => {
                let m = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.ins(&format!("{m} {r}, [rbp{off}]"));
            }
        }
    }

    fn store_slot(&mut self, off: i32, ty: Ty, idx: usize) {
        let r = self.rn(ty, idx);
        match cls_of(ty) {
            Cls::Int => self.ins(&format!("mov [rbp{off}], {r}")),
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} [rbp{off}], {r}"));
            }
            Cls::Vec => {
                let m = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.ins(&format!("{m} [rbp{off}], {r}"));
            }
        }
    }

    // ---------- функции ----------

    /// Целочисленный операнд в регистре: промотированная переменная отдаётся
    /// как есть, остальное вычисляется во временный регистр пула (его
    /// возвращаем вторым элементом — вызывающий обязан освободить).
    fn int_operand(
        &mut self,
        e: &Expr,
        span: Span,
    ) -> Result<(String, Option<usize>), CodegenError> {
        if let Expr::Ident { name, .. } = e {
            if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                if cls_of(pty) == Cls::Int {
                    return Ok((self.rn(pty, pidx), None));
                }
            }
        }
        let d = self.alloc_or(Ty::I64, span)?;
        self.eval(e, d, Ty::I64)?;
        Ok((self.rn(Ty::I64, d), Some(d)))
    }

    /// Ветвление по условию. `when_true` выбирает, на какое значение условия
    /// прыгать (для вращённого цикла нужен переход «если истина»).
    fn gen_cond(&mut self, cond: &Expr, lbl: &str, when_true: bool) -> Result<(), CodegenError> {
        self.comment("(условие)");
        if let Expr::Call { op, args, .. } = cond {
            let cc = if when_true {
                direct_cc(op)
            } else {
                invert_cc(op)
            };
            if let (Some(jcc), 2) = (cc, args.len()) {
                // `(i64.eq (i64.and v K) 0)` -> `test v, K`: флаги те же,
                // инструкций вдвое меньше (mov/and/cmp/jcc -> test/jcc).
                if let Some((v, k)) = mask_vs_zero(op, &args[0], &args[1]) {
                    let (rd, tmp) = self.int_operand(v, cond.span())?;
                    self.ins(&format!("test {rd}, {k}"));
                    self.ins(&format!("{jcc} {lbl}"));
                    if let Some(d) = tmp {
                        self.free(Ty::I64, d);
                    }
                    return Ok(());
                }
                // Левый операнд — сразу регистр, если он уже там (промоция).
                let (rd, tmp) = self.int_operand(&args[0], cond.span())?;
                match &args[1] {
                    // `cmp r64, imm64` не кодируется: NASM молча обрезает
                    // константу до imm32, поэтому всё, что не влезает в
                    // sign-extended imm32, сперва грузим в регистр.
                    Expr::Int { value, span } => {
                        if i32::try_from(*value).is_ok() {
                            self.ins(&format!("cmp {rd}, {value}"));
                        } else {
                            let t = self.alloc_or(Ty::I64, *span)?;
                            let rt = self.rn(Ty::I64, t);
                            self.ins(&format!("mov {rt}, {value}"));
                            self.ins(&format!("cmp {rd}, {rt}"));
                            self.free(Ty::I64, t);
                        }
                    }
                    Expr::Ident { name, .. } => {
                        if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                            let rp = self.rn(pty, pidx);
                            self.ins(&format!("cmp {rd}, {rp}"));
                        } else {
                            let src = self.slot_or_pin(name);
                            self.ins(&format!("cmp {rd}, {src}"));
                        }
                    }
                    other => {
                        let t = self.alloc_or(Ty::I64, other.span())?;
                        self.eval(other, t, Ty::I64)?;
                        let rt = self.rn(Ty::I64, t);
                        self.ins(&format!("cmp {rd}, {rt}"));
                        self.free(Ty::I64, t);
                    }
                }
                self.ins(&format!("{jcc} {lbl}"));
                if let Some(d) = tmp {
                    self.free(Ty::I64, d);
                }
                return Ok(());
            }
        }
        let d = self.alloc_or(Ty::I64, cond.span())?;
        self.eval(cond, d, Ty::I64)?;
        let rd = self.rn(Ty::I64, d);
        self.ins(&format!("test {rd}, {rd}"));
        self.ins(&format!("{} {lbl}", if when_true { "jnz" } else { "jz" }));
        self.free(Ty::I64, d);
        Ok(())
    }

    // ---------- выражения ----------

    /// Вычислить `e` в уже занятый регистр `dst` (индекс из пула).
    fn eval(&mut self, e: &Expr, dst: usize, ty: Ty) -> Result<(), CodegenError> {
        match e {
            Expr::Int { value, .. } => {
                let r = self.rn(ty, dst);
                self.ins(&format!("mov {r}, {value}"));
            }
            Expr::Float { value, .. } => {
                let label = self.f64_const(*value);
                self.comment(&format!("f64 {value}"));
                let r = self.rn(Ty::F64, dst);
                self.ins(&format!("vmovsd {r}, [rel {label}]"));
            }
            Expr::Float32 { value, .. } => {
                let label = self.f32_const(*value);
                self.comment(&format!("f32 {value}"));
                let r = self.rn(Ty::F32, dst);
                self.ins(&format!("vmovss {r}, [rel {label}]"));
            }
            Expr::Ident { name, span } => {
                if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                    if pidx != dst {
                        let (src, d) = (self.rn(pty, pidx), self.rn(pty, dst));
                        match cls_of(pty) {
                            Cls::Int => self.ins(&format!("mov {d}, {src}")),
                            _ => self.ins(&format!("vmovaps {d}, {src}")),
                        }
                    }
                    return Ok(());
                }
                match self.slots.get(name).copied() {
                    Some((off, sty)) => self.load_slot(off, sty, dst),
                    None => {
                        return Err(codegen_error_reason(
                            "no_slot",
                            format!("нет слота для `{name}`"),
                            *span,
                        )
                        .with_detail("name", name.as_str()));
                    }
                }
            }
            Expr::Str { value, .. } => {
                let label = self.intern_str(value);
                let r = self.rn(Ty::Ptr, dst);
                self.ins(&format!("lea {r}, [rel {label}]"));
            }
            Expr::Call { op, args, span } => return self.eval_op(op, args, *span, dst, ty),
        }
        Ok(())
    }

    fn eval_op(
        &mut self,
        op: &str,
        args: &[Expr],
        span: Span,
        dst: usize,
        ty: Ty,
    ) -> Result<(), CodegenError> {
        match op {
            "call" => self.gen_user_call(args, span, dst, ty),

            "i64.add" | "i64.sub" | "i64.mul" | "i64.eq" | "i64.ne" | "i64.lt" | "i64.le"
            | "i64.gt" | "i64.ge" | "i64.and" | "i64.or" | "i64.xor" => {
                self.int_bin(op, &args[0], &args[1], dst)
            }
            "i64.shl" | "i64.shr" | "i64.sar" => self.int_shift(op, &args[0], &args[1], dst, span),
            "sys.clock_gettime" => self.sys_clock_gettime(args, dst, span),
            "time.now_ns" => self.time_now_ns(dst),

            "f64.add" | "f64.sub" | "f64.mul" | "f64.div" => {
                self.fp_bin(op, Ty::F64, &args[0], &args[1], dst)
            }
            "f32.add" | "f32.sub" | "f32.mul" | "f32.div" => {
                self.fp_bin(op, Ty::F32, &args[0], &args[1], dst)
            }
            "f64.eq" | "f64.ne" | "f64.lt" | "f64.le" | "f64.gt" | "f64.ge" => {
                self.fp_cmp(op, Ty::F64, &args[0], &args[1], dst, span)
            }
            "f32.eq" | "f32.ne" | "f32.lt" | "f32.le" | "f32.gt" | "f32.ge" => {
                self.fp_cmp(op, Ty::F32, &args[0], &args[1], dst, span)
            }

            "i64.to_f64" => {
                self.comment("(i64.to_f64)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (ri, rd) = (self.rn(Ty::I64, t), self.rn(Ty::F64, dst));
                self.ins(&format!("vcvtsi2sd {rd}, {rd}, {ri}"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "i64.to_f32" => {
                self.comment("(i64.to_f32)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (ri, rd) = (self.rn(Ty::I64, t), self.rn(Ty::F32, dst));
                self.ins(&format!("vcvtsi2ss {rd}, {rd}, {ri}"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "f64.to_i64" => {
                self.comment("(f64.to_i64)");
                let t = self.alloc_or(Ty::F64, span)?;
                self.eval(&args[0], t, Ty::F64)?;
                let (rs, rd) = (self.rn(Ty::F64, t), self.rn(Ty::I64, dst));
                self.ins(&format!("vcvttsd2si {rd}, {rs}"));
                self.free(Ty::F64, t);
                Ok(())
            }
            "f32.to_i64" => {
                self.comment("(f32.to_i64)");
                let t = self.alloc_or(Ty::F32, span)?;
                self.eval(&args[0], t, Ty::F32)?;
                let (rs, rd) = (self.rn(Ty::F32, t), self.rn(Ty::I64, dst));
                self.ins(&format!("vcvttss2si {rd}, {rs}"));
                self.free(Ty::F32, t);
                Ok(())
            }
            "f32.to_f64" => {
                self.comment("(f32.to_f64)");
                let rd = self.rn(Ty::F64, dst);
                // `(f32.to_f64 (sse.extract_f32_0 v))`: младший f32 уже лежит
                // в xmm-регистре v, отдельная копия не нужна — конвертируем
                // прямо из него (как делает gcc).
                if let Expr::Call {
                    op: inner_op,
                    args: inner_args,
                    ..
                } = &args[0]
                {
                    if inner_op == "sse.extract_f32_0" && inner_args.len() == 1 {
                        if let Expr::Ident { name, .. } = &inner_args[0] {
                            if let Some(idx) = self.reg_of_var(name, Ty::Vec4f) {
                                let rs = self.rn(Ty::Vec4f, idx);
                                self.ins(&format!("vcvtss2sd {rd}, {rd}, {rs}"));
                                return Ok(());
                            }
                        }
                    }
                }
                let t = self.alloc_or(Ty::F32, span)?;
                self.eval(&args[0], t, Ty::F32)?;
                let rs = self.rn(Ty::F32, t);
                self.ins(&format!("vcvtss2sd {rd}, {rd}, {rs}"));
                self.free(Ty::F32, t);
                Ok(())
            }

            "load.i64" | "load.f64" | "load.f32" | "load.u8" | "load.u16" | "load.u32"
            | "load.ptr" => self.gen_load(op, &args[0], &args[1], dst, ty, span),
            "store.i64" | "store.f64" | "store.f32" | "store.u8" | "store.u16" | "store.u32"
            | "store.ptr" => self.gen_store(op, &args[0], &args[1], &args[2], span),

            "i64.div" | "i64.rem" => self.int_div(op, &args[0], &args[1], dst, span),

            // ---- ввод-вывод и строки ----
            "sys.write" => self.sys_write(&args[0], &args[1], &args[2], dst, span),
            "sys.read" => self.sys_n(0, args, dst, span),
            "sys.close" => self.sys_n(3, args, dst, span),
            "sys.socket" => self.sys_n(41, args, dst, span),
            "sys.setsockopt" => self.sys_n(54, args, dst, span),
            "sys.bind" => self.sys_n(49, args, dst, span),
            "sys.connect" => self.sys_n(42, args, dst, span),
            "sys.listen" => self.sys_n(50, args, dst, span),
            "sys.accept" => self.sys_n(43, args, dst, span),
            "sys.sig_ignore" => self.sys_sig_ignore(&args[0], dst, span),
            "sys.argc" => self.sys_argc(dst),
            "sys.argv" => self.sys_argv(&args[0], dst, span),
            "sys.open" => self.sys_n(2, args, dst, span),
            "sys.getuid" => self.sys_n(102, args, dst, span),
            "sys.getdents64" => self.sys_n(217, args, dst, span),
            "sys.fstat" => self.sys_n(5, args, dst, span),
            "sys.mmap" => self.sys_mmap(args, dst, span),
            "sys.munmap" => self.sys_munmap(args, dst, span),
            "i64.ctz" => {
                self.comment("(i64.ctz ...)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (rs, rd) = (INT_POOL[t].to_string(), self.rn(Ty::I64, dst));
                if rs != rd {
                    self.ins(&format!("bsf {rd}, {rs}"));
                } else {
                    self.ins(&format!("bsf {rd}, {rs}"));
                }
                self.free(Ty::I64, t);
                Ok(())
            }
            "sse.broadcast_u8" => {
                self.comment("(sse.broadcast_u8 ...)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vmovd {rd}, {}", INT_POOL32[t]));
                self.ins(&format!("vpunpcklbw {rd}, {rd}, {rd}"));
                self.ins(&format!("vpunpcklwd {rd}, {rd}, {rd}"));
                self.ins(&format!("vpshufd {rd}, {rd}, 0"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "sse.cmpeq_epi8" => {
                self.comment("(sse.cmpeq_epi8 ...)");
                let a = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[0], a, Ty::Vec4i)?;
                let b = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[1], b, Ty::Vec4i)?;
                let (ra, rb) = (self.rn(Ty::Vec4i, a), self.rn(Ty::Vec4i, b));
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vpcmpeqb {rd}, {ra}, {rb}"));
                self.free(Ty::Vec4i, b);
                self.free(Ty::Vec4i, a);
                Ok(())
            }
            "sse.and_epi32" => {
                self.comment("(sse.and_epi32 ...)");
                let a = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[0], a, Ty::Vec4i)?;
                let b = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[1], b, Ty::Vec4i)?;
                let (ra, rb) = (self.rn(Ty::Vec4i, a), self.rn(Ty::Vec4i, b));
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vpand {rd}, {ra}, {rb}"));
                self.free(Ty::Vec4i, b);
                self.free(Ty::Vec4i, a);
                Ok(())
            }
            "sse.movemask_epi8" => {
                self.comment("(sse.movemask_epi8 ...)");
                let a = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[0], a, Ty::Vec4i)?;
                let rd = self.rn(Ty::I64, dst);
                let rd32 = self.reg_n(&rd, &INT_POOL32);
                self.ins(&format!("vpmovmskb {rd32}, {}", self.rn(Ty::Vec4i, a)));
                self.free(Ty::Vec4i, a);
                Ok(())
            }
            "str.ptr" => {
                let Expr::Str { value, .. } = &args[0] else {
                    return Err(codegen_error_reason(
                        "string_literal_required",
                        "`str.ptr` требует строковый литерал",
                        span,
                    )
                    .with_detail("operation", "str.ptr"));
                };
                let label = self.intern_str(value);
                let rd = self.rn(Ty::Ptr, dst);
                self.comment("(str.ptr)");
                self.ins(&format!("lea {rd}, [rel {label}]"));
                Ok(())
            }
            "str.len" => {
                let Expr::Str { value, .. } = &args[0] else {
                    return Err(codegen_error_reason(
                        "string_literal_required",
                        "`str.len` требует строковый литерал",
                        span,
                    )
                    .with_detail("operation", "str.len"));
                };
                let rd = self.rn(Ty::I64, dst);
                self.comment("(str.len)");
                self.ins(&format!("mov {rd}, {}", value.len()));
                Ok(())
            }
            "print.str" => self.print_str(&args[0], dst),
            "print.f64" => self.print_f64(&args[0], dst, span),
            "print.i64" | "print.hex64" => {
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let label = if op == "print.i64" {
                    self.need_print_i64 = true;
                    "__rt_print_i64"
                } else {
                    self.need_print_hex64 = true;
                    "__rt_print_hex64"
                };
                self.call_rt(label, &[(t, Ty::I64)], Ty::Void, dst)?;
                self.free(Ty::I64, t);
                Ok(())
            }

            "avx.reduce_add_pd" => self.reduce_vec(&args[0], dst, Ty::Vec4d, "pd"),
            "avx.reduce_add_ps" => self.reduce_vec(&args[0], dst, Ty::Vec8f, "ps"),

            // ---- адресная арифметика, атомики, futex, потоки ----
            "ptr.add" => {
                self.eval(&args[0], dst, Ty::Ptr)?;
                let rd = self.rn(Ty::Ptr, dst);
                self.comment("(ptr.add)");
                if let Expr::Int { value, .. } = &args[1] {
                    if i32::try_from(*value).is_ok() {
                        self.ins(&format!("add {rd}, {value}"));
                        return Ok(());
                    }
                }
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[1], t, Ty::I64)?;
                let rt = self.rn(Ty::I64, t);
                self.ins(&format!("add {rd}, {rt}"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "atomic.load_i64" => {
                self.gen_load("atomic.load_i64", &args[0], &args[1], dst, Ty::I64, span)
            }
            "atomic.store_i64" => {
                self.gen_store("atomic.store_i64", &args[0], &args[1], &args[2], span)
            }
            "atomic.add_i64" => self.atomic_add(&args[0], &args[1], &args[2], dst, span),
            "cpu.pause" => {
                self.comment("(cpu.pause)");
                self.ins("pause");
                Ok(())
            }
            "sys.futex_wait" | "sys.futex_wake" => self.futex(op, &args[0], &args[1], dst, span),
            "thread.spawn" => self.gen_spawn(args, span, dst),

            "avx.load_ps" | "avx.load_pd" | "sse.load_ps" | "sse.load_epi32" | "vec.load" => {
                self.gen_vec_load(op, &args[0], &args[1], dst, ty, span)
            }
            "avx.store_ps" | "avx.store_pd" | "sse.store_ps" | "sse.store_epi32" | "vec.store" => {
                self.gen_vec_store(op, &args[0], &args[1], &args[2], span)
            }
            // Переносимые операции слоя 1 (E59-02): понижение по типу T в
            // архитектурную форму текущей цели (на Sandy Bridge — sse/avx).
            "vec.add" | "vec.mul" => {
                let result_ty = sema::builtin_sig(op).map(|s| s.ret).unwrap_or(ty);
                let Some(arch) = vec_arch_op(op, ty) else {
                    return Err(codegen_error_reason(
                        "unknown_vector_op",
                        format!("операция `{op}`: недопустимый тип вектора `{ty}`"),
                        span,
                    )
                    .with_detail("operation", op));
                };
                let vty = if crate::vec::is_vec_ty(ty) {
                    ty
                } else {
                    result_ty
                };
                self.vec_bin(arch, vty, &args[0], &args[1], dst)
            }
            "vec.splat" => self.gen_vec_splat(&args[0], dst, ty, span),

            "avx.add_ps" | "avx.sub_ps" | "avx.mul_ps" | "avx.div_ps" | "avx.max_ps"
            | "avx.cmp_lt_ps" | "avx.and_ps" | "avx.or_ps" | "avx.xor_ps" | "avx.cmp_lt_pd"
            | "avx.cmp_gt_pd" | "avx.and_pd" | "avx.or_pd" | "avx.xor_pd" | "avx.max_pd"
            | "avx.min_pd" | "avx.cmp_eq_ps" | "avx.cmp_ne_ps" | "avx.cmp_le_ps"
            | "avx.cmp_ge_ps" | "avx.cmp_eq_pd" | "avx.cmp_ne_pd" | "avx.cmp_le_pd"
            | "avx.cmp_ge_pd" | "avx.cmp_gt_ps" | "avx.min_ps" | "avx.add_pd" | "avx.sub_pd"
            | "avx.mul_pd" | "avx.div_pd" | "avx.hadd_ps" | "avx.hadd_pd" | "sse.add_ps"
            | "sse.sub_ps" | "sse.mul_ps" | "sse.div_ps" | "sse.hadd_ps" | "sse.add_epi32"
            | "sse.sub_epi32" | "sse.mul_epi32" | "sse.xor_si128" => {
                let vty = sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void);
                self.vec_bin(op, vty, &args[0], &args[1], dst)
            }

            // ---- AES-NI и CRC32C (Sandy Bridge) ----
            "aes.enc" | "aes.enc_last" | "aes.dec" | "aes.dec_last" => {
                self.aes_round(op, &args[0], &args[1], dst)
            }
            "aes.imc" => self.aes_imc(&args[0], dst),
            "sse4.crc32_u64" => self.crc32_u64(&args[0], &args[1], span, dst),

            // Старшая половина ymm -> xmm: vextractf128 (AVX 1.0).
            "avx.extract_f128_hi" => {
                self.comment("(avx.extract_f128_hi)");
                // Переменная уже в регистре — извлекаем напрямую, без
                // 256-битной копии `vmovaps ymm_tmp, ymm_src` перед
                // vextractf128 (она шла через один порт и не устранялась).
                if let Expr::Ident { name, .. } = &args[0] {
                    if let Some(idx) = self.reg_of_var(name, Ty::Vec8f) {
                        let rs = self.rn(Ty::Vec8f, idx);
                        let rd = self.rn(ty, dst);
                        self.ins(&format!("vextractf128 {rd}, {rs}, 1"));
                        return Ok(());
                    }
                }
                let s = self.alloc_or(Ty::Vec8f, span)?;
                self.eval(&args[0], s, Ty::Vec8f)?;
                let (rs, rd) = (format!("ymm{s}"), self.rn(ty, dst));
                self.ins(&format!("vextractf128 {rd}, {rs}, 1"));
                self.free(Ty::Vec8f, s);
                Ok(())
            }
            // Младшая половина ymm — тот же физический регистр: копия нужна,
            // только если регистр результата другой, и достаточно 128-битной
            // (256-битный vmovaps на Sandy Bridge дорог и не устраняется).
            "avx.cast_f128_lo" => {
                self.comment("(avx.cast_f128_lo)");
                if let Expr::Ident { name, .. } = &args[0] {
                    if let Some(idx) = self.reg_of_var(name, Ty::Vec8f) {
                        let rs = self.rn(Ty::Vec4f, idx);
                        let rd = self.rn(ty, dst);
                        if rd != rs {
                            self.ins(&format!("vmovaps {rd}, {rs}"));
                        }
                        return Ok(());
                    }
                }
                self.eval(&args[0], dst, Ty::Vec8f)?;
                Ok(())
            }
            // Нулевой f32 у vec4f — младшие 32 бита того же xmm.
            "sse.extract_f32_0" => {
                // Нулевой f32 — младшие 32 бита того же xmm.
                self.comment("(sse.extract_f32_0)");
                self.eval(&args[0], dst, Ty::Vec4f)?;
                Ok(())
            }

            // Поэлементный sqrt/rsqrt и блендинг по маске (AVX 1.0).
            // f64 -> f32 (vcvtsd2ss): константы сцены удобнее задавать литералами.
            "f64.to_f32" => {
                self.comment("(f64.to_f32)");
                let t = self.alloc_or(Ty::F64, span)?;
                self.eval(&args[0], t, Ty::F64)?;
                let (rs, rd) = (self.rn(Ty::F64, t), self.rn(ty, dst));
                self.ins(&format!("vcvtsd2ss {rd}, {rd}, {rs}"));
                self.free(Ty::F64, t);
                Ok(())
            }
            // `avx.sqrt_ps`/`avx.rsqrt_ps` — 8 × f32, `avx.sqrt_pd` — 4 × f64.
            // У rsqrtpd (оценка 1/sqrt) в AVX 1.0 нет аналога для double:
            // точный корень даёт только vsqrtpd.
            "avx.sqrt_ps" | "avx.rsqrt_ps" | "avx.sqrt_pd" => {
                self.comment(&format!("({op})"));
                let (mnem, vty) = match op {
                    "avx.sqrt_ps" => ("vsqrtps", Ty::Vec8f),
                    "avx.rsqrt_ps" => ("vrsqrtps", Ty::Vec8f),
                    _ => ("vsqrtpd", Ty::Vec4d),
                };
                let t = self.alloc_or(vty, span)?;
                self.eval(&args[0], t, vty)?;
                let (rs, rd) = (self.rn(vty, t), self.rn(ty, dst));
                self.ins(&format!("{mnem} {rd}, {rs}"));
                self.free(vty, t);
                Ok(())
            }
            // vblendvps/pd dst, a, b, mask: slot из b, если старший бит mask = 1.
            // Маску считаем первой (не держим живыми a/b на время and/or/cmp);
            // b допускает память/слот, a — живой регистр без лишней копии.
            "avx.blendv_ps" | "avx.blendv_pd" => {
                let vty = ty;
                let mnem = if op == "avx.blendv_pd" {
                    "vblendvpd"
                } else {
                    "vblendvps"
                };
                self.comment(&format!("({op})"));
                let m = self.alloc_or(vty, span)?;
                self.eval(&args[2], m, vty)?;
                let mut a_tmp = None;
                let ra = match &args[0] {
                    Expr::Ident { name, .. } => match self.reg_of_var(name, vty) {
                        Some(i) => format!("ymm{i}"),
                        None => {
                            let t = self.alloc_or(vty, span)?;
                            self.eval(&args[0], t, vty)?;
                            a_tmp = Some(t);
                            format!("ymm{t}")
                        }
                    },
                    _ => {
                        let t = self.alloc_or(vty, span)?;
                        self.eval(&args[0], t, vty)?;
                        a_tmp = Some(t);
                        format!("ymm{t}")
                    }
                };
                let mut b_tmp = None;
                let rb = if let Some(mem) = self.mem_of(&args[1]) {
                    mem
                } else {
                    match &args[1] {
                        Expr::Ident { name, .. } => match self.promoted.get(name).copied() {
                            Some((i, pty)) => self.rn(pty, i),
                            None => self.slot_or_pin(name),
                        },
                        _ => {
                            let t = self.alloc_or(vty, span)?;
                            self.eval(&args[1], t, vty)?;
                            b_tmp = Some(t);
                            format!("ymm{t}")
                        }
                    }
                };
                let (rm, rd) = (format!("ymm{m}"), self.rn(vty, dst));
                self.ins(&format!("{mnem} {rd}, {ra}, {rb}, {rm}"));
                if let Some(t) = b_tmp {
                    self.free(vty, t);
                }
                if let Some(t) = a_tmp {
                    self.free(vty, t);
                }
                self.free(vty, m);
                Ok(())
            }
            // Маска all-ones во всех ланках: vcmpps/pd с предикатом 15 (_CMP_TRUE_UQ).
            "avx.all_ones_ps" | "avx.all_ones_pd" => {
                let (vty, mnem) = if op == "avx.all_ones_pd" {
                    (Ty::Vec4d, "vcmppd")
                } else {
                    (Ty::Vec8f, "vcmpps")
                };
                self.comment(&format!("({op})"));
                let rd = self.rn(vty, dst);
                self.ins(&format!("vxorps {rd}, {rd}, {rd}"));
                self.ins(&format!("{mnem} {rd}, {rd}, {rd}, 15"));
                Ok(())
            }

            // Сборка знаковых битов маски сравнения в i64: vmovmskps/vmovmskpd.
            "avx.movemask_ps" | "avx.movemask_pd" => {
                self.comment(&format!("({op})"));
                let (vty, mnem) = if op == "avx.movemask_pd" {
                    (Ty::Vec4d, "vmovmskpd")
                } else {
                    (Ty::Vec8f, "vmovmskps")
                };
                let s = self.alloc_or(vty, span)?;
                self.eval(&args[0], s, vty)?;
                let (rs, rd) = (format!("ymm{s}"), self.rn(ty, dst));
                self.ins(&format!("{mnem} {rd}, {rs}"));
                self.free(vty, s);
                Ok(())
            }

            "avx.broadcast_ss" | "avx.broadcast_sd" | "sse.broadcast_ss" => {
                // Нулевой broadcast — идиома зануления: xor регистра с самим
                // собой распознаётся на переименовании и стоит 0 тактов.
                if is_const_zero(&args[0]) {
                    let mnem = if op == "avx.broadcast_sd" {
                        "vxorpd"
                    } else {
                        "vxorps"
                    };
                    self.comment(&format!("({op}) — зануление через {mnem}"));
                    let rd = self.rn(ty, dst);
                    self.ins(&format!("{mnem} {rd}, {rd}, {rd}"));
                    return Ok(());
                }
                self.gen_broadcast(op, &args[0], dst, ty)
            }
            "sse.broadcast_epi32" => {
                self.comment("(sse.broadcast_epi32)");
                if is_const_zero(&args[0]) {
                    let rd = self.rn(Ty::Vec4i, dst);
                    self.ins(&format!("vpxor {rd}, {rd}, {rd}"));
                    return Ok(());
                }
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (ri32, rd) = (INT_POOL32[t].to_string(), self.rn(Ty::Vec4i, dst));
                self.ins(&format!("vmovd {rd}, {ri32}"));
                self.ins(&format!("vpshufd {rd}, {rd}, 0"));
                self.free(Ty::I64, t);
                Ok(())
            }

            "alloc_aligned" => {
                let label = self.new_buffer(args, span)?;
                let rd = self.rn(Ty::Ptr, dst);
                self.comment(&format!("(alloc_aligned) -> {label}"));
                self.ins(&format!("lea {rd}, [rel {label}]"));
                Ok(())
            }

            "sys.exit" => {
                // exit_group(231), а не exit(60): 60 завершает только текущий
                // поток, и в многопоточной программе код возврата процесса
                // доставался последнему завершившемуся потоку (воркер выходил
                // с 0 и затирал код родителя). PANIC-пути тоже используют 231.
                self.comment("(sys.exit code) -> syscall 231 (exit_group)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let rt = self.rn(Ty::I64, t);
                if rt != "rdi" {
                    self.ins(&format!("mov rdi, {rt}"));
                }
                self.ins("mov eax, 231");
                self.ins("syscall");
                self.free(Ty::I64, t);
                Ok(())
            }

            other => Err(codegen_error_reason(
                "unsupported_operation",
                format!("генерация для операции `{other}` не реализована"),
                span,
            )
            .with_detail("operation", other)),
        }
    }

    fn setcc(&mut self, op: &str, dst: usize) {
        let cc = match op {
            "i64.eq" => "sete",
            "i64.ne" => "setne",
            "i64.lt" => "setl",
            "i64.le" => "setle",
            "i64.gt" => "setg",
            "i64.ge" => "setge",
            _ => unreachable!(),
        };
        let (r8, r64) = (INT_POOL8[dst], INT_POOL[dst]);
        self.ins(&format!("{cc} {r8}"));
        self.ins(&format!("movzx {r64}, {r8}"));
    }

    /// `(i64.shl|shr|sar a n)`. Постоянный сдвиг кодируется как `imm8`,
    /// переменный — только через `cl`: BMI2 (`shlx`/`shrx`) на Sandy Bridge
    /// нет. `rcx` входит в пул скретч-регистров, поэтому его либо освобождают,
    /// либо сохраняют на стек (сдвигаемое значение при этом остаётся в rcx —
    /// тогда сдвиг делается прямо в сохранённом слоте).
    fn int_shift(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        let mnem = match op {
            "i64.shl" => "shl",
            "i64.shr" => "shr",
            _ => "sar",
        };
        self.comment(&format!("({op} ...)"));
        self.eval(lhs, dst, Ty::I64)?;
        let rd = self.rn(Ty::I64, dst);

        // x86 маскирует счётчик шестью битами — повторяем это для константы.
        if let Expr::Int { value, .. } = rhs {
            let n = (*value as u64) & 63;
            self.ins(&format!("{mnem} {rd}, {n}"));
            return Ok(());
        }

        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(rhs, t, Ty::I64)?;
        let rt = self.rn(Ty::I64, t);
        if rt == "rcx" {
            // счётчик уже в cl
            self.ins(&format!("{mnem} {rd}, cl"));
        } else if rd == "rcx" {
            // сдвигаемое значение в rcx: сдвигаем его прямо в стеке
            self.ins("push rcx");
            self.ins(&format!("mov rcx, {rt}"));
            self.ins(&format!("{mnem} qword [rsp], cl"));
            self.ins("pop rcx");
        } else if self.int_next > 1 {
            // rcx занят живой переменной пула
            self.ins("push rcx");
            self.ins(&format!("mov rcx, {rt}"));
            self.ins(&format!("{mnem} {rd}, cl"));
            self.ins("pop rcx");
        } else {
            self.ins(&format!("mov rcx, {rt}"));
            self.ins(&format!("{mnem} {rd}, cl"));
        }
        self.free(Ty::I64, t);
        Ok(())
    }

    /// `(sys.clock_gettime clock_id ts)` — syscall 228. Буфер 16 байт
    /// (`tv_sec` + `tv_nsec`) под `--bounds-check` проверяется до вызова.
    fn sys_clock_gettime(
        &mut self,
        args: &[Expr],
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(sys.clock_gettime ...)");
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        let t0 = self.alloc_or(Ty::I64, span)?;
        self.eval(&args[0], t0, Ty::I64)?;
        let t1 = self.alloc_or(Ty::Ptr, span)?;
        self.eval(&args[1], t1, Ty::Ptr)?;
        self.spill_reg(Ty::I64, t0);
        self.spill_reg(Ty::Ptr, t1);
        if self.bounds_check {
            // живые регистры уже в стеке, поэтому вызов рантайма ничего не портит
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp]");
            self.ins("mov esi, 16");
            self.bc_call(span);
        }
        // стек: [rsp] = буфер (сдвинут последним), [rsp+8] = clock_id
        self.restore_named(Ty::Ptr, "rsi");
        self.restore_named(Ty::I64, "rdi");
        self.ins("mov eax, 228");
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        // освобождать строго в обратном порядке: пул регистров — стек
        self.free(Ty::Ptr, t1);
        self.free(Ty::I64, t0);
        Ok(())
    }

    /// `(time.now_ns)` — CLOCK_MONOTONIC (1) в наносекундах: timespec на стеке,
    /// `tv_sec * 1e9 + tv_nsec`, без буфера у вызывающего.
    fn time_now_ns(&mut self, dst: usize) -> Result<(), CodegenError> {
        self.comment("(time.now_ns)");
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        self.ins("sub rsp, 16");
        self.ins("mov rdi, 1");
        self.ins("mov rsi, rsp");
        self.ins("mov eax, 228");
        self.ins("syscall");
        self.ins("mov rax, [rsp]");
        self.ins("imul rax, rax, 1000000000");
        self.ins("add rax, [rsp + 8]");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.ins("add rsp, 16");
        self.restore_live(&saved);
        Ok(())
    }

    fn int_bin(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let is_cmp = matches!(
            op,
            "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge"
        );
        let arith = match op {
            "i64.add" => "add",
            "i64.sub" => "sub",
            "i64.and" => "and",
            "i64.or" => "or",
            "i64.xor" => "xor",
            _ => "",
        };

        // `(i64.xor x x)` — заведомый ноль: xor reg, reg короче и быстрее.
        if op == "i64.xor" {
            if let (Expr::Ident { name: a, .. }, Expr::Ident { name: b, .. }) = (lhs, rhs) {
                if a == b {
                    self.eval(lhs, dst, Ty::I64)?;
                    let rd = self.rn(Ty::I64, dst);
                    self.ins(&format!("xor {rd}, {rd}"));
                    return Ok(());
                }
            }
        }

        // `(i64.eq (i64.and v K) 0)` как ЗНАЧЕНИЕ: test + setcc вместо
        // материализации маски (mov/and/cmp/setcc). Флаги test — те же, что у
        // `and` с последующим сравнением с нулём.
        if is_cmp {
            if let Some((v, k)) = mask_vs_zero(op, lhs, rhs) {
                self.eval(v, dst, Ty::I64)?;
                let rd = self.rn(Ty::I64, dst);
                self.ins(&format!("test {rd}, {k}"));
                self.setcc(op, dst);
                return Ok(());
            }
        }

        // 1. Правый операнд — константа: второй регистр не нужен, но только
        //    если она влезает в sign-extended imm32. `cmp/add/imul r64, imm64`
        //    в x86-64 не кодируется, NASM молча обрезает такое значение.
        if let Expr::Int { value, span } = rhs {
            // `(i64.add (i64.mul X K) C)` для K ∈ {3,5,9} — одна lea с
            // масштабом и смещением вместо imul+add (нечётное плечо Коллатца:
            // `3n+1` за 3 такта вместо 4). ДО вычисления lhs, чтобы не
            // считать умножение дважды.
            if op == "i64.add" && i32::try_from(*value).is_ok() {
                if let Some((x, s)) = mul_scale(lhs) {
                    let known = match x {
                        Expr::Ident { name, .. } => self.reg_of_var(name, Ty::I64),
                        _ => None,
                    };
                    if let Some(ri) = known.filter(|ri| *ri != dst) {
                        let rd = self.rn(Ty::I64, dst);
                        let rx = self.rn(Ty::I64, ri);
                        self.ins(&format!("lea {rd}, [{rx}+{rx}*{s}+{value}]"));
                    } else {
                        self.eval(x, dst, Ty::I64)?;
                        let rd = self.rn(Ty::I64, dst);
                        self.ins(&format!("lea {rd}, [{rd}+{rd}*{s}+{value}]"));
                    }
                    return Ok(());
                }
            }
            self.eval(lhs, dst, Ty::I64)?;
            let rd = self.rn(Ty::I64, dst);
            let fits_imm32 = i32::try_from(*value).is_ok();
            if !fits_imm32 {
                let t = self.alloc_or(Ty::I64, *span)?;
                let rt = self.rn(Ty::I64, t);
                self.ins(&format!("mov {rt}, {value}"));
                if is_cmp {
                    self.ins(&format!("cmp {rd}, {rt}"));
                    self.setcc(op, dst);
                } else if op == "i64.mul" {
                    self.ins(&format!("imul {rd}, {rt}"));
                } else {
                    self.ins(&format!("{arith} {rd}, {rt}"));
                }
                self.free(Ty::I64, t);
                return Ok(());
            }
            if is_cmp {
                self.ins(&format!("cmp {rd}, {value}"));
                self.setcc(op, dst);
            } else if op == "i64.mul" {
                // Этап 30: сдвиг/lea вместо imul — латентность 1 такт вместо 3.
                match *value {
                    0 => self.ins(&format!("xor {rd}, {rd}")),
                    1 => {} // значение уже в rd
                    2 | 4 | 8 => self.ins(&format!("shl {rd}, {}", value.trailing_zeros())),
                    3 => self.ins(&format!("lea {rd}, [{rd}+{rd}*2]")),
                    5 => self.ins(&format!("lea {rd}, [{rd}+{rd}*4]")),
                    9 => self.ins(&format!("lea {rd}, [{rd}+{rd}*8]")),
                    _ => self.ins(&format!("imul {rd}, {rd}, {value}")),
                }
            } else {
                self.ins(&format!("{arith} {rd}, {value}"));
            }
            return Ok(());
        }

        // 3. Правый операнд — загрузка через промотированный указатель.
        if let Some(m) = self.mem_of(rhs) {
            self.eval(lhs, dst, Ty::I64)?;
            let rd = self.rn(Ty::I64, dst);
            if is_cmp {
                self.ins(&format!("cmp {rd}, {m}"));
                self.setcc(op, dst);
            } else if op == "i64.mul" {
                self.ins(&format!("imul {rd}, {m}"));
            } else {
                self.ins(&format!("{arith} {rd}, {m}"));
            }
            return Ok(());
        }

        // 4. Правый операнд — переменная: регистр (промоция) или слот кадра.
        if let Expr::Ident { name, .. } = rhs {
            let promoted = self.promoted.get(name).copied();
            self.eval(lhs, dst, Ty::I64)?;
            let rd = self.rn(Ty::I64, dst);
            let src = match promoted {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            if is_cmp {
                self.ins(&format!("cmp {rd}, {src}"));
                self.setcc(op, dst);
            } else if op == "i64.mul" {
                self.ins(&format!("imul {rd}, {src}"));
            } else {
                self.ins(&format!("{arith} {rd}, {src}"));
            }
            return Ok(());
        }

        // 3. Общий случай: два регистра.
        self.eval(lhs, dst, Ty::I64)?;
        match self.alloc(Ty::I64) {
            Some(t) => {
                self.eval(rhs, t, Ty::I64)?;
                let (rd, rt) = (self.rn(Ty::I64, dst), self.rn(Ty::I64, t));
                if is_cmp {
                    self.ins(&format!("cmp {rd}, {rt}"));
                    self.setcc(op, dst);
                } else if op == "i64.mul" {
                    self.ins(&format!("imul {rd}, {rt}"));
                } else {
                    self.ins(&format!("{arith} {rd}, {rt}"));
                }
                self.free(Ty::I64, t);
            }
            None => {
                // Пул исчерпан: левый операнд — на стек, правый — в dst.
                self.spill_reg(Ty::I64, dst);
                self.eval(rhs, dst, Ty::I64)?;
                let rd = self.rn(Ty::I64, dst);
                if is_cmp {
                    self.ins(&format!("cmp qword [rsp], {rd}"));
                    self.setcc(op, dst);
                } else if op == "i64.mul" {
                    self.ins(&format!("imul {rd}, qword [rsp]"));
                } else if op == "i64.add" {
                    self.ins(&format!("add {rd}, qword [rsp]"));
                } else if op == "i64.sub" {
                    // lhs - rhs = -(rhs - lhs)
                    self.ins(&format!("neg {rd}"));
                    self.ins(&format!("add {rd}, qword [rsp]"));
                } else {
                    self.ins(&format!("{arith} {rd}, qword [rsp]"));
                }
                self.drop_spill(Ty::I64);
            }
        }
        Ok(())
    }

    fn fp_bin(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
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
                    Span::default(),
                )
                .with_detail("operation", other));
            }
        };

        self.eval(lhs, dst, ty)?;
        let rd = self.rn(ty, dst);

        if let Expr::Ident { name, .. } = rhs {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{mnem} {rd}, {rd}, {src}"));
            return Ok(());
        }

        if let Some(m) = self.mem_of(rhs) {
            self.ins(&format!("{mnem} {rd}, {rd}, {m}"));
            return Ok(());
        }

        match self.alloc(ty) {
            Some(t) => {
                self.eval(rhs, t, ty)?;
                let rt = self.rn(ty, t);
                self.ins(&format!("{mnem} {rd}, {rd}, {rt}"));
                self.free(ty, t);
            }
            None => {
                // Пул исчерпан. VEX-форма требует src1 в регистре, поэтому
                // оба операнда временно лежат в стеке: lhs возвращаем в dst,
                // rhs остаётся операндом памяти.
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.spill_reg(ty, dst);
                self.eval(rhs, dst, ty)?;
                self.spill_reg(ty, dst);
                self.ins(&format!("{m} {rd}, [rsp+16]"));
                self.ins(&format!("{mnem} {rd}, {rd}, [rsp]"));
                self.ins("add rsp, 32");
                self.depth -= 32;
            }
        }
        Ok(())
    }

    fn fp_cmp(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let sfx = if ty == Ty::F32 { "ss" } else { "sd" };
        let cmp_mnem = format!("vcomi{sfx}");
        let kind = op.split('.').nth(1).unwrap_or("");
        // Для lt/le операнды меняются местами: a < b <=> b > a (seta),
        // a <= b <=> b >= a (setae). На NaN vcomis* ставит CF=1, ZF=1,
        // поэтому seta/setae дают 0; == требует sete и setnp, != — setne или setp.
        let swap = matches!(kind, "lt" | "le");
        let (first, second) = if swap { (rhs, lhs) } else { (lhs, rhs) };

        let bt = if matches!(kind, "eq" | "ne") {
            Some(self.alloc_or(Ty::I64, span)?)
        } else {
            None
        };

        // dst — регистр I64-пула (результат сравнения), операнды — из FP-пула.
        let ft = self.alloc_or(ty, span)?;
        self.eval(first, ft, ty)?;
        let rf = self.rn(ty, ft);
        if let Expr::Ident { name, .. } = second {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{cmp_mnem} {rf}, {src}"));
        } else if let Some(m) = self.mem_of(second) {
            self.ins(&format!("{cmp_mnem} {rf}, {m}"));
        } else {
            let t = self.alloc_or(ty, span)?;
            self.eval(second, t, ty)?;
            let rt = self.rn(ty, t);
            self.ins(&format!("{cmp_mnem} {rf}, {rt}"));
            self.free(ty, t);
        }
        self.free(ty, ft);

        let r8 = INT_POOL8[dst];
        match kind {
            "lt" | "gt" => self.ins(&format!("seta {r8}")),
            "le" | "ge" => self.ins(&format!("setae {r8}")),
            "eq" | "ne" => {
                let b = bt.unwrap();
                let rb8 = INT_POOL8[b];
                self.ins(&format!(
                    "{} {rb8}",
                    if kind == "eq" { "setnp" } else { "setp" }
                ));
                self.ins(&format!(
                    "{} {r8}",
                    if kind == "eq" { "sete" } else { "setne" }
                ));
                self.ins(&format!(
                    "{} {r8}, {rb8}",
                    if kind == "eq" { "and" } else { "or" }
                ));
                self.free(Ty::I64, b);
            }
            _ => unreachable!(),
        }
        self.ins(&format!("movzx {}, {r8}", INT_POOL[dst]));
        Ok(())
    }

    fn vec_bin(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let mnem = match vec_mnemonic(op, ty) {
            Some(m) => m,
            None => {
                return Err(codegen_error_reason(
                    "unknown_vector_op",
                    format!(
                        "неизвестная векторная операция `{}`",
                        op.split('.').nth(1).unwrap_or("")
                    ),
                    Span::default(),
                )
                .with_detail("operation", op));
            }
        };

        // vcmpps/pd: ordered-предикаты IEEE-754 (на NaN — 0, кроме NEQ_UQ=4).
        let imm = if op.ends_with("cmp_eq_ps") || op.ends_with("cmp_eq_pd") {
            ", 0" // _CMP_EQ_OQ
        } else if op.ends_with("cmp_lt_ps") || op.ends_with("cmp_lt_pd") {
            ", 1" // _CMP_LT_OQ
        } else if op.ends_with("cmp_le_ps") || op.ends_with("cmp_le_pd") {
            ", 2" // _CMP_LE_OQ
        } else if op.ends_with("cmp_ne_ps") || op.ends_with("cmp_ne_pd") {
            ", 4" // _CMP_NEQ_UQ
        } else if op.ends_with("cmp_ge_ps") || op.ends_with("cmp_ge_pd") {
            ", 13" // _CMP_GE_OQ
        } else if op.ends_with("cmp_gt_ps") || op.ends_with("cmp_gt_pd") {
            ", 14" // _CMP_GT_OQ (6 — это NLE_US с unordered, не подходит для IEEE-754)
        } else {
            ""
        };

        // VEX трёхоперандный: src1 не обязан совпадать с dst. Если левый
        // операнд уже лежит в регистре (промоция/прижатие), копию
        // `vmovaps dst, lhs` делать не нужно — просто подставляем его как src1.
        let lhs_promoted = match lhs {
            Expr::Ident { name, .. } => self.reg_of_var(name, ty),
            _ => None,
        };

        // Память разрешена только последним операндом VEX. Для коммутативной
        // операции, если слева загрузка, а справа регистр/выражение, меняем
        // порядок: rhs -> src1, lhs -> [mem]. Иначе `vmovups temp,[...]`
        // + `vmulps dst, src1, temp` превращается в одну инструкцию.
        if lhs_promoted.is_none() && vec_commutative(op) {
            if let Some(m) = self.mem_of(lhs) {
                let rd = self.rn(ty, dst);
                if let Expr::Ident { name, .. } = rhs {
                    if let Some(i) = self.reg_of_var(name, ty) {
                        let rs = self.rn(ty, i);
                        self.ins(&format!("{mnem} {rd}, {rs}, {m}{imm}"));
                        return Ok(());
                    }
                }
                self.eval(rhs, dst, ty)?;
                self.ins(&format!("{mnem} {rd}, {rd}, {m}{imm}"));
                return Ok(());
            }
        }

        let rd = self.rn(ty, dst);
        let s1 = match lhs_promoted {
            Some(i) => {
                let r = self.rn(ty, i);
                r
            }
            None => {
                self.eval(lhs, dst, ty)?;
                rd.clone()
            }
        };

        if let Expr::Ident { name, .. } = rhs {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{mnem} {rd}, {s1}, {src}{imm}"));
            return Ok(());
        }

        if let Some(m) = self.mem_of(rhs) {
            self.ins(&format!("{mnem} {rd}, {s1}, {m}{imm}"));
            return Ok(());
        }

        match self.alloc(ty) {
            Some(t) => {
                self.eval(rhs, t, ty)?;
                let rt = self.rn(ty, t);
                self.ins(&format!("{mnem} {rd}, {s1}, {rt}{imm}"));
                self.free(ty, t);
            }
            None => {
                // Пул исчерпан. VEX-форма: src1 обязан быть регистром,
                // src2 может быть памятью. Кладём lhs и rhs в стек, lhs
                // возвращаем в dst, rhs остаётся операндом памяти.
                // lhs не копировали в dst — копируем сейчас, иначе стековый
                // путь запишет результат в регистр живой переменной
                let d = self.rn(ty, dst);
                if lhs_promoted.is_some() && s1 != d {
                    self.ins(&format!("vmovaps {d}, {s1}"));
                }
                let sz = ty.size_bytes();
                let m = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.spill_reg(ty, dst);
                self.eval(rhs, dst, ty)?;
                self.spill_reg(ty, dst);
                self.ins(&format!("{m} {d}, [rsp+{sz}]"));
                self.ins(&format!("{mnem} {d}, {d}, [rsp]{imm}"));
                self.ins(&format!("add rsp, {}", sz * 2));
                self.depth -= sz * 2;
            }
        }
        Ok(())
    }

    /// Раунд AES-NI. На Sandy Bridge форма без VEX: `aesenc dst, src`, где
    /// `dst` уже содержит состояние и перезаписывается результатом
    /// (`vaesenc` из AVX-512 на этом CPU даёт SIGILL).
    fn aes_round(
        &mut self,
        op: &str,
        state: &Expr,
        key: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let mnem = match op {
            "aes.enc" => "aesenc",
            "aes.enc_last" => "aesenclast",
            "aes.dec" => "aesdec",
            "aes.dec_last" => "aesdeclast",
            other => {
                return Err(codegen_error_reason(
                    "unknown_aes_op",
                    format!("неизвестная AES-операция `{other}`"),
                    Span::default(),
                )
                .with_detail("operation", other));
            }
        };
        self.eval(state, dst, Ty::Vec4i)?;
        let rd = self.rn(Ty::Vec4i, dst);

        if let Expr::Ident { name, .. } = key {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{mnem} {rd}, {src}"));
            return Ok(());
        }
        // Раундовый ключ прямо из памяти: aesenc умеет `xmm, m128`.
        if let Some(m) = self.mem_of(key) {
            self.ins(&format!("{mnem} {rd}, {m}"));
            return Ok(());
        }
        let t = self.alloc_or(Ty::Vec4i, key.span())?;
        self.eval(key, t, Ty::Vec4i)?;
        let rt = self.rn(Ty::Vec4i, t);
        self.ins(&format!("{mnem} {rd}, {rt}"));
        self.free(Ty::Vec4i, t);
        Ok(())
    }

    /// `aesimc dst, src` — InvMixColumns раундового ключа (подготовка ключей
    /// для эквивалентного обратного шифра).
    fn aes_imc(&mut self, src: &Expr, dst: usize) -> Result<(), CodegenError> {
        self.comment("(aes.imc)");
        self.eval(src, dst, Ty::Vec4i)?;
        let rd = self.rn(Ty::Vec4i, dst);
        // Источник и приёмник совпадают: aesimc читает регистр до записи.
        self.ins(&format!("aesimc {rd}, {rd}"));
        Ok(())
    }

    /// `crc32 r64, r64` — CRC32C сразу для 8 байт; верхние 32 бита
    /// результата обнуляются (тип `i64`, биты трактуются как беззнаковые).
    fn crc32_u64(
        &mut self,
        acc: &Expr,
        data: &Expr,
        span: Span,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment("(sse4.crc32_u64)");
        self.eval(acc, dst, Ty::I64)?;
        let rd = self.rn(Ty::I64, dst);
        match self.value_reg(data) {
            Some(rs) => self.ins(&format!("crc32 {rd}, {rs}")),
            None => {
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(data, t, Ty::I64)?;
                let rs = self.rn(Ty::I64, t);
                self.ins(&format!("crc32 {rd}, {rs}"));
                self.free(Ty::I64, t);
            }
        }
        Ok(())
    }

    /// Знаковое деление/остаток: `idiv` берёт делимое из `rdx:rax`, поэтому
    /// rdx и rax на время операции сохраняются, если в них есть чужие
    /// значения, а делитель переселяется из rax/rdx в свободный регистр.
    fn int_div(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        // Этап 30: деление/остаток на степень двойки для доказуемо
        // неотрицательного делимого — `shr`/`and` (1 такт) вместо `idiv`
        // (~40 тактов, не конвейеризируется на Sandy Bridge). Знаковый
        // вариант НЕ подходит: C-семантика округляет к нулю.
        if let Expr::Int { value: d, .. } = rhs {
            if *d > 0 && (*d & (*d - 1)) == 0 && provably_non_negative(lhs) {
                self.eval(lhs, dst, Ty::I64)?;
                let rd = self.rn(Ty::I64, dst);
                let shift = d.trailing_zeros();
                if op == "i64.div" {
                    if shift > 0 {
                        self.ins(&format!("shr {rd}, {shift}"));
                    }
                } else {
                    match d - 1 {
                        0 => self.ins(&format!("xor {rd}, {rd}")),
                        m => self.ins(&format!("and {rd}, {m}")),
                    }
                }
                return Ok(());
            }
        }
        self.eval(lhs, dst, Ty::I64)?;
        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(rhs, t, Ty::I64)?;

        let mut divisor = t;
        let mut extra = None;
        if divisor == 0 || divisor == 2 {
            let s = self.alloc_or(Ty::I64, span)?;
            self.ins(&format!(
                "mov {}, {}",
                self.rn(Ty::I64, s),
                self.rn(Ty::I64, t)
            ));
            divisor = s;
            extra = Some(s);
        }

        // Сохраняем чужие rax/rdx: cqo и idiv их перезапишут.
        let mut saved: Vec<usize> = Vec::new();
        for idx in [0usize, 2usize] {
            if idx == dst || idx == divisor || extra == Some(idx) {
                continue;
            }
            if idx < self.int_next {
                self.spill_reg(Ty::I64, idx);
                saved.push(idx);
            }
        }

        if dst != 0 {
            self.ins(&format!("mov rax, {}", self.rn(Ty::I64, dst)));
        }
        self.ins("cqo");
        self.ins(&format!("idiv {}", self.rn(Ty::I64, divisor)));

        let src = if op == "i64.rem" { 2usize } else { 0usize };
        if dst != src {
            self.ins(&format!(
                "mov {}, {}",
                self.rn(Ty::I64, dst),
                self.rn(Ty::I64, src)
            ));
        }
        for idx in saved.iter().rev() {
            let r = self.rn(Ty::I64, *idx);
            self.restore_named(Ty::I64, &r);
        }
        if let Some(s) = extra {
            self.free(Ty::I64, s);
        }
        self.free(Ty::I64, t);
        Ok(())
    }

    /// `sys.write(fd, buf, len)` — syscall 1. Аргументы кладутся в стек и
    /// снимаются прямо в rdi/rsi/rdx (это снимает проблему перекрытия
    /// регистров), syscall затирает rax/rcx/r11 — живые значения сохраняются.
    fn sys_write(
        &mut self,
        fd: &Expr,
        buf: &Expr,
        len: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(sys.write ...)");
        let t0 = self.alloc_or(Ty::I64, span)?;
        self.eval(fd, t0, Ty::I64)?;
        let t1 = self.alloc_or(Ty::Ptr, span)?;
        self.eval(buf, t1, Ty::Ptr)?;
        let t2 = self.alloc_or(Ty::I64, span)?;
        self.eval(len, t2, Ty::I64)?;

        let args = [(Ty::I64, t0), (Ty::Ptr, t1), (Ty::I64, t2)];
        let saved = self.save_live_for_call(&args, dst, Ty::I64);
        self.spill_reg(Ty::I64, t0);
        self.spill_reg(Ty::Ptr, t1);
        self.spill_reg(Ty::I64, t2);
        if self.bounds_check {
            // Проверяем [buf, buf+len) до syscall: ядро копирует туда/оттуда
            // память, и без guard обращение мимо буфера проходило бы мимо
            // модели --bounds-check. [rsp] = len, [rsp+8] = buf.
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp + 8]");
            self.ins("mov rsi, [rsp]");
            self.bc_call(span);
        }
        self.restore_named(Ty::I64, "rdx");
        self.restore_named(Ty::Ptr, "rsi");
        self.restore_named(Ty::I64, "rdi");
        self.ins("mov eax, 1");
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t2);
        self.free(Ty::Ptr, t1);
        self.free(Ty::I64, t0);
        Ok(())
    }

    /// `print.str`: литерал уже в `.rodata`, пишем его одним syscall.
    fn print_str(&mut self, arg: &Expr, dst: usize) -> Result<(), CodegenError> {
        let Expr::Str { value, .. } = arg else {
            return Err(codegen_error_reason(
                "string_literal_required",
                "`print.str` требует строковый литерал",
                arg.span(),
            )
            .with_detail("operation", "print.str"));
        };
        let label = self.intern_str(value);
        let len = value.len();
        self.comment("(print.str)");
        let mut saved: Vec<(Ty, usize)> = Vec::new();
        for i in 0..self.int_next {
            if i == dst {
                continue;
            }
            saved.push((self.int_ty[i], i));
        }
        for i in 0..self.vec_next {
            saved.push((self.vec_ty[i], i));
        }
        for (t, i) in &saved {
            self.spill_reg(*t, *i);
        }
        self.ins("mov edi, 1");
        self.ins(&format!("lea rsi, [rel {label}]"));
        self.ins(&format!("mov edx, {len}"));
        self.ins("mov eax, 1");
        self.ins("syscall");
        self.restore_live(&saved);
        Ok(())
    }

    /// Регистровая редукция вектора: vextractf128 + vaddpX + vhaddpX.
    /// Результат — скаляр в младших 32/64 битах xmm{dst}.
    fn reduce_vec(
        &mut self,
        src: &Expr,
        dst: usize,
        vty: Ty,
        sfx: &str,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("(avx.reduce_add_{sfx})"));
        self.eval(src, dst, vty)?;
        let t = self.alloc_or(vty, src.span())?;
        self.ins(&format!("vextractf128 xmm{t}, ymm{dst}, 1"));
        self.ins(&format!("vadd{sfx} xmm{dst}, xmm{dst}, xmm{t}"));
        self.ins(&format!("vhadd{sfx} xmm{dst}, xmm{dst}, xmm{dst}"));
        if sfx == "ps" {
            self.ins(&format!("vhadd{sfx} xmm{dst}, xmm{dst}, xmm{dst}"));
        }
        self.free(vty, t);
        Ok(())
    }

    /// `print.f64`: значение в xmm0, остальное — в рантайм-хелпере.
    fn print_f64(&mut self, arg: &Expr, dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(print.f64)");
        let t = self.alloc_or(Ty::F64, span)?;
        self.eval(arg, t, Ty::F64)?;
        let saved = self.save_live_for_call(&[(Ty::F64, t)], dst, Ty::Void);
        self.ins(&format!("vmovsd xmm0, {}", self.rn(Ty::F64, t)));
        let pad = (16 - self.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.depth += pad;
        }
        self.ins("call __rt_print_f64");
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.depth -= pad;
        }
        self.restore_live(&saved);
        self.free(Ty::F64, t);
        self.need_print_f64 = true;
        Ok(())
    }

    /// Сохранить живые регистры пула на стек (кроме `skip` и dst результата).
    /// `skip` типизирован: индексы целочисленного и векторного пулов считаются
    /// независимо, поэтому сравнивать их без класса типа нельзя.
    /// Регистр, в котором значение переменной уже лежит (промоция или
    /// прижатие). Позволяет не копировать операнд в темп.
    fn reg_of_var(&self, name: &str, ty: Ty) -> Option<usize> {
        if let Some((i, t)) = self.promoted.get(name).copied() {
            if t == ty {
                return Some(i);
            }
        }
        None
    }

    fn save_live_for_call(
        &mut self,
        skip: &[(Ty, usize)],
        dst: usize,
        rty: Ty,
    ) -> Vec<(Ty, usize)> {
        let mut saved: Vec<(Ty, usize)> = Vec::new();
        let int_res = rty != Ty::Void && cls_of(rty) == Cls::Int;
        let vec_res = rty != Ty::Void && cls_of(rty) != Cls::Int;
        for i in 0..self.int_next {
            if skip.iter().any(|(t, r)| *r == i && cls_of(*t) == Cls::Int) {
                continue;
            }
            if int_res && i == dst {
                continue;
            }
            saved.push((self.int_ty[i], i));
        }
        for i in 0..self.vec_next {
            if skip.iter().any(|(t, r)| *r == i && cls_of(*t) != Cls::Int) {
                continue;
            }
            if vec_res && i == dst {
                continue;
            }
            saved.push((self.vec_ty[i], i));
        }
        for (t, i) in &saved {
            self.spill_reg(*t, *i);
        }
        saved
    }

    fn restore_live(&mut self, saved: &[(Ty, usize)]) {
        for (t, i) in saved.iter().rev() {
            let r = self.rn(*t, *i);
            self.restore_named(*t, &r);
        }
    }

    /// `lock xadd [addr+off], val` — атомарное сложение, возвращает прежнее
    /// значение (в регистре, который был прибавлен).
    fn atomic_add(
        &mut self,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(atomic.add_i64 ...)");
        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(val, t, Ty::I64)?;
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        self.guard(&m, 8, span)?;
        self.align_guard(&m);
        let rt = self.rn(Ty::I64, t);
        self.ins(&format!("lock xadd qword {m}, {rt}"));
        if dst != t {
            self.ins(&format!("mov {}, {}", self.rn(Ty::I64, dst), rt));
        }
        if let Some(x) = idx_tmp {
            self.free(Ty::I64, x);
        }
        if let Some(x) = base_tmp {
            self.free(Ty::Ptr, x);
        }
        self.free(Ty::I64, t);
        Ok(())
    }

    /// futex, syscall 202: WAIT_PRIVATE (128) / WAKE_PRIVATE (129).
    fn futex(
        &mut self,
        op: &str,
        addr: &Expr,
        val: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let t0 = self.alloc_or(Ty::Ptr, span)?;
        self.eval(addr, t0, Ty::Ptr)?;
        let t1 = self.alloc_or(Ty::I64, span)?;
        self.eval(val, t1, Ty::I64)?;

        let args = [(Ty::Ptr, t0), (Ty::I64, t1)];
        let saved = self.save_live_for_call(&args, dst, Ty::I64);
        self.spill_reg(Ty::Ptr, t0);
        self.spill_reg(Ty::I64, t1);
        if self.bounds_check {
            // futex-слово — 4 байта; [rsp] = val, [rsp+8] = addr.
            // Выравнивание по 4 проверяет само ядро (невыровненный futex
            // возвращает -EINVAL, а не портит память), bounds-check ловит
            // адрес вне зарегистрированных буферов.
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp + 8]");
            self.ins("mov esi, 4");
            self.bc_call(span);
        }
        self.restore_named(Ty::I64, "rdx");
        self.restore_named(Ty::Ptr, "rdi");
        let code = if op == "sys.futex_wait" { 128 } else { 129 };
        self.ins(&format!("mov esi, {code}"));
        self.ins("xor r10d, r10d");
        self.ins("xor r8d, r8d");
        self.ins("xor r9d, r9d");
        self.ins("mov eax, 202");
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t1);
        self.free(Ty::Ptr, t0);
        Ok(())
    }

    /// `thread.spawn`: clone(CLONE_VM|FS|FILES|SIGHAND|THREAD|SYSVSEM).
    ///
    /// На вершине нового стека лежат два слова: `[rsp]` — адрес воркера,
    /// `[rsp+8]` — аргумент. Ребёнок снимает их, выравнивает rsp по 16,
    /// вызывает воркер и завершает поток `exit(2)` (syscall 60), не трогая
    /// родителя. Регистры родителя, которые затрёт syscall, сохранены на его
    /// же стеке — ребёнок к ним не обращается (у него свой стек).
    fn gen_spawn(&mut self, args: &[Expr], span: Span, dst: usize) -> Result<(), CodegenError> {
        let Expr::Ident { name, .. } = &args[0] else {
            return Err(codegen_error_reason(
                "spawn_requires_function_name",
                "первый аргумент `thread.spawn` должен быть именем функции",
                span,
            ));
        };
        let fname = name.clone();
        self.comment(&format!("(thread.spawn {fname} ...)"));

        let top = self.alloc_or(Ty::Ptr, span)?;
        self.eval(&args[1], top, Ty::Ptr)?;
        let a = self.alloc_or(Ty::Ptr, span)?;
        self.eval(&args[2], a, Ty::Ptr)?;

        let saved = self.save_live_for_call(&[(Ty::Ptr, top), (Ty::Ptr, a)], dst, Ty::I64);

        // Оба значения уезжают в стек: последовательность clone использует
        // rsi и rax как скретч, а это регистры пула. Раньше `mov rsi, top`
        // затирал живой аргумент, если тот оказался в rsi (например,
        // прижатая переменная `base`), и воркер получал stack_top вместо
        // своего аргумента. После двух push: [rsp] = top, [rsp+8] = arg.
        self.spill_reg(Ty::Ptr, a);
        self.spill_reg(Ty::Ptr, top);
        self.ins("mov rsi, [rsp]");
        self.ins("and rsi, -16");
        if self.bounds_check {
            // Заголовок стека потока [top-16, top) пишется в память
            // пользовательского stack_top; невалидная вершина должна давать
            // PANIC 101, а не тихую порчу .bss/стека или SIGSEGV.
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp]");
            self.ins("and rdi, -16");
            self.ins("sub rdi, 16");
            self.ins("mov esi, 16");
            self.bc_call(span);
            self.ins("mov rsi, [rsp]");
            self.ins("and rsi, -16");
        }
        self.ins(&format!("lea rax, [rel {fname}]"));
        self.ins("mov [rsi-16], rax");
        self.ins("mov rax, [rsp+8]");
        self.ins("mov [rsi-8], rax");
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
        // Только родитель снимает свои два слова: у ребёнка rsp — это уже
        // новый стек, и `add rsp, 16` там съел бы адрес воркера.
        self.ins("add rsp, 16");
        self.depth -= 16;
        if dst != 0 {
            self.ins(&format!("mov {}, rax", self.rn(Ty::I64, dst)));
        }
        self.restore_live(&saved);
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

        self.free(Ty::Ptr, a);
        self.free(Ty::Ptr, top);
        Ok(())
    }

    /// Вызов внутреннего рантайм-хелпера: аргументы через rdi/rsi/rdx,
    /// живые регистры сохраняются, rsp выравнивается по 16.
    fn call_rt(
        &mut self,
        label: &str,
        args: &[(usize, Ty)],
        rty: Ty,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("(call {label})"));
        let idx: Vec<(Ty, usize)> = args.iter().map(|(r, t)| (*t, *r)).collect();
        let saved = self.save_live_for_call(&idx, dst, rty);
        for (r, t) in args {
            self.spill_reg(*t, *r);
        }
        let abi = ["rdi", "rsi", "rdx"];
        for i in (0..args.len()).rev() {
            self.restore_named(args[i].1, abi[i]);
        }
        let pad = (16 - self.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.depth += pad;
        }
        self.ins(&format!("call {label}"));
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.depth -= pad;
        }
        if rty != Ty::Void && dst != 0 {
            self.ins(&format!("mov {}, rax", self.rn(rty, dst)));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// Операнд памяти для «чистой» загрузки через промотированный указатель
    /// (`p` уже в регистре). Для переменной в слоте так делать нельзя: слот
    /// хранит сам адрес, и `[rbp-8+rax]` указывал бы в кадр, а не в буфер.
    /// Под `--bounds-check` загрузка идёт через gen_load/gen_vec_load с guard.
    fn mem_of(&self, e: &Expr) -> Option<String> {
        if self.bounds_check {
            return None;
        }
        let Expr::Call { op, args, .. } = e else {
            return None;
        };
        if args.len() != 2 {
            return None;
        }
        if !matches!(
            op.as_str(),
            "load.i64"
                | "load.f64"
                | "load.f32"
                | "avx.load_ps"
                | "avx.load_pd"
                | "sse.load_ps"
                | "sse.load_epi32"
        ) {
            return None;
        }
        let Expr::Ident { name, .. } = &args[0] else {
            return None;
        };
        let (pidx, pty) = self.promoted.get(name).copied()?;
        if cls_of(pty) != Cls::Int {
            return None;
        }
        // Смещение сворачивается в base+index*scale+disp тем же `simple_off`,
        // что и при обычной загрузке: в векторных циклах это
        // `(i64.mul __vec_iv_i K)` — без этого загрузка в vmul/vadd не
        // складывалась и эмитился отдельный vmovups.
        let suffix = self.simple_off(&args[1])?;
        Some(format!("[{}{suffix}]", INT_POOL[pidx]))
    }

    /// `(vec.splat x)` — заполнение всех ланок вектора скаляром элемента
    /// (E59-02): понижение по типу `T` в архитектурную форму (broadcast).
    fn gen_vec_splat(
        &mut self,
        arg: &Expr,
        dst: usize,
        ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        let arch = match ty {
            Ty::Vec4i => "sse.broadcast_epi32",
            Ty::Vec4f => "sse.broadcast_ss",
            Ty::Vec8f => "avx.broadcast_ss",
            Ty::Vec4d => "avx.broadcast_sd",
            _ => {
                return Err(codegen_error_reason(
                    "unknown_vector_op",
                    format!("операция `vec.splat`: недопустимый тип вектора `{ty}`"),
                    span,
                )
                .with_detail("operation", "vec.splat"));
            }
        };
        if arch == "sse.broadcast_epi32" {
            self.comment("(vec.splat) — broadcast целого элемента");
            if is_const_zero(arg) {
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vpxor {rd}, {rd}, {rd}"));
                return Ok(());
            }
            let t = self.alloc_or(Ty::I64, span)?;
            self.eval(arg, t, Ty::I64)?;
            let (ri32, rd) = (INT_POOL32[t].to_string(), self.rn(Ty::Vec4i, dst));
            self.ins(&format!("vmovd {rd}, {ri32}"));
            self.ins(&format!("vpshufd {rd}, {rd}, 0"));
            self.free(Ty::I64, t);
            return Ok(());
        }
        if is_const_zero(arg) {
            let mnem = if arch == "avx.broadcast_sd" {
                "vxorpd"
            } else {
                "vxorps"
            };
            self.comment(&format!("(vec.splat) — зануление через {mnem}"));
            let rd = self.rn(ty, dst);
            self.ins(&format!("{mnem} {rd}, {rd}, {rd}"));
            return Ok(());
        }
        self.gen_broadcast(arch, arg, dst, ty)
    }

    fn gen_broadcast(
        &mut self,
        op: &str,
        arg: &Expr,
        dst: usize,
        ty: Ty,
    ) -> Result<(), CodegenError> {
        let (mnem, src_ty, elem) = match op {
            "avx.broadcast_ss" => ("vbroadcastss", Ty::F32, "dword"),
            "avx.broadcast_sd" => ("vbroadcastsd", Ty::F64, "qword"),
            _ => ("vbroadcastss", Ty::F32, "dword"),
        };
        // На Sandy Bridge легальна ТОЛЬКО форма с источником в памяти:
        // регистровая форма `vbroadcastss ymm, xmm` появилась в AVX2
        // и вызывает SIGILL. Проверено на живом Xeon E3-1270.
        self.comment(&format!("({op}) — broadcast из памяти"));
        let rd = self.rn(ty, dst);
        if let Expr::Ident { name, .. } = arg {
            let (off, _) = self.slots[name];
            // Значение может жить в регистре (промоция/пин): vbroadcastss/sd
            // на Sandy Bridge читает ТОЛЬКО память, поэтому слот синхронизируем.
            let live = self.promoted.get(name).copied();
            if let Some((pidx, pty)) = live {
                let m = if pty == Ty::F32 { "vmovss" } else { "vmovsd" };
                let src = self.rn(pty, pidx);
                self.ins(&format!("{m} [rbp{off}], {src}"));
            }
            self.ins(&format!("{mnem} {rd}, {elem} [rbp{off}]"));
            return Ok(());
        }
        let t = self.alloc_or(src_ty, arg.span())?;
        self.eval(arg, t, src_ty)?;
        let rt = self.rn(src_ty, t);
        self.ins("sub rsp, 16");
        let m = if src_ty == Ty::F32 {
            "vmovss"
        } else {
            "vmovsd"
        };
        self.ins(&format!("{m} [rsp], {rt}"));
        self.ins(&format!("{mnem} {rd}, {elem} [rsp]"));
        self.ins("add rsp, 16");
        self.free(src_ty, t);
        Ok(())
    }

    /// Регистр, в котором лежит целочисленная переменная (промоция или пин),
    /// если она вообще в регистре.
    fn value_reg(&self, e: &Expr) -> Option<String> {
        let Expr::Ident { name, .. } = e else {
            return None;
        };
        if let Some((idx, ty)) = self.promoted.get(name).copied() {
            if cls_of(ty) == Cls::Int {
                return Some(INT_POOL[idx].to_string());
            }
        }
        None
    }

    /// Хвост адреса (`+rax+32`, `-16`, ``), если смещение сворачивается
    /// в base+index+disp без вычислений в регистрах.
    fn simple_off(&self, off: &Expr) -> Option<String> {
        fn disp(v: i64) -> String {
            if v == 0 {
                String::new()
            } else if v < 0 {
                format!("{v}")
            } else {
                format!("+{v}")
            }
        }
        match off {
            Expr::Int { value, .. } => Some(disp(*value)),
            Expr::Ident { .. } => self.value_reg(off).map(|r| format!("+{r}")),
            Expr::Call { op, args, .. } if op == "i64.mul" && args.len() == 2 => {
                let (var, k) = match (&args[0], &args[1]) {
                    (Expr::Ident { .. }, Expr::Int { value, .. }) => (&args[0], *value),
                    (Expr::Int { value, .. }, Expr::Ident { .. }) => (&args[1], *value),
                    _ => return None,
                };
                if !matches!(k, 2 | 4 | 8) {
                    return None;
                }
                let r = self.value_reg(var)?;
                Some(format!("+{r}*{k}"))
            }
            Expr::Call { op, args, .. } if args.len() == 2 => {
                let sign: i64 = match op.as_str() {
                    "i64.add" => 1,
                    "i64.sub" => -1,
                    _ => return None,
                };
                let Expr::Int { value, .. } = &args[1] else {
                    return None;
                };
                let base = self.simple_off(&args[0])?;
                // Не больше одного индексного регистра в операнде.
                if base.matches('+').count() > 1 {
                    return None;
                }
                Some(format!("{base}{}", disp(value.checked_mul(sign)?)))
            }
            _ => None,
        }
    }

    /// Операнд памяти для `ptr + off`: `[rcx]`, `[rcx+rax]`, `[rcx+rax+32]`.
    /// Указатель из слота подгружается в скретч-регистр (слот хранит сам
    /// адрес, поэтому в base+index его подставлять нельзя), а невыразимое
    /// смещение считается в отдельный индексный регистр — базовый регистр
    /// (особенно промотированный указатель) не мутируется.
    /// Возвращает (операнд, временный базовый, временный индексный);
    /// освобождать в обратном порядке: сначала индексный, потом базовый.
    fn addr_operand(
        &mut self,
        ptr: &Expr,
        off: &Expr,
    ) -> Result<(String, Option<usize>, Option<usize>), CodegenError> {
        let base = match ptr {
            Expr::Ident { name, .. } => {
                let (slot, _) = self.slots[name];
                match self.promoted.get(name).copied() {
                    Some((pidx, pty)) if cls_of(pty) == Cls::Int => {
                        (INT_POOL[pidx].to_string(), None)
                    }
                    _ => {
                        let t = self.alloc_or(Ty::Ptr, ptr.span())?;
                        self.ins(&format!("mov {}, [rbp{slot}]", INT_POOL[t]));
                        (INT_POOL[t].to_string(), Some(t))
                    }
                }
            }
            _ => {
                let t = self.alloc_or(Ty::Ptr, ptr.span())?;
                self.gen_ptr_into(ptr, t)?;
                (INT_POOL[t].to_string(), Some(t))
            }
        };

        let (suffix, idx_tmp) = match self.simple_off(off) {
            Some(s) => (s, None),
            None => {
                let t = self.alloc_or(Ty::I64, off.span())?;
                self.eval(off, t, Ty::I64)?;
                (format!("+{}", INT_POOL[t]), Some(t))
            }
        };
        Ok((format!("[{}{suffix}]", base.0), base.1, idx_tmp))
    }

    /// Значение-указатель в регистре `dst` (для `alloc_aligned` — сразу `lea`).
    fn gen_ptr_into(&mut self, ptr: &Expr, dst: usize) -> Result<(), CodegenError> {
        match ptr {
            Expr::Call {
                op,
                args,
                span: bspan,
            } if op == "alloc_aligned" => {
                let label = self.new_buffer(args, *bspan)?;
                self.comment(&format!("(alloc_aligned) -> {label}"));
                self.ins(&format!("lea {}, [rel {label}]", INT_POOL[dst]));
                Ok(())
            }
            _ => self.eval(ptr, dst, Ty::Ptr),
        }
    }

    fn new_buffer(&mut self, args: &[Expr], span: Span) -> Result<String, CodegenError> {
        let (
            Expr::Int {
                value: size,
                span: sspan,
            },
            Expr::Int { value: align, .. },
        ) = (&args[0], &args[1])
        else {
            return Err(codegen_error_reason(
                "alloc_requires_constants",
                "`alloc_aligned` принимает только целые константы",
                span,
            ));
        };
        let size = *size as usize;
        let align = *align as usize;
        if size == 0 || align == 0 || align & (align - 1) != 0 || size < align {
            return Err(codegen_error_reason(
                "alloc_invalid_constants",
                "`alloc_aligned`: размер > 0, выравнивание — степень двойки, размер ≥ выравнивания",
                *sspan,
            ));
        }
        self.buf_id += 1;
        let label = format!("buf_{}", self.buf_id);
        self.buffers.push((label.clone(), size, align));
        Ok(label)
    }

    /// Проверка границ перед обращением к памяти (только с `--bounds-check`).
    ///
    /// Стоимость — семь инструкций и НОЛЬ регистров пула: адрес уезжает в rdi,
    /// а старые rdi/rsi спасаются `push`/`pop`. Это принципиально: `alloc_or`
    /// под адрес добивает пул, и на плотном коде (`mlp_engine`) компилятор
    /// падал бы с «исчерпан пул скретч-регистров» из-за одного флага.
    /// Операнды памяти в этом кодогене всегда `[rbp-X]` или `[reg+off]`, где
    /// reg из пула (rsp не используется), поэтому сдвиг стека на 16 байт
    /// операнд не меняет.
    fn guard(&mut self, mem: &str, bytes: usize, span: Span) -> Result<(), CodegenError> {
        if !self.bounds_check {
            return Ok(());
        }
        self.need_bounds_check = true;
        self.ins("push rdi");
        self.ins("push rsi");
        self.ins(&format!("lea rdi, {mem}"));
        self.ins(&format!("mov esi, {bytes}"));
        self.bc_call(span);
        self.ins("pop rsi");
        self.ins("pop rdi");
        Ok(())
    }

    /// Вызов `__rt_check_bounds` с регистрацией сайта: метка сразу после
    /// `call` даёт рантайму адрес возврата, по которому в таблице ищется
    /// `site=<file>:<line>:<col>` для сообщения PANIC.
    fn bc_call(&mut self, span: Span) {
        self.need_bounds_check = true;
        self.ins("call __rt_check_bounds");
        let id = self.bc_sites.len();
        let label = format!("bc_site_{id}");
        self.bc_sites.push((label.clone(), span.line, span.col));
        self.label(&label);
    }

    /// Проверка выравнивания адреса под атомарную операцию.
    ///
    /// Стоимость — четыре инструкции и НОЛЬ регистров пула: адрес считается в
    /// rdi, который сохраняется `push`/`pop` (та же схема, что у `guard`).
    /// Проверка стоит всегда, а не только под `--bounds-check`: модель памяти
    /// (`atomic.*` = атомарно) верна лишь для адресов, кратных 8, а программа
    /// может получить невыровненный указатель динамически (`ptr.add p 1`), и
    /// тогда статическая проверка невозможна.
    fn align_guard(&mut self, mem: &str) {
        self.need_align_check = true;
        self.ins("push rdi");
        self.ins(&format!("lea rdi, {mem}"));
        self.ins("test edi, 7");
        self.ins("jnz __rt_align_fail");
        self.ins("pop rdi");
    }

    fn gen_load(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        dst: usize,
        ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off)"));
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = match op {
            "load.u8" => 1,
            "load.u16" => 2,
            "load.u32" | "load.f32" => 4,
            _ => 8,
        };
        self.guard(&m, width, span)?;
        if is_atomic(op) {
            self.align_guard(&m);
        }
        let rd = self.rn(ty, dst);
        match op {
            "load.i64" | "load.ptr" | "atomic.load_i64" => self.ins(&format!("mov {rd}, {m}")),
            "load.f64" => self.ins(&format!("vmovsd {rd}, {m}")),
            "load.f32" => self.ins(&format!("vmovss {rd}, {m}")),
            "load.u8" => self.ins(&format!("movzx {rd}, byte {m}")),
            "load.u16" => self.ins(&format!("movzx {rd}, word {m}")),
            "load.u32" => {
                let r32 = self.reg_n(&rd, &INT_POOL32);
                self.ins(&format!("mov {r32}, dword {m}"));
            }
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        Ok(())
    }

    fn gen_store(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off value)"));
        let vty = self.ty_of(val);
        let direct = match val {
            Expr::Ident { name, .. } => self.var_reg(name, vty),
            _ => None,
        };
        let mut tmp: Option<usize> = None;
        let rv = match direct {
            Some(r) => r,
            None => {
                let v = self.alloc_or(vty, span)?;
                self.eval(val, v, vty)?;
                tmp = Some(v);
                self.rn(vty, v)
            }
        };
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = match op {
            "store.u8" => 1,
            "store.u16" => 2,
            "store.u32" | "store.f32" => 4,
            _ => 8,
        };
        self.guard(&m, width, span)?;
        if is_atomic(op) {
            self.align_guard(&m);
        }
        match op {
            "store.i64" | "store.ptr" | "atomic.store_i64" => self.ins(&format!("mov {m}, {rv}")),
            "store.f64" => self.ins(&format!("vmovsd {m}, {rv}")),
            "store.f32" => self.ins(&format!("vmovss {m}, {rv}")),
            "store.u8" => {
                let r8 = self.reg8(&rv);
                self.ins(&format!("mov byte {m}, {r8}"));
            }
            "store.u16" => {
                let r16 = self.reg_n(&rv, &INT_POOL16);
                self.ins(&format!("mov word {m}, {r16}"));
            }
            "store.u32" => {
                let r32 = self.reg_n(&rv, &INT_POOL32);
                self.ins(&format!("mov dword {m}, {r32}"));
            }
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        if let Some(v) = tmp {
            self.free(vty, v);
        }
        Ok(())
    }

    fn gen_vec_load(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        dst: usize,
        ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off)"));
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = if ty.is_256bit() { 32 } else { 16 };
        self.guard(&m, width, span)?;
        let rd = self.rn(ty, dst);
        match op {
            "avx.load_ps" | "avx.load_pd" => self.ins(&format!("vmovups {rd}, {m}")),
            "sse.load_ps" => self.ins(&format!("vmovups {rd}, {m}")),
            "sse.load_epi32" => self.ins(&format!("vmovdqu {rd}, {m}")),
            "vec.load" => {
                let mnem = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.ins(&format!("{mnem} {rd}, {m}"));
            }
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        Ok(())
    }

    /// 8-битное имя того же регистра (`rax` -> `al`).
    /// 16/32-битное имя регистра из пула (для `word`/`dword`-операндов).
    fn reg_n(&self, r64: &str, table: &[&'static str; 9]) -> String {
        INT_POOL
            .iter()
            .position(|r| *r == r64)
            .map(|i| table[i].to_string())
            .unwrap_or_else(|| table[0].to_string())
    }

    /// `(sys.argc)` — число аргументов процесса (читает сохранённый rsp).
    fn sys_argc(&mut self, dst: usize) -> Result<(), CodegenError> {
        self.comment("(sys.argc)");
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        self.ins("mov rax, [rel __rt_initial_rsp]");
        self.ins("mov rax, [rax]");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// `(sys.argv idx)` — `argv[idx]` (C-строка, уже с \0).
    ///
    /// Индекс проверяется по `argc` в рантайме (всегда, не только под
    /// `--bounds-check`): без проверки `sys.argv 100000` читал случайную
    /// память и падал SIGSEGV вместо понятного PANIC.
    fn sys_argv(&mut self, idx: &Expr, dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(sys.argv ...)");
        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(idx, t, Ty::I64)?;
        let saved = self.save_live_for_call(&[(Ty::I64, t), (Ty::Ptr, dst)], dst, Ty::Ptr);
        self.spill_reg(Ty::I64, t);
        self.restore_named(Ty::I64, "rsi");
        self.need_argv_check = true;
        let fail = self.new_label("argv_oob");
        let done = self.new_label("argv_done");
        self.ins("mov rax, [rel __rt_initial_rsp]");
        self.ins("mov rdx, [rax]"); // argc
        self.ins("test rsi, rsi");
        self.ins(&format!("js {fail}")); // отрицательный индекс
        self.ins("cmp rsi, rdx");
        self.ins(&format!("jae {fail}")); // idx >= argc
        self.ins("lea rax, [rax + rsi*8 + 8]");
        self.ins("mov rax, [rax]");
        self.ins(&format!("jmp {done}"));
        self.label(&fail);
        self.ins("call __rt_argv_fail");
        self.label(&done);
        if dst != 0 {
            let d = self.rn(Ty::Ptr, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t);
        Ok(())
    }

    /// `(sys.mmap ...)`: 6 аргументов (4-й уходит в r10, 6-й — в r9).
    /// С `--bounds-check` успешный результат регистрируется в динамической
    /// таблице отображений (`__rt_mmap_track`), иначе чтение из отображённого
    /// файла давало бы ложный PANIC.
    fn sys_mmap(&mut self, args: &[Expr], dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(sys.mmap ...)");
        let saved = self.save_live_for_call(&[(Ty::Ptr, dst)], dst, Ty::Ptr);
        let mut tys: Vec<Ty> = Vec::new();
        let mut regs: Vec<(Ty, usize)> = Vec::new();
        for a in args {
            let t = self.ty_of(a);
            let r = self.alloc_or(t, span)?;
            self.eval(a, r, t)?;
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
            regs.push((t, 0));
        }
        let track = self.bounds_check;
        if track {
            self.need_bounds_check = true;
            self.need_mmap_tbl = true;
        }
        const ABI: [&str; 6] = ["rdi", "rsi", "rdx", "r10", "r8", "r9"];
        for i in (0..regs.len()).rev() {
            self.restore_named(tys[i], ABI[i]);
        }
        self.ins("mov eax, 9");
        self.ins("syscall");
        if track {
            // Отрицательный результат — это -errno: регистрировать нечего.
            // Запись идёт в динамическую таблицу: `mmap` в цикле больше не
            // теряет предыдущие отображения (слот «на вызов в исходнике»
            // хранил только последнее).
            let skip = self.new_label("mmap_err");
            self.ins("test rax, rax");
            self.ins(&format!("js {skip}"));
            self.ins("mov rdi, rax");
            self.ins("call __rt_mmap_track");
            self.label(&skip);
        }
        if dst != 0 {
            let d = self.rn(Ty::Ptr, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// `(sys.munmap addr len)`: снимает отображение и (под `--bounds-check`)
    /// убирает его из динамической таблицы. Без удаления записи проверка
    /// границ продолжала считать снятый диапазон валидным — use-after-munmap
    /// проходил мимо неё и падал SIGSEGV вместо PANIC.
    ///
    /// Запись удаляется только при успехе (`rax == 0`): неудачный `munmap`
    /// не должен стирать действительное отображение. Частичное снятие
    /// (пересечение с записью) убирает запись целиком — консервативно:
    /// остаток диапазона перестаёт считаться валидным (ложный PANIC), но
    /// ложного «валидно» не возникает.
    fn sys_munmap(&mut self, args: &[Expr], dst: usize, span: Span) -> Result<(), CodegenError> {
        if !self.bounds_check {
            return self.sys_n(11, args, dst, span);
        }
        self.comment("(sys.munmap ...)");
        self.need_bounds_check = true;
        self.need_mmap_tbl = true;
        let saved = self.save_live_for_call(&[], dst, Ty::I64);
        let mut tys: Vec<Ty> = Vec::new();
        for a in args {
            let t = self.ty_of(a);
            let r = self.alloc_or(t, span)?;
            self.eval(a, r, t)?;
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
        }
        const ABI: [&str; 2] = ["rdi", "rsi"];
        for i in (0..tys.len()).rev() {
            self.restore_named(tys[i], ABI[i]);
        }
        if self.bounds_check {
            // Снимать под --bounds-check можно только диапазон, целиком
            // лежащий в одном живом mmap-отображении; __rt_unmap_prepare
            // возвращает id этого отображения (иначе PANIC 101). Невыровненный
            // адрес или нулевая длина заведомо отвергаются ядром (EINVAL) без
            // снятия страниц — оставляем id=0 и прежний контракт.
            self.ins("push 0");
            self.depth += 8;
            let no_prep = self.new_label("munmap_noprep");
            self.ins("test rdi, 4095");
            self.ins(&format!("jnz {no_prep}"));
            self.ins("test rsi, rsi");
            self.ins(&format!("jz {no_prep}"));
            self.ins("call __rt_unmap_prepare");
            let lbl = {
                let id = self.bc_sites.len();
                let name = format!("bc_site_{id}");
                self.bc_sites.push((name.clone(), span.line, span.col));
                name
            };
            self.label(&lbl);
            self.ins("mov [rsp], rax");
            self.label(&no_prep);
        }
        self.ins("mov eax, 11");
        self.ins("syscall");
        let skip = self.new_label("munmap_err");
        self.ins("test rax, rax");
        self.ins(&format!("jnz {skip}"));
        if self.bounds_check {
            // Успех: удаляем именно свою запись по запомненному id (ABA при
            // переиспользовании адреса ядром больше не стирает чужую запись).
            self.ins("pop rdi");
            self.ins("call __rt_unmap_commit");
            let after = self.new_label("munmap_done");
            self.ins(&format!("jmp {after}"));
            self.label(&skip);
            self.ins("add rsp, 8");
            self.label(&after);
            self.depth -= 8;
        } else {
            self.label(&skip);
        }
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// `(sys.sig_ignore sig)` — rt_sigaction(sig, SIG_IGN) без структуры в
    /// пользовательской памяти: кадр {SIG_IGN,0,0,0} строится на стеке.
    /// Без этого запись в закрытый клиентом сокет убивает процесс SIGPIPE.
    fn sys_sig_ignore(&mut self, sig: &Expr, dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(sys.sig_ignore ...)");
        let t0 = self.alloc_or(Ty::I64, span)?;
        self.eval(sig, t0, Ty::I64)?;
        let saved = self.save_live_for_call(&[(Ty::I64, t0)], dst, Ty::I64);
        self.spill_reg(Ty::I64, t0);
        // сначала снимаем аргумент со стека (push/pop — LIFO), потом двигаем rsp:
        // иначе pop заберёт слово из кадра sigaction и rsp разъедется
        self.restore_named(Ty::I64, "rdi");
        self.ins("sub rsp, 32");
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
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t0);
        Ok(())
    }

    /// Проверка указателей-аргументов системного вызова под `--bounds-check`.
    /// Вызывается, когда аргументы уже лежат на стеке (`[rsp]` — последний,
    /// каждый по 8 байт), но ещё не разобраны в ABI-регистры. Для пар
    /// «буфер+длина» передаёт длину в rsi (динамическую), для структур —
    /// фиксированный размер; `sys.accept` дополнительно проверяет буфер
    /// адреса клиента по значению `*addrlen`.
    fn syscall_bounds_guard(&mut self, nr: i64, n: usize, span: Span) {
        if !self.bounds_check {
            return;
        }
        let off = |i: usize| 8 * (n - 1 - i);
        match nr {
            0 | 42 | 49 | 217 if n >= 3 => {
                // sys.read: fd, buf, len; sys.connect/bind: fd, sockaddr*, len;
                // sys.getdents64: fd, buf, len.
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(1)));
                self.ins(&format!("mov rsi, [rsp + {}]", off(2)));
                self.bc_call(span);
            }
            5 if n >= 2 => {
                // sys.fstat: fd, st (struct stat = 144 байта).
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(1)));
                self.ins("mov esi, 144");
                self.bc_call(span);
            }
            54 if n >= 5 => {
                // sys.setsockopt: fd, level, optname, optval, optlen.
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(3)));
                self.ins(&format!("mov rsi, [rsp + {}]", off(4)));
                self.bc_call(span);
            }
            43 if n >= 3 => {
                // sys.accept: fd, addr, addrlen*. Сначала addrlen (4 байта),
                // затем addr по значению *addrlen; NULL/0 пропускаются
                // (ядро само отвергнет или проигнорирует их).
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(2)));
                self.ins("mov esi, 4");
                self.bc_call(span);
                let skip = self.new_label("accept_bounds");
                self.ins(&format!("mov rdi, [rsp + {}]", off(2)));
                self.ins("mov esi, dword [rdi]");
                self.ins(&format!("mov rdi, [rsp + {}]", off(1)));
                self.ins("test rdi, rdi");
                self.ins(&format!("jz {skip}"));
                self.ins("test esi, esi");
                self.ins(&format!("jz {skip}"));
                self.bc_call(span);
                self.label(&skip);
            }
            _ => {}
        }
    }

    /// Системный вызов ядра с 1–5 целочисленными аргументами.
    fn sys_n(
        &mut self,
        nr: i64,
        args: &[Expr],
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("(syscall {nr} ...)"));
        // Живые регистры сохраняем ДО вычисления аргументов: у mmap/accept их
        // до шести, и «сначала посчитать всё, потом сохранить» упирается в пул.
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        let mut tys: Vec<Ty> = Vec::new();
        let mut regs: Vec<(Ty, usize)> = Vec::new();
        for a in args {
            let t = self.ty_of(a);
            let r = self.alloc_or(t, span)?;
            self.eval(a, r, t)?;
            // Сразу в стек: держать шесть аргументов в регистрах пул не даёт.
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
            regs.push((t, 0));
        }
        self.syscall_bounds_guard(nr, args.len(), span);
        const ABI: [&str; 6] = ["rdi", "rsi", "rdx", "r10", "r8", "r9"];
        for i in (0..regs.len()).rev() {
            self.restore_named(tys[i], ABI[i]);
        }
        self.ins(&format!("mov eax, {nr}"));
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    fn reg8(&self, r64: &str) -> String {
        INT_POOL
            .iter()
            .position(|r| *r == r64)
            .map(|i| INT_POOL8[i].to_string())
            .unwrap_or_else(|| "al".to_string())
    }

    /// Регистр, в котором уже лежит переменная `name` нужного типа
    /// (промоция или пин), без обращения к слоту.
    fn var_reg(&self, name: &str, ty: Ty) -> Option<String> {
        if let Some((idx, t)) = self.promoted.get(name).copied() {
            if t == ty {
                return Some(self.rn(t, idx));
            }
        }
        let (_, sty) = *self.slots.get(name)?;
        if sty != ty {
            return None;
        }
        None
    }

    fn gen_vec_store(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off value)"));
        let vty = self.ty_of(val);
        // Значение уже в регистре (промоция/пин) — пишем напрямую, без копии.
        let direct = match val {
            Expr::Ident { name, .. } => self.var_reg(name, vty),
            _ => None,
        };
        let mut tmp: Option<usize> = None;
        let rv = match direct {
            Some(r) => r,
            None => {
                let v = self.alloc_or(vty, span)?;
                self.eval(val, v, vty)?;
                tmp = Some(v);
                self.rn(vty, v)
            }
        };
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = if vty.is_256bit() { 32 } else { 16 };
        self.guard(&m, width, span)?;
        match op {
            "avx.store_ps" | "avx.store_pd" => self.ins(&format!("vmovups {m}, {rv}")),
            "sse.store_ps" => self.ins(&format!("vmovups {m}, {rv}")),
            "sse.store_epi32" => self.ins(&format!("vmovdqu {m}, {rv}")),
            "vec.store" => {
                let mnem = if vty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.ins(&format!("{mnem} {m}, {rv}"));
            }
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        if let Some(v) = tmp {
            self.free(vty, v);
        }
        Ok(())
    }

    fn gen_user_call(
        &mut self,
        args: &[Expr],
        span: Span,
        dst: usize,
        rty: Ty,
    ) -> Result<(), CodegenError> {
        let Some(Expr::Ident { name, .. }) = args.first() else {
            return Err(codegen_error_reason(
                "call_requires_function_name",
                "первый аргумент `call` должен быть именем функции",
                span,
            ));
        };
        let Some((params, _ret)) = self.fns.get(name).cloned() else {
            return Err(codegen_error_reason(
                "function_not_found",
                format!("функция `{name}` не найдена"),
                span,
            )
            .with_detail("name", name.as_str()));
        };

        self.comment(&format!("(call {name} ...)"));
        let given = &args[1..];

        // 1. Живые значения пула сохраняем на стек ДО аргументов: пул
        //    пересекается с rdi/rsi/rdx/rcx/r8/r9 и xmm/ymm0..7, поэтому
        //    снятие аргументов в ABI-регистры затёрло бы закреплённые
        //    переменные. `dst` жив до вызова только формально.

        // 3. Живые значения пула сохраняем ДО снятия аргументов в ABI-регистры:
        //    пул пересекается с rdi/rsi/rdx/rcx/r8/r9 и xmm/ymm0..7, поэтому
        //    раздача аргументов затёрла бы закреплённые переменные.
        //    `dst` жив до вызова только формально: его перезапишет результат.
        let mut saved: Vec<(Ty, usize)> = Vec::new();
        let is_int_res = cls_of(rty) == Cls::Int && rty != Ty::Void;
        for i in 0..self.int_next {
            if is_int_res && i == dst {
                continue;
            }
            saved.push((self.int_ty[i], i));
        }
        for i in 0..self.vec_next {
            if !is_int_res && rty != Ty::Void && i == dst {
                continue;
            }
            saved.push((self.vec_ty[i], i));
        }
        for (t, i) in &saved {
            self.spill_reg(*t, *i);
        }

        // 1. Вычисляем аргументы и складываем их в стек в порядке объявления.
        let mut tys = Vec::with_capacity(given.len());
        for (arg, pty) in given.iter().zip(params.iter()) {
            let _ = pty;
            let t = self.ty_of(arg);
            let r = self.alloc_or(t, arg.span())?;
            self.eval(arg, r, t)?;
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
        }

        // 2. Раздаём регистры по System V ABI: целые и векторные — независимо.
        let mut ints = 0usize;
        let mut vecs = 0usize;
        let mut dsts = Vec::with_capacity(tys.len());
        for t in &tys {
            match cls_of(*t) {
                Cls::Int => {
                    if ints >= ARG_REGS.len() {
                        return Err(codegen_error_reason(
                            "too_many_int_args",
                            "слишком много целочисленных аргументов (максимум 6)",
                            span,
                        ));
                    }
                    dsts.push(ARG_REGS[ints].to_string());
                    ints += 1;
                }
                Cls::Float | Cls::Vec => {
                    if vecs >= XMM_REGS.len() {
                        return Err(codegen_error_reason(
                            "too_many_vec_args",
                            "слишком много векторных аргументов (максимум 8)",
                            span,
                        ));
                    }
                    let base = if t.is_256bit() { "ymm" } else { "xmm" };
                    dsts.push(format!("{base}{vecs}"));
                    vecs += 1;
                }
            }
        }

        // 4. Теперь безопасно снимаем аргументы со стека в ABI-регистры.
        for i in (0..tys.len()).rev() {
            let t = tys[i];
            let d = dsts[i].clone();
            self.restore_named(t, &d);
        }

        // 5. Выравниваем rsp по 16 байт перед call (System V AMD64 ABI).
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

        // 6. Результат — в rax/xmm0/ymm0 по ABI; при необходимости переносим.
        if rty != Ty::Void {
            if cls_of(rty) == Cls::Int || rty == Ty::Void {
                if dst != 0 {
                    let (src, d) = (self.rn(rty, 0), self.rn(rty, dst));
                    self.ins(&format!("mov {d}, {src}"));
                }
            } else if dst != 0 {
                let (src, d) = (self.rn(rty, 0), self.rn(rty, dst));
                self.ins(&format!("vmovaps {d}, {src}"));
            }
        }

        // 7. Возвращаем сохранённые живые значения.
        for (t, i) in saved.iter().rev() {
            let r = self.rn(*t, *i);
            self.restore_named(*t, &r);
        }
        Ok(())
    }
}

#[path = "lower.rs"]
pub mod lower;

#[path = "emit_ra.rs"]
pub mod emit_ra;
