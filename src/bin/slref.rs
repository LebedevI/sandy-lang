//! `slref` — CLI эталонной модели SandyLang (этап 39, уровни L1–L5).
//!
//! Запускает программу на независимой от кодогенератора модели (`sandyc::interp`):
//! скалярные операции `i64`/`f32`/`f64`, `let`/`set`, `if`/`else`, `while`,
//! функции и вызовы (в т.ч. `inline fn`), `print.*`, `str.len`/`str.ptr`,
//! `sys.exit`. Наблюдаемые результаты — stdout и исход:
//!
//! * код 0–255 — программа завершилась через `(sys.exit code)` (младшие 8 бит);
//! * 2 — ошибка CLI/файла/лексер/парсер/sema;
//! * 3 — trap `SIGFPE`; в stderr строка `slref: trap: SIGFPE: …`;
//! * 4 — превышен лимит шагов; в stderr `slref: limit: …`;
//! * 5 — конструкция вне модели L1–L5 или неопределённый исход; в stderr
//!   `slref: unsupported: …` / `slref: undefined: …`.
//!
//! Служебные сообщения модели всегда начинаются с `slref: ` — по этому
//! префиксу differential-стенд отличает исход модели от обычного вывода
//! программы.

use std::env;
use std::io::Write;
use std::process::exit;

use sandyc::diagnostic::Diagnostic;
use sandyc::interp::{Options, Outcome, Trap, run_program};
use sandyc::limits::read_source_limited;
use sandyc::{lexer, parser, sema};

const USAGE: &str = "\
slref — эталонный интерпретатор SandyLang (этап 39, уровни L1–L5)

Использование:
  slref <файл.sl> [--max-steps N] [-- арг…]
  slref -h | --help

Параметры:
  --max-steps N   предел шагов интерпретации (по умолчанию 50000000)
  -- арг…         аргументы программы (argv[1..] для sys.argc/sys.argv;
                  argv[0] в модели — \"prog\")

Коды возврата:
  0–255  код из (sys.exit code) — младшие 8 бит аргумента
  2      ошибка CLI, файла или компиляции (лексер/парсер/sema)
  3      trap SIGFPE (деление на 0, i64::MIN / -1)
  4      превышен лимит шагов
  5      операция/конструкция вне модели L1–L5 или неопределённый исход
";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut file: Option<String> = None;
    let mut max_steps = Options::default().max_steps;
    let mut prog_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            "--" => {
                prog_args = args[i + 1..].to_vec();
                break;
            }
            "--max-steps" => {
                i += 1;
                let Some(text) = args.get(i) else {
                    eprintln!("slref: error: --max-steps требует число");
                    exit(2);
                };
                match text.parse::<u64>() {
                    Ok(n) if n > 0 => max_steps = n,
                    _ => {
                        eprintln!("slref: error: некорректный --max-steps `{text}`");
                        exit(2);
                    }
                }
            }
            a if a.starts_with('-') => {
                eprintln!("slref: error: неизвестный аргумент `{a}`");
                exit(2);
            }
            a => {
                if file.is_some() {
                    eprintln!("slref: error: указано больше одного входного файла");
                    exit(2);
                }
                file = Some(a.to_string());
            }
        }
        i += 1;
    }

    let Some(path) = file else {
        eprintln!("slref: error: не указан входной файл");
        eprint!("{USAGE}");
        exit(2);
    };
    let src = match read_source_limited(std::path::Path::new(&path)) {
        Ok(src) => src,
        Err(diagnostic) => {
            eprintln!("slref: error: {}", diagnostic.message);
            exit(2);
        }
    };
    let tokens = match lexer::tokenize(&src) {
        Ok(tokens) => tokens,
        Err(errors) => {
            report_compile_errors(&errors);
            exit(2);
        }
    };
    let mut prog = match parser::parse(&tokens) {
        Ok(prog) => prog,
        Err(errors) => {
            report_compile_errors(&errors);
            exit(2);
        }
    };
    if let Err(errors) = sandyc::consts::resolve(&mut prog) {
        report_compile_errors(&errors);
        exit(2);
    }
    if let Err(errors) = sema::check(&prog) {
        report_compile_errors(&errors);
        exit(2);
    }
    sandyc::scope::resolve(&mut prog);

    let mut model_opts = Options::new(max_steps);
    model_opts.args = prog_args;
    let result = run_program(&prog, model_opts);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&result.stdout);
    let _ = stdout.flush();
    if !result.stderr.is_empty() {
        let _ = std::io::stderr().write_all(&result.stderr);
    }

    match result.outcome {
        Outcome::Exit(code) => exit(code),
        Outcome::Trap(trap) => {
            let what = match trap {
                Trap::DivByZero => "деление на ноль",
                Trap::DivOverflow => "переполнение i64::MIN / -1",
            };
            eprintln!("slref: trap: SIGFPE: {what}");
            exit(3);
        }
        Outcome::StepLimit => {
            eprintln!("slref: limit: превышен лимит шагов ({max_steps})");
            exit(4);
        }
        Outcome::OutputLimit => {
            eprintln!("slref: limit: превышен лимит вывода");
            exit(4);
        }
        Outcome::Unsupported(msg) => {
            eprintln!("slref: unsupported: {msg}");
            exit(5);
        }
        Outcome::Undefined(msg) => {
            eprintln!("slref: undefined: {msg}");
            exit(5);
        }
    }
}

fn report_compile_errors(errors: &[Diagnostic]) {
    for d in errors {
        match d.span {
            Some(span) => eprintln!("slref: error: {span}: {}", d.message),
            None => eprintln!("slref: error: {}", d.message),
        }
    }
    eprintln!("slref: error: ошибок компиляции: {}", errors.len());
}
