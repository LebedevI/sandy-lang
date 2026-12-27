//! Единый явный конвейер IR-проходов (этап 62, E62-01).
//!
//! Раньше `ir::opt::optimize_opts` вызывался скрыто внутри lowering'а
//! (`backend::x86_64::lower::generate_ir`) на клоне модуля. С E62-01 это
//! отдельный шаг: `main` (и тесты прямого `Backend::emit_ir`) вызывают
//! [`optimize_module`] явно между `ir::loops` и эмиссией; backend только
//! верифицирует готовый IR и понижает его.
//!
//! Порядок проходов зафиксирован одним публичным списком [`PASS_ORDER`] и
//! применяется функция-за-функцией (`for f in module.fns { for pass in
//! PASS_ORDER }`), как в прежнем `opt::optimize_impl`, поэтому при пустом
//! `disabled` и любом `verify_each_pass` результат и `.asm` побайтово прежние.
//!
//! [`PipelineOptions::disabled`] отключает перечисленные проходы (CLI
//! `--opt-disable`), а [`PipelineOptions::verify_each_pass`] включает
//! проверку инвариантов изменённой функции после каждого прохода
//! (`verify::verify_func_known`, без клонирования модуля).

use std::collections::BTreeSet;

use crate::ir::opt::{self, PassSite, Stats};
use crate::ir::verify::{self, FnSignatures};
use crate::ir::{IrError, Module};

/// Канонический порядок всех IR-проходов (по одному на элемент).
/// Стабильные ID нельзя переименовывать: они входят в JSON `--explain`.
pub const PASS_ORDER: &[&str] = &[
    opt::PASS_COMMUTATIVE,
    opt::PASS_MUL_ADD,
    opt::PASS_LEFT_SPINE,
    opt::PASS_SELECT_DIAMOND,
    opt::PASS_HOIST,
    opt::PASS_LATCH,
    opt::PASS_CONST_FOLD,
    opt::PASS_ALGEBRAIC,
    opt::PASS_COPY_PROP,
    opt::PASS_DCE,
];

/// Значение `verify_each_pass` по умолчанию (E62-01): проверка одной функции
/// после каждого прохода включается явно в тестах конвейера; в штатной сборке
/// контракт обеспечивает один `ir::verify` после всего пакета.
pub const VERIFY_EACH_PASS_DEFAULT: bool = false;

/// Принадлежит ли `id` одному из известных проходов [`PASS_ORDER`].
pub fn is_known_pass(id: &str) -> bool {
    PASS_ORDER.contains(&id)
}

/// Настройки прогона конвейера IR-проходов.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineOptions {
    /// Режим `--bounds-check`: `select_diamonds` не выполняется (как и
    /// раньше, под проверкой границ остаются обычные переходы).
    pub bounds_check: bool,
    /// Отключённые проходы (стабильные ID из [`PASS_ORDER`]).
    pub disabled: BTreeSet<String>,
    /// Проверять `ir::verify` изменённой функции после каждого прохода.
    pub verify_each_pass: bool,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            bounds_check: false,
            disabled: BTreeSet::new(),
            verify_each_pass: VERIFY_EACH_PASS_DEFAULT,
        }
    }
}

/// Применить проходы из [`PASS_ORDER`] ко всем функциям модуля.
///
/// `log` (если задан) получает сайты в порядке выполнения проходов;
/// `sites.len()` равен сумме счётчиков [`Stats`] при пустом `disabled`.
/// Ошибка возвращается только при `verify_each_pass: true`, если проход
/// нарушил инварианты IR.
pub fn optimize_module(
    module: &mut Module,
    opts: &PipelineOptions,
    mut log: Option<&mut Vec<PassSite>>,
) -> Result<Stats, Vec<IrError>> {
    let target = crate::target::active();
    let signatures = FnSignatures::from_module(module);
    let mut stats = Stats::default();
    let mut pass_log = opt::PassLog::new(log.as_deref_mut());
    for f in &mut module.fns {
        for pass_id in PASS_ORDER {
            if opts.disabled.contains(*pass_id) {
                continue;
            }
            // `--bounds-check` отключает `select_diamond` (прежнее поведение
            // `opt::optimize_fn`): пропуск не даёт сайтов и счётчиков.
            if opts.bounds_check && *pass_id == opt::PASS_SELECT_DIAMOND {
                continue;
            }
            opt::run_named_pass(f, pass_id, &mut stats, &mut pass_log);
            if opts.verify_each_pass {
                let errors = verify::verify_func_known(f, &signatures, target);
                if !errors.is_empty() {
                    return Err(errors);
                }
            }
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{build, dump, verify};
    use crate::{lexer, parser, sema};

    fn module_raw(src: &str) -> Module {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        let module = build(&prog).expect("build");
        verify(&module, crate::target::active()).expect("verify до оптимизации");
        module
    }

    fn opts(disabled: &[&str], verify_each_pass: bool) -> PipelineOptions {
        PipelineOptions {
            bounds_check: false,
            disabled: disabled.iter().map(|id| id.to_string()).collect(),
            verify_each_pass,
        }
    }

    const FUSE_SRC: &str = "(fn f ((n i64)) i64 (ret (i64.add (i64.mul n 3) 1)))\n\
                            (fn _start () void (sys.exit (call f 7)))";

    const DIAMOND_SRC: &str = "(fn f ((n i64)) i64\n\
                                (if (i64.eq (i64.and n 1) 0)\n\
                                  (set n (i64.shr n 1))\n\
                                  (else (set n (i64.add (i64.mul n 3) 1))))\n\
                                (ret n))\n\
                                (fn _start () void (sys.exit (call f 3)))";

    #[test]
    fn pass_order_lists_all_ten_stable_ids_in_order() {
        assert_eq!(
            PASS_ORDER,
            &[
                opt::PASS_COMMUTATIVE,
                opt::PASS_MUL_ADD,
                opt::PASS_LEFT_SPINE,
                opt::PASS_SELECT_DIAMOND,
                opt::PASS_HOIST,
                opt::PASS_LATCH,
                opt::PASS_CONST_FOLD,
                opt::PASS_ALGEBRAIC,
                opt::PASS_COPY_PROP,
                opt::PASS_DCE,
            ]
        );
        assert_eq!(PASS_ORDER.len(), 10);
        for pass in PASS_ORDER {
            assert!(is_known_pass(pass));
        }
        assert!(is_known_pass("constant_folding"));
        assert!(is_known_pass("algebraic_simplification"));
        assert!(is_known_pass("copy_propagation"));
        assert!(is_known_pass("dead_code_elimination"));
        assert!(!is_known_pass(""));
        assert!(!is_known_pass("no_such_pass"));
    }

    #[test]
    fn pipeline_matches_opt_for_empty_disabled() {
        let mut piped = module_raw(FUSE_SRC);
        let mut legacy = module_raw(FUSE_SRC);
        let stats = optimize_module(&mut piped, &opts(&[], false), None).expect("ok");
        let legacy_stats = opt::optimize_opts(&mut legacy, opt::OptOptions::default());
        assert_eq!(stats, legacy_stats);
        assert_eq!(dump(&piped), dump(&legacy));
        verify(&piped, crate::target::active()).expect("verify после конвейера");
    }

    #[test]
    fn disabled_pass_zeroes_only_its_own_counter() {
        let mut all = module_raw(DIAMOND_SRC);
        let stats_all = optimize_module(&mut all, &opts(&[], false), None).expect("ok");
        assert!(stats_all.cmov_rombus >= 1, "{}", dump(&all));
        assert!(stats_all.mul_scale >= 1, "{}", dump(&all));

        let mut without_select = module_raw(DIAMOND_SRC);
        let stats_off = optimize_module(
            &mut without_select,
            &opts(&[opt::PASS_SELECT_DIAMOND], false),
            None,
        )
        .expect("ok");
        assert_eq!(stats_off.cmov_rombus, 0, "{}", dump(&without_select));
        assert_eq!(stats_off.mul_scale, stats_all.mul_scale);
        assert!(
            !dump(&without_select).contains("select "),
            "{}",
            dump(&without_select)
        );

        let mut no_mul = module_raw(FUSE_SRC);
        let stats_off =
            optimize_module(&mut no_mul, &opts(&[opt::PASS_MUL_ADD], false), None).expect("ok");
        assert_eq!(stats_off.mul_scale, 0);
        assert!(!dump(&no_mul).contains("muladd"));
    }

    #[test]
    fn disabled_pass_produces_no_sites_and_keeps_sites_stats_invariant() {
        let mut logged = module_raw(DIAMOND_SRC);
        let mut sites = Vec::new();
        let stats = optimize_module(
            &mut logged,
            &opts(&[opt::PASS_SELECT_DIAMOND], false),
            Some(&mut sites),
        )
        .expect("ok");
        assert!(
            sites
                .iter()
                .all(|site| site.pass != opt::PASS_SELECT_DIAMOND)
        );
        let sum = stats.vec_swap
            + stats.mul_scale
            + stats.left_spine
            + stats.cmov_rombus
            + stats.zero_hoist
            + stats.latch_defer
            + stats.const_fold
            + stats.algebraic
            + stats.copy_prop
            + stats.dce;
        assert_eq!(sites.len(), sum);
    }

    #[test]
    fn verify_each_pass_does_not_change_result() {
        let mut checked = module_raw(DIAMOND_SRC);
        let mut plain = module_raw(DIAMOND_SRC);
        let stats_checked = optimize_module(&mut checked, &opts(&[], true), None).expect("ok");
        let stats_plain = optimize_module(&mut plain, &opts(&[], false), None).expect("ok");
        assert_eq!(stats_checked, stats_plain);
        assert_eq!(dump(&checked), dump(&plain));
    }

    #[test]
    fn verify_each_pass_reports_broken_ir() {
        // Битая функция (ветвление на несуществующий блок) не проходит
        // проверку; `verify_each_pass` возвращает ошибку `bad_target`.
        let mut module = module_raw(
            "(fn f ((n i64)) i64 (ret n))\n\
             (fn _start () void (sys.exit (call f 1)))",
        );
        let entry = &mut module.fns[0].blocks[0];
        entry.term = crate::ir::Term::Branch {
            cond: crate::ir::Operand::Const(crate::ir::Const::int(1, crate::ast::Ty::I64)),
            then_bb: crate::ir::BlockId(99),
            else_bb: crate::ir::BlockId(0),
            span: crate::ast::Span::default(),
        };
        let errors = optimize_module(&mut module, &opts(&[], true), None)
            .expect_err("битый терминатор должен быть найден");
        assert!(errors.iter().any(|e| e.code == "bad_target"), "{errors:?}");
    }

    const FOLD_SRC: &str = "(fn _start () void\n\
        (let (a i64) (i64.add 20 22))\n\
        (let (b i64) (i64.mul a 5))\n\
        (let (d i64) (i64.add b 10))\n\
        (sys.exit d))";

    #[test]
    fn const_folding_runs_last_and_can_be_disabled() {
        let mut on = module_raw(FOLD_SRC);
        let mut sites = Vec::new();
        let stats_on = optimize_module(&mut on, &opts(&[], false), Some(&mut sites)).expect("ok");
        assert_eq!(stats_on.const_fold, 3, "{}", dump(&on));
        let fold_sites = sites
            .iter()
            .filter(|site| site.pass == opt::PASS_CONST_FOLD)
            .count();
        assert_eq!(fold_sites, 3);
        assert!(!dump(&on).contains("builtin i64."), "{}", dump(&on));

        let mut off = module_raw(FOLD_SRC);
        let stats_off =
            optimize_module(&mut off, &opts(&[opt::PASS_CONST_FOLD], false), None).expect("ok");
        assert_eq!(stats_off.const_fold, 0);
        assert!(dump(&off).contains("builtin i64.add"), "{}", dump(&off));
        // Отключение константной свёртки не влияет на остальные проходы.
        let mut other = module_raw(FUSE_SRC);
        let stats_other =
            optimize_module(&mut other, &opts(&[opt::PASS_CONST_FOLD], false), None).expect("ok");
        assert_eq!(stats_other.mul_scale, 1, "{}", dump(&other));
        assert_eq!(stats_other.const_fold, 0);
    }

    #[test]
    fn mul_add_fusion_with_param_survives_constant_folding() {
        let mut module = module_raw(FUSE_SRC);
        let stats = optimize_module(&mut module, &opts(&[], true), None).expect("ok");
        assert_eq!(stats.mul_scale, 1, "{}", dump(&module));
        assert_eq!(stats.const_fold, 0, "{}", dump(&module));
        assert!(
            dump(&module).contains("muladd $0 * 3 + 1"),
            "{}",
            dump(&module)
        );
    }

    const ALGEBRAIC_SRC: &str = "(fn f ((n i64)) i64 (ret (i64.add n 0)))\n\
        (fn _start () void (sys.exit (call f 7)))";

    #[test]
    fn algebraic_simplification_runs_and_can_be_disabled() {
        let mut on = module_raw(ALGEBRAIC_SRC);
        let mut sites = Vec::new();
        let stats_on = optimize_module(&mut on, &opts(&[], false), Some(&mut sites)).expect("ok");
        assert_eq!(stats_on.algebraic, 1, "{}", dump(&on));
        let algebraic_sites = sites
            .iter()
            .filter(|site| site.pass == opt::PASS_ALGEBRAIC)
            .count();
        assert_eq!(algebraic_sites, 1);
        assert!(!dump(&on).contains("builtin i64.add"), "{}", dump(&on));

        let mut off = module_raw(ALGEBRAIC_SRC);
        let stats_off =
            optimize_module(&mut off, &opts(&[opt::PASS_ALGEBRAIC], false), None).expect("ok");
        assert_eq!(stats_off.algebraic, 0);
        assert!(dump(&off).contains("builtin i64.add"), "{}", dump(&off));

        // Отключение algebraic не мешает constant_folding и наоборот.
        let mut fold_on = module_raw(FOLD_SRC);
        let stats_fold_on =
            optimize_module(&mut fold_on, &opts(&[opt::PASS_ALGEBRAIC], false), None).expect("ok");
        assert_eq!(stats_fold_on.const_fold, 3, "{}", dump(&fold_on));
        assert_eq!(stats_fold_on.algebraic, 0);

        let mut fold_off = module_raw(FOLD_SRC);
        let stats_fold_off =
            optimize_module(&mut fold_off, &opts(&[opt::PASS_CONST_FOLD], false), None)
                .expect("ok");
        assert_eq!(stats_fold_off.const_fold, 0);
        // В `FOLD_SRC` тождеств нет: `20 + 22` и `b + 10` — не нули/единицы, а
        // без свёртки `algebraic` видит `Builtin`, но не совпадает с формой.
        assert_eq!(stats_fold_off.algebraic, 0, "{}", dump(&fold_off));
    }

    #[test]
    fn sites_stats_invariant_with_both_new_passes_disabled() {
        let mut module = module_raw(ALGEBRAIC_SRC);
        let mut sites = Vec::new();
        let stats = optimize_module(
            &mut module,
            &opts(&[opt::PASS_CONST_FOLD, opt::PASS_ALGEBRAIC], false),
            Some(&mut sites),
        )
        .expect("ok");
        assert_eq!(stats.const_fold, 0);
        assert_eq!(stats.algebraic, 0);
        let sum = stats.vec_swap
            + stats.mul_scale
            + stats.left_spine
            + stats.cmov_rombus
            + stats.zero_hoist
            + stats.latch_defer
            + stats.const_fold
            + stats.algebraic
            + stats.copy_prop
            + stats.dce;
        assert_eq!(sites.len(), sum);
        assert!(
            sites
                .iter()
                .all(|site| site.pass != opt::PASS_CONST_FOLD && site.pass != opt::PASS_ALGEBRAIC)
        );
    }

    // ---------- E62-03a: copy_propagation в конвейере ----------

    const COPY_SRC: &str = "(fn f ((n i64)) i64\n\
        (let (a i64) n)\n\
        (let (b i64) (i64.add a 1))\n\
        (ret b))\n\
        (fn _start () void (sys.exit (call f 7)))";

    #[test]
    fn copy_propagation_runs_and_can_be_disabled() {
        let mut on = module_raw(COPY_SRC);
        let mut sites = Vec::new();
        let stats_on = optimize_module(&mut on, &opts(&[], false), Some(&mut sites)).expect("ok");
        assert_eq!(stats_on.copy_prop, 1, "{}", dump(&on));
        let copy_sites = sites
            .iter()
            .filter(|site| site.pass == opt::PASS_COPY_PROP)
            .count();
        assert_eq!(copy_sites, 1);
        assert!(
            dump(&on).contains("builtin i64.add ($0, i64 1)"),
            "{}",
            dump(&on)
        );

        let mut off = module_raw(COPY_SRC);
        let mut off_sites = Vec::new();
        let stats_off = optimize_module(
            &mut off,
            &opts(&[opt::PASS_COPY_PROP], false),
            Some(&mut off_sites),
        )
        .expect("ok");
        assert_eq!(stats_off.copy_prop, 0);
        assert!(
            off_sites
                .iter()
                .all(|site| site.pass != opt::PASS_COPY_PROP)
        );
        assert!(
            dump(&off).contains("builtin i64.add ($1, i64 1)"),
            "{}",
            dump(&off)
        );
    }

    #[test]
    fn copy_propagation_sites_stats_invariant_across_disabled_combos() {
        let combos: [(&[&str], bool); 4] = [
            (&[], false),
            (&[opt::PASS_COPY_PROP], true),
            (&[opt::PASS_CONST_FOLD, opt::PASS_ALGEBRAIC], true),
            (
                &[
                    opt::PASS_COPY_PROP,
                    opt::PASS_CONST_FOLD,
                    opt::PASS_ALGEBRAIC,
                ],
                false,
            ),
        ];
        for (disabled, verify_each) in combos {
            let mut module = module_raw(COPY_SRC);
            let mut sites = Vec::new();
            let stats =
                optimize_module(&mut module, &opts(disabled, verify_each), Some(&mut sites))
                    .expect("ok");
            let sum = stats.vec_swap
                + stats.mul_scale
                + stats.left_spine
                + stats.cmov_rombus
                + stats.zero_hoist
                + stats.latch_defer
                + stats.const_fold
                + stats.algebraic
                + stats.copy_prop
                + stats.dce;
            assert_eq!(sites.len(), sum, "{disabled:?}");
            let copy_sites = sites
                .iter()
                .filter(|site| site.pass == opt::PASS_COPY_PROP)
                .count();
            assert_eq!(copy_sites, stats.copy_prop, "{disabled:?}");
            if disabled.contains(&opt::PASS_COPY_PROP) {
                assert_eq!(stats.copy_prop, 0);
                assert_eq!(copy_sites, 0);
            } else {
                assert_eq!(stats.copy_prop, 1, "{disabled:?}: {}", dump(&module));
            }
        }
    }

    // ---------- E62-03b: dead_code_elimination в конвейере ----------

    const DCE_SRC: &str = "(fn f ((x i64)) i64\n\
        (let (dead i64) (i64.mul x 2))\n\
        (let (a i64) (i64.add 20 22))\n\
        (ret a))\n\
        (fn _start () void (sys.exit (call f 7)))";

    #[test]
    fn dce_runs_and_can_be_disabled_while_other_passes_work() {
        let mut on = module_raw(DCE_SRC);
        let mut sites = Vec::new();
        let stats_on = optimize_module(&mut on, &opts(&[], false), Some(&mut sites)).expect("ok");
        assert_eq!(stats_on.dce, 1, "{}", dump(&on));
        assert_eq!(stats_on.const_fold, 1, "{}", dump(&on));
        let dce_sites = sites
            .iter()
            .filter(|site| site.pass == opt::PASS_DCE)
            .count();
        assert_eq!(dce_sites, 1);
        assert!(!dump(&on).contains("builtin i64.mul"), "{}", dump(&on));

        let mut off = module_raw(DCE_SRC);
        let mut off_sites = Vec::new();
        let stats_off = optimize_module(
            &mut off,
            &opts(&[opt::PASS_DCE], false),
            Some(&mut off_sites),
        )
        .expect("ok");
        assert_eq!(stats_off.dce, 0);
        assert_eq!(stats_off.const_fold, 1, "{}", dump(&off));
        assert!(off_sites.iter().all(|site| site.pass != opt::PASS_DCE));
        assert!(
            dump(&off).contains("builtin i64.mul"),
            "без DCE мёртвый mul остаётся: {}",
            dump(&off)
        );
        assert!(!dump(&off).contains("builtin i64.add"), "{}", dump(&off));
    }

    #[test]
    fn dce_sites_stats_invariant_across_disabled_and_verify_combos() {
        let combos: [(&[&str], bool); 4] = [
            (&[], false),
            (&[], true),
            (&[opt::PASS_DCE], true),
            (
                &[opt::PASS_DCE, opt::PASS_CONST_FOLD, opt::PASS_COPY_PROP],
                false,
            ),
        ];
        for (disabled, verify_each) in combos {
            let mut module = module_raw(DCE_SRC);
            let mut sites = Vec::new();
            let stats =
                optimize_module(&mut module, &opts(disabled, verify_each), Some(&mut sites))
                    .expect("ok");
            let sum = stats.vec_swap
                + stats.mul_scale
                + stats.left_spine
                + stats.cmov_rombus
                + stats.zero_hoist
                + stats.latch_defer
                + stats.const_fold
                + stats.algebraic
                + stats.copy_prop
                + stats.dce;
            assert_eq!(sites.len(), sum, "{disabled:?}");
            let dce_sites = sites
                .iter()
                .filter(|site| site.pass == opt::PASS_DCE)
                .count();
            assert_eq!(dce_sites, stats.dce, "{disabled:?}");
            if disabled.contains(&opt::PASS_DCE) {
                assert_eq!(stats.dce, 0);
                assert_eq!(dce_sites, 0);
            } else {
                assert_eq!(stats.dce, 1, "{disabled:?}: {}", dump(&module));
            }
        }
    }
}
