//! Этап 45: документация, статус (`STATUS.md` + `scripts/status.py`) и закрытие
//! документационного долга A36-09 / подготовка контрольного релиза.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const FACTS_BEGIN: &str = "<!-- status:facts:begin -->";
const FACTS_END: &str = "<!-- status:facts:end -->";
const BENCH_BEGIN: &str = "<!-- status:bench:begin -->";
const BENCH_END: &str = "<!-- status:bench:end -->";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s45_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_status(args: &[&str], status_file: Option<&Path>) -> Output {
    let mut cmd = Command::new("python3");
    cmd.current_dir(repo()).arg("scripts/status.py");
    cmd.args(args);
    if let Some(path) = status_file {
        cmd.arg("--status-file").arg(path);
    }
    cmd.env("SANDYC", BIN);
    cmd.output()
        .expect("python3 scripts/status.py не запустился")
}

fn cargo_list_count(lib_only: bool) -> usize {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(repo()).arg("test");
    if lib_only {
        cmd.arg("--lib");
    }
    cmd.args(["--", "--list"]);
    let out = cmd.output().expect("cargo не запустился");
    assert!(
        out.status.success(),
        "cargo test --list завершился с ошибкой: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.trim_end().ends_with(": test"))
        .count()
}

fn live_counts() -> (usize, usize, usize) {
    let total = cargo_list_count(false);
    let unit = cargo_list_count(true);
    assert!(total >= unit, "всего тестов {total} < unit {unit}");
    (total, total - unit, unit)
}

fn block(text: &str, begin: &str, end: &str) -> String {
    let start = text
        .find(begin)
        .unwrap_or_else(|| panic!("нет маркера {begin}"))
        + begin.len();
    let stop = text
        .find(end)
        .unwrap_or_else(|| panic!("нет маркера {end}"));
    assert!(stop > start, "маркеры {begin}/{end} в неверном порядке");
    text[start..stop].trim_matches('\n').to_string()
}

fn field<'a>(facts: &'a str, key: &str) -> &'a str {
    let prefix = format!("- {key}: ");
    facts
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("в блоке facts нет поля {key}:\n{facts}"))
}

fn count_glob(dir: &Path, pattern_suffix: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .ends_with(pattern_suffix)
                && entry.path().is_file()
        })
        .count()
}

fn src_facts() -> (usize, usize) {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&repo().join("src"), &mut files);
    let loc: usize = files
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap().lines().count())
        .sum();
    (files.len(), loc)
}

#[test]
fn status_facts_match_live_truth() {
    let out = run_status(&["--check"], None);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "stderr должен быть пуст: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let status_text = read("STATUS.md");
    let facts = block(&status_text, FACTS_BEGIN, FACTS_END);

    assert_eq!(field(&facts, "version"), env!("CARGO_PKG_VERSION"));
    assert_eq!(field(&facts, "spec_version"), "3");
    assert_eq!(field(&facts, "report_schema_version"), "2");
    for (key, expected) in [
        ("types", "11"),
        ("operations", "171"),
        ("diagnostic_codes", "23"),
        ("diagnostic_catalog", "23"),
        ("optimization_categories", "4"),
        ("optimization_reasons", "12"),
        ("optimization_catalog", "12"),
    ] {
        assert_eq!(field(&facts, key), expected, "счётчик {key} манифеста");
    }
    assert!(facts.contains("x86-64-v2, AVX, SSE4.2, AES-NI, PCLMULQDQ, POPCNT"));
    assert!(facts.contains("AVX2, FMA, BMI1, BMI2, AVX-512, VAES"));

    let (total, integration, unit) = live_counts();
    assert_eq!(
        field(&facts, "tests"),
        format!("{total} (integration: {integration}, unit: {unit})")
    );

    let root = repo();
    let tests_rs = count_glob(&root.join("tests"), ".rs");
    let examples = count_glob(&root.join("examples"), ".sl");
    let mut projects = 0;
    for entry in std::fs::read_dir(root.join("projects")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            projects += count_glob(&path, ".sl");
        }
    }
    let benchmarks = std::fs::read_dir(root.join("bench/vs_c"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with('b') && name.ends_with(".sl") && entry.path().is_file()
        })
        .count();
    let (src_files, src_loc) = src_facts();
    assert_eq!(field(&facts, "test_files"), tests_rs.to_string());
    assert_eq!(field(&facts, "examples"), examples.to_string());
    assert_eq!(field(&facts, "projects"), projects.to_string());
    assert_eq!(field(&facts, "benchmarks"), benchmarks.to_string());
    assert_eq!(field(&facts, "src_files"), src_files.to_string());
    assert_eq!(field(&facts, "src_loc"), src_loc.to_string());
}

#[test]
fn status_check_detects_stale_and_write_restores() {
    let dir = workdir("status");
    let original = read("STATUS.md");
    let copy = dir.join("STATUS.md");
    std::fs::write(&copy, &original).unwrap();

    // Порча числа в блоке facts → --check обязан упасть с кодом 1 и назвать поле.
    let corrupted = original.replacen("- types: 11", "- types: 99", 1);
    assert_ne!(corrupted, original, "в блоке facts нет поля types: 11");
    std::fs::write(&copy, &corrupted).unwrap();
    let out = run_status(&["--check"], Some(&copy));
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("types"), "stderr: {stderr}");
    assert!(stderr.contains("устарело"), "stderr: {stderr}");

    // --write восстанавливает блок facts и не трогает рукописный текст.
    let out = run_status(&["--write"], Some(&copy));
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let restored = std::fs::read_to_string(&copy).unwrap();
    assert_eq!(
        block(&restored, FACTS_BEGIN, FACTS_END),
        block(&original, FACTS_BEGIN, FACTS_END)
    );
    assert!(restored.starts_with(&original[..original.find(FACTS_BEGIN).unwrap()]));
    assert!(restored.ends_with(&original[original.find(BENCH_END).unwrap()..]));
    assert!(restored.contains("## Реализованные возможности"));
    assert!(restored.contains("## Ближайшие приоритеты"));

    // Блок facts после --write проходит --check.
    let out = run_status(&["--check"], Some(&copy));
    assert_eq!(out.status.code(), Some(0));

    // Блок bench: при наличии results.json восстанавливается побайтово весь файл
    // (как в локальном дереве); в чистом checkout без results.json он обязан
    // стать фиксированной строкой «замеры не собирались», а рукописный текст —
    // остаться прежним. Повторный --write идемпотентен в обоих случаях.
    let has_results = repo().join("bench/vs_c/results.json").is_file();
    if has_results {
        assert_eq!(restored, original);
    } else {
        assert!(block(&restored, BENCH_BEGIN, BENCH_END).contains("Замеры не собирались"));
    }
    let out = run_status(&["--write"], Some(&copy));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), restored);

    // --help: код 0 и упоминание --write/--check.
    let out = run_status(&["--help"], None);
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("--write"), "{help}");
    assert!(help.contains("--check"), "{help}");
}

#[test]
fn version_is_synchronized_everywhere() {
    let manifest = read("Cargo.toml");
    let mut in_package = false;
    let mut version = None;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(value) = trimmed.strip_prefix("version = \"") {
                version = Some(value.trim_end_matches('"').to_string());
                break;
            }
        }
    }
    let version = version.expect("в [package] Cargo.toml нет version");
    assert_eq!(env!("CARGO_PKG_VERSION"), version);

    // Cargo.lock: пакет sandyc с той же версией.
    let lock = read("Cargo.lock");
    let mut lock_version = None;
    let mut saw_name = false;
    for line in lock.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            if saw_name {
                break;
            }
            saw_name = false;
        }
        if trimmed == "name = \"sandyc\"" {
            saw_name = true;
        } else if saw_name {
            if let Some(value) = trimmed.strip_prefix("version = \"") {
                lock_version = Some(value.trim_end_matches('"').to_string());
                break;
            }
        }
    }
    assert_eq!(
        lock_version.as_deref(),
        Some(version.as_str()),
        "Cargo.lock"
    );

    // Справка -h/--help и заголовок README.
    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8(out.stdout).unwrap();
    let expected_help = format!("sandyc — компилятор SandyLang v{version} ");
    assert!(help.contains(&expected_help), "справка: {help}");
    let out = Command::new(BIN).arg("-h").output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), help);

    let readme = read("README.md");
    let header = format!("# SandyLang (`sandyc`) v{version}");
    assert_eq!(readme.lines().next(), Some(header.as_str()));

    // --dump-spec.compiler_version.
    let out = Command::new(BIN).arg("--dump-spec").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let spec = String::from_utf8(out.stdout).unwrap();
    assert!(
        spec.contains(&format!("\"compiler_version\":\"{version}\"")),
        "в --dump-spec нет compiler_version {version}"
    );

    // docs/ci.md не должен содержать устаревшую жёсткую версию.
    let ci = read("docs/ci.md");
    let bytes = ci.as_bytes();
    let needle = b"sandyc ";
    let mut index = 0;
    while let Some(found) = ci[index..].find(std::str::from_utf8(needle).unwrap()) {
        let start = index + found + needle.len();
        let tail = &bytes[start..];
        if tail.first().is_some_and(|byte| byte.is_ascii_digit()) {
            let end = tail
                .iter()
                .position(|byte| !(byte.is_ascii_digit() || *byte == b'.'))
                .unwrap_or(tail.len());
            let found_version = std::str::from_utf8(&tail[..end]).unwrap();
            if found_version.contains('.') {
                assert_eq!(
                    found_version, version,
                    "docs/ci.md содержит устаревшую версию {found_version}"
                );
            }
        }
        index = start;
    }
}

fn markdown_links(text: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("](") {
        rest = &rest[pos + 2..];
        if let Some(end) = rest.find(')') {
            let target = rest[..end].trim();
            if !target.is_empty()
                && !target.starts_with("http://")
                && !target.starts_with("https://")
                && !target.starts_with("mailto:")
                && !target.starts_with('#')
            {
                let path = target.split('#').next().unwrap();
                links.push(path.to_string());
            }
            rest = &rest[end + 1..];
        } else {
            break;
        }
    }
    links
}

#[test]
fn docs_links_and_historical_markers() {
    // AGENTS.md исправлен: нет ссылки на несуществующий RESULTS.md в корне
    // (ссылка на реальный bench/vs_c/RESULTS.md допустима) и лишней строки EOF.
    let agents = read("AGENTS.md");
    assert!(
        !agents.contains("`RESULTS.md`") && !agents.contains(" RESULTS.md"),
        "AGENTS.md ссылается на RESULTS.md в корне"
    );
    assert!(
        !agents.lines().any(|line| line.trim() == "EOF"),
        "в AGENTS.md осталась строка EOF"
    );
    assert!(agents.contains("docs/results.md"));

    // docs/README.md перечисляет новые документы.
    let docs_readme = read("docs/README.md");
    for needle in [
        "STATUS.md",
        "audit-stage-43.md",
        "repro/stage43",
        "ROADMAP.md",
    ] {
        assert!(docs_readme.contains(needle), "docs/README.md: нет {needle}");
    }
    assert!(docs_readme.contains("исторический") || docs_readme.contains("Исторический"));

    // Исторические документы помечены.
    let technical = read("docs/technical-audit.md");
    assert!(
        technical[..technical.len().min(600)].contains("исторический"),
        "docs/technical-audit.md не помечен историческим"
    );
    let results_old = read("bench/vs_c/RESULTS.md");
    assert!(
        results_old[..results_old.len().min(900)].contains("исторический"),
        "bench/vs_c/RESULTS.md не помечен историческим"
    );

    // Все относительные ссылки из README/docs README/STATUS существуют.
    for rel in ["README.md", "docs/README.md", "STATUS.md"] {
        let text = read(rel);
        let base = repo().join(rel).parent().unwrap().to_path_buf();
        for link in markdown_links(&text) {
            let target = base.join(&link);
            assert!(
                target.exists(),
                "{rel}: битая относительная ссылка {link} (нет {})",
                target.display()
            );
        }
    }

    // Счётчики README совпадают с живым числом тестов.
    let (total, integration, unit) = live_counts();
    let readme = read("README.md");
    for needle in [
        format!("**{total} тестами**"),
        format!("{integration} интеграционных"),
        format!("ещё {unit} — unit-теста"),
        format!("**{integration}** интеграционных + {unit} unit-тестов"),
        format!("# {total} теста: {integration} интеграционных"),
        format!("+ {unit} unit"),
        format!("и {total} тестами, включая {integration} проверок"),
    ] {
        assert!(readme.contains(&needle), "README.md: нет `{needle}`");
    }

    // CI включает шаг status.py --check.
    let ci = read("scripts/ci.sh");
    assert!(
        ci.contains("status.py --check"),
        "scripts/ci.sh не содержит шага status.py --check"
    );
}

#[test]
fn stage45_docs_and_roadmap_closed() {
    let stage = read("docs/plans/stage-45.md");
    assert!(
        stage.contains("Статус: **завершён"),
        "stage-45.md: статус не «завершён»"
    );

    let plans = read("docs/plans/README.md");
    let row = plans
        .lines()
        .find(|line| line.contains("[45](stage-45.md)"))
        .expect("docs/plans/README.md: нет строки этапа 45");
    assert!(row.contains("Завершён"), "строка этапа 45: {row}");

    let roadmap = read("docs/plans/ROADMAP.md");
    let start = roadmap
        .find("### Этап 45.")
        .expect("ROADMAP.md: нет раздела этапа 45");
    let tail = &roadmap[start..];
    let end = tail.find("\n## 3.").expect("ROADMAP.md: нет раздела §3");
    let section = &tail[..end];
    assert!(
        !section.contains("- [ ]"),
        "в этапе 45 ROADMAP остались незакрытые пункты"
    );
    assert!(
        section.matches("- [x]").count() >= 5,
        "в этапе 45 ROADMAP меньше 5 закрытых пунктов"
    );
    assert!(section.contains("Итог этапа"), "в этапе 45 нет итога");
    assert!(
        roadmap.contains("Первый следующий этап: **46**"),
        "ROADMAP: не обновлена строка «Первый следующий этап»"
    );

    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 45"),
        "docs/results.md: нет раздела этапа 45"
    );

    let audit = read("docs/audit-stage-36.md");
    assert!(
        audit.contains("| A36-09 | Закрыто в этапе 45 |"),
        "docs/audit-stage-36.md: A36-09 не закрыт"
    );
}
