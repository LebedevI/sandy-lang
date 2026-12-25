//! Заметки об оптимизациях и причины отказа (типы вынесены из удалённого
//! AST-прохода `vectorize.rs` при E58-07).
//!
//! Единственный производитель заметок теперь — IR-анализ
//! [`crate::ir::loops`] (и планировщик [`crate::ir::plan`]); строковые коды
//! причин и категории — часть стабильного контракта JSON (`--dump-spec`,
//! `--opt-report`, отчёт сборки схемы 3) и не менялись.

use crate::ast::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationStatus {
    Applied,
    Rejected,
}

impl OptimizationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            OptimizationStatus::Applied => "applied",
            OptimizationStatus::Rejected => "rejected",
        }
    }
}

/// Смысловая группа причины оптимизации (этап 43, пункт 4). Стабильные
/// строковые коды причин не меняются; категория делает отчёт машинно
/// читаемым без разбора `reason` по префиксам.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationCategory {
    Applied,
    Unsafe,
    Unsupported,
    NotImplemented,
}

impl OptimizationCategory {
    pub const ALL: &'static [OptimizationCategory] = &[
        OptimizationCategory::Applied,
        OptimizationCategory::Unsafe,
        OptimizationCategory::Unsupported,
        OptimizationCategory::NotImplemented,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OptimizationCategory::Applied => "applied",
            OptimizationCategory::Unsafe => "unsafe",
            OptimizationCategory::Unsupported => "unsupported",
            OptimizationCategory::NotImplemented => "not_implemented",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationReason {
    AppliedElementwise,
    AppliedMasked,
    AppliedReduction,
    UnsupportedLoopForm,
    UnsupportedExpression,
    PossibleAlias,
    ConditionalStore,
    ConditionalLoad,
    ExternalAccumulator,
    FloatReassociationDisabled,
    NotImplementedIntegerElementwise,
    NotImplementedFloatToInt,
}

impl OptimizationReason {
    pub const ALL: &'static [OptimizationReason] = &[
        OptimizationReason::AppliedElementwise,
        OptimizationReason::AppliedMasked,
        OptimizationReason::AppliedReduction,
        OptimizationReason::UnsupportedLoopForm,
        OptimizationReason::UnsupportedExpression,
        OptimizationReason::PossibleAlias,
        OptimizationReason::ConditionalStore,
        OptimizationReason::ConditionalLoad,
        OptimizationReason::ExternalAccumulator,
        OptimizationReason::FloatReassociationDisabled,
        OptimizationReason::NotImplementedIntegerElementwise,
        OptimizationReason::NotImplementedFloatToInt,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OptimizationReason::AppliedElementwise => "applied_elementwise",
            OptimizationReason::AppliedMasked => "applied_masked",
            OptimizationReason::AppliedReduction => "applied_reduction",
            OptimizationReason::UnsupportedLoopForm => "unsupported_loop_form",
            OptimizationReason::UnsupportedExpression => "unsupported_expression",
            OptimizationReason::PossibleAlias => "possible_alias",
            OptimizationReason::ConditionalStore => "conditional_store",
            OptimizationReason::ConditionalLoad => "conditional_load",
            OptimizationReason::ExternalAccumulator => "external_accumulator",
            OptimizationReason::FloatReassociationDisabled => "float_reassociation_disabled",
            OptimizationReason::NotImplementedIntegerElementwise => {
                "not_implemented_integer_elementwise"
            }
            OptimizationReason::NotImplementedFloatToInt => "not_implemented_float_to_int",
        }
    }

    pub fn category(self) -> OptimizationCategory {
        match self {
            OptimizationReason::AppliedElementwise
            | OptimizationReason::AppliedMasked
            | OptimizationReason::AppliedReduction => OptimizationCategory::Applied,
            OptimizationReason::PossibleAlias
            | OptimizationReason::ConditionalStore
            | OptimizationReason::ConditionalLoad
            | OptimizationReason::ExternalAccumulator
            | OptimizationReason::FloatReassociationDisabled => OptimizationCategory::Unsafe,
            OptimizationReason::UnsupportedLoopForm | OptimizationReason::UnsupportedExpression => {
                OptimizationCategory::Unsupported
            }
            OptimizationReason::NotImplementedIntegerElementwise
            | OptimizationReason::NotImplementedFloatToInt => OptimizationCategory::NotImplemented,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OptimizationNote {
    pub function: String,
    /// Точная позиция операции/выражения внутри цикла (для применённого
    /// преобразования — первая операция тела; для отказа — виновный узел).
    pub span: Span,
    /// Позиция самого `while` (сохранена для совместимости и контекста).
    pub loop_span: Span,
    pub pass: &'static str,
    pub status: OptimizationStatus,
    pub reason: OptimizationReason,
}

impl OptimizationNote {
    pub fn category(&self) -> OptimizationCategory {
        self.reason.category()
    }
}
