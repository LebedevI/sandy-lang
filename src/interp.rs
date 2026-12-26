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
//! Уровень L2 — исполнение AST: `let`/`set`, `if`/`else`, `while`, функции и
//! вызовы (включая `inline fn` — семантически обычный вызов), `ret`,
//! `print.*`, `str.len`/`str.ptr`, `sys.exit` (`run_program`).
//! Уровень L3 — память: `alloc_aligned` (статический буфер на место вызова),
//! `load.*`/`store.*`, `ptr.add`, строковые литералы (read-only),
//! `sys.argc`/`sys.argv` (`src/memory.rs`).
//! Уровень L4 — SIMD: `vec4i`/`vec4f`/`vec8f`/`vec4d`, `sse.*`/`avx.*`/
//! `aes.*`/`sse4.crc32c` (`src/simd.rs`; `avx.rsqrt_ps` не моделируется).
//! Уровень L5 — детерминированные `atomic.*` в одном потоке.
//! Потоки/futex/время/сеть вне модели — `Unsupported`.

/// Значение эталонной модели.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    I64(i64),
    F32(f32),
    F64(f64),
    /// Адрес в модели памяти (L3); `ptr.add` и загрузки/сохранения работают
    /// с байтовым адресным пространством.
    Ptr(u64),
    /// 128-бит: 4 × i32 (XMM).
    Vec4i([i32; 4]),
    /// 128-бит: 4 × f32 (XMM).
    Vec4f([f32; 4]),
    /// 256-бит: 8 × f32 (YMM, AVX 1.0).
    Vec8f([f32; 8]),
    /// 256-бит: 4 × f64 (YMM, AVX 1.0).
    Vec4d([f64; 4]),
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
            Value::Ptr(_) => "ptr",
            Value::Vec4i(_) => "vec4i",
            Value::Vec4f(_) => "vec4f",
            Value::Vec8f(_) => "vec8f",
            Value::Vec4d(_) => "vec4d",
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
        Value::Ptr(p) => p as i64,
        // Младшие 64 бита little-endian представления вектора.
        Value::Vec4i(v) => {
            let lo = v[0] as u32 as u64 | ((v[1] as u32 as u64) << 32);
            lo as i64
        }
        Value::Vec4f(v) => {
            let lo = v[0].to_bits() as u64 | ((v[1].to_bits() as u64) << 32);
            lo as i64
        }
        Value::Vec8f(v) => {
            let lo = v[0].to_bits() as u64 | ((v[1].to_bits() as u64) << 32);
            lo as i64
        }
        Value::Vec4d(v) => v[0].to_bits() as i64,
    }
}

// ===========================================================================
// Уровень L2: исполнение AST (условия, циклы, функции, печать, sys.exit)
// ===========================================================================

use std::collections::BTreeMap;

use crate::ast::{Expr, FnDef, Program, Stmt};
use crate::memory::{MemError, Memory};
use crate::simd::{self, SimdError};

/// Значение переменной/выражения интерпретатора.
#[derive(Clone, Debug, PartialEq)]
pub enum SlotValue {
    Scalar(Value),
    Void,
}

/// Параметры запуска эталонной модели.
#[derive(Clone, Debug)]
pub struct Options {
    /// Предел шагов (операторов и итераций цикла); при превышении — `StepLimit`.
    pub max_steps: u64,
    /// Аргументы программы (argv[1..]); argv[0] в модели — `"prog"`.
    pub args: Vec<String>,
    /// Предел суммарного вывода в stdout в байтах; 0 — без ограничения
    /// (этап 50, используется верификатором).
    pub max_output_bytes: u64,
}

impl Options {
    pub fn new(max_steps: u64) -> Self {
        Self {
            max_steps,
            args: Vec::new(),
            max_output_bytes: 0,
        }
    }

    /// Задать предел вывода модели (0 — без ограничения).
    pub fn with_max_output_bytes(mut self, bytes: u64) -> Self {
        self.max_output_bytes = bytes;
        self
    }
}

/// Предел шагов модели по умолчанию (используется `slref` и экспортом).
pub const DEFAULT_MAX_STEPS: u64 = 50_000_000;

impl Default for Options {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_STEPS)
    }
}

/// Предел глубины пользовательских вызовов (защита стека интерпретатора).
pub const MAX_CALL_DEPTH: usize = 512;

/// Исход исполнения программы в эталонной модели.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Программа завершилась через `(sys.exit code)`: код возврата процесса
    /// (младшие 8 бит аргумента, как у ядра).
    Exit(i32),
    /// Trap: нативный процесс завершился бы сигналом `SIGFPE` (8).
    Trap(Trap),
    /// Превышен `max_steps`.
    StepLimit,
    /// Превышен предел вывода в stdout (`max_output_bytes`, этап 50).
    OutputLimit,
    /// Операция или конструкция вне эталонной модели L1–L5.
    Unsupported(String),
    /// Исход не определён семантикой (например, `_start` без `sys.exit`).
    Undefined(String),
}

/// Результат запуска программы в эталонной модели.
#[derive(Clone, Debug, PartialEq)]
pub struct RunResult {
    pub outcome: Outcome,
    pub stdout: Vec<u8>,
    /// stderr программы (в L2 язык не имеет записи в stderr — пусто).
    pub stderr: Vec<u8>,
    pub steps: u64,
}

/// Внутренний управляющий поток: `Err::Exit` пробрасывается через любые
/// выражения как немедленное завершение процесса (`exit_group`).
enum Err {
    Trap(Trap),
    StepLimit,
    OutputLimit,
    Unsupported(String),
    Undefined(String),
    Exit(i32),
}

enum Ctrl {
    Next,
    Ret(Option<SlotValue>),
}

struct Interp<'a> {
    fns: BTreeMap<&'a str, &'a FnDef>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    steps: u64,
    max_steps: u64,
    max_output_bytes: u64,
    depth: usize,
    memory: Memory,
    args: Vec<String>,
    /// Тип возврата текущей исполняемой функции (контекст для `vec.*`, E59-02).
    ret_ty: crate::ast::Ty,
}

/// Исполнить программу на эталонной модели (уровни L1–L5): точка входа
/// `_start`, наблюдаемые результаты — stdout, stderr и исход (код выхода,
/// trap, лимит шагов, неподдерживаемая конструкция).
pub fn run_program(prog: &Program, opts: Options) -> RunResult {
    let mut fns = BTreeMap::new();
    for f in &prog.fns {
        fns.insert(f.name.as_str(), f);
    }
    let mut interp = Interp {
        fns,
        stdout: Vec::new(),
        stderr: Vec::new(),
        steps: 0,
        max_steps: opts.max_steps,
        max_output_bytes: opts.max_output_bytes,
        depth: 0,
        memory: Memory::new(),
        args: opts.args,
        ret_ty: crate::ast::Ty::Void,
    };
    let outcome = match prog.fns.iter().find(|f| f.name == "_start") {
        None => Outcome::Undefined("в программе нет функции `_start`".to_string()),
        Some(start) => {
            let mut frame = BTreeMap::new();
            match interp.exec_block(&start.body, &mut frame) {
                Ok(Ctrl::Next) | Ok(Ctrl::Ret(_)) => Outcome::Undefined(
                    "`_start` завершилась без `sys.exit` (нативный код сделал бы `ret` из точки входа)"
                        .to_string(),
                ),
                Err(Err::Exit(code)) => Outcome::Exit(code),
                Err(Err::Trap(t)) => Outcome::Trap(t),
                Err(Err::StepLimit) => Outcome::StepLimit,
                Err(Err::OutputLimit) => Outcome::OutputLimit,
                Err(Err::Unsupported(m)) => Outcome::Unsupported(m),
                Err(Err::Undefined(m)) => Outcome::Undefined(m),
            }
        }
    };
    RunResult {
        outcome,
        stdout: interp.stdout,
        stderr: interp.stderr,
        steps: interp.steps,
    }
}

impl<'a> Interp<'a> {
    fn tick(&mut self) -> Result<(), Err> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return Err(Err::StepLimit);
        }
        Ok(())
    }

    /// Записать байты в stdout с учётом предела `max_output_bytes` (0 — без
    /// ограничения): при превышении вывод не дописывается, возвращается
    /// `OutputLimit`.
    fn emit_stdout(&mut self, bytes: &[u8]) -> Result<(), Err> {
        if self.max_output_bytes != 0
            && self.stdout.len() as u64 + bytes.len() as u64 > self.max_output_bytes
        {
            return Err(Err::OutputLimit);
        }
        self.stdout.extend_from_slice(bytes);
        Ok(())
    }

    fn exec_block(
        &mut self,
        body: &[Stmt],
        frame: &mut BTreeMap<String, SlotValue>,
    ) -> Result<Ctrl, Err> {
        for stmt in body {
            match self.exec_stmt(stmt, frame)? {
                Ctrl::Next => {}
                other => return Ok(other),
            }
        }
        Ok(Ctrl::Next)
    }

    fn exec_stmt(
        &mut self,
        stmt: &Stmt,
        frame: &mut BTreeMap<String, SlotValue>,
    ) -> Result<Ctrl, Err> {
        self.tick()?;
        match stmt {
            Stmt::Let {
                name, ty, value, ..
            } => {
                let v = self.eval_hint(value, frame, Some(*ty))?;
                frame.insert(name.clone(), v);
                Ok(Ctrl::Next)
            }
            Stmt::Set { name, value, .. } => {
                let hint = frame.get(name).and_then(slot_hint_ty);
                let v = self.eval_hint(value, frame, hint)?;
                if let Some(slot) = frame.get_mut(name) {
                    *slot = v;
                } else {
                    return Err(Err::Undefined(format!(
                        "присваивание необъявленной переменной `{name}`"
                    )));
                }
                Ok(Ctrl::Next)
            }
            Stmt::Ret { value, .. } => {
                let hint = (self.ret_ty != crate::ast::Ty::Void).then_some(self.ret_ty);
                let v = match value {
                    Some(e) => Some(self.eval_hint(e, frame, hint)?),
                    None => None,
                };
                Ok(Ctrl::Ret(v))
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                if self.eval_cond(cond, frame)? {
                    self.exec_block(then_body, frame)
                } else if let Some(body) = else_body {
                    self.exec_block(body, frame)
                } else {
                    Ok(Ctrl::Next)
                }
            }
            Stmt::While { cond, body, .. } => loop {
                self.tick()?;
                if !self.eval_cond(cond, frame)? {
                    return Ok(Ctrl::Next);
                }
                match self.exec_block(body, frame)? {
                    Ctrl::Next => {}
                    other => return Ok(other),
                }
            },
            Stmt::Expr(e) => {
                self.eval(e, frame)?;
                Ok(Ctrl::Next)
            }
        }
    }

    fn eval_cond(&mut self, cond: &Expr, frame: &BTreeMap<String, SlotValue>) -> Result<bool, Err> {
        match self.eval_hint(cond, frame, Some(crate::ast::Ty::I64))? {
            SlotValue::Scalar(Value::I64(v)) => Ok(v != 0),
            SlotValue::Scalar(other) => Err(Err::Unsupported(format!(
                "условие должно быть i64, получено {other:?}"
            ))),
            SlotValue::Void => Err(Err::Unsupported("условие должно быть i64".to_string())),
        }
    }

    fn eval(&mut self, e: &Expr, frame: &BTreeMap<String, SlotValue>) -> Result<SlotValue, Err> {
        self.eval_hint(e, frame, None)
    }

    /// Вычисление выражения с ожидаемым типом контекста — нужен только
    /// переносимым `vec.*` (`vec.load`/`vec.splat` берут из него тип вектора).
    fn eval_hint(
        &mut self,
        e: &Expr,
        frame: &BTreeMap<String, SlotValue>,
        hint: Option<crate::ast::Ty>,
    ) -> Result<SlotValue, Err> {
        match e {
            Expr::Int { value, .. } => Ok(SlotValue::Scalar(Value::I64(*value))),
            Expr::Float { value, .. } => Ok(SlotValue::Scalar(Value::F64(*value))),
            Expr::Float32 { value, .. } => Ok(SlotValue::Scalar(Value::F32(*value))),
            Expr::Str { value, .. } => {
                let addr = self.memory.intern_string(value).map_err(mem_err)?;
                Ok(SlotValue::Scalar(Value::Ptr(addr)))
            }
            Expr::Ident { name, .. } => frame
                .get(name)
                .cloned()
                .ok_or_else(|| Err::Undefined(format!("неизвестная переменная `{name}`"))),
            Expr::Call { op, args, .. } => {
                // Ключ места вызова: адрес узла AST стабилен на время
                // исполнения программы (Program живёт в run_program).
                let site = e as *const Expr as usize;
                self.eval_call(op, args, frame, site, hint)
            }
        }
    }

    fn eval_call(
        &mut self,
        op: &str,
        args: &[Expr],
        frame: &BTreeMap<String, SlotValue>,
        site: usize,
        hint: Option<crate::ast::Ty>,
    ) -> Result<SlotValue, Err> {
        match op {
            "call" => return self.call_user(args, frame),
            // ---- переносимый слой vec.* (E59-02) ----
            "vec.add" | "vec.mul" => {
                if args.len() != 2 {
                    return Err(Err::Unsupported(format!(
                        "операция `{op}` ожидает 2 аргумента"
                    )));
                }
                let mut ty = hint.filter(|t| crate::vec::is_vec_ty(*t));
                let mut values = Vec::with_capacity(2);
                for a in args {
                    let v = self.eval_hint(a, frame, ty)?;
                    let SlotValue::Scalar(value) = v else {
                        return Err(Err::Unsupported(format!(
                            "операция `{op}` с void-аргументом"
                        )));
                    };
                    if ty.is_none() {
                        ty = value_vec_ty(&value);
                    }
                    values.push(value);
                }
                let ty = ty.ok_or_else(|| {
                    Err::Unsupported(format!(
                        "операция `{op}`: тип вектора не определён (нет векторных операндов и контекста)"
                    ))
                })?;
                return self.simd_vec_result(op, ty, &values);
            }
            "vec.splat" => {
                let hint_vec = hint.filter(|t| crate::vec::is_vec_ty(*t));
                let elem_hint = hint_vec.and_then(crate::vec::elem_ty);
                let v = self.eval_hint(
                    args.first().ok_or_else(|| {
                        Err::Unsupported("операция `vec.splat` ожидает 1 аргумент".to_string())
                    })?,
                    frame,
                    elem_hint,
                )?;
                let SlotValue::Scalar(value) = v else {
                    return Err(Err::Unsupported(
                        "операция `vec.splat` с void-аргументом".to_string(),
                    ));
                };
                let ty = match (hint_vec, &value) {
                    (Some(ty), _) => ty,
                    (None, Value::I64(_)) => crate::ast::Ty::Vec4i,
                    (None, Value::F64(_)) => crate::ast::Ty::Vec4d,
                    (None, Value::F32(_)) => {
                        return Err(Err::Unsupported(
                            "vec.splat f32: тип вектора неоднозначен (vec4f/vec8f) — нужен контекст типа"
                                .to_string(),
                        ));
                    }
                    (None, other) => {
                        return Err(Err::Unsupported(format!(
                            "vec.splat: недопустимый скаляр {other:?}"
                        )));
                    }
                };
                return self.simd_vec_result(op, ty, &[value]);
            }
            "vec.load" => {
                let Some(ty) = hint.filter(|t| crate::vec::is_vec_ty(*t)) else {
                    return Err(Err::Unsupported(
                        "vec.load: тип вектора не определить без контекста (let/set/ret/аргумент)"
                            .to_string(),
                    ));
                };
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                let width = crate::vec::width_bytes(ty);
                let bytes = self.memory.read(addr, width).map_err(mem_err)?;
                let value = match ty {
                    crate::ast::Ty::Vec4i => Value::Vec4i(bytes_to_i32x4(&bytes)),
                    crate::ast::Ty::Vec4f => Value::Vec4f(bytes_to_f32x4(&bytes)),
                    crate::ast::Ty::Vec8f => Value::Vec8f(bytes_to_f32x8(&bytes)),
                    _ => Value::Vec4d(bytes_to_f64x4(&bytes)),
                };
                return Ok(SlotValue::Scalar(value));
            }
            "vec.store" => {
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                let value = self.eval_raw(op, args, 2, frame)?;
                let bytes: Vec<u8> = match value {
                    Value::Vec4i(v) => i32x4_to_bytes(v).to_vec(),
                    Value::Vec4f(v) => f32x4_to_bytes(v).to_vec(),
                    Value::Vec8f(v) => f32x8_to_bytes(v).to_vec(),
                    Value::Vec4d(v) => f64x4_to_bytes(v).to_vec(),
                    other => {
                        return Err(Err::Unsupported(format!(
                            "vec.store: ожидался вектор, получено {other:?}"
                        )));
                    }
                };
                self.memory.write(addr, &bytes).map_err(mem_err)?;
                return Ok(SlotValue::Void);
            }
            "sys.exit" => {
                let code = self.eval_i64_arg(op, args, 0, frame)?;
                return Err(Err::Exit((code & 0xff) as i32));
            }
            "print.i64" => {
                let v = self.eval_i64_arg(op, args, 0, frame)?;
                self.emit_stdout(&format_i64(v))?;
                return Ok(SlotValue::Void);
            }
            "print.hex64" => {
                let v = self.eval_i64_arg(op, args, 0, frame)?;
                self.emit_stdout(&format_hex64(v))?;
                return Ok(SlotValue::Void);
            }
            "print.f64" => {
                let v = self.eval_f64_arg(op, args, 0, frame)?;
                self.emit_stdout(&format_f64(v))?;
                return Ok(SlotValue::Void);
            }
            "print.str" => {
                // Кодоген требует именно литерал (`print.str "…"`), а не
                // указатель: модель повторяет это ограничение.
                let Some(Expr::Str { value, .. }) = args.first() else {
                    return Err(Err::Unsupported(
                        "print.str требует строковый литерал (как кодоген)".to_string(),
                    ));
                };
                self.emit_stdout(value.as_bytes())?;
                return Ok(SlotValue::Void);
            }
            "str.len" => {
                let Some(Expr::Str { value, .. }) = args.first() else {
                    return Err(Err::Unsupported(
                        "str.len требует строковый литерал (как кодоген)".to_string(),
                    ));
                };
                return Ok(SlotValue::Scalar(Value::I64(value.len() as i64)));
            }
            "str.ptr" => {
                let Some(Expr::Str { value, .. }) = args.first() else {
                    return Err(Err::Unsupported(
                        "str.ptr требует строковый литерал (как кодоген)".to_string(),
                    ));
                };
                let addr = self.memory.intern_string(value).map_err(mem_err)?;
                return Ok(SlotValue::Scalar(Value::Ptr(addr)));
            }
            "sys.argc" => {
                if !args.is_empty() {
                    return Err(Err::Unsupported(
                        "sys.argc не принимает аргументов".to_string(),
                    ));
                }
                return Ok(SlotValue::Scalar(Value::I64(1 + self.args.len() as i64)));
            }
            "sys.argv" => {
                let idx = self.eval_i64_arg(op, args, 0, frame)?;
                let argc = 1 + self.args.len() as i64;
                if idx < 0 || idx >= argc {
                    return Err(Err::Undefined(
                        "sys.argv вне диапазона 0..argc (натив: PANIC 101)".to_string(),
                    ));
                }
                let text = if idx == 0 {
                    "prog".to_string()
                } else {
                    self.args[(idx - 1) as usize].clone()
                };
                let addr = self.memory.intern_string(&text).map_err(mem_err)?;
                return Ok(SlotValue::Scalar(Value::Ptr(addr)));
            }
            "alloc_aligned" => {
                let size = self.eval_i64_arg(op, args, 0, frame)?;
                let align = self.eval_i64_arg(op, args, 1, frame)?;
                if size <= 0 || align <= 0 {
                    return Err(Err::Undefined(
                        "alloc_aligned: размер и выравнивание должны быть > 0".to_string(),
                    ));
                }
                let addr = self
                    .memory
                    .alloc_aligned(site, size as u64, align as u64)
                    .map_err(mem_err)?;
                return Ok(SlotValue::Scalar(Value::Ptr(addr)));
            }
            "ptr.add" => {
                let p = self.eval_ptr_arg(op, args, 0, frame)?;
                let n = self.eval_i64_arg(op, args, 1, frame)?;
                return Ok(SlotValue::Scalar(Value::Ptr(p.wrapping_add(n as u64))));
            }
            // ---- скалярная память (L3) ----
            "load.i64" | "load.u8" | "load.u16" | "load.u32" | "load.ptr" | "load.f32"
            | "load.f64" => {
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                let val = match op {
                    "load.i64" => {
                        let b = self.memory.read(addr, 8).map_err(mem_err)?;
                        Value::I64(i64::from_le_bytes(b.try_into().unwrap()))
                    }
                    "load.u8" => Value::I64(self.memory.read(addr, 1).map_err(mem_err)?[0] as i64),
                    "load.u16" => {
                        let b = self.memory.read(addr, 2).map_err(mem_err)?;
                        Value::I64(u16::from_le_bytes([b[0], b[1]]) as i64)
                    }
                    "load.u32" => {
                        let b = self.memory.read(addr, 4).map_err(mem_err)?;
                        Value::I64(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64)
                    }
                    "load.ptr" => {
                        let b = self.memory.read(addr, 8).map_err(mem_err)?;
                        Value::Ptr(u64::from_le_bytes(b.try_into().unwrap()))
                    }
                    "load.f32" => {
                        let b = self.memory.read(addr, 4).map_err(mem_err)?;
                        Value::F32(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    }
                    _ => {
                        let b = self.memory.read(addr, 8).map_err(mem_err)?;
                        Value::F64(f64::from_le_bytes(b.try_into().unwrap()))
                    }
                };
                return Ok(SlotValue::Scalar(val));
            }
            "store.i64" | "store.u8" | "store.u16" | "store.u32" | "store.ptr" | "store.f32"
            | "store.f64" => {
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                let bytes: Vec<u8> = match op {
                    "store.i64" => self
                        .eval_i64_arg(op, args, 2, frame)?
                        .to_le_bytes()
                        .to_vec(),
                    "store.u8" => vec![self.eval_i64_arg(op, args, 2, frame)? as u8],
                    "store.u16" => (self.eval_i64_arg(op, args, 2, frame)? as u16)
                        .to_le_bytes()
                        .to_vec(),
                    "store.u32" => (self.eval_i64_arg(op, args, 2, frame)? as u32)
                        .to_le_bytes()
                        .to_vec(),
                    "store.ptr" => match self.eval_raw(op, args, 2, frame)? {
                        Value::Ptr(p) => p.to_le_bytes().to_vec(),
                        Value::I64(x) => (x as u64).to_le_bytes().to_vec(),
                        other => {
                            return Err(Err::Unsupported(format!(
                                "store.ptr ожидает ptr, получено {other:?}"
                            )));
                        }
                    },
                    "store.f32" => match self.eval_raw(op, args, 2, frame)? {
                        Value::F32(x) => x.to_le_bytes().to_vec(),
                        other => {
                            return Err(Err::Unsupported(format!(
                                "store.f32 ожидает f32, получено {other:?}"
                            )));
                        }
                    },
                    _ => match self.eval_raw(op, args, 2, frame)? {
                        Value::F64(x) => x.to_le_bytes().to_vec(),
                        other => {
                            return Err(Err::Unsupported(format!(
                                "store.f64 ожидает f64, получено {other:?}"
                            )));
                        }
                    },
                };
                self.memory.write(addr, &bytes).map_err(mem_err)?;
                return Ok(SlotValue::Void);
            }
            // ---- векторная память (L4) ----
            "sse.load_ps" | "sse.load_epi32" | "avx.load_ps" | "avx.load_pd" => {
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                let val = match op {
                    "sse.load_ps" => {
                        let b = self.memory.read(addr, 16).map_err(mem_err)?;
                        Value::Vec4f(bytes_to_f32x4(&b))
                    }
                    "sse.load_epi32" => {
                        let b = self.memory.read(addr, 16).map_err(mem_err)?;
                        Value::Vec4i(bytes_to_i32x4(&b))
                    }
                    "avx.load_ps" => {
                        let b = self.memory.read(addr, 32).map_err(mem_err)?;
                        Value::Vec8f(bytes_to_f32x8(&b))
                    }
                    _ => {
                        let b = self.memory.read(addr, 32).map_err(mem_err)?;
                        Value::Vec4d(bytes_to_f64x4(&b))
                    }
                };
                return Ok(SlotValue::Scalar(val));
            }
            "sse.store_ps" | "sse.store_epi32" | "avx.store_ps" | "avx.store_pd" => {
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                let bytes: Vec<u8> = match (op, self.eval_raw(op, args, 2, frame)?) {
                    ("sse.store_ps", Value::Vec4f(v)) => f32x4_to_bytes(v).to_vec(),
                    ("sse.store_epi32", Value::Vec4i(v)) => i32x4_to_bytes(v).to_vec(),
                    ("avx.store_ps", Value::Vec8f(v)) => f32x8_to_bytes(v).to_vec(),
                    ("avx.store_pd", Value::Vec4d(v)) => f64x4_to_bytes(v).to_vec(),
                    (op, other) => {
                        return Err(Err::Unsupported(format!(
                            "{op}: несовпадение типов аргумента ({other:?})"
                        )));
                    }
                };
                self.memory.write(addr, &bytes).map_err(mem_err)?;
                return Ok(SlotValue::Void);
            }
            // ---- атомики (L5, один поток) ----
            "atomic.load_i64" | "atomic.store_i64" | "atomic.add_i64" => {
                let base = self.eval_ptr_arg(op, args, 0, frame)?;
                let off = self.eval_i64_arg(op, args, 1, frame)?;
                let addr = base.wrapping_add(off as u64);
                if addr & 7 != 0 {
                    return Err(Err::Undefined(
                        "невыровненный atomic.* (натив: PANIC 101)".to_string(),
                    ));
                }
                match op {
                    "atomic.load_i64" => {
                        let b = self.memory.read(addr, 8).map_err(mem_err)?;
                        return Ok(SlotValue::Scalar(Value::I64(i64::from_le_bytes(
                            b.try_into().unwrap(),
                        ))));
                    }
                    "atomic.store_i64" => {
                        let v = self.eval_i64_arg(op, args, 2, frame)?;
                        self.memory.write(addr, &v.to_le_bytes()).map_err(mem_err)?;
                        return Ok(SlotValue::Void);
                    }
                    _ => {
                        let v = self.eval_i64_arg(op, args, 2, frame)?;
                        let b = self.memory.read(addr, 8).map_err(mem_err)?;
                        let old = i64::from_le_bytes(b.try_into().unwrap());
                        let new = old.wrapping_add(v);
                        self.memory
                            .write(addr, &new.to_le_bytes())
                            .map_err(mem_err)?;
                        return Ok(SlotValue::Scalar(Value::I64(old)));
                    }
                }
            }
            _ => {}
        }

        // Остальные операции: SIMD-пространство или скалярный L1.
        let mut values = Vec::with_capacity(args.len());
        for a in args {
            match self.eval(a, frame)? {
                SlotValue::Scalar(v) => values.push(v),
                SlotValue::Void => {
                    return Err(Err::Unsupported(format!(
                        "операция `{op}` с void-аргументом"
                    )));
                }
            }
        }
        let simd_space = op.starts_with("sse.")
            || op.starts_with("avx.")
            || op.starts_with("aes.")
            || op.starts_with("sse4.");
        if simd_space {
            return match simd::eval(op, &values) {
                Ok(v) => Ok(SlotValue::Scalar(v)),
                Err(SimdError::Unsupported(m)) => Err(Err::Unsupported(m)),
                Err(SimdError::TypeError) => Err(Err::Undefined(format!(
                    "несовпадение типов SIMD-операции `{op}`"
                ))),
            };
        }
        match eval(op, &values) {
            Ok(v) => Ok(SlotValue::Scalar(v)),
            Err(ModelError::Trap(t)) => Err(Err::Trap(t)),
            Err(ModelError::Undefined(m)) => Err(Err::Undefined(m.to_string())),
            Err(ModelError::Unsupported(m)) => Err(Err::Unsupported(m)),
            Err(ModelError::TypeError(m)) => Err(Err::Undefined(format!(
                "несовпадение типов во время исполнения: {m}"
            ))),
        }
    }

    /// Значение аргумента как `Value` (обязан быть скаляром/вектором).
    fn eval_raw(
        &mut self,
        op: &str,
        args: &[Expr],
        idx: usize,
        frame: &BTreeMap<String, SlotValue>,
    ) -> Result<Value, Err> {
        let Some(arg) = args.get(idx) else {
            return Err(Err::Undefined(format!(
                "операция `{op}`: нет аргумента {idx}"
            )));
        };
        match self.eval(arg, frame)? {
            SlotValue::Scalar(v) => Ok(v),
            SlotValue::Void => Err(Err::Unsupported(format!("операция `{op}`: void-аргумент"))),
        }
    }

    /// Адрес-аргумент (ptr или неотрицательный i64, как допускает sema).
    fn eval_ptr_arg(
        &mut self,
        op: &str,
        args: &[Expr],
        idx: usize,
        frame: &BTreeMap<String, SlotValue>,
    ) -> Result<u64, Err> {
        match self.eval_raw(op, args, idx, frame)? {
            Value::Ptr(p) => Ok(p),
            Value::I64(x) if x >= 0 => Ok(x as u64),
            other => Err(Err::Unsupported(format!(
                "операция `{op}` ожидает ptr, получено {other:?}"
            ))),
        }
    }

    fn eval_i64_arg(
        &mut self,
        op: &str,
        args: &[Expr],
        idx: usize,
        frame: &BTreeMap<String, SlotValue>,
    ) -> Result<i64, Err> {
        let Some(arg) = args.get(idx) else {
            return Err(Err::Undefined(format!(
                "операция `{op}`: нет аргумента {idx}"
            )));
        };
        match self.eval(arg, frame)? {
            SlotValue::Scalar(Value::I64(v)) => Ok(v),
            other => Err(Err::Unsupported(format!(
                "операция `{op}` ожидает i64, получено {other:?}"
            ))),
        }
    }

    /// Итог переносимой векторной операции через модель `simd`.
    fn simd_vec_result(
        &self,
        op: &str,
        ty: crate::ast::Ty,
        values: &[Value],
    ) -> Result<SlotValue, Err> {
        match crate::simd::eval_vec(op, ty, values) {
            Ok(v) => Ok(SlotValue::Scalar(v)),
            Err(simd::SimdError::Unsupported(m)) => Err(Err::Unsupported(m)),
            Err(simd::SimdError::TypeError) => Err(Err::Undefined(format!(
                "несовпадение типов операции `{op}` ({ty})"
            ))),
        }
    }

    fn eval_f64_arg(
        &mut self,
        op: &str,
        args: &[Expr],
        idx: usize,
        frame: &BTreeMap<String, SlotValue>,
    ) -> Result<f64, Err> {
        let Some(arg) = args.get(idx) else {
            return Err(Err::Undefined(format!(
                "операция `{op}`: нет аргумента {idx}"
            )));
        };
        match self.eval(arg, frame)? {
            SlotValue::Scalar(Value::F64(v)) => Ok(v),
            other => Err(Err::Unsupported(format!(
                "операция `{op}` ожидает f64, получено {other:?}"
            ))),
        }
    }

    fn call_user(
        &mut self,
        args: &[Expr],
        frame: &BTreeMap<String, SlotValue>,
    ) -> Result<SlotValue, Err> {
        let Some(Expr::Ident { name, .. }) = args.first() else {
            return Err(Err::Undefined(
                "`call` требует имя функции первым аргументом".to_string(),
            ));
        };
        let Some(callee) = self.fns.get(name.as_str()).copied() else {
            return Err(Err::Undefined(format!("функция `{name}` не найдена")));
        };
        let mut argv = Vec::with_capacity(args.len().saturating_sub(1));
        for (i, a) in args[1..].iter().enumerate() {
            let hint = callee.params.get(i).map(|p| p.ty);
            argv.push(self.eval_hint(a, frame, hint)?);
        }
        if argv.len() != callee.params.len() {
            return Err(Err::Undefined(format!(
                "функция `{name}` ожидает {} арг., передано {}",
                callee.params.len(),
                argv.len()
            )));
        }
        if self.depth >= MAX_CALL_DEPTH {
            return Err(Err::Undefined(format!(
                "глубина вызовов превысила {MAX_CALL_DEPTH}"
            )));
        }
        let mut new_frame = BTreeMap::new();
        for (p, v) in callee.params.iter().zip(argv) {
            new_frame.insert(p.name.clone(), v);
        }
        self.depth += 1;
        let previous_ret = std::mem::replace(&mut self.ret_ty, callee.ret);
        let res = self.exec_block(&callee.body, &mut new_frame);
        self.ret_ty = previous_ret;
        self.depth -= 1;
        match res? {
            Ctrl::Next => Ok(SlotValue::Void),
            Ctrl::Ret(Some(v)) => Ok(v),
            Ctrl::Ret(None) => Ok(SlotValue::Void),
        }
    }
}

/// Тип вектора значения (для определения `T` в `vec.add`/`vec.mul`).
fn value_vec_ty(v: &Value) -> Option<crate::ast::Ty> {
    Some(match v {
        Value::Vec4i(_) => crate::ast::Ty::Vec4i,
        Value::Vec4f(_) => crate::ast::Ty::Vec4f,
        Value::Vec8f(_) => crate::ast::Ty::Vec8f,
        Value::Vec4d(_) => crate::ast::Ty::Vec4d,
        _ => return None,
    })
}

/// Тип слота по значению (для контекста `set`, E59-02).
fn slot_hint_ty(slot: &SlotValue) -> Option<crate::ast::Ty> {
    match slot {
        SlotValue::Scalar(v) => Some(match v {
            Value::I64(_) => crate::ast::Ty::I64,
            Value::F32(_) => crate::ast::Ty::F32,
            Value::F64(_) => crate::ast::Ty::F64,
            Value::Ptr(_) => crate::ast::Ty::Ptr,
            other => value_vec_ty(other)?,
        }),
        SlotValue::Void => None,
    }
}

/// Печать `i64` в точности как рантайм `__rt_print_i64`: знак, десятичные
/// цифры (для `i64::MIN` — беззнаковое деление после `neg`), `\n`.
pub fn format_i64(v: i64) -> Vec<u8> {
    let neg = v < 0;
    let mut u = if neg {
        v.wrapping_neg() as u64
    } else {
        v as u64
    };
    let mut digits = Vec::with_capacity(20);
    loop {
        digits.push((u % 10) as u8 + b'0');
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        digits.push(b'-');
    }
    digits.reverse();
    digits.push(b'\n');
    digits
}

/// Печать `i64` как `__rt_print_hex64`: `0x` + 16 hex-цифр (нижний регистр) + `\n`.
pub fn format_hex64(v: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(19);
    out.extend_from_slice(b"0x");
    out.extend_from_slice(format!("{:016x}", v as u64).as_bytes());
    out.push(b'\n');
    out
}

/// Печать `f64` в точности как рантайм `__rt_print_f64` (SPEC §6.13):
/// знак по биту 63; целая часть — `cvttsd2si` от модуля; 15 дробных цифр
/// как `cvttsd2si(frac * 1e15)`, выведенные как 15-значное целое; `\n`.
/// Для `|x| >= 2^63` поведение не определено (§6.13), а NaN/inf печатаются
/// так же, как это делает алгоритм рантайма (детерминированные биты).
pub fn format_f64(x: f64) -> Vec<u8> {
    let bits = x.to_bits();
    let neg = (bits >> 63) != 0;
    let abs = f64::from_bits(bits & 0x7fff_ffff_ffff_ffff);
    let int = f64_to_i64(abs); // cvttsd2si
    let frac = abs - (int as f64); // cvtsi2sd + subsd
    let scaled = frac * f64::from_bits(0x430C_6BF5_2634_0000); // 1e15
    let mut frac_num = f64_to_i64(scaled) as u64; // cvttsd2si; div — беззнаковое
    let mut frac_digits = Vec::with_capacity(15);
    for _ in 0..15 {
        frac_digits.push((frac_num % 10) as u8 + b'0');
        frac_num /= 10;
    }
    frac_digits.reverse();

    let mut int_num = int as u64;
    let mut int_digits = Vec::with_capacity(20);
    loop {
        int_digits.push((int_num % 10) as u8 + b'0');
        int_num /= 10;
        if int_num == 0 {
            break;
        }
    }
    int_digits.reverse();

    let mut out = Vec::with_capacity(40);
    if neg {
        out.push(b'-');
    }
    out.extend_from_slice(&int_digits);
    out.push(b'.');
    out.extend_from_slice(&frac_digits);
    out.push(b'\n');
    out
}

fn mem_err(e: MemError) -> Err {
    match e {
        MemError::OutOfBounds => Err::Undefined(
            "доступ к памяти вне выделенного региона (модель L3 определяет только валидные доступы)".to_string(),
        ),
        MemError::ReadOnly => {
            Err::Undefined("запись в строковый литерал (.rodata read-only)".to_string())
        }
        MemError::BadAlloc => {
            Err::Undefined("alloc_aligned: недопустимый размер/выравнивание".to_string())
        }
    }
}

fn bytes_to_f32x4(b: &[u8]) -> [f32; 4] {
    let mut out = [0f32; 4];
    for (i, lane) in out.iter_mut().enumerate() {
        *lane = f32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    }
    out
}

fn f32x4_to_bytes(v: [f32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, lane) in v.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

fn bytes_to_f32x8(b: &[u8]) -> [f32; 8] {
    let mut out = [0f32; 8];
    for (i, lane) in out.iter_mut().enumerate() {
        *lane = f32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    }
    out
}

fn f32x8_to_bytes(v: [f32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, lane) in v.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

fn bytes_to_f64x4(b: &[u8]) -> [f64; 4] {
    let mut out = [0f64; 4];
    for (i, lane) in out.iter_mut().enumerate() {
        let mut x = [0u8; 8];
        x.copy_from_slice(&b[i * 8..i * 8 + 8]);
        *lane = f64::from_le_bytes(x);
    }
    out
}

fn f64x4_to_bytes(v: [f64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, lane) in v.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

fn bytes_to_i32x4(b: &[u8]) -> [i32; 4] {
    let mut out = [0i32; 4];
    for (i, lane) in out.iter_mut().enumerate() {
        *lane = i32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    }
    out
}

fn i32x4_to_bytes(v: [i32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, lane) in v.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod output_limit_tests {
    use super::{Options, Outcome, RunResult, run_program};
    use crate::{lexer, parser, sema};

    const LOOP_SRC: &str = "(fn _start () void\
        (let (i i64) 0)\
        (while (i64.lt i 1000) (print.i64 i) (set i (i64.add i 1)))\
        (sys.exit 0))\n";

    fn run(src: &str, opts: Options) -> RunResult {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        run_program(&prog, opts)
    }

    #[test]
    fn model_output_limit_stops_before_max_steps() {
        let result = run(LOOP_SRC, Options::new(1_000_000).with_max_output_bytes(16));
        assert_eq!(result.outcome, Outcome::OutputLimit);
        assert!(result.steps < 1_000_000, "шагов: {}", result.steps);
        assert!(result.stdout.len() <= 16, "вывод: {}", result.stdout.len());
    }

    #[test]
    fn model_without_output_limit_keeps_previous_behavior() {
        let result = run(LOOP_SRC, Options::new(1_000_000));
        assert_eq!(result.outcome, Outcome::Exit(0));
        assert!(result.stdout.len() > 16);
        assert_eq!(Options::new(10).max_output_bytes, 0);
    }
}
