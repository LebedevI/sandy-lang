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

// ------------------------------------------------ границы и указатели ------

/// Чтение на 1 байт за началом буфера и на огромном смещении — PANIC 101.
#[test]
fn ptr_arithmetic_outside_buffer_panics_under_bounds_check() {
    let neg = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (p ptr) (ptr.add b -1))
  (print.i64 (load.u8 p 0))
  (sys.exit 0))
"#;
    let d = compile("ptr_neg", neg, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let huge = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (p ptr) (ptr.add b 9223372036854775807))
  (print.i64 (load.u8 p 0))
  (sys.exit 0))
"#;
    let d = compile("ptr_huge", huge, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// 8-байтная загрузка у конца 64-байтного буфера: смещение 56 легально,
/// 60 пересекает границу на 4 байта — PANIC.
#[test]
fn wide_access_crossing_buffer_end_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 56 42)
  (let (x i64) (load.i64 b 56))
  (print.i64 x)
  (let (y i64) (load.i64 b 60))
  (print.i64 y)
  (sys.exit 0))
"#;
    let d = compile("wide_cross", src, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert_eq!(out, "42\n");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

// ------------------------------------------------ futex -------------------

/// Слово futex — 4 байта: адрес за буфером ловится bounds-check до syscall.
#[test]
fn futex_out_of_bounds_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.futex_wake (ptr.add b 64) 1))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("futex_oob", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// Последнее 4-байтное слово буфера легально, за ним — PANIC.
#[test]
fn futex_last_word_is_in_bounds() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.u32 b 60 0)
  (let (r i64) (sys.futex_wake (ptr.add b 60) 1))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("futex_edge", src, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "0\n");

    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.futex_wake (ptr.add b 61) 1))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("futex_edge_oob", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// Невыровненный futex (адрес +2 внутри буфера) не портит память:
/// ядро возвращает -EINVAL; bounds-check его пропускает (адрес в границах).
#[test]
fn futex_misaligned_returns_einval_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.futex_wake (ptr.add b 2) 1))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("futex_misalign", src, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "-22\n");
}

// ------------------------------------------------ атомики: выравнивание и границы

/// Матрица невыровненных обращений: `ptr.add b 1/4` и ненулевое смещение
/// `off % 8 != 0` — PANIC 101 для load/store/add, причём в ОБОИХ режимах
/// (align_guard работает всегда, а под `--bounds-check` адрес ещё и внутри
/// буфера, так что до операции доходит именно проверка выравнивания).
#[test]
fn atomic_misalignment_matrix_panics_in_both_modes() {
    let cases = [
        (
            "ptr1_load",
            "(let (p ptr) (ptr.add b 1)) (atomic.load_i64 p 0)",
        ),
        (
            "ptr1_store",
            "(let (p ptr) (ptr.add b 1)) (atomic.store_i64 p 0 7)",
        ),
        (
            "ptr1_add",
            "(let (p ptr) (ptr.add b 1)) (atomic.add_i64 p 0 1)",
        ),
        (
            "ptr4_load",
            "(let (p ptr) (ptr.add b 4)) (atomic.load_i64 p 0)",
        ),
        (
            "ptr4_store",
            "(let (p ptr) (ptr.add b 4)) (atomic.store_i64 p 0 7)",
        ),
        (
            "ptr4_add",
            "(let (p ptr) (ptr.add b 4)) (atomic.add_i64 p 0 1)",
        ),
        ("off4_load", "(atomic.load_i64 b 4)"),
        ("off4_store", "(atomic.store_i64 b 4 7)"),
        ("off4_add", "(atomic.add_i64 b 4 1)"),
        ("off12_add", "(atomic.add_i64 b 12 1)"),
    ];
    for (mode_name, extra) in [("fast", &[][..]), ("bc", &["--bounds-check"][..])] {
        for &(name, body) in cases.iter() {
            let src = format!(
                "(fn _start () void\n  (let (b ptr) (alloc_aligned 64 64))\n  {body}\n  (sys.exit 0))\n"
            );
            let d = compile(&format!("am_{name}_{mode_name}"), &src, extra);
            let (code, _, err) = run_args(&d, &[]);
            assert_eq!(
                code, 101,
                "{name} ({mode_name}): ожидался PANIC 101, stderr: {err}"
            );
            assert!(
                err.contains("unaligned atomic access"),
                "{name} ({mode_name}): stderr: {err}"
            );
        }
    }
}

/// Граница буфера под `--bounds-check`: последнее выровненное слово
/// (смещение 56, 8 байт до конца) легально для store/add/load; любое слово
/// за концом — PANIC 101, в том числе через `ptr.add b 56` + смещение 8.
#[test]
fn atomic_boundary_under_bounds_check() {
    let ok = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (atomic.store_i64 b 56 7)
  (let (old i64) (atomic.add_i64 b 56 3))
  (let (v i64) (atomic.load_i64 b 56))
  (sys.exit (i64.add old v)))
"#;
    let d = compile("atomic_edge_ok", ok, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 17, "old=7 + v=10; stderr: {err}");

    let oob = [
        ("load", "(atomic.load_i64 b 64)"),
        ("store", "(atomic.store_i64 b 64 5)"),
        ("add", "(atomic.add_i64 b 64 1)"),
        ("add_off", "(atomic.add_i64 (ptr.add b 56) 8 1)"),
    ];
    for &(name, body) in oob.iter() {
        let src = format!(
            "(fn _start () void\n  (let (b ptr) (alloc_aligned 64 64))\n  {body}\n  (sys.exit 0))\n"
        );
        let d = compile(&format!("atomic_oob_{name}"), &src, &["--bounds-check"]);
        let (code, _, err) = run_args(&d, &[]);
        assert_eq!(code, 101, "{name}: stderr: {err}");
        assert!(
            err.contains("memory out-of-bounds access"),
            "{name}: stderr: {err}"
        );
    }
}

/// `guard` и `align_guard` не занимают регистры пула и не портят живые
/// значения: пять прижатых локальных (в том числе rsi/rdi) переживают
/// atomic.*; функция из шести прижатых локалей заполняет пул 9/9 с dst,
/// значением и базой — атомарная операция с обеими проверками компилируется
/// и даёт тот же результат, что без флага. Заодно проверяется разметка asm.
#[test]
fn atomic_guards_keep_pool_registers_in_dense_functions() {
    // Пять прижатых локалей: v4 попадает в rsi, v5 — в rdi, которые
    // guard/align_guard сохраняют через push/pop.
    let pin5 = r#"
(fn pin5 ((b ptr)) i64
  (let (v1 i64) 11)
  (let (v2 i64) 22)
  (let (v3 i64) 33)
  (let (v4 i64) 44)
  (let (v5 i64) 55)
  (let (old i64) (atomic.add_i64 b 0 1))
  (atomic.store_i64 b 8 (i64.add v4 v5))
  (let (w i64) (load.i64 b 8))
  (ret (i64.add (i64.add (i64.add v1 v2) (i64.add v3 v4)) (i64.add v5 w))))

(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 0 100)
  (let (r i64) (call pin5 b))
  (if (i64.eq r 264) (sys.exit 0) (else (sys.exit (i64.and r 255)))))
"#;
    // Шесть прижатых локалей + dst + значение + база = пул 9/9.
    let tight6 = r#"
(fn tight ((b ptr)) i64
  (let (v1 i64) 1)
  (let (v2 i64) 2)
  (let (v3 i64) 3)
  (let (v4 i64) 4)
  (let (v5 i64) 5)
  (let (v6 i64) 6)
  (let (old i64) (atomic.add_i64 b 0 10))
  (let (s i64) 0)
  (set s (i64.add s v1))
  (set s (i64.add s v2))
  (set s (i64.add s v3))
  (set s (i64.add s v4))
  (set s (i64.add s v5))
  (set s (i64.add s v6))
  (ret (i64.add s old)))

(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 0 100)
  (let (r i64) (call tight b))
  (if (i64.eq r 121) (sys.exit 0) (else (sys.exit (i64.and r 255)))))
"#;
    // Runtime-смещение (i64.mul) + значение-выражение: адрес и значение
    // считаются во временные регистры до guard/align_guard.
    let dense2 = r#"
(fn dense2 ((b ptr) (k i64)) i64
  (let (a i64) (i64.add k 1))
  (let (c i64) (i64.add k 2))
  (let (d i64) (i64.add k 3))
  (let (old i64) (atomic.add_i64 b (i64.mul k 8) 5))
  (atomic.store_i64 b (i64.mul k 8) (i64.add old a))
  (let (v i64) (atomic.load_i64 b (i64.mul k 8)))
  (ret (i64.add (i64.add a c) (i64.add d v))))

(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 8 10)
  (let (r i64) (call dense2 b 1))
  (if (i64.eq r 21) (sys.exit 0) (else (sys.exit (i64.and r 255)))))
"#;
    for (name, src) in [("pin5", pin5), ("tight6", tight6), ("dense2", dense2)] {
        for (mode, extra) in [("fast", &[][..]), ("bc", &["--bounds-check"][..])] {
            let d = compile(&format!("guard_{name}_{mode}"), src, extra);
            let (code, _, err) = run_args(&d, &[]);
            assert_eq!(code, 0, "{name} ({mode}): stderr: {err}");
            let asm = std::fs::read_to_string(d.join("prog.asm")).expect("нет .asm");
            assert!(
                asm.contains("test edi, 7"),
                "{name} ({mode}): нет align_guard"
            );
            let has_bounds = asm.contains("call __rt_check_bounds");
            assert_eq!(
                has_bounds,
                mode == "bc",
                "{name} ({mode}): guard границ должен быть только под флагом"
            );
        }
    }
}

// ------------------------------------------------ futex: контракт возврата

/// Контракт возврата futex (syscall 202): несовпадение значения → -EAGAIN
/// (-11), wake без ожидающих → 0, невыровненный адрес → -EINVAL (-22),
/// несогласованный адрес → -EFAULT (-14). Под `--bounds-check` несогласованный
/// адрес даёт PANIC 101 (проверяется отдельно), а слово на смещении 4
/// (4-байтное выравнивание, не 8) легально.
#[test]
fn futex_return_contract_single_thread() {
    let fast = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 0 5)
  (let (r1 i64) (sys.futex_wait b 4))
  (let (r2 i64) (sys.futex_wake b 1))
  (let (r3 i64) (sys.futex_wait (ptr.add b 2) 5))
  (let (bad ptr) (ptr.add b 1099511627776))
  (let (r4 i64) (sys.futex_wait bad 0))
  (print.i64 r1)
  (print.i64 r2)
  (print.i64 r3)
  (print.i64 r4)
  (sys.exit 0))
"#;
    let d = compile("futex_contract_fast", fast, &[]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "-11\n0\n-22\n-14\n");

    let bc = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 0 5)
  (store.u32 b 4 0)
  (let (r1 i64) (sys.futex_wait b 4))
  (let (r2 i64) (sys.futex_wake b 1))
  (let (r3 i64) (sys.futex_wait (ptr.add b 2) 5))
  (let (r4 i64) (sys.futex_wake (ptr.add b 4) 1))
  (print.i64 r1)
  (print.i64 r2)
  (print.i64 r3)
  (print.i64 r4)
  (sys.exit 0))
"#;
    let d = compile("futex_contract_bc", bc, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "-11\n0\n-22\n0\n");
}

// ------------------------------------------------ системные вызовы -------

/// sys.write: валидный буфер печатает байт, выход за конец — PANIC до syscall.
#[test]
fn sys_write_bounds_checked() {
    let ok = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.u8 b 0 65)
  (let (r i64) (sys.write 1 b 1))
  (sys.exit r))
"#;
    let d = compile("sw_ok", ok, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 1, "stderr: {err}");
    assert_eq!(out, "A");

    let bad = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.write 1 (ptr.add b 64) 1))
  (sys.exit 0))
"#;
    let d = compile("sw_oob", bad, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// sys.read: пересечение конца буфера и отрицательная длина — PANIC.
#[test]
fn sys_read_bounds_checked() {
    let cross = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.read 0 (ptr.add b 60) 8))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("sr_cross", cross, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let neg = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.read 0 b -1))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("sr_neg", neg, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// sys.fstat: буфер обязан вмещать struct stat (144 байта).
#[test]
fn sys_fstat_short_buffer_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (rc i64) (sys.fstat 0 b))
  (print.i64 rc)
  (sys.exit 0))
"#;
    let d = compile("sfstat_short", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// setsockopt/bind/connect получают буфер+длину: выход за конец ловится
/// до syscall, допустимый буфер доходит до ядра (ошибка EBADF от fd=-1).
#[test]
fn socket_syscall_pointer_args_are_checked() {
    let sso = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.setsockopt -1 1 2 (ptr.add b 61) 4))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("sso_oob", sso, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let bind = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.bind -1 (ptr.add b 56) 16))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("sbind_oob", bind, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let connect = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.connect -1 (ptr.add b 56) 16))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("sconnect_oob", connect, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let ok = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.u32 b 0 1)
  (let (r i64) (sys.setsockopt -1 1 2 b 4))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("sso_valid", ok, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "-9\n");
}

/// sys.getdents64: буфер 64 байта при запросе 8192 — PANIC до syscall.
#[test]
fn sys_getdents64_short_buffer_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (fd i64) (sys.open "/" 0x10000 0))
  (let (r i64) (sys.getdents64 fd b 8192))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("getdents_oob", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// sys.accept: addrlen* проверяется как 4 байта, addr — по значению *addrlen;
/// с валидными указателями доходит до ядра (fd=-1 -> -EBADF).
#[test]
fn sys_accept_pointer_args_are_checked() {
    let bad = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (r i64) (sys.accept -1 b (ptr.add b 61)))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("saccept_oob", bad, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let bad_addr = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 80 64))
  (store.u32 b 60 16)
  (let (r i64) (sys.accept -1 (ptr.add b 70) (ptr.add b 60)))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("saccept_addr_oob", bad_addr, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");

    let ok = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 80 64))
  (store.u32 b 60 16)
  (let (r i64) (sys.accept -1 b (ptr.add b 60)))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("saccept_valid", ok, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "-9\n");
}

// ------------------------------------------------ потоки и стек ------------

/// Заголовок стека потока пишется в [top-16, top): невалидная вершина
/// (близко к началу буфера) даёт PANIC 101, а не тихую порчу .bss.
#[test]
fn spawn_invalid_stack_top_panics_under_bounds_check() {
    let src = r#"
(fn worker ((arg ptr)) void
  (store.i64 arg 0 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (t i64) (thread.spawn worker (ptr.add b 8) b))
  (sys.exit 0))
"#;
    let d = compile("spawn_bad_top", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// Вершина ровно на конце 64-КиБ буфера: заголовок [top-16, top) внутри —
/// поток запускается и завершается.
#[test]
fn spawn_valid_stack_top_at_buffer_end_works() {
    let src = r#"
(fn worker ((arg ptr)) void
  (atomic.add_i64 arg 0 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 65600 64))
  (store.i64 b 0 0)
  (thread.spawn worker (ptr.add b 65600) b)
  (let (done i64) 0)
  (while (i64.lt done 1)
    (set done (atomic.load_i64 b 0))
    (cpu.pause))
  (sys.exit 0))
"#;
    let d = compile("spawn_top_end", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
}

/// `stack_top` не обязан быть кратным 16: кодоген округляет его вниз, и
/// заголовок [top-16, top) всё равно внутри буфера; возвращаемый tid > 0.
#[test]
fn spawn_unaligned_stack_top_is_rounded_down() {
    let src = r#"
(fn worker ((arg ptr)) void
  (atomic.add_i64 arg 0 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 65600 64))
  (store.i64 b 0 0)
  (let (t i64) (thread.spawn worker (ptr.add b 65601) b))
  (let (done i64) 0)
  (while (i64.lt done 1)
    (set done (atomic.load_i64 b 0))
    (cpu.pause))
  (if (i64.gt t 0) (sys.exit 0) (else (sys.exit 5))))
"#;
    for (mode, extra) in [("fast", &[][..]), ("bc", &["--bounds-check"][..])] {
        let d = compile(&format!("spawn_top_odd_{mode}"), src, extra);
        let (code, _, err) = run_args(&d, &[]);
        assert_eq!(code, 0, "{mode}: stderr: {err}");
    }
}

// ------------------------------------------------ mmap / munmap ------------

/// Заполненная таблица (64 живых отображения): 65-е — PANIC 101.
#[test]
fn mmap_cap_full_panics_at_65th_mapping() {
    let src = r#"
(fn _start () void
  (let (i i64) 0)
  (while (i64.lt i 65)
    (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let d = compile("mmap_cap", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("too many memory mappings"), "stderr: {err}");
}

/// Последовательные mmap/munmap переиспользуют слоты таблицы: 200 циклов
/// (больше ёмкости 64) проходят без PANIC.
#[test]
fn mmap_slots_are_reused_after_munmap() {
    let src = r#"
(fn _start () void
  (let (i i64) 0)
  (while (i64.lt i 200)
    (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
    (store.i64 p 0 i)
    (let (x i64) (load.i64 p 0))
    (let (r i64) (sys.munmap p 4096))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let d = compile("mmap_reuse", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
}

/// Частичный munmap убирает запись целиком (консервативно): остаток
/// диапазона перестаёт считаться валидным.
#[test]
fn mmap_partial_munmap_is_conservative() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 8192 3 34 -1 0))
  (store.i64 p 0 5)
  (let (r i64) (sys.munmap p 4096))
  (let (x i64) (load.i64 (ptr.add p 4096) 0))
  (sys.exit x))
"#;
    let d = compile("mmap_partial", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// Успешный munmap, а затем повторный munmap того же диапазона: под
/// --bounds-check запись уже снята, поэтому prepare даёт PANIC 101
/// (без флага ядро вернуло бы 0 — это задокументированное ужесточение).
#[test]
fn mmap_double_munmap_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (let (r1 i64) (sys.munmap p 4096))
  (let (r2 i64) (sys.munmap p 4096))
  (print.i64 r1)
  (print.i64 r2)
  (sys.exit 0))
"#;
    let d = compile("mmap_double", src, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}

/// Неудачный munmap с длиной 0 (EINVAL) и невыровненным адресом не стирает
/// запись; выровненный munmap с длиной, выходящей за отображение, — PANIC.
#[test]
fn mmap_munmap_bounds_are_checked() {
    let len0 = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (store.i64 p 0 11)
  (let (r i64) (sys.munmap p 0))
  (let (x i64) (load.i64 p 0))
  (print.i64 r)
  (sys.exit x))
"#;
    let d = compile("mmap_len0", len0, &["--bounds-check"]);
    let (code, out, err) = run_args(&d, &[]);
    assert_eq!(code, 11, "stderr: {err}");
    assert_eq!(out, "-22\n");

    let beyond = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (let (r i64) (sys.munmap p 8192))
  (print.i64 r)
  (sys.exit 0))
"#;
    let d = compile("mmap_beyond", beyond, &["--bounds-check"]);
    let (code, _, err) = run_args(&d, &[]);
    assert_eq!(code, 101, "stderr: {err}");
    assert!(err.contains("memory out-of-bounds access"), "stderr: {err}");
}
