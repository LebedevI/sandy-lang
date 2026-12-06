//! Этап 19: `--bounds-check` — проверка границ всех обращений к памяти.
//!
//! Каждый `alloc_aligned` регистрируется в таблице `__rt_bufs` (адрес, размер).
//! Перед каждым `load.*`/`store.*`/`avx.load_*`/`avx.store_*`/`sse.*`/
//! `atomic.*` кодоген ставит `call __rt_check_bounds`; если диапазон
//! `[addr, addr+bytes)` не лежит целиком ни в одном буфере — PANIC в stderr и
//! код возврата 101. Без флага не добавляется ни одной инструкции.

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

fn run(dir: &Path) -> (i32, String, String) {
    let exe = dir.join("prog");
    let out = Command::new(&exe).output().expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Доступ ровно до границы буфера легален: 32 + 32 = 64.
#[test]
fn boundary_access_is_allowed() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 42)
  (store.i64 p 32 7)
  (avx.store_ps p 32 (avx.broadcast_ss (i64.to_f32 1)))
  (print.i64 (load.i64 p 0))
  (print.i64 (load.u8 p 63))
  (sys.exit 0))
"#;
    let d = compile("bc_ok", src, &["--bounds-check"]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "легальный доступ не должен падать: {err}");
    assert!(err.is_empty(), "в stderr ничего не должно быть: {err}");
    assert_eq!(out.lines().next(), Some("42"));
}

/// store.i64 по смещению 64 в 64-байтном буфере → 64 + 8 > 64.
#[test]
fn store_past_end_panics() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 1)
  (store.i64 p 64 2)
  (print.str "дошли до конца\n")
  (sys.exit 0))
"#;
    let d = compile("bc_store_oob", src, &["--bounds-check"]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 101, "ожидался код PANIC 101, stderr: {err}");
    assert!(err.contains("out-of-bounds"), "нет сообщения PANIC: {err}");
    assert_eq!(out, "", "после PANIC вывод в stdout не должен появляться");
}

/// Частичный выход вектора: 40 + 32 = 72 > 64.
#[test]
fn vector_partial_out_of_bounds() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (avx.store_ps p 40 (avx.broadcast_ss (i64.to_f32 1)))
  (sys.exit 0))
"#;
    let d = compile("bc_vec_oob", src, &["--bounds-check"]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "вектор за границей не перехвачен: {err}");
    assert!(err.contains("out-of-bounds"));
}

/// Чтение за границей тоже перехватывается (и не тихо). Буфер один: в модели
/// проверки «адрес лежит в ЛЮБОМ зарегистрированном буфере», поэтому чтение
/// из-за конца первого буфера во второй (соседний в .bss) — легально.
#[test]
fn load_past_end_panics() {
    let src = r#"
(fn _start () void
  (let (a ptr) (alloc_aligned 64 64))
  (store.i64 a 0 5)
  (print.i64 (load.i64 a 64))
  (sys.exit 0))
"#;
    let d = compile("bc_load_oob", src, &["--bounds-check"]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 101, "чтение за границей не перехвачено: {err}");
    assert!(
        out.is_empty(),
        "значение из чужого буфера попало в stdout: {out}"
    );
}

/// Запись во второй буфер через легальное смещение — не ложное срабатывание.
#[test]
fn second_buffer_is_legal() {
    let src = r#"
(fn _start () void
  (let (a ptr) (alloc_aligned 64 64))
  (let (b ptr) (alloc_aligned 128 64))
  (store.i64 a 56 1)
  (store.i64 b 120 2)
  (print.i64 (load.i64 a 56))
  (print.i64 (load.i64 b 120))
  (sys.exit 0))
"#;
    let d = compile("bc_two_bufs", src, &["--bounds-check"]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "легальные обращения в двух буферах упали: {err}");
    assert_eq!(out, "1\n2\n");
}

/// Без флага в ассемблере нет ни хелпера, ни таблицы; с флагом — есть.
#[test]
fn zero_overhead_without_flag() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 1)
  (print.i64 (load.i64 p 0))
  (sys.exit 0))
"#;
    let off = compile("bc_off", src, &[]);
    let asm_off = std::fs::read_to_string(off.join("prog.asm")).unwrap();
    assert!(
        !asm_off.contains("__rt_check_bounds"),
        "без флага хелпер не должен появляться"
    );
    assert!(
        !asm_off.contains("__rt_bufs"),
        "без флага таблицы быть не должно"
    );
    let (code, out, _) = run(&off);
    assert_eq!(code, 0);
    assert_eq!(out, "1\n");

    let on = compile("bc_on", src, &["--bounds-check"]);
    let asm_on = std::fs::read_to_string(on.join("prog.asm")).unwrap();
    assert!(
        asm_on.contains("call __rt_check_bounds"),
        "нет вызова проверки"
    );
    // В таблице: буфер аллокации, строковый литерал и слот argv (Этап 22).
    assert!(asm_on.contains("dq buf_1"), "нет записи буфера в таблице");
    assert!(asm_on.contains("__rt_argv_slot"), "нет слота argv");
    let n: usize = asm_on
        .split("__rt_nbufs equ ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .expect("нет __rt_nbufs");
    assert!(n >= 2, "в таблице должно быть минимум 2 записи, а не {n}");
}
