//! Этап 22: файловый ввод-вывод (`open`/`fstat`/`mmap`/`munmap`), аргументы
//! командной строки (`argc`/`argv`) и байтовый SSE-поиск
//! (`broadcast_u8`/`cmpeq_epi8`/`and_epi32`/`movemask_epi8`/`i64.ctz`).

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> PathBuf {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let mut cmd = Command::new(BIN);
    cmd.arg(&file).args(extra);
    let out = cmd.output().expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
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

/// argc/argv: программа видит свои аргументы, строки null-terminated.
#[test]
fn argc_argv_reachable() {
    let src = r#"
(fn puts0 ((p ptr)) void
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (sys.write 1 p n)
  (ret))

(fn _start () void
  (print.i64 (sys.argc))
  (call puts0 (sys.argv 1))
  (print.str "|")
  (call puts0 (sys.argv 2))
  (print.str "\n")
  (sys.exit 0))
"#;
    let d = compile("s21_argv", src, &[]);
    let (code, out, err) = run(&d, &["alpha", "beta"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "3\nalpha|beta\n");
}

/// open + fstat + mmap + munmap: размер и содержимое файла.
#[test]
fn open_fstat_mmap_roundtrip() {
    let src = r#"
(fn _start () void
  (let (st ptr) (alloc_aligned 256 64))
  (let (fd i64) (sys.open (sys.argv 1) 0 0))
  (if (i64.lt fd 0) (sys.exit 3) (else (print.i64 fd)))
  (let (rc i64) (sys.fstat fd st))
  (if (i64.ne rc 0) (sys.exit 4) (else (print.i64 rc)))
  (let (size i64) (load.i64 st 48))
  (print.i64 size)
  (let (m ptr) (sys.mmap 0 size 1 2 fd 0))
  (print.i64 (load.u8 m 0))
  (print.i64 (load.u8 m (i64.sub size 1)))
  (print.i64 (sys.munmap m size))
  (sys.exit 0))
"#;
    let d = compile("s21_mmap", src, &[]);
    let file = d.join("data.bin");
    std::fs::write(&file, b"XYZ123").unwrap();
    let (code, out, err) = run(&d, &[file.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr: {err}");
    // fd, fstat=0, size=6, 'X'=88, '3'=51, munmap=0
    assert_eq!(out, "3\n0\n6\n88\n51\n0\n");
}

/// Тот же тест с --bounds-check: mmap-диапазон регистрируется, ложного
/// PANIC быть не должно.
#[test]
fn mmap_is_transparent_for_bounds_check() {
    let src = r#"
(fn _start () void
  (let (st ptr) (alloc_aligned 256 64))
  (let (fd i64) (sys.open (sys.argv 1) 0 0))
  (let (rc i64) (sys.fstat fd st))
  (let (size i64) (load.i64 st 48))
  (let (m ptr) (sys.mmap 0 size 1 2 fd 0))
  (print.i64 (load.u8 m 0))
  (print.i64 (load.u8 m (i64.sub size 1)))
  (sys.exit 0))
"#;
    let d = compile("s21_mmap_bc", src, &["--bounds-check"]);
    let file = d.join("data.bin");
    std::fs::write(&file, b"ABCdef").unwrap();
    let (code, out, err) = run(&d, &[file.to_str().unwrap()]);
    assert_eq!(code, 0, "PANIC или ошибка: {err}");
    assert_eq!(out, "65\n102\n");
    assert!(!err.contains("PANIC"), "ложный PANIC: {err}");
}

/// Векторный поиск байта: broadcast + cmpeq + and + movemask + ctz.
#[test]
fn sse_byte_search() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 32)
    (store.u8 b i 65)
    (set i (i64.add i 1)))
  (store.u8 b 3 66)
  (store.u8 b 17 66)
  (let (v vec4i) (sse.load_epi32 b 0))
  (let (a vec4i) (sse.broadcast_u8 65))
  (let (m i64) (sse.movemask_epi8 (sse.cmpeq_epi8 v a)))
  (print.i64 m)
  (print.i64 (i64.ctz m))
  ;; второй блок: там ровно один байт 66 на позиции 1
  (let (v2 vec4i) (sse.load_epi32 b 16))
  (let (c vec4i) (sse.broadcast_u8 66))
  (let (m2 i64) (sse.movemask_epi8 (sse.cmpeq_epi8 v2 c)))
  (print.i64 m2)
  (print.i64 (i64.ctz m2))
  (sys.exit 0))
"#;
    let d = compile("s21_sse", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    // 0..15: все 'A' кроме индекса 3 -> 0xFFF7 = 65527; ctz = 0
    // 16..31: 'B' на индексе 1 (17-16) -> 0x0002 = 2; ctz = 1
    assert_eq!(out, "65527\n0\n2\n1\n");
}

/// vpand: пересечение масок первого и последнего байта.
#[test]
fn sse_and_masks() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 16)
    (store.u8 b i 0)
    (set i (i64.add i 1)))
  ;; 'A' на 2, 'B' на 5, а на 5 же (второй блок) — тоже сравнение
  (store.u8 b 2 65)
  (store.u8 b 5 65)
  (store.u8 b 7 66)
  (let (v vec4i) (sse.load_epi32 b 0))
  (let (fa vec4i) (sse.broadcast_u8 65))
  (let (fb vec4i) (sse.broadcast_u8 66))
  (let (m1 vec4i) (sse.cmpeq_epi8 v fa))
  (let (m2 vec4i) (sse.cmpeq_epi8 v fb))
  (print.i64 (sse.movemask_epi8 m1))
  (print.i64 (sse.movemask_epi8 m2))
  (print.i64 (sse.movemask_epi8 (sse.and_epi32 m1 m2)))
  (sys.exit 0))
"#;
    let d = compile("s21_and", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    // 'A' на 2 и 5 -> 0x0024 = 36; 'B' на 7 -> 0x0080 = 128; пересечение = 0
    assert_eq!(out, "36\n128\n0\n");
}

/// store.ptr/load.ptr: указатель переживает путешествие через память.
#[test]
fn pointer_roundtrip() {
    let src = r#"
(fn _start () void
  (let (cell ptr) (alloc_aligned 64 64))
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 4242)
  (store.ptr cell 0 buf)
  (let (back ptr) (load.ptr cell 0))
  (print.i64 (load.i64 back 0))
  (sys.exit 0))
"#;
    let d = compile("s21_ptr", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "4242\n");
}

/// Строковые литералы теперь null-terminated: sys.open работает с литералом.
#[test]
fn string_literal_is_c_string() {
    let src = r#"
(fn _start () void
  (let (fd i64) (sys.open "/etc/hostname" 0 0))
  (print.i64 (i64.gt fd 2))
  (let (st ptr) (alloc_aligned 256 64))
  (print.i64 (sys.fstat fd st))
  (print.i64 (i64.gt (load.i64 st 48) 0))
  (sys.exit 0))
"#;
    let d = compile("s21_cstr", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "1\n0\n1\n");
}
