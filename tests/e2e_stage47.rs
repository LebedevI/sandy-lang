//! Этап 47: полная машиночитаемая спецификация языка (`--dump-spec` схема 3).
//!
//! Проверяет схему, полноту разделов, согласованность с компилятором (`sema`,
//! `parser`, `interp`, `codegen`, перечисления диагностик/оптимизаций) и с
//! `SPEC.md`, а также разрешение `--llm --dump-spec` (A46-11).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::codegen::MMAP_CAP;
use sandyc::diagnostic::{DiagnosticCode, DiagnosticKind};
use sandyc::interp::{DEFAULT_MAX_STEPS, MAX_CALL_DEPTH};
use sandyc::optnote::{OptimizationCategory, OptimizationReason};
use sandyc::parser::MAX_NESTING;
use sandyc::sema::{BUILTIN_OPS, MAX_INT_PARAMS, MAX_VEC_PARAMS};
use sandyc::spec::{
    DEFAULT_SLDIFF_MAX_STEPS, DEFAULT_SLDIFF_TIMEOUT_MS, OP_CATEGORIES, REPORT_SCHEMA_VERSION,
    SPEC_VERSION,
};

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

    fn keys(&self) -> Vec<&str> {
        match self {
            Json::Object(fields) => fields.keys().map(String::as_str).collect(),
            _ => panic!("ожидался JSON-объект (keys)"),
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s47_{name}"));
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

fn dump_spec(dir: &Path) -> (Json, String) {
    let out = invoke(dir, &["--dump-spec"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
    parse_json(&out)
}

fn assert_in_order(text: &str, needles: &[&str]) {
    let mut index = 0;
    for needle in needles {
        let found = text[index..]
            .find(needle)
            .unwrap_or_else(|| panic!("нет `{needle}` после позиции {index}"));
        index += found + needle.len();
    }
}

fn all_codes() -> BTreeSet<&'static str> {
    DiagnosticCode::ALL
        .iter()
        .map(|code| code.as_str())
        .collect()
}

#[test]
fn dump_spec_v3_schema_and_determinism() {
    let dir = workdir("schema");
    let (json, first) = dump_spec(&dir);
    let out = invoke(&dir, &["--dump-spec"]);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "--dump-spec создал файлы"
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        first,
        "--dump-spec недетерминирован"
    );

    assert_eq!(json.get("spec_version").number(), u64::from(SPEC_VERSION));
    assert_eq!(json.get("spec_version").number(), 4);
    assert_eq!(
        json.get("report_schema_version").number(),
        u64::from(REPORT_SCHEMA_VERSION)
    );
    assert_eq!(json.get("report_schema_version").number(), 3);
    assert_eq!(json.get("language").string(), "SandyLang");
    assert_eq!(
        json.get("compiler_version").string(),
        env!("CARGO_PKG_VERSION")
    );

    // Верхний уровень: старые 12 ключей схемы 2 без изменений + 7 новых
    // разделов после optimization_catalog в фиксированном порядке.
    assert_in_order(
        &first,
        &[
            "\"spec_version\":4",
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

    // types: 11, порядок и размеры.
    let types = json.get("types").array();
    assert_eq!(types.len(), 11);
    let type_names: Vec<&str> = types.iter().map(|ty| ty.get("name").string()).collect();
    assert_eq!(
        type_names,
        vec![
            "void", "i64", "u64", "f32", "f64", "ptr", "vec4i", "vec4f", "vec8f", "vec4d", "!"
        ]
    );
    for (entry, expected_size) in types.iter().zip([0u64, 8, 8, 4, 8, 8, 16, 16, 32, 32, 0]) {
        assert_eq!(entry.get("size").number(), expected_size);
        assert!(!entry.get("class").string().is_empty());
        assert!(matches!(entry.get("internal"), Json::Bool(_)));
    }

    // operations: 176 (171 + 5 переносимых vec.*), отсортированы, уникальны.
    let ops = json.get("operations").array();
    assert_eq!(ops.len(), 176);
    let mut names = Vec::new();
    let mut category_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (entry, builtin) in ops.iter().zip(BUILTIN_OPS.iter()) {
        let name = entry.get("name").string();
        assert_eq!(name, builtin.name);
        names.push(name);
        let params = entry.get("params").strings();
        if let Some(kind) = sandyc::vec::vec_op(name) {
            assert_eq!(
                entry.get("result").string(),
                sandyc::vec::result_schema(kind),
                "result у {name}"
            );
            assert_eq!(
                params,
                sandyc::vec::params_schema(kind).to_vec(),
                "params у {name}"
            );
            assert_eq!(entry.get("type_parameter").string(), "T", "type_parameter");
            assert_eq!(
                entry.get("type_arguments").strings(),
                vec!["vec4i", "vec4f", "vec8f", "vec4d"],
                "type_arguments у {name}"
            );
        } else {
            assert_eq!(
                entry.get("result").string(),
                builtin.sig.ret.name(),
                "result у {name}"
            );
            let expected_params: Vec<&str> =
                builtin.sig.params.iter().map(|ty| ty.name()).collect();
            assert_eq!(params, expected_params, "params у {name}");
            assert!(
                !entry.keys().contains(&"type_parameter"),
                "type_parameter у {name}"
            );
        }
        let category = entry.get("category").string();
        assert!(
            OP_CATEGORIES.contains(&category),
            "операция {name}: категория `{category}` вне словаря"
        );
        *category_counts.entry(category).or_insert(0) += 1;
    }
    for pair in names.windows(2) {
        assert!(pair[0] < pair[1], "operations не отсортированы: {pair:?}");
    }
    for category in OP_CATEGORIES {
        assert!(
            category_counts.get(category).copied().unwrap_or(0) > 0,
            "категория {category} не встречается в operations"
        );
    }
    assert_eq!(category_counts.len(), OP_CATEGORIES.len());

    // Диагностики: коды/каталог совпадают с перечислением, stages согласованы.
    let codes: Vec<&str> = json.get("diagnostic_codes").strings();
    assert_eq!(
        codes,
        DiagnosticCode::ALL
            .iter()
            .map(|code| code.as_str())
            .collect::<Vec<_>>()
    );
    let catalog = json.get("diagnostic_catalog").array();
    assert_eq!(catalog.len(), 23);
    let mut kinds = BTreeSet::new();
    for (entry, code) in catalog.iter().zip(DiagnosticCode::ALL.iter()) {
        assert_eq!(entry.get("code").string(), code.as_str());
        assert_eq!(entry.get("kind").string(), code.kind().as_str());
        assert_eq!(entry.get("severity").string(), "error");
        assert_eq!(entry.get("stage").string(), code.stage().as_str());
        assert!(!entry.get("recommendation").string().is_empty());
        kinds.insert(entry.get("kind").string());
        let stages = entry.get("stages").strings();
        assert_eq!(stages[0], code.stage().as_str());
        if matches!(
            code,
            DiagnosticCode::ToolNotFound | DiagnosticCode::ToolFailed
        ) {
            assert_eq!(stages, vec!["assemble", "link"], "{}", code.as_str());
        } else {
            assert_eq!(stages.len(), 1, "{}", code.as_str());
        }
    }
    assert_eq!(kinds.len(), 19);
    for kind in DiagnosticKind::ALL {
        assert!(kinds.contains(kind.as_str()));
    }

    // Оптимизации: 4 категории / 12 причин / каталог согласован.
    let categories: Vec<&str> = json.get("optimization_categories").strings();
    assert_eq!(
        categories,
        OptimizationCategory::ALL
            .iter()
            .map(|category| category.as_str())
            .collect::<Vec<_>>()
    );
    let reasons: Vec<&str> = json.get("optimization_reasons").strings();
    assert_eq!(
        reasons,
        OptimizationReason::ALL
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>()
    );
    let reason_catalog = json.get("optimization_catalog").array();
    assert_eq!(reason_catalog.len(), 12);
    for (entry, reason) in reason_catalog.iter().zip(OptimizationReason::ALL.iter()) {
        assert_eq!(entry.get("reason").string(), reason.as_str());
        assert_eq!(entry.get("category").string(), reason.category().as_str());
    }
}

#[test]
fn dump_spec_v3_sections_complete() {
    let dir = workdir("sections");
    let (json, _) = dump_spec(&dir);

    // grammar
    let grammar = json.get("grammar");
    assert_eq!(grammar.get("entry_point").string(), "_start");
    assert_eq!(grammar.get("escapes").strings().len(), 5);
    assert!(grammar.get("reserved").strings().contains(&"fn"));
    assert!(grammar.get("reserved").strings().contains(&"else"));
    assert!(grammar.get("reserved").strings().contains(&"while"));
    let prefixes = grammar.get("reserved_prefixes").strings();
    assert_eq!(prefixes, vec!["__inl_", "__vec_"]);
    let forms = grammar.get("forms").array();
    let form_names: Vec<&str> = forms.iter().map(|form| form.get("name").string()).collect();
    for expected in [
        "fn",
        "inline_fn",
        "let",
        "set",
        "ret",
        "if",
        "else",
        "while",
        "call",
        "op_call",
    ] {
        assert!(form_names.contains(&expected), "нет формы {expected}");
    }
    for form in forms {
        assert!(!form.get("syntax").string().is_empty());
        assert!(!form.get("description").string().is_empty());
    }
    assert_eq!(
        grammar.get("expressions").strings(),
        vec!["int", "float", "str", "ident", "call", "op_call"]
    );
    assert!(!grammar.get("comment").string().is_empty());
    assert!(!grammar.get("identifier").string().is_empty());
    assert!(!grammar.get("integer_literals").string().is_empty());
    assert!(!grammar.get("float_literals").string().is_empty());
    assert!(!grammar.get("string_literals").string().is_empty());

    // semantics
    let semantics = json.get("semantics");
    assert_eq!(semantics.get("implicit_conversions").bool(), false);
    let rules = semantics.get("rules").array();
    assert!(rules.len() >= 18, "мало правил sema: {}", rules.len());
    let codes = all_codes();
    let rule_ids: BTreeSet<&str> = rules.iter().map(|rule| rule.get("id").string()).collect();
    for expected in [
        "entry_point",
        "unique_function_names",
        "no_shadowing",
        "condition_type_i64",
        "let_requires_initializer",
        "return_required",
        "unreachable_code",
        "inline_single_ret_last",
        "inline_not_recursive",
        "inline_not_in_while_condition",
        "inline_not_start",
        "inline_no_alloc_aligned",
        "inline_not_thread_spawn",
        "reserved_prefixes",
        "parameter_type",
        "abi_parameter_limits",
        "unknown_operation",
        "unsupported_instruction",
    ] {
        assert!(rule_ids.contains(expected), "нет правила {expected}");
    }
    for rule in rules {
        assert!(!rule.get("requirement").string().is_empty());
        let diagnostics = rule.get("diagnostics").strings();
        assert!(!diagnostics.is_empty());
        for code in diagnostics {
            assert!(codes.contains(code), "неизвестный код {code} в правиле");
        }
    }
    let conversions: Vec<&str> = semantics.get("conversions").strings();
    assert_eq!(
        conversions,
        vec![
            "f32.to_f64",
            "f32.to_i64",
            "f64.to_f32",
            "f64.to_i64",
            "i64.to_f32",
            "i64.to_f64"
        ]
    );
    // conversions выводятся из operations с категорией conversion.
    let derived: Vec<&str> = json
        .get("operations")
        .array()
        .iter()
        .filter(|op| op.get("category").string() == "conversion")
        .map(|op| op.get("name").string())
        .collect();
    assert_eq!(derived, conversions);
    assert!(!semantics.get("type_rules").strings().is_empty());

    // memory
    let memory = json.get("memory");
    assert_eq!(memory.get("full_memory_safety").bool(), false);
    assert!(!memory.get("model").string().is_empty());
    assert!(!memory.get("objects").strings().is_empty());
    let alloc = memory.get("alloc_aligned");
    assert!(!alloc.get("alignment").string().is_empty());
    assert!(!alloc.get("size_rule").string().is_empty());
    assert!(!alloc.get("storage").string().is_empty());
    assert_eq!(memory.get("atomic").get("alignment_bytes").number(), 8);
    assert_eq!(memory.get("atomic").get("checked_always").bool(), true);
    assert_eq!(memory.get("futex").get("alignment_bytes").number(), 4);
    let bounds = memory.get("bounds_check");
    assert_eq!(bounds.get("flag").string(), "--bounds-check");
    assert_eq!(bounds.get("panic_exit_code").number(), 101);
    assert!(!bounds.get("checks").strings().is_empty());
    assert!(!bounds.get("not_checked").strings().is_empty());
    assert_eq!(bounds.get("mmap_table_entries").number(), MMAP_CAP as u64);
    assert!(!bounds.get("mmap_partial_munmap").string().is_empty());
    assert!(!bounds.get("argv").string().is_empty());
    assert!(!memory.get("load_store_alignment").string().is_empty());

    // limits
    let limits = json.get("limits");
    let compiler = limits.get("compiler");
    assert_eq!(compiler.get("nesting_depth").number(), MAX_NESTING as u64);
    assert_eq!(compiler.get("nesting_depth").number(), 256);
    assert_eq!(compiler.get("source_bytes").number(), 2_097_152);
    assert!(
        !compiler
            .get("source_bytes_note")
            .string()
            .contains("A46-04")
    );
    let abi = limits.get("abi");
    assert_eq!(
        abi.get("max_integer_params").number(),
        MAX_INT_PARAMS as u64
    );
    assert_eq!(
        abi.get("max_vector_float_params").number(),
        MAX_VEC_PARAMS as u64
    );
    assert_eq!(abi.get("max_integer_params").number(), 6);
    assert_eq!(abi.get("max_vector_float_params").number(), 8);
    let runtime = limits.get("runtime");
    assert_eq!(runtime.get("mmap_table_entries").number(), MMAP_CAP as u64);
    assert_eq!(runtime.get("atomic_alignment_bytes").number(), 8);
    assert_eq!(runtime.get("futex_alignment_bytes").number(), 4);
    let model = limits.get("model");
    assert_eq!(
        model.get("slref_default_max_steps").number(),
        DEFAULT_MAX_STEPS
    );
    assert_eq!(model.get("slref_default_max_steps").number(), 50_000_000);
    assert_eq!(
        model.get("slref_max_call_depth").number(),
        MAX_CALL_DEPTH as u64
    );
    assert_eq!(
        model.get("sldiff_default_max_steps").number(),
        DEFAULT_SLDIFF_MAX_STEPS
    );
    assert_eq!(
        model.get("sldiff_default_timeout_ms").number(),
        DEFAULT_SLDIFF_TIMEOUT_MS
    );
    // limits.verification (этап 50): 8 ключей дефолтов верификатора.
    let verification = limits.get("verification");
    assert_eq!(
        verification.get("compile_timeout_ms").number(),
        sandyc::spec::VERIFY_COMPILE_TIMEOUT_MS_DEFAULT
    );
    assert_eq!(
        verification.get("compile_memory_bytes").number(),
        sandyc::spec::VERIFY_COMPILE_MEMORY_BYTES_DEFAULT
    );
    assert_eq!(
        verification.get("run_timeout_ms").number(),
        sandyc::spec::VERIFY_TIMEOUT_MS_DEFAULT
    );
    assert_eq!(
        verification.get("run_memory_bytes").number(),
        sandyc::spec::VERIFY_MEMORY_BYTES_DEFAULT
    );
    assert_eq!(
        verification.get("model_max_steps").number(),
        sandyc::spec::VERIFY_MAX_STEPS_DEFAULT
    );
    assert_eq!(
        verification.get("model_max_output_bytes").number(),
        sandyc::spec::VERIFY_MAX_OUTPUT_BYTES_DEFAULT
    );
    assert_eq!(
        verification.get("model_memory_bytes").number(),
        sandyc::memory::MAX_MEMORY
    );
    assert_eq!(
        verification.get("source_bytes").number(),
        sandyc::limits::MAX_SOURCE_BYTES
    );
    assert_eq!(verification.keys().len(), 8);

    // vectorization
    let vectorization = json.get("vectorization");
    assert_eq!(
        vectorization.get("target_types").strings(),
        vec!["f32", "f64"]
    );
    assert_eq!(
        vectorization.get("loop_forms").strings(),
        vec!["elementwise", "masked", "reduction"]
    );
    assert!(!vectorization.get("requirements").strings().is_empty());
    let disabled_by = vectorization.get("disabled_by").strings();
    assert!(disabled_by.contains(&"--no-vec"));
    assert!(disabled_by.contains(&"--bounds-check"));
    let reasons = vectorization.get("reasons").array();
    assert_eq!(reasons.len(), 12);
    for (entry, reason) in reasons.iter().zip(OptimizationReason::ALL.iter()) {
        assert_eq!(entry.get("reason").string(), reason.as_str());
        assert_eq!(entry.get("category").string(), reason.category().as_str());
        assert!(!entry.get("meaning").string().is_empty());
    }
    assert_eq!(
        vectorization.get("not_implemented").strings(),
        vec![
            "not_implemented_integer_elementwise",
            "not_implemented_float_to_int"
        ]
    );
    assert!(!vectorization.get("float_reassociation").string().is_empty());

    // unsupported
    let unsupported = json.get("unsupported");
    let forbidden: Vec<&str> = json.get("target").get("forbidden").strings();
    assert_eq!(unsupported.get("instruction_sets").strings(), forbidden);
    assert!(!unsupported.get("language").strings().is_empty());
    assert!(!unsupported.get("vector_types").strings().is_empty());
    assert!(!unsupported.get("function_rules").strings().is_empty());
    let ai_commands = unsupported.get("ai_commands").strings();
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("--verify")),
        "этап 50 реализовал --verify: {ai_commands:?}"
    );
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("--context")),
        "этап 48 реализовал --context: {ai_commands:?}"
    );
    assert!(
        !ai_commands
            .iter()
            .any(|cmd| cmd.starts_with("--dump-capabilities")),
        "этап 48 реализовал --dump-capabilities: {ai_commands:?}"
    );
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("--explain")),
        "этап 51 реализовал --explain: {ai_commands:?}"
    );
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("MCP")),
        "этап 52 реализовал MCP-сервер: {ai_commands:?}"
    );
    assert!(
        ai_commands.iter().any(|cmd| cmd.starts_with("docs/ai/*")),
        "docs/ai/* (этап 53) должен остаться в ai_commands: {ai_commands:?}"
    );

    // capabilities
    let capabilities = json.get("capabilities");
    for key in [
        "compile",
        "check",
        "asm_only",
        "dump_spec",
        "llm_json",
        "llm_dump_spec",
        "bounds_check",
        "auto_vectorization",
        "inline",
        "context",
        "dump_capabilities",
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
        !capabilities.get("docs_ai").bool(),
        "capabilities.docs_ai должен быть false"
    );
    assert!(
        capabilities.get("verify").bool(),
        "этап 50: capabilities.verify должен быть true"
    );
    assert_eq!(capabilities.get("report_schema_version").number(), 3);
    assert_eq!(capabilities.get("model_levels").strings().len(), 5);
    assert_eq!(capabilities.get("generator_levels").strings().len(), 6);
}

fn write(dir: &Path, name: &str, src: &str) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(&file, src).unwrap();
    file
}

fn diagnostics(out: &Output) -> (i64, Json) {
    let code = out.status.code().expect("процесс убит сигналом") as i64;
    let (json, _) = parse_json(out);
    (code, json)
}

#[test]
fn dump_spec_v3_consistent_with_compiler_behavior() {
    let dir = workdir("behavior");
    let (manifest, _) = dump_spec(&dir);

    // ABI-лимиты из манифеста совпадают с реальной проверкой sema:
    // 6 целых + 8 f64 параметров — ок; 7 целых и 9 f64 — отказ.
    let ok_src = "(fn f ((a i64)(b i64)(c i64)(d i64)(e i64)(g i64)(h f64)(i f64)(j f64)(k f64)(l f64)(m f64)(n f64)(o f64)) i64 (ret a)) (fn _start () void (sys.exit 0))";
    let file = write(&dir, "abi_ok.sl", ok_src);
    let out = invoke(&dir, &["--llm", "--check", file.to_str().unwrap()]);
    let (code, json) = diagnostics(&out);
    assert_eq!(code, 0, "6 целых + 8 f64 должны проходить: {json:?}");

    let seven_src = "(fn f ((a i64)(b i64)(c i64)(d i64)(e i64)(f i64)(g i64)) i64 (ret a)) (fn _start () void (sys.exit 0))";
    let file = write(&dir, "abi7.sl", seven_src);
    let out = invoke(&dir, &["--llm", "--check", file.to_str().unwrap()]);
    let (code, json) = diagnostics(&out);
    assert_eq!(code, 1);
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_SEMA_INVALID_DECLARATION"
    );
    assert_eq!(
        manifest
            .get("limits")
            .get("abi")
            .get("max_integer_params")
            .number(),
        6
    );

    let nine_src = "(fn f ((a f64)(b f64)(c f64)(d f64)(e f64)(f f64)(g f64)(h f64)(i f64)) f64 (ret a)) (fn _start () void (sys.exit 0))";
    let file = write(&dir, "abi9.sl", nine_src);
    let out = invoke(&dir, &["--llm", "--check", file.to_str().unwrap()]);
    let (_, json) = diagnostics(&out);
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_SEMA_INVALID_DECLARATION"
    );

    // Предел вложенности: MAX_NESTING-2 уровней ещё проходят, MAX_NESTING-1 —
    // нет (глубина учитывает let + внешний expr: n вложений дают n+2).
    let nested = |n: usize| {
        format!(
            "(fn _start () void (let (x i64) {}1{}))",
            "(i64.add 1 ".repeat(n),
            ")".repeat(n)
        )
    };
    let ok_nest = write(&dir, "nest_ok.sl", &nested(MAX_NESTING - 2));
    let out = invoke(&dir, &["--llm", "--check", ok_nest.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "граница вложенности снизу сломана"
    );
    let bad_nest = write(&dir, "nest_bad.sl", &nested(MAX_NESTING - 1));
    let out = invoke(&dir, &["--llm", "--check", bad_nest.to_str().unwrap()]);
    let (_, json) = diagnostics(&out);
    let diag = &json.get("diagnostics").array()[0];
    assert_eq!(diag.get("code").string(), "E_PARSE_INVALID_FORM");
    assert_eq!(
        diag.get("details").get("max_depth").string(),
        MAX_NESTING.to_string()
    );
    assert_eq!(
        manifest
            .get("limits")
            .get("compiler")
            .get("nesting_depth")
            .number(),
        MAX_NESTING as u64
    );

    // runtime stage E_TOOL_FAILED = link для ld, а каталог перечисляет обе стадии.
    let simple = write(&dir, "ok.sl", "(fn _start () void (sys.exit 0))");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .env("SANDY_LD", "/bin/false")
        .args(["--llm", simple.to_str().unwrap(), "-o"])
        .arg(dir.join("out_bin"))
        .output()
        .expect("sandyc не запустился");
    let (code, json) = diagnostics(&out);
    assert_eq!(code, 1);
    let diag = &json.get("diagnostics").array()[0];
    assert_eq!(diag.get("code").string(), "E_TOOL_FAILED");
    assert_eq!(diag.get("stage").string(), "link");
    let catalog = manifest.get("diagnostic_catalog").array();
    let tool_failed = catalog
        .iter()
        .find(|entry| entry.get("code").string() == "E_TOOL_FAILED")
        .unwrap();
    assert_eq!(tool_failed.get("stage").string(), "assemble");
    assert_eq!(
        tool_failed.get("stages").strings(),
        vec!["assemble", "link"]
    );

    // Запрещённая инструкция: подтверждается sema и списком unsupported.
    let unsup = write(
        &dir,
        "unsup.sl",
        "(fn _start () void (let (x i64) (avx2.foo 1)) (sys.exit 0))",
    );
    let out = invoke(&dir, &["--llm", "--check", unsup.to_str().unwrap()]);
    let (_, json) = diagnostics(&out);
    let diag = &json.get("diagnostics").array()[0];
    assert_eq!(diag.get("code").string(), "E_SEMA_UNSUPPORTED_INSTRUCTION");
    assert_eq!(diag.get("details").get("feature").string(), "avx2");
    assert!(
        manifest
            .get("unsupported")
            .get("instruction_sets")
            .strings()
            .contains(&"AVX2")
    );

    // bounds_check: реальный PANIC 101 при выходе за границу.
    let bc_src =
        "(fn _start () void (let (b ptr) (alloc_aligned 64 64)) (store.i64 b 64 7) (sys.exit 0))";
    let bc = write(&dir, "bc.sl", bc_src);
    let bin = dir.join("bc_bin");
    let out = invoke(
        &dir,
        &[
            "--bounds-check",
            bc.to_str().unwrap(),
            "-o",
            bin.to_str().unwrap(),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "сборка --bounds-check");
    let run = Command::new(&bin).output().unwrap();
    assert_eq!(run.status.code(), Some(101));
    assert!(String::from_utf8_lossy(&run.stderr).contains("PANIC"));
    assert_eq!(
        manifest
            .get("memory")
            .get("bounds_check")
            .get("panic_exit_code")
            .number(),
        101
    );
}

#[test]
fn dump_spec_v3_consistent_with_spec_md() {
    let dir = workdir("specmd");
    let (json, _) = dump_spec(&dir);
    let spec = read("SPEC.md");
    // Контракт цели и платформы вынесен в docs/spec/* (этап 59а, E59-01).
    let target = read("docs/spec/target-sandybridge.md");
    let platform = read("docs/spec/platform-linux-x86_64.md");
    let contracts = format!("{spec}\n{target}\n{platform}");

    // Типы, коды диагностик, причины, категории и конверсии описаны в SPEC.md.
    for ty in json.get("types").array() {
        let name = ty.get("name").string();
        assert!(
            spec.contains(&format!("`{name}`")),
            "SPEC.md не упоминает тип `{name}`"
        );
    }
    for code in json.get("diagnostic_codes").strings() {
        assert!(
            spec.contains(&format!("`{code}`")),
            "SPEC.md не упоминает код `{code}`"
        );
    }
    for reason in json.get("optimization_reasons").strings() {
        assert!(
            spec.contains(&format!("`{reason}`")),
            "SPEC.md не упоминает причину `{reason}`"
        );
    }
    for category in json.get("optimization_categories").strings() {
        assert!(
            spec.contains(&format!("`{category}`")),
            "SPEC.md не упоминает категорию `{category}`"
        );
    }
    for conversion in json.get("semantics").get("conversions").strings() {
        assert!(
            spec.contains(&format!("`{conversion}`")),
            "SPEC.md не упоминает конверсию `{conversion}`"
        );
    }

    // Лимиты и запрещённые наборы совпадают с текстом контрактов (SPEC + target + platform).
    let abi = json.get("limits").get("abi");
    assert_eq!(abi.get("max_integer_params").number(), 6);
    assert_eq!(abi.get("max_vector_float_params").number(), 8);
    assert!(contracts.contains("не больше 6 целочисленных"));
    assert!(contracts.contains("не больше 8 векторных/плавающих"));
    assert_eq!(
        json.get("limits")
            .get("compiler")
            .get("nesting_depth")
            .number(),
        256
    );
    assert!(contracts.contains("ограничена 256"));
    assert_eq!(
        json.get("memory")
            .get("bounds_check")
            .get("mmap_table_entries")
            .number(),
        64
    );
    assert!(contracts.contains("64 живых"));
    let forbidden = json.get("target").get("forbidden").strings();
    for feature in forbidden {
        assert!(
            contracts.contains(feature),
            "контракты не упоминают запрещённый набор {feature}"
        );
    }
    // SPEC.md ссылается на схему 3 манифеста и разрешает --llm --dump-spec.
    assert!(spec.contains("схема 4") || spec.contains("схема **4**"));
    assert!(spec.contains("`--llm --dump-spec`") || spec.contains("--llm` с `--dump-spec"));
}

#[test]
fn llm_dump_spec_and_help() {
    let dir = workdir("llm");
    let plain = invoke(&dir, &["--dump-spec"]);
    assert_eq!(plain.status.code(), Some(0));
    let out = invoke(&dir, &["--llm", "--dump-spec"]);
    assert_eq!(out.status.code(), Some(0), "код: {:?}", out.status.code());
    assert!(out.stderr.is_empty());
    assert_eq!(out.stdout, plain.stdout);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

    // Несовместимые с --dump-spec флаги по-прежнему дают E_CLI_CONFLICT.
    let out = invoke(&dir, &["--llm", "--dump-spec", "--no-vec"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_CLI_CONFLICT"
    );

    // Справка: описание схемы 3, --llm --dump-spec больше не конфликт.
    let help_out = invoke(&dir, &["-h"]);
    assert_eq!(help_out.status.code(), Some(0));
    let help = String::from_utf8(help_out.stdout).unwrap();
    assert!(help.contains("spec_version 4"), "{help}");
    assert!(help.contains("--dump-spec"));
    assert!(!help.contains("--diagnostics=text и --dump-spec"), "{help}");
    assert!(
        help.contains("несовместим с --diagnostics=text"),
        "справка --llm: {help}"
    );
}
