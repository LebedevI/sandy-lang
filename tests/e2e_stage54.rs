//! E2E этапа 54: информативная диагностика `--bounds-check` (E54-01).
//!
//! PANIC по границам памяти печатает стабильный префикс
//! `[sandyc] PANIC: memory out-of-bounds access` и поля
//! `addr=0x… size=0x… site=<file>:<line>:<col> tid=0x…`,
//! завершает процесс кодом 101 и не меняет сборку без флага.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e54_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> (PathBuf, PathBuf) {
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
        "компиляция не удалась:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, file)
}

fn run(exe: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(exe)
        .args(args)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn parse_hex(err: &str, key: &str) -> u64 {
    let pat = format!("{key}=0x");
    let start = err
        .find(&pat)
        .unwrap_or_else(|| panic!("в stderr нет `{pat}`: {err:?}"))
        + pat.len();
    let digits: String = err[start..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    assert_eq!(digits.len(), 16, "ожидалось 16 hex-цифр для {key}: {err:?}");
    u64::from_str_radix(&digits, 16).expect("не hex")
}

fn site_of(err: &str) -> String {
    let start = err
        .find("site=")
        .unwrap_or_else(|| panic!("в stderr нет `site=`: {err:?}"))
        + 5;
    let tail = &err[start..];
    let end = tail.find(' ').unwrap_or(tail.len());
    tail[..end].to_string()
}

const OOB_READ: &str = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (x i64) (load.i64 buf 64))
  (sys.exit 0))
"#;

#[test]
fn oob_read_reports_addr_size_site_tid() {
    let (dir, file) = compile("oob_read", OOB_READ, &["--bounds-check"]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout:?}");
    assert!(
        stderr.starts_with("[sandyc] PANIC: memory out-of-bounds access "),
        "stderr: {stderr:?}"
    );
    assert_eq!(parse_hex(&stderr, "size"), 8, "stderr: {stderr:?}");
    assert_ne!(parse_hex(&stderr, "addr"), 0);
    assert_ne!(parse_hex(&stderr, "tid"), 0);
    let expect = format!("{}:4:16", file.display());
    assert_eq!(site_of(&stderr), expect, "stderr: {stderr:?}");
    assert!(stderr.ends_with('\n'));
}

#[test]
fn oob_write_reports_width_and_site() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.u32 buf 64 7)
  (sys.exit 0))
"#;
    let (dir, file) = compile("oob_write", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(parse_hex(&stderr, "size"), 4, "stderr: {stderr:?}");
    assert_eq!(site_of(&stderr), format!("{}:4:3", file.display()));
}

#[test]
fn oob_vector_load_reports_32_bytes() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (v vec8f) (avx.load_ps buf 64))
  (sys.exit 0))
"#;
    let (dir, file) = compile("oob_vec", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(parse_hex(&stderr, "size"), 32, "stderr: {stderr:?}");
    assert_eq!(site_of(&stderr), format!("{}:4:18", file.display()));
}

#[test]
fn oob_inside_function_points_to_its_load() {
    let src = r#"
(fn bad ((p ptr)) i64
  (let (x i64) (load.i64 p 70000))
  (ret x))
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (x i64) (call bad buf))
  (sys.exit 0))
"#;
    let (dir, file) = compile("oob_fn", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(site_of(&stderr), format!("{}:3:16", file.display()));
}

#[test]
fn oob_in_worker_reports_worker_tid() {
    let src = r#"
(fn worker ((p ptr)) void
  (while (i64.eq (atomic.load_i64 p 0) 0)
    (sys.futex_wait p 0))
  (load.i64 p 70000))
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (stk ptr) (alloc_aligned 65536 64))
  (let (tid i64) (thread.spawn worker (ptr.add stk 65536) buf))
  (print.i64 tid)
  (atomic.store_i64 buf 0 1)
  (sys.futex_wake buf 1)
  (while (i64.eq 1 1) (cpu.pause)))
"#;
    let (dir, file) = compile("oob_worker", src, &["--bounds-check"]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stdout: {stdout:?}\nstderr: {stderr}");
    let spawned: i64 = stdout.trim().parse().expect("tid в stdout не число");
    assert!(spawned > 0, "tid={spawned}");
    assert_eq!(
        parse_hex(&stderr, "tid") as i64,
        spawned,
        "stderr: {stderr:?}"
    );
    assert_eq!(parse_hex(&stderr, "size"), 8);
    assert_eq!(site_of(&stderr), format!("{}:5:3", file.display()));
}

#[test]
fn bounds_panic_works_with_strip() {
    let (dir, file) = compile("oob_strip", OOB_READ, &["--bounds-check", "--strip"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(parse_hex(&stderr, "size"), 8);
    assert_eq!(site_of(&stderr), format!("{}:4:16", file.display()));
    assert_ne!(parse_hex(&stderr, "tid"), 0);
}

#[test]
fn valid_program_under_bounds_check_is_unchanged() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 42)
  (let (x i64) (load.i64 buf 0))
  (print.i64 x)
  (sys.exit 0))
"#;
    let (dir, _) = compile("ok_run", src, &["--bounds-check"]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "42\n");
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
}

#[test]
fn without_flag_program_is_unchanged_and_oob_is_sigsegv() {
    let (dir, _) = compile("no_flag", OOB_READ, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
    // Без --bounds-check защита отсутствует: процесс падает сигналом (код 139
    // у оболочки/None у Command::status.code(), здесь проверяем отсутствие 101).
    assert_ne!(code, 101);
}

#[test]
fn munmap_oob_still_reports_extended_panic() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (sys.munmap p 4096)
  (sys.munmap p 4096)
  (sys.exit 0))
"#;
    let (dir, _) = compile("munmap_oob", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert!(
        stderr.starts_with("[sandyc] PANIC: memory out-of-bounds access "),
        "stderr: {stderr:?}"
    );
    assert!(stderr.contains("addr=0x"), "stderr: {stderr:?}");
    assert!(stderr.contains("size=0x"), "stderr: {stderr:?}");
    assert!(stderr.contains("site="), "stderr: {stderr:?}");
    assert!(stderr.contains("tid=0x"), "stderr: {stderr:?}");
}
