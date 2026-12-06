//! Этап 28: `avx.sqrt_pd` и N-body симуляция двух галактик (projects/nbody).
//!
//! Проверяется:
//! * `avx.sqrt_pd` считает корень четырёх double и совпадает с f64::sqrt в Rust;
//! * страница предупреждений не нужна: 0 и точные квадраты дают точные значения;
//! * `nbody.sl` компилируется, реально считает кадры (PPM P6 нужного размера),
//!   печатает в stderr счётчики и дрейф энергии, и энергия действительно
//!   сохраняется (Velocity Verlet + f64).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const PROJ: &str = env!("CARGO_MANIFEST_DIR");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s28_{name}"));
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

/// `avx.sqrt_pd` на точных квадратах: значения обязаны совпасть побитово
/// с эталоном (sqrt точен для полных квадратов).
#[test]
fn sqrt_pd_exact_squares() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f64 p 0 16.0)
  (store.f64 p 8 25.0)
  (store.f64 p 16 2.25)
  (store.f64 p 24 0.0)
  (let (v vec4d) (avx.sqrt_pd (avx.load_pd p 0)))
  (avx.store_pd p 32 v)
  (print.f64 (load.f64 p 32))
  (print.f64 (load.f64 p 40))
  (print.f64 (load.f64 p 48))
  (print.f64 (load.f64 p 56))
  (sys.exit 0))
"#;
    let d = compile("sqrt_exact", src, &[]);
    let out = Command::new(d.join("prog"))
        .output()
        .expect("ELF не запустился");
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    let vals: Vec<f64> = text
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    assert_eq!(vals, vec![4.0, 5.0, 1.5, 0.0]);
}

/// Differential: 16 случайных значений, sqrt в SandyLang против f64::sqrt.
#[test]
fn sqrt_pd_matches_rust() {
    let mut vals: Vec<f64> = Vec::new();
    let mut x: u64 = 0x243F6A8885A308D3;
    for i in 0..16 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        // диапазон [0.001, 1e4) — далёк от денормалей
        let v = 1e-3 + (x % 10_000_000) as f64 / 1_000.0 + i as f64;
        vals.push(v);
    }
    let mut src = String::from("(fn _start () void\n  (let (p ptr) (alloc_aligned 128 64))\n");
    for (i, v) in vals.iter().enumerate() {
        // литерал f64 с достаточной точностью
        src.push_str(&format!("  (store.f64 p {} {:?})\n", i * 8, v));
    }
    for k in 0..4 {
        src.push_str(&format!(
            "  (let (v{k} vec4d) (avx.sqrt_pd (avx.load_pd p {})))\n  (avx.store_pd p {} v{k})\n",
            k * 32,
            128 + k * 32
        ));
    }
    src.push_str("  (let (i i64) 0)\n  (while (i64.lt i 16)\n");
    src.push_str("    (print.f64 (load.f64 p (i64.add 128 (i64.mul i 8))))\n");
    src.push_str("    (set i (i64.add i 1)))\n  (sys.exit 0))\n");

    let d = compile("sqrt_diff", &src, &[]);
    let out = Command::new(d.join("prog"))
        .output()
        .expect("ELF не запустился");
    assert_eq!(out.status.code(), Some(0));
    let got: Vec<f64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    assert_eq!(got.len(), 16);
    for (i, (want, have)) in vals.iter().zip(&got).enumerate() {
        let want = want.sqrt();
        assert!(
            (want - have).abs() <= want.abs() * 1e-15,
            "значение {i}: Rust {want}, SandyLang {have}"
        );
    }
}

/// Собирает копию projects/nbody/nbody.sl в tmp (компилятор кладёт .asm рядом
/// с исходником, поэтому параллельные тесты не должны делить каталог).
fn build_nbody(name: &str) -> PathBuf {
    let dir = workdir(name);
    let src = dir.join("nbody.sl");
    std::fs::copy(Path::new(PROJ).join("projects/nbody/nbody.sl"), &src)
        .expect("нет projects/nbody/nbody.sl");
    let out = Command::new(BIN)
        .arg(&src)
        .arg("-o")
        .arg(dir.join("nbody"))
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "nbody не собрался:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run_nbody(dir: &Path, frames: &str) -> (i32, Vec<u8>, String) {
    let out = Command::new(dir.join("nbody"))
        .arg(frames)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("nbody не запустился");
    (
        out.status.code().expect("nbody убит сигналом"),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn field(stderr: &str, key: &str) -> i64 {
    let pat = format!("{key}=");
    let start = stderr
        .find(&pat)
        .unwrap_or_else(|| panic!("в stderr нет `{pat}`: {stderr}"))
        + pat.len();
    let rest = &stderr[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end].parse().expect("не число")
}

/// 2 кадра: PPM правильного размера, кадры не пустые, счётчики на месте.
#[test]
fn nbody_smoke_two_frames() {
    let d = build_nbody("smoke");
    let (code, out, err) = run_nbody(&d, "2");
    assert_eq!(code, 0, "stderr: {err}");
    // PPM-заголовок + 2 кадра 1280x720x3
    let expect = 16 + 2 * 1280 * 720 * 3;
    assert_eq!(out.len(), expect, "размер PPM не совпал");
    assert_eq!(&out[..16], b"P6\n1280 720\n255\n");
    let nonzero = out[16..].iter().filter(|b| **b != 0).count();
    assert!(nonzero > 500, "кадр почти пустой: ненулевых байт {nonzero}");
    assert_eq!(field(&err, "frames"), 2);
    assert_eq!(field(&err, "steps"), 8);
    assert_eq!(field(&err, "interactions"), 8 * 2048 * 2048);
    assert!(field(&err, "elapsed_ns") > 0, "нет времени: {err}");
    assert!(err.contains("energy_drift_x1e9="), "нет дрейфа: {err}");
}

/// Энергия: Velocity Verlet на f64 обязан держать дрейф малым.
/// 8 кадров = 32 шага; допускаем 1e-4 (x1e9 = 100 000) — запас на сближения.
#[test]
fn nbody_conserves_energy() {
    let d = build_nbody("energy");
    let (code, _, err) = run_nbody(&d, "8");
    assert_eq!(code, 0, "stderr: {err}");
    let drift = field(&err, "energy_drift_x1e9");
    assert!(
        drift < 100_000,
        "дрейф энергии слишком велик: {drift}e-9 ({err})"
    );
    assert!(drift >= 0, "дрейф отрицательный (баг модуля): {drift}");
}

/// Скорость: счётчик GInteractions/s должен быть положительным и осмысленным
/// (не «ноль из-за нулевого времени»).
#[test]
fn nbody_reports_throughput() {
    let d = build_nbody("throughput");
    let (code, _, err) = run_nbody(&d, "4");
    assert_eq!(code, 0, "stderr: {err}");
    let gi_x1000 = field(&err, "GInter_s_x1000");
    assert!(gi_x1000 > 0, "нет скорости: {err}");
    let gfx = field(&err, "GFLOPS_x100");
    assert!(gfx > 0, "нет GFLOPS: {err}");
}
