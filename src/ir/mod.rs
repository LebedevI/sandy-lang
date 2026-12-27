//! Типизированное промежуточное представление (этап 58, E58-01).
//!
//! Единственный путь кодогенерации (E58-07): AST → `ir::build` → `ir::verify`
//! → `ir::inline` → `ir::loops` (автовекторизация циклов на IR: план цикла
//! понижается в целевые операции `avx.*`/`sse.*` в `Rvalue::Builtin`) →
//! `ir::pipeline`/`ir::opt` (единый явный конвейер IR-проходов перед
//! понижением) → backend (`regalloc` → `emit_ra`). Оптимизации не зависят
//! от AST-форм и имён инструкций x86, а backend получает типизированные
//! операции, базовые блоки и CFG.
//!
//! Устройство:
//! * [`types`] — типы значений (`ast::Ty`) и предикаты классов/поддержки целью;
//! * [`inst`] — слоты, константы, операнды, [`InstKind`]/[`Rvalue`];
//! * [`block`] — [`Block`], [`Term`], обходы CFG;
//! * [`builder`] — `AST → IR` (тем же порядком вычислений и trap-поведением);
//! * [`verify`] — проверки типов, арности, определённости, достижимости и
//!   запрещённых целью операций;
//! * [`dump`] — детерминированный текстовый дамп;
//! * [`pipeline`] — единый список IR-проходов (`PASS_ORDER`), отключение
//!   (`--opt-disable`) и опциональная проверка после каждого прохода.
//!
//! Инварианты (этап 58): представление слотов/CFG/типов архитектурно-
//! нейтрально (нет имён регистров и микроархитектуры), но `ir::loops` может
//! создавать в `Rvalue::Builtin` операции цели `avx.*`/`sse.*`, допустимость
//! которых проверяет `ir::verify` по `TargetDescription`; обходы
//! детерминированы (`BTreeMap`/`BTreeSet`), новых типов и неявных приведений
//! не вводится.

pub mod block;
pub mod builder;
pub mod dump;
pub mod inline;
pub mod inst;
pub mod liveness;
pub mod loops;
pub mod opt;
pub mod pipeline;
pub mod plan;
pub mod types;
pub mod verify;

pub use block::{Block, BlockId, Term};
pub use builder::build;
pub use dump::dump;
pub use inst::{Const, ConstValue, Inst, InstKind, Operand, Rvalue, Slot, SlotId, SlotKind};
pub use liveness::{
    BlockLiveness, LiveInterval, Liveness, LivenessOptions, ProgramPoint, Segment,
    analyze as analyze_liveness, dump as dump_liveness,
};
pub use opt::optimize;
pub use pipeline::{PipelineOptions, is_known_pass, optimize_module};
pub use verify::verify;

use crate::ast::{Span, Ty};

/// Программа в IR: функции в порядке исходной программы.
#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    pub fns: Vec<Func>,
}

/// Функция в IR: слоты, базовые блоки и точка входа.
#[derive(Clone, Debug, PartialEq)]
pub struct Func {
    pub name: String,
    /// Слоты параметров в порядке объявления (обычно первые слоты функции).
    pub params: Vec<SlotId>,
    pub ret: Ty,
    /// Все слоты функции: параметры, локальные переменные, времена.
    pub slots: Vec<Slot>,
    pub blocks: Vec<Block>,
    /// Входной блок (обычно `BlockId(0)`).
    pub entry: BlockId,
    pub span: Span,
    /// Признак `(inline fn ...)` из AST (после `inline::run` таких функций
    /// в программе не остаётся; поле сохраняет факт исходника).
    pub inline: bool,
}

/// Ошибка построения или верификации IR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrError {
    /// Стабильный код ошибки (см. список в [`verify`]).
    pub code: &'static str,
    pub message: String,
    pub span: Option<Span>,
}

impl ::std::fmt::Display for IrError {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        match self.span {
            Some(span) => write!(f, "{} ({span}): {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}
