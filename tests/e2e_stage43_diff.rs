//! Этап 43, пункт 3: differential testing векторизованных и невекторизованных
//! вариантов одних программ (`default`, `--no-vec`, `--vec-reduce`,
//! `--no-vec --vec-reduce`, `--bounds-check`).
//!
//! Проверяется:
//! * генератор L6 строит программы с масками, редукциями, хвостами, алиасами
//!   и границами N; диагностика подтверждает, что циклы действительно
//!   векторизуются/отвергаются по ожидаемым причинам;
//! * `sldiff` с вариантом `no-vec-reduce` и остальными четырьмя не находит
//!   расхождений на L6 (модель, default и все варианты совпадают побитово);
//! * целевые программы для масок, редукций (включая знак нуля), хвостов,
//!   алиасов и граничных N совпадают с эталонной моделью во всех пяти
//!   вариантах;
//! * расхождение, возникающее только в одном варианте (`--vec-reduce`),
//!   ловится, минимизируется и сохраняется в repro-каталог.

use std::path::{Path, PathBuf};
use std::process::Command;

use sandyc::interp::{Options as ModelOptions, Outcome, run_program};
use sandyc::slgen::{Options as GenOptions, generate};
use sandyc::{lexer, parser, sema};

const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");
const SLDIFF: &str = env!("CARGO_BIN_EXE_sldiff");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s43diff_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn run_sldiff(args: &[&str]) -> std::process::Output {
    Command::new(SLDIFF)
        .args(args)
        .output()
        .expect("sldiff не запустился")
}

fn collect_generated(seed: u64) -> String {
    generate(GenOptions::new(seed, 6)).expect("генерация L6")
}

fn compile_diag(dir: &Path, src: &str, flags: &[&str]) -> (PathBuf, String) {
    std::fs::create_dir_all(dir).expect("каталог для compile_diag");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let exe = dir.join("prog");
    let out = Command::new(SANDYC)
        .arg(&file)
        .args(flags)
        .arg("--diagnostics=json")
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("sandyc не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась ({flags:?}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (exe, String::from_utf8_lossy(&out.stdout).to_string())
}

/// Генератор L6 и стенд: все категории присутствуют и реально векторизуются;
/// пять вариантов (плюс no-inline по умолчанию) дают 0 расхождений.
#[test]
fn l6_generator_and_sldiff_cover_vector_variants() {
    let dir = workdir("l6_cover");
    // Стенд печатает no-vec-reduce в справке и принимает его как вариант.
    let help = run_sldiff(&["--help"]);
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("no-vec-reduce"), "{help_text}");
    assert!(help_text.contains("L1–L6"), "{help_text}");

    for seed in 1..=4u64 {
        let src = collect_generated(seed);
        assert_eq!(src, collect_generated(seed), "generator недетерминирован");
        assert!(src.contains("ptr.add"), "L6 seed {seed}: нет ptr.add");
        assert!(
            src.contains("i64.lt") && src.contains("(while"),
            "L6 seed {seed}: нет циклов"
        );
        let (exe, json) = compile_diag(&dir.join(format!("s{seed}")), &src, &["--vec-reduce"]);
        for reason in [
            "applied_masked",
            "applied_reduction",
            "applied_elementwise",
            "possible_alias",
        ] {
            assert!(
                json.contains(&format!("\"status\":\"applied\",\"reason\":\"{reason}\""))
                    || (reason == "possible_alias"
                        && json.contains(
                            "\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"possible_alias\""
                        )),
                "seed {seed}: в диагностике нет {reason}:\n{json}"
            );
        }
        // Оба варианта без авто-векторизации не дают оптимизационных заметок.
        for flags in [&["--no-vec"][..], &["--no-vec", "--vec-reduce"][..]] {
            let (_, j) = compile_diag(
                &dir.join(format!("s{seed}_{}", flags.join(""))),
                &src,
                flags,
            );
            assert!(
                j.contains("\"optimizations\":[]"),
                "seed {seed} {flags:?}: неожиданные оптимизации:\n{j}"
            );
        }
        let (want_code, want_out) = model_outcome(&src);
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(run.status.code(), Some(want_code), "seed {seed}");
        assert_eq!(run.stdout, want_out, "seed {seed}: stdout против модели");
    }

    // Явный целевой набор из пяти вариантов плана и вариант по умолчанию
    // (шесть вариантов, включая no-inline).
    for variants in [
        "default,no-vec,vec-reduce,no-vec-reduce,bounds-check",
        "all",
    ] {
        let repro = dir.join(format!("repro-{variants}"));
        let out = run_sldiff(&[
            "--seed",
            "1",
            "--count",
            "4",
            "--level",
            "6",
            "--variants",
            variants,
            "--sandyc",
            SANDYC,
            "--repro-dir",
            repro.to_str().unwrap(),
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "sldiff L6 ({variants}):\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("seeds=4 ok=4 fail=0 (level L6)"),
            "неожиданный вывод sldiff: {stdout}"
        );
        assert!(!repro.exists(), "repro не должен создаваться без ошибок");
    }
}

fn model_outcome(src: &str) -> (i32, Vec<u8>) {
    let tokens = lexer::tokenize(src).expect("лексер");
    let prog = parser::parse(&tokens).expect("парсер");
    sema::check(&prog).expect("sema");
    let res = run_program(&prog, ModelOptions::new(5_000_000));
    match res.outcome {
        Outcome::Exit(code) => (code, res.stdout),
        other => panic!("модель не дошла до Exit: {other:?}\n{src}"),
    }
}

/// Компилирует программу пятью вариантами плана и сверяет ELF с моделью
/// побитово (код возврата и stdout).
fn assert_five_variants_match_model(name: &str, src: &str) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let (want_code, want_out) = model_outcome(src);
    let variants: &[&[&str]] = &[
        &[],
        &["--no-vec"],
        &["--vec-reduce"],
        &["--no-vec", "--vec-reduce"],
        &["--bounds-check"],
    ];
    for (idx, flags) in variants.iter().enumerate() {
        let exe = dir.join(format!("prog{idx}"));
        let out = Command::new(SANDYC)
            .arg(&file)
            .args(*flags)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("sandyc не запустился");
        assert!(
            out.status.success(),
            "{name} {flags:?}: компиляция: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(&exe).output().expect("ELF не запустился");
        assert_eq!(
            run.status.code(),
            Some(want_code),
            "{name} {flags:?}: код возврата"
        );
        assert_eq!(
            run.stdout, want_out,
            "{name} {flags:?}: stdout против модели"
        );
        assert!(
            run.stderr.is_empty(),
            "{name} {flags:?}: неожиданный stderr: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

/// Целевые программы: маски + хвост, редукция со знаком нуля, алиасы
/// (same-base и overlapping), граничные N (отрицательный INIT, N=0, i64::MAX).
#[test]
fn targeted_vectorization_cases_match_model_in_all_variants() {
    // 1. Маска с двумя условиями (`and`) и хвостом N=13 (f64, lanes=4).
    let masks = r#"
(fn _start () void
  (let (a ptr) (alloc_aligned 512 64))
  (let (b ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 13)
    (store.f64 a (i64.mul k 8) (i64.to_f64 (i64.sub k 6)))
    (store.f64 b (i64.mul k 8) (i64.to_f64 k))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (let (v f64) (load.f64 a (i64.mul i 8)))
    (let (r f64) (load.f64 b (i64.mul i 8)))
    (if (f64.gt v 0.0)
        (set r (f64.add r v))
        (else (set r (f64.sub r v))))
    (if (i64.and (f64.ge v -2.0) (f64.lt v 4.0))
        (set r (f64.mul r 0.5)))
    (store.f64 b (i64.mul i 8) r)
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 13)
    (print.hex64 (load.i64 b (i64.mul j 8)))
    (set j (i64.add j 1)))
  (sys.exit 0))
"#;
    assert_five_variants_match_model("masks", masks);

    // 2. Маскированная редукция f64: все слагаемые -0.0, INIT_ACC=-0.0,
    // N=19 (векторный блок 16 + хвост 3); результат обязан остаться -0.0.
    let red = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 19)
    (store.f64 x (i64.mul k 8) (f64.div 0.0 -1.0))
    (set k (i64.add k 1)))
  (let (acc f64) (f64.div 0.0 -1.0))
  (let (i i64) 0)
  (while (i64.lt i 19)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (if (f64.ge v 0.0)
        (set acc (f64.add acc v)))
    (set i (i64.add i 1)))
  (store.f64 x 0 acc)
  (print.hex64 (load.i64 x 0))
  (sys.exit 0))
"#;
    assert_five_variants_match_model("reduce_zero", red);

    // 3. Алиасы: same-base in-place (векторизуется) и перекрытие сдвигом
    // `x[j] = x[j-1] + 2` (должно остаться скалярным).
    let alias = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 12)
    (store.f64 p (i64.mul k 8) (i64.to_f64 k))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 12)
    (store.f64 p (i64.mul i 8) (f64.add (load.f64 p (i64.mul i 8)) 1.0))
    (set i (i64.add i 1)))
  (let (j i64) 1)
  (while (i64.lt j 12)
    (store.f64 p (i64.mul j 8)
      (f64.add (load.f64 p (i64.mul (i64.sub j 1) 8)) 2.0))
    (set j (i64.add j 1)))
  (let (s i64) 0)
  (while (i64.lt s 12)
    (print.hex64 (load.i64 p (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    assert_five_variants_match_model("aliases", alias);

    // 4. Граничные N: отрицательный INIT с относительным адресом, нулевая
    // итерация при N=0, нулевая итерация при i64::MAX.
    let bounds = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 256 64))
  (let (i i64) -2)
  (while (i64.lt i 3)
    (store.f64 p (i64.mul (i64.sub i -2) 8) 1.5)
    (set i (i64.add i 1)))
  (print.i64 i)
  (let (j i64) 9223372036854775807)
  (while (i64.lt j 9223372036854775807)
    (store.f64 p 0 2.0)
    (set j (i64.add j 1)))
  (print.i64 j)
  (let (k i64) 0)
  (while (i64.lt k 0)
    (store.f64 p 8 3.0)
    (set k (i64.add k 1)))
  (print.hex64 (load.i64 p 0))
  (sys.exit 0))
"#;
    assert_five_variants_match_model("bounds", bounds);
}

/// Расхождение только в одном варианте (`--vec-reduce`) ловится, минимизируется
/// и сохраняется вместе с отчётом.
#[test]
fn sldiff_l6_detects_variant_mismatch_and_minimizes() {
    let dir = workdir("variant_mismatch");
    let repro = dir.join("repro");
    let fake = dir.join("fake_sandyc.sh");
    let script = format!(
        "#!/bin/bash\nset -e\nsrc=\"$1\"; shift\nout=\"\"; flags=(); vec=0; novec=0\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; shift 2; else\n    flags+=(\"$1\")\n    case \"$1\" in --vec-reduce) vec=1;; --no-vec) novec=1;; esac\n    shift\n  fi\ndone\nif [ \"$vec\" = 1 ] && [ \"$novec\" = 0 ]; then\n  tmp=\"${{src%.sl}}.fake.sl\"\n  awk '1; /^\\(fn _start \\(\\) void$/ {{print \"  (print.i64 987654)\"}}' \"$src\" > \"$tmp\"\n  src=\"$tmp\"\nfi\nexec \"{SANDYC}\" \"$src\" \"${{flags[@]}}\" -o \"$out\"\n",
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
        "1",
        "--count",
        "1",
        "--level",
        "6",
        "--variants",
        "default,no-vec,vec-reduce,no-vec-reduce",
        "--sandyc",
        fake.to_str().unwrap(),
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "стенд не заметил расхождение варианта:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("MISMATCH seed=1 level=L6"), "{stdout}");
    assert!(
        stdout.contains("вариант vec-reduce vs модель")
            || stdout.contains("вариант vec-reduce vs default"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("вариант default vs")
            && !stdout.contains("вариант no-vec vs")
            && !stdout.contains("вариант no-vec-reduce vs"),
        "сломаться должен был только --vec-reduce:\n{stdout}"
    );

    let sl = repro.join("seed-1-L6.sl");
    let report = repro.join("seed-1-L6.report.txt");
    let min = repro.join("seed-1-L6.min.sl");
    assert!(sl.exists(), "нет исходника repro");
    assert!(report.exists(), "нет отчёта repro");
    assert!(min.exists(), "нет минимизированного repro");
    let orig = std::fs::read_to_string(&sl).unwrap();
    let min_text = std::fs::read_to_string(&min).unwrap();
    assert!(
        min_text.lines().count() < orig.lines().count(),
        "минимизация не сократила программу: {} -> {}",
        orig.lines().count(),
        min_text.lines().count()
    );
    assert!(min_text.contains("(fn _start"), "{min_text}");
    let report_text = std::fs::read_to_string(&report).unwrap();
    assert!(report_text.contains("minimized:"), "{report_text}");
    assert!(report_text.contains("minimized_lines:"), "{report_text}");
    assert!(report_text.contains("вариант vec-reduce"), "{report_text}");
    let tokens = lexer::tokenize(&min_text).expect("лексер минимума");
    let prog = parser::parse(&tokens).expect("парсер минимума");
    assert!(sema::check(&prog).is_ok(), "sema отвергла минимум");
}
