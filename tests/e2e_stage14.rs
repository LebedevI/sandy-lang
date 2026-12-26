//! Этап 14: регрессии кодогенерации, найденные на mlp_engine.
//!
//! 1. Регистровый пул пересекается с ABI-регистрами: раздача аргументов
//!    вызова не должна затирать живые переменные (в текущем кодогене это
//!    обеспечивает Linear Scan по `RegAllocMap`: интервалы через `call`
//!    получают callee-saved регистры или спил в слот кадра).
//! 2. Целочисленный и векторный классы регистров раздельны — иначе
//!    `print.f64` в цикле теряет живые указатели.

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

/// `print.f64` в цикле не должен терять закреплённый указатель: индекс
/// временного xmm-регистра совпадает с индексом живого целочисленного.
#[test]
fn print_f64_in_loop_keeps_pointer() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 4)
    (store.f32 p (i64.mul i 4) (i64.to_f32 (i64.add i 1)))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 4)
    (print.f64 (f32.to_f64 (load.f32 p (i64.mul j 4))))
    (set j (i64.add j 1)))
  (sys.exit 0))
"#;
    let d = compile_ok("live_print_loop", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "1.000000000000000\n2.000000000000000\n3.000000000000000\n4.000000000000000\n"
    );
}

/// Вызов с четырьмя целочисленными аргументами: раздача в rdi/rsi/rdx/rcx
/// не должна затирать живые закреплённые локальные переменные.
#[test]
fn call_args_keep_pinned_locals() {
    let src = r#"
(fn add4 ((a i64) (b i64) (c i64) (d i64)) i64
  (ret (i64.add (i64.add a b) (i64.add c d))))

(fn _start () void
  (let (p1 i64) 100)
  (let (p2 i64) 200)
  (let (p3 i64) 300)
  (let (p4 i64) 400)
  (let (p5 i64) 500)
  (let (p6 i64) 600)
  (let (r i64) (call add4 p1 p2 p3 p4))
  (print.i64 r)
  (print.i64 p1)
  (print.i64 p2)
  (print.i64 p3)
  (print.i64 p4)
  (print.i64 p5)
  (print.i64 p6)
  (sys.exit 0))
"#;
    let d = compile_ok("call_pinned_locals", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "1000\n100\n200\n300\n400\n500\n600\n");
}

/// Стресс: вызов внутри цикла, где живут и счётчик, и аккумулятор.
#[test]
fn call_in_loop_keeps_accumulator() {
    let src = r#"
(fn twice ((x i64)) i64
  (ret (i64.mul x 2)))

(fn _start () void
  (let (i i64) 0)
  (let (acc i64) 0)
  (let (p ptr) (alloc_aligned 64 64))
  (while (i64.lt i 1000)
    (set acc (i64.add acc (call twice i)))
    (set i (i64.add i 1)))
  (store.i64 p 0 acc)
  (print.i64 (load.i64 p 0))
  (sys.exit 0))
"#;
    let d = compile_ok("call_loop_acc", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "999000\n");
}

/// `set v (op a v)`: приёмник — регистр самой переменной, поэтому первый
/// операнд выражения не должен затирать её старое значение.
#[test]
fn set_keeps_its_own_old_value() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 p (i64.mul i 4) (i64.to_f32 3))
    (set i (i64.add i 1)))
  (let (one vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (v vec8f) (avx.load_ps p 0))
  (set v (avx.sub_ps one v))
  (avx.store_ps p 0 v)
  (print.f64 (f32.to_f64 (load.f32 p 0)))
  (sys.exit 0))
"#;
    let d = compile_ok("set_self_value", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "-2.000000000000000\n");
}
