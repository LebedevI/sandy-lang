//! Этап 49: расширенные диагностики и структурированные исправления (схема 3).
//!
//! Проверяет схему отчёта v3 (`suggestions` у всех 22 кодов каталога, полные `details`),
//! детерминизм и независимость от `message`, устранение каскадов без сокрытия
//! реальных ошибок, обратную совместимость и закрытие этапа в документации.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::diagnostic::{Diagnostic, DiagnosticCode, Stage, render_report};
use sandyc::sema::BUILTIN_OPS;
use sandyc::spec::{REPORT_SCHEMA_VERSION, SPEC_VERSION};
use sandyc::suggestions::{SuggestionKind, suggestions_for};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s49_{name}"));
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

fn check_source(dir: &Path, name: &str, src: &str) -> (Json, String) {
    let file = write(dir, name, src);
    let out = invoke(dir, &[file.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(1), "{name}: {src}");
    assert!(out.stderr.is_empty(), "{name}: stderr не пуст");
    parse_json(&out)
}

fn canonical_details(code: DiagnosticCode) -> (BTreeMap<&'static str, String>, &'static str) {
    let mut d: BTreeMap<&'static str, String> = BTreeMap::new();
    let kind = match code {
        DiagnosticCode::CliUsage => {
            d.insert("reason", "unknown_option".into());
            d.insert("option", "--bogus".into());
            "check_cli_arguments"
        }
        DiagnosticCode::CliConflict => {
            d.insert("flag", "--llm".into());
            d.insert("conflicts_with", "--diagnostics=text".into());
            "check_cli_arguments"
        }
        DiagnosticCode::Io => {
            d.insert("operation", "read".into());
            d.insert("path", "x.sl".into());
            d.insert("reason", "not_found".into());
            "check_path"
        }
        DiagnosticCode::LexInvalidChar => {
            d.insert("character", "@".into());
            "remove_invalid_char"
        }
        DiagnosticCode::LexInvalidNumber => {
            d.insert("literal", "0x".into());
            "fix_number_literal"
        }
        DiagnosticCode::LexUnterminatedString => {
            d.insert("prefix", "abc".into());
            "close_string_literal"
        }
        DiagnosticCode::LexInvalidEscape => {
            d.insert("escape", "\\q".into());
            "use_valid_escape"
        }
        DiagnosticCode::ParseUnexpectedToken => {
            d.insert("expected", "expression".into());
            d.insert("found_kind", "rparen".into());
            d.insert("found", ")".into());
            "fix_syntax"
        }
        DiagnosticCode::ParseUnknownType => {
            d.insert("type", "i46".into());
            d.insert("did_you_mean", "i64".into());
            "use_known_type"
        }
        DiagnosticCode::ParseInvalidForm => {
            d.insert("depth", "257".into());
            d.insert("max_depth", "256".into());
            "fix_syntax"
        }
        DiagnosticCode::SemaUnknownName => {
            d.insert("name", "xx".into());
            d.insert("namespace", "variable".into());
            d.insert("did_you_mean", "x".into());
            "rename_name"
        }
        DiagnosticCode::SemaDuplicateName => {
            d.insert("name", "x".into());
            d.insert("namespace", "variable".into());
            d.insert("first_line", "1".into());
            d.insert("first_column", "20".into());
            "rename_duplicate"
        }
        DiagnosticCode::SemaTypeMismatch => {
            d.insert("operation", "i64.add".into());
            d.insert("argument", "2".into());
            d.insert("expected", "i64".into());
            d.insert("actual", "f64".into());
            "fix_type_mismatch"
        }
        DiagnosticCode::SemaArityMismatch => {
            d.insert("operation", "i64.add".into());
            d.insert("expected", "2".into());
            d.insert("actual", "1".into());
            "adjust_arguments"
        }
        DiagnosticCode::SemaUnknownOperation => {
            d.insert("operation", "i64.divv".into());
            d.insert("did_you_mean", "i64.div".into());
            "use_known_operation"
        }
        DiagnosticCode::SemaUnsupportedInstruction => {
            d.insert("operation", "avx2.add".into());
            d.insert("feature", "avx2".into());
            "use_supported_operation"
        }
        DiagnosticCode::SemaInvalidControlFlow => {
            d.insert("reason", "unreachable_code".into());
            d.insert("after_line", "1".into());
            d.insert("after_column", "20".into());
            "fix_control_flow"
        }
        DiagnosticCode::SemaInvalidInline => {
            d.insert("function", "_start".into());
            d.insert("reason", "start_inline".into());
            "fix_inline_function"
        }
        DiagnosticCode::SemaInvalidDeclaration => {
            d.insert("reason", "void_variable".into());
            d.insert("name", "x".into());
            "fix_declaration"
        }
        DiagnosticCode::SemaInvalidArgument => {
            d.insert("operation", "alloc_aligned".into());
            d.insert("argument", "1".into());
            d.insert("expected", "> 0".into());
            "fix_argument"
        }
        DiagnosticCode::Codegen => {
            d.insert("reason", "unsupported_operation".into());
            "inspect_internal_error"
        }
        DiagnosticCode::ToolNotFound => {
            d.insert("tool", "nasm".into());
            d.insert("env", "SANDY_NASM".into());
            "check_toolchain"
        }
        DiagnosticCode::ToolFailed => {
            d.insert("tool", "nasm".into());
            d.insert("env", "SANDY_NASM".into());
            d.insert("reason", "nonzero_exit".into());
            d.insert("exit_code", "3".into());
            "check_toolchain"
        }
    };
    (d, kind)
}

#[test]
fn report_schema_v3_shape_and_determinism() {
    let dir = workdir("shape");
    let ok = write(&dir, "ok.sl", "(fn _start () void (sys.exit 0))\n");
    let path = ok.to_str().unwrap();

    let out = invoke(&dir, &[path, "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let expected = format!(
        "{{\"schema_version\":3,\"status\":\"ok\",\"file\":\"{path}\",\"artifact\":null,\"diagnostics\":[],\"optimizations\":[]}}\n"
    );
    assert_eq!(String::from_utf8(out.stdout.clone()).unwrap(), expected);
    let again = invoke(&dir, &[path, "--llm", "--check"]);
    assert_eq!(again.stdout, out.stdout);

    let out = invoke(&dir, &[path, "--check", "--diagnostics=json"]);
    assert_eq!(out.status.code(), Some(0));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);

    let out = invoke(&dir, &[path, "--llm"]);
    assert_eq!(out.status.code(), Some(0));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);
    assert!(!json.get("artifact").is_null());

    let bad = write(&dir, "bad.sl", "(fn _start () void (sys.exit missing))\n");
    let bad_path = bad.to_str().unwrap();
    let out = invoke(&dir, &[bad_path, "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let (json, text) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);
    assert_eq!(json.get("status").string(), "error");
    let diagnostics = json.get("diagnostics").array();
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert_eq!(diagnostic.get("details").get("name").string(), "missing");
    assert_eq!(
        diagnostic.get("details").get("namespace").string(),
        "variable"
    );
    let suggestions = diagnostic.get("suggestions").array();
    assert_eq!(suggestions.len(), 1);
    let suggestion = &suggestions[0];
    assert_eq!(suggestion.get("kind").string(), "declare_name");
    assert!(!suggestion.get("description").string().is_empty());
    assert_eq!(suggestion.get("safe").bool(), false);
    assert_eq!(suggestion.get("certainty").string(), "certain");
    assert!(suggestion.get("example").is_null());
    assert_in_order(
        &text,
        &[
            "\"schema_version\":3",
            "\"status\":\"error\"",
            "\"code\":\"E_SEMA_UNKNOWN_NAME\"",
            "\"kind\":\"unknown_name\"",
            "\"severity\":\"error\"",
            "\"stage\":\"sema\"",
            "\"message\":",
            "\"span\":{",
            "\"details\":{\"name\":\"missing\",\"namespace\":\"variable\"}",
            "\"recommendation\":",
            "\"suggestions\":[{\"kind\":\"declare_name\",\"description\":",
            "\"safe\":false,\"certainty\":\"certain\",\"example\":null}]",
        ],
    );
    let second = invoke(&dir, &[bad_path, "--llm", "--check"]);
    assert_eq!(second.stdout, out.stdout, "отчёт недетерминирован");

    // Ошибка CLI в машинном режиме — тоже схема 3, stderr пуст, код 2.
    let out = invoke(&dir, &["--llm", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stderr.is_empty());
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_CLI_USAGE");
    assert_eq!(
        diagnostic.get("details").get("reason").string(),
        "unknown_option"
    );
    assert_eq!(diagnostic.get("details").get("option").string(), "--bogus");
    assert_eq!(
        diagnostic.get("suggestions").array()[0]
            .get("kind")
            .string(),
        "check_cli_arguments"
    );

    // --context остаётся схемой 1, но вложенные диагностики — объекты схемы 3.
    let out = invoke(&dir, &[bad_path, "--llm", "--context"]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("kind").string(), "context");
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert_eq!(
        diagnostic.get("suggestions").array()[0]
            .get("kind")
            .string(),
        "declare_name"
    );

    // Манифест: report_schema_version 3 в корне и в capabilities.
    let (spec, spec_text) = parse_ok(&dir, &["--dump-spec"]);
    assert_eq!(spec.get("spec_version").number(), 5);
    assert_eq!(spec.get("report_schema_version").number(), 3);
    assert_eq!(
        spec.get("capabilities")
            .get("report_schema_version")
            .number(),
        3
    );
    assert!(spec_text.starts_with("{\"spec_version\":5,\"report_schema_version\":3,"));
}

#[test]
fn suggestions_schema_for_all_22_codes() {
    assert_eq!(DiagnosticCode::ALL.len(), 22);
    let mut seen_kinds = std::collections::BTreeSet::new();
    for code in DiagnosticCode::ALL {
        let (details, expected_kind) = canonical_details(*code);
        let mut diagnostic = Diagnostic::new(*code, Stage::Sema, None, "msg");
        diagnostic.details = details.clone();
        let suggestions = suggestions_for(*code, &details);
        assert_eq!(suggestions, diagnostic.suggestions());
        assert!(
            (1..=3).contains(&suggestions.len()),
            "{}: {} предложений",
            code.as_str(),
            suggestions.len()
        );
        for suggestion in &suggestions {
            assert!(
                SuggestionKind::ALL.contains(&suggestion.kind),
                "{}: вид {} не из перечня",
                code.as_str(),
                suggestion.kind.as_str()
            );
            assert!(!suggestion.description.is_empty());
            assert!(
                suggestion.description.len() <= 300,
                "{}: описание длиннее 300 байт",
                code.as_str()
            );
            assert!(matches!(suggestion.certainty, "certain" | "speculative"));
            if let Some(example) = &suggestion.example {
                assert!(example.len() <= 120, "{}: длинный example", code.as_str());
                let known_type = sandyc::suggestions::KNOWN_TYPES.contains(&example.as_str());
                let known_op = BUILTIN_OPS
                    .iter()
                    .any(|builtin| example.contains(builtin.name));
                let start_example = example.starts_with("(fn _start () void");
                let identifier_candidate = example
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && example
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
                assert!(
                    known_type || known_op || start_example || identifier_candidate,
                    "{}: example `{example}` из несуществующих имён",
                    code.as_str()
                );
            }
            seen_kinds.insert(suggestion.kind.as_str());
        }
        assert_eq!(
            suggestions[0].kind.as_str(),
            expected_kind,
            "{}",
            code.as_str()
        );
        if *code == DiagnosticCode::SemaInvalidInline {
            assert!(suggestions[0].safe);
            assert_eq!(suggestions[0].certainty, "certain");
        } else {
            assert!(!suggestions[0].safe, "{}", code.as_str());
        }

        // JSON-рендер: фиксированный порядок полей диагностики и suggestion.
        let report = render_report("prog.sl", None, &[diagnostic], &[]);
        assert_in_order(
            &report,
            &[
                "\"code\":",
                "\"kind\":",
                "\"severity\":\"error\"",
                "\"stage\":",
                "\"message\":\"msg\"",
                "\"span\":null",
                "\"details\":{",
                "\"recommendation\":",
                &format!("\"suggestions\":[{{\"kind\":\"{expected_kind}\",\"description\":"),
                "\"safe\":",
                "\"certainty\":",
                "\"example\":",
            ],
        );
        let parsed = JsonParser::new(report.trim()).parse();
        assert_eq!(
            parsed.get("diagnostics").array()[0]
                .get("suggestions")
                .array()
                .len(),
            suggestions.len()
        );
    }

    // Внутренняя ошибка кодогенерации (вне каталога) сохраняет отдельный вид
    // suggestions `inspect_internal_error`; проверяем его напрямую.
    let (cg_details, cg_kind) = canonical_details(DiagnosticCode::Codegen);
    let cg_suggestions = suggestions_for(DiagnosticCode::Codegen, &cg_details);
    assert_eq!(cg_suggestions.len(), 1);
    assert_eq!(cg_suggestions[0].kind.as_str(), cg_kind);
    assert!(!cg_suggestions[0].description.is_empty());
    seen_kinds.insert("inspect_internal_error");

    // declare_name (отсутствует _start) — 21-й вид перечня; пример компилируется.
    let mut details = BTreeMap::new();
    details.insert("name", "_start".to_string());
    details.insert("namespace", "function".to_string());
    let suggestions = suggestions_for(DiagnosticCode::SemaUnknownName, &details);
    assert_eq!(suggestions[0].kind.as_str(), "declare_name");
    assert_eq!(suggestions[0].certainty, "certain");
    assert!(!suggestions[0].safe);
    let example = suggestions[0].example.as_deref().unwrap();
    assert_eq!(example, "(fn _start () void (sys.exit 0))");
    seen_kinds.insert("declare_name");
    let expected: std::collections::BTreeSet<&str> = SuggestionKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    assert_eq!(seen_kinds, expected, "каждый вид SuggestionKind достижим");
}

#[test]
fn details_completeness_live() {
    let dir = workdir("details");
    let ok = write(&dir, "ok.sl", "(fn _start () void (ret))\n");
    let ok_path = ok.to_str().unwrap();

    let (json, _) = check_source(&dir, "lex1.sl", "@\n");
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("character")
            .string(),
        "@"
    );

    let (json, _) = check_source(&dir, "lex2.sl", "(fn _start () void (sys.exit 0x))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_LEX_INVALID_NUMBER");
    assert_eq!(d.get("details").get("literal").string(), "0x");

    let (json, _) = check_source(
        &dir,
        "lex3.sl",
        "(fn _start () void (let (s ptr) \"a\\q\") (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_LEX_INVALID_ESCAPE");
    assert_eq!(d.get("details").get("escape").string(), "\\q");

    let (json, _) = check_source(
        &dir,
        "lex4.sl",
        "(fn _start () void (let (s ptr) \"abcdef\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_LEX_UNTERMINATED_STRING");
    assert!(
        d.get("details")
            .get("prefix")
            .string()
            .starts_with("abcdef"),
        "{:?}",
        d.get("details")
    );

    let (json, _) = check_source(&dir, "parse1.sl", "(fn _start () void (ret)) extra\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_PARSE_UNEXPECTED_TOKEN");
    assert_eq!(d.get("details").get("expected").string(), "fn_form");
    assert_eq!(d.get("details").get("found").string(), "extra");
    assert_eq!(d.get("details").get("found_kind").string(), "ident");

    let (json, _) = check_source(&dir, "parse2.sl", "(fn _start () i46 (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_PARSE_UNKNOWN_TYPE");
    assert_eq!(d.get("details").get("type").string(), "i46");
    assert_eq!(d.get("details").get("did_you_mean").string(), "i64");

    let mut inner = "1".to_string();
    for _ in 0..257 {
        inner = format!("(i64.add 1 {inner})");
    }
    let deep = format!("(fn _start () void (sys.exit {inner}))\n");
    let (json, _) = check_source(&dir, "parse3.sl", &deep);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_PARSE_INVALID_FORM");
    assert_eq!(d.get("details").get("max_depth").string(), "256");
    assert!(
        d.get("details")
            .get("depth")
            .string()
            .parse::<u32>()
            .unwrap()
            > 256
    );

    let (json, _) = check_source(
        &dir,
        "sema1.sl",
        "(fn _start () void (i64.divv 1 2) (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_UNKNOWN_OPERATION");
    assert_eq!(d.get("details").get("operation").string(), "i64.divv");
    assert_eq!(d.get("details").get("did_you_mean").string(), "i64.div");

    let (json, _) = check_source(
        &dir,
        "sema2.sl",
        "(fn _start () void (let (x i64) 1) (sys.exit xx))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert_eq!(d.get("details").get("name").string(), "xx");
    assert_eq!(d.get("details").get("namespace").string(), "variable");
    assert_eq!(d.get("details").get("did_you_mean").string(), "x");

    let (json, _) = check_source(
        &dir,
        "sema3.sl",
        "(fn _start () void (let (x i64) 1) (let (x i64) 2) (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_DUPLICATE_NAME");
    assert_eq!(d.get("details").get("namespace").string(), "variable");
    assert_eq!(d.get("details").get("first_line").string(), "1");
    assert!(
        d.get("details")
            .get("first_column")
            .string()
            .parse::<u32>()
            .unwrap()
            > 0
    );

    let (json, _) = check_source(
        &dir,
        "sema4.sl",
        "(fn f () void (ret)) (fn f () void (ret)) (fn _start () void (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_DUPLICATE_NAME");
    assert_eq!(d.get("details").get("namespace").string(), "function");
    assert_eq!(d.get("details").get("first_line").string(), "1");

    let (json, _) = check_source(&dir, "sema5.sl", "(fn _start () void (sys.exit 0) (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_CONTROL_FLOW");
    assert_eq!(d.get("details").get("reason").string(), "unreachable_code");
    assert!(
        d.get("details")
            .get("after_line")
            .string()
            .parse::<u32>()
            .unwrap()
            > 0
    );
    assert!(
        d.get("details")
            .get("after_column")
            .string()
            .parse::<u32>()
            .unwrap()
            > 0
    );

    let (json, _) = check_source(&dir, "sema6.sl", "(inline fn _start () void (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_INLINE");
    assert_eq!(d.get("details").get("function").string(), "_start");
    assert_eq!(d.get("details").get("reason").string(), "start_inline");

    let (json, _) = check_source(
        &dir,
        "sema7.sl",
        "(fn _start () void (let (x void) 1) (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_DECLARATION");
    assert_eq!(d.get("details").get("reason").string(), "void_variable");
    assert_eq!(d.get("details").get("name").string(), "x");

    let (json, _) = check_source(
        &dir,
        "sema8.sl",
        "(fn f ((a void)) void (ret)) (fn _start () void (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_DECLARATION");
    assert_eq!(d.get("details").get("reason").string(), "param_void_type");
    assert_eq!(d.get("details").get("name").string(), "a");

    let (json, _) = check_source(&dir, "sema9.sl", "(fn _start () void (if 1) (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("details").get("reason").string(), "empty_if");

    let (json, _) = check_source(
        &dir,
        "sema10.sl",
        "(fn f () i64 (let (x i64) 1)) (fn _start () void (ret))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_DECLARATION");
    assert_eq!(d.get("details").get("reason").string(), "missing_return");
    assert_eq!(d.get("details").get("function").string(), "f");
    assert_eq!(d.get("details").get("expected").string(), "i64");

    let (json, _) = check_source(
        &dir,
        "sema11.sl",
        "(fn _start () void (sys.exit (i64.add 1 (avx2.frob))))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_UNSUPPORTED_INSTRUCTION");
    assert_eq!(d.get("details").get("operation").string(), "avx2.frob");
    assert_eq!(d.get("details").get("feature").string(), "avx2");

    let (json, _) = check_source(
        &dir,
        "sema12.sl",
        "(fn _start () void (let (p ptr) (alloc_aligned 0 64)) (sys.exit 0))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_ARGUMENT");
    let details = d.get("details");
    assert_eq!(details.get("operation").string(), "alloc_aligned");
    assert_eq!(details.get("argument").string(), "1");
    assert_eq!(details.get("value").string(), "0");
    assert!(details.get("expected").string().contains('>'));

    let (json, _) = check_source(
        &dir,
        "sema13.sl",
        "(fn _start () void (sys.exit (i64.add 1)))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_ARITY_MISMATCH");
    assert_eq!(d.get("details").get("operation").string(), "i64.add");
    assert_eq!(d.get("details").get("expected").string(), "2");
    assert_eq!(d.get("details").get("actual").string(), "1");

    // CLI: usage и конфликты.
    let out = invoke(&dir, &["--llm", "--check", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("details").get("reason").string(), "unknown_option");
    assert_eq!(d.get("details").get("option").string(), "--bogus");

    let out = invoke(&dir, &["--llm", "--check"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "missing_input"
    );

    let out = invoke(&dir, &[ok_path, "--llm", "--check", "-S"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_CLI_CONFLICT");
    assert_eq!(d.get("details").get("flag").string(), "--check");
    assert_eq!(d.get("details").get("conflicts_with").string(), "-S");

    let out = invoke(&dir, &["--llm", "--context", "--token-budget", "7"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("details").get("reason").string(), "invalid_value");
    assert_eq!(d.get("details").get("option").string(), "--token-budget");
    assert_eq!(d.get("details").get("value").string(), "7");

    let out = invoke(
        &dir,
        &[ok_path, "--llm", "--check", "--token-budget", "4000"],
    );
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("details").get("reason").string(), "missing_context");
    assert_eq!(d.get("details").get("option").string(), "--token-budget");

    // IO: подробности чтения отсутствующего файла.
    let missing = dir.join("no-such.sl");
    let out = invoke(&dir, &[missing.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_IO");
    assert_eq!(d.get("details").get("operation").string(), "read");
    assert_eq!(d.get("details").get("reason").string(), "not_found");
    assert!(
        d.get("details")
            .get("path")
            .string()
            .ends_with("no-such.sl")
    );

    // TOOL: не найден nasm и ненулевой код nasm.
    let tool_out = Command::new(BIN)
        .current_dir(&dir)
        .arg(ok_path)
        .arg("--llm")
        .env_remove("SANDY_NASM")
        .env("PATH", "")
        .env("HOME", dir.join("nohome"))
        .output()
        .unwrap();
    assert_eq!(tool_out.status.code(), Some(1));
    let (json, _) = parse_json(&tool_out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_TOOL_NOT_FOUND");
    assert_eq!(d.get("details").get("tool").string(), "nasm");
    assert_eq!(d.get("details").get("env").string(), "SANDY_NASM");

    let fake = dir.join("fake-nasm");
    std::fs::write(&fake, "#!/bin/sh\nexit 3\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let tool_out = Command::new(BIN)
        .current_dir(&dir)
        .arg(ok_path)
        .arg("--llm")
        .env("SANDY_NASM", &fake)
        .output()
        .unwrap();
    assert_eq!(tool_out.status.code(), Some(1));
    let (json, _) = parse_json(&tool_out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_TOOL_FAILED");
    assert_eq!(d.get("details").get("tool").string(), "nasm");
    assert_eq!(d.get("details").get("exit_code").string(), "3");
    assert_eq!(d.get("details").get("reason").string(), "nonzero_exit");
    assert_eq!(d.get("details").get("env").string(), "SANDY_NASM");
}

#[test]
fn suggestions_semantics_and_determinism() {
    let dir = workdir("semantics");

    // fix_type_mismatch: пара с конверсией даёт пример с реальной операцией.
    let (json, _) = check_source(
        &dir,
        "conv.sl",
        "(fn _start () void (sys.exit (i64.add 1 1.5)))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_TYPE_MISMATCH");
    let s = &d.get("suggestions").array()[0];
    assert_eq!(s.get("kind").string(), "fix_type_mismatch");
    assert_eq!(s.get("safe").bool(), false);
    assert_eq!(s.get("certainty").string(), "speculative");
    let example = s.get("example").string();
    assert_eq!(example, "(f64.to_i64 x)");
    assert!(
        BUILTIN_OPS
            .iter()
            .any(|builtin| example.contains(builtin.name))
    );

    // Пара без операции конверсии — example null.
    let (json, _) = check_source(
        &dir,
        "noconv.sl",
        "(fn _start () void (let (p ptr) (alloc_aligned 64 64)) (sys.exit (i64.add 1 p)))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_TYPE_MISMATCH");
    let s = &d.get("suggestions").array()[0];
    assert_eq!(s.get("kind").string(), "fix_type_mismatch");
    assert!(s.get("example").is_null(), "{:?}", s.get("example"));

    // inline: снятие inline safe=true/certain; условие while — speculative.
    let (json, _) = check_source(&dir, "inline.sl", "(inline fn _start () void (ret))\n");
    let s = &json.get("diagnostics").array()[0]
        .get("suggestions")
        .array()[0];
    assert_eq!(s.get("kind").string(), "fix_inline_function");
    assert_eq!(s.get("safe").bool(), true);
    assert_eq!(s.get("certainty").string(), "certain");

    let (json, _) = check_source(
        &dir,
        "inline2.sl",
        "(inline fn g ((x i64)) i64 (ret x))\n\
         (fn _start () void (let (i i64) 0) (while (call g 1) (set i (i64.add i 1))) (sys.exit 0))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_INLINE");
    assert_eq!(d.get("details").get("reason").string(), "while_condition");
    assert_eq!(d.get("details").get("function").string(), "g");
    let s = &d.get("suggestions").array()[0];
    assert_eq!(s.get("kind").string(), "fix_inline_function");
    assert_eq!(s.get("safe").bool(), false);
    assert_eq!(s.get("certainty").string(), "speculative");

    // did_you_mean: единственный кандидат даёт example; ничья — нет.
    let (json, _) = check_source(
        &dir,
        "typo.sl",
        "(fn _start () void (i64.divv 1 2) (ret))\n",
    );
    let s = &json.get("diagnostics").array()[0]
        .get("suggestions")
        .array()[0];
    assert_eq!(s.get("kind").string(), "use_known_operation");
    assert_eq!(s.get("example").string(), "i64.div");
    assert_eq!(s.get("certainty").string(), "speculative");

    let (json, _) = check_source(&dir, "tie.sl", "(fn _start () void (i64.ad 1 2) (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert!(
        !d.get("details").has("did_you_mean"),
        "ничья не должна давать кандидата: {:?}",
        d.get("details")
    );
    let s = &d.get("suggestions").array()[0];
    assert_eq!(s.get("kind").string(), "use_known_operation");
    assert!(s.get("example").is_null());

    let (json, _) = check_source(
        &dir,
        "vtie.sl",
        "(fn _start () void (let (x i64) 1) (let (y i64) 2) (sys.exit z))\n",
    );
    let d = &json.get("diagnostics").array()[0];
    assert!(!d.get("details").has("did_you_mean"));
    let s = &d.get("suggestions").array()[0];
    assert_eq!(s.get("kind").string(), "declare_name");
    assert!(s.get("example").is_null());

    // Отсутствует _start: declare_name с компилируемым примером.
    let (json, _) = check_source(&dir, "nostart.sl", "(fn f () void (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert_eq!(d.get("details").get("name").string(), "_start");
    let s = &d.get("suggestions").array()[0];
    assert_eq!(s.get("kind").string(), "declare_name");
    assert_eq!(s.get("certainty").string(), "certain");
    assert_eq!(
        s.get("example").string(),
        "(fn _start () void (sys.exit 0))"
    );
    let ok = write(&dir, "example_ok.sl", "(fn _start () void (sys.exit 0))\n");
    let out = invoke(&dir, &[ok.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "пример из suggestion не компилируется"
    );

    // Детерминизм: два прогона побайтово равны.
    let bad = write(&dir, "det.sl", "(fn _start () void (i64.divv 1 2) (ret))\n");
    let first = invoke(&dir, &[bad.to_str().unwrap(), "--llm", "--check"]);
    let second = invoke(&dir, &[bad.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn cascades_are_eliminated() {
    let dir = workdir("cascades");

    let one = |name: &str, src: &str| -> (Json, String) {
        let (json, text) = check_source(&dir, name, src);
        let diagnostics = json.get("diagnostics").array();
        assert_eq!(diagnostics.len(), 1, "{name}: {text}");
        (json, text)
    };

    let (json, _) = one("op.sl", "(fn _start () void (unknown.op 1 2) (ret))\n");
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_SEMA_UNKNOWN_OPERATION"
    );

    let (json, _) = one("call.sl", "(fn _start () void (call missing 1) (ret))\n");
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_SEMA_UNKNOWN_NAME"
    );

    let (json, _) = one("voidlet.sl", "(fn _start () void (let (x void) 1) (ret))\n");
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_SEMA_INVALID_DECLARATION");
    assert_eq!(d.get("details").get("reason").string(), "void_variable");

    let (json, _) = one(
        "voiduse.sl",
        "(fn _start () void (let (x void) 1) (sys.exit x))\n",
    );
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "void_variable"
    );

    let (json, _) = one(
        "inline_bad.sl",
        "(fn _start () void (inline fn g () void (ret)) (ret))\n",
    );
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_PARSE_UNEXPECTED_TOKEN"
    );

    let (json, _) = one("badtype.sl", "(fn _start () badtype (ret))\n");
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_PARSE_UNKNOWN_TYPE"
    );

    // Две независимые семантические ошибки в разных операторах — обе видны.
    let (json, _) = check_source(
        &dir,
        "independent.sl",
        "(fn _start () void (i64.add foo 1) (let (y i64) (i64.add bar 2)) (ret))\n",
    );
    let codes: Vec<&str> = json
        .get("diagnostics")
        .array()
        .iter()
        .map(|d| d.get("code").string())
        .collect();
    assert_eq!(codes, vec!["E_SEMA_UNKNOWN_NAME", "E_SEMA_UNKNOWN_NAME"]);

    // Две битые формы верхнего уровня — по одной диагностике на форму.
    let (json, _) = check_source(
        &dir,
        "two_forms.sl",
        "(bogus 1 2)\n(fn _start () badtype (ret))\n",
    );
    let codes: Vec<&str> = json
        .get("diagnostics")
        .array()
        .iter()
        .map(|d| d.get("code").string())
        .collect();
    assert_eq!(
        codes,
        vec!["E_PARSE_UNEXPECTED_TOKEN", "E_PARSE_UNKNOWN_TYPE"]
    );

    // Реальная недостижимость после sys.exit не скрывается:
    // (sys.exit 1.5) (ret) — ошибка типа и отдельно недостижимый ret.
    let (json, _) = check_source(
        &dir,
        "real_cascade.sl",
        "(fn _start () void (sys.exit 1.5) (ret))\n",
    );
    let diagnostics = json.get("diagnostics").array();
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0].get("code").string(), "E_SEMA_TYPE_MISMATCH");
    assert_eq!(
        diagnostics[1].get("code").string(),
        "E_SEMA_INVALID_CONTROL_FLOW"
    );
    assert_eq!(
        diagnostics[1].get("details").get("reason").string(),
        "unreachable_code"
    );
    assert!(diagnostics[1].get("details").has("after_line"));
    assert!(diagnostics[1].get("details").has("after_column"));
}

#[test]
fn schema_v3_backward_compat_and_registry() {
    let dir = workdir("compat");
    let (json, _) = parse_ok(&dir, &["--dump-spec"]);
    assert_eq!(json.get("spec_version").number(), 5);
    assert_eq!(json.get("report_schema_version").number(), 3);
    assert_eq!(
        json.get("report_schema_version").number(),
        u64::from(REPORT_SCHEMA_VERSION)
    );
    assert_eq!(json.get("spec_version").number(), u64::from(SPEC_VERSION));
    assert_eq!(json.get("operations").array().len(), 176);
    assert_eq!(json.get("diagnostic_codes").array().len(), 22);
    assert_eq!(json.get("diagnostic_catalog").array().len(), 22);
    assert_eq!(
        json.get("capabilities")
            .get("report_schema_version")
            .number(),
        3
    );
    assert_eq!(json.get("capabilities").get("context").bool(), true);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "манифест создал файлы"
    );

    let (_, text) = parse_ok(&dir, &["--dump-spec"]);
    assert_in_order(
        &text,
        &[
            "\"spec_version\":5",
            "\"report_schema_version\":3",
            "\"language\":\"SandyLang\"",
            "\"compiler_version\":",
            "\"target\":",
            "\"types\":[",
            "\"operations\":[",
            "\"diagnostic_codes\":[",
            "\"diagnostic_catalog\":[",
            "\"optimization_categories\":[",
            "\"optimization_reasons\":[",
            "\"optimization_catalog\":[",
            "\"grammar\":",
            "\"semantics\":",
            "\"memory\":",
            "\"limits\":",
            "\"vectorization\":",
            "\"unsupported\":",
            "\"capabilities\":",
        ],
    );
    let again = invoke(&dir, &["--dump-spec"]);
    assert_eq!(String::from_utf8(again.stdout).unwrap(), text);

    // Отчёт: старые поля не переставлены, suggestions — в конце диагностики.
    let src = write(&dir, "prog.sl", "@\n");
    let out = invoke(&dir, &[src.to_str().unwrap(), "--llm", "--check"]);
    let (_, report) = parse_json(&out);
    assert_in_order(
        &report,
        &[
            "\"schema_version\":3",
            "\"status\":\"error\"",
            "\"file\":",
            "\"artifact\":",
            "\"diagnostics\":[",
            "\"optimizations\":[",
        ],
    );
    assert_in_order(
        &report,
        &[
            "\"code\":",
            "\"kind\":",
            "\"severity\":",
            "\"stage\":",
            "\"message\":",
            "\"span\":",
            "\"details\":",
            "\"recommendation\":",
            "\"suggestions\":[",
        ],
    );

    // Исходник не изменяется ни при ошибке, ни при успешной сборке.
    let before = std::fs::read(&src).unwrap();
    let _ = invoke(&dir, &[src.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(std::fs::read(&src).unwrap(), before);
    let ok = write(&dir, "ok.sl", "(fn _start () void (ret))\n");
    let before_ok = std::fs::read(&ok).unwrap();
    let out = invoke(&dir, &[ok.to_str().unwrap(), "--llm"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(std::fs::read(&ok).unwrap(), before_ok);

    // Новых флагов нет: --fix — неизвестная опция (исходник не тронут).
    let out = invoke(&dir, &[ok.to_str().unwrap(), "--llm", "--fix"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    let d = &json.get("diagnostics").array()[0];
    assert_eq!(d.get("code").string(), "E_CLI_USAGE");
    assert_eq!(d.get("details").get("option").string(), "--fix");
    assert_eq!(std::fs::read(&ok).unwrap(), before_ok);

    // Схема контекста не поднята (1), но диагностики вложены схемы 3.
    let (ctx, _) = parse_ok(&dir, &["--context"]);
    assert_eq!(ctx.get("schema_version").number(), 1);
    assert_eq!(ctx.get("kind").string(), "context");
    assert_eq!(ctx.get("status").string(), "ok");
}

#[test]
fn stage49_docs_and_registry_closed() {
    let plan = read("docs/plans/stage-49.md");
    assert!(
        plan.contains("Статус: **завершён 23.12.2026**"),
        "stage-49.md: статус не «завершён»"
    );
    assert!(
        plan.contains("## Результат этапа") && plan.contains("394 теста"),
        "stage-49.md: нет итога этапа с числом тестов"
    );

    let readme = read("docs/plans/README.md");
    assert!(
        readme.contains("| [49](stage-49.md) |") && readme.contains("Завершён 23.12.2026"),
        "docs/plans/README.md: нет строки этапа 49"
    );

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    let start = roadmap.find("### Этап 49").expect("нет раздела этапа 49");
    let end = roadmap.find("### Этап 50").expect("нет раздела этапа 50");
    let section = &roadmap[start..end];
    assert!(!section.contains("- [ ]"), "этап 49 закрыт не полностью");
    assert!(section.contains("- [x]"), "этап 49 не отмечен");
    assert!(
        section.contains("Закрыто 23.12.2026"),
        "этап 49: нет даты закрытия"
    );

    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 49"),
        "results.md: нет раздела этапа 49"
    );

    let audit = read("docs/audit-stage-46.md");
    let a46_05 = audit
        .lines()
        .find(|line| line.starts_with("| A46-05 "))
        .expect("нет строки A46-05");
    assert!(
        a46_05.contains("Закрыт в этапе 49"),
        "A46-05 не отмечен закрытым: {a46_05}"
    );
    assert!(
        audit.contains("| 23.12.2026 | A46-05"),
        "журнал §10: нет записи A46-05"
    );
}
