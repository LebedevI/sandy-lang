//! `sldiff` — дифференциальный стенд SandyLang (этап 39).
//!
//! Для каждого seed: генерирует программу (`slgen` L1–L6), компилирует её
//! заданными вариантами `sandyc` (включая `no-vec-reduce` — `--no-vec` вместе
//! с `--vec-reduce`), запускает каждый ELF с таймаутом и
//! сравнивает с эталонной моделью (`sandyc::interp::run_program`), а также
//! варианты между собой. При расхождении сохраняет исходник и отчёт в
//! каталог репро и минимизирует failing case (удаление функций и строк с
//! сохранением свойства «стенд видит расхождение»).
//!
//! Правила сравнения — SPEC §13.3: код возврата (или сигнал) и stdout
//! совпадают побитово; trap модели (`Trap`) соответствует гибели нативного
//! процесса от сигнала `SIGFPE` (8); stderr нативного процесса должен быть
//! пуст (модель в stderr не пишет).
//!
//! ```
//! sldiff --seed 1 --count 20 --level 2 --sandyc ./target/release/sandyc
//! ```

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sandyc::diagnostic::{Diagnostic, Stage};
use sandyc::slgen::{Options as GenOptions, generate};
use sandyc::verify::{
    RunLimits, RunOutcome, compare_observables, outcome_to_run, run_elf_limited, run_model_limited,
};
use sandyc::{frontend, sema};

const USAGE: &str = "\
sldiff — дифференциальный стенд SandyLang (этап 39, L1–L6): slgen → sandyc × варианты → ELF vs модель

Использование:
  sldiff --seed <S> [--count <N>] [--level <1..6>] [--sandyc <path>]
         [--variants <список>] [--extra-variant <NAME=ARGS>]
         [--repro-dir <dir>] [--max-steps <N>]
         [--timeout-ms <N>] [--no-inline-fns]

Параметры:
  --seed <S>         первый seed (по умолчанию 1)
  --count <N>        число seed-ов подряд (по умолчанию 1)
  --level <1..6>     уровень генератора (по умолчанию 2)
  --sandyc <path>    компилятор (по умолчанию $SANDYC или `sandyc` из PATH)
  --variants <list>  варианты компиляции через запятую (по умолчанию
                     default,no-vec,no-inline,vec-reduce,no-vec-reduce,bounds-check;
                     допустимы также all, имена --extra-variant и single-режимы;
                     no-vec-reduce — это --no-vec --vec-reduce)
  --extra-variant <NAME=ARGS>
                     добавить пользовательский вариант (повторяемый):
                     NAME до первого `=` — ASCII-буква, затем буквы/цифры/_/-
                     (не встроенное имя, не all, не дубликат); ARGS — флаги
                     sandyc через пробелы без shell-разбора кавычек (пусто
                     допустимо), например
                     'p_off=--opt-disable constant_folding,dead_code_elimination'
  --repro-dir <dir>  куда сохранять failing case (по умолчанию docs/repro/stage39
                     для L1–L5 и docs/repro/stage43 для L6)
  --max-steps <N>    предел шагов модели (по умолчанию 5000000)
  --timeout-ms <N>   таймаут запуска ELF в мс (по умолчанию 5000)
  --no-inline-fns    не генерировать inline fn

Коды возврата: 0 — расхождений нет, 1 — найдены расхождения/ошибки,
2 — ошибка CLI.
";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Variant {
    name: String,
    flags: Vec<String>,
}

/// Встроенные варианты в фиксированном порядке (имя, флаги `sandyc`).
const BUILTIN_VARIANTS: [(&str, &[&str]); 6] = [
    ("default", &[]),
    ("no-vec", &["--no-vec"]),
    ("no-inline", &["--no-inline"]),
    ("vec-reduce", &["--vec-reduce"]),
    ("no-vec-reduce", &["--no-vec", "--vec-reduce"]),
    ("bounds-check", &["--bounds-check"]),
];

fn builtin_variants() -> Vec<Variant> {
    BUILTIN_VARIANTS
        .iter()
        .map(|(name, flags)| Variant {
            name: (*name).to_string(),
            flags: flags.iter().map(|f| (*f).to_string()).collect(),
        })
        .collect()
}

struct Config {
    seed0: u64,
    count: u64,
    level: u8,
    sandyc: PathBuf,
    all_variants: Vec<Variant>,
    variants: Vec<usize>,
    repro_dir: PathBuf,
    max_steps: u64,
    timeout_ms: u64,
    inline_fns: bool,
}

/// Проверить и разобрать значение `--extra-variant` (`NAME=ARGS`).
fn parse_extra_variant(spec: &str, existing: &[Variant]) -> Result<Variant, String> {
    let Some((name, args)) = spec.split_once('=') else {
        return Err(format!(
            "некорректный --extra-variant `{spec}`: ожидается NAME=ARGS"
        ));
    };
    if name.is_empty() {
        return Err(format!(
            "некорректный --extra-variant `{spec}`: пустое имя варианта"
        ));
    }
    let mut chars = name.chars();
    let first = chars.next().expect("имя непустое");
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !first.is_ascii_alphabetic() || !valid_rest {
        return Err(format!(
            "некорректный --extra-variant `{spec}`: имя `{name}` должно начинаться с \
             ASCII-буквы и содержать только ASCII-буквы, цифры, `_` или `-`"
        ));
    }
    if name == "all" {
        return Err(format!(
            "некорректный --extra-variant `{spec}`: имя `all` зарезервировано"
        ));
    }
    if existing.iter().any(|v| v.name == name) {
        return Err(format!(
            "некорректный --extra-variant `{spec}`: вариант `{name}` уже определён"
        ));
    }
    let flags: Vec<String> = args.split_whitespace().map(|s| s.to_string()).collect();
    Ok(Variant {
        name: name.to_string(),
        flags,
    })
}

fn parse_variants(text: &str, all: &[Variant]) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for part in text.split(',') {
        let name = part.trim();
        if name == "all" {
            return Ok((0..all.len()).collect());
        }
        let Some(idx) = all.iter().position(|v| v.name == name) else {
            let names: Vec<&str> = all.iter().map(|v| v.name.as_str()).collect();
            return Err(format!(
                "неизвестный вариант `{name}`; допустимы: {} и all",
                names.join(", ")
            ));
        };
        if !out.contains(&idx) {
            out.push(idx);
        }
    }
    if out.is_empty() {
        return Err("список вариантов пуст".to_string());
    }
    Ok(out)
}

fn parse_args(args: &[String]) -> Result<Config, String> {
    let mut cfg = Config {
        seed0: 1,
        count: 1,
        level: 2,
        sandyc: env::var_os("SANDYC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("sandyc")),
        all_variants: builtin_variants(),
        variants: (0..BUILTIN_VARIANTS.len()).collect(),
        repro_dir: PathBuf::from("docs/repro/stage39"),
        max_steps: sandyc::spec::DEFAULT_SLDIFF_MAX_STEPS,
        timeout_ms: sandyc::spec::DEFAULT_SLDIFF_TIMEOUT_MS,
        inline_fns: true,
    };
    let mut repro_dir_opt: Option<PathBuf> = None;
    let mut extra_specs: Vec<String> = Vec::new();
    let mut variants_spec: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |i: usize, what: &str| -> Result<String, String> {
            args.get(i + 1)
                .cloned()
                .ok_or_else(|| format!("{what} требует значение"))
        };
        match a {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--seed" => {
                let v = next(i, "--seed")?;
                cfg.seed0 = v
                    .parse()
                    .map_err(|_| format!("некорректный --seed `{v}`"))?;
                i += 1;
            }
            "--count" => {
                let v = next(i, "--count")?;
                cfg.count = v
                    .parse()
                    .map_err(|_| format!("некорректный --count `{v}`"))?;
                i += 1;
            }
            "--level" => {
                let v = next(i, "--level")?;
                let t = v.trim();
                let t = t
                    .strip_prefix('L')
                    .or_else(|| t.strip_prefix('l'))
                    .unwrap_or(t);
                cfg.level = t
                    .parse()
                    .map_err(|_| format!("некорректный --level `{v}`"))?;
                if cfg.level == 0 || cfg.level > sandyc::slgen::MAX_LEVEL {
                    return Err(format!(
                        "уровень `{v}` не поддержан (L1–L{})",
                        sandyc::slgen::MAX_LEVEL
                    ));
                }
                i += 1;
            }
            "--sandyc" => {
                cfg.sandyc = PathBuf::from(next(i, "--sandyc")?);
                i += 1;
            }
            "--variants" => {
                variants_spec = Some(next(i, "--variants")?);
                i += 1;
            }
            "--extra-variant" => {
                extra_specs.push(next(i, "--extra-variant")?);
                i += 1;
            }
            "--repro-dir" => {
                repro_dir_opt = Some(PathBuf::from(next(i, "--repro-dir")?));
                i += 1;
            }
            "--max-steps" => {
                let v = next(i, "--max-steps")?;
                cfg.max_steps = v
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("некорректный --max-steps `{v}`"))?;
                i += 1;
            }
            "--timeout-ms" => {
                let v = next(i, "--timeout-ms")?;
                let ms = v
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("некорректный --timeout-ms `{v}`"))?;
                cfg.timeout_ms = ms;
                i += 1;
            }
            "--no-inline-fns" => cfg.inline_fns = false,
            other => return Err(format!("неизвестный аргумент `{other}`")),
        }
        i += 1;
    }
    // Объединённый список: 6 встроенных в прежнем порядке, затем extra в
    // порядке появления --extra-variant в argv (порядок --variants не важен).
    let mut all_variants = builtin_variants();
    for spec in &extra_specs {
        let extra = parse_extra_variant(spec, &all_variants)?;
        all_variants.push(extra);
    }
    let builtin_len = BUILTIN_VARIANTS.len();
    // Без --variants выбираются только 6 встроенных: задание --extra-variant
    // само по себе не меняет набор прогона по умолчанию.
    cfg.variants = match &variants_spec {
        Some(text) => parse_variants(text, &all_variants)?,
        None => (0..builtin_len).collect(),
    };
    cfg.all_variants = all_variants;
    if let Some(dir) = repro_dir_opt {
        cfg.repro_dir = dir;
    } else if cfg.level >= 6 {
        cfg.repro_dir = PathBuf::from("docs/repro/stage43");
    }
    Ok(cfg)
}

/// Сравнить ожидание модели с фактическим запуском нативного ELF.
/// Логика сравнения — общая (`sandyc::verify::compare_observables`); здесь
/// только прежние тексты сообщений стенда.
fn compare(expected: &RunOutcome, actual: &RunOutcome) -> Result<(), String> {
    let comparison = compare_observables(expected, actual);
    let Some(diff) = comparison.differences.first() else {
        return Ok(());
    };
    match diff.observable {
        "exit_status" => Err(format!(
            "исход: модель {}, натив {}",
            expected.verdict.describe(),
            actual.verdict.describe()
        )),
        "stdout" => Err(format!(
            "stdout отличается: модель {} байт, натив {} байт (первые различия: {:?} vs {:?})",
            expected.stdout.len(),
            actual.stdout.len(),
            preview(&expected.stdout),
            preview(&actual.stdout)
        )),
        _ => Err(format!(
            "неожиданный stderr нативного ELF: {:?}",
            String::from_utf8_lossy(&actual.stderr)
        )),
    }
}

fn preview(bytes: &[u8]) -> String {
    let limit = 64usize.min(bytes.len());
    let mut out = String::new();
    for &b in &bytes[..limit] {
        if b.is_ascii_graphic() || b == b' ' || b == b'\n' {
            out.push(b as char);
        } else {
            out.push('.');
        }
    }
    if bytes.len() > limit {
        out.push('…');
    }
    out
}

/// Запустить модель на исходнике; `Err` — программа не проходит front-end
/// или исход модели вне эталонной модели (это ошибка генератора/стенда,
/// не программы).
fn join_diagnostics(errs: &[Diagnostic]) -> String {
    errs.iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

fn run_model(path: &Path, max_steps: u64) -> Result<RunOutcome, String> {
    let (mut prog, files) = frontend::load_module(path).map_err(|errs| {
        let prefix = match errs.first().map(|d| d.stage) {
            Some(Stage::Lex) => "лексер",
            Some(Stage::Parse) => "парсер",
            Some(Stage::Io) => "io",
            Some(Stage::Sema) => "sema",
            _ => "ошибка",
        };
        format!("{prefix}: {}", join_diagnostics(&errs))
    })?;
    if let Err(mut errs) = sandyc::consts::resolve(&mut prog) {
        frontend::annotate_origin(&mut errs, &files);
        return Err(format!("sema: {}", join_diagnostics(&errs)));
    }
    if let Err(mut errs) = sema::check(&prog) {
        frontend::annotate_origin(&mut errs, &files);
        return Err(format!("sema: {}", join_diagnostics(&errs)));
    }
    sandyc::scope::resolve(&mut prog);
    let result = run_model_limited(&prog, max_steps, 0, &[]);
    outcome_to_run(&result)
}

/// Итог по одному seed: генерация + проверка исходника.
fn check_seed(cfg: &Config, seed: u64, workdir: &Path) -> Vec<String> {
    let Ok(src) = generate(GenOptions {
        seed,
        level: cfg.level,
        inline_fns: cfg.inline_fns,
    }) else {
        return vec![format!("generator: ошибка генерации для seed {seed}")];
    };
    let problems = check_source(cfg, &src, workdir);
    if !problems.is_empty() {
        let minimized = minimize_source(cfg, &src, workdir);
        save_repro(cfg, seed, &src, &problems, minimized.as_ref());
    }
    problems
}

/// Проверить один исходник: модель против всех выбранных вариантов
/// компиляции (без сохранения репро).
fn check_source(cfg: &Config, src: &str, workdir: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let sl_path = workdir.join("prog.sl");
    if let Err(e) = fs::write(&sl_path, src) {
        problems.push(format!("запись исходника: {e}"));
        return problems;
    }

    let model = match run_model(&sl_path, cfg.max_steps) {
        Ok(m) => m,
        Err(msg) => {
            problems.push(format!("{msg}"));
            return problems;
        }
    };

    // Компиляция и запуск каждого варианта.
    let mut outcomes: Vec<Option<RunOutcome>> = Vec::with_capacity(cfg.variants.len());
    for &vi in &cfg.variants {
        let variant = &cfg.all_variants[vi];
        let exe = workdir.join(format!("prog-{}", variant.name));
        let out = Command::new(&cfg.sandyc)
            .arg(&sl_path)
            .args(&variant.flags)
            .arg("-o")
            .arg(&exe)
            .output();
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                problems.push(format!(
                    "вариант {}: не удалось запустить компилятор `{}`: {e}",
                    variant.name,
                    cfg.sandyc.display()
                ));
                outcomes.push(None);
                continue;
            }
        };
        if !out.status.success() {
            problems.push(format!(
                "вариант {}: компиляция не удалась: {}",
                variant.name,
                preview(&out.stderr)
            ));
            outcomes.push(None);
            continue;
        }
        let run = match run_elf_limited(
            &exe,
            workdir,
            &RunLimits {
                timeout_ms: cfg.timeout_ms,
                memory_bytes: 0,
                max_output_bytes: 0,
            },
        ) {
            Ok(r) => r,
            Err(e) => {
                problems.push(format!("вариант {}: {e}", variant.name));
                outcomes.push(None);
                continue;
            }
        };
        if let Err(msg) = compare(&model, &run) {
            problems.push(format!("вариант {} vs модель: {msg}", variant.name));
        }
        outcomes.push(Some(run));
    }
    // Сравнение вариантов между собой против default (если он выбран).
    let default_idx = cfg
        .variants
        .iter()
        .position(|&vi| cfg.all_variants[vi].name == "default");
    if let Some(di) = default_idx {
        if let Some(Some(def)) = outcomes.get(di) {
            for (pos, &vi) in cfg.variants.iter().enumerate() {
                if pos == di {
                    continue;
                }
                if let Some(Some(other)) = outcomes.get(pos) {
                    if other.verdict != def.verdict {
                        problems.push(format!(
                            "вариант {} vs default: исход {} против {}",
                            cfg.all_variants[vi].name,
                            other.verdict.describe(),
                            def.verdict.describe()
                        ));
                    } else if other.stdout != def.stdout {
                        problems.push(format!(
                            "вариант {} vs default: stdout отличается",
                            cfg.all_variants[vi].name
                        ));
                    }
                }
            }
        }
    }
    problems
}

/// Свойство минимизации: программа проходит front-end и стенд сообщает
/// расхождение (ошибка лексера/парсера/sema после удаления строк —
/// не «интересно», это просто сломанная программа).
fn is_interesting(cfg: &Config, src: &str, workdir: &Path) -> Option<Vec<String>> {
    let problems = check_source(cfg, src, workdir);
    if problems.is_empty() {
        return None;
    }
    let broken = problems.iter().any(|p| {
        p.contains("лексер:")
            || p.contains("парсер:")
            || p.contains("sema:")
            || p.contains("запись исходника")
    });
    if broken {
        return None;
    }
    Some(problems)
}

/// Границы верхнеуровневых форм (`(fn …)` / `(inline fn …)`) по номерам
/// строк включительно. Комментарии и строковые литералы не считаются.
fn top_level_blocks(lines: &[String]) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if depth == 0 && !in_str && (trimmed.is_empty() || trimmed.starts_with(';')) {
            continue;
        }
        let mut opened = false;
        for ch in line.chars() {
            if in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                ';' => break,
                '(' => {
                    if depth == 0 {
                        opened = true;
                        start = i;
                    }
                    depth += 1;
                }
                ')' => depth -= 1,
                _ => {}
            }
        }
        let _ = opened;
        if depth == 0 && !in_str && !trimmed.is_empty() && !trimmed.starts_with(';') {
            blocks.push((start, i));
        }
    }
    blocks
}

/// Минимизация failing case: сначала удаляются целиком верхнеуровневые
/// функции (кроме `_start`), затем delta-debugging по строкам (ddmin):
/// удаляем группы строк, пока свойство «стенд видит расхождение»
/// сохраняется. Возвращает `(минимизированный_исходник, его_проблемы)`.
fn minimize_source(cfg: &Config, src: &str, workdir: &Path) -> Option<(String, Vec<String>)> {
    is_interesting(cfg, src, workdir)?;
    let mut lines: Vec<String> = src.lines().map(|s| s.to_string()).collect();

    // 1. Удаление целых верхнеуровневых форм (кроме `_start`).
    loop {
        let mut removed = false;
        for (s, e) in top_level_blocks(&lines) {
            if lines[s..=e].iter().any(|l| l.contains("(fn _start")) {
                continue;
            }
            let mut cand = lines[..s].to_vec();
            cand.extend_from_slice(&lines[e + 1..]);
            let text = cand.join("\n") + "\n";
            if is_interesting(cfg, &text, workdir).is_some() {
                lines = cand;
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }

    // 2. ddmin по строкам.
    let mut n = 2usize;
    while lines.len() >= 2 {
        let chunk = lines.len().div_ceil(n).max(1);
        let mut reduced = false;
        let mut start = 0usize;
        while start < lines.len() {
            let end = (start + chunk).min(lines.len());
            let mut cand = lines[..start].to_vec();
            cand.extend_from_slice(&lines[end..]);
            if !cand.is_empty() {
                let text = cand.join("\n") + "\n";
                if is_interesting(cfg, &text, workdir).is_some() {
                    lines = cand;
                    reduced = true;
                    continue;
                }
            }
            start = end;
        }
        if reduced {
            n = (n - 1).max(2);
        } else if n >= lines.len() {
            break;
        } else {
            n = (n * 2).min(lines.len());
        }
    }

    // 3. После удаления строк могут осиротеть функции — ещё раз пробуем
    // удалить целые верхнеуровневые формы.
    loop {
        let mut removed = false;
        for (s, e) in top_level_blocks(&lines) {
            if lines[s..=e].iter().any(|l| l.contains("(fn _start")) {
                continue;
            }
            let mut cand = lines[..s].to_vec();
            cand.extend_from_slice(&lines[e + 1..]);
            let text = cand.join("\n") + "\n";
            if is_interesting(cfg, &text, workdir).is_some() {
                lines = cand;
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }

    let text = format!("{}\n", lines.join("\n"));
    let problems = is_interesting(cfg, &text, workdir)?;
    Some((text, problems))
}

fn save_repro(
    cfg: &Config,
    seed: u64,
    src: &str,
    problems: &[String],
    minimized: Option<&(String, Vec<String>)>,
) {
    if let Err(e) = fs::create_dir_all(&cfg.repro_dir) {
        eprintln!("sldiff: не удалось создать каталог репро: {e}");
        return;
    }
    let stem = format!("seed-{seed}-L{}", cfg.level);
    let sl_path = cfg.repro_dir.join(format!("{stem}.sl"));
    let report_path = cfg.repro_dir.join(format!("{stem}.report.txt"));
    if let Err(e) = fs::write(&sl_path, src) {
        eprintln!("sldiff: не удалось сохранить исходник репро: {e}");
        return;
    }
    let mut report = String::new();
    let _ = writeln!(report, "seed: {seed}");
    let _ = writeln!(report, "level: L{}", cfg.level);
    let _ = writeln!(report, "inline_fns: {}", cfg.inline_fns);
    let _ = writeln!(report, "sandyc: {}", cfg.sandyc.display());
    let _ = writeln!(report, "source: {}", sl_path.display());
    let _ = writeln!(report, "problems:");
    for p in problems {
        let _ = writeln!(report, "  - {p}");
    }
    if let Some((min_src, min_problems)) = minimized {
        let min_path = cfg.repro_dir.join(format!("{stem}.min.sl"));
        match fs::write(&min_path, min_src) {
            Ok(()) => {
                let _ = writeln!(report, "minimized: {}", min_path.display());
                let _ = writeln!(
                    report,
                    "minimized_lines: original {} -> {}",
                    src.lines().count(),
                    min_src.lines().count()
                );
                let _ = writeln!(report, "problems_minimized:");
                for p in min_problems {
                    let _ = writeln!(report, "  - {p}");
                }
            }
            Err(e) => {
                eprintln!("sldiff: не удалось сохранить минимизированный исходник: {e}");
            }
        }
    } else {
        let _ = writeln!(report, "minimized: (не удалось)");
    }
    if let Err(e) = fs::write(&report_path, report) {
        eprintln!("sldiff: не удалось сохранить отчёт репро: {e}");
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cfg = match parse_args(&args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("sldiff: error: {msg}");
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    };

    let workdir = env::temp_dir().join(format!("sldiff-{}", std::process::id()));
    let _ = fs::remove_dir_all(&workdir);
    if let Err(e) = fs::create_dir_all(&workdir) {
        eprintln!("sldiff: error: не удалось создать рабочий каталог: {e}");
        std::process::exit(2);
    }

    let mut ok = 0u64;
    let mut fail = 0u64;
    for offset in 0..cfg.count {
        let seed = cfg.seed0.wrapping_add(offset);
        let problems = check_seed(&cfg, seed, &workdir);
        if problems.is_empty() {
            ok += 1;
        } else {
            fail += 1;
            for p in &problems {
                println!("MISMATCH seed={seed} level=L{}: {p}", cfg.level);
            }
        }
    }
    let _ = fs::remove_dir_all(&workdir);
    println!(
        "sldiff: seeds={} ok={ok} fail={fail} (level L{})",
        cfg.count, cfg.level
    );
    if fail > 0 {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config, String> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse_args(&owned)
    }

    fn selected<'a>(cfg: &'a Config) -> Vec<&'a Variant> {
        cfg.variants
            .iter()
            .map(|&vi| &cfg.all_variants[vi])
            .collect()
    }

    fn names(cfg: &Config) -> Vec<&str> {
        cfg.all_variants.iter().map(|v| v.name.as_str()).collect()
    }

    #[test]
    fn default_variants_unchanged_without_extra() {
        let cfg = parse(&[]).unwrap();
        assert_eq!(
            names(&cfg),
            [
                "default",
                "no-vec",
                "no-inline",
                "vec-reduce",
                "no-vec-reduce",
                "bounds-check"
            ]
        );
        assert_eq!(cfg.variants, vec![0, 1, 2, 3, 4, 5]);
        let flags: Vec<Vec<String>> = cfg.all_variants.iter().map(|v| v.flags.clone()).collect();
        assert_eq!(
            flags,
            vec![
                Vec::<String>::new(),
                vec!["--no-vec".to_string()],
                vec!["--no-inline".to_string()],
                vec!["--vec-reduce".to_string()],
                vec!["--no-vec".to_string(), "--vec-reduce".to_string()],
                vec!["--bounds-check".to_string()],
            ]
        );

        // `--variants all` без extra — ровно 6 встроенных.
        let cfg = parse(&["--variants", "all"]).unwrap();
        assert_eq!(cfg.variants, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn extra_variant_pass_differential_flags() {
        let cfg = parse(&[
            "--extra-variant",
            "p_off=--opt-disable constant_folding,dead_code_elimination",
            "--variants",
            "default,p_off",
        ])
        .unwrap();
        assert_eq!(
            names(&cfg),
            [
                "default",
                "no-vec",
                "no-inline",
                "vec-reduce",
                "no-vec-reduce",
                "bounds-check",
                "p_off"
            ]
        );
        let sel = selected(&cfg);
        assert_eq!(sel.len(), 2);
        assert_eq!(sel[0].name, "default");
        assert!(sel[0].flags.is_empty());
        assert_eq!(sel[1].name, "p_off");
        assert_eq!(
            sel[1].flags,
            vec!["--opt-disable", "constant_folding,dead_code_elimination"]
        );
    }

    #[test]
    fn extra_variant_order_of_cli_flags_does_not_matter() {
        let cfg1 = parse(&[
            "--variants",
            "p_b,p_a",
            "--extra-variant",
            "p_a=--no-vec",
            "--extra-variant",
            "p_b=--bounds-check",
        ])
        .unwrap();
        let cfg2 = parse(&[
            "--extra-variant",
            "p_b=--bounds-check",
            "--extra-variant",
            "p_a=--no-vec",
            "--variants",
            "p_b,p_a",
        ])
        .unwrap();
        for cfg in [&cfg1, &cfg2] {
            let sel = selected(cfg);
            assert_eq!(sel.len(), 2);
            assert_eq!(sel[0].name, "p_b");
            assert_eq!(sel[0].flags, vec!["--bounds-check"]);
            assert_eq!(sel[1].name, "p_a");
            assert_eq!(sel[1].flags, vec!["--no-vec"]);
        }
        // Объединённый список следует порядку объявления extra.
        assert_eq!(&names(&cfg1)[6..], ["p_a", "p_b"]);
        assert_eq!(&names(&cfg2)[6..], ["p_b", "p_a"]);
    }

    #[test]
    fn extra_variant_empty_args_allowed() {
        let cfg = parse(&["--extra-variant", "empty=", "--variants", "empty"]).unwrap();
        let sel = selected(&cfg);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].name, "empty");
        assert!(sel[0].flags.is_empty());

        let cfg = parse(&["--extra-variant", "empty=   ", "--variants", "empty"]).unwrap();
        let sel = selected(&cfg);
        assert_eq!(sel.len(), 1);
        assert!(sel[0].flags.is_empty());
    }

    #[test]
    fn extra_variants_with_all_and_without_variants() {
        let cfg = parse(&[
            "--extra-variant",
            "p1=--bounds-check --opt-disable copy_propagation",
            "--extra-variant",
            "p2=--no-vec",
            "--extra-variant",
            "p3=",
            "--variants",
            "all",
        ])
        .unwrap();
        assert_eq!(
            names(&cfg),
            [
                "default",
                "no-vec",
                "no-inline",
                "vec-reduce",
                "no-vec-reduce",
                "bounds-check",
                "p1",
                "p2",
                "p3"
            ]
        );
        assert_eq!(cfg.variants, (0..9).collect::<Vec<usize>>());
        assert_eq!(
            cfg.all_variants[6].flags,
            vec!["--bounds-check", "--opt-disable", "copy_propagation"]
        );
        assert!(cfg.all_variants[8].flags.is_empty());

        // --extra-variant без --variants: набор прогона — только 6 встроенных.
        let cfg = parse(&["--extra-variant", "p_off=--opt-disable constant_folding"]).unwrap();
        assert_eq!(names(&cfg).len(), 7);
        assert_eq!(cfg.variants, vec![0, 1, 2, 3, 4, 5]);

        // Повторный --variants: выигрывает последний.
        let cfg = parse(&[
            "--extra-variant",
            "p_off=--opt-disable constant_folding",
            "--variants",
            "default",
            "--variants",
            "p_off",
        ])
        .unwrap();
        assert_eq!(cfg.variants, vec![6]);
    }

    #[test]
    fn extra_variant_parse_errors() {
        let cases: &[&[&str]] = &[
            // нет `=`
            &["--extra-variant", "p_off"],
            // пустое имя
            &["--extra-variant", "=--no-vec"],
            // плохие имена: пробел, запятая, слэш, `..`, ведущий `-`, цифра
            &["--extra-variant", "p x=1"],
            &["--extra-variant", "a,b=1"],
            &["--extra-variant", "a/b=1"],
            &["--extra-variant", "..=1"],
            &["--extra-variant", "-x=1"],
            &["--extra-variant", "1p=1"],
            // дубликат среди extra
            &[
                "--extra-variant",
                "p=--no-vec",
                "--extra-variant",
                "p=--vec-reduce",
            ],
            // совпадение с каждым встроенным именем
            &["--extra-variant", "default=--no-vec"],
            &["--extra-variant", "no-vec=--no-inline"],
            &["--extra-variant", "no-inline=--no-vec"],
            &["--extra-variant", "vec-reduce=--no-vec"],
            &["--extra-variant", "no-vec-reduce=--no-vec"],
            &["--extra-variant", "bounds-check=--no-vec"],
            // служебное имя all
            &["--extra-variant", "all=--no-vec"],
            // неизвестное имя в --variants
            &["--variants", "nope"],
            // неизвестное имя extra, не добавленное через --extra-variant
            &["--variants", "default,p_off"],
            // отсутствует значение
            &["--extra-variant"],
            // следующий аргумент — другой флаг (нет `=`)
            &["--extra-variant", "--variants"],
        ];
        for args in cases {
            let res = parse(args);
            assert!(res.is_err(), "ожидалась ошибка для {args:?}");
        }
    }
}
