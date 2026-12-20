//! Этап 39, уровень L1: тесты эталонной модели семантики (`sandyc::interp`).
//!
//! Три направления проверки:
//! 1. модель совпадает с независимым Rust-эталоном (обёртывающая арифметика,
//!    деление с усечением, сдвиги, IEEE-754, конверсии);
//! 2. модель совпадает с НАТИВНЫМ исполнением сгенерированных программ на
//!    SandyLang (differential L1: `print.hex64`, биты float через память);
//! 3. trap-исходы модели (`i64.div/rem` на 0 и `MIN / -1`) соответствуют
//!    завершению нативного процесса сигналом `SIGFPE` (8).

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::interp::{ModelError, Trap, Value, eval};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

/// Детерминированный ГПСЧ (xorshift64*), без внешних зависимостей.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[(self.next() as usize) % items.len()]
    }
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("model_l1_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str) -> PathBuf {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let exe = dir.join("prog");
    let out = Command::new(BIN)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}\n--- исходник ---\n{src}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}

fn run(exe: &Path) -> Output {
    Command::new(exe).output().expect("ELF не запустился")
}

/// Литерал i64; `i64::MIN` не парсится лексером (§6.12), собираем арифметикой.
fn int_lit(v: i64) -> String {
    if v == i64::MIN {
        "(i64.sub (i64.sub 0 9223372036854775807) 1)".to_string()
    } else {
        v.to_string()
    }
}

/// Литерал f64; NaN/inf записываются выражениями (литералов таких нет).
fn f64_expr(x: f64) -> String {
    if x.is_nan() {
        "(f64.div 0.0 0.0)".to_string()
    } else if x == f64::INFINITY {
        "(f64.div 1.0 0.0)".to_string()
    } else if x == f64::NEG_INFINITY {
        "(f64.div -1.0 0.0)".to_string()
    } else {
        format!("{x:?}")
    }
}

fn f32_expr(x: f32) -> String {
    if x.is_nan() {
        "(f64.to_f32 (f64.div 0.0 0.0))".to_string()
    } else if x == f32::INFINITY {
        "(f64.to_f32 (f64.div 1.0 0.0))".to_string()
    } else if x == f32::NEG_INFINITY {
        "(f64.to_f32 (f64.div -1.0 0.0))".to_string()
    } else {
        format!("(f64.to_f32 {})", f64_expr(x as f64))
    }
}

fn i64_args(a: i64, b: i64) -> [Value; 2] {
    [Value::I64(a), Value::I64(b)]
}

fn f64_args(a: f64, b: f64) -> [Value; 2] {
    [Value::F64(a), Value::F64(b)]
}

fn f32_args(a: f32, b: f32) -> [Value; 2] {
    [Value::F32(a), Value::F32(b)]
}

// ---------------------------------------------------------------------------
// 1. Модель против независимого Rust-эталона
// ---------------------------------------------------------------------------

#[test]
fn model_i64_ops_match_rust_reference() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let edges = [
        0i64,
        1,
        -1,
        2,
        -2,
        7,
        -7,
        1024,
        i64::MAX,
        i64::MIN,
        i64::MIN + 1,
        1 << 40,
        -(1 << 40),
        i64::from(i32::MIN),
        i64::from(i32::MAX),
    ];

    let mut pairs: Vec<(i64, i64)> = Vec::new();
    for &a in &edges {
        for &b in &edges {
            pairs.push((a, b));
        }
    }
    for _ in 0..200 {
        let a = (rng.next() as i64) >> (rng.next() % 60);
        let b = (rng.next() as i64) >> (rng.next() % 60);
        pairs.push((a, b));
    }

    for (a, b) in pairs {
        let args = i64_args(a, b);
        assert_eq!(
            eval("i64.add", &args).unwrap(),
            Value::I64(a.wrapping_add(b))
        );
        assert_eq!(
            eval("i64.sub", &args).unwrap(),
            Value::I64(a.wrapping_sub(b))
        );
        assert_eq!(
            eval("i64.mul", &args).unwrap(),
            Value::I64(a.wrapping_mul(b))
        );
        assert_eq!(eval("i64.and", &args).unwrap(), Value::I64(a & b));
        assert_eq!(eval("i64.or", &args).unwrap(), Value::I64(a | b));
        assert_eq!(eval("i64.xor", &args).unwrap(), Value::I64(a ^ b));
        assert_eq!(eval("i64.eq", &args).unwrap(), Value::I64((a == b) as i64));
        assert_eq!(eval("i64.ne", &args).unwrap(), Value::I64((a != b) as i64));
        assert_eq!(eval("i64.lt", &args).unwrap(), Value::I64((a < b) as i64));
        assert_eq!(eval("i64.le", &args).unwrap(), Value::I64((a <= b) as i64));
        assert_eq!(eval("i64.gt", &args).unwrap(), Value::I64((a > b) as i64));
        assert_eq!(eval("i64.ge", &args).unwrap(), Value::I64((a >= b) as i64));

        // Сдвиги: счётчик маскируется шестью битами, как `cl` на x86.
        let k = ((b as u64) & 63) as u32;
        assert_eq!(
            eval("i64.shl", &args).unwrap(),
            Value::I64(((a as u64) << k) as i64)
        );
        assert_eq!(
            eval("i64.shr", &args).unwrap(),
            Value::I64(((a as u64) >> k) as i64)
        );
        assert_eq!(eval("i64.sar", &args).unwrap(), Value::I64(a >> k));

        // Деление/остаток: усечение к нулю; знак остатка — как у делимого.
        if b == 0 {
            assert_eq!(
                eval("i64.div", &args),
                Err(ModelError::Trap(Trap::DivByZero))
            );
            assert_eq!(
                eval("i64.rem", &args),
                Err(ModelError::Trap(Trap::DivByZero))
            );
        } else if a == i64::MIN && b == -1 {
            assert_eq!(
                eval("i64.div", &args),
                Err(ModelError::Trap(Trap::DivOverflow))
            );
            assert_eq!(
                eval("i64.rem", &args),
                Err(ModelError::Trap(Trap::DivOverflow))
            );
        } else {
            assert_eq!(eval("i64.div", &args).unwrap(), Value::I64(a / b));
            assert_eq!(eval("i64.rem", &args).unwrap(), Value::I64(a % b));
        }
    }

    // ctz: индекс младшего единичного бита; ноль — не определён (bsf).
    for v in [1i64, 2, 3, 4, 1024, -1, i64::MAX, i64::MIN, 1 << 62] {
        assert_eq!(
            eval("i64.ctz", &[Value::I64(v)]).unwrap(),
            Value::I64(v.trailing_zeros() as i64)
        );
    }
    assert!(matches!(
        eval("i64.ctz", &[Value::I64(0)]),
        Err(ModelError::Undefined(_))
    ));
}

#[test]
fn model_rejects_wrong_types_arity_and_unknown_ops() {
    assert!(matches!(
        eval("i64.add", &[Value::I64(1), Value::F64(1.0)]),
        Err(ModelError::TypeError(_))
    ));
    assert!(matches!(
        eval("i64.add", &[Value::I64(1)]),
        Err(ModelError::TypeError(_))
    ));
    assert!(matches!(
        eval("f64.add", &[Value::F32(1.0), Value::F32(2.0)]),
        Err(ModelError::TypeError(_))
    ));
    assert!(matches!(
        eval("f64.to_i64", &[Value::F32(1.0)]),
        Err(ModelError::TypeError(_))
    ));
    assert!(matches!(
        eval("avx.add_ps", &[]),
        Err(ModelError::Unsupported(_))
    ));
    assert!(matches!(
        eval("sys.exit", &[Value::I64(0)]),
        Err(ModelError::Unsupported(_))
    ));
}

#[test]
fn model_float_and_conversions_match_rust_reference() {
    let f64_pool = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        -0.5,
        1.5,
        2.5,
        -3.25,
        1e15,
        1e-15,
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::from_bits(1), // минимальный денормал
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        9223372036854775808.0,  // 2^63: граница vcvttsd2si
        -9223372036854775808.0, // -2^63: точное значение
        9223372036854774784.0,  // наибольшее f64 < 2^63
        9007199254740993.0,     // 2^53 + 1 (округление чётного)
        3.141592653589793,
    ];
    let f32_pool = [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        0.5,
        1.5,
        16777216.0, // 2^24
        16777217.0, // 2^24 + 1 → округляется
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];

    // Арифметика и сравнения f64: Rust-операции — та же IEEE-754.
    for &a in &f64_pool {
        for &b in &f64_pool {
            for op in ["f64.add", "f64.sub", "f64.mul", "f64.div"] {
                let want = match op {
                    "f64.add" => a + b,
                    "f64.sub" => a - b,
                    "f64.mul" => a * b,
                    _ => a / b,
                };
                let got = eval(op, &f64_args(a, b)).unwrap();
                let Value::F64(v) = got else {
                    panic!("{op} дал не f64")
                };
                if want.is_nan() {
                    assert!(v.is_nan(), "{op}({a:?}, {b:?})");
                } else {
                    assert_eq!(v.to_bits(), want.to_bits(), "{op}({a:?}, {b:?})");
                }
            }
            for (op, want) in [
                ("f64.eq", a == b),
                ("f64.ne", a != b),
                ("f64.lt", a < b),
                ("f64.le", a <= b),
                ("f64.gt", a > b),
                ("f64.ge", a >= b),
            ] {
                assert_eq!(
                    eval(op, &f64_args(a, b)).unwrap(),
                    Value::I64(want as i64),
                    "{op}({a:?}, {b:?})"
                );
            }
        }
    }

    // То же для f32 (округление после каждой операции).
    for &a in &f32_pool {
        for &b in &f32_pool {
            for op in ["f32.add", "f32.sub", "f32.mul", "f32.div"] {
                let want = match op {
                    "f32.add" => a + b,
                    "f32.sub" => a - b,
                    "f32.mul" => a * b,
                    _ => a / b,
                };
                let Value::F32(v) = eval(op, &f32_args(a, b)).unwrap() else {
                    panic!("{op} дал не f32")
                };
                if want.is_nan() {
                    assert!(v.is_nan(), "{op}({a:?}, {b:?})");
                } else {
                    assert_eq!(v.to_bits(), want.to_bits(), "{op}({a:?}, {b:?})");
                }
            }
            for (op, want) in [
                ("f32.eq", a == b),
                ("f32.ne", a != b),
                ("f32.lt", a < b),
                ("f32.le", a <= b),
                ("f32.gt", a > b),
                ("f32.ge", a >= b),
            ] {
                assert_eq!(
                    eval(op, &f32_args(a, b)).unwrap(),
                    Value::I64(want as i64),
                    "{op}({a:?}, {b:?})"
                );
            }
        }
    }

    // Конверсии int → float (vcvtsi2sd/ss, округление к ближайшему чётному).
    for v in [
        0i64,
        1,
        -1,
        7,
        -7,
        16777217,
        -16777217,
        1 << 53,
        -(1 << 53),
        9007199254740993,
        i64::MAX,
        i64::MIN,
    ] {
        assert_eq!(
            eval("i64.to_f64", &[Value::I64(v)]).unwrap(),
            Value::F64(v as f64)
        );
        assert_eq!(
            eval("i64.to_f32", &[Value::I64(v)]).unwrap(),
            Value::F32(v as f32)
        );
    }

    // f64 ↔ f32: округление к ближайшему чётному; NaN остаётся NaN.
    for &x in &f64_pool {
        let Value::F32(y) = eval("f64.to_f32", &[Value::F64(x)]).unwrap() else {
            panic!("f64.to_f32 дал не f32")
        };
        let want = x as f32;
        if want.is_nan() {
            assert!(y.is_nan());
        } else {
            assert_eq!(y.to_bits(), want.to_bits(), "f64.to_f32 {x:?}");
        }
    }
    for &x in &f32_pool {
        let Value::F64(y) = eval("f32.to_f64", &[Value::F32(x)]).unwrap() else {
            panic!("f32.to_f64 дал не f64")
        };
        let want = x as f64;
        if want.is_nan() {
            assert!(y.is_nan());
        } else {
            assert_eq!(y.to_bits(), want.to_bits(), "f32.to_f64 {x:?}");
        }
    }

    // float → i64: усечение к нулю, вне диапазона и NaN — i64::MIN.
    let to_i64_known: &[(f64, i64)] = &[
        (0.0, 0),
        (-0.0, 0),
        (1.9, 1),
        (-1.9, -1),
        (2.5, 2),
        (-2.5, -2),
        (123456789.75, 123456789),
        (-123456789.75, -123456789),
        (9223372036854774784.0, 9223372036854774784), // max f64 < 2^63
        (9223372036854775808.0, i64::MIN),            // 2^63 — вне диапазона
        (-9223372036854775808.0, i64::MIN),           // -2^63 — точно
        (1e30, i64::MIN),
        (-1e30, i64::MIN),
        (f64::MAX, i64::MIN),
        (f64::MIN, i64::MIN),
        (f64::INFINITY, i64::MIN),
        (f64::NEG_INFINITY, i64::MIN),
        (f64::NAN, i64::MIN),
    ];
    for &(x, want) in to_i64_known {
        assert_eq!(
            eval("f64.to_i64", &[Value::F64(x)]).unwrap(),
            Value::I64(want),
            "f64.to_i64 {x:?}"
        );
    }

    let to_i64_f32_known: &[(f32, i64)] = &[
        (0.0, 0),
        (1.9, 1),
        (-1.9, -1),
        (16777216.0, 16777216),
        (9223372036854775808.0f32, i64::MIN), // 2^63 — вне диапазона
        (-9223372036854775808.0f32, i64::MIN),
        (1e30f32, i64::MIN),
        (-1e30f32, i64::MIN),
        (f32::INFINITY, i64::MIN),
        (f32::NEG_INFINITY, i64::MIN),
        (f32::NAN, i64::MIN),
    ];
    for &(x, want) in to_i64_f32_known {
        assert_eq!(
            eval("f32.to_i64", &[Value::F32(x)]).unwrap(),
            Value::I64(want),
            "f32.to_i64 {x:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Differential L1: сгенерированная программа на SandyLang против модели
// ---------------------------------------------------------------------------

/// Что ожидается в строке вывода нативного бинарника.
#[derive(Clone, Copy, Debug)]
enum Expect {
    Bits(i64),
    NanF64,
    NanF32,
}

struct Case {
    stmt: String,
    expect: Expect,
    desc: String,
}

/// Ожидание по значению модели.
fn expect_of(v: Value) -> Expect {
    match v {
        Value::I64(x) => Expect::Bits(x),
        Value::F64(x) if x.is_nan() => Expect::NanF64,
        Value::F64(x) => Expect::Bits(x.to_bits() as i64),
        Value::F32(x) if x.is_nan() => Expect::NanF32,
        Value::F32(x) => Expect::Bits(x.to_bits() as i64),
        _ => panic!("expect_of: значение не скалярного типа L1"),
    }
}

/// Эмитит вывод результата программы: i64 — напрямую, float — битами через
/// память (`store.f64/f32` + `load.i64/u32`).
fn emit_result(cases: &mut Vec<Case>, value: Value, expr: &str, desc: String) {
    let stmt = match value {
        Value::I64(_) => format!("  (print.hex64 {expr})"),
        Value::F64(_) => format!("  (store.f64 b 0 {expr})\n  (print.hex64 (load.i64 b 0))"),
        Value::F32(_) => format!("  (store.f32 b 8 {expr})\n  (print.hex64 (load.u32 b 8))"),
        _ => panic!("emit_result: значение не скалярного типа L1"),
    };
    cases.push(Case {
        stmt,
        expect: expect_of(value),
        desc,
    });
}

#[test]
fn l1_native_matches_model() {
    let mut rng = Rng(0xDEAD_BEEF_1234_5678);
    let mut cases: Vec<Case> = Vec::new();

    // --- i64: пары значений (границы + случайные) ---
    let int_edges = [
        0i64,
        1,
        -1,
        2,
        -2,
        7,
        -7,
        1024,
        i64::MAX,
        i64::MIN,
        1 << 40,
        -(1 << 40),
    ];
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    for &a in &int_edges {
        // диагональ, крайние значения и небольшие пары
        for &b in &[a, -1i64, 7i64, i64::MIN, i64::MAX] {
            if !pairs.contains(&(a, b)) {
                pairs.push((a, b));
            }
        }
    }
    let int_bin_ops = [
        "i64.add", "i64.sub", "i64.mul", "i64.and", "i64.or", "i64.xor", "i64.eq", "i64.ne",
        "i64.lt", "i64.le", "i64.gt", "i64.ge",
    ];
    for &(a, b) in pairs.iter() {
        for op in int_bin_ops {
            let want = eval(op, &i64_args(a, b)).unwrap();
            let expr = format!("({op} {} {})", int_lit(a), int_lit(b));
            emit_result(&mut cases, want, &expr, format!("{op}({a}, {b})"));
        }
    }
    // Деление/остаток на безопасных парах (trap-случаи — в отдельном тесте).
    for _ in 0..40 {
        let a = (rng.next() as i64) >> (rng.next() % 50);
        let mut b = (rng.next() as i64) >> (rng.next() % 50);
        if b == 0 || (a == i64::MIN && b == -1) {
            b = 7;
        }
        for op in ["i64.div", "i64.rem"] {
            let want = eval(op, &i64_args(a, b)).unwrap();
            let expr = format!("({op} {} {})", int_lit(a), int_lit(b));
            emit_result(&mut cases, want, &expr, format!("{op}({a}, {b})"));
        }
    }
    // Сдвиги: счётчики в диапазоне 0..63, за границами и отрицательные.
    let shift_counts = [0i64, 1, 7, 31, 32, 63, 64, 65, 127, -1, -64, 130];
    for &a in &[
        1i64,
        -1,
        0x0F0F_0F0F_0F0F_0F0F,
        i64::MIN,
        i64::MAX,
        -123456789,
    ] {
        for &k in &shift_counts {
            for op in ["i64.shl", "i64.shr", "i64.sar"] {
                let want = eval(op, &i64_args(a, k)).unwrap();
                let expr = format!("({op} {} {})", int_lit(a), int_lit(k));
                emit_result(&mut cases, want, &expr, format!("{op}({a}, {k})"));
            }
        }
    }
    // ctz (ненулевые значения).
    for &a in &[1i64, 2, 3, 4, 1024, -1, i64::MAX, i64::MIN, 1 << 62] {
        let want = eval("i64.ctz", &[Value::I64(a)]).unwrap();
        emit_result(
            &mut cases,
            want,
            &format!("(i64.ctz {})", int_lit(a)),
            format!("i64.ctz({a})"),
        );
    }
    // Конверсии i64 → f64/f32.
    for &a in &[
        0i64,
        1,
        -1,
        7,
        -7,
        16777217,
        -16777217,
        1 << 53,
        -(1 << 53),
        9007199254740993,
        i64::MAX,
        i64::MIN,
    ] {
        for op in ["i64.to_f64", "i64.to_f32"] {
            let want = eval(op, &[Value::I64(a)]).unwrap();
            emit_result(
                &mut cases,
                want,
                &format!("({op} {})", int_lit(a)),
                format!("{op}({a})"),
            );
        }
    }

    // --- float: f64 ---
    let f64_vals = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        -0.5,
        1.5,
        2.5,
        -3.25,
        1e15,
        1e-15,
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        9007199254740993.0,
        3.141592653589793,
    ];
    let mut f64_pairs: Vec<(f64, f64)> = Vec::new();
    for i in 0..f64_vals.len() {
        // диагональ и несколько соседей + случайные пары
        f64_pairs.push((f64_vals[i], f64_vals[i]));
        f64_pairs.push((f64_vals[i], f64_vals[(i + 3) % f64_vals.len()]));
    }
    for _ in 0..30 {
        let a = rng.pick(&f64_vals);
        let b = rng.pick(&f64_vals);
        f64_pairs.push((a, b));
    }
    for &(a, b) in &f64_pairs {
        for op in ["f64.add", "f64.sub", "f64.mul", "f64.div"] {
            let want = eval(op, &f64_args(a, b)).unwrap();
            let expr = format!("({op} {} {})", f64_expr(a), f64_expr(b));
            emit_result(&mut cases, want, &expr, format!("{op}({a:?}, {b:?})"));
        }
        for op in ["f64.eq", "f64.ne", "f64.lt", "f64.le", "f64.gt", "f64.ge"] {
            let want = eval(op, &f64_args(a, b)).unwrap();
            let expr = format!("({op} {} {})", f64_expr(a), f64_expr(b));
            emit_result(&mut cases, want, &expr, format!("{op}({a:?}, {b:?})"));
        }
    }

    // --- float: f32 ---
    let f32_vals = [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        0.5,
        1.5,
        16777216.0,
        16777217.0,
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
        0.1,
        3.1415927,
    ];
    let mut f32_pairs: Vec<(f32, f32)> = Vec::new();
    for i in 0..f32_vals.len() {
        f32_pairs.push((f32_vals[i], f32_vals[i]));
        f32_pairs.push((f32_vals[i], f32_vals[(i + 5) % f32_vals.len()]));
    }
    for _ in 0..24 {
        let a = rng.pick(&f32_vals);
        let b = rng.pick(&f32_vals);
        f32_pairs.push((a, b));
    }
    for &(a, b) in &f32_pairs {
        for op in ["f32.add", "f32.sub", "f32.mul", "f32.div"] {
            let want = eval(op, &f32_args(a, b)).unwrap();
            let expr = format!("({op} {} {})", f32_expr(a), f32_expr(b));
            emit_result(&mut cases, want, &expr, format!("{op}({a:?}, {b:?})"));
        }
        for op in ["f32.eq", "f32.ne", "f32.lt", "f32.le", "f32.gt", "f32.ge"] {
            let want = eval(op, &f32_args(a, b)).unwrap();
            let expr = format!("({op} {} {})", f32_expr(a), f32_expr(b));
            emit_result(&mut cases, want, &expr, format!("{op}({a:?}, {b:?})"));
        }
    }

    // --- конверсии float ---
    for &x in &f64_vals {
        let want = eval("f64.to_f32", &[Value::F64(x)]).unwrap();
        emit_result(
            &mut cases,
            want,
            &format!("(f64.to_f32 {})", f64_expr(x)),
            format!("f64.to_f32({x:?})"),
        );
    }
    for &x in &f32_vals {
        let want = eval("f32.to_f64", &[Value::F32(x)]).unwrap();
        emit_result(
            &mut cases,
            want,
            &format!("(f32.to_f64 {})", f32_expr(x)),
            format!("f32.to_f64({x:?})"),
        );
    }
    for &x in &[
        0.0f64,
        -0.0,
        1.9,
        -1.9,
        2.5,
        -2.5,
        123456789.75,
        -123456789.75,
        9223372036854774784.0,
        9223372036854775808.0,
        -9223372036854775808.0,
        1e30,
        -1e30,
        f64::MAX,
        f64::MIN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ] {
        let want = eval("f64.to_i64", &[Value::F64(x)]).unwrap();
        emit_result(
            &mut cases,
            want,
            &format!("(f64.to_i64 {})", f64_expr(x)),
            format!("f64.to_i64({x:?})"),
        );
    }
    for &x in &[
        0.0f32,
        1.9,
        -1.9,
        16777216.0,
        9223372036854775808.0f32,
        -9223372036854775808.0f32,
        1e30,
        -1e30,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ] {
        let want = eval("f32.to_i64", &[Value::F32(x)]).unwrap();
        emit_result(
            &mut cases,
            want,
            &format!("(f32.to_i64 {})", f32_expr(x)),
            format!("f32.to_i64({x:?})"),
        );
    }

    // --- сборка, компиляция и запуск нативной программы ---
    let mut src = String::from("(fn _start () void\n  (let (b ptr) (alloc_aligned 64 64))\n");
    for c in &cases {
        src.push_str(&c.stmt);
        src.push('\n');
    }
    src.push_str("  (sys.exit 0))\n");

    let exe = compile("native", &src);
    let out = run(&exe);
    assert_eq!(
        out.status.code(),
        Some(0),
        "нативная программа упала: signal={:?}\nstderr: {}",
        out.status.signal(),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        cases.len(),
        "число строк вывода не совпало с числом кейсов"
    );
    for (i, (line, case)) in lines.iter().zip(&cases).enumerate() {
        let hex = line
            .trim()
            .strip_prefix("0x")
            .unwrap_or_else(|| panic!("строка {i}: ожидался 0x..., получено `{line}`"));
        let got = u64::from_str_radix(hex, 16)
            .unwrap_or_else(|_| panic!("строка {i}: не hex `{line}`")) as i64;
        let ok = match case.expect {
            Expect::Bits(want) => got == want,
            Expect::NanF64 => f64::from_bits(got as u64).is_nan(),
            Expect::NanF32 => f32::from_bits(got as u32).is_nan(),
        };
        assert!(
            ok,
            "кейс {i} `{}`: натив 0x{:016x}, модель {:?}",
            case.desc, got as u64, case.expect
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Trap-исходы модели соответствуют SIGFPE нативного кода
// ---------------------------------------------------------------------------

fn assert_trap_program(name: &str, op: &str, a: i64, b: i64, trap: Trap) {
    // Модель для тех же операндов обязана вернуть именно этот trap.
    assert_eq!(eval(op, &i64_args(a, b)), Err(ModelError::Trap(trap)));
    let src = format!(
        "(fn _start () void\n  (let (a i64) {})\n  (let (b i64) {})\n  (let (c i64) ({op} a b))\n  (print.i64 c)\n  (sys.exit 0))\n",
        int_lit(a),
        int_lit(b)
    );
    let exe = compile(name, &src);
    let out = run(&exe);
    assert_eq!(
        out.status.code(),
        None,
        "{name}: ожидалось завершение сигналом, получен код {:?}",
        out.status.code()
    );
    assert_eq!(
        out.status.signal(),
        Some(8),
        "{name}: ожидался SIGFPE (8), получен сигнал {:?}",
        out.status.signal()
    );
}

#[test]
fn l1_traps_match_native_sigfpe() {
    // Модель: те же операнды → те же trap-исходы.
    assert_eq!(
        eval("i64.div", &i64_args(1, 0)),
        Err(ModelError::Trap(Trap::DivByZero))
    );
    assert_eq!(
        eval("i64.rem", &i64_args(1, 0)),
        Err(ModelError::Trap(Trap::DivByZero))
    );
    assert_eq!(
        eval("i64.div", &i64_args(i64::MIN, -1)),
        Err(ModelError::Trap(Trap::DivOverflow))
    );
    assert_eq!(
        eval("i64.rem", &i64_args(i64::MIN, -1)),
        Err(ModelError::Trap(Trap::DivOverflow))
    );

    assert_trap_program("div_zero", "i64.div", 1, 0, Trap::DivByZero);
    assert_trap_program("rem_zero", "i64.rem", 1, 0, Trap::DivByZero);
    assert_trap_program("div_overflow", "i64.div", i64::MIN, -1, Trap::DivOverflow);
    assert_trap_program("rem_overflow", "i64.rem", i64::MIN, -1, Trap::DivOverflow);
}
