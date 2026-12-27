//! Этап 53: документация `docs/ai/*`, компактный промпт и итоговая приёмка.
//!
//! Проверяет каталог ARCH.md §11, побайтовое совпадение `language-spec.json`/
//! `capabilities.json` с `--dump-spec`/`--dump-capabilities`, дрейф через
//! `scripts/ai-docs.py --check`, исполняемость всех `docs/ai/examples` по
//! манифесту, согласованность документации и компактного промпта с
//! `AGENTS.md`, сквозной сценарий ARCH.md §18 (discover → context → check →
//! диагностика/исправление → compile → verify → explain), opt-in и
//! детерминизм AI-функций, закрытие этапа и релиз v3.1.0.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Object(BTreeMap<String, Json>),
    Array(Vec<Json>),
    String(String),
    Number(f64),
    Bool(bool),
    Null,
}

impl Json {
    fn get(&self, key: &str) -> &Json {
        match self {
            Json::Object(fields) => fields
                .get(key)
                .unwrap_or_else(|| panic!("нет ключа {key} в {fields:?}")),
            _ => panic!("ожидался JSON-объект (ключ {key})"),
        }
    }

    fn keys(&self) -> Vec<&str> {
        match self {
            Json::Object(fields) => fields.keys().map(String::as_str).collect(),
            _ => panic!("ожидался JSON-объект"),
        }
    }

    fn string(&self) -> &str {
        match self {
            Json::String(value) => value,
            _ => panic!("ожидалась JSON-строка: {self:?}"),
        }
    }

    fn array(&self) -> &[Json] {
        match self {
            Json::Array(values) => values,
            _ => panic!("ожидался JSON-массив: {self:?}"),
        }
    }

    fn number(&self) -> u64 {
        match self {
            Json::Number(value) => *value as u64,
            _ => panic!("ожидалось число: {self:?}"),
        }
    }

    fn int(&self) -> i64 {
        match self {
            Json::Number(value) => *value as i64,
            _ => panic!("ожидалось число: {self:?}"),
        }
    }

    fn bool(&self) -> bool {
        match self {
            Json::Bool(value) => *value,
            _ => panic!("ожидалось true/false: {self:?}"),
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Json {
        let value = self.value();
        self.ws();
        assert_eq!(
            self.pos,
            self.bytes.len(),
            "хвост после JSON: {:?}",
            String::from_utf8_lossy(&self.bytes[self.pos..])
        );
        value
    }

    fn ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Json {
        self.ws();
        match self.bytes.get(self.pos) {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Json::String(self.string()),
            Some(b't') => {
                self.literal("true");
                Json::Bool(true)
            }
            Some(b'f') => {
                self.literal("false");
                Json::Bool(false)
            }
            Some(b'n') => {
                self.literal("null");
                Json::Null
            }
            Some(_) => self.number(),
            None => panic!("неожиданный конец JSON"),
        }
    }

    fn literal(&mut self, text: &str) {
        assert!(
            self.bytes[self.pos..].starts_with(text.as_bytes()),
            "ожидалось {text} на позиции {}",
            self.pos
        );
        self.pos += text.len();
    }

    fn object(&mut self) -> Json {
        self.pos += 1;
        let mut fields = BTreeMap::new();
        loop {
            self.ws();
            if self.bytes.get(self.pos) == Some(&b'}') {
                self.pos += 1;
                return Json::Object(fields);
            }
            let key = self.string();
            self.ws();
            assert_eq!(self.bytes.get(self.pos), Some(&b':'), "нет `:` после ключа");
            self.pos += 1;
            let value = self.value();
            fields.insert(key, value);
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Json::Object(fields);
                }
                other => panic!("ожидалась `,` или `}}`, получено {other:?}"),
            }
        }
    }

    fn array(&mut self) -> Json {
        self.pos += 1;
        let mut values = Vec::new();
        loop {
            self.ws();
            if self.bytes.get(self.pos) == Some(&b']') {
                self.pos += 1;
                return Json::Array(values);
            }
            values.push(self.value());
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Json::Array(values);
                }
                other => panic!("ожидалась `,` или `]`, получено {other:?}"),
            }
        }
    }

    fn string(&mut self) -> String {
        assert_eq!(self.bytes.get(self.pos), Some(&b'"'), "ожидалась строка");
        self.pos += 1;
        let mut out = String::new();
        loop {
            let ch = *self.bytes.get(self.pos).expect("обрыв строки JSON");
            self.pos += 1;
            match ch {
                b'"' => return out,
                b'\\' => {
                    let escaped = *self.bytes.get(self.pos).expect("обрыв escape");
                    self.pos += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'u' => {
                            let hex =
                                std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).unwrap();
                            self.pos += 4;
                            let code = u32::from_str_radix(hex, 16).unwrap();
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        other => panic!("неизвестный escape \\{}", other as char),
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    let len = if ch < 0x80 {
                        1
                    } else if ch >> 5 == 0b110 {
                        2
                    } else if ch >> 4 == 0b1110 {
                        3
                    } else {
                        4
                    };
                    self.pos = start + len;
                    out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).expect("UTF-8"));
                }
            }
        }
    }

    fn number(&mut self) -> Json {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let ch = self.bytes[self.pos];
            if ch.is_ascii_digit() || matches!(ch, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).expect("число");
        Json::Number(
            text.parse::<f64>()
                .unwrap_or_else(|_| panic!("число: {text}")),
        )
    }
}

fn parse_json(text: &str) -> Json {
    Parser::new(text.trim_end_matches('\n')).parse()
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s53_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("sandyc не запустился")
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}

fn copy_example(dir: &Path, name: &str) -> PathBuf {
    let src = repo().join("docs/ai/examples").join(name);
    let dst = dir.join(name);
    std::fs::copy(&src, &dst).unwrap_or_else(|_| panic!("не скопирован {}", src.display()));
    dst
}

fn json_out(out: &Output) -> Json {
    assert!(
        out.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&String::from_utf8(out.stdout.clone()).unwrap())
}

// ---------- 1. каталог docs/ai полон, JSON совпадает с компилятором ----------

#[test]
fn ai_catalog_complete() {
    let dir = repo().join("docs/ai");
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
        let path = dir.join(name);
        let meta = std::fs::metadata(&path).unwrap_or_else(|_| panic!("нет docs/ai/{name}"));
        assert!(meta.len() > 0, "docs/ai/{name} пуст");
    }

    let readme = read("docs/ai/README.md");
    for name in [
        "language-overview.md",
        "language-spec.json",
        "capabilities.json",
        "generation-guide.md",
        "diagnostics.md",
        "verification.md",
        "optimization.md",
        "agent-integration.md",
        "examples/README.md",
    ] {
        assert!(
            readme.contains(name),
            "docs/ai/README.md не ссылается на {name}"
        );
    }

    // language-spec.json и capabilities.json — побайтовые копии вывода.
    let spec_out = run(&repo(), &["--dump-spec"]);
    assert_eq!(spec_out.status.code(), Some(0));
    assert!(spec_out.stderr.is_empty());
    let spec_file = std::fs::read(dir.join("language-spec.json")).unwrap();
    assert_eq!(
        spec_file, spec_out.stdout,
        "language-spec.json != --dump-spec"
    );
    let caps_out = run(&repo(), &["--dump-capabilities"]);
    assert_eq!(caps_out.status.code(), Some(0));
    let caps_file = std::fs::read(dir.join("capabilities.json")).unwrap();
    assert_eq!(
        caps_file, caps_out.stdout,
        "capabilities.json != --dump-capabilities"
    );

    let spec = parse_json(&String::from_utf8(spec_out.stdout).unwrap());
    assert_eq!(spec.get("spec_version").number(), 5);
    assert_eq!(spec.get("report_schema_version").number(), 3);
    assert_eq!(
        spec.get("compiler_version").string(),
        env!("CARGO_PKG_VERSION")
    );
    let caps = spec.get("capabilities");
    assert_eq!(caps.keys().len(), 19);
    assert!(
        caps.get("docs_ai").bool(),
        "capabilities.docs_ai должен быть true"
    );
    assert!(caps.get("mcp").bool());
    assert!(
        spec.get("unsupported")
            .get("ai_commands")
            .array()
            .is_empty()
    );

    // В docs/ai/examples лежат только исходники/документация, без артефактов.
    for entry in std::fs::read_dir(dir.join("examples")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            name.ends_with(".sl") || name.ends_with(".md") || name == "manifest.json",
            "лишний файл в docs/ai/examples: {name}"
        );
    }
}

// ---------- 2. генератор детектит дрейф JSON ----------

#[test]
fn ai_docs_generator_detects_drift() {
    let root = repo();
    let out = Command::new("python3")
        .current_dir(&root)
        .args(["scripts/ai-docs.py", "--check", "--sandyc", BIN])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "ai-docs --check: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ai-docs: OK"));

    let dir = workdir("docs-copy");
    copy_dir(&root.join("docs/ai"), &dir);
    // Ломаем language-spec.json: детектор обязан вернуть 1 и назвать файл.
    std::fs::write(dir.join("language-spec.json"), b"{}\n").unwrap();
    let args = [
        "scripts/ai-docs.py",
        "--check",
        "--sandyc",
        BIN,
        "--docs-dir",
        dir.to_str().unwrap(),
    ];
    let out = Command::new("python3")
        .current_dir(&root)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("language-spec.json устарел"), "{err}");

    // --write восстанавливает файл, --check снова 0.
    let args = [
        "scripts/ai-docs.py",
        "--write",
        "--sandyc",
        BIN,
        "--docs-dir",
        dir.to_str().unwrap(),
    ];
    let out = Command::new("python3")
        .current_dir(&root)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let args = [
        "scripts/ai-docs.py",
        "--check",
        "--sandyc",
        BIN,
        "--docs-dir",
        dir.to_str().unwrap(),
    ];
    let out = Command::new("python3")
        .current_dir(&root)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Отсутствующий файл каталога — ошибка с именем файла.
    std::fs::remove_file(dir.join("README.md")).unwrap();
    let out = Command::new("python3")
        .current_dir(&root)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("нет файла README.md"));
}

// ---------- 3. все примеры docs/ai/examples исполняемы ----------

#[test]
fn ai_examples_all_execute() {
    let manifest_text = read("docs/ai/examples/manifest.json");
    let manifest = parse_json(&manifest_text);
    let correct = manifest.get("correct").array();
    let invalid = manifest.get("invalid").array();
    assert!(correct.len() >= 7, "корректных примеров: {}", correct.len());
    assert!(
        invalid.len() >= 4,
        "некорректных примеров: {}",
        invalid.len()
    );

    for (i, item) in correct.iter().enumerate() {
        let name = item.get("file").string();
        let expected_code = item.get("exit_code").int();
        let expected_stdout = item.get("stdout").string();
        let dir = workdir(&format!("ok{i}"));
        copy_example(&dir, name);
        let out = run(&dir, &["--llm", name]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{name}: stderr не пуст");
        let report = json_out(&out);
        assert_eq!(report.get("status").string(), "ok", "{name}");
        assert_eq!(report.get("schema_version").number(), 3, "{name}");
        let bin = dir.join(name.trim_end_matches(".sl"));
        assert!(bin.is_file(), "{name}: ELF {} не создан", bin.display());
        let run_out = Command::new(&bin).output().unwrap();
        assert_eq!(
            run_out.status.code(),
            Some(expected_code as i32),
            "{name}: код возврата"
        );
        assert_eq!(
            String::from_utf8_lossy(&run_out.stdout),
            expected_stdout,
            "{name}: stdout"
        );
    }

    for (i, item) in invalid.iter().enumerate() {
        let name = item.get("file").string();
        let expected_code = item.get("code").string();
        let dir = workdir(&format!("bad{i}"));
        copy_example(&dir, name);
        let out = run(&dir, &["--llm", "--check", name]);
        assert_ne!(out.status.code(), Some(0), "{name}: ожидалась ошибка");
        assert!(out.stderr.is_empty(), "{name}: stderr не пуст");
        let report = json_out(&out);
        assert_eq!(report.get("status").string(), "error", "{name}");
        let diags = report.get("diagnostics").array();
        assert!(!diags.is_empty(), "{name}: нет диагностик");
        assert_eq!(
            diags[0].get("code").string(),
            expected_code,
            "{name}: ожидался {expected_code}"
        );
    }
}

// ---------- 4. документация согласована с компилятором ----------

#[test]
fn ai_docs_match_compiler() {
    let spec = json_out(&run(&repo(), &["--dump-spec"]));
    let codes: Vec<&str> = spec
        .get("diagnostic_codes")
        .array()
        .iter()
        .map(Json::string)
        .collect();
    assert_eq!(codes.len(), 22);
    let diagnostics = read("docs/ai/diagnostics.md");
    for code in &codes {
        assert!(
            diagnostics.contains(code),
            "docs/ai/diagnostics.md не упоминает {code}"
        );
    }

    let manifest = parse_json(&read("docs/ai/examples/manifest.json"));
    let guide = read("docs/ai/generation-guide.md");
    let ex_readme = read("docs/ai/examples/README.md");
    for item in manifest
        .get("correct")
        .array()
        .iter()
        .chain(manifest.get("invalid").array().iter())
    {
        let name = item.get("file").string();
        assert!(
            guide.contains(name),
            "generation-guide.md не упоминает {name}"
        );
        assert!(
            ex_readme.contains(name),
            "examples/README.md не упоминает {name}"
        );
    }

    let caps = read("docs/ai/capabilities.json");
    for needle in [
        "\"kind\":\"capabilities\"",
        "\"schema_version\":1",
        "\"docs_ai\":true",
        "\"mcp\":true",
        "\"verify\":true",
        "\"explain\":true",
    ] {
        assert!(caps.contains(needle), "capabilities.json без {needle}");
    }
    let overview = read("docs/ai/language-overview.md");
    for needle in [
        "--dump-spec",
        "--dump-capabilities",
        "схема",
        "vec8f",
        "E_SEMA_",
    ] {
        assert!(
            overview.contains(needle),
            "language-overview.md без {needle}"
        );
    }
    let verification = read("docs/ai/verification.md");
    for needle in [
        "full_equivalence",
        "--allow-exec",
        "verified",
        "denied",
        "slref",
        "sldiff",
    ] {
        assert!(
            verification.contains(needle),
            "verification.md без {needle}"
        );
    }
    let optimization = read("docs/ai/optimization.md");
    for needle in [
        "--llm --explain",
        "--llm --opt-report",
        "possible_alias",
        "7",
    ] {
        assert!(
            optimization.contains(needle),
            "optimization.md без {needle}"
        );
    }
}

// ---------- 5. компактный промпт и AGENTS.md ----------

#[test]
fn compact_prompt_and_agents_consistent() {
    let readme = read("docs/ai/README.md");
    assert!(
        readme.contains("## Системный промпт для агента"),
        "в docs/ai/README.md нет компактного системного промпта"
    );
    let start = readme.find("## Системный промпт для агента").unwrap();
    let prompt = &readme[start..];
    for needle in [
        "dump_spec",
        "context",
        "check",
        "compile",
        "verify",
        "explain",
        "--dump-spec",
        "docs/ai/generation-guide.md",
        "SPEC.md",
    ] {
        assert!(prompt.contains(needle), "промпт без {needle}");
    }
    assert!(prompt.contains("SIGILL") || prompt.contains("AVX2"));

    let agents = read("AGENTS.md");
    assert!(
        agents.contains("docs/ai/README.md"),
        "AGENTS.md без ссылки на docs/ai/README.md"
    );
    assert!(
        agents.contains("docs/ai/generation-guide.md"),
        "AGENTS.md без ссылки на generation-guide.md"
    );
    assert!(
        !agents.contains("в компиляторе не реализованы"),
        "AGENTS.md содержит устаревшее «не реализованы»"
    );
    assert!(
        agents.contains("--llm --verify"),
        "AGENTS.md без сценария verify"
    );
    assert!(agents.contains("docs/results.md"));
    assert!(!agents.contains("`RESULTS.md`") && !agents.contains(" RESULTS.md"));

    // Документация не содержит нереализованных обещаний/устаревших значений.
    for rel in [
        "README.md",
        "STATUS.md",
        "SPEC.md",
        "docs/README.md",
        "docs/ci.md",
        "docs/ai/README.md",
        "docs/ai/language-overview.md",
        "docs/ai/generation-guide.md",
        "docs/ai/diagnostics.md",
        "docs/ai/verification.md",
        "docs/ai/optimization.md",
        "docs/ai/agent-integration.md",
    ] {
        let text = read(rel);
        for stale in ["\"docs_ai\":false", "docs_ai: false"] {
            assert!(!text.contains(stale), "{rel} содержит устаревшее «{stale}»");
        }
        if rel.starts_with("docs/") {
            assert!(
                !text.contains("docs/ai/* (этап 53)"),
                "{rel} содержит устаревшее «docs/ai/* (этап 53)»"
            );
            assert!(
                !text.contains("каталог `docs/ai/*` не создан"),
                "{rel} содержит устаревшее «каталог docs/ai/* не создан»"
            );
        }
    }
}

// ---------- 6. сквозной сценарий ARCH.md §18 (CLI) ----------

#[test]
fn acceptance_scenario_arch18_cli() {
    let dir = workdir("acceptance");

    // 1. discover capabilities
    let caps_out = run(&repo(), &["--dump-capabilities"]);
    assert_eq!(caps_out.status.code(), Some(0));
    let caps = json_out(&caps_out);
    assert_eq!(caps.get("schema_version").number(), 1);
    assert_eq!(caps.get("kind").string(), "capabilities");
    let c = caps.get("capabilities");
    for key in ["context", "verify", "explain", "mcp", "docs_ai"] {
        assert!(c.get(key).bool(), "capabilities.{key}");
    }
    let spec = json_out(&run(&repo(), &["--dump-spec"]));
    assert_eq!(spec.get("spec_version").number(), 5);
    assert!(!spec.get("operations").array().is_empty());

    // 2. context (без файла — глобальный срез под бюджет)
    let ctx_out = run(&repo(), &["--llm", "--context", "--token-budget", "8000"]);
    assert_eq!(ctx_out.status.code(), Some(0));
    let ctx = json_out(&ctx_out);
    assert_eq!(ctx.get("schema_version").number(), 1);
    assert_eq!(ctx.get("kind").string(), "context");
    assert_eq!(ctx.get("status").string(), "ok");
    assert!(ctx.get("estimated_tokens").number() <= 8000 as u64);
    let sections = ctx.get("context");
    assert!(matches!(sections.get("grammar"), Json::Object(_)));
    assert!(matches!(sections.get("types"), Json::Array(_)));

    // 3. агент пишет первую версию программы — с ошибкой (нет закрывающей скобки).
    let bad = "(fn _start () void\n  (let (i i64) 0)\n  (let (sum i64) 0)\n  (while (i64.lt i 10)\n    (set sum (i64.add sum i))\n    (set i (i64.add i 1)))\n  (sys.exit sum)\n";
    let prog = dir.join("prog.sl");
    std::fs::write(&prog, bad).unwrap();

    // 4. validation -> структурированные диагностики
    let chk = run(&dir, &["--llm", "--check", "prog.sl"]);
    assert_eq!(chk.status.code(), Some(1), "ожидалась ошибка синтаксиса");
    assert!(chk.stderr.is_empty());
    let report = json_out(&chk);
    assert_eq!(report.get("schema_version").number(), 3);
    assert_eq!(report.get("status").string(), "error");
    let diags = report.get("diagnostics").array();
    assert!(!diags.is_empty());
    let d0 = &diags[0];
    assert_eq!(d0.get("code").string(), "E_PARSE_UNEXPECTED_TOKEN");
    assert_eq!(d0.get("severity").string(), "error");
    assert_eq!(d0.get("stage").string(), "parse");
    assert!(!d0.get("details").keys().is_empty());
    assert!(d0.get("span").get("line").number() >= 1);
    assert!(!d0.get("recommendation").string().is_empty());
    let _ = d0.get("suggestions").array();

    // 5. исправление по диагностике и повторная проверка
    let fixed = format!("{bad})\n");
    std::fs::write(&prog, &fixed).unwrap();
    let chk = run(&dir, &["--llm", "--check", "prog.sl"]);
    assert_eq!(chk.status.code(), Some(0));
    let report = json_out(&chk);
    assert_eq!(report.get("status").string(), "ok");
    assert!(report.get("diagnostics").array().is_empty());

    // 6. compile ELF
    let comp = run(&dir, &["--llm", "prog.sl"]);
    assert_eq!(
        comp.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&comp.stdout)
    );
    let report = json_out(&comp);
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("artifact").string(), "prog");
    let bin = dir.join("prog");
    assert!(bin.is_file());
    let native = Command::new(&bin).output().unwrap();
    assert_eq!(native.status.code(), Some(45), "сумма 0..9");

    // 7. verify against model (без --allow-exec -> denied, с ним -> verified)
    let denied = run(&dir, &["prog.sl", "--llm", "--verify"]);
    assert_eq!(denied.status.code(), Some(1));
    let denied_json = json_out(&denied);
    assert_eq!(denied_json.get("status").string(), "denied");
    assert!(!denied_json.get("policy").get("execute").bool());

    let ver = run(&dir, &["prog.sl", "--llm", "--verify", "--allow-exec"]);
    assert_eq!(ver.status.code(), Some(0));
    let ver_json = json_out(&ver);
    assert_eq!(ver_json.get("schema_version").number(), 1);
    assert_eq!(ver_json.get("kind").string(), "verification");
    assert_eq!(ver_json.get("status").string(), "verified");
    assert!(ver_json.get("reason").is_null());
    assert!(ver_json.get("policy").get("execute").bool());
    let cmp = ver_json.get("comparison");
    assert!(!cmp.get("full_equivalence").bool());
    assert_eq!(ver_json.get("native").get("exit_code").int(), 45);
    assert_eq!(ver_json.get("model").get("exit_code").int(), 45);
    assert!(ver_json.get("diagnostics").array().is_empty());

    // 8. explain оптимизаций
    let ex = run(&dir, &["prog.sl", "--llm", "--explain"]);
    assert_eq!(ex.status.code(), Some(0));
    let ex_json = json_out(&ex);
    assert_eq!(ex_json.get("schema_version").number(), 1);
    assert_eq!(ex_json.get("kind").string(), "explain");
    assert_eq!(ex_json.get("status").string(), "ok");
    assert_eq!(ex_json.get("scope").string(), "file");
    let summary = ex_json.get("summary");
    assert_eq!(
        summary.get("candidates").number() as usize,
        ex_json.get("candidates").array().len()
    );
    let passes = ex_json.get("passes").array();
    let ids: Vec<&str> = passes.iter().map(|p| p.get("id").string()).collect();
    assert_eq!(
        ids,
        vec![
            "inline",
            "commutative_canonicalization",
            "mul_add_fusion",
            "left_spine_coalescing",
            "select_diamond",
            "loop_invariant_hoisting",
            "latch_increment_deferral",
            "constant_folding",
            "algebraic_simplification",
            "copy_propagation",
            "dead_code_elimination"
        ]
    );
    for p in passes {
        assert_eq!(
            p.get("applied").number() as usize,
            p.get("sites").array().len(),
            "pass {}",
            p.get("id").string()
        );
    }

    // 9. итоговая проверенная программа: check ok + verify verified
    let final_check = json_out(&run(&dir, &["--llm", "--check", "prog.sl"]));
    assert_eq!(final_check.get("status").string(), "ok");
    assert_eq!(std::fs::read_to_string(&prog).unwrap(), fixed);
}

// ---------- 7. AI-функции opt-in, детерминизм, отсутствие артефактов ----------

#[test]
fn ai_functions_are_opt_in() {
    // Обычная сборка без AI-флагов: stdout пуст, ELF работает.
    let dir = workdir("plain");
    copy_example(&dir, "01_exit42.sl");
    let out = run(&dir, &["01_exit42.sl"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "01_exit42",
        "обычная сборка печатает путь артефакта, не JSON"
    );
    assert!(out.stderr.is_empty());
    let bin = dir.join("01_exit42");
    assert_eq!(Command::new(&bin).output().unwrap().status.code(), Some(42));

    // --dump-spec детерминирован (два процесса — одинаковые байты).
    let a = run(&repo(), &["--dump-spec"]);
    let b = run(&repo(), &["--dump-spec"]);
    assert_eq!(a.stdout, b.stdout, "--dump-spec недетерминирован");

    // Два прогона компиляции в разных каталогах дают одинаковый .asm.
    let dirs = [workdir("det-a"), workdir("det-b")];
    for d in &dirs {
        copy_example(d, "02_loop_sum.sl");
        assert_eq!(run(d, &["02_loop_sum.sl"]).status.code(), Some(0));
    }
    let asm_a = std::fs::read(dirs[0].join("02_loop_sum.asm")).unwrap();
    let asm_b = std::fs::read(dirs[1].join("02_loop_sum.asm")).unwrap();
    assert_eq!(asm_a, asm_b, ".asm недетерминирован между каталогами");

    // AI-команды не оставляют артефактов в каталоге исходника.
    for args in [
        vec!["--llm", "--check", "01_exit42.sl"],
        vec!["--llm", "--context", "01_exit42.sl"],
        vec!["--llm", "--verify", "01_exit42.sl"],
        vec!["--llm", "--explain", "01_exit42.sl"],
        vec!["--llm", "--opt-report", "01_exit42.sl"],
    ] {
        let d = workdir(&format!(
            "noart-{}",
            args[1].trim_start_matches('-').replace('-', "")
        ));
        copy_example(&d, "01_exit42.sl");
        let out = run(&d, &args);
        assert!(
            matches!(out.status.code(), Some(0) | Some(1)),
            "{}: код {:?}",
            args.join(" "),
            out.status.code()
        );
        let mut names: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["01_exit42.sl".to_string()],
            "{} создал артефакты: {names:?}",
            args.join(" ")
        );
    }
}

// ---------- 8. закрытие этапа 53 в документации ----------

#[test]
fn stage_closed_in_docs() {
    let stage = read("docs/plans/stage-53.md");
    assert!(stage.contains("Статус: **завершён"), "stage-53.md: статус");
    assert!(stage.contains("## Результат этапа"));
    assert!(stage.contains("51f4744b"), "stage-53.md: нет нового sha256");

    let plans = read("docs/plans/README.md");
    let row = plans
        .lines()
        .find(|line| line.contains("[53](stage-53.md)"))
        .expect("docs/plans/README.md: нет строки 53");
    assert!(row.contains("Завершён 26.12.2026"), "{row}");

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    assert!(
        roadmap.contains("Первый следующий этап: **54** (эргономика разработки"),
        "ROADMAP-AI: следующий этап не 54"
    );
    assert!(
        roadmap.contains("этап 53 завершён 26.12.2026"),
        "ROADMAP-AI: нет статуса завершения этапа 53"
    );
    let start = roadmap
        .find("### Этап 53.")
        .expect("ROADMAP-AI: нет этапа 53");
    let end = roadmap[start..]
        .find("### Этап 54.")
        .map(|i| start + i)
        .expect("ROADMAP-AI: нет этапа 54");
    let section = &roadmap[start..end];
    assert!(!section.contains("- [ ]"), "в этапе 53 остались пункты");
    assert!(
        section.matches("- [x]").count() >= 6,
        "этап 53: закрыто меньше 6 пунктов"
    );
    assert!(section.contains("(завершён 26.12.2026"));
    assert!(section.contains("51f4744b"));

    let results = read("docs/results.md");
    assert!(results.contains("## Этап 53 — завершён 26.12.2026"));
    assert!(results.contains("51f4744b"));
    assert!(results.contains("v3.1.0"));

    let readme = read("README.md");
    assert!(
        readme.contains("Этап 53 завершён"),
        "README.md: нет закрытия этапа 53"
    );
    let status = read("STATUS.md");
    assert!(
        status.contains("Этап 53 завершён"),
        "STATUS.md: нет закрытия этапа 53"
    );
    let docs = read("docs/README.md");
    assert!(
        docs.contains("этапы 46–53 завершены"),
        "docs/README.md: нет статуса этапов 46–53"
    );
    assert!(
        docs.contains("ai/README.md"),
        "docs/README.md без ссылки на ai/README.md"
    );
    let ci = read("docs/ci.md");
    assert!(
        ci.contains("AI-документация"),
        "docs/ci.md: нет шага AI-документации"
    );
    assert!(
        ci.contains("этап 53 завершён"),
        "docs/ci.md: нет статуса этапа 53"
    );

    let audit = read("docs/audit-stage-46.md");
    assert!(
        audit.contains("A46-08")
            && (audit.contains("закрыт в этапе 53") || audit.contains("Закрыт в этапе 53")),
        "docs/audit-stage-46.md: A46-08 не закрыт"
    );
}

// ---------- 9. релиз v3.1.0 ----------

#[test]
fn release_version_is_v3_1_0() {
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(version, "3.1.0");
    assert!(read("Cargo.toml").contains("version = \"3.1.0\""));
    assert!(read("Cargo.lock").contains("name = \"sandyc\"\nversion = \"3.1.0\""));

    let help = run(&repo(), &["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&help.stdout).contains(&format!("SandyLang v{version}")),
        "справка без версии"
    );
    let spec = read("docs/ai/language-spec.json");
    assert!(spec.contains(&format!("\"compiler_version\":\"{version}\"")));

    let mcp = Command::new("python3")
        .current_dir(&repo())
        .args(["mcp/sandy-mcp", "--version"])
        .output()
        .unwrap();
    assert_eq!(mcp.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&mcp.stdout),
        format!("sandy-mcp {version}\n")
    );
    assert!(
        read("docs/ai/agent-integration.md").contains(&format!("`sandy-mcp {version}`")),
        "agent-integration.md: нет версии sandy-mcp"
    );
}
