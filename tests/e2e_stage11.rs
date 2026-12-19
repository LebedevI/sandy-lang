//! Этап 11: потоки (clone), futex, атомики.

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

fn asm_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm")
}

/// 4 потока считают квадраты и кладут результаты в 64-байтно разделённые
/// слоты; главный поток ждёт флаги через futex и суммирует.
#[test]
fn four_threads_futex_and_slots() {
    let src = r#"
(fn worker ((arg ptr)) void
  (let (x i64) (load.i64 arg 0))
  (store.i64 arg 8 (i64.mul x x))
  (atomic.store_i64 arg 16 1)
  (let (w i64) (sys.futex_wake (ptr.add arg 16) 1))
  (ret))

(fn _start () void
  (let (slots ptr) (alloc_aligned 256 64))
  (let (stacks ptr) (alloc_aligned 65536 64))
  (let (i i64) 0)
  (while (i64.lt i 4)
    (store.i64 (ptr.add slots (i64.mul i 64)) 0 (i64.add i 1))
    (thread.spawn worker
                 (ptr.add stacks (i64.add (i64.mul i 16384) 16384))
                 (ptr.add slots (i64.mul i 64)))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 4)
    (let (flag ptr) (ptr.add slots (i64.add (i64.mul j 64) 16)))
    (let (seen i64) 0)
    (while (i64.eq seen 0)
      (let (v i64) (atomic.load_i64 flag 0))
      (if (i64.eq v 1) (set seen 1) (else (let (w i64) (sys.futex_wait flag 0)))))
    (set j (i64.add j 1)))
  (let (sum i64) 0)
  (let (k i64) 0)
  (while (i64.lt k 4)
    (let (sp ptr) (ptr.add slots (i64.mul k 64)))
    (set sum (i64.add sum (load.i64 sp 8)))
    (set k (i64.add k 1)))
  (print.i64 sum)
  (sys.exit 0))
"#;
    let d = compile_ok("mt_four", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    // 1 + 4 + 9 + 16
    assert_eq!(out, "30\n");

    let asm = asm_of(&d);
    assert!(asm.contains("syscall"), "нет syscall");
    assert!(
        asm.contains("mov [rsi-16], rax"),
        "не раскладывается fn/arg на новом стеке"
    );
    assert!(
        asm.contains("mov edi, 0x50F00"),
        "clone должен идти с CLONE_VM|...|CLONE_THREAD"
    );
    assert!(asm.contains("mov eax, 56"), "нет syscall 56 (clone)");
    assert!(asm.contains("mov eax, 202"), "нет syscall 202 (futex)");
}

/// Конкурентный инкремент: 4 потока × 100 000 `lock xadd` = 400000.
#[test]
fn atomic_add_concurrent_increments() {
    let src = r#"
(fn adder ((arg ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 100000)
    (let (old i64) (atomic.add_i64 arg 0 1))
    (if (i64.eq old 399999) (let (w i64) (sys.futex_wake arg 1)))
    (set i (i64.add i 1)))
  (ret))

(fn _start () void
  (let (counter ptr) (alloc_aligned 64 64))
  (let (stacks ptr) (alloc_aligned 65536 64))
  (let (i i64) 0)
  (while (i64.lt i 4)
    (thread.spawn adder
                 (ptr.add stacks (i64.add (i64.mul i 16384) 16384))
                 counter)
    (set i (i64.add i 1)))
  (let (total i64) 0)
  (while (i64.lt total 400000)
    (let (w i64) (sys.futex_wait counter total))
    (set total (atomic.load_i64 counter 0)))
  (print.i64 total)
  (sys.exit 0))
"#;
    let d = compile_ok("mt_add", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "400000\n");
    assert!(asm_of(&d).contains("lock xadd"));
}

/// Один поток: tid > 0, результат доезжает, `cpu.pause` попадает в asm.
#[test]
fn single_thread_and_pause() {
    let src = r#"
(fn worker ((arg ptr)) void
  (store.i64 arg 0 12345)
  (atomic.store_i64 arg 8 1)
  (let (w i64) (sys.futex_wake (ptr.add arg 8) 1))
  (ret))

(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (stack ptr) (alloc_aligned 65536 64))
  (let (top ptr) (ptr.add stack 65536))
  (let (tid i64) (thread.spawn worker top buf))
  (print.i64 (i64.gt tid 0))
  (let (seen i64) 0)
  (while (i64.eq seen 0)
    (cpu.pause)
    (let (v i64) (atomic.load_i64 buf 8))
    (if (i64.eq v 1) (set seen 1) (else (let (w i64) (sys.futex_wait (ptr.add buf 8) 0)))))
  (print.i64 (load.i64 buf 0))
  (sys.exit 0))
"#;
    let d = compile_ok("mt_single", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "1\n12345\n");
    assert!(asm_of(&d).contains("pause"));
}

/// Воркер обязан иметь сигнатуру `((arg ptr)) void`, а первый аргумент —
/// имя функции.
#[test]
fn spawn_rejects_bad_worker() {
    let wrong_sig = r#"
(fn worker ((a i64) (b i64)) void
  (ret))
(fn _start () void
  (let (st ptr) (alloc_aligned 65536 64))
  (thread.spawn worker (ptr.add st 65536) st)
  (sys.exit 0))
"#;
    let (_d, out) = run_compiler("mt_bad_sig", wrong_sig);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("воркер"));

    let not_fn = r#"
(fn _start () void
  (let (st ptr) (alloc_aligned 65536 64))
  (thread.spawn 42 st st)
  (sys.exit 0))
"#;
    let (_d, out) = run_compiler("mt_not_fn", not_fn);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("именем функции"));
}

/// Многопоточный бенчмарк: 4 потока × AES-128, 8 ГБ суммарно.
#[test]
fn bench_mt_runs_four_threads() {
    let src = include_str!("../bench/micro/bench_mt.sl");
    let d = compile_ok("mt_bench", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert!(out.contains("threads: 4"), "{out}");
    assert!(out.contains("total bytes: 8192000000"), "{out}");
}
