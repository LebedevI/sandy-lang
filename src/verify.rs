//! Верификация программ и общий движок выполнения/сравнения (этап 50).
//!
//! Единственный владелец механики верификации `sandyc --llm --verify` и
//! общих примитивов дифференциального стенда `sldiff`:
//!
//! * `run_elf_limited` — запуск ELF с таймаутом, лимитами памяти/вывода
//!   (Linux x86-64, `setrlimit` через `pre_exec`, без внешних крейтов);
//! * `run_model_limited` — запуск эталонной модели L1–L5 с лимитами шагов и
//!   вывода;
//! * `compare_observables` — чистая функция сравнения наблюдаемого
//!   (код выхода/сигнал, stdout побитово, stderr); память и побочные эффекты
//!   не наблюдаются и не заявляются (`full_equivalence: false`);
//! * `collect_coverage` — покрытие модели по AST (L1–L5, недетерминированные
//!   и внешние операции, статически известные неподдерживаемые);
//! * `run_verify` — оркестрация и машинно-читаемый отчёт схемы 1
//!   (`kind: "verification"`), политика исполнения по умолчанию запретительная
//!   (`--allow-exec`), лимиты входа/компиляции/исполнения/модели, repro при
//!   расхождении/таймауте/лимите.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::ast::{Expr, Program, Stmt};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage, escape_json, render_diagnostics};
use crate::interp::{self, Options as ModelOptions, Outcome, RunResult};
use crate::limits::{MAX_SOURCE_BYTES, TempDir, read_source_limited, safe_stem, write_new};
use crate::spec::{
    GENERATOR_LEVELS, MODEL_LEVELS, VERIFY_COMPILE_MEMORY_BYTES_DEFAULT,
    VERIFY_COMPILE_TIMEOUT_MS_DEFAULT, VERIFY_MAX_OUTPUT_BYTES_DEFAULT, VERIFY_MAX_STEPS_DEFAULT,
    VERIFY_MEMORY_BYTES_DEFAULT, VERIFY_TIMEOUT_MS_DEFAULT,
};
use crate::{frontend, memory, sema};

/// Схема отчёта верификации (независима от схемы отчёта сборки 3).
pub const VERIFY_SCHEMA_VERSION: u32 = 1;

/// Предел размера вывода дочернего компилятора/ELF при чтении в отчёт.
const COMPILE_FSIZE_LIMIT: u64 = 256 * 1024 * 1024;
/// Максимум байт для preview в `native.error`.
const NATIVE_ERROR_PREVIEW_LIMIT: usize = 200;
/// Максимум байт для preview в различиях сравнения.
const DIFF_PREVIEW_LIMIT: usize = 120;

/// Операции, исход которых недетерминирован или зависит от расписания:
/// верификация отказывается их исполнять (status `nondeterministic`).
pub const NONDETERMINISTIC_OPS: &[&str] = &[
    "time.now_ns",
    "sys.clock_gettime",
    "thread.spawn",
    "sys.futex_wait",
    "sys.futex_wake",
];

/// Внешние системные операции с наблюдаемыми эффектами вне модели
/// (status `nondeterministic`, reason `external_effect_operation`).
pub const EXTERNAL_EFFECT_OPS: &[&str] = &[
    "sys.open",
    "sys.close",
    "sys.read",
    "sys.write",
    "sys.fstat",
    "sys.getdents64",
    "sys.socket",
    "sys.setsockopt",
    "sys.bind",
    "sys.listen",
    "sys.accept",
    "sys.connect",
    "sys.getuid",
    "sys.sig_ignore",
    "sys.mmap",
    "sys.munmap",
];

/// Статически известные операции, которые эталонная модель L1–L5 не умеет
/// (`avx.rsqrt_ps`): попадают в `coverage.unsupported`; остальные
/// `Unsupported` ловятся при исполнении модели.
pub const UNSUPPORTED_MODEL_OPS: &[&str] = &["avx.rsqrt_ps"];

/// Исход выполнения нативного ELF (общий для верификатора и `sldiff`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Exit(i32),
    Signal(i32),
    Timeout,
    MemoryLimit,
    OutputLimit,
}

impl Verdict {
    pub fn describe(self) -> String {
        match self {
            Verdict::Exit(code) => format!("exit {code}"),
            Verdict::Signal(signal) => format!("signal {signal}"),
            Verdict::Timeout => "timeout".to_string(),
            Verdict::MemoryLimit => "memory limit".to_string(),
            Verdict::OutputLimit => "output limit".to_string(),
        }
    }

    fn label(self) -> String {
        match self {
            Verdict::Exit(code) => format!("exit:{code}"),
            Verdict::Signal(signal) => format!("signal:{signal}"),
            Verdict::Timeout => "timeout".to_string(),
            Verdict::MemoryLimit => "memory_limit".to_string(),
            Verdict::OutputLimit => "output_limit".to_string(),
        }
    }
}

/// Наблюдаемый результат запуска (нативного ELF или модели в нормализованном
/// виде: `Exit(code)` / `Signal(8)` для trap).
#[derive(Clone, Debug)]
pub struct RunOutcome {
    pub verdict: Verdict,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Лимиты запуска ELF (`0` — без соответствующего лимита).
#[derive(Clone, Copy, Debug)]
pub struct RunLimits {
    pub timeout_ms: u64,
    pub memory_bytes: u64,
    pub max_output_bytes: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ExecutePolicy {
    pub allow_exec: bool,
}

/// Лимиты верификатора (дефолты — из `src/spec.rs`).
#[derive(Clone, Debug)]
pub struct VerifyLimits {
    pub compile_timeout_ms: u64,
    pub compile_memory_bytes: u64,
    pub run_timeout_ms: u64,
    pub run_memory_bytes: u64,
    pub max_steps: u64,
    pub max_output_bytes: u64,
}

impl Default for VerifyLimits {
    fn default() -> Self {
        Self {
            compile_timeout_ms: VERIFY_COMPILE_TIMEOUT_MS_DEFAULT,
            compile_memory_bytes: VERIFY_COMPILE_MEMORY_BYTES_DEFAULT,
            run_timeout_ms: VERIFY_TIMEOUT_MS_DEFAULT,
            run_memory_bytes: VERIFY_MEMORY_BYTES_DEFAULT,
            max_steps: VERIFY_MAX_STEPS_DEFAULT,
            max_output_bytes: VERIFY_MAX_OUTPUT_BYTES_DEFAULT,
        }
    }
}

// ===========================================================================
// Результаты сравнения
// ===========================================================================

#[derive(Clone, Debug)]
enum DiffValue {
    Text(String),
    Number(u64),
}

/// Одно наблюдение сравнения (`exit_status` / `stdout` / `stderr`).
#[derive(Clone, Debug)]
pub struct Observable {
    pub name: &'static str,
    pub status: &'static str,
    pub model: Option<String>,
    pub native: Option<String>,
    pub model_bytes: u64,
    pub native_bytes: u64,
    pub reason: Option<&'static str>,
}

/// Одно расхождение наблюдаемых величин.
#[derive(Clone, Debug)]
pub struct Difference {
    pub observable: &'static str,
    pub kind: &'static str,
    pub offset: Option<usize>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    model: Option<DiffValue>,
    native: Option<DiffValue>,
    pub model_preview: Option<String>,
    pub native_preview: Option<String>,
}

/// Результат `compare_observables`.
#[derive(Clone, Debug)]
pub struct Comparison {
    pub observables: Vec<Observable>,
    pub differences: Vec<Difference>,
    pub equal: bool,
}

impl Comparison {
    fn not_compared(reason: &'static str) -> Self {
        Self {
            observables: vec![
                Observable {
                    name: "exit_status",
                    status: "not_compared",
                    model: None,
                    native: None,
                    model_bytes: 0,
                    native_bytes: 0,
                    reason: Some(reason),
                },
                Observable {
                    name: "stdout",
                    status: "not_compared",
                    model: None,
                    native: None,
                    model_bytes: 0,
                    native_bytes: 0,
                    reason: Some(reason),
                },
                Observable {
                    name: "stderr",
                    status: "not_compared",
                    model: None,
                    native: None,
                    model_bytes: 0,
                    native_bytes: 0,
                    reason: Some(reason),
                },
            ],
            differences: Vec::new(),
            equal: false,
        }
    }

    fn all_matched(&self) -> bool {
        self.observables.iter().all(|o| o.status == "match")
    }

    fn mismatched_names(&self) -> Vec<&'static str> {
        self.observables
            .iter()
            .filter(|o| o.status == "mismatch")
            .map(|o| o.name)
            .collect()
    }
}

/// ASCII-escape до `limit` байт: читаемые ASCII как есть, управляющие и
/// не-ASCII — `\xNN` / `\n` / `\r` / `\t` / `\\`.
fn preview(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut escaped_bytes = 0usize;
    for &byte in bytes {
        if escaped_bytes >= DIFF_PREVIEW_LIMIT {
            out.push_str("...");
            break;
        }
        match byte {
            b'\n' => {
                out.push_str("\\n");
                escaped_bytes += 1;
            }
            b'\r' => {
                out.push_str("\\r");
                escaped_bytes += 1;
            }
            b'\t' => {
                out.push_str("\\t");
                escaped_bytes += 1;
            }
            b'\\' => {
                out.push_str("\\\\");
                escaped_bytes += 1;
            }
            0x20..=0x7e => {
                out.push(byte as char);
                escaped_bytes += 1;
            }
            other => {
                out.push_str(&format!("\\x{other:02x}"));
                escaped_bytes += 1;
            }
        }
    }
    out
}

/// 1-based строка/колонка (в байтах) для `offset` в потоке `bytes`.
fn line_col(bytes: &[u8], offset: usize) -> (usize, usize) {
    let upto = &bytes[..offset.min(bytes.len())];
    let line = 1 + upto.iter().filter(|&&b| b == b'\n').count();
    let column = match upto.iter().rposition(|&b| b == b'\n') {
        Some(pos) => offset - pos,
        None => offset + 1,
    };
    (line, column)
}

/// Чистая функция сравнения наблюдаемого: `exit_status` (код/сигнал),
/// `stdout` побайтово и `stderr` (обязан быть пуст). Память и побочные
/// эффекты не сравниваются (`full_equivalence: false`).
pub fn compare_observables(model: &RunOutcome, native: &RunOutcome) -> Comparison {
    let mut differences = Vec::new();

    // --- exit_status ---
    let model_label = model.verdict.label();
    let native_label = native.verdict.label();
    let exit_match = model.verdict == native.verdict;
    let exit_status = Observable {
        name: "exit_status",
        status: if exit_match { "match" } else { "mismatch" },
        model: Some(model_label.clone()),
        native: Some(native_label.clone()),
        model_bytes: 0,
        native_bytes: 0,
        reason: None,
    };
    if !exit_match {
        differences.push(Difference {
            observable: "exit_status",
            kind: "value_mismatch",
            offset: None,
            line: None,
            column: None,
            model: Some(DiffValue::Text(model_label)),
            native: Some(DiffValue::Text(native_label)),
            model_preview: None,
            native_preview: None,
        });
    }

    // --- stdout (побайтово) ---
    let stdout_match = model.stdout == native.stdout;
    let stdout_obs = Observable {
        name: "stdout",
        status: if stdout_match { "match" } else { "mismatch" },
        model: None,
        native: None,
        model_bytes: model.stdout.len() as u64,
        native_bytes: native.stdout.len() as u64,
        reason: None,
    };
    if !stdout_match {
        let min_len = model.stdout.len().min(native.stdout.len());
        let mut first_diff = min_len;
        for i in 0..min_len {
            if model.stdout[i] != native.stdout[i] {
                first_diff = i;
                break;
            }
        }
        let kind = if first_diff < min_len {
            "byte_mismatch"
        } else {
            "length_mismatch"
        };
        let stream: &[u8] = if first_diff < model.stdout.len() {
            &model.stdout
        } else if first_diff < native.stdout.len() {
            &native.stdout
        } else {
            &model.stdout
        };
        let (line, column) = line_col(stream, first_diff);
        differences.push(Difference {
            observable: "stdout",
            kind,
            offset: Some(first_diff),
            line: Some(line),
            column: Some(column),
            model: Some(DiffValue::Number(model.stdout.len() as u64)),
            native: Some(DiffValue::Number(native.stdout.len() as u64)),
            model_preview: Some(preview(&model.stdout)),
            native_preview: Some(preview(&native.stdout)),
        });
    }

    // --- stderr (модель не пишет; нативный обязан быть пуст) ---
    let stderr_match = model.stderr == native.stderr;
    let stderr_obs = Observable {
        name: "stderr",
        status: if stderr_match { "match" } else { "mismatch" },
        model: None,
        native: None,
        model_bytes: model.stderr.len() as u64,
        native_bytes: native.stderr.len() as u64,
        reason: None,
    };
    if !stderr_match {
        differences.push(Difference {
            observable: "stderr",
            kind: "unexpected_stderr",
            offset: None,
            line: None,
            column: None,
            model: Some(DiffValue::Number(model.stderr.len() as u64)),
            native: Some(DiffValue::Number(native.stderr.len() as u64)),
            model_preview: Some(preview(&model.stderr)),
            native_preview: Some(preview(&native.stderr)),
        });
    }

    let equal = differences.is_empty();
    Comparison {
        observables: vec![exit_status, stdout_obs, stderr_obs],
        differences,
        equal,
    }
}

// ===========================================================================
// Покрытие модели
// ===========================================================================

#[derive(Clone, Debug)]
pub struct Site {
    pub operation: String,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Coverage {
    pub levels_used: Vec<&'static str>,
    pub operations: Vec<String>,
    pub nondeterministic: Vec<Site>,
    pub external_effects: Vec<Site>,
    pub unsupported: Vec<Site>,
}

impl Coverage {
    fn empty() -> Self {
        Self::default()
    }
}

fn level_of_op(op: &str) -> &'static str {
    if op.starts_with("sse.")
        || op.starts_with("avx.")
        || op.starts_with("aes.")
        || op.starts_with("sse4.")
    {
        "L4"
    } else if op.starts_with("atomic.") {
        "L5"
    } else if op == "alloc_aligned"
        || op == "ptr.add"
        || op.starts_with("load.")
        || op.starts_with("store.")
        || op == "sys.argc"
        || op == "sys.argv"
        || op == "str.len"
        || op == "str.ptr"
    {
        "L3"
    } else if op.starts_with("i64.")
        || op.starts_with("f32.")
        || op.starts_with("f64.")
        || op == "call"
        || op.starts_with("print.")
    {
        "L1"
    } else {
        "L2"
    }
}

struct CoverageWalk<'a> {
    cov: &'a mut Coverage,
    levels: [bool; 5],
}

impl<'a> CoverageWalk<'a> {
    fn note_level(&mut self, level: &'static str) {
        match level {
            "L1" => self.levels[0] = true,
            "L2" => self.levels[1] = true,
            "L3" => self.levels[2] = true,
            "L4" => self.levels[3] = true,
            "L5" => self.levels[4] = true,
            _ => {}
        }
    }

    fn record_op(&mut self, op: &str, line: u32, column: u32) {
        if !self.cov.operations.iter().any(|existing| existing == op) {
            self.cov.operations.push(op.to_string());
        }
        self.note_level(level_of_op(op));
        let site = || Site {
            operation: op.to_string(),
            line,
            column,
        };
        if NONDETERMINISTIC_OPS.contains(&op) {
            self.cov.nondeterministic.push(site());
        }
        if EXTERNAL_EFFECT_OPS.contains(&op) {
            self.cov.external_effects.push(site());
        }
        if UNSUPPORTED_MODEL_OPS.contains(&op) {
            self.cov.unsupported.push(site());
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Int { .. } | Expr::Float { .. } | Expr::Float32 { .. } | Expr::Ident { .. } => {}
            Expr::Str { .. } => self.note_level("L3"),
            Expr::Call { op, args, span } => {
                self.record_op(op, span.line, span.col);
                for arg in args {
                    self.expr(arg);
                }
            }
        }
    }

    fn stmts(&mut self, body: &[Stmt]) {
        for stmt in body {
            match stmt {
                Stmt::Let { value, .. } => self.expr(value),
                Stmt::Set { value, .. } => self.expr(value),
                Stmt::Ret { value, .. } => {
                    if let Some(value) = value {
                        self.expr(value);
                    }
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                    ..
                } => {
                    self.expr(cond);
                    self.stmts(then_body);
                    if let Some(body) = else_body {
                        self.stmts(body);
                    }
                }
                Stmt::While { cond, body, .. } => {
                    self.expr(cond);
                    self.stmts(body);
                }
                Stmt::Expr(expr) => self.expr(expr),
            }
        }
    }
}

/// Покрытие модели по AST в детерминированном порядке появления.
pub fn collect_coverage(prog: &Program) -> Coverage {
    let mut cov = Coverage {
        levels_used: Vec::new(),
        operations: Vec::new(),
        nondeterministic: Vec::new(),
        external_effects: Vec::new(),
        unsupported: Vec::new(),
    };
    let mut levels = [false; 5];
    levels[1] = true; // L2 — исполнение функций/операторов — всегда
    {
        let mut walk = CoverageWalk {
            cov: &mut cov,
            levels,
        };
        for f in &prog.fns {
            walk.stmts(&f.body);
        }
        levels = walk.levels;
    }
    cov.levels_used = MODEL_LEVELS
        .iter()
        .enumerate()
        .filter(|(index, _)| levels[*index])
        .map(|(_, level)| *level)
        .collect();
    cov
}

// ===========================================================================
// Лимиты ядра и запуск процессов
// ===========================================================================

#[repr(C)]
struct RLimit {
    rlim_cur: u64,
    rlim_max: u64,
}

unsafe extern "C" {
    fn setrlimit(resource: i32, rlim: *const RLimit) -> i32;
}

const RLIMIT_CPU: i32 = 0;
const RLIMIT_FSIZE: i32 = 1;
const RLIMIT_CORE: i32 = 4;
const RLIMIT_AS: i32 = 9;

/// `ENOMEM` на Linux x86-64.
const ENOMEM: i32 = 12;

fn is_enomem(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ENOMEM)
}

fn set_limit(resource: i32, value: u64) -> io::Result<()> {
    let limit = RLimit {
        rlim_cur: value,
        rlim_max: value,
    };
    // SAFETY: `setrlimit` — системный вызов Linux; указатель валиден на время
    // вызова, ресурс — известная константа, значение — неотрицательное число.
    let rc = unsafe { setrlimit(resource, &limit) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn apply_rlimits(cmd: &mut Command, memory_bytes: u64, fsize_bytes: u64, timeout_ms: u64) {
    let cpu_seconds = timeout_ms.div_ceil(1000).saturating_add(1);
    // SAFETY: в замыкании `pre_exec` допустимы только async-signal-safe
    // действия; `setrlimit` — прямой syscall, без аллокаций.
    unsafe {
        cmd.pre_exec(move || {
            set_limit(RLIMIT_CORE, 0)?;
            if memory_bytes != 0 {
                set_limit(RLIMIT_AS, memory_bytes)?;
            }
            if fsize_bytes != 0 {
                set_limit(RLIMIT_FSIZE, fsize_bytes)?;
            }
            if timeout_ms != 0 {
                set_limit(RLIMIT_CPU, cpu_seconds)?;
            }
            Ok(())
        });
    }
}

enum WaitOutcome {
    Exited(std::process::ExitStatus),
    TimedOut,
    OutputLimit,
}

/// Ожидание процесса с опросом раз в 1 мс: таймаут (kill + wait) и контроль
/// размера файлов вывода (превышение → kill + wait, `OutputLimit`).
fn wait_with_limits(
    child: &mut Child,
    timeout_ms: u64,
    max_output_bytes: u64,
    out_path: &Path,
    err_path: &Path,
) -> Result<WaitOutcome, String> {
    let started = Instant::now();
    loop {
        match child
            .try_wait()
            .map_err(|e| format!("ожидание процесса: {e}"))?
        {
            Some(status) => return Ok(WaitOutcome::Exited(status)),
            None => {
                if max_output_bytes != 0 {
                    let out_len = fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);
                    let err_len = fs::metadata(err_path).map(|m| m.len()).unwrap_or(0);
                    if out_len > max_output_bytes || err_len > max_output_bytes {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Ok(WaitOutcome::OutputLimit);
                    }
                }
                if timeout_ms != 0 && started.elapsed() >= Duration::from_millis(timeout_ms) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(WaitOutcome::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

fn read_capped(path: &Path, cap: u64) -> Vec<u8> {
    let bytes = fs::read(path).unwrap_or_default();
    if cap != 0 && bytes.len() as u64 > cap {
        bytes[..cap as usize].to_vec()
    } else {
        bytes
    }
}

/// Запустить ELF с лимитами (общий движок верификатора и `sldiff`):
/// stdin — null, stdout/stderr — файлы `run.out`/`run.err` в `workdir`,
/// `env_clear()`, `current_dir(workdir)`, `argv[0] = "prog"` (как в модели),
/// без аргументов; `setrlimit` (RLIMIT_AS/CORE/CPU/FSIZE) в `pre_exec`;
/// опрос раз в 1 мс на таймаут и превышение размера вывода. Возвращает
/// `RunOutcome` с обрезанным до лимита выводом; процесс всегда reap-ается
/// (`kill` + `wait`), зомби не остаются.
///
/// Эквивалентна `run_elf_io_limited(exe, workdir, &[], &[], limits)` — прежнее
/// поведение путей `--llm --verify` и `sldiff` сохранено побайтово.
pub fn run_elf_limited(
    exe: &Path,
    workdir: &Path,
    limits: &RunLimits,
) -> Result<RunOutcome, String> {
    run_elf_io_limited(exe, workdir, &[], &[], limits)
}

/// Запустить ELF с лимитами, произвольными `argv` и `stdin` (этап 63, общий
/// движок `slcmp`). `argv` — данные для `argv[1..]`; `argv[0]` всегда
/// `"prog"` (как в модели `run_model_limited`: `sys.argc` = `1 + argv.len()`,
/// `sys.argv 0` = `"prog"`). Строка с NUL внутри `argv` отвергается до
/// создания файлов и `spawn`. При пустом `stdin_bytes` stdin — `Stdio::null()`
/// (лишний файл в `workdir` не создаётся); при непустом байты пишутся в
/// `workdir/run.stdin`, и этот файл передаётся как stdin (не pipe — нет
/// deadlock на длинном вводе). Остальные механизмы (`env_clear`,
/// `current_dir(workdir)`, `RLIMIT_AS/CORE/CPU/FSIZE`, таймаут с `kill`+`wait`,
/// лимит вывода `run.out`/`run.err`) общие с `run_elf_limited`.
pub fn run_elf_io_limited(
    exe: &Path,
    workdir: &Path,
    argv: &[String],
    stdin_bytes: &[u8],
    limits: &RunLimits,
) -> Result<RunOutcome, String> {
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err("аргумент argv содержит NUL байт".to_string());
    }
    let out_path = workdir.join("run.out");
    let err_path = workdir.join("run.err");
    let out_file = File::create(&out_path).map_err(|e| format!("создание файла вывода: {e}"))?;
    let err_file = File::create(&err_path).map_err(|e| format!("создание файла ошибок: {e}"))?;
    let stdin_file = if stdin_bytes.is_empty() {
        None
    } else {
        let stdin_path = workdir.join("run.stdin");
        fs::write(&stdin_path, stdin_bytes).map_err(|e| format!("запись run.stdin: {e}"))?;
        Some(File::open(&stdin_path).map_err(|e| format!("открытие run.stdin: {e}"))?)
    };
    let fsize = if limits.max_output_bytes != 0 {
        limits.max_output_bytes.saturating_add(4096)
    } else {
        0
    };
    let mut cmd = Command::new(exe);
    cmd.stdin(match stdin_file {
        Some(file) => Stdio::from(file),
        None => Stdio::null(),
    })
    .stdout(Stdio::from(out_file))
    .stderr(Stdio::from(err_file))
    .current_dir(workdir)
    .env_clear();
    cmd.arg0("prog");
    cmd.args(argv);
    apply_rlimits(&mut cmd, limits.memory_bytes, fsize, limits.timeout_ms);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) if limits.memory_bytes != 0 && is_enomem(&error) => {
            return Ok(RunOutcome {
                verdict: Verdict::MemoryLimit,
                stdout: Vec::new(),
                stderr: Vec::new(),
            });
        }
        Err(error) => return Err(format!("запуск `{}`: {error}", exe.display())),
    };
    let waited = wait_with_limits(
        &mut child,
        limits.timeout_ms,
        limits.max_output_bytes,
        &out_path,
        &err_path,
    )?;
    let verdict = match waited {
        WaitOutcome::TimedOut => Verdict::Timeout,
        WaitOutcome::OutputLimit => Verdict::OutputLimit,
        WaitOutcome::Exited(status) => match status.code() {
            Some(code) => Verdict::Exit(code),
            None => {
                let signal = status.signal().unwrap_or(-1);
                if limits.max_output_bytes != 0 && signal == 25 {
                    // SIGXFSZ: вывод упёрся в RLIMIT_FSIZE.
                    Verdict::OutputLimit
                } else if limits.timeout_ms != 0 && signal == 24 {
                    // SIGXCPU: сработал страховочный RLIMIT_CPU.
                    Verdict::Timeout
                } else if limits.memory_bytes != 0 && matches!(signal, 6 | 9 | 11) {
                    // Под RLIMIT_AS статический ELF без malloc падает на
                    // отображении/доступе к памяти — считаем лимитом памяти.
                    Verdict::MemoryLimit
                } else {
                    Verdict::Signal(signal)
                }
            }
        },
    };
    let stdout = read_capped(&out_path, limits.max_output_bytes);
    let stderr = read_capped(&err_path, limits.max_output_bytes);
    Ok(RunOutcome {
        verdict,
        stdout,
        stderr,
    })
}

/// Тонкая обёртка `interp::run_program` с лимитами шагов и вывода.
pub fn run_model_limited(
    prog: &Program,
    max_steps: u64,
    max_output_bytes: u64,
    args: &[String],
) -> RunResult {
    let mut opts = ModelOptions::new(max_steps).with_max_output_bytes(max_output_bytes);
    opts.args = args.to_vec();
    interp::run_program(prog, opts)
}

/// Нормализовать исход модели (`Exit`/`Trap`) в `RunOutcome`; прочие исходы —
/// ошибки модели с прежними текстами `sldiff`.
pub fn outcome_to_run(result: &RunResult) -> Result<RunOutcome, String> {
    let verdict = match &result.outcome {
        Outcome::Exit(code) => Verdict::Exit(*code),
        Outcome::Trap(_) => Verdict::Signal(8), // SIGFPE
        Outcome::StepLimit => return Err("модель: превышен лимит шагов".to_string()),
        Outcome::OutputLimit => return Err("модель: превышен лимит вывода".to_string()),
        Outcome::Unsupported(m) => return Err(format!("модель: вне эталонной модели: {m}")),
        Outcome::Undefined(m) => return Err(format!("модель: неопределённый исход: {m}")),
    };
    Ok(RunOutcome {
        verdict,
        stdout: result.stdout.clone(),
        stderr: result.stderr.clone(),
    })
}

// ===========================================================================
// Отчёт верификации (схема 1)
// ===========================================================================

struct ModelSection {
    status: &'static str,
    outcome: Option<&'static str>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    steps: u64,
}

impl ModelSection {
    fn not_run() -> Self {
        Self {
            status: "not_run",
            outcome: None,
            exit_code: None,
            signal: None,
            steps: 0,
        }
    }

    fn failed(status: &'static str, steps: u64) -> Self {
        Self {
            status,
            outcome: None,
            exit_code: None,
            signal: None,
            steps,
        }
    }
}

struct NativeErrorSection {
    exit_code: Option<i32>,
    signal: Option<i32>,
    preview: String,
}

struct NativeSection {
    status: &'static str,
    outcome: Option<&'static str>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    error: Option<NativeErrorSection>,
}

impl NativeSection {
    fn not_run() -> Self {
        Self {
            status: "not_run",
            outcome: None,
            exit_code: None,
            signal: None,
            error: None,
        }
    }

    fn simple(status: &'static str) -> Self {
        Self {
            status,
            outcome: None,
            exit_code: None,
            signal: None,
            error: None,
        }
    }

    fn from_run(outcome: &RunOutcome) -> Self {
        match outcome.verdict {
            Verdict::Exit(code) => Self {
                status: "completed",
                outcome: Some("exit"),
                exit_code: Some(code),
                signal: None,
                error: None,
            },
            Verdict::Signal(signal) => Self {
                status: "signal",
                outcome: Some("signal"),
                exit_code: None,
                signal: Some(signal),
                error: None,
            },
            Verdict::Timeout => Self::simple("timeout"),
            Verdict::MemoryLimit => Self::simple("memory_limit"),
            Verdict::OutputLimit => Self::simple("output_limit"),
        }
    }
}

struct ReproSection {
    dir: String,
    source: String,
    report: String,
    command: String,
    error: Option<String>,
}

struct State {
    status: &'static str,
    reason: Option<&'static str>,
    file: String,
    policy_execute: bool,
    limits: VerifyLimits,
    coverage: Coverage,
    model: ModelSection,
    native: NativeSection,
    comparison: Comparison,
    diagnostics: Vec<Diagnostic>,
    repro: Option<ReproSection>,
    native_participated: bool,
}

impl State {
    fn new(file: String, limits: &VerifyLimits, policy: ExecutePolicy) -> Self {
        Self {
            status: "error",
            reason: None,
            file,
            policy_execute: policy.allow_exec,
            limits: limits.clone(),
            coverage: Coverage::empty(),
            model: ModelSection::not_run(),
            native: NativeSection::not_run(),
            comparison: Comparison::not_compared("not_run"),
            diagnostics: Vec::new(),
            repro: None,
            native_participated: false,
        }
    }

    fn json(&self) -> String {
        let mut out = String::new();
        out.push('{');
        let _ = write!(
            out,
            "\"schema_version\":{},\"kind\":\"verification\",\"spec_version\":{},\"compiler_version\":\"{}\",",
            VERIFY_SCHEMA_VERSION,
            crate::spec::SPEC_VERSION,
            env!("CARGO_PKG_VERSION")
        );
        let _ = write!(
            out,
            "\"status\":\"{}\",\"reason\":{},",
            self.status,
            match self.reason {
                Some(reason) => format!("\"{reason}\""),
                None => "null".to_string(),
            }
        );
        let _ = write!(out, "\"file\":\"{}\",", escape_json(&self.file));
        let _ = write!(
            out,
            "\"policy\":{{\"execute\":{},\"flag\":\"--allow-exec\",\"default\":\"deny\"}},",
            self.policy_execute
        );
        let _ = write!(out, "\"limits\":{},", self.limits_json());
        let _ = write!(out, "\"coverage\":{},", self.coverage_json());
        let _ = write!(out, "\"model\":{},", self.model_json());
        let _ = write!(out, "\"native\":{},", self.native_json());
        let _ = write!(out, "\"comparison\":{},", self.comparison_json());
        let _ = write!(
            out,
            "\"diagnostics\":[{}],",
            render_diagnostics(&self.diagnostics)
        );
        let _ = write!(out, "\"repro\":{}", self.repro_json());
        out.push('}');
        out
    }

    fn limits_json(&self) -> String {
        format!(
            "{{\"source_bytes\":{MAX_SOURCE_BYTES},\"compile_timeout_ms\":{},\"compile_memory_bytes\":{},\"run_timeout_ms\":{},\"run_memory_bytes\":{},\"model_max_steps\":{},\"model_max_output_bytes\":{},\"model_memory_bytes\":{}}}",
            self.limits.compile_timeout_ms,
            self.limits.compile_memory_bytes,
            self.limits.run_timeout_ms,
            self.limits.run_memory_bytes,
            self.limits.max_steps,
            self.limits.max_output_bytes,
            memory::MAX_MEMORY
        )
    }

    fn coverage_json(&self) -> String {
        let operations = self
            .coverage
            .operations
            .iter()
            .map(|op| format!("\"{}\"", escape_json(op)))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"model_levels\":{},\"generator_levels\":{},\"levels_used\":{},\"operations\":[{}],\"nondeterministic\":{},\"external_effects\":{},\"unsupported\":{}}}",
            string_array(MODEL_LEVELS),
            string_array(GENERATOR_LEVELS),
            string_array(&self.coverage.levels_used),
            operations,
            sites_json(&self.coverage.nondeterministic),
            sites_json(&self.coverage.external_effects),
            sites_json(&self.coverage.unsupported)
        )
    }

    fn model_json(&self) -> String {
        format!(
            "{{\"status\":\"{}\",\"outcome\":{},\"exit_code\":{},\"signal\":{},\"steps\":{}}}",
            self.model.status,
            opt_str(self.model.outcome),
            opt_i32(self.model.exit_code),
            opt_i32(self.model.signal),
            self.model.steps
        )
    }

    fn native_json(&self) -> String {
        let mut out = format!(
            "{{\"status\":\"{}\",\"outcome\":{},\"exit_code\":{},\"signal\":{}",
            self.native.status,
            opt_str(self.native.outcome),
            opt_i32(self.native.exit_code),
            opt_i32(self.native.signal)
        );
        if let Some(error) = &self.native.error {
            let _ = write!(
                out,
                ",\"error\":{{\"exit_code\":{},\"signal\":{},\"preview\":\"{}\"}}",
                opt_i32(error.exit_code),
                opt_i32(error.signal),
                escape_json(&error.preview)
            );
        }
        out.push('}');
        out
    }

    fn comparison_json(&self) -> String {
        let mut observables: Vec<String> = Vec::new();
        for obs in &self.comparison.observables {
            let mut item = format!("{{\"name\":\"{}\",\"status\":\"{}\"", obs.name, obs.status);
            match obs.name {
                "exit_status" => {
                    let _ = write!(
                        item,
                        ",\"model\":{},\"native\":{}",
                        opt_str(obs.model.as_deref()),
                        opt_str(obs.native.as_deref())
                    );
                }
                _ => {
                    let _ = write!(
                        item,
                        ",\"model_bytes\":{},\"native_bytes\":{}",
                        obs.model_bytes, obs.native_bytes
                    );
                }
            }
            if let Some(reason) = obs.reason {
                let _ = write!(item, ",\"reason\":\"{reason}\"");
            }
            item.push('}');
            observables.push(item);
        }
        observables
            .push("{\"name\":\"memory_effects\",\"status\":\"not_compared\",\"reason\":\"not_observable\"}".to_string());
        let differences = self
            .comparison
            .differences
            .iter()
            .map(render_difference)
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"full_equivalence\":false,\"scope\":[\"exit_status\",\"stdout\",\"stderr\"],\"observables\":[{}],\"differences\":[{}]}}",
            observables.join(","),
            differences
        )
    }

    fn repro_json(&self) -> String {
        match &self.repro {
            None => "null".to_string(),
            Some(repro) => {
                let mut out = format!(
                    "{{\"dir\":\"{}\",\"source\":\"{}\",\"report\":\"{}\",\"command\":\"{}\"",
                    escape_json(&repro.dir),
                    escape_json(&repro.source),
                    escape_json(&repro.report),
                    escape_json(&repro.command)
                );
                if let Some(error) = &repro.error {
                    let _ = write!(out, ",\"error\":\"{}\"", escape_json(error));
                }
                out.push('}');
                out
            }
        }
    }

    /// Записать repro (по явному каталогу, только при участии натива и
    /// статусе mismatch/timeout/limit), отрисовать JSON и вернуть код.
    fn finish(mut self, input: &Path, repro_dir: Option<&Path>) -> (String, i32) {
        if let Some(dir) = repro_dir {
            if self.native_participated && matches!(self.status, "mismatch" | "timeout" | "limit") {
                self.repro = Some(self.write_repro(input, dir));
            }
        }
        let code = if self.status == "verified" { 0 } else { 1 };
        (self.json(), code)
    }

    fn write_repro(&self, input: &Path, dir: &Path) -> ReproSection {
        let dir_text = dir.to_string_lossy().into_owned();
        let stem = safe_stem(input);
        let source_path = dir.join(format!("{stem}.sl"));
        let report_path = dir.join(format!("{stem}.report.txt"));
        let command = format!(
            "sandyc --llm --verify {} --allow-exec",
            source_path.display()
        );
        let mut section = ReproSection {
            dir: dir_text,
            source: source_path.to_string_lossy().into_owned(),
            report: report_path.to_string_lossy().into_owned(),
            command,
            error: None,
        };
        if let Err(error) = fs::create_dir_all(dir) {
            section.error = Some(format!("не удалось создать каталог repro: {error}"));
            return section;
        }
        let source_bytes = fs::read(input).unwrap_or_default();
        match write_new(dir, &format!("{stem}.sl"), &source_bytes) {
            Ok(path) => section.source = path.to_string_lossy().into_owned(),
            Err(error) => {
                section.error = Some(format!("не удалось записать исходник repro: {error}"));
                return section;
            }
        }
        let report = self.repro_report_text(input);
        match write_new(dir, &format!("{stem}.report.txt"), report.as_bytes()) {
            Ok(path) => section.report = path.to_string_lossy().into_owned(),
            Err(error) => {
                section.error = Some(format!("не удалось записать отчёт repro: {error}"));
            }
        }
        section
    }

    fn repro_report_text(&self, input: &Path) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "source: {}", input.display());
        let _ = writeln!(out, "compiler: sandyc {}", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(out, "status: {}", self.status);
        let _ = writeln!(out, "reason: {}", self.reason.unwrap_or("-"));
        let _ = writeln!(out, "differences:");
        if self.comparison.differences.is_empty() {
            let _ = writeln!(out, "  - (нет)");
        }
        for diff in &self.comparison.differences {
            let _ = writeln!(
                out,
                "  - observable={} kind={} offset={} line={} column={} model={} native={}",
                diff.observable,
                diff.kind,
                diff.offset
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                diff.line
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                diff.column
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                diff_summary(diff.model.as_ref()),
                diff_summary(diff.native.as_ref())
            );
        }
        let _ = writeln!(
            out,
            "limits: source_bytes={} compile_timeout_ms={} compile_memory_bytes={} run_timeout_ms={} run_memory_bytes={} model_max_steps={} model_max_output_bytes={} model_memory_bytes={}",
            MAX_SOURCE_BYTES,
            self.limits.compile_timeout_ms,
            self.limits.compile_memory_bytes,
            self.limits.run_timeout_ms,
            self.limits.run_memory_bytes,
            self.limits.max_steps,
            self.limits.max_output_bytes,
            memory::MAX_MEMORY
        );
        out
    }
}

fn diff_summary(value: Option<&DiffValue>) -> String {
    match value {
        None => "null".to_string(),
        Some(DiffValue::Text(text)) => text.clone(),
        Some(DiffValue::Number(number)) => number.to_string(),
    }
}

fn render_difference(diff: &Difference) -> String {
    let opt_num = |value: Option<usize>| match value {
        Some(number) => number.to_string(),
        None => "null".to_string(),
    };
    let diff_value = |value: Option<&DiffValue>| match value {
        None => "null".to_string(),
        Some(DiffValue::Text(text)) => format!("\"{}\"", escape_json(text)),
        Some(DiffValue::Number(number)) => number.to_string(),
    };
    let opt_preview = |value: Option<&String>| match value {
        None => "null".to_string(),
        Some(text) => format!("\"{}\"", escape_json(text)),
    };
    format!(
        "{{\"observable\":\"{}\",\"kind\":\"{}\",\"offset\":{},\"line\":{},\"column\":{},\"model\":{},\"native\":{},\"model_preview\":{},\"native_preview\":{}}}",
        diff.observable,
        diff.kind,
        opt_num(diff.offset),
        opt_num(diff.line),
        opt_num(diff.column),
        diff_value(diff.model.as_ref()),
        diff_value(diff.native.as_ref()),
        opt_preview(diff.model_preview.as_ref()),
        opt_preview(diff.native_preview.as_ref())
    )
}

fn string_array(items: &[&str]) -> String {
    let joined = items
        .iter()
        .map(|item| format!("\"{}\"", escape_json(item)))
        .collect::<Vec<_>>()
        .join(",");
    format!("[{joined}]")
}

fn sites_json(sites: &[Site]) -> String {
    let joined = sites
        .iter()
        .map(|site| {
            format!(
                "{{\"operation\":\"{}\",\"line\":{},\"column\":{}}}",
                escape_json(&site.operation),
                site.line,
                site.column
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("[{joined}]")
}

fn opt_str(value: Option<&str>) -> String {
    match value {
        Some(text) => format!("\"{}\"", escape_json(text)),
        None => "null".to_string(),
    }
}

fn opt_i32(value: Option<i32>) -> String {
    match value {
        Some(number) => number.to_string(),
        None => "null".to_string(),
    }
}

// ===========================================================================
// Компиляция нативного ELF в дочернем процессе
// ===========================================================================

enum CompileResult {
    Ok,
    Timeout,
    MemoryLimit,
    Failed(NativeErrorSection),
}

/// Минимальное окружение дочернего компилятора: `env_clear()` плюс PATH/HOME
/// и пути инструментов, иначе `sandyc` не найдёт `nasm`/`ld`.
fn minimal_compiler_env(cmd: &mut Command) {
    cmd.env_clear();
    let path = std::env::var("PATH").unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            "/usr/local/bin:/usr/bin:/bin".to_string()
        } else {
            format!("/usr/local/bin:/usr/bin:/bin:{home}/.local/bin")
        }
    });
    cmd.env("PATH", path);
    if let Ok(home) = std::env::var("HOME") {
        cmd.env("HOME", home);
    }
    for key in ["SANDY_NASM", "SANDY_LD"] {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
}

fn truncate_preview(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.to_string()
    } else {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &text[..end])
    }
}

fn compile_native(
    program_path: &Path,
    exe_path: &Path,
    workdir: &Path,
    limits: &VerifyLimits,
) -> CompileResult {
    let out_path = workdir.join("compile.out");
    let err_path = workdir.join("compile.err");
    let out_file = match File::create(&out_path) {
        Ok(file) => file,
        Err(error) => {
            return CompileResult::Failed(NativeErrorSection {
                exit_code: None,
                signal: None,
                preview: format!("создание файла вывода компилятора: {error}"),
            });
        }
    };
    let err_file = match File::create(&err_path) {
        Ok(file) => file,
        Err(error) => {
            return CompileResult::Failed(NativeErrorSection {
                exit_code: None,
                signal: None,
                preview: format!("создание файла ошибок компилятора: {error}"),
            });
        }
    };
    let compiler = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            return CompileResult::Failed(NativeErrorSection {
                exit_code: None,
                signal: None,
                preview: format!("не удалось определить путь sandyc: {error}"),
            });
        }
    };
    let mut cmd = Command::new(&compiler);
    minimal_compiler_env(&mut cmd);
    cmd.arg("--llm")
        .arg("-o")
        .arg(exe_path)
        .arg(program_path)
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    apply_rlimits(
        &mut cmd,
        limits.compile_memory_bytes,
        COMPILE_FSIZE_LIMIT,
        limits.compile_timeout_ms,
    );
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) if is_enomem(&error) => return CompileResult::MemoryLimit,
        Err(error) => {
            return CompileResult::Failed(NativeErrorSection {
                exit_code: None,
                signal: None,
                preview: format!("не удалось запустить компилятор: {error}"),
            });
        }
    };
    let waited = match wait_with_limits(
        &mut child,
        limits.compile_timeout_ms,
        0,
        &out_path,
        &err_path,
    ) {
        Ok(waited) => waited,
        Err(error) => {
            return CompileResult::Failed(NativeErrorSection {
                exit_code: None,
                signal: None,
                preview: truncate_preview(&error, NATIVE_ERROR_PREVIEW_LIMIT),
            });
        }
    };
    match waited {
        WaitOutcome::TimedOut => CompileResult::Timeout,
        WaitOutcome::OutputLimit => CompileResult::MemoryLimit,
        WaitOutcome::Exited(status) => {
            if status.success() {
                if exe_path.is_file() {
                    CompileResult::Ok
                } else {
                    CompileResult::Failed(NativeErrorSection {
                        exit_code: None,
                        signal: None,
                        preview: "компилятор завершился успешно, но ELF не создан".to_string(),
                    })
                }
            } else {
                let signal = status.signal();
                let exit_code = status.code();
                let stderr = String::from_utf8_lossy(&read_capped(
                    &err_path,
                    NATIVE_ERROR_PREVIEW_LIMIT as u64 * 8,
                ))
                .into_owned();
                let stdout = String::from_utf8_lossy(&read_capped(
                    &out_path,
                    NATIVE_ERROR_PREVIEW_LIMIT as u64 * 8,
                ))
                .into_owned();
                // Временные пути не должны попадать в отчёт (детерминизм).
                let workdir_text = workdir.to_string_lossy();
                let sanitize = |text: &str| text.replace(workdir_text.as_ref(), "<temp>");
                // Под RLIMIT_AS динамически слинкованный компилятор может
                // упасть в ld.so (код 127) или получить сигнал — это лимит
                // памяти, а не ошибка исходника.
                let loader_failure = signal.is_some()
                    || (exit_code == Some(127))
                    || stderr.contains("error while loading shared libraries")
                    || stderr.contains("failed to map")
                    || stderr.contains("cannot map");
                if limits.compile_memory_bytes != 0 && loader_failure {
                    return CompileResult::MemoryLimit;
                }
                let preview_src = if !stderr.is_empty() {
                    sanitize(&stderr)
                } else {
                    sanitize(&stdout)
                };
                CompileResult::Failed(NativeErrorSection {
                    exit_code,
                    signal,
                    preview: truncate_preview(&preview_src, NATIVE_ERROR_PREVIEW_LIMIT),
                })
            }
        }
    }
}

// ===========================================================================
// Оркестрация `sandyc --llm --verify`
// ===========================================================================

fn front_end(path: &Path) -> Result<(Program, Vec<frontend::SourceFile>), Vec<Diagnostic>> {
    let (mut program, files) = frontend::load_module(path)?;
    if let Err(mut errors) = crate::consts::resolve(&mut program) {
        frontend::annotate_origin(&mut errors, &files);
        return Err(errors);
    }
    if let Err(mut errors) = sema::check(&program) {
        frontend::annotate_origin(&mut errors, &files);
        return Err(errors);
    }
    crate::scope::resolve(&mut program);
    Ok((program, files))
}

/// Скопировать файл входа и импортированные модули в приватный временный
/// каталог, сохранив относительную структуру путей (чтобы `import` работал
/// при нативной сборке). Для программы без импортов — прежний `program.sl`.
fn stage_sources(
    input: &Path,
    src: &str,
    files: &[frontend::SourceFile],
    temp_root: &Path,
) -> Result<PathBuf, String> {
    let program_path = temp_root.join("program.sl");
    if files.len() <= 1 {
        fs::write(&program_path, src.as_bytes()).map_err(|e| e.to_string())?;
        return Ok(program_path);
    }
    let mut canonical: Vec<PathBuf> = Vec::with_capacity(files.len());
    for file in files {
        let resolved = fs::canonicalize(&file.path).map_err(|e| e.to_string())?;
        canonical.push(resolved);
    }
    let mut common = canonical
        .first()
        .and_then(|p| p.parent())
        .unwrap_or_else(|| Path::new("/"))
        .to_path_buf();
    for path in &canonical {
        let dir = path.parent().unwrap_or_else(|| Path::new("/"));
        while !dir.starts_with(&common) {
            if !common.pop() {
                break;
            }
        }
    }
    let mirror = temp_root.join("mirror");
    let mut entry_copy = program_path;
    for (index, path) in canonical.iter().enumerate() {
        let rel = path.strip_prefix(&common).unwrap_or(path);
        let dest = mirror.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        fs::write(&dest, bytes).map_err(|e| e.to_string())?;
        if index == 0 {
            entry_copy = dest;
        }
    }
    let _ = input;
    Ok(entry_copy)
}

/// Выполнить верификацию и вернуть `(json, код возврата)`.
pub fn run_verify(
    input: &Path,
    limits: &VerifyLimits,
    policy: ExecutePolicy,
    repro_dir: Option<&Path>,
) -> (String, i32) {
    let file = input.to_string_lossy().into_owned();
    let mut state = State::new(file, limits, policy);

    // 1. Чтение входа с жёстким лимитом 2 МиБ.
    let src = match read_source_limited(input) {
        Ok(src) => src,
        Err(diagnostic) => {
            let reason =
                if diagnostic.details.get("reason").map(String::as_str) == Some("too_large") {
                    "source_too_large"
                } else {
                    "io_error"
                };
            state.status = "error";
            state.reason = Some(reason);
            state.comparison = Comparison::not_compared(reason);
            state.diagnostics = vec![diagnostic];
            return state.finish(input, repro_dir);
        }
    };

    // 2. Front-end в текущем процессе (артефакты не создаются).
    let (program, source_files) = match front_end(input) {
        Ok(pair) => pair,
        Err(diagnostics) => {
            state.status = "error";
            state.reason = Some("compile_error");
            state.comparison = Comparison::not_compared("compile_error");
            state.diagnostics = diagnostics;
            return state.finish(input, repro_dir);
        }
    };

    // 3. Покрытие модели: недетерминизм и внешние эффекты отсекаются до запуска.
    state.coverage = collect_coverage(&program);
    if !state.coverage.nondeterministic.is_empty() {
        state.status = "nondeterministic";
        state.reason = Some("nondeterministic_operation");
        state.comparison = Comparison::not_compared("nondeterministic_operation");
        return state.finish(input, repro_dir);
    }
    if !state.coverage.external_effects.is_empty() {
        state.status = "nondeterministic";
        state.reason = Some("external_effect_operation");
        state.comparison = Comparison::not_compared("external_effect_operation");
        return state.finish(input, repro_dir);
    }

    // 4. Эталонная модель L1–L5 с лимитами шагов и вывода.
    let result = run_model_limited(&program, limits.max_steps, limits.max_output_bytes, &[]);
    let model_outcome = match &result.outcome {
        Outcome::Exit(code) => {
            state.model = ModelSection {
                status: "completed",
                outcome: Some("exit"),
                exit_code: Some(*code),
                signal: None,
                steps: result.steps,
            };
            RunOutcome {
                verdict: Verdict::Exit(*code),
                stdout: result.stdout.clone(),
                stderr: result.stderr.clone(),
            }
        }
        Outcome::Trap(_) => {
            state.model = ModelSection {
                status: "trap",
                outcome: Some("trap"),
                exit_code: None,
                signal: Some(8),
                steps: result.steps,
            };
            RunOutcome {
                verdict: Verdict::Signal(8),
                stdout: result.stdout.clone(),
                stderr: result.stderr.clone(),
            }
        }
        Outcome::Unsupported(_) => {
            state.status = "unsupported";
            state.reason = Some("model_unsupported");
            state.model = ModelSection::failed("unsupported", result.steps);
            state.comparison = Comparison::not_compared("model_unsupported");
            return state.finish(input, repro_dir);
        }
        Outcome::Undefined(_) => {
            state.status = "unsupported";
            state.reason = Some("model_undefined");
            state.model = ModelSection::failed("undefined", result.steps);
            state.comparison = Comparison::not_compared("model_undefined");
            return state.finish(input, repro_dir);
        }
        Outcome::StepLimit => {
            state.status = "limit";
            state.reason = Some("model_step_limit");
            state.model = ModelSection::failed("step_limit", result.steps);
            state.comparison = Comparison::not_compared("model_step_limit");
            return state.finish(input, repro_dir);
        }
        Outcome::OutputLimit => {
            state.status = "limit";
            state.reason = Some("model_output_limit");
            state.model = ModelSection::failed("output_limit", result.steps);
            state.comparison = Comparison::not_compared("model_output_limit");
            return state.finish(input, repro_dir);
        }
    };

    // 5. Политика исполнения: без --allow-exec натив не компилируется/не бежит.
    if !policy.allow_exec {
        state.status = "denied";
        state.reason = Some("execution_denied");
        state.native = NativeSection::not_run();
        state.comparison = Comparison::not_compared("execution_denied");
        return state.finish(input, repro_dir);
    }

    // 6. Сборка нативного ELF в приватном временном каталоге.
    let temp = match TempDir::new() {
        Ok(temp) => temp,
        Err(error) => {
            state.status = "error";
            state.reason = Some("io_error");
            state.comparison = Comparison::not_compared("io_error");
            state.diagnostics = vec![
                Diagnostic::new(
                    DiagnosticCode::Io,
                    Stage::Io,
                    None,
                    format!("не удалось создать временный каталог: {error}"),
                )
                .with_detail("operation", "write")
                .with_detail("reason", "io_error"),
            ];
            return state.finish(input, repro_dir);
        }
    };
    let program_path = match stage_sources(input, &src, &source_files, temp.path()) {
        Ok(path) => path,
        Err(error) => {
            state.status = "error";
            state.reason = Some("io_error");
            state.comparison = Comparison::not_compared("io_error");
            state.diagnostics = vec![
                Diagnostic::new(
                    DiagnosticCode::Io,
                    Stage::Io,
                    None,
                    format!("не удалось записать исходник во временный каталог: {error}"),
                )
                .with_detail("operation", "write")
                .with_detail("reason", "io_error"),
            ];
            return state.finish(input, repro_dir);
        }
    };
    let exe_path = temp.path().join("prog");
    state.native_participated = true;
    match compile_native(&program_path, &exe_path, temp.path(), limits) {
        CompileResult::Ok => {}
        CompileResult::Timeout => {
            state.status = "timeout";
            state.reason = Some("compile_timeout");
            state.native = NativeSection::simple("compile_timeout");
            state.comparison = Comparison::not_compared("compile_timeout");
            return state.finish(input, repro_dir);
        }
        CompileResult::MemoryLimit => {
            state.status = "limit";
            state.reason = Some("compile_memory_limit");
            state.native = NativeSection::simple("compile_memory_limit");
            state.comparison = Comparison::not_compared("compile_memory_limit");
            return state.finish(input, repro_dir);
        }
        CompileResult::Failed(error) => {
            state.status = "error";
            state.reason = Some("compile_failed");
            state.native = NativeSection {
                status: "compile_error",
                outcome: None,
                exit_code: None,
                signal: None,
                error: Some(error),
            };
            state.comparison = Comparison::not_compared("compile_failed");
            return state.finish(input, repro_dir);
        }
    }

    // 7. Запуск нативного ELF под лимитами.
    let run_limits = RunLimits {
        timeout_ms: limits.run_timeout_ms,
        memory_bytes: limits.run_memory_bytes,
        max_output_bytes: limits.max_output_bytes,
    };
    let native_outcome = match run_elf_limited(&exe_path, temp.path(), &run_limits) {
        Ok(outcome) => outcome,
        Err(error) => {
            state.status = "error";
            state.reason = Some("io_error");
            state.comparison = Comparison::not_compared("io_error");
            state.native = NativeSection::not_run();
            state.diagnostics = vec![
                Diagnostic::new(DiagnosticCode::Io, Stage::Io, None, error)
                    .with_detail("operation", "run")
                    .with_detail("reason", "io_error"),
            ];
            return state.finish(input, repro_dir);
        }
    };
    state.native = NativeSection::from_run(&native_outcome);
    state.comparison = compare_observables(&model_outcome, &native_outcome);

    // 8. Статус по исходу натива и результату сравнения.
    match native_outcome.verdict {
        Verdict::Timeout => {
            state.status = "timeout";
            state.reason = Some("native_timeout");
        }
        Verdict::MemoryLimit => {
            state.status = "limit";
            state.reason = Some("native_memory_limit");
        }
        Verdict::OutputLimit => {
            state.status = "limit";
            state.reason = Some("native_output_limit");
        }
        Verdict::Exit(_) | Verdict::Signal(_) => {
            if state.comparison.equal && state.comparison.all_matched() {
                state.status = "verified";
                state.reason = None;
            } else {
                state.status = "mismatch";
                let mismatched = state.comparison.mismatched_names();
                state.reason = Some(if mismatched.len() > 1 {
                    "multiple_mismatches"
                } else {
                    match mismatched.first().copied() {
                        Some("exit_status") => "exit_status_mismatch",
                        Some("stderr") => "stderr_mismatch",
                        _ => "stdout_mismatch",
                    }
                });
            }
        }
    }
    state.finish(input, repro_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "sandyc-verify-unit-{}-{}-{}",
                std::process::id(),
                name,
                nanos
            ));
            fs::create_dir_all(&path).expect("временный каталог");
            Temp(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn limits() -> RunLimits {
        RunLimits {
            timeout_ms: 5_000,
            memory_bytes: 0,
            max_output_bytes: 1_048_576,
        }
    }

    #[test]
    fn io_limited_rejects_nul_in_argv() {
        let dir = Temp::new("nul");
        let err = run_elf_io_limited(
            Path::new("/bin/cat"),
            &dir.0,
            &["a\0b".to_string()],
            &[],
            &limits(),
        )
        .expect_err("NUL в argv обязан дать Err");
        assert!(err.contains("NUL"), "сообщение: {err}");
        assert!(
            !dir.0.join("run.out").exists(),
            "до ошибки файлы запуска не должны создаваться"
        );
    }

    #[test]
    fn io_limited_passes_stdin_and_null_stdin() {
        if !Path::new("/bin/cat").exists() {
            return;
        }
        let dir = Temp::new("stdin");
        let outcome = run_elf_io_limited(Path::new("/bin/cat"), &dir.0, &[], b"abc\n", &limits())
            .expect("запуск cat");
        assert_eq!(outcome.verdict, Verdict::Exit(0));
        assert_eq!(outcome.stdout, b"abc\n");
        assert!(outcome.stderr.is_empty());

        let dir2 = Temp::new("null");
        let outcome2 = run_elf_io_limited(Path::new("/bin/cat"), &dir2.0, &[], &[], &limits())
            .expect("запуск cat без stdin");
        assert_eq!(outcome2.verdict, Verdict::Exit(0));
        assert!(outcome2.stdout.is_empty());
        assert!(
            !dir2.0.join("run.stdin").exists(),
            "при пустом stdin run.stdin не создаётся"
        );
    }
}
