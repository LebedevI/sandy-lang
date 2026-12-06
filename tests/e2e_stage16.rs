//! Этап 16: `avx.cmp_lt_pd`, `avx.and_pd`, `avx.movemask_pd` — маска сравнения
//! для vec4d (64-битные слоты), нужная глубокому зуму Мандельброта.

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

/// [-1, 0.5, 2.5, 3.5] < 1 → истинны два младших слота: movemask_pd == 3.
#[test]
fn cmp_lt_pd_mask_bits() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (store.f64 p 0 (f64.sub 0.0 1.0))
  (store.f64 p 8 0.5)
  (store.f64 p 16 2.5)
  (store.f64 p 24 3.5)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (store.f64 q (i64.mul i 8) 1.0)
    (set i (i64.add i 1)))
  (let (a vec4d) (avx.load_pd p 0))
  (let (b vec4d) (avx.load_pd q 0))
  (print.i64 (avx.movemask_pd (avx.cmp_lt_pd a b)))
  (print.i64 (avx.movemask_pd (avx.cmp_lt_pd b a)))
  (sys.exit 0))
"#;
    let d = compile_ok("cmp_lt_pd_bits", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    // a < 1 истинно в слотах 0,1 (== 3); 1 < a — в слотах 2,3 (0b1100 == 12)
    assert_eq!(out, "3\n12\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vcmppd"), "нет vcmppd");
    assert!(asm.contains("vmovmskpd"), "нет vmovmskpd");
}

/// Строгое неравенство: равные векторы дают маску 0.
#[test]
fn cmp_lt_pd_is_strict() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f64 p 0 2.0)
  (store.f64 p 8 2.0)
  (store.f64 p 16 2.0)
  (store.f64 p 24 2.0)
  (let (a vec4d) (avx.load_pd p 0))
  (print.i64 (avx.movemask_pd (avx.cmp_lt_pd a a)))
  (sys.exit 0))
"#;
    let d = compile_ok("cmp_lt_pd_strict", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "0\n");
}

/// mask & one_pd даёт 1.0 в истинных слотах: [-1,0.5,2.5,3.5] < 1 → сумма 2.
#[test]
fn and_pd_masks_increments() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (store.f64 p 0 (f64.sub 0.0 1.0))
  (store.f64 p 8 0.5)
  (store.f64 p 16 2.5)
  (store.f64 p 24 3.5)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (store.f64 q (i64.mul i 8) 1.0)
    (set i (i64.add i 1)))
  (let (a vec4d) (avx.load_pd p 0))
  (let (b vec4d) (avx.load_pd q 0))
  (let (one vec4d) (avx.broadcast_sd 1.0))
  (let (acc vec4d) (avx.and_pd (avx.cmp_lt_pd a b) one))
  (print.i64 (f64.to_i64 (avx.reduce_add_pd acc)))
  (sys.exit 0))
"#;
    let d = compile_ok("and_pd_incr", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "2\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vandpd"), "нет vandpd");
}

/// Маска в памяти: истинный 64-битный слот — все единицы, ложный — ноль.
#[test]
fn mask_pd_storage_is_all_ones() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (store.f64 p 0 1.0)
  (store.f64 p 8 1.0)
  (store.f64 p 16 9.0)
  (store.f64 p 24 9.0)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (store.f64 q (i64.mul i 8) 4.0)
    (set i (i64.add i 1)))
  (let (m vec4d) (avx.cmp_lt_pd (avx.load_pd p 0) (avx.load_pd q 0)))
  (avx.store_pd p 0 m)
  (print.hex64 (load.i64 p 0))
  (print.hex64 (load.i64 p 16))
  (sys.exit 0))
"#;
    let d = compile_ok("mask_pd_stored", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "0xffffffffffffffff\n0x0000000000000000\n");
}
