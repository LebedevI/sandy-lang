//! Объяснение оптимизаций (этап 51, E51-02):
//! `sandyc [<файл.sl>] --llm --explain`, схема 1, `kind: "explain"`.
//!
//! Две области (`scope`): без файла — `catalog` (каталог видов оптимизаций,
//! причин и ограничений цели), с файлом — `file` (кандидаты автовекторизации
//! с `affected`/`target_forms`/`alias`/`constraints` и применённые сайты
//! проходов инлайна/IR из журналов E51-01). Поведение компилятора, `.asm`/ELF
//! и существующие схемы (`--opt-report` 1, отчёт сборки 3) не меняются;
//! артефакты не создаются, `nasm`/`ld` не запускаются. Новых причин и
//! категорий не вводится: 12 причин §9.3 и 4 категории — прежние.
//!
//! В JSON только имена функций исходника, `span`, имена операций языка,
//! стабильные коды и числа — без имён слотов, регистров и меток IR.

use std::path::Path;

use crate::diagnostic::{
    Diagnostic, DiagnosticCode, Stage, escape_json, render_diagnostics, render_span,
};
use crate::ir;
use crate::ir::inline::InlineSite;
use crate::ir::loops::LoopExplanation;
use crate::ir::opt::PassSite;
use crate::lexer;
use crate::limits::read_source_limited;
use crate::optnote::{OptimizationNote, OptimizationReason, OptimizationStatus};
use crate::optreport;
use crate::parser;
use crate::sema;
use crate::spec;
use crate::target;

/// Версия схемы отчёта `--llm --explain` (этап 51).
pub const EXPLAIN_SCHEMA_VERSION: u32 = 1;
/// Значение поля `kind`.
pub const KIND: &str = "explain";
/// Единственная оптимизация-кандидат с причинами (12 стабильных кодов §9.3).
pub const OPTIMIZATION: &str = "auto_vectorization";

/// Словарь ограничений цели/языка (6 стабильных кодов, фиксированный порядок).
pub const CONSTRAINTS: &[&str] = &[
    "avx_256_vectors",
    "wide_int_vectors_unsupported",
    "float_to_int_vector_unsupported",
    "vec_reduce_required",
    "masked_memory_unavailable",
    "aliasing_unproven",
];

/// Каталог видов оптимизаций: `(id, stage, candidates)` в фиксированном порядке.
pub const OPTIMIZATIONS: &[(&str, &str, bool)] = &[
    (OPTIMIZATION, "vectorization", true),
    (ir::inline::PASS_INLINE, "inline", false),
    (ir::opt::PASS_COMMUTATIVE, "ir_opt", false),
    (ir::opt::PASS_MUL_ADD, "ir_opt", false),
    (ir::opt::PASS_LEFT_SPINE, "ir_opt", false),
    (ir::opt::PASS_SELECT_DIAMOND, "ir_opt", false),
    (ir::opt::PASS_HOIST, "ir_opt", false),
    (ir::opt::PASS_LATCH, "ir_opt", false),
    (ir::opt::PASS_CONST_FOLD, "ir_opt", false),
    (ir::opt::PASS_ALGEBRAIC, "ir_opt", false),
    (ir::opt::PASS_COPY_PROP, "ir_opt", false),
    (ir::opt::PASS_DCE, "ir_opt", false),
];

/// Стратегии автовекторизации в порядке словаря (как `--opt-report`).
pub const STRATEGIES: &[&str] = &["avx_256", "masked", "reduction", "scalar"];

/// Ограничения цели/языка, повлиявшие на решение по причине (подмножество
/// [`CONSTRAINTS`], фиксированный порядок). Исчерпывающий `match`: новая
/// причина не скомпилируется без явного маппинга.
pub fn constraints_for(reason: OptimizationReason) -> &'static [&'static str] {
    use OptimizationReason::*;
    match reason {
        AppliedElementwise | AppliedMasked | AppliedReduction => &["avx_256_vectors"],
        PossibleAlias => &["aliasing_unproven"],
        ConditionalStore | ConditionalLoad => &["masked_memory_unavailable"],
        FloatReassociationDisabled => &["vec_reduce_required"],
        NotImplementedIntegerElementwise => &["wide_int_vectors_unsupported"],
        NotImplementedFloatToInt => &["float_to_int_vector_unsupported"],
        UnsupportedLoopForm | UnsupportedExpression | ExternalAccumulator => &[],
    }
}

/// Какие проходы включены (`--no-inline`, `--no-vec`, `--vec-reduce`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Автоинлайнинг малых функций (явные `inline fn` встраиваются всегда).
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
    /// Опции по умолчанию: автоинлайнинг и векторизация включены.
    pub fn all_enabled() -> Self {
        Self {
            auto_inline: true,
            vectorize: true,
            vec_reduce: false,
        }
    }
}

/// Готовый ответ `--llm --explain`: JSON-объект и признак успеха.
pub struct ExplainReport {
    pub json: String,
    pub ok: bool,
}

/// Результат анализа файла (до рендера JSON).
struct Analysis {
    explanations: Vec<LoopExplanation>,
    inline_sites: Vec<InlineSite>,
    pass_sites: Vec<PassSite>,
}

fn json_str_array(items: &[&str]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&escape_json(item));
        out.push('"');
    }
    out.push(']');
    out
}

/// Стабильный каталог без анализа исходника (`scope: "catalog"`).
pub fn catalog() -> String {
    let mut optimizations = String::from("[");
    for (index, (id, stage, candidates)) in OPTIMIZATIONS.iter().enumerate() {
        if index != 0 {
            optimizations.push(',');
        }
        if *candidates {
            let reasons: Vec<String> = OptimizationReason::ALL
                .iter()
                .map(|reason| {
                    format!(
                        "{{\"reason\":\"{}\",\"category\":\"{}\"}}",
                        reason.as_str(),
                        reason.category().as_str()
                    )
                })
                .collect();
            optimizations.push_str(&format!(
                "{{\"id\":\"{id}\",\"stage\":\"{stage}\",\"candidates\":true,\"strategies\":{},\"reasons\":[{}]}}",
                json_str_array(STRATEGIES),
                reasons.join(",")
            ));
        } else {
            optimizations.push_str(&format!(
                "{{\"id\":\"{id}\",\"stage\":\"{stage}\",\"candidates\":false}}"
            ));
        }
    }
    optimizations.push(']');
    format!(
        "{{\"schema_version\":{EXPLAIN_SCHEMA_VERSION},\"kind\":\"{KIND}\",\"status\":\"ok\",\"scope\":\"catalog\",\"target\":{},\"optimizations\":{optimizations},\"constraints\":{},\"diagnostics\":[]}}",
        spec::target_json(),
        json_str_array(CONSTRAINTS)
    )
}

fn verify_ir(module: &ir::Module) -> Result<(), Vec<Diagnostic>> {
    if let Err(errors) = ir::verify(module, target::active()) {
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
    Ok(())
}

/// Конвейер как в компиляторе по умолчанию: `lexer → parser → sema →
/// ir::build → verify → inline::run_logged → verify → (loops::run_explained →
/// verify) → opt::optimize_logged → verify`.
fn analyze(src: &str, opts: Options) -> Result<Analysis, Vec<Diagnostic>> {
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
                "IR не построен для объяснения оптимизаций",
            )
            .with_detail("reason", "ir_build_failed"),
        ]
    })?;
    verify_ir(&module)?;
    let (_, inline_sites) = ir::inline::run_logged(
        &mut module,
        ir::inline::Options {
            auto_inline: opts.auto_inline,
        },
    );
    verify_ir(&module)?;
    let explanations = if opts.vectorize {
        let found = ir::loops::run_explained(
            &mut module,
            target::active(),
            ir::loops::Options {
                vec_reduce: opts.vec_reduce,
            },
        );
        verify_ir(&module)?;
        found
    } else {
        Vec::new()
    };
    let (_, pass_sites) = ir::opt::optimize_logged(
        &mut module,
        ir::opt::OptOptions {
            bounds_check: false,
        },
    );
    verify_ir(&module)?;
    Ok(Analysis {
        explanations,
        inline_sites,
        pass_sites,
    })
}

fn render_candidate(explanation: &LoopExplanation) -> String {
    let note: &OptimizationNote = &explanation.note;
    let affected: Vec<String> = explanation
        .affected
        .iter()
        .map(|(operation, span)| {
            format!(
                "{{\"operation\":\"{}\",\"span\":{}}}",
                escape_json(operation),
                render_span(Some(*span))
            )
        })
        .collect();
    let forms: Vec<&str> = explanation
        .target_forms
        .iter()
        .map(String::as_str)
        .collect();
    format!(
        "{{\"function\":\"{}\",\"optimization\":\"{}\",\"status\":\"{}\",\"reason\":\"{}\",\"category\":\"{}\",\"strategy\":\"{}\",\"span\":{},\"loop_span\":{},\"affected\":[{}],\"target_forms\":{},\"alias\":\"{}\",\"constraints\":{},\"estimated_speedup\":null}}",
        escape_json(&note.function),
        OPTIMIZATION,
        note.status.as_str(),
        note.reason.as_str(),
        note.category().as_str(),
        optreport::strategy(note),
        render_span(Some(note.span)),
        render_span(Some(note.loop_span)),
        affected.join(","),
        json_str_array(&forms),
        explanation.alias,
        json_str_array(constraints_for(note.reason))
    )
}

fn render_pass(id: &str, stage: &str, sites: &[String]) -> String {
    format!(
        "{{\"id\":\"{}\",\"stage\":\"{}\",\"applied\":{},\"sites\":[{}]}}",
        id,
        stage,
        sites.len(),
        sites.join(",")
    )
}

fn render_report(
    file: &str,
    opts: Options,
    analysis: Result<Analysis, Vec<Diagnostic>>,
) -> ExplainReport {
    let (ok, diagnostics, explanations, inline_sites, pass_sites) = match analysis {
        Ok(analysis) => (
            true,
            Vec::new(),
            analysis.explanations,
            analysis.inline_sites,
            analysis.pass_sites,
        ),
        Err(diagnostics) => (false, diagnostics, Vec::new(), Vec::new(), Vec::new()),
    };
    let applied = explanations
        .iter()
        .filter(|explanation| explanation.note.status == OptimizationStatus::Applied)
        .count();
    let rejected = explanations.len() - applied;
    let candidates: Vec<String> = explanations.iter().map(render_candidate).collect();

    let mut passes: Vec<String> = Vec::new();
    let mut passes_applied = 0usize;
    for (id, stage, _) in OPTIMIZATIONS.iter().skip(1).filter(|_| ok) {
        let sites: Vec<String> = if *id == ir::inline::PASS_INLINE {
            inline_sites
                .iter()
                .map(|site| {
                    format!(
                        "{{\"function\":\"{}\",\"span\":{},\"callee\":\"{}\",\"kind\":\"{}\"}}",
                        escape_json(&site.function),
                        render_span(Some(site.span)),
                        escape_json(&site.callee),
                        site.kind
                    )
                })
                .collect()
        } else {
            pass_sites
                .iter()
                .filter(|site| site.pass == *id)
                .map(|site| {
                    format!(
                        "{{\"function\":\"{}\",\"span\":{}}}",
                        escape_json(&site.function),
                        render_span(Some(site.span))
                    )
                })
                .collect()
        };
        passes_applied += sites.len();
        passes.push(render_pass(id, stage, &sites));
    }

    let json = format!(
        "{{\"schema_version\":{EXPLAIN_SCHEMA_VERSION},\"kind\":\"{KIND}\",\"status\":\"{}\",\"scope\":\"file\",\"file\":\"{}\",\"target\":{},\"options\":{{\"inline\":{},\"vectorize\":{},\"vec_reduce\":{}}},\"summary\":{{\"candidates\":{},\"applied\":{},\"rejected\":{},\"passes_applied\":{}}},\"candidates\":[{}],\"passes\":[{}],\"diagnostics\":[{}]}}",
        if ok { "ok" } else { "error" },
        escape_json(file),
        spec::target_json(),
        opts.auto_inline,
        opts.vectorize,
        opts.vec_reduce,
        explanations.len(),
        applied,
        rejected,
        passes_applied,
        candidates.join(","),
        passes.join(","),
        render_diagnostics(&diagnostics)
    );
    ExplainReport { json, ok }
}

/// Собрать отчёт `--llm --explain <файл.sl>`: читает исходник (лимит 2 МиБ),
/// гоняет конвейер и печатает JSON схемы 1; ошибки исходника/IO дают
/// `status: "error"` и диагностики схемы 3 (`ok: false`, CLI вернёт код 1).
pub fn build(input: &Path, opts: Options) -> ExplainReport {
    let file = input.to_string_lossy().into_owned();
    let analysis = match read_source_limited(input) {
        Ok(src) => analyze(&src, opts),
        Err(diagnostic) => Err(vec![diagnostic]),
    };
    render_report(&file, opts, analysis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_json_is_deterministic_and_complete() {
        let text = catalog();
        assert_eq!(text, catalog(), "каталог недетерминирован");
        assert!(
            text.starts_with("{\"schema_version\":1,\"kind\":\"explain\",\"status\":\"ok\",\"scope\":\"catalog\",\"target\":{"),
            "порядок/начало полей: {}",
            &text[..120.min(text.len())]
        );
        assert!(text.contains(&format!(
            "\"target\":{},\"optimizations\":[",
            spec::target_json()
        )));
        assert!(text.ends_with("\"diagnostics\":[]}"));
        for (id, stage, candidates) in OPTIMIZATIONS {
            assert!(
                text.contains(&format!(
                    "{{\"id\":\"{id}\",\"stage\":\"{stage}\",\"candidates\":{candidates}"
                )),
                "нет записи {id}"
            );
        }
        assert!(text.contains("\"strategies\":[\"avx_256\",\"masked\",\"reduction\",\"scalar\"]"));
        for reason in OptimizationReason::ALL {
            assert!(
                text.contains(&format!(
                    "{{\"reason\":\"{}\",\"category\":\"{}\"}}",
                    reason.as_str(),
                    reason.category().as_str()
                )),
                "нет причины {}",
                reason.as_str()
            );
        }
        assert!(text.contains(&format!("\"constraints\":{}", json_str_array(CONSTRAINTS))));
        assert_eq!(OPTIMIZATIONS.len(), 12);
        assert_eq!(CONSTRAINTS.len(), 6);
        assert!(
            !CONSTRAINTS.iter().any(|c| c.contains("sandy")),
            "без имён цели"
        );
    }

    #[test]
    fn constraints_are_closed_and_cover_all_twelve_reasons() {
        use OptimizationReason::*;
        let expected = [
            (AppliedElementwise, vec!["avx_256_vectors"]),
            (AppliedMasked, vec!["avx_256_vectors"]),
            (AppliedReduction, vec!["avx_256_vectors"]),
            (UnsupportedLoopForm, vec![]),
            (UnsupportedExpression, vec![]),
            (PossibleAlias, vec!["aliasing_unproven"]),
            (ConditionalStore, vec!["masked_memory_unavailable"]),
            (ConditionalLoad, vec!["masked_memory_unavailable"]),
            (ExternalAccumulator, vec![]),
            (FloatReassociationDisabled, vec!["vec_reduce_required"]),
            (
                NotImplementedIntegerElementwise,
                vec!["wide_int_vectors_unsupported"],
            ),
            (
                NotImplementedFloatToInt,
                vec!["float_to_int_vector_unsupported"],
            ),
        ];
        assert_eq!(expected.len(), OptimizationReason::ALL.len());
        for (reason, want) in expected {
            assert_eq!(
                constraints_for(reason),
                want.as_slice(),
                "{}",
                reason.as_str()
            );
            for code in constraints_for(reason) {
                assert!(CONSTRAINTS.contains(code), "код {code} вне словаря");
            }
        }
    }

    #[test]
    fn default_options_enable_inline_and_vectorize() {
        let opts = Options::all_enabled();
        assert!(opts.auto_inline);
        assert!(opts.vectorize);
        assert!(!opts.vec_reduce);
        assert_eq!(opts, Options::default());
    }

    #[test]
    fn analyze_source_reports_candidates_and_passes() {
        let src = "(fn add3 ((a i64) (b i64) (c i64)) i64\n\
                     (ret (i64.add (i64.add a b) c)))\n\
                   (fn _start () void\n\
                     (let (p ptr) (alloc_aligned 64 64))\n\
                     (let (i i64) 0)\n\
                     (while (i64.lt i 8)\n\
                       (store.f64 p (i64.mul i 8)\n\
                         (f64.add (load.f64 p (i64.mul i 8)) 1.0))\n\
                       (set i (i64.add i 1)))\n\
                     (print.i64 (call add3 1 2 3))\n\
                     (let (k i64) 7)\n\
                     (print.i64 (i64.add (i64.mul k 3) 1))\n\
                     (sys.exit 0))\n";
        let opts = Options::all_enabled();
        let analysis = analyze(src, opts).expect("анализ");
        assert_eq!(analysis.explanations.len(), 1);
        assert_eq!(
            analysis.explanations[0].note.reason,
            OptimizationReason::AppliedElementwise
        );
        assert!(!analysis.explanations[0].target_forms.is_empty());
        // add3 инлайнится из _start, плюс IR-проходы цикла/вызова.
        assert!(
            analysis
                .inline_sites
                .iter()
                .any(|site| site.callee == "add3")
        );
        assert!(
            analysis
                .pass_sites
                .iter()
                .any(|site| site.function == "_start" && site.pass == ir::opt::PASS_MUL_ADD)
        );

        let report = render_report("prog.sl", opts, Ok(analysis));
        assert!(report.ok);
        assert!(report.json.starts_with(
            "{\"schema_version\":1,\"kind\":\"explain\",\"status\":\"ok\",\"scope\":\"file\",\"file\":\"prog.sl\",\"target\":{"
        ));
        assert!(
            report
                .json
                .contains("\"options\":{\"inline\":true,\"vectorize\":true,\"vec_reduce\":false}")
        );
        assert!(
            report
                .json
                .contains("\"candidates\":1,\"applied\":1,\"rejected\":0,\"passes_applied\":")
        );
        assert!(report.json.contains(
            "\"optimization\":\"auto_vectorization\",\"status\":\"applied\",\"reason\":\"applied_elementwise\""
        ));
        assert!(report.json.contains("\"estimated_speedup\":null"));
        assert!(
            report
                .json
                .contains("\"constraints\":[\"avx_256_vectors\"]")
        );
        assert!(report.json.ends_with("\"diagnostics\":[]}"));
    }

    #[test]
    fn error_report_has_empty_candidates_and_passes() {
        let diagnostic = Diagnostic::new(DiagnosticCode::Io, Stage::Io, None, "нет файла")
            .with_detail("operation", "read");
        let report = render_report("missing.sl", Options::all_enabled(), Err(vec![diagnostic]));
        assert!(!report.ok);
        assert!(
            report
                .json
                .contains("\"status\":\"error\",\"scope\":\"file\"")
        );
        assert!(report.json.contains(
            "\"summary\":{\"candidates\":0,\"applied\":0,\"rejected\":0,\"passes_applied\":0}"
        ));
        assert!(report.json.contains("\"candidates\":[],\"passes\":[]"));
        assert!(report.json.contains("\"diagnostics\":[{\"code\":\"E_IO\""));
        assert!(report.json.ends_with("}"));
    }
}
