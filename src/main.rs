//! CLI-компилятор SandyLang: `.sl` -> NASM `.asm` -> ELF64 через nasm и ld.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use sandyc::diagnostic::{Diagnostic, DiagnosticCode, Stage, render_report};
use sandyc::optnote::OptimizationNote;
use sandyc::{
    backend, consts, context, explain, frontend, ir, optreport, platform, scope, sema, spec,
    target, verify,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiagnosticsMode {
    Text,
    Json,
}

struct Options {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    asm_only: bool,
    check: bool,
    dump_spec: bool,
    context: bool,
    dump_capabilities: bool,
    token_budget: Option<u64>,
    diagnostics: DiagnosticsMode,
    verbose: bool,
    bounds_check: bool,
    no_inline: bool,
    no_vec: bool,
    opt_disable: BTreeSet<String>,
    vec_reduce: bool,
    strip: bool,
    verify: bool,
    opt_report: bool,
    explain: bool,
    allow_exec: bool,
    compile_timeout_ms: Option<u64>,
    compile_memory_bytes: Option<u64>,
    timeout_ms: Option<u64>,
    memory_bytes: Option<u64>,
    max_steps: Option<u64>,
    max_output_bytes: Option<u64>,
    repro_dir: Option<PathBuf>,
}

struct CompileReport {
    file: String,
    artifact: Option<PathBuf>,
    diagnostics: Vec<Diagnostic>,
    optimizations: Vec<OptimizationNote>,
    summary: Option<String>,
    tool_output: Vec<String>,
}

impl CompileReport {
    fn new(file: String) -> Self {
        Self {
            file,
            artifact: None,
            diagnostics: Vec::new(),
            optimizations: Vec::new(),
            summary: None,
            tool_output: Vec::new(),
        }
    }

    fn fail(&mut self, diagnostic: Diagnostic, summary: impl Into<String>) {
        self.diagnostics.push(diagnostic);
        self.summary = Some(summary.into());
    }
}

/// Справка без первой строки: заголовок собирается в [`usage_text`] из профиля
/// цели (`sandyc::target`) и версии пакета.
const USAGE_BODY: &str = "\
Использование:
  sandyc <файл.sl> [-o <исполняемый>] [-S] [-v] [--bounds-check] [--check]
  sandyc <файл.sl> [--diagnostics=text|json]
  sandyc <файл.sl> --llm [--check] [-S] [-o <исполняемый>]
  sandyc <файл.sl> --llm --verify [--allow-exec] [--repro-dir DIR]
  sandyc <файл.sl> --llm --opt-report
         [--compile-timeout-ms N] [--compile-memory-bytes N]
         [--timeout-ms N] [--memory-bytes N] [--max-steps N] [--max-output-bytes N]
  sandyc [<файл.sl>] --llm --explain
  sandyc --dump-spec
  sandyc --llm --context [<файл.sl>] [--token-budget N]
  sandyc [--llm] --dump-capabilities

Опции:
  -o <path>       имя выходного ELF-бинарника (по умолчанию — имя файла без .sl)
  -S              только сгенерировать .asm, не вызывать nasm и ld
  --check         только лексер, парсер и sema; не создавать артефакты и не
                  запускать оптимизации, nasm и ld (несовместимо с -S и -o)
  --diagnostics=text|json  формат диагностики и отчёта сборки (по умолчанию text)
  --llm           машинный режим для LLM: JSON-отчёт схемы 3, то же, что
                  --diagnostics=json; совместим с --check, -S, -o, --verify и
                  флагами оптимизаций, несовместим с --diagnostics=text
  --dump-spec     машинный манифест (spec_version 5): типы, операции с
                  категориями, коды и каталог диагностик (со stages),
                  оптимизации, грамматика, семантика, память, лимиты,
                  автовекторизация, неподдерживаемое, capabilities,
                  регистровые пулы цели (registers)
  --context       машинный контекст для LLM (схема v1): глобальный без файла или
                  глобальный + локальный по файлу; вывод всегда JSON, артефакты
                  не создаются, nasm и ld не запускаются; несовместим с
                  --dump-spec, --dump-capabilities, -o, -S, --check,
                  --bounds-check и флагами оптимизаций
  --token-budget N  бюджет токенов контекста (только с --context): целое число
                  в диапазоне 256..=200000, по умолчанию 4000
  --dump-capabilities  машинный ответ возможностей (схема v1), совпадает с
                  capabilities из --dump-spec; допустим с --llm и без него
  --opt-report    машинный отчёт об оптимизациях (схема 1, kind:
                  optimization_report, только с --llm/--diagnostics=json):
                  заметки vectorize с reason/category/strategy/span/loop_span,
                  target, summary и diagnostics схемы 3; estimated_speedup всегда
                  null; артефакты не создаются, nasm/ld не запускаются; несовместим
                  с -o, -S, --check, --dump-spec, --context, --dump-capabilities,
                  --bounds-check, --strip, --verify и -v
  --explain       объяснение оптимизаций (схема 1, kind: explain, только с
                  --llm/--diagnostics=json): без файла — каталог видов
                  оптимизаций, 12 причин и 6 ограничений цели; с файлом —
                  кандидаты автовекторизации (status/reason/category/strategy/
                  span/loop_span/affected/target_forms/alias/constraints,
                  estimated_speedup: null) и применённые сайты проходов
                  инлайна/IR; артефакты не создаются, nasm/ld не запускаются;
                  несовместим с -o, -S, --check, --dump-spec, --context,
                  --dump-capabilities, --token-budget, -v, --bounds-check,
                  --strip, --verify, --opt-report; без файла несовместим с
                  --no-inline, --no-vec, --vec-reduce
  --verify        верификация программы (только в JSON-режиме --llm или
                  --diagnostics=json): сборка ELF, сравнение с эталонной
                  моделью L1–L5 по exit_status/stdout/stderr; отчёт схемы 1
                  (kind: verification), код 0 только при status=verified;
                  нативный ELF компилируется и запускается только с --allow-exec
  --allow-exec    осознанное разрешение компилировать и запускать нативный ELF
                  в ограниченной среде (rlimit, таймаут, cwd — временный
                  каталог, env_clear, stdin null); по умолчанию исполнение
                  запрещено (status=denied); это не песочница ОС
  --compile-timeout-ms N   таймаут компиляции в верификаторе (1..=600000, по
                  умолчанию 10000)
  --compile-memory-bytes N лимит памяти компиляции (1..=8589934592, по
                  умолчанию 536870912)
  --timeout-ms N  таймаут запуска ELF (1..=600000, по умолчанию 5000)
  --memory-bytes N  лимит памяти ELF (1..=8589934592, по умолчанию 268435456)
  --max-steps N   предел шагов модели (1..=1000000000, по умолчанию 5000000)
  --max-output-bytes N  лимит вывода модели и ELF (1..=67108864, по
                  умолчанию 1048576)
  --repro-dir DIR каталог для сохранения исходника и отчёта при mismatch/
                  timeout/limit (только с --verify)
  -v              подробный вывод по этапам (только text-режим)
  --bounds-check  проверять границы всех обращений к памяти: переполнение буфера
                  даёт PANIC в stderr и код 101 вместо тихой порчи данных
  --no-inline     отключить автоинлайнинг малых функций (явные `inline fn`
                  встраиваются как раньше)
  --no-vec        отключить автовекторизацию элемент-wise циклов f64/f32
  --opt-disable <id,...>  отключить перечисленные IR-проходы (ID через
                  запятую: commutative_canonicalization, mul_add_fusion,
                  left_spine_coalescing, select_diamond,
                  loop_invariant_hoisting, latch_increment_deferral,
                  constant_folding, algebraic_simplification, copy_propagation,
                  dead_code_elimination;
                  повтор
                  флага объединяет список); только для сборки ELF/-S,
                  несовместим с --check, --verify, --opt-report, --explain,
                  --context, --dump-spec, --dump-capabilities
  --vec-reduce    разрешить реассоциацию сумм f64/f32 в редукциях (AVX);
                  меняет порядок округления float (при --no-vec/--bounds-check игнорируется)
  --strip         минимальный ELF: ld -s -z noseparate-code (без таблицы
                  символов и без раздельных страниц кода/данных); символов
                  для отладки в бинарнике не остаётся, поведение программы
                  прежнее; с -S/--check не действует (компоновки нет)
  -h, --help      эта справка (stdout, код 0 в любом режиме)
";

/// Полный текст справки: заголовок — из профиля цели и версии пакета.
fn usage_text() -> String {
    let target = target::active();
    format!(
        "sandyc — компилятор SandyLang v{} ({})\n\n{USAGE_BODY}",
        env!("CARGO_PKG_VERSION"),
        target.display()
    )
}

fn cli_diagnostic_details(
    code: DiagnosticCode,
    message: impl Into<String>,
    details: &[(&'static str, String)],
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, Stage::Cli, None, message);
    for (key, value) in details {
        diagnostic = diagnostic.with_detail(*key, value.clone());
    }
    diagnostic
}

fn parse_limit_value(
    args: &[OsString],
    index: usize,
    option: &str,
    min: u64,
    max: u64,
) -> Result<u64, Diagnostic> {
    let Some(value) = args.get(index) else {
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliUsage,
            format!("после `{option}` требуется число"),
            &[
                ("reason", "missing_value".to_string()),
                ("option", option.to_string()),
            ],
        ));
    };
    let parsed = value
        .to_str()
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|value| (min..=max).contains(value));
    match parsed {
        Some(parsed) => Ok(parsed),
        None => Err(cli_diagnostic_details(
            DiagnosticCode::CliUsage,
            format!("`{option}` ожидает целое число в диапазоне {min}..={max}"),
            &[
                ("reason", "invalid_value".to_string()),
                ("option", option.to_string()),
                ("value", value.to_string_lossy().into_owned()),
            ],
        )),
    }
}

fn parse_args(args: &[OsString]) -> Result<Options, Diagnostic> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut asm_only = false;
    let mut check = false;
    let mut dump_spec = false;
    let mut context = false;
    let mut dump_capabilities = false;
    let mut token_budget: Option<u64> = None;
    let mut diagnostics = DiagnosticsMode::Text;
    let mut text_explicit = false;
    let mut llm = false;
    let mut verbose = false;
    let mut bounds_check = false;
    let mut no_inline = false;
    let mut no_vec = false;
    let mut opt_disable: BTreeSet<String> = BTreeSet::new();
    let mut vec_reduce = false;
    let mut strip = false;
    let mut verify = false;
    let mut opt_report = false;
    let mut explain = false;
    let mut allow_exec = false;
    let mut compile_timeout_ms: Option<u64> = None;
    let mut compile_memory_bytes: Option<u64> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut max_steps: Option<u64> = None;
    let mut max_output_bytes: Option<u64> = None;
    let mut repro_dir: Option<PathBuf> = None;

    let mut index = 0;
    while index < args.len() {
        let a = &args[index];
        let Some(a_text) = a.to_str() else {
            if input.is_some() {
                return Err(cli_diagnostic_details(
                    DiagnosticCode::CliUsage,
                    "указано больше одного входного файла",
                    &[
                        ("reason", "extra_argument".to_string()),
                        ("argument", a.to_string_lossy().into_owned()),
                    ],
                ));
            }
            input = Some(PathBuf::from(a));
            index += 1;
            continue;
        };
        match a_text {
            "-h" | "--help" => {
                print!("{}", usage_text());
                std::process::exit(0);
            }
            "-S" | "--asm-only" => asm_only = true,
            "--check" => check = true,
            "--dump-spec" => dump_spec = true,
            "--context" => context = true,
            "--dump-capabilities" => dump_capabilities = true,
            "--token-budget" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "после `--token-budget` требуется число",
                        &[
                            ("reason", "missing_value".to_string()),
                            ("option", "--token-budget".to_string()),
                        ],
                    ));
                };
                let parsed = value
                    .to_str()
                    .and_then(|text| text.parse::<i64>().ok())
                    .filter(|value| {
                        (context::MIN_TOKEN_BUDGET as i64..=context::MAX_TOKEN_BUDGET as i64)
                            .contains(value)
                    });
                let Some(budget) = parsed else {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "`--token-budget` ожидает целое число в диапазоне 256..=200000",
                        &[
                            ("reason", "invalid_value".to_string()),
                            ("option", "--token-budget".to_string()),
                            ("value", value.to_string_lossy().into_owned()),
                        ],
                    ));
                };
                token_budget = Some(budget as u64);
            }
            "--llm" => llm = true,
            "--diagnostics=text" => {
                diagnostics = DiagnosticsMode::Text;
                text_explicit = true;
            }
            "--diagnostics=json" => diagnostics = DiagnosticsMode::Json,
            "--diagnostics" => {
                return Err(cli_diagnostic_details(
                    DiagnosticCode::CliUsage,
                    "после `--diagnostics=` требуется `text` или `json`",
                    &[
                        ("reason", "missing_value".to_string()),
                        ("option", "--diagnostics".to_string()),
                    ],
                ));
            }
            "-v" | "--verbose" => verbose = true,
            "--bounds-check" => bounds_check = true,
            "--no-inline" => no_inline = true,
            "--no-vec" => no_vec = true,
            "--opt-disable" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "после `--opt-disable` требуется список ID проходов через запятую",
                        &[
                            ("reason", "missing_value".to_string()),
                            ("option", "--opt-disable".to_string()),
                        ],
                    ));
                };
                let raw = value.to_string_lossy().into_owned();
                let Some(text) = value.to_str() else {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "`--opt-disable` ожидает список ID проходов через запятую",
                        &[
                            ("reason", "invalid_value".to_string()),
                            ("option", "--opt-disable".to_string()),
                            ("value", raw),
                        ],
                    ));
                };
                let parts: Vec<&str> = text.split(',').map(str::trim).collect();
                if parts.iter().any(|id| id.is_empty()) {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "`--opt-disable` ожидает непустой список ID проходов через запятую",
                        &[
                            ("reason", "invalid_value".to_string()),
                            ("option", "--opt-disable".to_string()),
                            ("value", raw),
                        ],
                    ));
                }
                for id in parts {
                    if !ir::pipeline::is_known_pass(id) {
                        return Err(cli_diagnostic_details(
                            DiagnosticCode::CliUsage,
                            format!("неизвестный IR-проход `{id}`"),
                            &[
                                ("reason", "unknown_opt_pass".to_string()),
                                ("option", "--opt-disable".to_string()),
                                ("value", id.to_string()),
                            ],
                        ));
                    }
                    opt_disable.insert(id.to_string());
                }
            }
            "--vec-reduce" => vec_reduce = true,
            "--strip" => strip = true,
            "--verify" => verify = true,
            "--opt-report" => opt_report = true,
            "--explain" => explain = true,
            "--allow-exec" => allow_exec = true,
            "--compile-timeout-ms" => {
                index += 1;
                compile_timeout_ms = Some(parse_limit_value(
                    args,
                    index,
                    "--compile-timeout-ms",
                    spec::VERIFY_COMPILE_TIMEOUT_MS_MIN,
                    spec::VERIFY_COMPILE_TIMEOUT_MS_MAX,
                )?);
            }
            "--compile-memory-bytes" => {
                index += 1;
                compile_memory_bytes = Some(parse_limit_value(
                    args,
                    index,
                    "--compile-memory-bytes",
                    spec::VERIFY_MEMORY_BYTES_MIN,
                    spec::VERIFY_MEMORY_BYTES_MAX,
                )?);
            }
            "--timeout-ms" => {
                index += 1;
                timeout_ms = Some(parse_limit_value(
                    args,
                    index,
                    "--timeout-ms",
                    spec::VERIFY_TIMEOUT_MS_MIN,
                    spec::VERIFY_TIMEOUT_MS_MAX,
                )?);
            }
            "--memory-bytes" => {
                index += 1;
                memory_bytes = Some(parse_limit_value(
                    args,
                    index,
                    "--memory-bytes",
                    spec::VERIFY_MEMORY_BYTES_MIN,
                    spec::VERIFY_MEMORY_BYTES_MAX,
                )?);
            }
            "--max-steps" => {
                index += 1;
                max_steps = Some(parse_limit_value(
                    args,
                    index,
                    "--max-steps",
                    spec::VERIFY_MAX_STEPS_MIN,
                    spec::VERIFY_MAX_STEPS_MAX,
                )?);
            }
            "--max-output-bytes" => {
                index += 1;
                max_output_bytes = Some(parse_limit_value(
                    args,
                    index,
                    "--max-output-bytes",
                    spec::VERIFY_MAX_OUTPUT_BYTES_MIN,
                    spec::VERIFY_MAX_OUTPUT_BYTES_MAX,
                )?);
            }
            "--repro-dir" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "после `--repro-dir` требуется путь",
                        &[
                            ("reason", "missing_value".to_string()),
                            ("option", "--repro-dir".to_string()),
                        ],
                    ));
                };
                repro_dir = Some(PathBuf::from(value));
            }
            "-o" | "--output" => {
                index += 1;
                let Some(path) = args.get(index) else {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "после `-o` требуется путь",
                        &[
                            ("reason", "missing_value".to_string()),
                            ("option", "-o".to_string()),
                        ],
                    ));
                };
                output = Some(PathBuf::from(path));
            }
            other if other.starts_with("--diagnostics=") => {
                return Err(cli_diagnostic_details(
                    DiagnosticCode::CliUsage,
                    "неизвестный формат диагностики: требуется `text` или `json`",
                    &[
                        ("reason", "invalid_value".to_string()),
                        ("option", "--diagnostics".to_string()),
                        ("value", other.to_string()),
                    ],
                ));
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(cli_diagnostic_details(
                    DiagnosticCode::CliUsage,
                    format!("неизвестная опция `{other}`"),
                    &[
                        ("reason", "unknown_option".to_string()),
                        ("option", other.to_string()),
                    ],
                ));
            }
            path => {
                if input.is_some() {
                    return Err(cli_diagnostic_details(
                        DiagnosticCode::CliUsage,
                        "указано больше одного входного файла",
                        &[
                            ("reason", "extra_argument".to_string()),
                            ("argument", path.to_string()),
                        ],
                    ));
                }
                input = Some(PathBuf::from(path));
            }
        }
        index += 1;
    }

    if !opt_disable.is_empty() {
        let conflict = if check {
            Some("--check")
        } else if verify {
            Some("--verify")
        } else if opt_report {
            Some("--opt-report")
        } else if explain {
            Some("--explain")
        } else if context {
            Some("--context")
        } else if dump_spec {
            Some("--dump-spec")
        } else if dump_capabilities {
            Some("--dump-capabilities")
        } else {
            None
        };
        if let Some(other) = conflict {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliConflict,
                format!("`--opt-disable` несовместим с `{other}`"),
                &[
                    ("flag", "--opt-disable".to_string()),
                    ("conflicts_with", other.to_string()),
                ],
            ));
        }
    }
    if verify {
        let json_mode = llm || diagnostics == DiagnosticsMode::Json;
        let conflict = if output.is_some() {
            Some("-o")
        } else if asm_only {
            Some("-S")
        } else if check {
            Some("--check")
        } else if dump_spec {
            Some("--dump-spec")
        } else if context {
            Some("--context")
        } else if dump_capabilities {
            Some("--dump-capabilities")
        } else if token_budget.is_some() {
            Some("--token-budget")
        } else if verbose {
            Some("-v")
        } else if bounds_check {
            Some("--bounds-check")
        } else if no_inline {
            Some("--no-inline")
        } else if no_vec {
            Some("--no-vec")
        } else if vec_reduce {
            Some("--vec-reduce")
        } else if strip {
            Some("--strip")
        } else if explain {
            Some("--explain")
        } else {
            None
        };
        if let Some(other) = conflict {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliConflict,
                format!("`--verify` несовместим с `{other}`"),
                &[
                    ("flag", "--verify".to_string()),
                    ("conflicts_with", other.to_string()),
                ],
            ));
        }
        if !json_mode {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliUsage,
                "`--verify` допустим только в JSON-режиме (`--llm` или `--diagnostics=json`)",
                &[
                    ("reason", "verify_requires_json_mode".to_string()),
                    ("option", "--verify".to_string()),
                ],
            ));
        }
    } else {
        let stray = if allow_exec {
            Some("--allow-exec")
        } else if compile_timeout_ms.is_some() {
            Some("--compile-timeout-ms")
        } else if compile_memory_bytes.is_some() {
            Some("--compile-memory-bytes")
        } else if timeout_ms.is_some() {
            Some("--timeout-ms")
        } else if memory_bytes.is_some() {
            Some("--memory-bytes")
        } else if max_steps.is_some() {
            Some("--max-steps")
        } else if max_output_bytes.is_some() {
            Some("--max-output-bytes")
        } else if repro_dir.is_some() {
            Some("--repro-dir")
        } else {
            None
        };
        if let Some(option) = stray {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliUsage,
                format!("`{option}` допустим только вместе с `--verify`"),
                &[
                    ("reason", "requires_verify".to_string()),
                    ("option", option.to_string()),
                ],
            ));
        }
    }
    if opt_report {
        let json_mode = llm || diagnostics == DiagnosticsMode::Json;
        let conflict = if output.is_some() {
            Some("-o")
        } else if asm_only {
            Some("-S")
        } else if check {
            Some("--check")
        } else if dump_spec {
            Some("--dump-spec")
        } else if context {
            Some("--context")
        } else if dump_capabilities {
            Some("--dump-capabilities")
        } else if token_budget.is_some() {
            Some("--token-budget")
        } else if verbose {
            Some("-v")
        } else if bounds_check {
            Some("--bounds-check")
        } else if strip {
            Some("--strip")
        } else if verify {
            Some("--verify")
        } else if explain {
            Some("--explain")
        } else {
            None
        };
        if let Some(other) = conflict {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliConflict,
                format!("`--opt-report` несовместим с `{other}`"),
                &[
                    ("flag", "--opt-report".to_string()),
                    ("conflicts_with", other.to_string()),
                ],
            ));
        }
        if !json_mode {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliUsage,
                "`--opt-report` допустим только в JSON-режиме (`--llm` или `--diagnostics=json`)",
                &[
                    ("reason", "opt_report_requires_json_mode".to_string()),
                    ("option", "--opt-report".to_string()),
                ],
            ));
        }
    }
    if explain {
        let json_mode = llm || diagnostics == DiagnosticsMode::Json;
        let conflict = if output.is_some() {
            Some("-o")
        } else if asm_only {
            Some("-S")
        } else if check {
            Some("--check")
        } else if dump_spec {
            Some("--dump-spec")
        } else if context {
            Some("--context")
        } else if dump_capabilities {
            Some("--dump-capabilities")
        } else if token_budget.is_some() {
            Some("--token-budget")
        } else if verbose {
            Some("-v")
        } else if bounds_check {
            Some("--bounds-check")
        } else if strip {
            Some("--strip")
        } else if verify {
            Some("--verify")
        } else if opt_report {
            Some("--opt-report")
        } else {
            None
        };
        if let Some(other) = conflict {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliConflict,
                format!("`--explain` несовместим с `{other}`"),
                &[
                    ("flag", "--explain".to_string()),
                    ("conflicts_with", other.to_string()),
                ],
            ));
        }
        if input.is_none() && (no_inline || no_vec || vec_reduce) {
            let other = if no_inline {
                "--no-inline"
            } else if no_vec {
                "--no-vec"
            } else {
                "--vec-reduce"
            };
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliConflict,
                format!("`--explain` без входного файла несовместим с `{other}`"),
                &[
                    ("flag", "--explain".to_string()),
                    ("conflicts_with", "input".to_string()),
                ],
            ));
        }
        if !json_mode {
            return Err(cli_diagnostic_details(
                DiagnosticCode::CliUsage,
                "`--explain` допустим только в JSON-режиме (`--llm` или `--diagnostics=json`)",
                &[
                    ("reason", "explain_requires_json_mode".to_string()),
                    ("option", "--explain".to_string()),
                ],
            ));
        }
    }
    if dump_spec
        && (input.is_some()
            || output.is_some()
            || asm_only
            || check
            || bounds_check
            || no_inline
            || no_vec
            || vec_reduce
            || strip
            || context
            || dump_capabilities
            || explain)
    {
        let conflicts_with = if input.is_some() {
            "input"
        } else if output.is_some() {
            "-o"
        } else if asm_only {
            "-S"
        } else if check {
            "--check"
        } else if bounds_check {
            "--bounds-check"
        } else if no_inline {
            "--no-inline"
        } else if no_vec {
            "--no-vec"
        } else if vec_reduce {
            "--vec-reduce"
        } else if strip {
            "--strip"
        } else if context {
            "--context"
        } else if explain {
            "--explain"
        } else {
            "--dump-capabilities"
        };
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliConflict,
            "`--dump-spec` несовместим с входным файлом, `-o`, `-S`, `--check`, `--context`, `--dump-capabilities` и флагами оптимизаций",
            &[
                ("flag", "--dump-spec".to_string()),
                ("conflicts_with", conflicts_with.to_string()),
            ],
        ));
    }
    if dump_capabilities
        && (input.is_some()
            || output.is_some()
            || asm_only
            || check
            || bounds_check
            || no_inline
            || no_vec
            || vec_reduce
            || strip
            || context
            || explain)
    {
        let conflicts_with = if input.is_some() {
            "input"
        } else if output.is_some() {
            "-o"
        } else if asm_only {
            "-S"
        } else if check {
            "--check"
        } else if bounds_check {
            "--bounds-check"
        } else if no_inline {
            "--no-inline"
        } else if no_vec {
            "--no-vec"
        } else if vec_reduce {
            "--vec-reduce"
        } else if strip {
            "--strip"
        } else if explain {
            "--explain"
        } else {
            "--context"
        };
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliConflict,
            "`--dump-capabilities` несовместим с входным файлом, `--dump-spec`, `--context`, `-o`, `-S`, `--check`, `--bounds-check` и флагами оптимизаций",
            &[
                ("flag", "--dump-capabilities".to_string()),
                ("conflicts_with", conflicts_with.to_string()),
            ],
        ));
    }
    if context
        && (output.is_some()
            || asm_only
            || check
            || bounds_check
            || no_inline
            || no_vec
            || vec_reduce
            || strip
            || explain)
    {
        let conflicts_with = if output.is_some() {
            "-o"
        } else if asm_only {
            "-S"
        } else if check {
            "--check"
        } else if bounds_check {
            "--bounds-check"
        } else if no_inline {
            "--no-inline"
        } else if no_vec {
            "--no-vec"
        } else if vec_reduce {
            "--vec-reduce"
        } else if explain {
            "--explain"
        } else {
            "--strip"
        };
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliConflict,
            "`--context` несовместим с `--dump-spec`, `--dump-capabilities`, `-o`, `-S`, `--check`, `--bounds-check` и флагами оптимизаций",
            &[
                ("flag", "--context".to_string()),
                ("conflicts_with", conflicts_with.to_string()),
            ],
        ));
    }
    if token_budget.is_some() && !context {
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliUsage,
            "`--token-budget` допустим только вместе с `--context`",
            &[
                ("reason", "missing_context".to_string()),
                ("option", "--token-budget".to_string()),
            ],
        ));
    }
    if !dump_spec && !dump_capabilities && !context && !explain && input.is_none() {
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliUsage,
            "не указан входной файл `.sl`",
            &[("reason", "missing_input".to_string())],
        ));
    }
    if llm && text_explicit {
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliConflict,
            "`--llm` несовместим с `--diagnostics=text`: машинный режим всегда печатает JSON",
            &[
                ("flag", "--llm".to_string()),
                ("conflicts_with", "--diagnostics=text".to_string()),
            ],
        ));
    }
    if check && (asm_only || output.is_some()) {
        let conflicts_with = if asm_only { "-S" } else { "-o" };
        return Err(cli_diagnostic_details(
            DiagnosticCode::CliConflict,
            "`--check` несовместим с `-S` и `-o`",
            &[
                ("flag", "--check".to_string()),
                ("conflicts_with", conflicts_with.to_string()),
            ],
        ));
    }
    if llm {
        diagnostics = DiagnosticsMode::Json;
    }

    Ok(Options {
        input,
        output,
        asm_only,
        check,
        dump_spec,
        context,
        dump_capabilities,
        token_budget,
        diagnostics,
        verbose,
        bounds_check,
        no_inline,
        no_vec,
        opt_disable,
        vec_reduce,
        strip,
        verify,
        opt_report,
        explain,
        allow_exec,
        compile_timeout_ms,
        compile_memory_bytes,
        timeout_ms,
        memory_bytes,
        max_steps,
        max_output_bytes,
        repro_dir,
    })
}

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    // Справка имеет приоритет над любым режимом и ошибками разбора.
    if args.iter().any(|arg| {
        arg.to_str()
            .is_some_and(|text| text == "-h" || text == "--help")
    }) {
        print!("{}", usage_text());
        std::process::exit(0);
    }
    let requested_json = args.iter().any(|arg| {
        matches!(
            arg.to_str(),
            Some("--diagnostics=json" | "--llm" | "--context" | "--dump-capabilities")
        )
    });
    let opts = match parse_args(&args) {
        Ok(opts) => opts,
        Err(diagnostic) => {
            let missing_input = diagnostic.message == "не указан входной файл `.sl`";
            if requested_json {
                println!("{}", render_report("", None, &[diagnostic], &[]));
            } else {
                eprintln!("ошибка: {}", diagnostic.message);
                if missing_input {
                    eprint!("{}", usage_text());
                }
            }
            std::process::exit(2);
        }
    };

    if opts.dump_spec {
        println!("{}", spec::dump());
        return;
    }
    if opts.dump_capabilities {
        println!("{}", context::dump_capabilities());
        return;
    }
    if opts.context {
        let budget = opts.token_budget.unwrap_or(context::DEFAULT_TOKEN_BUDGET);
        let report = context::build(opts.input.as_deref(), budget);
        println!("{}", report.json);
        if !report.ok {
            std::process::exit(1);
        }
        return;
    }
    if opts.verify {
        let input = opts.input.clone().expect("входной файл проверен в CLI");
        let verify_limits = verify::VerifyLimits {
            compile_timeout_ms: opts
                .compile_timeout_ms
                .unwrap_or(spec::VERIFY_COMPILE_TIMEOUT_MS_DEFAULT),
            compile_memory_bytes: opts
                .compile_memory_bytes
                .unwrap_or(spec::VERIFY_COMPILE_MEMORY_BYTES_DEFAULT),
            run_timeout_ms: opts.timeout_ms.unwrap_or(spec::VERIFY_TIMEOUT_MS_DEFAULT),
            run_memory_bytes: opts
                .memory_bytes
                .unwrap_or(spec::VERIFY_MEMORY_BYTES_DEFAULT),
            max_steps: opts.max_steps.unwrap_or(spec::VERIFY_MAX_STEPS_DEFAULT),
            max_output_bytes: opts
                .max_output_bytes
                .unwrap_or(spec::VERIFY_MAX_OUTPUT_BYTES_DEFAULT),
        };
        let (json, code) = verify::run_verify(
            &input,
            &verify_limits,
            verify::ExecutePolicy {
                allow_exec: opts.allow_exec,
            },
            opts.repro_dir.as_deref(),
        );
        println!("{json}");
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }
    if opts.opt_report {
        let input = opts.input.clone().expect("входной файл проверен в CLI");
        let report = optreport::build(
            &input,
            optreport::Options {
                auto_inline: !opts.no_inline,
                vectorize: !opts.no_vec,
                vec_reduce: opts.vec_reduce,
            },
        );
        println!("{}", report.json);
        if !report.ok {
            std::process::exit(1);
        }
        return;
    }
    if opts.explain {
        let report = match opts.input.as_deref() {
            None => explain::ExplainReport {
                json: explain::catalog(),
                ok: true,
            },
            Some(input) => explain::build(
                input,
                explain::Options {
                    auto_inline: !opts.no_inline,
                    vectorize: !opts.no_vec,
                    vec_reduce: opts.vec_reduce,
                },
            ),
        };
        println!("{}", report.json);
        if !report.ok {
            std::process::exit(1);
        }
        return;
    }

    let diagnostics = opts.diagnostics;
    let report = compile(opts);
    let failed = !report.diagnostics.is_empty();
    match diagnostics {
        DiagnosticsMode::Json => {
            let artifact = report.artifact.as_ref().map(|path| path.to_string_lossy());
            println!(
                "{}",
                render_report(
                    &report.file,
                    artifact.as_deref(),
                    &report.diagnostics,
                    &report.optimizations,
                )
            );
        }
        DiagnosticsMode::Text => {
            for diagnostic in &report.diagnostics {
                if let Some(span) = diagnostic.span {
                    eprintln!("{}:{}: {}", report.file, span, diagnostic.message);
                }
            }
            for output in &report.tool_output {
                eprintln!("{output}");
            }
            if let Some(summary) = &report.summary {
                eprintln!("ошибка: {summary}");
            }
            if let Some(artifact) = &report.artifact {
                println!("{}", artifact.display());
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
}

/// Построить и проверить типизированное IR (этап 58, E58-01).
///
/// Единственный путь сборки (E58-07): AST → IR → верификатор. На корректных
/// программах всегда `Ok`: AST уже прошёл `sema`, а IR — представление того же
/// конвейера. Ошибка означает нарушение
/// внутреннего инварианта и возвращается как `E_CODEGEN` с `details.reason`
/// (`ir_build_failed`/`ir_verify_failed`), не меняя набор кодов диагностики.
fn check_ir(prog: &sandyc::ast::Program) -> Result<ir::Module, Diagnostic> {
    let module = match ir::build(prog) {
        Ok(module) => module,
        Err(errors) => {
            let first = &errors[0];
            let message = if errors.len() > 1 {
                format!(
                    "IR не построен: {} (+{} ошибок)",
                    first.message,
                    errors.len() - 1
                )
            } else {
                format!("IR не построен: {}", first.message)
            };
            return Err(Diagnostic::new(
                DiagnosticCode::Codegen,
                Stage::Codegen,
                first.span,
                &message,
            )
            .with_detail("reason", "ir_build_failed")
            .with_detail("operation", first.code));
        }
    };
    verify_ir_checked(&module)?;
    Ok(module)
}

/// Проверка IR после проходов (E58-01/E58-04): ошибка — `E_CODEGEN` с
/// `details.reason = "ir_verify_failed"`.
fn verify_ir_checked(module: &ir::Module) -> Result<(), Diagnostic> {
    ir::verify(module, target::active()).map_err(|errors| ir_verify_diagnostic(&errors))
}

/// Диагностика ошибки верификатора IR (`E_CODEGEN`, `reason: "ir_verify_failed"`).
fn ir_verify_diagnostic(errors: &[ir::IrError]) -> Diagnostic {
    let first = &errors[0];
    let message = if errors.len() > 1 {
        format!(
            "IR не прошёл верификацию: {} (+{} ошибок)",
            first.message,
            errors.len() - 1
        )
    } else {
        format!("IR не прошёл верификацию: {}", first.message)
    };
    Diagnostic::new(
        DiagnosticCode::Codegen,
        Stage::Codegen,
        first.span,
        &message,
    )
    .with_detail("reason", "ir_verify_failed")
    .with_detail("operation", first.code)
}

fn compile(opts: Options) -> CompileReport {
    let input = opts.input.clone().expect("входной файл проверен в CLI");
    let src_name = input.to_string_lossy().into_owned();
    let mut report = CompileReport::new(src_name.clone());
    let verbose = opts.verbose && opts.diagnostics == DiagnosticsMode::Text;

    if verbose {
        println!("[1/7] лексический анализ и разбор: {}", src_name);
    }
    // E54-05: чтение входа, резолв импортов, лексер/парсер каждого файла.
    let (mut prog, files) = match frontend::load_module(&input) {
        Ok(pair) => pair,
        Err(errors) => {
            let count = errors.len();
            let summary = if errors.iter().any(|d| d.stage == Stage::Lex) {
                format!("{count} лексических ошибок(и)")
            } else if errors.iter().any(|d| d.stage == Stage::Parse) {
                format!("{count} синтаксических ошибок(и)")
            } else if count == 1 && errors[0].stage == Stage::Io {
                errors[0].message.clone()
            } else {
                format!("{count} ошибок(и) ввода-вывода")
            };
            report.diagnostics = errors;
            report.summary = Some(summary);
            return report;
        }
    };

    if verbose {
        println!(
            "[3/7] семантический анализ и проверка типов ({} функций)",
            prog.fns.len()
        );
    }
    // E54-04: проверка коллизий и подстановка `(const ...)` до sema.
    if let Err(mut errors) = consts::resolve(&mut prog) {
        frontend::annotate_origin(&mut errors, &files);
        let count = errors.len();
        report.diagnostics = errors;
        report.summary = Some(format!("{count} семантических ошибок(и)"));
        return report;
    }
    if let Err(mut errors) = sema::check(&prog) {
        frontend::annotate_origin(&mut errors, &files);
        let count = errors.len();
        report.diagnostics = errors;
        report.summary = Some(format!("{count} семантических ошибок(и)"));
        return report;
    }
    // E54-03: одинаковые имена в непересекающихся ветках `if` допустимы;
    // проход переименовывает повторные привязки в уникальные `имя#<id>`.
    scope::resolve(&mut prog);
    if opts.check {
        return report;
    }

    if verbose {
        println!("[4/7] встраивание функций (IR: inline fn + автоинлайнинг)");
    }
    // E58-01…E58-07: единственный путь — IR (`AST → IR → ir::inline →
    // ir::loops → ir::opt → lowering`). AST-инлайн, AST-векторизация и
    // AST-кодоген удалены; IR-верификатор обязателен на каждом шаге.
    let mut module = match check_ir(&prog) {
        Ok(module) => module,
        Err(mut diagnostic) => {
            frontend::annotate_diagnostic(&mut diagnostic, &files);
            let message = diagnostic.message.clone();
            report.fail(diagnostic, message);
            return report;
        }
    };
    let inlined_ir = ir::inline::run(
        &mut module,
        ir::inline::Options {
            auto_inline: !opts.no_inline,
        },
    );
    if let Err(mut diagnostic) = verify_ir_checked(&module) {
        frontend::annotate_diagnostic(&mut diagnostic, &files);
        let message = diagnostic.message.clone();
        report.fail(diagnostic, message);
        return report;
    }
    if verbose {
        println!("        встроено вызовов (IR): {inlined_ir}");
    }
    if !opts.no_vec && !opts.bounds_check {
        if verbose {
            println!(
                "[5/7] авто­векторизация элемент-wise циклов{}",
                if opts.vec_reduce {
                    " и редукций сумм"
                } else {
                    ""
                }
            );
        }
        let notes = ir::loops::run(
            &mut module,
            target::active(),
            ir::loops::Options {
                vec_reduce: opts.vec_reduce,
            },
        );
        report.optimizations = notes;
        if let Err(mut diagnostic) = verify_ir_checked(&module) {
            frontend::annotate_diagnostic(&mut diagnostic, &files);
            let message = diagnostic.message.clone();
            report.fail(diagnostic, message);
            return report;
        }
    }
    if verbose {
        println!("      IR-проходы (единый конвейер)");
    }
    // E62-01: IR-проходы применяются явно здесь, а не скрыто в lowering'е;
    // `--opt-disable` отключает перечисленные проходы (`opt_disable`).
    let pipeline_options = ir::pipeline::PipelineOptions {
        bounds_check: opts.bounds_check,
        disabled: opts.opt_disable.clone(),
        verify_each_pass: ir::pipeline::VERIFY_EACH_PASS_DEFAULT,
    };
    if let Err(errors) = ir::pipeline::optimize_module(&mut module, &pipeline_options, None) {
        let mut diagnostic = ir_verify_diagnostic(&errors);
        frontend::annotate_diagnostic(&mut diagnostic, &files);
        let message = diagnostic.message.clone();
        report.fail(diagnostic, message);
        return report;
    }
    if verbose {
        println!("      кодоген: IR-lowering");
    }
    let emit_options = backend::EmitOptions {
        bounds_check: opts.bounds_check,
        source_path: Some(input.to_string_lossy().into_owned()),
    };
    let emitted = backend::active().emit_ir(&module, &emit_options);
    let asm = match emitted {
        Ok(artifact) => artifact.asm,
        Err(mut errors) => {
            frontend::annotate_origin(&mut errors, &files);
            report.diagnostics = errors;
            report.summary = Some("ошибка кодогенерации".into());
            return report;
        }
    };

    let asm_path = with_ext(&input, "asm");
    if let Err(error) = fs::write(&asm_path, &asm) {
        let message = format!("не удалось записать `{}`: {error}", asm_path.display());
        report.fail(
            Diagnostic::new(DiagnosticCode::Io, Stage::Io, None, &message)
                .with_detail("operation", "write")
                .with_detail("path", asm_path.display().to_string()),
            message,
        );
        return report;
    }
    if verbose {
        println!("      ассемблер: {}", asm_path.display());
    }

    if opts.asm_only {
        report.artifact = Some(asm_path);
        return report;
    }

    let obj_path = with_ext(&input, "o");
    let exe_path = opts.output.clone().unwrap_or_else(|| {
        let stem = input
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        input.with_file_name(stem)
    });

    if verbose {
        println!("[7/7] nasm + ld");
    }

    let Some(nasm) = platform::linux_x86_64::find_assembler() else {
        let message = "не найден `nasm`. Установите его: `sudo pacman -S nasm` (или укажите путь в SANDY_NASM)";
        report.fail(
            Diagnostic::new(DiagnosticCode::ToolNotFound, Stage::Assemble, None, message)
                .with_detail("tool", platform::linux_x86_64::ASSEMBLER_NAME)
                .with_detail("env", platform::linux_x86_64::ASSEMBLER_ENV),
            message,
        );
        return report;
    };
    let Some(ld) = platform::linux_x86_64::find_linker() else {
        let message = "не найден `ld` (binutils)";
        report.fail(
            Diagnostic::new(DiagnosticCode::ToolNotFound, Stage::Link, None, message)
                .with_detail("tool", platform::linux_x86_64::LINKER_NAME)
                .with_detail("env", platform::linux_x86_64::LINKER_ENV),
            message,
        );
        return report;
    };

    let assembled = platform::linux_x86_64::assemble(&nasm, &asm_path, &obj_path);
    if let Some(error) = &assembled.spawn_error {
        let message = format!("не удалось запустить nasm: {error}");
        report.fail(
            Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Assemble, None, &message)
                .with_detail("tool", platform::linux_x86_64::ASSEMBLER_NAME)
                .with_detail("env", platform::linux_x86_64::ASSEMBLER_ENV)
                .with_detail("reason", "spawn_failed"),
            message,
        );
        return report;
    }
    if !assembled.ok {
        let summary = "nasm завершился с ошибкой";
        let message = tool_message(&assembled.stderr, &assembled.stdout, summary);
        report.tool_output = vec![assembled.stderr.clone(), assembled.stdout.clone()];
        let mut diagnostic =
            Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Assemble, None, message)
                .with_detail("tool", platform::linux_x86_64::ASSEMBLER_NAME)
                .with_detail("env", platform::linux_x86_64::ASSEMBLER_ENV)
                .with_detail("reason", "nonzero_exit");
        if let Some(code) = assembled.exit_code {
            diagnostic = diagnostic.with_detail("exit_code", code.to_string());
        }
        report.fail(diagnostic, summary);
        return report;
    }

    let linked = platform::linux_x86_64::link(&ld, &obj_path, &exe_path, opts.strip);
    if let Some(error) = &linked.spawn_error {
        let message = format!("не удалось запустить ld: {error}");
        report.fail(
            Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Link, None, &message)
                .with_detail("tool", platform::linux_x86_64::LINKER_NAME)
                .with_detail("env", platform::linux_x86_64::LINKER_ENV)
                .with_detail("reason", "spawn_failed"),
            message,
        );
        return report;
    }
    if !linked.ok {
        let summary = "ld завершился с ошибкой";
        let message = tool_message(&linked.stderr, &linked.stdout, summary);
        report.tool_output = vec![linked.stderr.clone()];
        let mut diagnostic =
            Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Link, None, message)
                .with_detail("tool", platform::linux_x86_64::LINKER_NAME)
                .with_detail("env", platform::linux_x86_64::LINKER_ENV)
                .with_detail("reason", "nonzero_exit");
        if let Some(code) = linked.exit_code {
            diagnostic = diagnostic.with_detail("exit_code", code.to_string());
        }
        report.fail(diagnostic, summary);
        return report;
    }

    report.artifact = Some(exe_path);
    report
}

fn tool_message(stderr: &str, stdout: &str, summary: &str) -> String {
    let mut message = String::new();
    for output in [stderr, stdout] {
        if !output.is_empty() {
            message.push_str(output);
            if !output.ends_with('\n') {
                message.push('\n');
            }
        }
    }
    message.push_str(summary);
    message
}

fn with_ext(p: &Path, ext: &str) -> PathBuf {
    let mut out = p.to_path_buf();
    out.set_extension(ext);
    out
}
