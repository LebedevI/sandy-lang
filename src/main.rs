//! CLI-компилятор SandyLang: `.sl` -> NASM `.asm` -> ELF64 через nasm и ld.

mod ast;
mod codegen;
mod inline;
mod lexer;
mod parser;
mod sema;
mod vectorize;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Options {
    input: PathBuf,
    output: Option<PathBuf>,
    asm_only: bool,
    verbose: bool,
    bounds_check: bool,
    no_inline: bool,
    no_vec: bool,
    vec_reduce: bool,
}

fn usage() -> ! {
    eprintln!(
        "sandyc — компилятор SandyLang v2.0.0 (x86-64 / Sandy Bridge)\n\n\
         Использование:\n  sandyc <файл.sl> [-o <исполняемый>] [-S] [-v] [--bounds-check]\n\n\
         Опции:\n  \
         -o <path>       имя выходного ELF-бинарника (по умолчанию — имя файла без .sl)\n  \
         -S              только сгенерировать .asm, не вызывать nasm и ld\n  \
         -v              подробный вывод по этапам\n  \
         --bounds-check  проверять границы всех обращений к памяти: переполнение буфера\n                  \
                         даёт PANIC в stderr и код 101 вместо тихой порчи данных\n  \
         --no-inline     отключить автоинлайнинг малых функций (явные `inline fn`\n                  \
                         встраиваются как раньше)\n  \
         --no-vec        отключить авто­векторизацию элемент-wise циклов f64/f32\n  \
         --vec-reduce    разрешить реассоциацию сумм f64/f32 в редукциях (AVX);\n                  \
                         меняет порядок округления float (при --no-vec/--bounds-check игнорируется)\n  \
         -h              эта справка"
    );
    std::process::exit(2)
}

fn parse_args() -> Options {
    let mut args = env::args().skip(1);
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut asm_only = false;
    let mut verbose = false;
    let mut bounds_check = false;
    let mut no_inline = false;
    let mut no_vec = false;
    let mut vec_reduce = false;

    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => usage(),
            "-S" | "--asm-only" => asm_only = true,
            "-v" | "--verbose" => verbose = true,
            "--bounds-check" => bounds_check = true,
            "--no-inline" => no_inline = true,
            "--no-vec" => no_vec = true,
            "--vec-reduce" => vec_reduce = true,
            "-o" | "--output" => {
                let Some(p) = args.next() else {
                    eprintln!("ошибка: после `-o` требуется путь");
                    std::process::exit(2);
                };
                output = Some(PathBuf::from(p));
            }
            other if other.starts_with('-') && other.len() > 1 => {
                eprintln!("ошибка: неизвестная опция `{other}`");
                std::process::exit(2);
            }
            path => {
                if input.is_some() {
                    eprintln!("ошибка: указано больше одного входного файла");
                    std::process::exit(2);
                }
                input = Some(PathBuf::from(path));
            }
        }
    }

    let Some(input) = input else {
        eprintln!("ошибка: не указан входной файл `.sl`");
        usage();
    };

    Options {
        input,
        output,
        asm_only,
        verbose,
        bounds_check,
        no_inline,
        no_vec,
        vec_reduce,
    }
}

fn main() {
    if let Err(e) = run() {
        if !e.is_empty() {
            eprintln!("ошибка: {e}");
        }
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let opts = parse_args();

    let src = fs::read_to_string(&opts.input)
        .map_err(|e| format!("не удалось прочитать `{}`: {e}", opts.input.display()))?;
    let src_name = opts.input.display().to_string();

    if opts.verbose {
        println!("[1/7] лексический анализ: {}", src_name);
    }
    let tokens = match lexer::tokenize(&src) {
        Ok(t) => t,
        Err(errs) => {
            for e in &errs {
                eprintln!("{src_name}:{}: {}", e.span, e.msg);
            }
            return Err(format!("{} лексических ошибок(и)", errs.len()));
        }
    };

    if opts.verbose {
        println!("[2/7] разбор в AST ({} токенов)", tokens.len());
    }
    let prog = match parser::parse(&tokens) {
        Ok(p) => p,
        Err(errs) => {
            for e in &errs {
                eprintln!("{src_name}:{}: {}", e.span, e.msg);
            }
            return Err(format!("{} синтаксических ошибок(и)", errs.len()));
        }
    };

    if opts.verbose {
        println!(
            "[3/7] семантический анализ и проверка типов ({} функций)",
            prog.fns.len()
        );
    }
    if let Err(errs) = sema::check(&prog) {
        for e in &errs {
            eprintln!("{src_name}:{}: {}", e.span, e.msg);
        }
        return Err(format!("{} семантических ошибок(и)", errs.len()));
    }

    if opts.verbose {
        println!("[4/7] встраивание функций (inline fn + автоинлайнинг)");
    }
    let (prog, inlined) = inline::run(
        prog,
        inline::Options {
            auto_inline: !opts.no_inline,
        },
    );
    if opts.verbose {
        println!("        встроено вызовов: {inlined}");
    }

    // С --bounds-check пропуск отключён: векторные интринсики не проходят
    // проверку границ, ослаблять её нельзя.
    let prog = if opts.no_vec || opts.bounds_check {
        prog
    } else {
        if opts.verbose {
            println!(
                "[5/7] авто­векторизация элемент-wise циклов{}",
                if opts.vec_reduce {
                    " и редукций сумм"
                } else {
                    ""
                }
            );
        }
        vectorize::run(
            prog,
            vectorize::Options {
                vec_reduce: opts.vec_reduce,
            },
        )
    };

    if opts.verbose {
        println!(
            "[6/7] генерация ассемблера NASM ({} функций)",
            prog.fns.len()
        );
    }
    let cfg = codegen::CodegenConfig {
        bounds_check: opts.bounds_check,
    };
    let asm = match codegen::generate_with(&prog, cfg) {
        Ok(a) => a,
        Err(errs) => {
            for e in &errs {
                eprintln!("{src_name}:{}: {}", e.span, e.msg);
            }
            return Err("ошибка кодогенерации".into());
        }
    };

    let asm_path = with_ext(&opts.input, "asm");
    fs::write(&asm_path, &asm)
        .map_err(|e| format!("не удалось записать `{}`: {e}", asm_path.display()))?;
    if opts.verbose {
        println!("      ассемблер: {}", asm_path.display());
    }

    if opts.asm_only {
        println!("{}", asm_path.display());
        return Ok(());
    }

    let obj_path = with_ext(&opts.input, "o");
    let exe_path = opts.output.clone().unwrap_or_else(|| {
        let stem = opts
            .input
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        opts.input.with_file_name(stem)
    });

    if opts.verbose {
        println!("[7/7] nasm + ld");
    }

    let nasm = find_tool("nasm", "SANDY_NASM").ok_or_else(|| {
        "не найден `nasm`. Установите его: `sudo pacman -S nasm` (или укажите путь в SANDY_NASM)".to_string()
    })?;
    let ld = find_tool("ld", "SANDY_LD").ok_or_else(|| "не найден `ld` (binutils)".to_string())?;

    let out = Command::new(&nasm)
        .args(["-f", "elf64", "-o"])
        .arg(&obj_path)
        .arg(&asm_path)
        .output()
        .map_err(|e| format!("не удалось запустить nasm: {e}"))?;
    if !out.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        eprintln!("{}", String::from_utf8_lossy(&out.stdout));
        return Err("nasm завершился с ошибкой".into());
    }

    let out = Command::new(&ld)
        .arg("-o")
        .arg(&exe_path)
        .arg(&obj_path)
        .output()
        .map_err(|e| format!("не удалось запустить ld: {e}"))?;
    if !out.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        return Err("ld завершился с ошибкой".into());
    }

    println!("{}", exe_path.display());
    Ok(())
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
