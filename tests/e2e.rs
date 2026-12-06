//! Сквозные тесты Этапа 1: компиляция `.sl` -> ELF и проверка кода возврата.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandy-lang");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

struct Artifacts {
    dir: PathBuf,
    asm: String,
    stdout: String,
}

fn compile(src: &str, name: &str) -> Artifacts {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");

    let out = Command::new(BIN)
        .arg(&file)
        .arg("-v")
        .output()
        .expect("не удалось запустить компилятор");

    assert!(
        out.status.success(),
        "компиляция не удалась:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let asm = std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm");
    Artifacts {
        dir,
        asm,
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
    }
}

/// Компилирует программу, запускает ELF и возвращает код возврата.
fn compile_and_run(src: &str, name: &str) -> i32 {
    let a = compile(src, name);
    let exe = a.dir.join("prog");
    assert!(
        exe.is_file(),
        "не создан исполняемый файл {}",
        exe.display()
    );
    let run = Command::new(&exe)
        .output()
        .expect("не удалось запустить ELF");
    run.status.code().expect("процесс завершён по сигналу")
}

#[test]
fn arithmetic_end_to_end() {
    let src = r#"
;; Этап 1: арифметика + код возврата
(fn _start () void
  (let (x i64) 40)
  (let (y i64) (i64.add x 2))
  (sys.exit y))
"#;
    assert_eq!(compile_and_run(src, "arith"), 42);
}

#[test]
fn mul_sub_nested() {
    // (5*8) + (10-8) = 42 — проверяем вложенность и работу стека
    let src = r#"
(fn _start () void
  (sys.exit (i64.add (i64.mul 5 8) (i64.sub 10 8))))
"#;
    assert_eq!(compile_and_run(src, "nested"), 42);
}

#[test]
fn subtraction_order_is_correct() {
    // 10 - 3 = 7, а не 3 - 10: проверяем порядок операндов
    let src = r#"
(fn _start () void
  (let (a i64) 10)
  (let (b i64) 3)
  (sys.exit (i64.sub a b)))
"#;
    assert_eq!(compile_and_run(src, "sub_order"), 7);
}

#[test]
fn negative_intermediate() {
    // 42 + (2 - 50) + 6 = 0
    let src = r#"
(fn _start () void
  (sys.exit (i64.add (i64.add 42 (i64.sub 2 50)) 6)))
"#;
    assert_eq!(compile_and_run(src, "negative"), 0);
}

#[test]
fn exit_code_is_full_byte() {
    // 255 — максимальный код возврата
    let src = r#"
(fn _start () void
  (sys.exit (i64.mul 51 5)))
"#;
    assert_eq!(compile_and_run(src, "byte_exit"), 255);
}

#[test]
fn asm_uses_only_sandy_bridge_safe_instructions() {
    let src = r#"
(fn _start () void
  (sys.exit (i64.add 40 2)))
"#;
    let a = compile(src, "asm_check");
    let asm = a.asm.to_lowercase();
    for forbidden in ["vaddps", "ymm", "vpadd", "pdep", "pext", "tzcnt", "zmm"] {
        assert!(
            !asm.contains(forbidden),
            "в ассемблере найдена запрещённая конструкция `{forbidden}`"
        );
    }
    assert!(
        asm.contains("syscall"),
        "нет syscall в сгенерированном коде"
    );
    assert!(
        asm.contains("global _start"),
        "нет глобального символа _start"
    );
}

#[test]
fn type_error_is_rejected() {
    // i64.add с константой-строкой невозможен, но проверим несогласованный let
    let src = r#"
(fn _start () void
  (let (x u64) 1)
  (let (y i64) x)
  (sys.exit y))
"#;
    let dir = workdir("type_error");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(BIN).arg(&file).output().unwrap();
    assert!(
        !out.status.success(),
        "компилятор должен был отвергнуть программу"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("тип"),
        "в диагностике нет упоминания типа: {stderr}"
    );
}

#[test]
fn unknown_op_is_rejected_with_isa_hint() {
    let src = r#"
(fn _start () void
  (sys.exit (avx2.add_epi32 1 2)))
"#;
    let dir = workdir("bad_op");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(BIN).arg(&file).output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
    assert!(stderr.contains("avx2"), "нет подсказки про AVX2: {stderr}");
}

#[test]
fn missing_entry_point_is_rejected() {
    let src = r#"
(fn main () void
  (sys.exit 0))
"#;
    let dir = workdir("no_entry");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(BIN).arg(&file).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("_start"));
}

#[test]
fn missing_ret_is_rejected() {
    let src = r#"
(fn helper () i64
  (let (x i64) 1))
"#;
    let dir = workdir("no_ret");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(BIN).arg(&file).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("ret"));
}
