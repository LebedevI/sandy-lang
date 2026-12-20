//! Эталонная модель семантики SandyLang (этап 39).
//!
//! Независимая от кодогенератора реализация НАБЛЮДАЕМОГО поведения нативного
//! кода на x86-64 Sandy Bridge. Модель описывает не «идеальную» арифметику, а
//! семантику инструкций из `SPEC.md` §6 (и §13): например, `f64.to_i64` вне
//! диапазона и на NaN даёт `i64::MIN`, как `vcvttsd2si`.
//!
//! Уровень L1 — скалярные значения (`i64`, `f32`, `f64`) и операции
//! §6.1–6.3: целочисленная арифметика и сравнения, деление с trap-исходами,
//! сдвиги с маской 6 бит, `i64.ctz`, IEEE-754 для `f32`/`f64`, конверсии.
//! Более высокие уровни (управление, память, SIMD, атомики) добавляются
//! следующими шагами этапа 39; здесь их нет, и `eval` возвращает
//! [`ModelError::Unsupported`].

/// Значение эталонной модели уровня L1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    I64(i64),
    F32(f32),
    F64(f64),
}

/// Trap-исход: нативный процесс завершается сигналом `SIGFPE` (8), кода
/// возврата не наблюдается.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    /// `i64.div`/`i64.rem` с делителем 0 (`idiv` → `#DE` → `SIGFPE`).
    DivByZero,
    /// `i64.div`/`i64.rem` при `i64::MIN / -1`: переполнение `idiv` (`#DE`).
    DivOverflow,
}

/// Ошибка эталонной модели.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelError {
    /// Нативный процесс завершился бы сигналом `SIGFPE`.
    Trap(Trap),
    /// Результат не определён семантикой (например, `i64.ctz 0` — `bsf`).
    Undefined(&'static str),
    /// Операция вне моделируемого уровня (L1) или неизвестна.
    Unsupported(String),
    /// Неверное число аргументов или несовпадение типов.
    TypeError(String),
}

/// Семантика `vcvttsd2si`: усечение к нулю; `NaN` и значения вне
/// `[-2^63, 2^63)` дают `i64::MIN` (`0x8000_0000_0000_0000`).
pub fn f64_to_i64(x: f64) -> i64 {
    if x.is_nan() || x >= 9223372036854775808.0 || x < -9223372036854775808.0 {
        i64::MIN
    } else {
        x as i64
    }
}

/// Семантика `vcvttss2si` (см. [`f64_to_i64`]).
pub fn f32_to_i64(x: f32) -> i64 {
    if x.is_nan() || x >= 9223372036854775808.0_f32 || x < -9223372036854775808.0_f32 {
        i64::MIN
    } else {
        x as i64
    }
}

/// Выполнить операцию L1 над значениями и получить значение или ошибку модели.
///
/// `op` — имя операции в нотации SandyLang (`i64.add`, `f64.to_i64`, ...).
/// Аргументы проверяются на точное совпадение типов (§6: неявных приведений
/// нет).
pub fn eval(op: &str, args: &[Value]) -> Result<Value, ModelError> {
    let wrong_arity = |want: usize| {
        ModelError::TypeError(format!(
            "{op}: ожидалось аргументов {want}, получено {}",
            args.len()
        ))
    };

    match op {
        // --- i64: бинарные арифметические и логические ---
        "i64.add" | "i64.sub" | "i64.mul" | "i64.and" | "i64.or" | "i64.xor" | "i64.div"
        | "i64.rem" | "i64.shl" | "i64.shr" | "i64.sar" | "i64.eq" | "i64.ne" | "i64.lt"
        | "i64.le" | "i64.gt" | "i64.ge" => {
            if args.len() != 2 {
                return Err(wrong_arity(2));
            }
            let (Value::I64(a), Value::I64(b)) = (args[0], args[1]) else {
                return Err(type_error(op, args));
            };
            eval_i64_binary(op, a, b)
        }
        // --- i64: унарные ---
        "i64.ctz" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::I64(a)] = args else {
                return Err(type_error(op, args));
            };
            if *a == 0 {
                // `bsf` при нулевом аргументе не пишет приёмник: результат
                // не определён (SPEC §6.12), генератор такие операнды не даёт.
                return Err(ModelError::Undefined("i64.ctz 0 (bsf не определён)"));
            }
            Ok(Value::I64(a.trailing_zeros() as i64))
        }
        "i64.to_f64" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::I64(a)] = args else {
                return Err(type_error(op, args));
            };
            Ok(Value::F64(*a as f64))
        }
        "i64.to_f32" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::I64(a)] = args else {
                return Err(type_error(op, args));
            };
            Ok(Value::F32(*a as f32))
        }
        // --- f64: бинарные арифметические ---
        "f64.add" | "f64.sub" | "f64.mul" | "f64.div" => {
            if args.len() != 2 {
                return Err(wrong_arity(2));
            }
            let (Value::F64(a), Value::F64(b)) = (args[0], args[1]) else {
                return Err(type_error(op, args));
            };
            Ok(Value::F64(match op {
                "f64.add" => a + b,
                "f64.sub" => a - b,
                "f64.mul" => a * b,
                _ => a / b,
            }))
        }
        // --- f64: сравнения (результат i64 0/1, таблица §6.2) ---
        "f64.eq" | "f64.ne" | "f64.lt" | "f64.le" | "f64.gt" | "f64.ge" => {
            if args.len() != 2 {
                return Err(wrong_arity(2));
            }
            let (Value::F64(a), Value::F64(b)) = (args[0], args[1]) else {
                return Err(type_error(op, args));
            };
            Ok(Value::I64(float_cmp(op, a, b)))
        }
        // --- f64: конверсии ---
        "f64.to_f32" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::F64(a)] = args else {
                return Err(type_error(op, args));
            };
            Ok(Value::F32(*a as f32))
        }
        "f64.to_i64" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::F64(a)] = args else {
                return Err(type_error(op, args));
            };
            Ok(Value::I64(f64_to_i64(*a)))
        }
        // --- f32: бинарные арифметические ---
        "f32.add" | "f32.sub" | "f32.mul" | "f32.div" => {
            if args.len() != 2 {
                return Err(wrong_arity(2));
            }
            let (Value::F32(a), Value::F32(b)) = (args[0], args[1]) else {
                return Err(type_error(op, args));
            };
            Ok(Value::F32(match op {
                "f32.add" => a + b,
                "f32.sub" => a - b,
                "f32.mul" => a * b,
                _ => a / b,
            }))
        }
        // --- f32: сравнения ---
        "f32.eq" | "f32.ne" | "f32.lt" | "f32.le" | "f32.gt" | "f32.ge" => {
            if args.len() != 2 {
                return Err(wrong_arity(2));
            }
            let (Value::F32(a), Value::F32(b)) = (args[0], args[1]) else {
                return Err(type_error(op, args));
            };
            Ok(Value::I64(float_cmp(op, a as f64, b as f64)))
        }
        // --- f32: конверсии ---
        "f32.to_f64" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::F32(a)] = args else {
                return Err(type_error(op, args));
            };
            Ok(Value::F64(*a as f64))
        }
        "f32.to_i64" => {
            if args.len() != 1 {
                return Err(wrong_arity(1));
            }
            let [Value::F32(a)] = args else {
                return Err(type_error(op, args));
            };
            Ok(Value::I64(f32_to_i64(*a)))
        }
        other => Err(ModelError::Unsupported(format!(
            "операция `{other}` вне эталонной модели уровня L1"
        ))),
    }
}

fn type_error(op: &str, args: &[Value]) -> ModelError {
    let got: Vec<String> = args
        .iter()
        .map(|v| match v {
            Value::I64(_) => "i64",
            Value::F32(_) => "f32",
            Value::F64(_) => "f64",
        })
        .map(str::to_string)
        .collect();
    ModelError::TypeError(format!(
        "{op}: несовпадение типов аргументов ({})",
        got.join(", ")
    ))
}

fn eval_i64_binary(op: &str, a: i64, b: i64) -> Result<Value, ModelError> {
    use Value::I64;
    let value = match op {
        "i64.add" => I64(a.wrapping_add(b)),
        "i64.sub" => I64(a.wrapping_sub(b)),
        "i64.mul" => I64(a.wrapping_mul(b)),
        "i64.and" => I64(a & b),
        "i64.or" => I64(a | b),
        "i64.xor" => I64(a ^ b),
        "i64.div" | "i64.rem" => {
            if b == 0 {
                return Err(ModelError::Trap(Trap::DivByZero));
            }
            if a == i64::MIN && b == -1 {
                // `idiv` не помещает +2^63 в i64: #DE/SIGFPE.
                return Err(ModelError::Trap(Trap::DivOverflow));
            }
            if op == "i64.div" {
                I64(a / b)
            } else {
                I64(a % b)
            }
        }
        "i64.shl" => I64(((a as u64) << ((b as u64) & 63)) as i64),
        "i64.shr" => I64(((a as u64) >> ((b as u64) & 63)) as i64),
        "i64.sar" => I64(a >> ((b as u64) & 63)),
        "i64.eq" => I64((a == b) as i64),
        "i64.ne" => I64((a != b) as i64),
        "i64.lt" => I64((a < b) as i64),
        "i64.le" => I64((a <= b) as i64),
        "i64.gt" => I64((a > b) as i64),
        "i64.ge" => I64((a >= b) as i64),
        _ => return Err(ModelError::Unsupported(op.to_string())),
    };
    Ok(value)
}

/// Сравнение float по таблице §6.2: при NaN `eq/lt/le/gt/ge` — 0, `ne` — 1.
fn float_cmp(op: &str, a: f64, b: f64) -> i64 {
    match op {
        "f64.eq" | "f32.eq" => (a == b) as i64,
        "f64.ne" | "f32.ne" => (a != b) as i64,
        "f64.lt" | "f32.lt" => (a < b) as i64,
        "f64.le" | "f32.le" => (a <= b) as i64,
        "f64.gt" | "f32.gt" => (a > b) as i64,
        "f64.ge" | "f32.ge" => (a >= b) as i64,
        _ => unreachable!("float_cmp вызван для не-сравнения: {op}"),
    }
}

/// Побитовое представление значения L1 (для сравнения результатов с
/// нативным исполнением через `store.f64/f32` + `load.i64/u32`).
///
/// Целые — как есть, `f64` — `to_bits()`, `f32` — `to_bits()` в младших
/// 32 битах (как после `load.u32` с обнулением старших).
pub fn bits(value: Value) -> i64 {
    match value {
        Value::I64(v) => v,
        Value::F64(v) => v.to_bits() as i64,
        Value::F32(v) => v.to_bits() as i64,
    }
}
