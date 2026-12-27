//! Граница «frontend → backend» (этап 56).
//!
//! Frontend (`lexer` → `parser` → `sema`) не знает о целевой архитектуре: он
//! отдаёт типизированную программу, IR (`crate::ir`: `inline`, `loops`, `opt`)
//! — представление, не зависящее от цели, а backend понижает IR в ассемблер
//! цели. Активный backend выбирается в одном месте — [`active`]; сейчас это
//! единственная реализация [`x86_64::X86_64Backend`]. С E58-07 путь
//! `AST → codegen` удалён: `--ir` стал единственным путём по умолчанию.
//!
//! Инвариант (проверяется `tests/e2e_stage56.rs`): вне `src/backend/` и
//! `src/target/` в некомментарном коде нет имён x86-регистров и вызовов
//! ассемблера — frontend и эталонная модель остаются архитектурно-нейтральными.

pub mod x86_64;

use crate::codegen::CodegenError;
use crate::ir;
use crate::target::TargetDescription;

/// Результат кодогенерации backend'а.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Текст на ассемблере в синтаксисе цели (`TargetDescription::asm_syntax`).
    pub asm: String,
}

/// Переносимые опции кодогенерации (не зависят от конкретного backend'а).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmitOptions {
    /// Вставлять проверки границ памяти (`--bounds-check`).
    pub bounds_check: bool,
    /// Путь исходника для диагностических сайтов `--bounds-check`.
    pub source_path: Option<String>,
}

/// Backend: типизированная программа → ассемблер цели (детерминированно).
pub trait Backend {
    /// Идентификатор backend'а (`x86_64`).
    fn name(&self) -> &'static str;

    /// Профиль цели, под который рассчитан backend.
    fn target(&self) -> &'static TargetDescription;

    /// Сгенерировать ассемблер из типизированного IR; ошибки —
    /// структурированные диагностики кодогена.
    ///
    /// Контракт (E62-01): backend принимает IR после явного конвейера
    /// IR-проходов (`ir::pipeline::optimize_module`) и оптимизации не
    /// запускает — только `ir::verify` и понижение в инструкции цели.
    fn emit_ir(
        &self,
        module: &ir::Module,
        opts: &EmitOptions,
    ) -> Result<Artifact, Vec<CodegenError>>;
}

/// Активный backend сборки — единственная точка выбора.
pub fn active() -> &'static dyn Backend {
    &x86_64::X86_64
}
