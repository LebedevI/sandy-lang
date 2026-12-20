//! Этап 39, уровень L2: CLI-интерпретатор `slref` (условия, циклы, функции,
//! печать, sys.exit) сверяется с нативным исполнением и Rust-эталоном.
//!
//! Правила сравнения — SPEC §13.3: stdout и код возврата совпадают; trap
//! модели (`slref: trap: SIGFPE`) соответствует гибели нативного процесса от
//! сигнала 8.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const SLREF: &str = env!("CARGO_BIN_EXE_slref");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("model_l2_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

/// Скомпилировать `.sl` и запустить нативный ELF.
fn native(name: &str, src: &str) -> Output {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("запись исходника");
    let exe = dir.join("prog");
    let out = Command::new(BIN)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}\n--- исходник ---\n{src}",
        String::from_utf8_lossy(&out.stderr)
    );
    Command::new(&exe).output().expect("ELF не запустился")
}

/// Запустить `slref` на исходнике с дополнительными аргументами CLI.
fn slref(name: &str, src: &str, extra: &[&str]) -> Output {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("запись исходника");
    let mut cmd = Command::new(SLREF);
    cmd.arg(&file);
    cmd.args(extra);
    cmd.output().expect("slref не запустился")
}

/// Сравнить нативное исполнение и `slref`: код возврата и stdout.
fn assert_same(name: &str, src: &str) {
    let nat = native(&format!("{name}_nat"), src);
    let model = slref(&format!("{name}_ref"), src, &[]);
    assert_eq!(
        model.status.code(),
        nat.status.code(),
        "{name}: код возврата slref отличается от нативного (stderr slref: {})",
        String::from_utf8_lossy(&model.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&model.stdout),
        String::from_utf8_lossy(&nat.stdout),
        "{name}: stdout slref отличается от нативного"
    );
    assert!(
        model.stderr.is_empty(),
        "{name}: неожиданный stderr slref: {}",
        String::from_utf8_lossy(&model.stderr)
    );
}

// ---------------------------------------------------------------------------
// 1. Управление, циклы, функции, inline fn, рекурсия
// ---------------------------------------------------------------------------

const CONTROL_PROGRAM: &str = r#"
(fn max2 ((a i64) (b i64)) i64
  (if (i64.gt a b) (ret a) (else (ret b))))

(fn fib ((n i64)) i64
  (if (i64.lt n 2)
    (ret n)
    (else (ret (i64.add (call fib (i64.sub n 1)) (call fib (i64.sub n 2)))))))

(fn sum_to ((n i64)) i64
  (let (s i64) 0)
  (let (i i64) 0)
  (while (i64.lt i n)
    (set s (i64.add s i))
    (set i (i64.add i 1)))
  (ret s))

(fn find_first ((n i64)) i64
  (let (i i64) 0)
  (while (i64.lt i 100)
    (if (i64.eq i n) (ret i) (else (set i i)))
    (set i (i64.add i 1)))
  (ret -1))

(inline fn sq ((x i64)) i64
  (let (r i64) (i64.mul x x))
  (ret r))

(fn conds () i64
  (let (acc i64) 0)
  (if (i64.sub 0 1) (set acc (i64.add acc 100)) (else (set acc (i64.add acc 1))))
  (if 0 (set acc (i64.add acc 1000)) (else (set acc (i64.add acc 7))))
  (if (i64.eq 1 2) (set acc 0) (else (set acc (i64.add acc 1))))
  (ret acc))

(fn grid () i64
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (let (j i64) 0)
    (while (i64.lt j 3)
      (set acc (i64.add acc 1))
      (set j (i64.add j 1)))
    (set i (i64.add i 1)))
  (ret acc))

(fn _start () void
  (print.i64 (call fib 10))
  (print.i64 (call max2 7 -3))
  (print.i64 (call max2 -9 -2))
  (print.i64 (call sum_to 101))
  (print.i64 (call find_first 17))
  (print.i64 (call find_first 500))
  (print.i64 (call sq -12))
  (print.i64 (call conds))
  (print.i64 (call grid))
  (sys.exit 200))
"#;

#[test]
fn l2_native_matches_slref_control_and_functions() {
    assert_same("control", CONTROL_PROGRAM);
}

// ---------------------------------------------------------------------------
// 2. Форматы печати: print.i64 / hex64 / f64 / str
// ---------------------------------------------------------------------------

const PRINT_PROGRAM: &str = r#"
(fn _start () void
  (print.str "hello\tworld\n")
  (print.str "\"quoted\" \\ end\n")
  (print.i64 0)
  (print.i64 1)
  (print.i64 -1)
  (print.i64 9223372036854775807)
  (print.i64 (i64.sub (i64.sub 0 9223372036854775807) 1))
  (print.i64 -128)
  (print.hex64 0)
  (print.hex64 -1)
  (print.hex64 42)
  (print.hex64 (i64.sub (i64.sub 0 9223372036854775807) 1))
  (print.f64 0.0)
  (print.f64 -0.0)
  (print.f64 1.0)
  (print.f64 -1.0)
  (print.f64 1.5)
  (print.f64 -1.5)
  (print.f64 0.1)
  (print.f64 1e15)
  (print.f64 1e-15)
  (print.f64 123456789.987654321)
  (print.f64 5e-324)
  (print.f64 9.2e18)
  (print.f64 (f64.div 1.0 3.0))
  (print.f64 (f64.mul 0.1 3.0))
  (print.f64 (f64.div 1.0 0.0))
  (print.f64 (f64.div -1.0 0.0))
  (print.f64 (f64.div 0.0 0.0))
  (print.f64 (f32.to_f64 (f64.to_f32 0.1)))
  (print.hex64 (str.len "abc\n"))
  (sys.exit 0))
"#;

#[test]
fn l2_print_formats_match_native() {
    assert_same("print", PRINT_PROGRAM);
}

// ---------------------------------------------------------------------------
// 3. Арифметика: slref против Rust-эталона (как tests/audit_differential.rs)
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        let span = (hi - lo + 1) as u64;
        lo + (self.next() % span) as i64
    }
}

#[test]
fn l2_arithmetic_matches_rust_and_native() {
    let ops: &[(&str, fn(i64, i64) -> i64)] = &[
        ("i64.add", |a, b| a.wrapping_add(b)),
        ("i64.sub", |a, b| a.wrapping_sub(b)),
        ("i64.mul", |a, b| a.wrapping_mul(b)),
        ("i64.and", |a, b| a & b),
        ("i64.or", |a, b| a | b),
        ("i64.xor", |a, b| a ^ b),
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut expected: Vec<i64> = Vec::new();
    let mut src = String::from("(fn _start () void\n");
    for _ in 0..120 {
        let (op, rf) = ops[(rng.next() % ops.len() as u64) as usize];
        let a = rng.range(-100_000, 100_000);
        let b = rng.range(-100_000, 100_000);
        expected.push(rf(a, b));
        src.push_str(&format!("  (print.i64 ({op} {a} {b}))\n"));
    }
    for _ in 0..60 {
        let a = rng.range(-1_000_000, 1_000_000);
        let mut b = rng.range(-100, 100);
        if b == 0 {
            b = 7;
        }
        expected.push(a / b);
        expected.push(a % b);
        src.push_str(&format!("  (print.i64 (i64.div {a} {b}))\n"));
        src.push_str(&format!("  (print.i64 (i64.rem {a} {b}))\n"));
    }
    for _ in 0..40 {
        let a = rng.range(-1_000_000, 1_000_000);
        let n = rng.range(0, 63) as u32;
        expected.push(a << n);
        expected.push(((a as u64) >> n) as i64);
        expected.push(a >> n);
        src.push_str(&format!("  (print.i64 (i64.shl {a} {n}))\n"));
        src.push_str(&format!("  (print.i64 (i64.shr {a} {n}))\n"));
        src.push_str(&format!("  (print.i64 (i64.sar {a} {n}))\n"));
    }
    src.push_str("  (sys.exit 0))\n");

    let model = slref("arith", &src, &[]);
    assert_eq!(
        model.status.code(),
        Some(0),
        "slref: {}",
        String::from_utf8_lossy(&model.stderr)
    );
    let got: Vec<i64> = String::from_utf8_lossy(&model.stdout)
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    assert_eq!(got.len(), expected.len(), "число строк не совпало");
    for (i, (want, have)) in expected.iter().zip(&got).enumerate() {
        assert_eq!(want, have, "строка {i}: Rust {want}, slref {have}");
    }

    // И тот же вывод у нативного ELF (slref == native).
    assert_same("arith_native", &src);
}

// ---------------------------------------------------------------------------
// 4. Trap-исходы: slref → код 3 и `slref: trap: SIGFPE`, натив → SIGFPE (8)
// ---------------------------------------------------------------------------

fn assert_trap(name: &str, src: &str) {
    let nat = native(&format!("{name}_nat"), src);
    assert_eq!(
        nat.status.code(),
        None,
        "{name}: ожидалась гибель сигналом, получен код {:?}",
        nat.status.code()
    );
    assert_eq!(
        nat.status.signal(),
        Some(8),
        "{name}: ожидался SIGFPE (8), получен сигнал {:?}",
        nat.status.signal()
    );
    let model = slref(&format!("{name}_ref"), src, &[]);
    assert_eq!(
        model.status.code(),
        Some(3),
        "{name}: ожидался код slref 3, stderr: {}",
        String::from_utf8_lossy(&model.stderr)
    );
    let stderr = String::from_utf8_lossy(&model.stderr);
    assert!(
        stderr.starts_with("slref: trap: SIGFPE:"),
        "{name}: неожиданный stderr slref: {stderr}"
    );
    // Всё, что напечатано до trap, совпадает с нативным stdout.
    assert_eq!(
        String::from_utf8_lossy(&model.stdout),
        String::from_utf8_lossy(&nat.stdout),
        "{name}: stdout до trap отличается"
    );
}

#[test]
fn l2_traps_match_native_sigfpe() {
    let prefix = "(fn _start () void\n  (print.i64 111)\n";
    assert_trap(
        "div_zero",
        &format!(
            "{prefix}  (let (a i64) 5)\n  (let (b i64) 0)\n  (print.i64 (i64.div a b))\n  (sys.exit 0))\n"
        ),
    );
    assert_trap(
        "rem_zero",
        &format!(
            "{prefix}  (let (a i64) 5)\n  (let (b i64) 0)\n  (print.i64 (i64.rem a b))\n  (sys.exit 0))\n"
        ),
    );
    assert_trap(
        "div_overflow",
        &format!(
            "{prefix}  (let (a i64) (i64.sub (i64.sub 0 9223372036854775807) 1))\n  (let (b i64) -1)\n  (print.i64 (i64.div a b))\n  (sys.exit 0))\n"
        ),
    );
    assert_trap(
        "rem_overflow",
        &format!(
            "{prefix}  (let (a i64) (i64.sub (i64.sub 0 9223372036854775807) 1))\n  (let (b i64) -1)\n  (print.i64 (i64.rem a b))\n  (sys.exit 0))\n"
        ),
    );
    // Trap внутри вложенного вызова функции тоже пробрасывается.
    assert_trap(
        "div_zero_in_fn",
        "(fn half ((x i64)) i64\n  (let (r i64) (i64.div x 0))\n  (ret r))\n\n(fn _start () void\n  (print.i64 7)\n  (print.i64 (call half 8))\n  (sys.exit 0))\n",
    );
}

// ---------------------------------------------------------------------------
// 5. Лимит шагов, неподдерживаемые конструкции, ошибки CLI/sema
// ---------------------------------------------------------------------------

#[test]
fn l2_limits_and_errors() {
    // Лимит шагов: бесконечный цикл останавливается с кодом 4.
    let infinite = "(fn _start () void\n  (let (x i64) 0)\n  (while (i64.eq 1 1)\n    (set x (i64.add x 1)))\n  (sys.exit 0))\n";
    let out = slref("infinite", infinite, &["--max-steps", "1000"]);
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("slref: limit:"),
        "неожиданный stderr: {stderr}"
    );

    // Операция вне L1–L2 (память) — код 5 с понятным сообщением.
    let memory = "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (store.i64 p 0 7)\n  (print.i64 (load.i64 p 0))\n  (sys.exit 0))\n";
    let out = slref("memory", memory, &[]);
    assert_eq!(out.status.code(), Some(5));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("slref: unsupported:") && stderr.contains("alloc_aligned"),
        "неожиданный stderr: {stderr}"
    );

    // `_start` без sys.exit: нативный `ret` из точки входа — исход не определён.
    let no_exit = "(fn _start () void\n  (print.i64 1))\n";
    let out = slref("no_exit", no_exit, &[]);
    assert_eq!(out.status.code(), Some(5));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("slref: undefined:"),
        "неожиданный stderr: {stderr}"
    );

    // Ошибка sema — код 2 и диагностика в stderr.
    let bad = "(fn _start () void\n  (print.i64 (i64.add 1 1.5))\n  (sys.exit 0))\n";
    let out = slref("bad_sema", bad, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("slref: error:"));

    // Ошибки CLI: нет файла, неизвестный флаг, плохой --max-steps.
    let dir = workdir("cli");
    let missing = Command::new(SLREF)
        .arg(dir.join("nope.sl"))
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));

    let unknown = Command::new(SLREF).arg("--nope").output().unwrap();
    assert_eq!(unknown.status.code(), Some(2));

    let bad_steps = Command::new(SLREF)
        .arg(dir.join("prog.sl"))
        .args(["--max-steps", "abc"])
        .output()
        .unwrap();
    assert_eq!(bad_steps.status.code(), Some(2));

    let help = Command::new(SLREF).arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("slref"));
}
