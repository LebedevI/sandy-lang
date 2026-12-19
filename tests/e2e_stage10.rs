//! Этап 10: sys.write, строковые литералы, print.i64/hex64, байтовые
//! операции и целочисленное деление.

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

/// Строки из `.rodata`, `str.ptr`/`str.len`, `sys.write` и его результат.
#[test]
fn strings_and_sys_write() {
    let src = r#"
(fn _start () void
  (print.str "hello\n")
  (let (p ptr) (str.ptr "abc\tdef\n"))
  (let (n i64) (str.len "abc\tdef\n"))
  (let (w i64) (sys.write 1 p n))
  (print.i64 w)
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("io_strings", src);
    assert_eq!(code, 0);
    assert_eq!(out, "hello\nabc\tdef\n8\n");
}

/// Знаковый i64, включая минимум -2^63, и hex с префиксом 0x.
#[test]
fn print_i64_and_hex64() {
    let src = r#"
(fn _start () void
  (print.i64 0)
  (print.i64 42)
  (print.i64 -7)
  (print.i64 (i64.sub (i64.sub 0 9223372036854775807) 1))
  (print.hex64 4886718345)
  (print.hex64 -1)
  (print.hex64 0)
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("print_nums", src);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "0\n42\n-7\n-9223372036854775808\n0x0000000123456789\n0xffffffffffffffff\n0x0000000000000000\n"
    );
}

/// Байтовые load/store и знаковое деление/остаток (усечение к нулю).
#[test]
fn byte_ops_and_signed_div() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.u8 b 0 300)
  (print.i64 (load.u8 b 0))
  (print.i64 (i64.div 100 7))
  (print.i64 (i64.rem 100 7))
  (print.i64 (i64.div -100 7))
  (print.i64 (i64.rem -100 7))
  (let (a i64) 7)
  (let (c i64) 100)
  (let (d i64) 3)
  (print.i64 (i64.add a (i64.div c d)))
  (print.i64 (i64.rem (i64.mul a c) 9))
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("bytes_div", src);
    assert_eq!(code, 0);
    assert_eq!(out, "44\n14\n2\n-14\n-2\n40\n7\n");
}

/// idiv в цикле, где переменные промотированы в rax/rdx: живые регистры
/// обязаны пережить cqo/div.
#[test]
fn div_with_promoted_variables_in_loop() {
    let src = r#"
(fn _start () void
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 10)
    (set acc (i64.add acc (i64.div i 3)))
    (set i (i64.add i 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("div_loop", src);
    assert_eq!(code, 0);
    // 0+0+0+1+1+1+2+2+2+3 = 12
    assert_eq!(out, "12\n");
}

/// Escape-последовательности в строках.
#[test]
fn string_escapes() {
    let src = r#"
(fn _start () void
  (print.str "a\\b\"c\n")
  (print.str "tab[\t]cr[\r]done\n")
  (sys.exit 0))
"#;
    let (code, out) = stdout_of("escapes", src);
    assert_eq!(code, 0);
    assert_eq!(out, "a\\b\"c\ntab[\t]cr[\r]done\n");
}

/// Неизвестная escape-последовательность и незакрытая строка — ошибки.
#[test]
fn bad_strings_rejected() {
    let (_d, out) = run_compiler(
        "bad_escape",
        r#"(fn _start () void (print.str "x\q") (sys.exit 0))"#,
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("escape"));

    let (_d, out) = run_compiler("unterminated", "(fn _start () void (print.str \"abc))\n");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("строка"));
}

/// Демонстрационная программа: CRC32C + раунд AES-128 + AVX dot product.
#[test]
fn demo_report_output() {
    let src = include_str!("../examples/demo_report.sl");
    let (code, out) = stdout_of("demo_report", src);
    assert_eq!(code, 0);
    let expected = "SandyLang demo report\n\
====================\n\
CRC32C (2 words) = 0x00000000e18c7bf4\n\
AES-128 round 1  = 0x2b359f68f27f9ca4\n\
AVX dot(64)      = 192\n\
all checks done\n";
    assert_eq!(out, expected);
}
