//! Машиночитаемый отчёт об оптимизациях (этап 57):
//! `sandyc <файл.sl> --llm --opt-report`, схема 1, `kind: "optimization_report"`.
//!
//! Отчёт строится только из существующих заметок `vectorize`
//! (`OptimizationNote`): новых преобразований не вводится, причины — те же 12
//! стабильных кодов. `estimated_speedup` всегда `null`: компилятор не выдаёт
//! неподтверждённых прогнозов, выигрыш подтверждается только контуром
//! `scripts/opt-loop.sh` (гейты `--verify` + `sldiff` + замер медиан).
//!
//! Команда не создаёт артефактов и не запускает `nasm`/`ld`: лексер → парсер →
//! sema → IR → `ir::inline` → (если включена) `ir::loops::analyze`.

use std::path::Path;

use crate::diagnostic::{
    Diagnostic, DiagnosticCode, Stage, escape_json, render_diagnostics, render_span,
};
use crate::ir;
use crate::lexer;
use crate::limits::read_source_limited;
use crate::optnote::{OptimizationNote, OptimizationReason, OptimizationStatus};
use crate::parser;
use crate::sema;
use crate::spec;
use crate::target;

/// Версия схемы отчёта (этап 57).
pub const OPT_REPORT_SCHEMA_VERSION: u32 = 1;
/// Значение поля `kind` отчёта.
pub const KIND: &str = "optimization_report";
/// Единственная оптимизация, которую сегодня объясняет отчёт.
pub const OPTIMIZATION: &str = "auto_vectorization";

/// Какие проходы были включены (`--no-inline`, `--no-vec`, `--vec-reduce`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Автоинлайнинг малых функций (по умолчанию включён).
    pub auto_inline: bool,
    /// Автовекторизация (по умолчанию включена).
    pub vectorize: bool,
    /// Реассоциация сумм в редукциях (`--vec-reduce`).
    pub vec_reduce: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self::all_enabled()
    }
}

impl Options {
    /// Опции по умолчанию: инлайнинг и векторизация включены.
    pub fn all_enabled() -> Self {
        Self {
            auto_inline: true,
            vectorize: true,
            vec_reduce: false,
        }
    }
}

/// Готовый ответ `--llm --opt-report`: JSON-объект и признак успеха.
pub struct OptReport {
    pub json: String,
    pub ok: bool,
}

/// Стратегия, выбранная компилятором для цикла-кандидата (стабильные строки).
///
/// Применённые преобразования дают конкретную векторную стратегию, любой
/// отклонённый кандидат — `scalar` (цикл остаётся скалярным).
pub fn strategy(note: &OptimizationNote) -> &'static str {
    match (note.status, note.reason) {
        (OptimizationStatus::Applied, OptimizationReason::AppliedElementwise) => "avx_256",
        (OptimizationStatus::Applied, OptimizationReason::AppliedMasked) => "masked",
        (OptimizationStatus::Applied, OptimizationReason::AppliedReduction) => "reduction",
        _ => "scalar",
    }
}

fn analyze(src: &str, opts: Options) -> Result<Vec<OptimizationNote>, Vec<Diagnostic>> {
    let tokens = lexer::tokenize(src)?;
    let mut program = parser::parse(&tokens)?;
    crate::consts::resolve(&mut program)?;
    sema::check(&program)?;
    crate::scope::resolve(&mut program);
    let mut module = ir::build(&program).map_err(|errors| {
        vec![
            Diagnostic::new(
                DiagnosticCode::Codegen,
                Stage::Codegen,
                errors.first().and_then(|e| e.span),
                "IR не построен для анализа векторизации",
            )
            .with_detail("reason", "ir_build_failed"),
        ]
    })?;
    ir::inline::run(
        &mut module,
        ir::inline::Options {
            auto_inline: opts.auto_inline,
        },
    );
    if let Err(errors) = ir::verify(&module, target::active()) {
        let error = &errors[0];
        return Err(vec![
            Diagnostic::new(
                DiagnosticCode::Codegen,
                Stage::Codegen,
                error.span,
                format!("IR не прошёл верификацию: {}", error.message),
            )
            .with_detail("reason", "ir_verify_failed"),
        ]);
    }
    if !opts.vectorize {
        return Ok(Vec::new());
    }
    Ok(ir::loops::analyze(
        &module,
        target::active(),
        ir::loops::Options {
            vec_reduce: opts.vec_reduce,
        },
    ))
}

fn render_note(note: &OptimizationNote) -> String {
    format!(
        "{{\"function\":\"{}\",\"optimization\":\"{}\",\"status\":\"{}\",\"reason\":\"{}\",\"category\":\"{}\",\"strategy\":\"{}\",\"span\":{},\"loop_span\":{},\"target\":\"{}\",\"estimated_speedup\":null}}",
        escape_json(&note.function),
        OPTIMIZATION,
        note.status.as_str(),
        note.reason.as_str(),
        note.category().as_str(),
        strategy(note),
        render_span(Some(note.span)),
        render_span(Some(note.loop_span)),
        escape_json(target::active().microarch)
    )
}

/// Собрать отчёт `--llm --opt-report` для файла `input`.
///
/// Ошибки чтения/лекс/парс/sema не роняют команду: `status: "error"`,
/// диагностики схемы 3, `ok: false` (CLI вернёт код 1).
pub fn build(input: &Path, opts: Options) -> OptReport {
    let file = input.to_string_lossy().into_owned();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut notes: Vec<OptimizationNote> = Vec::new();
    let mut ok = false;

    match read_source_limited(input) {
        Err(diagnostic) => diagnostics.push(diagnostic),
        Ok(src) => match analyze(&src, opts) {
            Ok(found) => {
                notes = found;
                ok = true;
            }
            Err(errors) => diagnostics = errors,
        },
    }

    let applied = notes
        .iter()
        .filter(|note| note.status == OptimizationStatus::Applied)
        .count();
    let rejected = notes.len() - applied;
    let entries: Vec<String> = notes.iter().map(render_note).collect();
    let json = format!(
        "{{\"schema_version\":{},\"kind\":\"{}\",\"status\":\"{}\",\"file\":\"{}\",\"target\":{},\"options\":{{\"inline\":{},\"vectorize\":{},\"vec_reduce\":{}}},\"summary\":{{\"total\":{},\"applied\":{},\"rejected\":{}}},\"optimizations\":[{}],\"diagnostics\":[{}]}}",
        OPT_REPORT_SCHEMA_VERSION,
        KIND,
        if ok { "ok" } else { "error" },
        escape_json(&file),
        spec::target_json(),
        opts.auto_inline,
        opts.vectorize,
        opts.vec_reduce,
        notes.len(),
        applied,
        rejected,
        entries.join(","),
        render_diagnostics(&diagnostics)
    );
    OptReport { json, ok }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Span;

    fn note(status: OptimizationStatus, reason: OptimizationReason) -> OptimizationNote {
        OptimizationNote {
            function: "f".to_string(),
            span: Span { line: 1, col: 1 },
            loop_span: Span { line: 1, col: 1 },
            pass: "vectorize",
            status,
            reason,
        }
    }

    #[test]
    fn strategy_maps_all_twelve_reasons() {
        use OptimizationReason::*;
        let applied = [
            (AppliedElementwise, "avx_256"),
            (AppliedMasked, "masked"),
            (AppliedReduction, "reduction"),
        ];
        for (reason, expected) in applied {
            assert_eq!(
                strategy(&note(OptimizationStatus::Applied, reason)),
                expected
            );
        }
        let rejected = [
            UnsupportedLoopForm,
            UnsupportedExpression,
            PossibleAlias,
            ConditionalStore,
            ConditionalLoad,
            ExternalAccumulator,
            FloatReassociationDisabled,
            NotImplementedIntegerElementwise,
            NotImplementedFloatToInt,
        ];
        for reason in rejected {
            assert_eq!(
                strategy(&note(OptimizationStatus::Rejected, reason)),
                "scalar",
                "{}",
                reason.as_str()
            );
        }
        // Сумма: 3 applied + 9 rejected = 12 стабильных причин.
        assert_eq!(
            applied.len() + rejected.len(),
            OptimizationReason::ALL.len()
        );
    }

    #[test]
    fn default_options_enable_inline_and_vectorize() {
        let opts = Options::all_enabled();
        assert!(opts.auto_inline);
        assert!(opts.vectorize);
        assert!(!opts.vec_reduce);
        assert_eq!(opts, Options::default());
    }
}
