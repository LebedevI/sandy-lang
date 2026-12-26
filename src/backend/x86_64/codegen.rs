//! Генератор ассемблера NASM (x86-64, целевая микроархитектура Sandy Bridge).
//!
//! Этап 61 (E61-04): эмиссия функций идёт по плану глобального аллокатора
//! регистров (`RegAllocMap`, Linear Scan по live-интервалам) из `emit_ra.rs`;
//! здесь остались общие помощники: заголовок/данные/рантайм-хелперы,
//! интернирование строк и float-константы, регистрация сайтов `--bounds-check`
//! (`bc_call`). Выражения в LIFO-скретч-пуле больше не вычисляются: пул,
//! его `debug_assert` «стекового порядка» и `promoted`-слоты удалены в
//! E61-04b.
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
//! E58-07: прежний AST-кодоген (обход `Stmt`/`Expr`, AST-оптимизации
//! `cmov`/`zero_add`/`mul_scale`/`vec_swap`/`left_spine`, отложенный инкремент
//! и текстовый пепхол) удалён; понижение IR — в `lower.rs`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

pub use super::runtime::MMAP_CAP;
use super::runtime::{
    RT_ALIGN_FAIL, RT_ARGV_FAIL, RT_CHECK_BOUNDS_HEAD, RT_MMAP_TABLE, RT_PRINT_F64, RT_PRINT_HEX64,
    RT_PRINT_I64,
};
use crate::ast::{Span, Ty};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::target;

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
}

/// Настройки кодогенератора (флаг CLI `--bounds-check`).
#[derive(Clone, Default, Debug)]
pub struct CodegenConfig {
    /// Проверять границы каждого обращения к памяти через `__rt_check_bounds`.
    pub bounds_check: bool,
    /// Путь файла входа в том виде, как передан в CLI (для сообщений PANIC).
    pub source_path: Option<String>,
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
}

#[path = "lower.rs"]
pub mod lower;

#[path = "emit_ra.rs"]
pub mod emit_ra;
