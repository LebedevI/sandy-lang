//! Этап 39, уровень L3: модель памяти (`sandyc::interp::run_program` +
//! `sandyc::memory`) сверяется с нативным исполнением: все ширины
//! `load.*`/`store.*`, `ptr.add`, `store.ptr`/`load.ptr`, строковые
//! литералы, `sys.argc`/`sys.argv`, статический буфер между вызовами,
//! OOB/read-only/невыровненный atomic в модели — `Undefined`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::interp::{Options as ModelOptions, Outcome, run_program};
use sandyc::{lexer, parser, sema};

const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");
const SLREF: &str = env!("CARGO_BIN_EXE_slref");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("model_l3_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn native(name: &str, src: &str, flags: &[&str], args: &[&str]) -> Output {
    let dir = workdir(&format!("{name}_nat"));
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let exe = dir.join("prog");
    let out = Command::new(SANDYC)
        .arg(&file)
        .args(flags)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "компиляция ({flags:?}) не удалась:\n{}\n---\n{src}",
        String::from_utf8_lossy(&out.stderr)
    );
    Command::new(&exe).args(args).output().unwrap()
}

fn model(src: &str, args: &[&str], max_steps: u64) -> sandyc::interp::RunResult {
    let tokens = lexer::tokenize(src).unwrap_or_else(|e| panic!("лексер: {e:?}"));
    let prog = parser::parse(&tokens).unwrap_or_else(|e| panic!("парсер: {e:?}"));
    assert!(
        sema::check(&prog).is_ok(),
        "sema отвергла программу:\n{src}"
    );
    let mut opts = ModelOptions::new(max_steps);
    opts.args = args.iter().map(|s| s.to_string()).collect();
    run_program(&prog, opts)
}

const MEMORY_PROGRAM: &str = r#"
(fn touch ((mode i64)) i64
  (let (p ptr) (alloc_aligned 64 64))
  (if (i64.eq mode 0)
    (store.i64 p 0 42)
    (else (store.i64 p 0 (load.i64 p 0))))
  (ret (load.i64 p 0)))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (ptr.add p 16))
  (store.i64 p 0 1234567890123)
  (store.i64 q 0 -7)
  (print.i64 (load.i64 p 0))
  (print.i64 (load.i64 q 0))
  (store.i64 p 0 -9223372036854775807)
  (print.hex64 (load.i64 p 0))
  (store.u8 p 8 250)
  (print.i64 (load.u8 p 8))
  (store.u16 p 10 65535)
  (print.i64 (load.u16 p 10))
  (store.u32 p 8 4294967295)
  (print.hex64 (load.u32 p 8))
  (store.f64 p 24 (f64.div 1.0 3.0))
  (print.f64 (load.f64 p 24))
  (store.f32 p 32 (f64.to_f32 1.5))
  (print.hex64 (load.u32 p 32))
  (print.i64 (call touch 0))
  (print.i64 (call touch 1))
  (print.i64 (str.len "hello\t\n"))
  (let (s ptr) (str.ptr "ABC"))
  (print.i64 (load.u8 s 0))
  (print.i64 (load.u8 s 1))
  (print.i64 (load.u8 s 2))
  (print.i64 (load.u8 s 3))
  (store.ptr p 40 q)
  (let (r ptr) (load.ptr p 40))
  (print.i64 (load.i64 r 0))
  (sys.exit 0))
"#;

#[test]
fn l3_memory_ops_match_native() {
    let nat = native("memory", MEMORY_PROGRAM, &[], &[]);
    let ref_res = model(MEMORY_PROGRAM, &[], 1_000_000);
    assert_eq!(ref_res.outcome, Outcome::Exit(0));
    assert_eq!(
        nat.status.code(),
        Some(0),
        "натив упал: {}",
        String::from_utf8_lossy(&nat.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&nat.stdout),
        String::from_utf8_lossy(&ref_res.stdout),
        "вывод натива и модели L3 отличается"
    );
}

#[test]
fn l3_oob_readonly_and_unaligned_are_undefined() {
    // Чтение за концом буфера: модель — Undefined; натив с --bounds-check —
    // PANIC 101 (гарантия §7.2).
    let oob = "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (print.i64 (load.i64 p 64))\n  (sys.exit 0))\n";
    let res = model(oob, &[], 1_000_000);
    assert!(
        matches!(&res.outcome, Outcome::Undefined(m) if m.contains("вне выделенного региона")),
        "ожидался Undefined OOB, получено {:?}",
        res.outcome
    );
    let nat = native("oob", oob, &["--bounds-check"], &[]);
    assert_eq!(nat.status.code(), Some(101));
    assert!(String::from_utf8_lossy(&nat.stderr).contains("PANIC"));

    // Запись в строковый литерал: модель — Undefined (read-only).
    let ro = "(fn _start () void\n  (let (s ptr) (str.ptr \"abc\"))\n  (store.u8 s 0 65)\n  (sys.exit 0))\n";
    let res = model(ro, &[], 1_000_000);
    assert!(
        matches!(&res.outcome, Outcome::Undefined(m) if m.contains("read-only")),
        "ожидался Undefined read-only, получено {:?}",
        res.outcome
    );

    // Невыровненный atomic.*: модель — Undefined; натив — PANIC 101 всегда.
    let unaligned = "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (print.i64 (atomic.load_i64 p 4))\n  (sys.exit 0))\n";
    let res = model(unaligned, &[], 1_000_000);
    assert!(
        matches!(&res.outcome, Outcome::Undefined(m) if m.contains("невыровненный")),
        "ожидался Undefined unaligned atomic, получено {:?}",
        res.outcome
    );
    let nat = native("unaligned_atomic", unaligned, &[], &[]);
    assert_eq!(nat.status.code(), Some(101));
}

#[test]
fn l3_argc_argv_match_slref_cli() {
    // argc = 1 + args; argv[i] читается побайтово через load.u8.
    let src = r#"
(fn _start () void
  (print.i64 (sys.argc))
  (let (a ptr) (sys.argv 1))
  (print.i64 (load.u8 a 0))
  (print.i64 (load.u8 a 2))
  (let (b ptr) (sys.argv 2))
  (print.i64 (load.u8 b 0))
  (print.i64 (load.u8 b 1))
  (sys.exit 0))
"#;
    let res = model(src, &["alpha", "beta"], 1_000_000);
    assert_eq!(res.outcome, Outcome::Exit(0));
    let expected = "3\n97\n112\n98\n101\n"; // argc=3, 'a','p', 'b','e'
    assert_eq!(String::from_utf8_lossy(&res.stdout), expected);

    // Тот же результат через CLI slref с `-- alpha beta`.
    let dir = workdir("argv");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(SLREF)
        .arg(&file)
        .args(["--", "alpha", "beta"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), expected);

    // Натив с теми же аргументами (argv[0] — путь, но мы его не читаем).
    let nat = native("argv", src, &[], &["alpha", "beta"]);
    assert_eq!(nat.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&nat.stdout), expected);

    // argv вне диапазона: модель — Undefined (натив — PANIC 101).
    let bad = "(fn _start () void\n  (let (p ptr) (sys.argv 5))\n  (print.i64 (load.u8 p 0))\n  (sys.exit 0))\n";
    let res = model(bad, &[], 1_000_000);
    assert!(matches!(res.outcome, Outcome::Undefined(_)));
    let nat = native("argv_oob", bad, &[], &[]);
    assert_eq!(nat.status.code(), Some(101));
}
