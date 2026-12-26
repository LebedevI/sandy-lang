//! Этап 46: аудит AI-native соответствия (`docs/audit-stage-46.md`).
//! Тесты фиксируют baseline `--dump-spec`/CLI и закрытие этапа; при закрытии
//! пробела в этапах 47+ соответствующие ожидания обновляются осознанно.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s46_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(repo())
        .args(args)
        .output()
        .expect("sandyc не запустился")
}

fn count(hay: &str, needle: &str) -> usize {
    hay.matches(needle).count()
}

#[test]
fn dump_spec_baseline_is_schema_3_and_complete() {
    // Этап 46 пиннил схему 2 и отсутствие разделов (пробел A46-01); этап 47
    // закрыл пробел: манифест схемы 3, старые 12 ключей + 7 новых разделов.
    let out = run(&["--dump-spec"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "stderr должен быть пуст");
    let spec = String::from_utf8(out.stdout).expect("--dump-spec не UTF-8");

    assert!(spec.starts_with("{\"spec_version\":4,\"report_schema_version\":3,"));
    assert!(spec.contains("\"language\":\"SandyLang\""));
    assert!(spec.contains("\"compiler_version\":\""));
    for key in [
        "target",
        "types",
        "operations",
        "diagnostic_codes",
        "diagnostic_catalog",
        "optimization_categories",
        "optimization_reasons",
        "optimization_catalog",
        "grammar",
        "semantics",
        "memory",
        "limits",
        "vectorization",
        "unsupported",
        "capabilities",
    ] {
        assert!(
            spec.contains(&format!("\"{key}\":")),
            "в --dump-spec нет ключа {key}"
        );
    }
    assert!(spec.contains("\"forbidden\":["));
    assert!(spec.contains("\"features\":["));

    // Инвариантные счётчики baseline (детали схемы 3 — в e2e_stage47).
    assert_eq!(count(&spec, "\"size\":"), 11, "types");
    assert_eq!(count(&spec, "\"params\":["), 176, "operations");
    assert_eq!(count(&spec, "\"kind\":\""), 23, "diagnostic_catalog");
    assert_eq!(count(&spec, "\"code\":\""), 23, "diagnostic_catalog");
    assert_eq!(
        count(&spec, "\"recommendation\":\""),
        23,
        "diagnostic_catalog"
    );

    // Детерминизм вывода: два независимых прогона побайтово совпадают.
    let again = run(&["--dump-spec"]);
    assert_eq!(again.status.code(), Some(0));
    assert_eq!(again.stdout, spec.as_bytes());
}

#[test]
fn ai_cli_gaps_probed_on_live_binary() {
    let example = repo().join("examples/02_while_sum.sl");
    assert!(example.is_file(), "нет examples/02_while_sum.sl");
    let example_arg = example.to_str().unwrap();

    // A46-02/03/07: предложенные ARCH.md команды пока отсутствуют — ровно
    // один JSON-объект, код 2, stderr пуст, E_CLI_USAGE. Этап 48 закрыл
    // `--context` и `--dump-capabilities` (их проверки — в `e2e_stage48`),
    // этап 50 — `--verify` (проверки — в `e2e_stage50`), этап 51 (E51-03) —
    // `--explain` (проверки — в `e2e_stage51`).
    for flag in ["--compile"] {
        let out = run(&["--llm", flag, example_arg]);
        assert_eq!(out.status.code(), Some(2), "флаг {flag}");
        assert!(out.stderr.is_empty(), "флаг {flag}: stderr не пуст");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(count(&stdout, "\"schema_version\":3"), 1, "флаг {flag}");
        assert!(
            stdout.contains("\"code\":\"E_CLI_USAGE\""),
            "флаг {flag}: {stdout}"
        );
    }

    // A46-11 закрыт этапом 47: `--llm --dump-spec` разрешён и совпадает с `--dump-spec`.
    let plain = run(&["--dump-spec"]);
    let out = run(&["--llm", "--dump-spec"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(out.stdout, plain.stdout);

    // Существующий машинный режим: --llm --check и полная сборка с -o.
    let out = run(&["--llm", "--check", example_arg]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("\"status\":\"ok\""), "{stdout}");
    assert!(stdout.contains("\"diagnostics\":[]"), "{stdout}");

    let dir = workdir("build");
    let bin = dir.join("prog");
    let out = run(&["--llm", example_arg, "-o", bin.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert!(bin.is_file(), "артефакт не создан");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("\"artifact\":\""), "{stdout}");

    // A46-08 закрыт этапом 53: каталог docs/ai/* создан по ARCH.md §11.
    for name in [
        "README.md",
        "language-overview.md",
        "language-spec.json",
        "capabilities.json",
        "generation-guide.md",
        "diagnostics.md",
        "verification.md",
        "optimization.md",
        "agent-integration.md",
        "examples/README.md",
        "examples/manifest.json",
    ] {
        assert!(
            repo().join("docs/ai").join(name).is_file(),
            "этап 53: docs/ai/{name} должен существовать"
        );
    }
}

#[test]
fn deep_nesting_is_rejected_without_crash() {
    // Хотфикс A46-04: рекурсивный разбор не должен ронять процесс на
    // недоверенном входе (50 000 вложенных вызовов раньше давали SIGABRT).
    let dir = workdir("deep");
    let deep = dir.join("deep.sl");
    let n = 50_000usize;
    let src = format!(
        "(fn _start () void (let (x i64) {}1{}))",
        "(i64.add 1 ".repeat(n),
        ")".repeat(n)
    );
    std::fs::write(&deep, src).unwrap();
    let out = run(&["--llm", "--check", deep.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "ожидался код 1 (диагностика), а не падение по сигналу"
    );
    assert!(out.stderr.is_empty(), "stderr должен быть пуст");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        count(&stdout, "\"code\":\"E_PARSE_INVALID_FORM\""),
        1,
        "{stdout}"
    );
    assert!(stdout.contains("\"max_depth\":\"256\""), "{stdout}");
    assert!(stdout.contains("\"depth\":\""), "{stdout}");
    assert!(stdout.contains("\"status\":\"error\""), "{stdout}");

    // Умеренная вложенность (20 уровней) проходит без изменений.
    let ok = dir.join("ok.sl");
    let ok_src = format!(
        "(fn _start () void (let (x i64) {}1{}))",
        "(i64.add 1 ".repeat(20),
        ")".repeat(20)
    );
    std::fs::write(&ok, ok_src).unwrap();
    let out = run(&["--llm", "--check", ok.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "умеренная вложенность должна проходить"
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("\"status\":\"ok\""), "{stdout}");
}

#[test]
fn stage46_docs_and_registry_closed() {
    let audit = read("docs/audit-stage-46.md");
    for id in 1..=12 {
        let needle = format!("A46-{id:02}");
        assert!(
            audit.matches(&needle).count() >= 2,
            "в отчёте мало упоминаний {needle}"
        );
    }
    for needle in [
        "## 1. Итог",
        "## 3. Воспроизводимый baseline",
        "## 5. Реестр пробелов",
        "## 7. Политика версионирования схем",
        "## 8. Рекомендуемая последовательность этапов 47–53",
        "967729971a4a5e70f9ab06ad834ada22704cd6a0fe97f9ce8b0b205bfd36edef",
        "2661a75650ee70888f3cc583208cadbf7998ab722a8c8c08cb847da15a585729",
    ] {
        assert!(audit.contains(needle), "в отчёте нет {needle:?}");
    }

    let stage = read("docs/plans/stage-46.md");
    assert!(
        stage.contains("Статус: **завершён"),
        "stage-46.md: статус не «завершён»"
    );

    let plans = read("docs/plans/README.md");
    let row = plans
        .lines()
        .find(|line| line.contains("[46](stage-46.md)"))
        .expect("docs/plans/README.md: нет строки этапа 46");
    assert!(row.contains("Завершён"), "строка этапа 46: {row}");

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    assert!(
        roadmap.contains("[`audit-stage-46.md`](../audit-stage-46.md)"),
        "ROADMAP-AI: нет ссылки на отчёт этапа 46"
    );
    let start = roadmap
        .find("### Этап 46.")
        .expect("ROADMAP-AI: нет раздела этапа 46");
    let tail = &roadmap[start..];
    let end = tail
        .find("\n### Этап 47.")
        .expect("ROADMAP-AI: нет этапа 47");
    let section = &tail[..end];
    assert!(
        !section.contains("- [ ]"),
        "в этапе 46 ROADMAP-AI остались незакрытые пункты"
    );
    assert!(
        section.matches("- [x]").count() >= 5,
        "в этапе 46 ROADMAP-AI меньше 5 закрытых пунктов"
    );
    assert!(section.contains("Итог этапа"), "в этапе 46 нет итога");

    let docs_readme = read("docs/README.md");
    assert!(
        docs_readme.contains("audit-stage-46.md"),
        "docs/README.md: нет ссылки на аудит этапа 46"
    );
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 46"),
        "docs/results.md: нет раздела этапа 46"
    );
    let status = read("STATUS.md");
    assert!(
        status.contains("audit-stage-46.md"),
        "STATUS.md: нет ссылки на аудит этапа 46"
    );
}
