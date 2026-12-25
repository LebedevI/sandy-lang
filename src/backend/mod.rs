//! Граница «frontend → backend» (этап 56).
//!
//! Frontend (`lexer` → `parser` → `sema` → `inline` → `vectorize`) не знает о
//! целевой архитектуре: он отдаёт типизированную программу, а backend
//! превращает её в ассемблер цели. Активный backend выбирается в одном месте
//! — [`active`]; сейчас это единственная реализация [`x86_64::X86_64Backend`].
//!
//! Инвариант (проверяется `tests/e2e_stage56.rs`): вне `src/backend/` и
//! `src/target/` в некомментарном коде нет имён x86-регистров и вызовов
//! ассемблера — frontend и эталонная модель остаются архитектурно-нейтральными.

pub mod x86_64;

use crate::ast::Program;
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

    /// Сгенерировать ассемблер; ошибки — структурированные диагностики кодогена.
    fn emit(&self, prog: &Program, opts: &EmitOptions) -> Result<Artifact, Vec<CodegenError>>;

    /// Сгенерировать ассемблер из типизированного IR (этап 58, E58-02):
    /// путь `--ir`, семантика и контракт те же, что у [`Backend::emit`].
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
