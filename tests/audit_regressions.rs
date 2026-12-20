//! Регрессионные тесты технического аудита (этап 27, docs/technical-audit.md).
//!
//! Каждый тест закрывает конкретный дефект или инвариант, проверенный вручную
//! до исправления:
//!
//! * P1: inline-функция как воркер `thread.spawn` (было: nasm «symbol not defined»);
//! * P1: атомарные операции по невыровненному адресу (были: молча не атомарны,
//!   `lock xadd` на split-lock);
//! * P1: регистрация `mmap`/`munmap` в проверке границ (были: use-after-unmap
//!   проходил мимо проверки, а второй `mmap` в одном вызове давал ложный PANIC);
//! * P2: лимиты ABI на объявлении функции, контракт `_start`, границы `sys.argv`;
//! * инварианты регистрового аллокатора и ISA-профиля Sandy Bridge.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("audit_{name}"));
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

/// Компиляция обязана упасть; возвращает stderr для проверки текста ошибки.
fn compile_err(name: &str, src: &str, extra: &[&str]) -> String {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        !out.status.success(),
        "ожидалась ошибка компиляции, но она прошла: {src}"
    );
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn run(dir: &Path) -> (i32, String, String) {
    run_args(dir, &[])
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

fn asm(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm рядом с исходником")
}

// ---------------------------------------------------------------- sema ----

/// P1: `thread.spawn` берёт адрес воркера, а тело inline-функции встраивается
/// в места вызова — символа в объектном файле нет. Диагностика обязана быть
/// на этапе анализа, а не «symbol not defined» от nasm.
#[test]
fn inline_worker_is_rejected() {
    let src = r#"
(fn _start () void
  (let (st ptr) (alloc_aligned 65536 64))
  (let (arg ptr) (alloc_aligned 64 64))
  (thread.spawn worker st arg)
  (sys.exit 0))

(inline fn worker ((arg ptr)) void
  (sys.exit 0))
"#;
    let err = compile_err("inline_worker", src, &[]);
    assert!(
        err.contains("не может быть `inline fn`"),
        "нет внятного сообщения: {err}"
    );
    assert!(
        !err.contains("symbol"),
        "до ассемблера доходить не должно: {err}"
    );
}

/// P2: пролог молча пропускал параметры сверх 6 целочисленных — слот оставался
/// неинициализированным. Проверка должна стоять на объявлении функции.
#[test]
fn seven_int_params_are_rejected() {
    let src = r#"
(fn seven ((a i64) (b i64) (c i64) (d i64) (e i64) (f i64) (g i64)) i64
  (ret a))

(fn _start () void
  (sys.exit 0))
"#;
    let err = compile_err("abi7", src, &[]);
    assert!(err.contains("7 целочисленных параметров"), "текст: {err}");
    assert!(
        err.contains("максимум") || err.contains("только 6"),
        "текст: {err}"
    );
}

/// Ровно 6 целочисленных параметров — легально и работает.
#[test]
fn six_int_params_are_accepted() {
    let src = r#"
(fn sum6 ((a i64) (b i64) (c i64) (d i64) (e i64) (f i64)) i64
  (ret (i64.add (i64.add (i64.add a b) (i64.add c d)) (i64.add e f))))

(fn _start () void
  (sys.exit (call sum6 1 2 3 4 5 6)))
"#;
    let d = compile("abi6", src, &[]);
    assert_eq!(run(&d).0, 21);
}

/// Восемь XMM-параметров — предел; девять — ошибка.
#[test]
fn vec_param_limit_is_eight() {
    let ok = r#"
(fn f8 ((a f32) (b f32) (c f32) (d f32) (e f32) (f f32) (g f32) (h f32)) f32
  (ret a))

(fn _start () void
  (sys.exit 0))
"#;
    compile("abi_vec8", ok, &[]);

    let bad = r#"
(fn f9 ((a f32) (b f32) (c f32) (d f32) (e f32) (f f32) (g f32) (h f32) (i f32)) f32
  (ret a))

(fn _start () void
  (sys.exit 0))
"#;
    let err = compile_err("abi_vec9", bad, &[]);
    assert!(err.contains("9 векторных"), "текст: {err}");
}

/// P2: контракт точки входа — без параметров.
#[test]
fn start_with_params_is_rejected() {
    let src = r#"
(fn _start ((x i64)) void
  (sys.exit 0))
"#;
    let err = compile_err("start_params", src, &[]);
    assert!(err.contains("не может иметь параметров"), "текст: {err}");
}

/// P2: контракт точки входа — только `void`.
#[test]
fn start_with_non_void_return_is_rejected() {
    let src = r#"
(fn _start () i64
  (ret 0))
"#;
    let err = compile_err("start_ret", src, &[]);
    assert!(err.contains("обязан возвращать `void`"), "текст: {err}");
}

// ------------------------------------------------------ argv / mmap ------

/// P2: `sys.argv` за пределами `argc` — PANIC, а не SIGSEGV на случайной памяти.
#[test]
fn argv_index_past_argc_panics() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 100000))
  (sys.exit (load.u8 p 0)))
"#;
    let d = compile("argv_oob", src, &[]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("argv index out of range"), "stderr: {err}");
}

/// Отрицательный индекс — тоже PANIC (иначе читается argc как указатель).
#[test]
fn argv_negative_index_panics() {
    let src = r#"
(fn _start () void
  (let (i i64) (i64.sub 0 1))
  (let (p ptr) (sys.argv i))
  (sys.exit (load.u8 p 0)))
"#;
    let d = compile("argv_neg", src, &[]);
    let (code, _, err) = run_args(&d, &["prog"]);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("argv index out of range"), "stderr: {err}");
}

/// Легальный индекс продолжает работать и отдаёт нужный аргумент.
#[test]
fn argv_valid_index_works() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.argv 1))
  (print.i64 (load.u8 p 0))
  (sys.exit 0))
"#;
    let d = compile("argv_ok", src, &[]);
    // argv[0] — путь к самому ELF, поэтому «A» приходит как argv[1].
    let (code, out, err) = run_args(&d, &["A"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out.lines().next(), Some("65")); // 'A'
}

/// P1: обращение к снятому отображению обязано ловиться проверкой границ
/// (было: запись оставалась в таблице, и программа падала SIGSEGV).
#[test]
fn use_after_munmap_panics_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (store.i64 p 0 42)
  (let (r i64) (sys.munmap p 4096))
  (let (x i64) (load.i64 p 0))
  (sys.exit (i64.add r x)))
"#;
    let d = compile("munmap_uaf", src, &["--bounds-check"]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("out-of-bounds"), "stderr: {err}");
}

/// Неудачный `munmap` не должен стирать действительную запись: после EINVAL
/// (адрес не выровнен по странице) чтение по-прежнему легально.
#[test]
fn failed_munmap_keeps_registration() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (store.i64 p 0 11)
  (let (q ptr) (ptr.add p 1))
  (let (r i64) (sys.munmap q 4096))
  (let (v i64) (load.i64 p 0))
  (sys.exit v))
"#;
    let d = compile("munmap_fail", src, &["--bounds-check"]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 11, "чтение живого отображения сломано: {err}");
}

/// P1: два `mmap` в одном и том же месте исходника (вызов дважды) регистрируют
/// оба отображения — раньше слот хранил только последнее и давал ложный PANIC.
#[test]
fn two_mmaps_from_one_call_site_are_both_valid() {
    let src = r#"
(fn grab ((n i64)) ptr
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (store.i64 p 0 n)
  (ret p))

(fn _start () void
  (let (a ptr) (call grab 7))
  (let (b ptr) (call grab 1))
  (sys.exit (i64.add (load.i64 a 0) (load.i64 b 0))))
"#;
    let d = compile("mmap_twice", src, &["--bounds-check"]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 8, "ложный PANIC или потеря записи: {err}");
}

// ------------------------------------------------------------ атомики -----

/// P1: `atomic.add_i64` по невыровненному адресу — PANIC (split lock / потеря
/// атомарности), а не тихое продолжение.
#[test]
fn unaligned_atomic_add_panics() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (p ptr) (ptr.add b 1))
  (atomic.add_i64 p 0 5)
  (sys.exit 0))
"#;
    let d = compile("atomic_add_unaligned", src, &[]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("unaligned atomic access"), "stderr: {err}");
}

#[test]
fn unaligned_atomic_load_panics() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (p ptr) (ptr.add b 4))
  (print.i64 (atomic.load_i64 p 0))
  (sys.exit 0))
"#;
    let d = compile("atomic_load_unaligned", src, &[]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("unaligned atomic access"), "stderr: {err}");
}

#[test]
fn unaligned_atomic_store_panics() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (let (p ptr) (ptr.add b 8))
  (atomic.store_i64 p 1 7)
  (sys.exit 0))
"#;
    let d = compile("atomic_store_unaligned", src, &[]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("unaligned atomic access"), "stderr: {err}");
}

/// Выровненные операции сохраняют семантику: `lock xadd` возвращает ПРЕЖНЕЕ
/// значение, `load`/`store` работают как 8-байтные mov.
#[test]
fn aligned_atomics_keep_semantics() {
    let src = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 8 10)
  (let (old i64) (atomic.add_i64 b 8 5))
  (let (v i64) (atomic.load_i64 b 8))
  (atomic.store_i64 b 16 3)
  (let (w i64) (atomic.load_i64 b 16))
  (sys.exit (i64.add (i64.add old v) w)))
"#;
    let d = compile("atomic_aligned", src, &[]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 28, "10 (старое) + 15 (новое) + 3 = 28; stderr: {err}");
}

// -------------------------------------------------- проверка границ ------

/// Регрессия этапа 19: выход за конец ОДИНОЧНОГО буфера ловится и без mmap.
#[test]
fn oob_read_on_single_buffer_panics() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (print.i64 (load.i64 p 64))
  (sys.exit 0))
"#;
    let d = compile("bc_oob_read", src, &["--bounds-check"]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
    assert!(err.contains("out-of-bounds"), "stderr: {err}");
}

/// Memory-folding не должен подставлять загрузку в арифметическую инструкцию
/// в обход проверки границ. Последний допустимый адрес остаётся доступным.
#[test]
fn folded_loads_respect_bounds_check() {
    let cases = [
        ("i64", "i64", "0", "i64.add 1 (load.i64 p {offset})", 56),
        (
            "f32",
            "f32",
            "(i64.to_f32 0)",
            "f32.add (i64.to_f32 1) (load.f32 p {offset})",
            60,
        ),
        (
            "f64",
            "f64",
            "(i64.to_f64 0)",
            "f64.add (i64.to_f64 1) (load.f64 p {offset})",
            56,
        ),
        (
            "sse",
            "vec4f",
            "(sse.load_ps p 0)",
            "sse.add_ps x (sse.load_ps p {offset})",
            48,
        ),
        (
            "avx",
            "vec8f",
            "(avx.load_ps p 0)",
            "avx.add_ps x (avx.load_ps p {offset})",
            32,
        ),
        (
            "aes",
            "vec4i",
            "(sse.load_epi32 p 0)",
            "aes.enc x (sse.load_epi32 p {offset})",
            48,
        ),
    ];
    for (name, ty, init, expr, last) in cases {
        for (suffix, offset, expected) in [("oob", 64, 101), ("last", last, 0)] {
            let expr = expr.replace("{offset}", &offset.to_string());
            let src = format!(
                r#"(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (let (x {ty}) {init})
  (while (i64.lt i 1)
    (set x ({expr}))
    (set i (i64.add i 1)))
  (sys.exit 0))"#
            );
            let d = compile(
                &format!("bc_folded_{name}_{suffix}"),
                &src,
                &["--bounds-check"],
            );
            let (code, _, err) = run(&d);
            assert_eq!(code, expected, "случай {name}/{suffix}, stderr: {err}");
            if expected == 101 {
                assert!(err.contains("out-of-bounds"), "stderr: {err}");
            }
        }
    }
}

#[test]
fn oob_write_on_single_buffer_panics() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 64 1)
  (sys.exit 0))
"#;
    let d = compile("bc_oob_write", src, &["--bounds-check"]);
    let (code, _, err) = run(&d);
    assert_eq!(code, 101, "ожидался PANIC, stderr: {err}");
}

/// Без `--bounds-check` в ассемблере нет ни проверок границ, ни их рантайма;
/// проверка выравнивания атомиков при этом остаётся (она не про границы).
#[test]
fn fast_mode_has_no_bounds_runtime() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 1)
  (let (v i64) (load.i64 p 0))
  (sys.exit v))
"#;
    let d = compile("fast_no_bc", src, &[]);
    let text = asm(&d);
    assert!(
        !text.contains("__rt_check_bounds"),
        "быстрая сборка получила проверки"
    );
    assert!(
        !text.contains("__rt_bufs"),
        "таблица буферов попала в быструю сборку"
    );
    assert_eq!(run(&d).0, 1);

    let atomic = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (atomic.store_i64 p 0 4)
  (sys.exit (atomic.load_i64 p 0)))
"#;
    let d2 = compile("fast_atomic", atomic, &[]);
    let text2 = asm(&d2);
    assert!(
        text2.contains("__rt_align_fail"),
        "нет проверки выравнивания"
    );
    assert!(
        !text2.contains("__rt_check_bounds"),
        "границы в быстрой сборке"
    );
    assert_eq!(run(&d2).0, 4);
}

// ----------------------------------------- регистровый аллокатор --------

/// Вложенные циклы с вызовом функции внутри: счётчик, аккумулятор и индекс
/// обязаны выжить, промоция не должна ломаться о `call`.
#[test]
fn nested_loops_with_call() {
    let src = r#"
(fn mix ((a i64) (b i64)) i64
  (ret (i64.add (i64.mul a 10) b)))

(fn _start () void
  (let (i i64) 0)
  (let (acc i64) 0)
  (while (i64.lt i 3)
    (let (j i64) 0)
    (while (i64.lt j 4)
      (set acc (i64.add acc (call mix i j)))
      (set j (i64.add j 1)))
    (set i (i64.add i 1)))
  (sys.exit acc))
"#;
    let d = compile("ra_nested", src, &[]);
    // Σ(10i + j) по i<3, j<4 = 10*4*(0+1+2) + 3*(0+1+2+3) = 120 + 18 = 138
    assert_eq!(run(&d).0, 138);
}

/// Разные наборы живых переменных в ветках `if`: значения из обеих ветвей
/// обязаны пережить слияние (прижатые сбрасываются в слоты до ветвления).
#[test]
fn if_branches_keep_both_values() {
    let src = r#"
(fn _start () void
  (let (a i64) 5)
  (let (b i64) 7)
  (let (c i64) 1)
  (if (i64.gt a b)
    (set a (i64.add a 100))
    (else (set b (i64.add b 100))))
  (sys.exit (i64.add (i64.add a b) c)))
"#;
    let d = compile("ra_if", src, &[]);
    assert_eq!(run(&d).0, 113); // 5 + 107 + 1
}

/// Глубокое вложенное выражение: временные регистры не должны затирать
/// друг друга.
#[test]
fn deep_nested_expression() {
    let src = r#"
(fn _start () void
  (let (r i64)
    (i64.add
      (i64.mul (i64.add 2 3) (i64.sub 4 1))
      (i64.mul (i64.div 10 2) (i64.add 1 2))))
  (sys.exit r))
"#;
    let d = compile("ra_deep", src, &[]);
    assert_eq!(run(&d).0, 30); // 5*3 + 5*3
}

/// При исчерпании девяти GPR fallback обязан сохранять операцию: коммутативные
/// and/or/xor выполняются с lhs на стеке, а sub требует обратного порядка.
#[test]
fn deep_nested_int_bin_register_fallback() {
    let cases: [(&str, i64, fn(i64, i64) -> i64); 4] = [
        ("i64.and", -1, |a, b| a & b),
        ("i64.or", 0, |a, b| a | b),
        ("i64.xor", 0, |a, b| a ^ b),
        ("i64.sub", 1, |a, b| a - b),
    ];
    let mut body = String::new();
    let mut expected = String::new();
    for (op, outer, apply) in cases {
        for (lhs, rhs) in [(6, 3), (3, 6)] {
            let mut expr = format!("({op} {lhs} {rhs})");
            let mut value = apply(lhs, rhs);
            for _ in 0..8 {
                expr = format!("({op} {outer} {expr})");
                value = apply(outer, value);
            }
            body.push_str(&format!("(print.i64 {expr})\n"));
            expected.push_str(&format!("{value}\n"));
        }
    }
    let src = format!("(fn _start () void\n{body}(sys.exit 0))");
    let d = compile("ra_deep_int_bin_fallback", &src, &[]);
    let (code, stdout, stderr) = run(&d);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, expected);
}

/// Вызов с шестью аргументами после плотного заполнения пула: ABI-регистры
/// пересекаются с пулом, живые значения обязаны сохраниться.
#[test]
fn six_arg_call_with_live_locals() {
    let src = r#"
(fn sum6 ((a i64) (b i64) (c i64) (d i64) (e i64) (f i64)) i64
  (ret (i64.add (i64.add a b) (i64.add (i64.add c d) (i64.add e f)))))

(fn _start () void
  (let (x i64) 100)
  (let (y i64) 200)
  (let (z i64) 300)
  (let (s i64) (call sum6 1 2 3 4 5 6))
  (sys.exit (i64.sub (i64.add x (i64.add y z)) s)))
"#;
    let d = compile("ra_six_args", src, &[]);
    // 600 - 21 = 579, но код возврата — младшие 8 бит
    assert_eq!(run(&d).0, 579 % 256);
}

/// Векторный параметр и векторный возврат (`vec8f` через xmm/ymm).
#[test]
fn vec_param_and_return() {
    let src = r#"
(fn add8 ((a vec8f) (b vec8f)) vec8f
  (ret (avx.add_ps a b)))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (let (v vec8f) (avx.load_ps p 0))
  (let (w vec8f) (call add8 v v))
  (avx.store_ps p 0 w)
  (sys.exit (f32.to_i64 (load.f32 p 0))))
"#;
    let d = compile("ra_vec_ret", src, &[]);
    assert_eq!(run(&d).0, 2);
}

/// Ловушка `(set v (op a v))`: выражение читает саму переменную не в первом
/// операнде — приёмник не должен затирать старое значение.
#[test]
fn self_assign_with_variable_on_the_right() {
    let src = r#"
(fn _start () void
  (let (v i64) 10)
  (set v (i64.sub 30 v))     ; v справа, приёмник — тот же регистр
  (set v (i64.div v 2))
  (sys.exit v))
"#;
    let d = compile("ra_self_assign", src, &[]);
    assert_eq!(run(&d).0, 10); // (30-10)/2
}

// ------------------------------------------------------------- ISA -------

/// Профиль Sandy Bridge: ни AVX2, ни FMA, ни BMI — ни в одной ветви кодогена.
#[test]
fn no_avx2_fma_bmi_instructions() {
    let src = r#"
(fn reduce8 ((p ptr)) f32
  (let (a vec8f) (avx.load_ps p 0))
  (let (b vec8f) (avx.mul_ps a a))
  (let (s8 vec8f) (avx.add_ps a b))
  (let (s4 vec4f) (sse.add_ps (avx.cast_f128_lo s8) (avx.extract_f128_hi s8)))
  (let (h vec4f) (sse.hadd_ps s4 s4))
  (ret (sse.extract_f32_0 h)))

(fn _start () void
  (let (p ptr) (alloc_aligned 128 64))
  (store.f32 p 0 (i64.to_f32 3))
  (let (x i64) 7)
  (let (sh i64) (i64.shl x 3))
  (let (r i64) (i64.or (i64.and sh 0xFF) (i64.xor x 5)))
  (let (v f32) (call reduce8 p))
  (sys.exit (i64.add (f32.to_i64 v) r)))
"#;
    let d = compile("isa_scan", src, &[]);
    let text = asm(&d);
    let forbidden = [
        "vpmulld",
        "vpaddd",
        "vpsubd",
        "vpbroadcast",
        "vfmadd",
        "vfmsub",
        "vfnmadd",
        "vaesenc",
        "vaesdec",
        "andn ",
        "bextr",
        "mulx",
        "pdep",
        "pext",
        "sarx",
        "shlx",
        "shrx",
        "blsr",
        "blsi",
        "kmov",
        "zmm",
    ];
    for op in forbidden {
        assert!(
            !text.contains(op),
            "в ассемблере нашлась запрещённая для Sandy Bridge инструкция `{op}`"
        );
    }
    // Контроль: 256-битные целочисленные операции тоже запрещены.
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with(';') {
            continue;
        }
        if l.contains("ymm") {
            assert!(
                !l.starts_with("vpadd") && !l.starts_with("vpsub") && !l.starts_with("vpmul"),
                "256-битная целочисленная операция на ymm: {l}"
            );
        }
    }
}
