//! Этап 30: складка «маска + сравнение с нулём» в `test` для Sandy Bridge.
//!
//! `(i64.eq (i64.and v K) 0)` и `(i64.ne (i64.and v K) 0)` эмитятся как
//! `test v, K` + `jcc`/`setcc` вместо материализации маски (`mov`/`and`/
//! `cmp`). Важно: с `i64.or` такая замена НЕверна — `(v | K) == 0` только
//! при `v == 0` и `K == 0`, а `test v, K` даёт `ZF=1` при отсутствии общих
//! бит; регрессионный тест ниже это фиксирует.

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
    let out = Command::new(BIN)
        .current_dir(&dir)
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

fn run(dir: &Path) -> (i32, String, String) {
    let out = Command::new(dir.join("prog"))
        .current_dir(dir)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Строки с инструкциями (без комментариев `;`) — для проверок по .asm.
fn ins_lines(dir: &Path) -> Vec<String> {
    let asm = std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm");
    asm.lines()
        .filter(|l| !l.trim_start().starts_with(';'))
        .map(|l| l.to_string())
        .collect()
}

/// Проверка чётности `(i64.eq (i64.and n 1) 0)` в условии `if` идёт через
/// `test` + переход; инструкции `and` в ассемблере нет.
#[test]
fn parity_if_uses_test_not_and() {
    let src = r#"
(fn _start () void
  (let (n i64) 0)
  (let (evens i64) 0)
  (let (odds i64) 0)
  (while (i64.lt n 100)
    (if (i64.eq (i64.and n 1) 0)
        (set evens (i64.add evens 1))
        (else (set odds (i64.add odds 1))))
    (set n (i64.add n 1)))
  (print.i64 evens)
  (print.i64 odds)
  (sys.exit 0))
"#;
    let d = compile("s30_parity", src, &[]);
    let ins = ins_lines(&d);
    assert!(
        ins.iter().any(|l| l.contains("test ")),
        "test не найден:\n{}",
        ins.join("\n")
    );
    assert!(
        !ins.iter().any(|l| l.contains(" and ")),
        "материализация маски осталась:\n{}",
        ins.join("\n")
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "50\n50\n");
}

/// Маска как ЗНАЧЕНИЕ: `(i64.ne (i64.and n 3) 0)` — test + setcc, без `and`.
#[test]
fn mask_compare_as_value_uses_setcc() {
    let src = r#"
(fn _start () void
  (let (n i64) 0)
  (let (acc i64) 0)
  (while (i64.lt n 100)
    (set acc (i64.add acc (i64.ne (i64.and n 3) 0)))
    (set n (i64.add n 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s30_maskval", src, &[]);
    let ins = ins_lines(&d);
    assert!(
        ins.iter().any(|l| l.contains("test ")) && ins.iter().any(|l| l.contains("setne")),
        "test/setcc не найдены:\n{}",
        ins.join("\n")
    );
    assert!(
        !ins.iter().any(|l| l.contains(" and ")),
        "материализация маски осталась:\n{}",
        ins.join("\n")
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // n % 4 == 0 ровно для n = 0,4,...,96 (25 чисел), остальные 75
    assert_eq!(out, "75\n");
}

/// Регрессия: `i64.or` НЕ должен складываться в `test` — математически это
/// другое. `(n | 1) == 0` ложно всегда, `(n | 0) == 0` верно только при n=0.
#[test]
fn or_compare_must_not_be_folded() {
    let src = r#"
(fn _start () void
  (let (n i64) 0)
  (let (acc i64) 0)
  (while (i64.lt n 100)
    (set acc (i64.add acc (i64.eq (i64.or n 1) 0)))
    (set acc (i64.add acc (i64.eq (i64.or n 0) 0)))
    (set n (i64.add n 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s30_orcmp", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // первое слагаемое — всегда 0, второе — 1 ровно при n = 0
    assert_eq!(out, "1\n");
}

/// `(set n (i64.add (i64.mul n 3) 1))` — нечётная ветка Коллатца считается
/// прямо в регистр `n`: ветка else не содержит ни одного `mov`.
#[test]
fn collatz_odd_branch_has_no_copies() {
    let src = r#"
(fn steps ((n0 i64)) i64
  (let (n i64) n0)
  (let (c i64) 0)
  (while (i64.gt n 1)
    (if (i64.eq (i64.and n 1) 0)
        (set n (i64.shr n 1))
        (else (set n (i64.add (i64.mul n 3) 1))))
    (set c (i64.add c 1)))
  (ret c))
(fn _start () void
  (let (total i64) 0)
  (let (n i64) 1)
  (while (i64.lt n 1001)
    (set total (i64.add total (call steps n)))
    (set n (i64.add n 1)))
  (print.i64 total)
  (sys.exit 0))
"#;
    let d = compile("s30_collatz", src, &[]);
    let ins = ins_lines(&d);
    // Этап 33: ромб `(set n ...) / (else (set n ...))` с чистыми целыми
    // ветвями считается без переходов через `cmov`. Нечётная ветвь
    // по-прежнему `3n+1` одной `lea` (см. Этап 30), без лишних копий.
    let pos = ins
        .iter()
        .position(|l| {
            l.contains("cmovnz")
                || l.contains("cmovz ")
                || l.contains("cmovc ")
                || l.contains("cmovnc ")
        })
        .unwrap();
    let lea = ins
        .iter()
        .position(|l| l.contains("lea") && l.contains("+1]"))
        .unwrap();
    assert!(
        lea < pos,
        "3n+1 не lea перед cmovnz:\n{}",
        ins[lea..pos + 1].join("\n")
    );
    assert!(
        ins[lea..pos]
            .iter()
            .all(|l| !l.trim_start().starts_with('j')),
        "переходы в ромбе:\n{}",
        ins[lea..pos].join("\n")
    );
    assert!(
        !ins.iter().any(|l| l.starts_with("lbl_else")),
        "ромб не должен давать меток ветвлений"
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // независимый эталон
    let mut want: i64 = 0;
    for n0 in 1..=1000i64 {
        let mut n = n0;
        while n > 1 {
            want += 1;
            n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 };
        }
    }
    assert_eq!(out, format!("{want}\n"));
}

/// Отложенный инкремент (Этап 30): в сумме квадратов `add i, 1` стоит ДО
/// прибавки к аккумулятору (сразу после последнего чтения `i`), а не в конце
/// тела. Программа считает верную сумму.
#[test]
fn deferred_increment_before_accumulator() {
    let src = r#"
(fn _start () void
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 100)
    (set acc (i64.add acc (i64.mul i i)))
    (set i (i64.add i 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s30_deferred", src, &[]);
    let ins = ins_lines(&d);
    let inc_idx = ins
        .iter()
        .position(|l| l.trim_start().starts_with("add ") && l.ends_with(", 1"))
        .expect("нет инкремента add, 1");
    let acc_idx = ins
        .iter()
        .rposition(|l| {
            let t = l.trim_start();
            t.starts_with("add ") && !t.ends_with(", 1")
        })
        .expect("нет сложения с аккумулятором");
    assert!(
        inc_idx < acc_idx,
        "инкремент не перенесён (inc={inc_idx}, acc={acc_idx}):\n{}",
        ins.join("\n")
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // 0^2 + ... + 99^2
    assert_eq!(out, "328350\n");
}

/// Убывающий счётчик: `(set i (i64.sub i 1))` тоже переносится.
#[test]
fn deferred_decrement_loop() {
    let src = r#"
(fn _start () void
  (let (acc i64) 0)
  (let (i i64) 100)
  (while (i64.gt i 0)
    (set acc (i64.add acc i))
    (set i (i64.sub i 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s30_dec", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "5050\n");
}

/// Счётчик читается в теле ещё раз после основной цепочки — инкремент
/// встаёт после ПОСЛЕДНЕГО чтения, результат тот же.
#[test]
fn deferred_increment_counter_read_twice() {
    let src = r#"
(fn _start () void
  (let (s i64) 0)
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 100)
    (set acc (i64.add acc (i64.mul i i)))
    (set s (i64.add s i))
    (set i (i64.add i 1)))
  (print.i64 acc)
  (print.i64 s)
  (sys.exit 0))
"#;
    let d = compile("s30_read2", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "328350\n4950\n");
}

/// Вложенный `if` запрещает перенос (консервативный отказ), но программа
/// обязана считать верно.
#[test]
fn deferred_increment_blocked_by_nested_if() {
    let src = r#"
(fn _start () void
  (let (s i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 100)
    (if (i64.eq (i64.and i 1) 0)
        (set s (i64.add s i))
        (else (set s (i64.add s 1))))
    (set i (i64.add i 1)))
  (print.i64 s)
  (sys.exit 0))
"#;
    let d = compile("s30_nested_if", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // сумма чётных 0..98 (2450) + 50 нечётных * 1
    assert_eq!(out, "2500\n");
}

/// Вложенный `while` тоже блокирует перенос внешнего счётчика.
#[test]
fn deferred_increment_blocked_by_nested_while() {
    let src = r#"
(fn _start () void
  (let (s i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 10)
    (let (j i64) 0)
    (while (i64.lt j i)
      (set s (i64.add s 1))
      (set j (i64.add j 1)))
    (set i (i64.add i 1)))
  (print.i64 s)
  (sys.exit 0))
"#;
    let d = compile("s30_nested_while", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // 0+1+...+9
    assert_eq!(out, "45\n");
}

/// Счётчик — смещение в store (чистая операция): перенос работает, буфер под
/// `--bounds-check` не ловит ложный PANIC.
#[test]
fn deferred_increment_with_store_and_bounds_check() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 1024 64))
  (let (i i64) 0)
  (while (i64.lt i 16)
    (store.i64 buf (i64.mul i 8) (i64.mul i i))
    (set i (i64.add i 1)))
  (let (sum i64) 0)
  (let (k i64) 0)
  (while (i64.lt k 16)
    (set sum (i64.add sum (load.i64 buf (i64.mul k 8))))
    (set k (i64.add k 1)))
  (print.i64 sum)
  (sys.exit 0))
"#;
    for (name, extra) in [
        ("s30_store", Vec::new()),
        ("s30_store_bc", vec!["--bounds-check"]),
    ] {
        let d = compile(name, src, &extra);
        let (code, out, err) = run(&d);
        assert_eq!(code, 0, "stderr: {err}");
        assert!(!err.contains("PANIC"), "ложный PANIC ({name}): {err}");
        // 0+1+4+9+...+225
        assert_eq!(out, "1240\n", "неверная сумма ({name})");
    }
}

/// Умножение на малые константы: shl/lea вместо imul; значения сверяются на
/// диапазоне, включая отрицательные (дополнительный код знако-нейтрален).
#[test]
fn mul_by_small_constants_uses_shift_and_lea() {
    let src = r#"
(fn _start () void
  (let (i i64) -7)
  (let (acc i64) 0)
  (while (i64.lt i 8)
    (set acc (i64.add acc (i64.mul i 2)))
    (set acc (i64.add acc (i64.mul i 3)))
    (set acc (i64.add acc (i64.mul i 4)))
    (set acc (i64.add acc (i64.mul i 5)))
    (set acc (i64.add acc (i64.mul i 8)))
    (set acc (i64.add acc (i64.mul i 9)))
    (set acc (i64.add acc (i64.mul i 7)))
    (set i (i64.add i 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s30_mulconst", src, &[]);
    let ins = ins_lines(&d);
    // lea для 3/5/9, shl для 2/4/8, imul остаётся только для 7
    for pat in ["*2]", "*4]", "*8]"] {
        assert!(
            ins.iter().any(|l| l.contains("lea ") && l.contains(pat)),
            "нет lea с масштабом {pat}:\n{}",
            ins.join("\n")
        );
    }
    let shls = ins
        .iter()
        .filter(|l| l.trim_start().starts_with("shl "))
        .count();
    assert_eq!(shls, 3, "shl для 2/4/8: {}", ins.join("\n"));
    let imuls = ins
        .iter()
        .filter(|l| l.trim_start().starts_with("imul "))
        .count();
    assert_eq!(imuls, 1, "imul только для 7: {}", ins.join("\n"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // независимый эталон: sum_{i=-7}^{7} i*(2+3+4+5+8+9+7) = 0 * 38 = 0
    assert_eq!(out, "0\n");
}

/// `3n+1` нечётного плеча Коллатца — одна lea вместо imul+add.
#[test]
fn collatz_three_n_plus_one_is_single_lea() {
    let src = r#"
(fn steps ((n0 i64)) i64
  (let (n i64) n0)
  (let (c i64) 0)
  (while (i64.gt n 1)
    (if (i64.eq (i64.and n 1) 0)
        (set n (i64.shr n 1))
        (else (set n (i64.add (i64.mul n 3) 1))))
    (set c (i64.add c 1)))
  (ret c))
(fn _start () void
  (let (total i64) 0)
  (let (n i64) 1)
  (while (i64.lt n 1001)
    (set total (i64.add total (call steps n)))
    (set n (i64.add n 1)))
  (print.i64 total)
  (sys.exit 0))
"#;
    let d = compile("s30_3n1", src, &[]);
    let ins = ins_lines(&d);
    assert!(
        ins.iter()
            .any(|l| l.contains("lea ") && l.contains("*2+1]")),
        "3n+1 не свёрнуто в lea:\n{}",
        ins.join("\n")
    );
    assert!(
        !ins.iter().any(|l| l.trim_start().starts_with("imul ")),
        "imul остался в Коллатце:\n{}",
        ins.join("\n")
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let mut want: i64 = 0;
    for n0 in 1..=1000i64 {
        let mut n = n0;
        while n > 1 {
            want += 1;
            n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 };
        }
    }
    assert_eq!(out, format!("{want}\n"));
}

/// Деление/остаток на степень двойки сворачивается ТОЛЬКО для доказуемо
/// неотрицательных делимых (константы ≥ 0, `and` с неотрицательной маской).
/// Переменные без анализа знака и отрицательные константы обязаны остаться
/// на `idiv`: C-семантика деления округляет к нулю, `shr` дал бы другое.
#[test]
fn div_rem_pow2_only_when_non_negative() {
    let src = r#"
(fn _start () void
  ;; константы >= 0: shr/and
  (print.i64 (i64.div 1000 8))
  (print.i64 (i64.rem 1000 8))
  ;; маска: результат i64.and с 255 доказуемо неотрицателен
  (print.i64 (i64.div (i64.and 1000 255) 4))
  (print.i64 (i64.rem (i64.and 1000 255) 4))
  ;; переменная без известного знака: idiv
  (let (i i64) 100)
  (print.i64 (i64.div i 8))
  (print.i64 (i64.rem i 8))
  ;; отрицательные константы: знаковое округление к нулю — shr нельзя
  (print.i64 (i64.div -9 2))
  (print.i64 (i64.rem -9 4))
  (print.i64 (i64.div (i64.sub -9223372036854775807 1) 8))
  (sys.exit 0))
"#;
    // Проверяем именно кодоген-свёртку деления/остатка на степень двойки:
    // константные `i64.div`/`i64.rem` теперь сворачивает IR-проход
    // `constant_folding`, поэтому для этого теста он отключён.
    let d = compile("s30_div2k", src, &["--opt-disable", "constant_folding"]);
    let ins = ins_lines(&d);
    // три свёртки (2 константы + 2 маски), дальше idiv
    let idivs = ins.iter().filter(|l| l.contains("idiv")).count();
    assert_eq!(
        idivs,
        5,
        "idiv только для переменной и отрицательных: {}",
        ins.join("\n")
    );
    let shrs = ins
        .iter()
        .filter(|l| l.trim_start().starts_with("shr "))
        .count();
    assert_eq!(shrs, 2, "shr для константы и маски: {}", ins.join("\n"));
    for m in [", 7", ", 3", ", 255"] {
        assert!(
            ins.iter()
                .any(|l| l.trim_start().starts_with("and ") && l.contains(m)),
            "and с маской {m} не найдено:\n{}",
            ins.join("\n")
        );
    }
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    // 1000/8=125, 1000%8=0; (1000&255)=232: 232/4=58, 232%4=0;
    // 100/8=12, 100%8=4; -9/2=-4 (к нулю), -9%4=-1, i64::MIN/8=-1152921504606846976
    assert_eq!(out, "125\n0\n58\n0\n12\n4\n-4\n-1\n-1152921504606846976\n");
}

/// Складка работает и под `--bounds-check` (буферы строк печати и т.п.).
#[test]
fn mask_fold_under_bounds_check() {
    let src = r#"
(fn _start () void
  (let (n i64) 0)
  (let (acc i64) 0)
  (while (i64.lt n 50)
    (if (i64.eq (i64.and n 1) 0)
        (set acc (i64.add acc 2))
        (else (set acc (i64.add acc 3))))
    (set n (i64.add n 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s30_bc", src, &["--bounds-check"]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(!err.contains("PANIC"), "ложный PANIC: {err}");
    // 25 чётных * 2 + 25 нечётных * 3
    assert_eq!(out, "125\n");
}
