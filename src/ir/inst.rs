//! Инструкции и операнды типизированного IR.
//!
//! IR — трёхадресное представление с явным присваиванием (без SSA): каждая
//! переменная — слот ([`SlotId`]) со своим типом, инструкция либо присваивает
//! слоту результат [`Rvalue`], либо вычисляет побочное/неиспользуемое
//! значение ([`InstKind::Eval`]). Операнды инструкции читаются ДО записи в
//! `dst`, поэтому `dst` может совпадать со слотом аргумента (как
//! `(set v (op v ...))` в языке). Порядок вычисления аргументов — слева
//! направо, как в AST, чтобы trap-поведение не менялось.

use crate::ast::{Span, Ty};

/// Идентификатор слота в функции (индекс в `Func::slots`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotId(pub usize);

/// Происхождение слота.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    /// Параметр функции.
    Param,
    /// Локальная переменная (`let`).
    Local,
    /// Временный слот выражения (имя `$tN`, в исходнике не выразимо).
    Temp,
}

impl SlotKind {
    pub fn name(self) -> &'static str {
        match self {
            SlotKind::Param => "param",
            SlotKind::Local => "local",
            SlotKind::Temp => "temp",
        }
    }
}

/// Слот функции: имя, тип и происхождение.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub id: SlotId,
    pub name: String,
    pub ty: Ty,
    pub kind: SlotKind,
    pub span: Span,
}

/// Значение константы в IR.
#[derive(Clone, Debug, PartialEq)]
pub enum ConstValue {
    /// Целочисленный литерал (тип в [`Const::ty`]: `i64`, `u64` или `ptr`).
    Int(i64),
    /// Вещественный литерал без суффикса (`f64`).
    Float(f64),
    /// Вещественный литерал с суффиксом `f32` (точные биты f32).
    Float32(f32),
    /// Строковый литерал (тип `ptr`, текст хранится для lowering).
    Str(String),
}

/// Типизированная константа операнда.
#[derive(Clone, Debug, PartialEq)]
pub struct Const {
    pub ty: Ty,
    pub value: ConstValue,
}

impl Const {
    /// Целочисленная константа заданного типа (`i64`/`u64`/`ptr`).
    pub fn int(value: i64, ty: Ty) -> Const {
        Const {
            ty,
            value: ConstValue::Int(value),
        }
    }

    /// Вещественная константа `f64`.
    pub fn float(value: f64) -> Const {
        Const {
            ty: Ty::F64,
            value: ConstValue::Float(value),
        }
    }

    /// Вещественная константа `f32` (суффикс `f32`).
    pub fn float32(value: f32) -> Const {
        Const {
            ty: Ty::F32,
            value: ConstValue::Float32(value),
        }
    }

    /// Строковый литерал (`ptr`).
    pub fn str(value: impl Into<String>) -> Const {
        Const {
            ty: Ty::Ptr,
            value: ConstValue::Str(value.into()),
        }
    }

    /// Согласованы ли вид значения и тип константы.
    ///
    /// Литерал `Int` допустим в `u64`/`ptr` только неотрицательным (правило
    /// sema), `Float` — только `f64`, `Str` — только `ptr`.
    pub fn is_well_typed(&self) -> bool {
        match (&self.value, self.ty) {
            (ConstValue::Int(_), Ty::I64) => true,
            (ConstValue::Int(value), Ty::U64 | Ty::Ptr) => *value >= 0,
            (ConstValue::Float(_), Ty::F64) => true,
            (ConstValue::Float32(_), Ty::F32) => true,
            (ConstValue::Str(_), Ty::Ptr) => true,
            _ => false,
        }
    }
}

/// Операнд инструкции: слот или константа.
#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Slot(SlotId),
    Const(Const),
}

/// Вычисляемое значение (правая часть присваивания или `Eval`).
#[derive(Clone, Debug, PartialEq)]
pub enum Rvalue {
    /// Константа.
    Const(Const),
    /// Копия значения слота (`dst = src`).
    Copy(SlotId),
    /// Встроенная операция языка (`op(args)`), сигнатура — `sema::builtin_sig`.
    Builtin { op: String, args: Vec<Operand> },
    /// Вызов пользовательской функции (`call f(args)`).
    Call { callee: String, args: Vec<Operand> },
    /// `thread.spawn fn stack_top arg`: имя воркера — не значение, поэтому
    /// операция выделена в отдельный вариант (тип результата — `i64`).
    Spawn {
        worker: String,
        stack_top: Operand,
        arg: Operand,
    },
    /// Безветвевой выбор `cond != 0 ? then_value : else_value` (E58-03,
    /// аналог `cmov_rombus` кодогена): `cond` — `i64`, ветви — `i64`/`u64`.
    Select {
        cond: Operand,
        then_value: Operand,
        else_value: Operand,
    },
    /// Линейное целочисленное выражение `x * mul + add` (E58-03, аналог
    /// `mul_scale` кодогена): `mul ∈ {3,5,9}`, `add` влезает в 32 бита.
    MulAddConst { x: Operand, mul: i64, add: i64 },
}

/// Вид инструкции.
#[derive(Clone, Debug, PartialEq)]
pub enum InstKind {
    /// `dst = value`.
    Assign { dst: SlotId, value: Rvalue },
    /// Вычисление значения без записи результата (`void`/`!` операции и
    /// вызовы в позиции оператора).
    Eval { value: Rvalue },
}

/// Инструкция с позицией в исходнике.
#[derive(Clone, Debug, PartialEq)]
pub struct Inst {
    pub kind: InstKind,
    /// Позиция операции/выражения, породившего инструкцию.
    pub span: Span,
    /// Позиция охватывающего оператора исходника (`let`/`set`/вызов в позиции
    /// оператора) для корневой инструкции оператора. Заполняется builder'ом и
    /// сохраняется проходами; нужна IR-анализу для точных `span` заметок
    /// оптимизаций (E58-05). На кодоген не влияет.
    pub stmt_span: Option<Span>,
    /// Позиции аргументов `Builtin`/`Call`/`Spawn` в порядке списка аргументов
    /// (для точных `span` отказов анализа циклов); может быть пустым, если
    /// инструкция синтезирована проходом.
    pub arg_spans: Vec<Span>,
}
