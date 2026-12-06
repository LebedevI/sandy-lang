//! Этап 15: `avx.cmp_lt_ps`, `avx.movemask_ps`, `avx.and_ps` — маска сравнения
//! для векторного цикла Мандельброта.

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

/// [1..8] < 4 → истинны три младших слота: movemask == 0b00000111 == 7;
/// обратное сравнение 4 < [1..8] даёт 0b11110000 == 240 (слот с 4 — ложь).
#[test]
fn cmp_lt_mask_bits() {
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
  (print.i64 (avx.movemask_ps (avx.cmp_lt_ps a b)))
  (print.str "\n")
  (print.i64 (avx.movemask_ps (avx.cmp_lt_ps b a)))
  (sys.exit 0))
"#;
    let d = compile_ok("cmp_lt_bits", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "7\n\n240\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vcmpps"), "нет vcmpps");
    assert!(asm.contains("vmovmskps"), "нет vmovmskps");
    assert!(
        asm.contains(", 1\n") || asm.contains(", 1 "),
        "нет предиката _CMP_LT_OQ"
    );
}

/// Строгое неравенство: равные векторы дают маску 0.
#[test]
fn cmp_lt_is_strict() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 p (i64.mul i 4) (i64.to_f32 3))
    (set i (i64.add i 1)))
  (let (a vec8f) (avx.load_ps p 0))
  (print.i64 (avx.movemask_ps (avx.cmp_lt_ps a a)))
  (sys.exit 0))
"#;
    let d = compile_ok("cmp_lt_strict", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "0\n");
}

/// mask & one даёт 1.0 в истинных слотах: сумма по [1..8] < 4 равна 3.
#[test]
fn and_ps_masks_increments() {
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
  (let (one vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (mask vec8f) (avx.cmp_lt_ps a b))
  (let (acc vec8f) (avx.and_ps mask one))
  (print.i64 (f32.to_i64 (avx.reduce_add_ps acc)))
  (sys.exit 0))
"#;
    let d = compile_ok("and_ps_incr", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "3\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vandps"), "нет vandps");
}

/// Маска в памяти: истинный слот — 0xFFFFFFFF, ложный — 0.
#[test]
fn mask_storage_is_all_ones() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 p (i64.mul i 4) (i64.to_f32 1))
    (store.f32 q (i64.mul i 4) (i64.to_f32 2))
    (set i (i64.add i 1)))
  (let (m vec8f) (avx.cmp_lt_ps (avx.load_ps p 0) (avx.load_ps q 0)))
  (avx.store_ps p 0 m)
  (print.hex64 (load.i64 p 0))
  (print.hex64 (load.i64 p 32))
  (sys.exit 0))
"#;
    let d = compile_ok("mask_bits_stored", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "0xffffffffffffffff\n0x0000000000000000\n");
}
