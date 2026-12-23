//! CLI-компилятор SandyLang: `.sl` -> NASM `.asm` -> ELF64 через nasm и ld.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sandyc::diagnostic::{Diagnostic, DiagnosticCode, Stage, render_report};
use sandyc::vectorize::OptimizationNote;
use sandyc::{codegen, context, inline, lexer, parser, sema, spec, vectorize};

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
    vec_reduce: bool,
    strip: bool,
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

const USAGE_TEXT: &str = "\
sandyc — компилятор SandyLang v3.0.0 (x86-64 / Sandy Bridge)

Использование:
  sandyc <файл.sl> [-o <исполняемый>] [-S] [-v] [--bounds-check] [--check]
  sandyc <файл.sl> [--diagnostics=text|json]
  sandyc <файл.sl> --llm [--check] [-S] [-o <исполняемый>]
  sandyc --dump-spec
  sandyc --llm --context [<файл.sl>] [--token-budget N]
  sandyc [--llm] --dump-capabilities

Опции:
  -o <path>       имя выходного ELF-бинарника (по умолчанию — имя файла без .sl)
  -S              только сгенерировать .asm, не вызывать nasm и ld
  --check         только лексер, парсер и sema; не создавать артефакты и не
                  запускать оптимизации, nasm и ld (несовместимо с -S и -o)
  --diagnostics=text|json  формат диагностики и отчёта сборки (по умолчанию text)
  --llm           машинный режим для LLM: JSON-отчёт схемы v2, то же, что
                  --diagnostics=json; совместим с --check, -S, -o и флагами
                  оптимизаций, несовместим с --diagnostics=text
  --dump-spec     машинный манифест (spec_version 3): типы, операции с
                  категориями, коды и каталог диагностик (со stages),
                  оптимизации, грамматика, семантика, память, лимиты,
                  автовекторизация, неподдерживаемое, capabilities
  --context       машинный контекст для LLM (схема v1): глобальный без файла или
                  глобальный + локальный по файлу; вывод всегда JSON, артефакты
                  не создаются, nasm и ld не запускаются; несовместим с
                  --dump-spec, --dump-capabilities, -o, -S, --check,
                  --bounds-check и флагами оптимизаций
  --token-budget N  бюджет токенов контекста (только с --context): целое число
                  в диапазоне 256..=200000, по умолчанию 4000
  --dump-capabilities  машинный ответ возможностей (схема v1), совпадает с
                  capabilities из --dump-spec; допустим с --llm и без него
  -v              подробный вывод по этапам (только text-режим)
  --bounds-check  проверять границы всех обращений к памяти: переполнение буфера
                  даёт PANIC в stderr и код 101 вместо тихой порчи данных
  --no-inline     отключить автоинлайнинг малых функций (явные `inline fn`
                  встраиваются как раньше)
  --no-vec        отключить автовекторизацию элемент-wise циклов f64/f32
  --vec-reduce    разрешить реассоциацию сумм f64/f32 в редукциях (AVX);
                  меняет порядок округления float (при --no-vec/--bounds-check игнорируется)
  --strip         минимальный ELF: ld -s -z noseparate-code (без таблицы
                  символов и без раздельных страниц кода/данных); символов
                  для отладки в бинарнике не остаётся, поведение программы
                  прежнее; с -S/--check не действует (компоновки нет)
  -h, --help      эта справка (stdout, код 0 в любом режиме)
";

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
    let mut vec_reduce = false;
    let mut strip = false;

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
                print!("{USAGE_TEXT}");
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
            "--vec-reduce" => vec_reduce = true,
            "--strip" => strip = true,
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
            || dump_capabilities)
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
            || context)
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
            || strip)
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
    if !dump_spec && !dump_capabilities && !context && input.is_none() {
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
        vec_reduce,
        strip,
    })
}

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    // Справка имеет приоритет над любым режимом и ошибками разбора.
    if args.iter().any(|arg| {
        arg.to_str()
            .is_some_and(|text| text == "-h" || text == "--help")
    }) {
        print!("{USAGE_TEXT}");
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
                    eprint!("{USAGE_TEXT}");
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

fn compile(opts: Options) -> CompileReport {
    let input = opts.input.clone().expect("входной файл проверен в CLI");
    let src_name = input.to_string_lossy().into_owned();
    let mut report = CompileReport::new(src_name.clone());
    let verbose = opts.verbose && opts.diagnostics == DiagnosticsMode::Text;

    let src = match fs::read_to_string(&input) {
        Ok(src) => src,
        Err(error) => {
            let message = format!("не удалось прочитать `{}`: {error}", input.display());
            report.fail(
                Diagnostic::new(DiagnosticCode::Io, Stage::Io, None, &message)
                    .with_detail("operation", "read")
                    .with_detail("path", input.display().to_string()),
                message,
            );
            return report;
        }
    };

    if verbose {
        println!("[1/7] лексический анализ: {}", src_name);
    }
    let tokens = match lexer::tokenize(&src) {
        Ok(tokens) => tokens,
        Err(errors) => {
            let count = errors.len();
            report.diagnostics = errors;
            report.summary = Some(format!("{count} лексических ошибок(и)"));
            return report;
        }
    };

    if verbose {
        println!("[2/7] разбор в AST ({} токенов)", tokens.len());
    }
    let prog = match parser::parse(&tokens) {
        Ok(prog) => prog,
        Err(errors) => {
            let count = errors.len();
            report.diagnostics = errors;
            report.summary = Some(format!("{count} синтаксических ошибок(и)"));
            return report;
        }
    };

    if verbose {
        println!(
            "[3/7] семантический анализ и проверка типов ({} функций)",
            prog.fns.len()
        );
    }
    if let Err(errors) = sema::check(&prog) {
        let count = errors.len();
        report.diagnostics = errors;
        report.summary = Some(format!("{count} семантических ошибок(и)"));
        return report;
    }
    if opts.check {
        return report;
    }

    if verbose {
        println!("[4/7] встраивание функций (inline fn + автоинлайнинг)");
    }
    let (prog, inlined) = inline::run(
        prog,
        inline::Options {
            auto_inline: !opts.no_inline,
        },
    );
    if verbose {
        println!("        встроено вызовов: {inlined}");
    }

    // С --bounds-check пропуск отключён: векторные интринсики не проходят
    // проверку границ, ослаблять её нельзя.
    let prog = if opts.no_vec || opts.bounds_check {
        prog
    } else {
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
        let (prog, notes) = vectorize::run(
            prog,
            vectorize::Options {
                vec_reduce: opts.vec_reduce,
            },
        );
        report.optimizations = notes;
        prog
    };

    if verbose {
        println!(
            "[6/7] генерация ассемблера NASM ({} функций)",
            prog.fns.len()
        );
    }
    let cfg = codegen::CodegenConfig {
        bounds_check: opts.bounds_check,
        source_path: Some(input.to_string_lossy().into_owned()),
    };
    let asm = match codegen::generate_with(&prog, cfg) {
        Ok(asm) => asm,
        Err(errors) => {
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

    let Some(nasm) = find_tool("nasm", "SANDY_NASM") else {
        let message = "не найден `nasm`. Установите его: `sudo pacman -S nasm` (или укажите путь в SANDY_NASM)";
        report.fail(
            Diagnostic::new(DiagnosticCode::ToolNotFound, Stage::Assemble, None, message)
                .with_detail("tool", "nasm")
                .with_detail("env", "SANDY_NASM"),
            message,
        );
        return report;
    };
    let Some(ld) = find_tool("ld", "SANDY_LD") else {
        let message = "не найден `ld` (binutils)";
        report.fail(
            Diagnostic::new(DiagnosticCode::ToolNotFound, Stage::Link, None, message)
                .with_detail("tool", "ld")
                .with_detail("env", "SANDY_LD"),
            message,
        );
        return report;
    };

    let out = match Command::new(&nasm)
        .args(["-f", "elf64", "-o"])
        .arg(&obj_path)
        .arg(&asm_path)
        .output()
    {
        Ok(out) => out,
        Err(error) => {
            let message = format!("не удалось запустить nasm: {error}");
            report.fail(
                Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Assemble, None, &message)
                    .with_detail("tool", "nasm")
                    .with_detail("env", "SANDY_NASM")
                    .with_detail("reason", "spawn_failed"),
                message,
            );
            return report;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let summary = "nasm завершился с ошибкой";
        let message = tool_message(&stderr, &stdout, summary);
        report.tool_output = vec![stderr, stdout];
        let mut diagnostic =
            Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Assemble, None, message)
                .with_detail("tool", "nasm")
                .with_detail("env", "SANDY_NASM")
                .with_detail("reason", "nonzero_exit");
        if let Some(code) = out.status.code() {
            diagnostic = diagnostic.with_detail("exit_code", code.to_string());
        }
        report.fail(diagnostic, summary);
        return report;
    }

    let mut ld_cmd = Command::new(&ld);
    ld_cmd.arg("-o").arg(&exe_path);
    if opts.strip {
        // Минимальный ELF: без таблицы символов (ld -s) и без раздельных
        // страниц кода/данных (-z noseparate-code): заголовки, .text и
        // .rodata укладываются без выравнивания на 4 КБ.
        ld_cmd.args(["-s", "-z", "noseparate-code"]);
    }
    ld_cmd.arg(&obj_path);
    let out = match ld_cmd.output() {
        Ok(out) => out,
        Err(error) => {
            let message = format!("не удалось запустить ld: {error}");
            report.fail(
                Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Link, None, &message)
                    .with_detail("tool", "ld")
                    .with_detail("env", "SANDY_LD")
                    .with_detail("reason", "spawn_failed"),
                message,
            );
            return report;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let summary = "ld завершился с ошибкой";
        let message = tool_message(&stderr, &stdout, summary);
        report.tool_output = vec![stderr];
        let mut diagnostic =
            Diagnostic::new(DiagnosticCode::ToolFailed, Stage::Link, None, message)
                .with_detail("tool", "ld")
                .with_detail("env", "SANDY_LD")
                .with_detail("reason", "nonzero_exit");
        if let Some(code) = out.status.code() {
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

fn find_tool(name: &str, env_var: &str) -> Option<PathBuf> {
    if let Ok(p) = env::var(env_var) {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(path_env) = env::var("PATH") {
        for dir in path_env.split(':') {
            if dir.is_empty() {
                continue;
            }
            let cand = Path::new(dir).join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    // Запасной вариант: ~/.local/bin (наша сборка без root).
    if let Ok(home) = env::var("HOME") {
        let cand = Path::new(&home).join(".local/bin").join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}
