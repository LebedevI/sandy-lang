//! Этап 12: редукция vec4d, print.f64, многопоточный расчёт пи.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn run_compiler(name: &str, src: &str) -> (PathBuf, Output) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .output()
        .expect("компилятор не запустился");
    (dir, out)
}

fn compile_ok(name: &str, src: &str) -> PathBuf {
    let (dir, out) = run_compiler(name, src);
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run_prog(dir: &Path) -> (i32, String) {
    let exe = dir.join("prog");
    assert!(exe.is_file(), "нет исполняемого файла {}", exe.display());
    let out = Command::new(&exe).output().expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn stdout_of(name: &str, src: &str) -> (i32, String) {
    let d = compile_ok(name, src);
    run_prog(&d)
}

/// avx.reduce_add_pd: 1.5+2.5+3.5+4.5 = 12, полностью в регистрах.
#[test]
fn reduce_add_pd_sums_lanes() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f64 p 0 1.5)
  (store.f64 p 8 2.5)
  (store.f64 p 16 3.5)
  (store.f64 p 24 4.5)
  (let (v vec4d) (avx.load_pd p 0))
  (print.f64 (avx.reduce_add_pd v))
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("red_pd", src);
    assert_eq!(code, 0);
    assert_eq!(out, "12.000000000000000\n");
}

/// avx.hadd_pd(v, v) складывает пары внутри каждой 128-битной половины:
/// [1.5+2.5, 1.5+2.5, 3.5+4.5, 3.5+4.5] = [4,4,8,8].
#[test]
fn hadd_pd_lane_layout() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f64 p 0 1.5)
  (store.f64 p 8 2.5)
  (store.f64 p 16 3.5)
  (store.f64 p 24 4.5)
  (let (v vec4d) (avx.load_pd p 0))
  (let (h vec4d) (avx.hadd_pd v v))
  (let (q ptr) (alloc_aligned 64 64))
  (avx.store_pd q 0 h)
  (print.hex64 (load.i64 q 0))
  (print.hex64 (load.i64 q 8))
  (print.hex64 (load.i64 q 16))
  (print.hex64 (load.i64 q 24))
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("hadd_pd", src);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "0x4010000000000000\n0x4010000000000000\n0x4020000000000000\n0x4020000000000000\n"
    );
}

/// avx.reduce_add_ps: 1+2+...+8 = 36.
#[test]
fn reduce_add_ps_sums_eight() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (store.f32 p 4 (i64.to_f32 2))
  (store.f32 p 8 (i64.to_f32 3))
  (store.f32 p 12 (i64.to_f32 4))
  (store.f32 p 16 (i64.to_f32 5))
  (store.f32 p 20 (i64.to_f32 6))
  (store.f32 p 24 (i64.to_f32 7))
  (store.f32 p 28 (i64.to_f32 8))
  (let (v vec8f) (avx.load_ps p 0))
  (print.i64 (f32.to_i64 (avx.reduce_add_ps v)))
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("red_ps", src);
    assert_eq!(code, 0);
    assert_eq!(out, "36\n");
}

/// print.f64: знак, целая часть, 15 цифр после точки.
#[test]
fn print_f64_format() {
    let src = r#"
(fn _start () void
  (print.f64 3.141592653589793)
  (print.f64 -0.5)
  (print.f64 0.0)
  (print.f64 (f64.div 1.0 (i64.to_f64 3)))
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("print_f64", src);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "3.141592653589793\n-0.500000000000000\n0.000000000000000\n0.333333333333333\n"
    );
}

/// Регрессия: broadcast скалярной переменной обязан брать её текущее
/// значение (регистр), а не устаревший слот кадра.
#[test]
fn broadcast_of_variable_uses_register_value() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (x f32) (i64.to_f32 2))
  (let (v vec8f) (avx.broadcast_ss x))
  (avx.store_ps buf 0 v)
  (print.i64 (f32.to_i64 (load.f32 buf 0)))
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("bcast_ident", src);
    assert_eq!(code, 0);
    assert_eq!(out, "2\n");
}

/// Многопоточный расчёт: 100 млн интервалов, 4 ядра, 15 верных знаков.
#[test]
fn bench_pi_reaches_15_digits() {
    let src = include_str!("../bench/micro/bench_pi.sl");
    let d = compile_ok("pi_bench", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "pi = 3.141592653589793\n");
}
