//! Сквозные тесты Этапа 2: управляющие конструкции, присваивание, память.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandy-lang");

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

fn exit_code(dir: &Path) -> i32 {
    let exe = dir.join("prog");
    assert!(exe.is_file(), "нет исполняемого файла {}", exe.display());
    let run = Command::new(&exe).output().expect("ELF не запустился");
    run.status.code().expect("процесс убит сигналом")
}

#[test]
fn if_then_else() {
    let src = r#"
(fn _start () void
  (let (flag i64) (i64.lt 3 5))
  (if flag
      (sys.exit 42)
      (else (sys.exit 1))))
"#;
    let d = compile_ok("if_else", src);
    assert_eq!(exit_code(&d), 42);
}

#[test]
fn if_without_else_falls_through() {
    let src = r#"
(fn _start () void
  (let (n i64) 0)
  (if (i64.gt n 100)
      (sys.exit 13))
  (sys.exit 7))
"#;
    let d = compile_ok("if_no_else", src);
    assert_eq!(exit_code(&d), 7);
}

#[test]
fn while_accumulates_sum() {
    // сумма 0..9 = 45
    let src = r#"
(fn _start () void
  (let (i i64) 0)
  (let (sum i64) 0)
  (while (i64.lt i 10)
    (set sum (i64.add sum i))
    (set i (i64.add i 1)))
  (sys.exit sum))
"#;
    let d = compile_ok("while_sum", src);
    assert_eq!(exit_code(&d), 45);
}

#[test]
fn comparison_value_used_in_arithmetic() {
    // cnt += (i > 4) на каждой итерации: сравнение даёт 0/1 в i64.
    // i = 0..9, больше 4 — это 5,6,7,8,9 -> 5
    let src = r#"
(fn _start () void
  (let (i i64) 0)
  (let (cnt i64) 0)
  (while (i64.lt i 10)
    (set cnt (i64.add cnt (i64.gt i 4)))
    (set i (i64.add i 1)))
  (sys.exit cnt))
"#;
    let d = compile_ok("cmp_value", src);
    assert_eq!(exit_code(&d), 5);
}

#[test]
fn nested_if_inside_while() {
    // Ищем первое i, при котором i*7 > 40: это 6 -> 42
    let src = r#"
(fn _start () void
  (let (i i64) 0)
  (let (found i64) 0)
  (while (i64.eq found 0)
    (set i (i64.add i 1))
    (if (i64.gt (i64.mul i 7) 40)
        (set found i)))
  (sys.exit (i64.mul found 7)))
"#;
    let d = compile_ok("nested_if", src);
    assert_eq!(exit_code(&d), 42);
}

#[test]
fn memory_store_and_load() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 42)
  (store.i64 buf 8 7)
  (sys.exit (i64.add (load.i64 buf 0) (load.i64 buf 8))))
"#;
    let d = compile_ok("mem", src);
    assert_eq!(exit_code(&d), 49);
}

#[test]
fn alloc_aligned_is_really_64_byte_aligned() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 1)
  (sys.exit 0))
"#;
    let d = compile_ok("align", src);
    let exe = d.join("prog");
    let out = Command::new("readelf")
        .args(["-s", "-W"])
        .arg(&exe)
        .output()
        .expect("readelf не запустился");
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found = false;
    for line in text.lines() {
        if line.contains("buf_1") {
            let addr = line
                .split_whitespace()
                .nth(1)
                .expect("нет адреса в строке символа");
            let addr = u64::from_str_radix(addr, 16).expect("адрес не hex");
            assert_eq!(addr % 64, 0, "буфер выровнен не по 64 байта: 0x{addr:x}");
            found = true;
        }
    }
    assert!(found, "символ buf_1 не найден в таблице символов:\n{text}");
}

#[test]
fn unreachable_after_both_branches_exit() {
    let src = r#"
(fn _start () void
  (if 1
      (sys.exit 1)
      (else (sys.exit 2)))
  (sys.exit 3))
"#;
    let (_dir, out) = run_compiler("unreachable", src);
    assert!(
        !out.status.success(),
        "недостижимый код должен быть отвергнут"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("недостижим"),
        "нет диагностики о недостижимом коде: {err}"
    );
}

#[test]
fn shadowing_is_rejected() {
    let src = r#"
(fn _start () void
  (let (x i64) 1)
  (let (x i64) 2)
  (sys.exit x))
"#;
    let (_dir, out) = run_compiler("shadow", src);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("уже объявлена"));
}

#[test]
fn set_to_unknown_variable_is_rejected() {
    let src = r#"
(fn _start () void
  (set zzz 1)
  (sys.exit 0))
"#;
    let (_dir, out) = run_compiler("set_unknown", src);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("не объявлена"));
}

#[test]
fn alloc_aligned_requires_power_of_two() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 100 48))
  (sys.exit 0))
"#;
    let (_dir, out) = run_compiler("alloc_bad_align", src);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("степень"));
}
