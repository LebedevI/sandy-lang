//! Этап 17: `avx.sqrt_ps`, `avx.rsqrt_ps`, `avx.blendv_ps` (+ `cmp_gt_ps`,
//! `min_ps`) — пакетная трассировка лучей.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile_ok(name: &str, src: &str) -> PathBuf {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run_prog(dir: &Path) -> (i32, String) {
    let exe = dir.join("prog");
    let out = Command::new(&exe).output().expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

/// sqrt по 8 полям: [4,9,16,25,36,49,64,81] → 2+3+4+5+6+7+8+9 = 44.
#[test]
fn sqrt_ps_sum() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (v i64) (i64.add i 2))
    (store.f32 p (i64.mul i 4) (i64.to_f32 (i64.mul v v)))
    (set i (i64.add i 1)))
  (let (s vec8f) (avx.sqrt_ps (avx.load_ps p 0)))
  (print.i64 (f32.to_i64 (avx.reduce_add_ps s)))
  (sys.exit 0))
"#;
    let d = compile_ok("sqrt_ps", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "44\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vsqrtps"), "нет vsqrtps");
}

/// rsqrt(4) ≈ 0.5 (vrsqrtps точен до ~12 бит): ошибка |r-0.5| < 0.01.
#[test]
fn rsqrt_ps_approx() {
    let src = r#"
(fn _start () void
  (let (four vec8f) (avx.broadcast_ss (i64.to_f32 4)))
  (let (r vec8f) (avx.rsqrt_ps four))
  (avx.store_ps (alloc_aligned 64 64) 0 r)
  (let (p ptr) (alloc_aligned 64 64))
  (avx.store_ps p 0 r)
  (let (half f32) (f32.div (i64.to_f32 1) (i64.to_f32 2)))
  (let (err f32) (f32.mul (f32.sub (load.f32 p 0) half) (i64.to_f32 1000)))
  (print.i64 (f32.to_i64 err))
  (sys.exit 0))
"#;
    // 0.5 - приближение меньше 0.5 → ошибка ~ -0.12‰, (r-0.5)*1000 усечётся к 0.
    let d = compile_ok("rsqrt_ps", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "0\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vrsqrtps"), "нет vrsqrtps");
}

/// blendv: mask = (a < 10) → берём b(=1) там, где истина, иначе a(=0): сумма 8.
#[test]
fn blendv_ps_picks_by_mask() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 p (i64.mul i 4) (i64.to_f32 (i64.mul i 2)))
    (set i (i64.add i 1)))
  (let (a vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (b vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (ten vec8f) (avx.broadcast_ss (i64.to_f32 10)))
  (let (m vec8f) (avx.cmp_lt_ps (avx.load_ps p 0) ten))
  (let (r vec8f) (avx.blendv_ps a b m))
  (print.i64 (f32.to_i64 (avx.reduce_add_ps r)))
  (sys.exit 0))
"#;
    // [0,2,4,6,8,10,12,14] < 10 истинно в 5 слотах
    let d = compile_ok("blendv_ps", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "5\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vblendvps"), "нет vblendvps");
}

/// min_ps и cmp_gt_ps.
#[test]
fn min_and_cmp_gt() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 p (i64.mul i 4) (i64.to_f32 (i64.add i 1)))
    (store.f32 q (i64.mul i 4) (i64.to_f32 4))
    (set i (i64.add i 1)))
  (let (a vec8f) (avx.load_ps p 0))
  (let (b vec8f) (avx.load_ps q 0))
  (print.i64 (f32.to_i64 (avx.reduce_add_ps (avx.min_ps a b))))
  (print.i64 (avx.movemask_ps (avx.cmp_gt_ps a b)))
  (sys.exit 0))
"#;
    let d = compile_ok("min_cmp_gt", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    // min: [1,2,3,4,4,4,4,4] → 26; a > 4 в слотах 4..7 → 0b11110000 = 240
    assert_eq!(out, "26\n240\n");
}
