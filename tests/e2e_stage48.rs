//! Этап 48: контекстная помощь для LLM (`--context`, `--dump-capabilities`).
//!
//! Проверяет схему v1, детерминизм, согласованность с `--dump-spec` схемы 3,
//! локальный анализ реальных программ, бюджет токенов и усечение, исполняемость
//! встроенных примеров, конфликты CLI и справку, закрытие этапа в документации.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::sema::BUILTIN_OPS;
use sandyc::spec::{REPORT_SCHEMA_VERSION, SPEC_VERSION};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

const SECTION_ORDER: &[&str] = &[
    "target",
    "limits",
    "grammar",
    "types",
    "rules",
    "memory",
    "vectorization",
    "unsupported",
    "diagnostics_catalog",
    "operations",
    "examples",
    "source",
];

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Object(BTreeMap<String, Json>),
    Array(Vec<Json>),
    String(String),
    Number(u64),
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

    fn has(&self, key: &str) -> bool {
        match self {
            Json::Object(fields) => fields.contains_key(key),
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
            Json::Number(value) => *value,
            _ => panic!("ожидалось JSON-число: {self:?}"),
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

    fn strings(&self) -> Vec<&str> {
        self.array().iter().map(Json::string).collect()
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Json {
        let value = self.value();
        self.ws();
        assert_eq!(self.pos, self.bytes.len(), "хвост после JSON");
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
            Some(b'0'..=b'9') => self.number(),
            Some(b't') => {
                self.literal(b"true");
                Json::Bool(true)
            }
            Some(b'f') => {
                self.literal(b"false");
                Json::Bool(false)
            }
            Some(b'n') => {
                self.literal(b"null");
                Json::Null
            }
            other => panic!("неверный JSON на позиции {}: {other:?}", self.pos),
        }
    }

    fn literal(&mut self, expected: &[u8]) {
        assert!(self.bytes[self.pos..].starts_with(expected));
        self.pos += expected.len();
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
            assert_eq!(self.bytes.get(self.pos), Some(&b':'));
            self.pos += 1;
            fields.insert(key, self.value());
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Json::Object(fields);
                }
                other => panic!("ожидались `,` или `}}`: {other:?}"),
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
                other => panic!("ожидались `,` или `]`: {other:?}"),
            }
        }
    }

    fn string(&mut self) -> String {
        assert_eq!(self.bytes.get(self.pos), Some(&b'"'));
        self.pos += 1;
        let mut out = String::new();
        loop {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            match byte {
                b'"' => return out,
                b'\\' => {
                    let escape = self.bytes[self.pos];
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex =
                                std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).unwrap();
                            let value = u32::from_str_radix(hex, 16).unwrap();
                            out.push(char::from_u32(value).unwrap());
                            self.pos += 4;
                        }
                        _ => panic!("неизвестный JSON escape"),
                    }
                }
                byte if byte < 0x80 => out.push(byte as char),
                _ => {
                    self.pos -= 1;
                    let tail = std::str::from_utf8(&self.bytes[self.pos..]).unwrap();
                    let ch = tail.chars().next().unwrap();
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn number(&mut self) -> Json {
        let start = self.pos;
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_digit())
        {
            self.pos += 1;
        }
        Json::Number(
            std::str::from_utf8(&self.bytes[start..self.pos])
                .unwrap()
                .parse()
                .unwrap(),
        )
    }
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s48_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn invoke(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("компилятор не запустился")
}

fn parse_json(out: &Output) -> (Json, String) {
    let text = String::from_utf8(out.stdout.clone()).expect("stdout не UTF-8");
    let json = JsonParser::new(text.trim()).parse();
    (json, text)
}

fn parse_ok(dir: &Path, args: &[&str]) -> (Json, String) {
    let out = invoke(dir, args);
    assert_eq!(
        out.status.code(),
        Some(0),
        "аргументы {args:?}: код {:?}, stdout: {}, stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{args:?}: stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&out)
}

fn assert_in_order(text: &str, needles: &[&str]) {
    let mut index = 0;
    for needle in needles {
        let found = text[index..]
            .find(needle)
            .unwrap_or_else(|| panic!("нет `{needle}` после позиции {index} в {text}"));
        index += found + needle.len();
    }
}

fn write(dir: &Path, name: &str, src: &str) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(&file, src).unwrap();
    file
}

fn op_names(json: &Json) -> Vec<&str> {
    json.get("operations")
        .array()
        .iter()
        .map(|op| op.get("name").string())
        .collect()
}

#[test]
fn context_global_schema_and_determinism() {
    let dir = workdir("global");
    let (json, first) = parse_ok(&dir, &["--llm", "--context"]);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "--context создал файлы"
    );
    let (_, again) = parse_ok(&dir, &["--llm", "--context"]);
    assert_eq!(again, first, "--context недетерминирован");

    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("kind").string(), "context");
    assert_eq!(
        json.get("spec_version").number(),
        u64::from(SPEC_VERSION),
        "context ссылается на схему манифеста"
    );
    assert_eq!(
        json.get("compiler_version").string(),
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(json.get("status").string(), "ok");
    assert_eq!(json.get("scope").string(), "global");
    assert!(json.get("file").is_null());
    assert_eq!(json.get("token_budget").number(), 4000);
    assert!(json.get("estimated_tokens").number() <= 4000);
    assert!(json.get("diagnostics").array().is_empty());

    // Фиксированный порядок полей верхнего уровня и разделов context.
    assert_in_order(
        &first,
        &[
            "\"schema_version\":1",
            "\"kind\":\"context\"",
            "\"spec_version\":4",
            "\"compiler_version\":\"",
            "\"status\":\"ok\"",
            "\"scope\":\"global\"",
            "\"file\":null",
            "\"token_budget\":4000",
            "\"estimated_tokens\":",
            "\"truncated\":",
            "\"truncated_sections\":[",
            "\"context\":{\"target\":",
            "\"limits\":",
            "\"grammar\":",
            "\"types\":[",
            "\"rules\":{",
            "\"memory\":{",
            "\"vectorization\":{",
            "\"unsupported\":{",
            "\"diagnostics_catalog\":[",
            "\"operations\":[",
            "\"examples\":[",
            "\"source\":null}",
            "\"diagnostics\":[]",
        ],
    );
    assert_in_order(
        &first,
        &[
            "\"grammar\":{\"entry_point\":\"_start\"",
            "\"reserved\":[",
            "\"reserved_prefixes\":[",
            "\"forms\":[",
            "\"expressions\":[",
            "\"escapes\":[",
            "\"comment\":",
        ],
    );

    // Срезы совпадают с манифестом --dump-spec схемы 3 (без изменений).
    let (manifest, _) = parse_ok(&dir, &["--dump-spec"]);
    let context = json.get("context");
    assert_eq!(context.get("target"), manifest.get("target"));
    assert_eq!(context.get("limits"), manifest.get("limits"));
    assert_eq!(context.get("memory"), manifest.get("memory"));
    assert_eq!(context.get("unsupported"), manifest.get("unsupported"));
    assert_eq!(context.get("vectorization"), manifest.get("vectorization"));
    assert_eq!(context.get("types"), manifest.get("types"));
    assert_eq!(context.get("types").array().len(), 11);
    let semantics = manifest.get("semantics");
    assert_eq!(context.get("rules").get("rules"), semantics.get("rules"));
    assert_eq!(
        context.get("rules").get("type_rules"),
        semantics.get("type_rules")
    );
    assert_eq!(
        context.get("rules").get("conversions"),
        semantics.get("conversions")
    );
    assert_eq!(context.get("rules").get("rules").array().len(), 18);
    let forms = context.get("grammar").get("forms").array();
    assert_eq!(forms.len(), 10);
    let manifest_forms = manifest.get("grammar").get("forms").array();
    for (form, manifest_form) in forms.iter().zip(manifest_forms.iter()) {
        assert_eq!(form.get("name"), manifest_form.get("name"));
        assert_eq!(form.get("syntax"), manifest_form.get("syntax"));
        assert!(
            !form.has("description"),
            "компактный срез не должен нести описание"
        );
    }
    assert!(context.get("examples").array().len() <= 5);

    // Полный context при большом бюджете: 176 операций, 23 каталога, без усечения.
    let (full, full_text) = parse_ok(&dir, &["--llm", "--context", "--token-budget", "200000"]);
    assert!(full.get("estimated_tokens").number() <= 200_000);
    assert_eq!(full.get("truncated").bool(), false);
    assert!(full.get("truncated_sections").array().is_empty());
    let full_context = full.get("context");
    assert_eq!(full_context.get("examples").array().len(), 5);
    for example in full_context.get("examples").array() {
        assert!(!example.get("name").string().is_empty());
        assert!(!example.get("description").string().is_empty());
        assert!(!example.get("source").string().is_empty());
        assert!(example.get("expected_exit").number() < 256);
    }
    assert_eq!(op_names(full_context).len(), BUILTIN_OPS.len());
    assert_eq!(op_names(full_context).len(), 176);
    assert_eq!(full_context.get("operations"), manifest.get("operations"));
    assert_eq!(
        full_context.get("diagnostics_catalog"),
        manifest.get("diagnostic_catalog")
    );
    assert_eq!(full_context.get("diagnostics_catalog").array().len(), 23);
    assert!(full_text.contains("\"truncated\":false"));
    // При превышении бюджета разделы усечены и отмечены в фиксированном порядке.
    assert_eq!(json.get("truncated").bool(), true);
    let sections = json.get("truncated_sections").strings();
    assert!(!sections.is_empty());
    let mut last = 0usize;
    for name in &sections {
        let position = SECTION_ORDER
            .iter()
            .position(|section| section == name)
            .unwrap_or_else(|| panic!("неизвестный раздел в truncated_sections: {name}"));
        assert!(
            position > last,
            "порядок truncated_sections нарушен: {sections:?}"
        );
        last = position;
    }
}

#[test]
fn context_local_file_analysis() {
    let dir = workdir("local");
    let example = "examples/02_while_sum.sl";
    let out = Command::new(BIN)
        .current_dir(repo())
        .args(["--llm", "--context", example])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("scope").string(), "file");
    assert_eq!(json.get("file").string(), example);
    assert_eq!(json.get("status").string(), "ok");
    let source = json.get("context").get("source");
    let functions = source.get("functions").array();
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].get("name").string(), "_start");
    assert_eq!(functions[0].get("inline").bool(), false);
    assert_eq!(functions[0].get("ret").string(), "void");
    assert_eq!(functions[0].get("params").array().len(), 0);
    assert_eq!(functions[0].get("span").get("line").number(), 2);
    assert_eq!(functions[0].get("span").get("column").number(), 1);
    let variables: Vec<(&str, &str)> = source
        .get("variables")
        .array()
        .iter()
        .map(|var| (var.get("name").string(), var.get("ty").string()))
        .collect();
    assert_eq!(variables, vec![("i", "i64"), ("sum", "i64")]);
    assert_eq!(
        source.get("used_operations").strings(),
        vec!["i64.add", "i64.lt", "sys.exit"]
    );
    let relevant_names: Vec<&str> = source
        .get("relevant_operations")
        .array()
        .iter()
        .map(|op| op.get("name").string())
        .collect();
    assert_eq!(relevant_names, source.get("used_operations").strings());
    let manifest_out = invoke(&dir, &["--dump-spec"]);
    let (manifest, _) = parse_json(&manifest_out);
    for op in source.get("relevant_operations").array() {
        let name = op.get("name").string();
        let expected = manifest
            .get("operations")
            .array()
            .iter()
            .find(|entry| entry.get("name").string() == name)
            .unwrap_or_else(|| panic!("операции {name} нет в манифесте"));
        assert_eq!(
            op, expected,
            "relevant_operations не совпадает с манифестом"
        );
    }
    assert!(source.get("called_functions").array().is_empty());
    assert!(source.get("unknown_operations").array().is_empty());

    // Крупный реальный проект: локальный срез без неизвестных операций.
    let big = repo().join("projects/mlp_engine/mlp_engine.sl");
    let out = Command::new(BIN)
        .current_dir(repo())
        .args(["--llm", "--context", big.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let (json, _) = parse_json(&out);
    let source = json.get("context").get("source");
    assert!(!source.get("functions").array().is_empty());
    assert!(!source.get("variables").array().is_empty());
    assert!(!source.get("called_functions").array().is_empty());
    assert!(
        source.get("unknown_operations").array().is_empty(),
        "mlp_engine: неизвестные операции {:?}",
        source.get("unknown_operations")
    );
    let used = source.get("used_operations").strings();
    let mut sorted = used.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        used, sorted,
        "used_operations должны быть отсортированы и уникальны"
    );
    let known: BTreeSet<&str> = manifest
        .get("operations")
        .array()
        .iter()
        .map(|op| op.get("name").string())
        .collect();
    for name in &used {
        assert!(
            known.contains(name),
            "used_operations содержит неизвестную {name}"
        );
    }
    let relevant: Vec<&str> = source
        .get("relevant_operations")
        .array()
        .iter()
        .map(|op| op.get("name").string())
        .collect();
    assert_eq!(relevant, used);

    // Sema-ошибка: status error, код 1, диагностика схемы 2, source по AST.
    let sema_file = write(&dir, "sema.sl", "(fn _start () void (sys.exit missing))\n");
    let out = invoke(&dir, &["--llm", "--context", sema_file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("scope").string(), "file");
    assert_eq!(json.get("file").string(), sema_file.to_str().unwrap());
    let diagnostics = json.get("diagnostics").array();
    assert!(!diagnostics.is_empty());
    assert_eq!(diagnostics[0].get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert_eq!(diagnostics[0].get("stage").string(), "sema");
    assert!(!diagnostics[0].get("recommendation").string().is_empty());
    assert!(
        json.get("context")
            .get("source")
            .get("functions")
            .array()
            .len()
            == 1,
        "при sema-ошибке source строится по AST"
    );

    // Синтаксическая ошибка: source null, валидный JSON, код 1.
    let parse_file = write(&dir, "parse.sl", "(fn _start () void\n");
    let out = invoke(&dir, &["--llm", "--context", parse_file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert!(json.get("context").get("source").is_null());
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_PARSE_UNEXPECTED_TOKEN"
    );

    // Неизвестная операция явно помечается, а не выдумывается.
    let unknown_file = write(
        &dir,
        "unknown.sl",
        "(fn _start () void (let (x i64) (foo.bar 1 2)) (sys.exit 0))\n",
    );
    let out = invoke(
        &dir,
        &["--llm", "--context", unknown_file.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    let source = json.get("context").get("source");
    assert_eq!(source.get("unknown_operations").strings(), vec!["foo.bar"]);
    assert!(!op_names(&json.get("context")).contains(&"foo.bar"));
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_SEMA_UNKNOWN_OPERATION"
    );

    // Ошибка чтения файла: код 1, E_IO, source null.
    let out = invoke(
        &dir,
        &["--llm", "--context", dir.join("nope.sl").to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert!(json.get("context").get("source").is_null());
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_IO"
    );

    // Контекст не создаёт артефакты компиляции рядом с исходником.
    assert!(!dir.join("sema.asm").exists());
    assert!(!dir.join("sema.o").exists());
    assert!(!dir.join("unknown.asm").exists());
}

#[test]
fn context_token_budget_truncation() {
    let dir = workdir("budget");
    let budgets = [256u64, 600, 1200, 4000, 200_000];
    let mut previous_estimated = 0u64;
    let mut previous_operations = 0usize;
    let mut previous_examples = 0usize;
    for budget in budgets {
        let budget_text = budget.to_string();
        let args = ["--llm", "--context", "--token-budget", budget_text.as_str()];
        let (json, first) = parse_ok(&dir, &args);
        let out = invoke(&dir, &args);
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            first,
            "бюджет {budget}: вывод недетерминирован"
        );
        assert_eq!(json.get("schema_version").number(), 1);
        assert_eq!(json.get("token_budget").number(), budget);
        let estimated = json.get("estimated_tokens").number();
        assert!(
            estimated <= budget,
            "бюджет {budget}: estimated_tokens {estimated} превышает бюджет"
        );
        assert_eq!(
            estimated,
            (first.trim().len() as u64).div_ceil(4),
            "оценка токенов должна быть ceil(len_utf8/4)"
        );
        assert!(
            estimated >= previous_estimated,
            "бюджет {budget}: estimated_tokens убывает"
        );
        previous_estimated = estimated;

        let context = json.get("context");
        assert_eq!(
            json.get("truncated").bool(),
            !json.get("truncated_sections").array().is_empty()
        );
        let sections = json.get("truncated_sections").strings();
        let mut last = 0usize;
        for name in &sections {
            let position = SECTION_ORDER
                .iter()
                .position(|section| section == name)
                .unwrap_or_else(|| panic!("неизвестный раздел {name}"));
            assert!(position >= last, "порядок усечения нарушен: {sections:?}");
            last = position;
        }
        let operations = context.get("operations").array().len();
        let examples = context.get("examples").array().len();
        let catalog = context.get("diagnostics_catalog").array().len();
        assert!(
            operations >= previous_operations,
            "операции убывают с ростом бюджета"
        );
        assert!(
            examples >= previous_examples,
            "примеры убывают с ростом бюджета"
        );
        assert!(operations <= 176);
        assert!(examples <= 5);
        assert!(catalog <= 23);
        assert_eq!(
            context.get("operations").array().is_empty(),
            operations == 0
        );
        previous_operations = operations;
        previous_examples = examples;
        // Валидный JSON при любом бюджете: заголовок и ключевые ограничения.
        assert_eq!(json.get("scope").string(), "global");
        assert!(context.has("target"));
    }

    // При 600 токенов усечение реально происходит и разделы перечислены.
    let (json, _) = parse_ok(&dir, &["--llm", "--context", "--token-budget", "600"]);
    assert_eq!(json.get("truncated").bool(), true);
    assert!(!json.get("truncated_sections").array().is_empty());

    // Файловый контекст при минимуме: валидный JSON и бюджет соблюдён.
    let file = write(&dir, "tiny.sl", "(fn _start () void (sys.exit 0))\n");
    let out = invoke(
        &dir,
        &[
            "--llm",
            "--context",
            file.to_str().unwrap(),
            "--token-budget",
            "256",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let (json, text) = parse_json(&out);
    assert!(json.get("estimated_tokens").number() <= 256);
    assert_eq!(
        json.get("estimated_tokens").number(),
        (text.trim().len() as u64).div_ceil(4)
    );
    assert_eq!(json.get("scope").string(), "file");

    // Неверные значения бюджета: код 2, E_CLI_USAGE, в машинном режиме — JSON.
    for args in [
        vec!["--llm", "--context", "--token-budget", "0"],
        vec!["--llm", "--context", "--token-budget", "255"],
        vec!["--llm", "--context", "--token-budget", "200001"],
        vec!["--llm", "--context", "--token-budget", "abc"],
        vec!["--llm", "--context", "--token-budget"],
        vec!["--llm", "--token-budget", "4000"],
        vec![
            "--llm",
            "--token-budget",
            "4000",
            "examples/02_while_sum.sl",
        ],
    ] {
        let out = Command::new(BIN)
            .current_dir(repo())
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "аргументы {args:?}");
        assert!(
            out.stderr.is_empty(),
            "{args:?}: stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stdout.matches("\"schema_version\":3").count(),
            1,
            "{args:?}: {stdout}"
        );
        assert!(
            stdout.contains("\"code\":\"E_CLI_USAGE\""),
            "{args:?}: {stdout}"
        );
    }
    // В текстовом режиме (без --llm/--context) ошибка идёт в stderr, код 2.
    let out = invoke(&dir, &["--token-budget", "4000", "tiny.sl"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--context"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn context_examples_are_real() {
    let dir = workdir("examples");
    let (json, _) = parse_ok(&dir, &["--llm", "--context", "--token-budget", "200000"]);
    let examples = json.get("context").get("examples").array();
    assert_eq!(examples.len(), 5);
    let names: BTreeSet<&str> = examples
        .iter()
        .map(|example| example.get("name").string())
        .collect();
    assert_eq!(names.len(), examples.len(), "имена примеров не уникальны");
    for expected in [
        "exit_42",
        "while_sum",
        "function_call",
        "memory_roundtrip",
        "vec8f_loop",
    ] {
        assert!(
            names.contains(expected),
            "нет встроенного примера {expected}"
        );
    }
    let known: BTreeSet<&str> = BUILTIN_OPS.iter().map(|op| op.name).collect();
    assert!(known.contains("sys.exit"));
    for example in examples {
        let name = example.get("name").string();
        assert!(!example.get("description").string().is_empty());
        let source = example.get("source").string();
        assert!(!source.trim().is_empty(), "пример {name} пуст");
        let expected_exit = example.get("expected_exit").number();
        assert!(
            expected_exit < 256,
            "код возврата примера {name} не для ELF"
        );
        let file = write(&dir, &format!("{name}.sl"), source);
        let out = invoke(&dir, &["--llm", "--check", file.to_str().unwrap()]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "пример {name} не проходит --check: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(out.stderr.is_empty());
        let bin = dir.join(format!("{name}_bin"));
        let out = invoke(&dir, &[file.to_str().unwrap(), "-o", bin.to_str().unwrap()]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "пример {name} не собирается: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(&bin).output().expect("пример не запустился");
        assert_eq!(
            run.status.code(),
            Some(expected_exit as i32),
            "пример {name}: код возврата {:?}, ожидался {expected_exit}",
            run.status.code()
        );
    }
}

#[test]
fn dump_capabilities_matches_spec() {
    let dir = workdir("capabilities");
    let out = invoke(&dir, &["--dump-capabilities"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "--dump-capabilities создал файлы"
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let json = JsonParser::new(text.trim()).parse();
    let out = invoke(&dir, &["--llm", "--dump-capabilities"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), text);
    let out = invoke(&dir, &["--dump-capabilities"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), text);

    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("kind").string(), "capabilities");
    assert_eq!(json.get("spec_version").number(), u64::from(SPEC_VERSION));
    assert_eq!(
        json.get("compiler_version").string(),
        env!("CARGO_PKG_VERSION")
    );
    assert_in_order(
        &text,
        &[
            "\"schema_version\":1",
            "\"kind\":\"capabilities\"",
            "\"spec_version\":4",
            "\"compiler_version\":\"",
            "\"capabilities\":{",
        ],
    );
    let capabilities = json.get("capabilities");
    let (manifest, _) = parse_ok(&dir, &["--dump-spec"]);
    assert_eq!(capabilities, manifest.get("capabilities"));
    for key in [
        "compile",
        "check",
        "asm_only",
        "dump_spec",
        "llm_json",
        "llm_dump_spec",
        "context",
        "dump_capabilities",
        "opt_report",
        "bounds_check",
        "auto_vectorization",
        "inline",
        "explain",
    ] {
        assert!(
            capabilities.get(key).bool(),
            "capabilities.{key} должен быть true"
        );
    }
    assert!(
        capabilities.get("mcp").bool(),
        "этап 52: capabilities.mcp должен быть true"
    );
    assert!(
        capabilities.get("docs_ai").bool(),
        "этап 53: capabilities.docs_ai должен быть true"
    );
    assert!(
        capabilities.get("verify").bool(),
        "этап 50: capabilities.verify должен быть true"
    );
    assert_eq!(
        capabilities.get("report_schema_version").number(),
        u64::from(REPORT_SCHEMA_VERSION)
    );
    assert_eq!(capabilities.get("model_levels").strings().len(), 5);
    assert_eq!(capabilities.get("generator_levels").strings().len(), 6);
    // Порядок полей capabilities зафиксирован (совпадает с манифестом).
    assert_in_order(
        &text,
        &[
            "\"compile\":true",
            "\"check\":true",
            "\"asm_only\":true",
            "\"dump_spec\":true",
            "\"llm_json\":true",
            "\"llm_dump_spec\":true",
            "\"report_schema_version\":3",
            "\"context\":true",
            "\"verify\":true",
            "\"opt_report\":true",
            "\"explain\":true",
            "\"dump_capabilities\":true",
            "\"mcp\":true",
            "\"docs_ai\":true",
            "\"bounds_check\":true",
            "\"auto_vectorization\":true",
            "\"inline\":true",
            "\"model_levels\":[",
            "\"generator_levels\":[",
        ],
    );
    assert_eq!(
        capabilities.keys().len(),
        19,
        "неожиданное число полей capabilities (этап 51 добавил explain — значение, не поле)"
    );
}

#[test]
fn context_cli_conflicts_and_help() {
    let dir = workdir("cli");
    let file = write(&dir, "prog.sl", "(fn _start () void (sys.exit 0))\n");
    let path = file.to_str().unwrap();

    // Конфликты --context и --dump-capabilities: код 2, E_CLI_CONFLICT.
    let conflict_cases: Vec<Vec<&str>> = vec![
        vec!["--context", "--dump-spec"],
        vec!["--context", "--dump-capabilities"],
        vec!["--context", path, "-o", "out"],
        vec!["--context", path, "-S"],
        vec!["--context", path, "--check"],
        vec!["--context", path, "--no-vec"],
        vec!["--context", path, "--no-inline"],
        vec!["--context", path, "--vec-reduce"],
        vec!["--context", path, "--bounds-check"],
        vec!["--dump-capabilities", path],
        vec!["--dump-capabilities", "--dump-spec"],
        vec!["--dump-capabilities", "--context"],
        vec!["--dump-capabilities", "--no-vec"],
        vec!["--dump-capabilities", "-S"],
        vec!["--dump-capabilities", "-o", "out"],
        vec!["--dump-capabilities", "--check"],
        vec!["--dump-capabilities", "--bounds-check"],
        vec!["--context", "--llm", "--diagnostics=text"],
    ];
    for args in conflict_cases {
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "аргументы {args:?}");
        assert!(
            out.stderr.is_empty(),
            "{args:?}: stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stdout.matches("\"schema_version\":3").count(),
            1,
            "{args:?}: {stdout}"
        );
        assert!(
            stdout.contains("\"code\":\"E_CLI_CONFLICT\""),
            "{args:?}: {stdout}"
        );
    }

    // Без --llm конфликт --context/--dump-capabilities тоже машинный JSON.
    let out = invoke(&dir, &["--context", "--check", path]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_CLI_CONFLICT"
    );

    // -v с --context подавляется: вывод совпадает с запуском без -v.
    let (_, plain) = parse_ok(&dir, &["--llm", "--context"]);
    let (_, verbose) = parse_ok(&dir, &["--llm", "--context", "-v"]);
    assert_eq!(plain, verbose);
    let (_, with_json_flag) = parse_ok(&dir, &["--llm", "--context", "--diagnostics=json"]);
    assert_eq!(plain, with_json_flag);

    // --context не создаёт артефакты компиляции; входной файл не меняется.
    let _ = std::fs::remove_file(dir.join("out")).ok();
    let out = invoke(&dir, &["--llm", "--context", path]);
    assert_eq!(out.status.code(), Some(0));
    let entries: BTreeSet<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        BTreeSet::from(["prog.sl".to_string()]),
        "--context создал лишние файлы: {entries:?}"
    );

    // Справка: новые опции перечислены, -h имеет приоритет над режимами.
    for args in [
        vec!["-h"],
        vec!["--llm", "--context", "-h"],
        vec!["--context", "--bogus", "--help"],
        vec!["--dump-capabilities", "-h"],
    ] {
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(out.stderr.is_empty(), "{args:?}");
        let help = String::from_utf8(out.stdout).unwrap();
        for needle in [
            "--context",
            "--token-budget",
            "--dump-capabilities",
            "256..=200000",
            "4000",
        ] {
            assert!(help.contains(needle), "{args:?}: в справке нет {needle}");
        }
    }
}

#[test]
fn stage48_docs_and_registry_closed() {
    let stage = read("docs/plans/stage-48.md");
    assert!(
        stage.contains("Статус: **завершён"),
        "stage-48.md: статус не «завершён»"
    );
    assert!(
        stage.contains("## Результат этапа"),
        "stage-48.md: нет итога"
    );

    let plans = read("docs/plans/README.md");
    let row = plans
        .lines()
        .find(|line| line.contains("[48](stage-48.md)"))
        .expect("docs/plans/README.md: нет строки этапа 48");
    assert!(row.contains("Завершён"), "строка этапа 48: {row}");

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    // После закрытия этапа 53 (дорожная карта 46–53 выполнена) следующим
    // стал внеочередной этап 54.
    assert!(
        roadmap.contains("Первый следующий этап: **54**"),
        "ROADMAP-AI: не указан следующий этап 54"
    );
    let start = roadmap
        .find("### Этап 48.")
        .expect("ROADMAP-AI: нет раздела этапа 48");
    let tail = &roadmap[start..];
    let end = tail
        .find("\n### Этап 49.")
        .expect("ROADMAP-AI: нет этапа 49");
    let section = &tail[..end];
    assert!(
        !section.contains("- [ ]"),
        "в этапе 48 ROADMAP-AI остались незакрытые пункты"
    );
    assert!(
        section.matches("- [x]").count() >= 5,
        "в этапе 48 ROADMAP-AI меньше 5 закрытых пунктов"
    );
    assert!(section.contains("Итог этапа"), "в этапе 48 нет итога");

    let spec = read("SPEC.md");
    for needle in [
        "### 10.2.",
        "### 10.3.",
        "--token-budget",
        "--dump-capabilities",
        "schema_version",
    ] {
        assert!(spec.contains(needle), "SPEC.md: нет {needle}");
    }
    let status = read("STATUS.md");
    for needle in ["--context", "--dump-capabilities", "src/context.rs"] {
        assert!(status.contains(needle), "STATUS.md: нет {needle}");
    }
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 48"),
        "docs/results.md: нет раздела этапа 48"
    );
    let readme = read("README.md");
    assert!(readme.contains("--context"), "README.md: нет --context");
    let audit = read("docs/audit-stage-46.md");
    assert!(
        audit.contains("A46-02") && audit.contains("A46-09"),
        "audit-stage-46.md: нет упоминаний закрытых пробелов"
    );
    assert!(
        audit.contains("этап 48") || audit.contains("Этап 48"),
        "audit-stage-46.md: нет отметки о закрытии этапом 48"
    );
    let docs_readme = read("docs/README.md");
    assert!(
        docs_readme.contains("stage-48.md") || docs_readme.contains("ROADMAP-AI.md"),
        "docs/README.md: нет ссылки на планы AI-карты"
    );
}
