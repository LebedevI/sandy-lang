//! Этап 39, уровень L5: детерминированные `atomic.*` в одном потоке
//! (load/store/add, возврат прежнего значения `add`, обёртывание) —
//! модель против нативного исполнения.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::interp::{Options as ModelOptions, Outcome, run_program};
use sandyc::{lexer, parser, sema};

const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("model_l5_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn native(name: &str, src: &str) -> Output {
    let dir = workdir(&format!("{name}_nat"));
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let exe = dir.join("prog");
    let out = Command::new(SANDYC)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}\n---\n{src}",
        String::from_utf8_lossy(&out.stderr)
    );
    Command::new(&exe).output().unwrap()
}

fn model(src: &str) -> sandyc::interp::RunResult {
    let tokens = lexer::tokenize(src).unwrap_or_else(|e| panic!("лексер: {e:?}"));
    let prog = parser::parse(&tokens).unwrap_or_else(|e| panic!("парсер: {e:?}"));
    assert!(
        sema::check(&prog).is_ok(),
        "sema отвергла программу:\n{src}"
    );
    run_program(&prog, ModelOptions::new(1_000_000))
}

const ATOMIC_PROGRAM: &str = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (atomic.store_i64 p 0 100)
  (print.i64 (atomic.load_i64 p 0))
  (print.i64 (atomic.add_i64 p 0 7))
  (print.i64 (atomic.load_i64 p 0))
  (atomic.store_i64 p 8 -5)
  (print.i64 (atomic.add_i64 p 8 5))
  (print.i64 (atomic.load_i64 p 8))
  (print.hex64 (atomic.add_i64 p 0 9223372036854775807))
  (print.hex64 (atomic.load_i64 p 0))
  (atomic.store_i64 p 56 11)
  (print.hex64 (atomic.add_i64 p 56 10))
  (sys.exit 0))
"#;

#[test]
fn l5_atomics_match_native() {
    let nat = native("atomics", ATOMIC_PROGRAM);
    let ref_res = model(ATOMIC_PROGRAM);
    assert_eq!(ref_res.outcome, Outcome::Exit(0));
    assert_eq!(
        nat.status.code(),
        Some(0),
        "натив упал: {}",
        String::from_utf8_lossy(&nat.stderr)
    );
    let out_nat = String::from_utf8_lossy(&nat.stdout);
    let out_ref = String::from_utf8_lossy(&ref_res.stdout);
    assert_eq!(
        out_nat, out_ref,
        "atomic.*: вывод натива и модели отличается"
    );
    // Конкретные значения: 100, old=100, 107, old=-5, 0, old=107 (0x6b), 107+MAX=0x800000000000006a, old=11.
    assert_eq!(
        out_ref,
        "100\n100\n107\n-5\n0\n0x000000000000006b\n0x800000000000006a\n0x000000000000000b\n"
    );
}
