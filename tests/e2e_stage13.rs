//! Этап 13: `avx.max_ps` — векторный ReLU для vec8f.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

/// ReLU через max(v, 0): [1,-2,3,-4,5,-6,7,-8] -> [1,0,3,0,5,0,7,0], сумма 16.
#[test]
fn max_ps_relu() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (store.f32 p 4 (i64.to_f32 -2))
  (store.f32 p 8 (i64.to_f32 3))
  (store.f32 p 12 (i64.to_f32 -4))
  (store.f32 p 16 (i64.to_f32 5))
  (store.f32 p 20 (i64.to_f32 -6))
  (store.f32 p 24 (i64.to_f32 7))
  (store.f32 p 28 (i64.to_f32 -8))
  (let (v vec8f) (avx.load_ps p 0))
  (let (z vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (r vec8f) (avx.max_ps v z))
  (print.i64 (f32.to_i64 (avx.reduce_add_ps r)))
  (sys.exit 0))
"#;
    let d = compile_ok("max_ps_relu", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "16\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vmaxps"), "нет vmaxps");
}

/// Покомпонентный max двух векторов.
#[test]
fn max_ps_pairwise() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (store.f32 p 4 (i64.to_f32 9))
  (store.f32 q 0 (i64.to_f32 5))
  (store.f32 q 4 (i64.to_f32 2))
  (let (a vec8f) (avx.load_ps p 0))
  (let (b vec8f) (avx.load_ps q 0))
  (let (m vec8f) (avx.max_ps a b))
  (avx.store_ps p 0 m)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  (print.i64 (f32.to_i64 (load.f32 p 4)))
  (sys.exit 0))
"#;
    let d = compile_ok("max_ps_pair", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "5\n9\n");
}
