//! `slgen` — генератор типизированных случайных программ SandyLang
//! (этап 39, уровни L1–L6).
//!
//! ```
//! slgen --seed <S> --level <1..6> [--out <файл>] [--no-inline-fns]
//! ```
//!
//! Один и тот же seed и уровень всегда дают один и тот же текст программы.
//! Исходник начинается комментарием `; slgen seed=<S> level=<L>`.

use std::env;
use std::fs;
use std::process::exit;

use sandyc::slgen::{MAX_LEVEL, Options, generate};

const USAGE: &str = "\
slgen — генератор типизированных случайных программ SandyLang (этап 39, L1–L6)

Использование:
  slgen --seed <S> --level <1..6> [--out <файл>] [--no-inline-fns]
  slgen -h | --help

Параметры:
  --seed <S>        seed ГПСЧ (u64), детерминирует программу
  --level <1..6>    уровень генератора (L1 — скаляры и печать; L2 — плюс
                    управление, циклы, функции, inline fn, рекурсия;
                    L3 — память; L4 — SIMD/AES/CRC32C; L5 — атомики;
                    L6 — векторизуемые циклы: маски, редукции, хвосты,
                    алиасы, границы N)
  --out <файл>      записать программу в файл (по умолчанию — в stdout)
  --no-inline-fns   не генерировать `inline fn`

Коды возврата: 0 — успех, 2 — ошибка CLI/IO.
";

fn parse_level(text: &str) -> Option<u8> {
    let t = text.trim();
    let t = t
        .strip_prefix('L')
        .or_else(|| t.strip_prefix('l'))
        .unwrap_or(t);
    let level: u8 = t.parse().ok()?;
    if level == 0 || level > MAX_LEVEL {
        return None;
    }
    Some(level)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut seed: Option<u64> = None;
    let mut level: Option<u8> = None;
    let mut out: Option<String> = None;
    let mut inline_fns = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            "--seed" => {
                i += 1;
                let Some(text) = args.get(i) else {
                    eprintln!("slgen: error: --seed требует число");
                    exit(2);
                };
                match text.parse::<u64>() {
                    Ok(v) => seed = Some(v),
                    Err(_) => {
                        eprintln!("slgen: error: некорректный --seed `{text}`");
                        exit(2);
                    }
                }
            }
            "--level" => {
                i += 1;
                let Some(text) = args.get(i) else {
                    eprintln!("slgen: error: --level требует число 1..{}", MAX_LEVEL);
                    exit(2);
                };
                match parse_level(text) {
                    Some(l) => level = Some(l),
                    None => {
                        eprintln!("slgen: error: уровень `{text}` не поддержан (L1–L{MAX_LEVEL})");
                        exit(2);
                    }
                }
            }
            "--out" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    eprintln!("slgen: error: --out требует путь");
                    exit(2);
                };
                out = Some(path.clone());
            }
            "--no-inline-fns" => inline_fns = false,
            other => {
                eprintln!("slgen: error: неизвестный аргумент `{other}`");
                exit(2);
            }
        }
        i += 1;
    }

    let Some(seed) = seed else {
        eprintln!("slgen: error: не указан --seed");
        eprint!("{USAGE}");
        exit(2);
    };
    let Some(level) = level else {
        eprintln!("slgen: error: не указан --level");
        eprint!("{USAGE}");
        exit(2);
    };

    let opts = Options {
        seed,
        level,
        inline_fns,
    };
    let src = match generate(opts) {
        Ok(src) => src,
        Err(msg) => {
            eprintln!("slgen: error: {msg}");
            exit(2);
        }
    };
    match out {
        Some(path) => {
            if let Err(error) = fs::write(&path, &src) {
                eprintln!("slgen: error: не удалось записать `{path}`: {error}");
                exit(2);
            }
        }
        None => print!("{src}"),
    }
}
