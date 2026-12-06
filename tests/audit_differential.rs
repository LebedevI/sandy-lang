//! Differential-тесты: арифметика SandyLang сверена с эталонной реализацией
//! на Rust, плюс мини-фаззинг парсера (компилятор не должен падать сигналом).
//!
//! Идея: код на SandyLang и код на Rust вычисляют ОДНИ И ТЕ ЖЕ выражения над
//! одними и теми же литералами; расхождение хотя бы в одной строке вывода —
//! ошибка кодогена или семантики. Литералы ограничены так, чтобы не попадать
//! в неопределённое поведение (деление на ноль, `MIN / -1`, сдвиг ≥ 64).

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("diff_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> PathBuf {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

/// Детерминированный ГПСЧ (xorshift64*), чтобы тест не зависел от внешних крейтов.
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

/// Одна операция: имя в SandyLang и эталон на Rust.
type Ref = fn(i64, i64) -> i64;

const OPS: &[(&str, Ref)] = &[
    ("i64.add", |a, b| a.wrapping_add(b)),
    ("i64.sub", |a, b| a.wrapping_sub(b)),
    ("i64.mul", |a, b| a.wrapping_mul(b)),
    ("i64.and", |a, b| a & b),
    ("i64.or", |a, b| a | b),
    ("i64.xor", |a, b| a ^ b),
];

#[test]
fn integer_binary_ops_match_rust() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut cases = Vec::new();
    let mut src = String::from("(fn _start () void\n");
    for _ in 0..120 {
        let (op, rf) = OPS[(rng.next() % OPS.len() as u64) as usize];
        let a = rng.range(-100_000, 100_000);
        let b = rng.range(-100_000, 100_000);
        cases.push((rf(a, b), format!("{op} {a} {b}")));
        src.push_str(&format!("  (print.i64 ({op} {a} {b}))\n"));
    }
    src.push_str("  (sys.exit 0))\n");

    let d = compile("arith", &src, &[]);
    let out = Command::new(d.join("prog"))
        .output()
        .expect("ELF не запустился");
    assert_eq!(out.status.code(), Some(0), "программа упала");
    let got: Vec<i64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    assert_eq!(got.len(), cases.len(), "число строк не совпало");
    for (i, ((want, expr), have)) in cases.iter().zip(&got).enumerate() {
        assert_eq!(
            want, have,
            "строка {i}: `{expr}` — Rust {want}, SandyLang {have}"
        );
    }
}

#[test]
fn integer_div_rem_match_rust() {
    let mut rng = Rng(0xDEADBEEF12345678);
    let mut cases = Vec::new();
    let mut src = String::from("(fn _start () void\n");
    for _ in 0..60 {
        let a = rng.range(-1_000_000, 1_000_000);
        let mut b = rng.range(-100, 100);
        if b == 0 {
            b = 7;
        }
        cases.push((a / b, format!("i64.div {a} {b}")));
        cases.push((a % b, format!("i64.rem {a} {b}")));
        src.push_str(&format!("  (print.i64 (i64.div {a} {b}))\n"));
        src.push_str(&format!("  (print.i64 (i64.rem {a} {b}))\n"));
    }
    src.push_str("  (sys.exit 0))\n");

    let d = compile("divrem", &src, &[]);
    let out = Command::new(d.join("prog"))
        .output()
        .expect("ELF не запустился");
    assert_eq!(out.status.code(), Some(0), "программа упала");
    let got: Vec<i64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    for (i, ((want, expr), have)) in cases.iter().zip(&got).enumerate() {
        assert_eq!(
            want, have,
            "строка {i}: `{expr}` — Rust {want}, SandyLang {have}"
        );
    }
}

#[test]
fn shifts_match_rust() {
    let mut rng = Rng(0x0123456789ABCDEF);
    let mut cases = Vec::new();
    let mut src = String::from("(fn _start () void\n");
    for _ in 0..40 {
        let a = rng.range(-1_000_000, 1_000_000);
        let n = rng.range(0, 63);
        let n = n as u32;
        cases.push((a << n, format!("i64.shl {a} {n}")));
        // `i64.shr` — ЛОГИЧЕСКИЙ сдвиг (shr), `i64.sar` — арифметический.
        cases.push((((a as u64) >> n) as i64, format!("i64.shr {a} {n}")));
        cases.push((a >> n, format!("i64.sar {a} {n}")));
        src.push_str(&format!("  (print.i64 (i64.shl {a} {n}))\n"));
        src.push_str(&format!("  (print.i64 (i64.shr {a} {n}))\n"));
        src.push_str(&format!("  (print.i64 (i64.sar {a} {n}))\n"));
    }
    src.push_str("  (sys.exit 0))\n");

    let d = compile("shifts", &src, &[]);
    let out = Command::new(d.join("prog"))
        .output()
        .expect("ELF не запустился");
    assert_eq!(out.status.code(), Some(0), "программа упала");
    let got: Vec<i64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    for (i, ((want, expr), have)) in cases.iter().zip(&got).enumerate() {
        assert_eq!(
            want, have,
            "строка {i}: `{expr}` — Rust {want}, SandyLang {have}"
        );
    }
}

/// Мини-фаззинг лексера/парсера/семантики: порча байтов валидной программы не
/// должна ронять компилятор сигналом. Допустимые исходы — успех (0) или
/// штатная диагностика (1 — ошибки компиляции, 2 — синтаксические).
#[test]
fn mutated_sources_do_not_crash_compiler() {
    let base =
        "(fn _start () void\n  (let (x i64) 7)\n  (print.i64 (i64.mul x 6))\n  (sys.exit 0))\n";
    let mut rng = Rng(0xFEEDFACECAFEBEEF);
    let dir = workdir("fuzz");
    let file = dir.join("prog.sl");
    for round in 0..200 {
        let mut bytes = base.as_bytes().to_vec();
        let mutations = 1 + (rng.next() % 4) as usize;
        for _ in 0..mutations {
            let pos = (rng.next() as usize) % bytes.len();
            match rng.next() % 3 {
                0 => {
                    let pool = b"()\\ ;:-+.e0123456789";
                    bytes[pos] = pool[(rng.next() as usize) % pool.len()];
                }
                1 => {
                    bytes.insert(pos, b'(');
                }
                _ => {
                    bytes.remove(pos);
                }
            }
        }
        let src = String::from_utf8_lossy(&bytes).to_string();
        std::fs::write(&file, &src).expect("запись");
        let out = Command::new(BIN)
            .arg(&file)
            .arg("-o")
            .arg(dir.join("p"))
            .output()
            .expect("компилятор не запустился");
        let code = out
            .status
            .code()
            .unwrap_or_else(|| panic!("раунд {round}: компилятор убит сигналом на\n{src}"));
        assert!(
            (0..=2).contains(&code),
            "раунд {round}: неожиданный код {code} на\n{src}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
