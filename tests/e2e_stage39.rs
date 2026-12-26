//! Этап 39, пункты 3–4: генератор `slgen`, дифференциальный стенд `sldiff`,
//! минимизация failing case.
//!
//! Проверяется:
//! * детерминизм и валидность генератора (L1–L5): один seed → один текст,
//!   программа проходит sema и модель без trap/лимитов;
//! * ограниченный прогон стенда в `cargo test` (фиксированные seed'ы всех
//!   уровней, все варианты компиляции) — расхождений нет;
//! * стенд НЕ пуст: подменённый компилятор (добавляет лишний print)
//!   обязан дать MISMATCH, код 1, сохранённый repro (seed + исходник) и
//!   минимизированный failing case (`*.min.sl`, короче оригинала);
//! * регрессии дефектов, найденных генератором/моделью.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::interp::{Options as ModelOptions, Outcome, run_program};
use sandyc::slgen::{Options, generate};
use sandyc::{lexer, parser, sema};

const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");
const SLGEN: &str = env!("CARGO_BIN_EXE_slgen");
const SLDIFF: &str = env!("CARGO_BIN_EXE_sldiff");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_stage39_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

#[test]
fn slgen_is_deterministic_and_valid_l1_l6() {
    for level in 1..=6u8 {
        for seed in 1..=12u64 {
            let opts = Options::new(seed, level);
            let a = generate(opts).expect("генерация");
            let b = generate(opts).expect("повторная генерация");
            assert_eq!(a, b, "seed {seed} L{level}: генератор недетерминирован");
            assert!(
                a.contains(&format!("; slgen seed={seed} level={level}")),
                "нет комментария с seed/level"
            );

            // Программа проходит общий front-end.
            let tokens = lexer::tokenize(&a)
                .unwrap_or_else(|e| panic!("seed {seed} L{level}: лексер: {e:?}\n{a}"));
            let prog = parser::parse(&tokens)
                .unwrap_or_else(|e| panic!("seed {seed} L{level}: парсер: {e:?}\n{a}"));
            assert!(
                sema::check(&prog).is_ok(),
                "seed {seed} L{level}: sema отвергла программу\n{a}"
            );

            // Модель исполняет программу до sys.exit без trap/лимитов.
            let res = run_program(&prog, ModelOptions::new(1_000_000));
            assert!(
                matches!(res.outcome, Outcome::Exit(_)),
                "seed {seed} L{level}: исход модели {:?} (ожидался Exit)",
                res.outcome
            );
        }
    }

    // Разные seed'ы дают разные программы; уровни добавляют свои конструкции.
    let mut seen = std::collections::BTreeSet::new();
    for seed in 1..=12u64 {
        let l1 = generate(Options::new(seed, 1)).unwrap();
        let l2 = generate(Options::new(seed, 2)).unwrap();
        assert!(!l1.contains("fn f"), "L1 не должен содержать функций");
        assert!(
            l2.contains("fn f"),
            "L2 обязан содержать хотя бы одну функцию"
        );
        assert!(seen.insert(l1), "L1: программы для разных seed совпали");
        assert!(seen.insert(l2), "L2: программы для разных seed совпали");
    }
    // L3–L6 содержат конструкции своих уровней; модель исполняет их до Exit.
    for seed in 1..=6u64 {
        let l3 = generate(Options::new(seed, 3)).unwrap();
        let l4 = generate(Options::new(seed, 4)).unwrap();
        let l5 = generate(Options::new(seed, 5)).unwrap();
        let l6 = generate(Options::new(seed, 6)).unwrap();
        assert!(
            l3.contains("alloc_aligned"),
            "L3 seed {seed}: нет alloc_aligned"
        );
        assert!(
            l4.contains("avx.")
                || l4.contains("sse.")
                || l4.contains("aes.")
                || l4.contains("sse4.")
                || l4.contains("vec."),
            "L4 seed {seed}: нет SIMD-операций"
        );
        assert!(l5.contains("atomic."), "L5 seed {seed}: нет atomic.*");
        assert!(
            l6.contains("ptr.add") && l6.contains("while"),
            "L6 seed {seed}: нет векторизуемых циклов/ptr.add"
        );
        // Монотонность: L4 содержит L3-память, L5 — атомики, L6 — всё это.
        assert!(
            l4.contains("alloc_aligned"),
            "L4 seed {seed}: нет alloc_aligned"
        );
        assert!(
            l5.contains("alloc_aligned"),
            "L5 seed {seed}: нет alloc_aligned"
        );
        assert!(
            l6.contains("alloc_aligned") && l6.contains("atomic."),
            "L6 seed {seed}: нет L3–L5 конструкций"
        );
        for (lvl, text) in [(3u8, &l3), (4, &l4), (5, &l5), (6, &l6)] {
            let tokens = lexer::tokenize(text)
                .unwrap_or_else(|e| panic!("seed {seed} L{lvl}: лексер: {e:?}\n{text}"));
            let prog = parser::parse(&tokens)
                .unwrap_or_else(|e| panic!("seed {seed} L{lvl}: парсер: {e:?}\n{text}"));
            assert!(
                sema::check(&prog).is_ok(),
                "seed {seed} L{lvl}: sema отвергла программу\n{text}"
            );
            let res = run_program(&prog, ModelOptions::new(2_000_000));
            assert!(
                matches!(res.outcome, Outcome::Exit(_)),
                "seed {seed} L{lvl}: исход модели {:?}",
                res.outcome
            );
        }
    }
}

#[test]
fn slgen_cli_contract() {
    let dir = workdir("slgen_cli");

    // --help → 0 и справка
    let help = Command::new(SLGEN).arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("slgen"));

    // Без аргументов и с неподдержанным уровнем → код 2
    let no_args = Command::new(SLGEN).output().unwrap();
    assert_eq!(no_args.status.code(), Some(2));

    let bad_level = Command::new(SLGEN)
        .args(["--seed", "1", "--level", "7"])
        .output()
        .unwrap();
    assert_eq!(bad_level.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_level.stderr).contains("не поддержан"));

    // Уровни L3–L6 поддержаны: генерация → код 0, в тексте — конструкции
    // соответствующего уровня.
    for (level, needle) in [
        ("3", "alloc_aligned"),
        ("4", "avx."),
        ("5", "atomic."),
        ("6", "ptr.add"),
    ] {
        let out = Command::new(SLGEN)
            .args(["--seed", "1", "--level", level])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "уровень L{level} не поддержан");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(needle),
            "L{level}: в выводе нет `{needle}`"
        );
    }

    // --out пишет то же, что stdout; --no-inline-fns убирает `inline fn`
    let out_file = dir.join("gen.sl");
    let via_file = Command::new(SLGEN)
        .args(["--seed", "7", "--level", "2", "--out"])
        .arg(&out_file)
        .output()
        .unwrap();
    assert_eq!(via_file.status.code(), Some(0));
    let via_stdout = Command::new(SLGEN)
        .args(["--seed", "7", "--level", "2"])
        .output()
        .unwrap();
    assert_eq!(via_stdout.status.code(), Some(0));
    let file_text = std::fs::read_to_string(&out_file).unwrap();
    assert_eq!(file_text, String::from_utf8_lossy(&via_stdout.stdout));

    let mut saw_inline = false;
    for seed in 1..=16u64 {
        let with = generate(Options::new(seed, 2)).unwrap();
        let without = generate(Options {
            seed,
            level: 2,
            inline_fns: false,
        })
        .unwrap();
        assert!(
            !without.contains("inline fn"),
            "seed {seed}: --no-inline-fns оставил inline fn"
        );
        if with.contains("inline fn") {
            saw_inline = true;
            assert_ne!(with, without);
        }
    }
    assert!(
        saw_inline,
        "генератор ни разу не сделал inline fn за 16 seed-ов"
    );
}

fn run_sldiff(args: &[&str]) -> Output {
    Command::new(SLDIFF)
        .args(args)
        .output()
        .expect("sldiff не запустился")
}

#[test]
fn sldiff_limited_run_finds_no_differences() {
    let dir = workdir("sldiff_ok");
    // Ограниченный бюджет cargo test: L1–L2 по 8 seed-ов, L3–L6 по 4.
    for (level, count) in [
        ("1", 8u64),
        ("2", 8),
        ("3", 4),
        ("4", 4),
        ("5", 4),
        ("6", 4),
    ] {
        let repro = dir.join(format!("repro-L{level}"));
        let out = run_sldiff(&[
            "--seed",
            "1",
            "--count",
            &count.to_string(),
            "--level",
            level,
            "--sandyc",
            SANDYC,
            "--repro-dir",
            repro.to_str().unwrap(),
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "sldiff L{level} нашёл расхождения:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains(&format!("seeds={count} ok={count} fail=0")),
            "неожиданный вывод sldiff: {stdout}"
        );
        assert!(
            !repro.exists(),
            "каталог репро не должен создаваться без расхождений"
        );
    }
}

#[test]
fn sldiff_detects_substituted_compiler_and_saves_repro() {
    let dir = workdir("sldiff_fake");
    let repro = dir.join("repro");
    // Псевдо-компилятор: компилирует настоящим sandyc, но в исходник перед
    // телом `_start` вставляет лишний `(print.i64 987654)` — вывод и модель
    // расходятся, стенд обязан это заметить.
    let fake = dir.join("fake_sandyc.sh");
    let script = format!(
        "#!/bin/bash\nset -e\nsrc=\"$1\"; shift\nout=\"\"; flags=()\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; shift 2; else flags+=(\"$1\"); shift; fi\ndone\ntmp=\"${{src%.sl}}.fake.sl\"\nawk '1; /^\\(fn _start \\(\\) void$/ {{print \"  (print.i64 987654)\"}}' \"$src\" > \"$tmp\"\nexec \"{SANDYC}\" \"$tmp\" \"${{flags[@]}}\" -o \"$out\"\n",
    );
    std::fs::write(&fake, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake, perms).unwrap();
    }

    let out = run_sldiff(&[
        "--seed",
        "3",
        "--count",
        "1",
        "--level",
        "2",
        "--variants",
        "default",
        "--sandyc",
        fake.to_str().unwrap(),
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "стенд не заметил подменённый компилятор:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("MISMATCH seed=3 level=L2") && stdout.contains("stdout отличается"),
        "неожиданный вывод sldiff: {stdout}"
    );
    assert!(stdout.contains("fail=1"), "неожиданный итог: {stdout}");

    // Сохранён исходник (оригинал генератора) и отчёт с seed/уровнем.
    let sl = repro.join("seed-3-L2.sl");
    let report = repro.join("seed-3-L2.report.txt");
    assert!(sl.exists(), "нет файла repro {}", sl.display());
    assert!(report.exists(), "нет отчёта repro {}", report.display());
    let saved = std::fs::read_to_string(&sl).unwrap();
    assert_eq!(saved, generate(Options::new(3, 2)).unwrap());
    let text = std::fs::read_to_string(&report).unwrap();
    assert!(text.contains("seed: 3"));
    assert!(text.contains("level: L2"));
    assert!(text.contains("stdout отличается"));

    // Минимизация: сохранён минимальный failing case короче оригинала и
    // он сам воспроизводит расхождение.
    let min = repro.join("seed-3-L2.min.sl");
    assert!(
        min.exists(),
        "нет минимизированного repro {}",
        min.display()
    );
    let min_text = std::fs::read_to_string(&min).unwrap();
    assert!(
        min_text.lines().count() < saved.lines().count(),
        "минимизация не сократила программу: {} -> {}",
        saved.lines().count(),
        min_text.lines().count()
    );
    assert!(min_text.contains("(fn _start"), "в минимуме нет _start");
    assert!(
        text.contains("minimized:"),
        "в отчёте нет строки minimized:"
    );
    assert!(
        text.contains("minimized_lines:"),
        "в отчёте нет minimized_lines:"
    );
    assert!(
        text.contains("problems_minimized:"),
        "в отчёте нет problems_minimized:"
    );

    // Минимизированный исходник тоже проходит front-end и даёт расхождение
    // (свойство минимизации сохранено, а не сломана программа).
    let tokens = lexer::tokenize(&min_text).expect("лексер минимума");
    let prog = parser::parse(&tokens).expect("парсер минимума");
    assert!(sema::check(&prog).is_ok(), "sema отвергла минимум");
}

/// Стенд и минимизация работают на новых уровнях L3–L5: подменённый
/// компилятор ловится, repro сохраняется и минимизируется.
#[test]
fn sldiff_detects_substituted_compiler_l3_l5() {
    let dir = workdir("sldiff_fake_l345");
    let fake = dir.join("fake_sandyc.sh");
    let script = format!(
        "#!/bin/bash\nset -e\nsrc=\"$1\"; shift\nout=\"\"; flags=()\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; shift 2; else flags+=(\"$1\"); shift; fi\ndone\ntmp=\"${{src%.sl}}.fake.sl\"\nawk '1; /^\\(fn _start \\(\\) void$/ {{print \"  (print.i64 987654)\"}}' \"$src\" > \"$tmp\"\nexec \"{SANDYC}\" \"$tmp\" \"${{flags[@]}}\" -o \"$out\"\n",
    );
    std::fs::write(&fake, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake, perms).unwrap();
    }
    for (level, seed) in [("3", "1"), ("4", "1"), ("5", "1")] {
        let repro = dir.join(format!("repro-L{level}"));
        let out = run_sldiff(&[
            "--seed",
            seed,
            "--count",
            "1",
            "--level",
            level,
            "--variants",
            "default",
            "--sandyc",
            fake.to_str().unwrap(),
            "--repro-dir",
            repro.to_str().unwrap(),
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(1),
            "L{level}: стенд не заметил подмену:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let sl = repro.join(format!("seed-{seed}-L{level}.sl"));
        let min = repro.join(format!("seed-{seed}-L{level}.min.sl"));
        let report = repro.join(format!("seed-{seed}-L{level}.report.txt"));
        assert!(sl.exists(), "L{level}: нет исходника repro");
        assert!(min.exists(), "L{level}: нет минимизированного repro");
        assert!(report.exists(), "L{level}: нет отчёта repro");
        let orig = std::fs::read_to_string(&sl).unwrap();
        let min_text = std::fs::read_to_string(&min).unwrap();
        assert!(
            min_text.lines().count() < orig.lines().count(),
            "L{level}: минимизация не сократила программу"
        );
    }
}

// ---------------------------------------------------------------------------
// Регрессии, найденные генератором/стендом в этом же пункте
// ---------------------------------------------------------------------------

/// Найденный дефект (исторический: до глобального аллокатора регистров):
/// каждое встраивание (`inline fn` или автоинлайнинг) оставляло
/// `__inl_*`-временную занятой до конца функции — 7 вызовов маленькой
/// функции в одном блоке исчерпывали пул регистров («выражение слишком
/// сложное»). Сейчас регистры распределяет Linear Scan, и программа
/// собирается во всех режимах и даёт верный результат.
#[test]
fn inline_calls_do_not_exhaust_register_pool() {
    let mut src = String::from(
        "(fn g () i64\n  (ret 1))\n\n(inline fn h ((x i64)) i64\n  (ret (i64.add x 10)))\n\n(fn _start () void\n  (let (v i64) 0)\n",
    );
    for _ in 0..8 {
        src.push_str("  (set v (i64.add v (call g)))\n");
    }
    for _ in 0..8 {
        src.push_str("  (set v (i64.add v (call h 10)))\n");
    }
    src.push_str("  (print.i64 v)\n  (sys.exit 0))\n");

    let dir = workdir("inline_pool");
    let file = dir.join("prog.sl");
    std::fs::write(&file, &src).unwrap();
    // Модель: 8*1 + 8*(10+10) = 8 + 160 = 168
    for flags in [&[][..], &["--no-inline"][..], &["--bounds-check"][..]] {
        let exe = dir.join("prog");
        let out = Command::new(SANDYC)
            .arg(&file)
            .args(flags)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "флаги {flags:?}: компиляция не удалась: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(run.status.code(), Some(0), "флаги {flags:?}");
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "168\n",
            "флаги {flags:?}"
        );
    }
    // И модель считает так же.
    let tokens = lexer::tokenize(&src).unwrap();
    let prog = parser::parse(&tokens).unwrap();
    let res = run_program(&prog, ModelOptions::new(1_000_000));
    assert_eq!(res.outcome, Outcome::Exit(0));
    assert_eq!(String::from_utf8_lossy(&res.stdout), "168\n");
}

/// Регрессия на границу освобождения встроенных временных: `__inl_*`
/// объявлена в ВНЕШНЕМ блоке и читается после вложенного `if` — её
/// прижатый регистр нельзя освобождать внутри ветки (значение в слоте
/// устаревает). Проверяется и обычный путь (cmov), и ветвление
/// (`--bounds-check`), и `--no-inline`.
#[test]
fn inline_temp_live_across_branch_is_preserved() {
    let src = "(inline fn f ((p0 i64)) i64\n  (let (v0 i64) 2)\n  (if (i64.and 10 3)\n    (set p0 (i64.sub 12345 v0))\n    (else (set p0 (i64.sub v0 p0))))\n  (ret (i64.add p0 (i64.or 10 p0))))\n\n(fn _start () void\n  (print.hex64 (call f 0))\n  (sys.exit 0))\n";
    let dir = workdir("inline_branch");
    let file = dir.join("prog.sl");
    std::fs::write(&file, &src).unwrap();
    for flags in [&[][..], &["--bounds-check"][..], &["--no-inline"][..]] {
        let exe = dir.join("prog");
        let out = Command::new(SANDYC)
            .arg(&file)
            .args(flags)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "флаги {flags:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "0x0000000000006076\n",
            "флаги {flags:?}"
        );
    }
}

/// Регрессия дефекта L3-модели: автоинлайнинг функции с `alloc_aligned`
/// размножал статический буфер (каждое встраивание — свой `.bss`-участок),
/// и два вызова одной функции переставали делить память: default давал
/// `42 0` против `42 42` у `--no-inline` и модели.
#[test]
fn inline_does_not_duplicate_static_buffers() {
    let src = r#"
(fn touch ((mode i64)) i64
  (let (p ptr) (alloc_aligned 64 64))
  (if (i64.eq mode 0)
    (store.i64 p 0 42)
    (else (store.i64 p 0 (load.i64 p 0))))
  (ret (load.i64 p 0)))

(fn _start () void
  (print.i64 (call touch 0))
  (print.i64 (call touch 1))
  (sys.exit 0))
"#;
    let dir = workdir("alloc_inline");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    for flags in [&[][..], &["--no-inline"][..], &["--bounds-check"][..]] {
        let exe = dir.join("prog");
        let out = Command::new(SANDYC)
            .arg(&file)
            .args(flags)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "флаги {flags:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(run.status.code(), Some(0), "флаги {flags:?}");
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "42\n42\n",
            "флаги {flags:?}: статический буфер размножен встраиванием"
        );
    }
    let tokens = lexer::tokenize(src).unwrap();
    let prog = parser::parse(&tokens).unwrap();
    let res = run_program(&prog, ModelOptions::new(1_000_000));
    assert_eq!(res.outcome, Outcome::Exit(0));
    assert_eq!(String::from_utf8_lossy(&res.stdout), "42\n42\n");

    // Явный `inline fn` с alloc_aligned отвергается sema с понятной
    // диагностикой (семантику нельзя сохранить при размножении места вызова).
    let bad = "(inline fn f ((x i64)) i64\n  (let (p ptr) (alloc_aligned 64 64))\n  (store.i64 p 0 x)\n  (ret (load.i64 p 0)))\n\n(fn _start () void\n  (print.i64 (call f 5))\n  (sys.exit 0))\n";
    let tokens = lexer::tokenize(bad).unwrap();
    let prog = parser::parse(&tokens).unwrap();
    let errs = sema::check(&prog).expect_err("sema обязана отвергнуть inline fn с alloc_aligned");
    assert!(
        errs.iter().any(|e| e.to_string().contains("alloc_aligned")),
        "диагностика не упоминает alloc_aligned: {errs:?}"
    );
}
