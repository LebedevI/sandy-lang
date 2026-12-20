//! E2E-регрессии этапа 38 (память, атомики, многопоточность).
//!
//! A36-05: фиксированное окно argv (128 КБ) давало ложный PANIC на валидных
//! больших аргументах и одновременно разрешало чтение далеко за концом строки.
//! Теперь `--bounds-check` регистрирует точную таблицу указателей argv и
//! объединённый диапазон строк argv; проверяются обе стороны границы.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e38_{name}"));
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

fn run_args(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let exe = dir.join("prog");
    let out = Command::new(&exe)
        .args(args)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

const STRLEN_ARGV: &str = r#"
(fn _start () void
  (let (p ptr) (sys.argv 1))
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (print.i64 n)
  (sys.exit 0))
"#;

/// A36-05: два аргумента по 100 000 байт (в сумме > 128 КБ) должны
/// читаться под `--bounds-check` без ложного PANIC. На компиляторе этапа 37
/// этот тест падает с кодом 101.
#[test]
fn argv_large_arguments_accepted_under_bounds_check() {
    let d = compile("argv_large", STRLEN_ARGV, &["--bounds-check"]);
    let a = "A".repeat(100_000);
    let b = "B".repeat(100_000);
    let (code, out, err) = run_args(&d, &[&a, &b]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "100000\n");
}

/// Второй большой аргумент (репро аудита: `sys.argv 2`) — тоже валиден.
#[test]
fn argv_second_large_argument_accepted_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 2))
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (print.i64 n)
  (sys.exit 0))
"#;
    let d = compile("argv_second", src, &["--bounds-check"]);
    let a = "A".repeat(100_000);
    let b = "B".repeat(100_000);
    let (code, out, err) = run_args(&d, &[&a, &b]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "100000\n");
}

/// Последний символ строки и завершающий `\0` входят в диапазон argv.
#[test]
fn argv_last_byte_and_nul_are_in_bounds() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 1))
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (print.i64 n)
  (print.i64 (load.u8 p n))
  (print.i64 (load.u8 p (i64.sub n 1)))
  (sys.exit 0))
"#;
    let d = compile("argv_edges", src, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &["hello"]);
    assert_eq!(code, 0, "stderr: {err}");
    // длина 5, терминатор 0, последний символ 'o' = 111.
    assert_eq!(out, "5\n0\n111\n");
}

/// Чтение на 1 байт за концом единственного аргумента — PANIC 101,
/// а не тихое чтение соседней памяти (окно 128 КБ больше не разрешает это).
#[test]
fn argv_byte_past_string_end_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 1))
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (print.i64 (load.u8 p (i64.add n 1)))
  (sys.exit 0))
"#;
    let d = compile("argv_past", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &["hello"]);
    assert_eq!(code, 101);
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// Пустой строковый аргумент: длина 0, завершающий `\0` доступен,
/// следующий байт — уже вне диапазона.
#[test]
fn argv_empty_argument_is_in_bounds() {
    let d = compile("argv_empty", STRLEN_ARGV, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[""]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "0\n");

    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 1))
  (print.i64 (load.u8 p 0))
  (print.i64 (load.u8 p 1))
  (sys.exit 0))
"#;
    let d = compile("argv_empty_past", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[""]);
    assert_eq!(code, 101);
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// `argc == 1` (только путь к ELF): строка `argv[0]` непуста и читается.
#[test]
fn argv_only_program_name_is_in_bounds() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 0))
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (print.i64 (sys.argc))
  (print.i64 (i64.gt n 0))
  (sys.exit 0))
"#;
    let d = compile("argv_argc1", src, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "1\n1\n");
}

/// `execve` с пустым массивом argv: современное ядро Linux не допускает
/// настоящий `argc == 0` и подставляет пустую строку `argv[0]`
/// («NULL argv» warning). Программа обязана корректно увидеть `argc == 1`,
/// пустой `argv[0]` и не падать в регистрации argv. (Ветка `argc == 0` в
/// `__rt_argv_register` остаётся защитной: строковый слот тогда пуст.)
#[test]
fn argv_zero_args_does_not_crash_under_bounds_check() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;

    unsafe extern "C" {
        fn execve(path: *const i8, argv: *const *const i8, envp: *const *const i8) -> i32;
    }

    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 0))
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (print.i64 (sys.argc))
  (print.i64 n)
  (sys.exit 0))
"#;
    let d = compile("argv_argc0", src, &["--bounds-check"]);
    let exe = d.join("prog");
    let path = CString::new(exe.as_os_str().as_bytes()).unwrap();

    let mut cmd = Command::new("/bin/true");
    unsafe {
        cmd.pre_exec(move || {
            let empty: [*const i8; 1] = [std::ptr::null()];
            execve(path.as_ptr(), empty.as_ptr(), empty.as_ptr());
            Err(std::io::Error::last_os_error())
        });
    }
    let out = cmd.output().expect("execve не запустился");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n0\n");
}

/// Быстрый режим не должен знать про рантайм argv: новый хелпер и слоты
/// существуют только под `--bounds-check`.
#[test]
fn argv_register_runtime_only_present_under_bounds_check() {
    let fast = compile("argv_fast", STRLEN_ARGV, &[]);
    let asm_fast = std::fs::read_to_string(fast.join("prog.asm")).unwrap();
    assert!(!asm_fast.contains("__rt_argv_register"));
    assert!(!asm_fast.contains("__rt_argv_str_slot"));

    let bc = compile("argv_bc", STRLEN_ARGV, &["--bounds-check"]);
    let asm_bc = std::fs::read_to_string(bc.join("prog.asm")).unwrap();
    assert!(asm_bc.contains("call __rt_argv_register"));
    assert!(asm_bc.contains("__rt_argv_str_slot"));
}
