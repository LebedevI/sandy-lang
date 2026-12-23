//! Этап 44: стабилизация машинного интерфейса для LLM.
//! Схема отчёта v2 (kind/severity/details/recommendation), режим `--llm`,
//! справка в stdout с кодом 0, манифест `--dump-spec` v2 с каталогами.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const VALID_SRC: &str = "(fn _start () void (print.str \"ok\\n\") (sys.exit 0))\n";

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
            Json::Object(fields) => &fields[key],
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
            Json::Number(n) => *n,
            other => panic!("не число: {other:?}"),
        }
    }

    fn bool(&self) -> bool {
        match self {
            Json::Bool(b) => *b,
            other => panic!("не bool: {other:?}"),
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

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s44_{name}"));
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

fn write_source(dir: &Path, name: &str, src: &str) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(&file, src).unwrap();
    file
}

/// Один JSON-объект в stdout, пустой stderr, ровно одна строка.
fn parse_single_json(out: &Output) -> (Json, String) {
    assert!(
        out.stderr.is_empty(),
        "stderr должен быть пуст: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "stdout: {text}");
    let json = JsonParser::new(text.trim_end()).parse();
    (json, text)
}

fn compile_json(dir: &Path, name: &str, src: &str, extra: &[&str]) -> (Output, Json, String) {
    let file = write_source(dir, name, src);
    let mut args = vec![file.to_str().unwrap(), "--llm"];
    args.extend_from_slice(extra);
    let out = invoke(dir, &args);
    let (json, text) = parse_single_json(&out);
    (out, json, text)
}

fn assert_in_order(text: &str, needles: &[&str]) {
    let mut last = 0usize;
    for needle in needles {
        let found = text[last..]
            .find(needle)
            .unwrap_or_else(|| panic!("в JSON нет `{needle}` после позиции {last}: {text}"));
        last += found + needle.len();
    }
}

#[test]
fn llm_mode_is_json_contract() {
    let dir = workdir("llm");
    let file = write_source(&dir, "prog.sl", VALID_SRC);
    let path = file.to_str().unwrap();

    let out = invoke(&dir, &[path, "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(0));
    let (json, _) = parse_single_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);
    assert_eq!(json.get("status").string(), "ok");
    assert!(json.get("artifact").is_null());

    // --llm без --check собирает ELF и возвращает artifact.
    let out = invoke(&dir, &[path, "--llm"]);
    assert_eq!(out.status.code(), Some(0));
    let (json, _) = parse_single_json(&out);
    assert_eq!(
        json.get("artifact").string(),
        dir.join("prog").to_str().unwrap()
    );
    let run = Command::new(dir.join("prog")).output().unwrap();
    assert_eq!(run.stdout, b"ok\n");

    // --llm идемпотентен с --diagnostics=json; -v подавляется и JSON не ломает.
    let out = invoke(&dir, &[path, "--llm", "--check"]);
    let llm_text = String::from_utf8(out.stdout).unwrap();
    let out = invoke(&dir, &[path, "--diagnostics=json", "--check"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), llm_text);
    let out = invoke(&dir, &[path, "--llm", "--diagnostics=json", "--check"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), llm_text);
    let out = invoke(&dir, &[path, "--llm", "--check", "-v"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), llm_text);

    // Конфликты и ошибки CLI в режиме --llm — один JSON-объект и код 2.
    for (args, expected_code, expected_kind) in [
        (
            vec![path, "--llm", "--diagnostics=text"],
            "E_CLI_CONFLICT",
            "cli_conflict",
        ),
        (vec![path, "--llm", "--bogus"], "E_CLI_USAGE", "cli_usage"),
        (vec!["--llm"], "E_CLI_USAGE", "cli_usage"),
    ] {
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let (json, _) = parse_single_json(&out);
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(diagnostic.get("code").string(), expected_code, "{args:?}");
        assert_eq!(diagnostic.get("kind").string(), expected_kind, "{args:?}");
        assert_eq!(diagnostic.get("stage").string(), "cli");
        assert_eq!(diagnostic.get("severity").string(), "error");
        assert!(diagnostic.get("span").is_null());
        assert!(!diagnostic.get("recommendation").string().is_empty());
    }

    // Этап 47 (A46-11): --llm --dump-spec разрешён и печатает тот же манифест.
    let plain = invoke(&dir, &["--dump-spec"]);
    assert_eq!(plain.status.code(), Some(0));
    let out = invoke(&dir, &["--llm", "--dump-spec"]);
    assert_eq!(out.status.code(), Some(0), "код: {:?}", out.status.code());
    assert!(out.stderr.is_empty());
    assert_eq!(out.stdout, plain.stdout);

    // Ошибка исходника в --llm: код 1, тот же контракт одного JSON в stdout.
    let bad = write_source(&dir, "bad.sl", "(fn _start () void (sys.exit missing))\n");
    let out = invoke(&dir, &[bad.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_single_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_SEMA_UNKNOWN_NAME"
    );
}

#[test]
fn help_and_exit_codes() {
    let dir = workdir("help");
    let file = write_source(&dir, "prog.sl", VALID_SRC);
    let path = file.to_str().unwrap();

    for args in [
        vec!["-h"],
        vec!["--help"],
        vec!["--diagnostics=json", "-h"],
        vec!["--llm", "--help"],
        vec!["--dump-spec", "--llm", "-h"],
        vec!["--bogus", "--help"],
    ] {
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(
            out.stderr.is_empty(),
            "{args:?}: stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("--llm"), "{args:?}: {text}");
        assert!(text.contains("--dump-spec"), "{args:?}: {text}");
        assert!(text.contains("--diagnostics=text|json"), "{args:?}: {text}");
        assert!(text.contains("sandyc — компилятор SandyLang"), "{args:?}");
    }

    // Коды 0/1/2 на обычных путях не изменились.
    let out = invoke(&dir, &[path, "--check"]);
    assert_eq!(out.status.code(), Some(0));
    let bad = write_source(&dir, "lex.sl", "@\n");
    let out = invoke(&dir, &[bad.to_str().unwrap(), "--check"]);
    assert_eq!(out.status.code(), Some(1));
    let out = invoke(&dir, &[path, "--check", "-S"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("несовместим"),
        "текстовый конфликт должен остаться в stderr"
    );
    // Отсутствие входа в текстовом режиме — код 2, справка в stderr.
    let out = invoke(&dir, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("не указан входной файл"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn diagnostic_schema_v2_fields() {
    let dir = workdir("fields");

    // Лексика: точный порядок полей, span-объект, details.character.
    let (out, json, text) = compile_json(&dir, "lex.sl", "@\n", &["--check"]);
    assert_eq!(out.status.code(), Some(1));
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_LEX_INVALID_CHAR");
    assert_eq!(diagnostic.get("kind").string(), "lexical");
    assert_eq!(diagnostic.get("severity").string(), "error");
    assert_eq!(diagnostic.get("stage").string(), "lex");
    assert_eq!(diagnostic.get("span").get("line").number(), 1);
    assert_eq!(diagnostic.get("span").get("column").number(), 1);
    assert_eq!(diagnostic.get("details").get("character").string(), "@");
    assert!(!diagnostic.get("recommendation").string().is_empty());
    assert_in_order(
        &text,
        &[
            "\"code\":\"E_LEX_INVALID_CHAR\"",
            "\"kind\":\"lexical\"",
            "\"severity\":\"error\"",
            "\"stage\":\"lex\"",
            "\"message\":",
            "\"span\":{\"line\":1,\"column\":1}",
            "\"details\":{\"character\":\"@\"}",
            "\"recommendation\":",
            "\"suggestions\":[{\"kind\":\"remove_invalid_char\",\"description\":",
            "\"safe\":false,\"certainty\":\"speculative\",\"example\":null}]",
        ],
    );
    assert_eq!(
        diagnostic.get("suggestions").array()[0]
            .get("kind")
            .string(),
        "remove_invalid_char"
    );

    // Синтаксис: неизвестный тип.
    let (_, json, text) = compile_json(
        &dir,
        "type.sl",
        "(fn _start ((a foo)) void (sys.exit 0))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_PARSE_UNKNOWN_TYPE");
    assert_eq!(diagnostic.get("kind").string(), "unknown_type");
    assert_eq!(diagnostic.get("details").get("type").string(), "foo");
    assert_in_order(
        &text,
        &[
            "\"kind\":\"unknown_type\"",
            "\"details\":{\"type\":\"foo\"}",
        ],
    );

    // Sema: встроенная операция — operation/argument/expected/actual.
    let (_, json, _) = compile_json(
        &dir,
        "builtin.sl",
        "(fn _start () void (let (v vec8f) (avx.all_ones_ps)) (sys.exit (i64.add 1 v)))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_TYPE_MISMATCH");
    assert_eq!(diagnostic.get("kind").string(), "type_mismatch");
    let details = diagnostic.get("details");
    assert_eq!(details.get("operation").string(), "i64.add");
    assert_eq!(details.get("argument").string(), "2");
    assert_eq!(details.get("expected").string(), "i64");
    assert_eq!(details.get("actual").string(), "vec8f");

    // Sema: пользовательский вызов — function/parameter/argument/expected/actual.
    let user_mismatch = "(fn f ((a i64)) i64 (ret a)) (fn _start () void (call f (avx.all_ones_ps)) (sys.exit 0))\n";
    let (_, json, text) = compile_json(&dir, "user.sl", user_mismatch, &["--check"]);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("kind").string(), "type_mismatch");
    let details = diagnostic.get("details");
    assert_eq!(details.get("function").string(), "f");
    assert_eq!(details.get("parameter").string(), "a");
    assert_eq!(details.get("argument").string(), "1");
    assert_eq!(details.get("expected").string(), "i64");
    assert_eq!(details.get("actual").string(), "vec8f");
    assert!(
        diagnostic.get("recommendation").string().contains("f"),
        "{text}"
    );

    assert!(!diagnostic.get("recommendation").string().is_empty());
    assert_in_order(
        &text,
        &[
            "\"code\":\"E_SEMA_TYPE_MISMATCH\"",
            "\"recommendation\":",
            "\"suggestions\":[{\"kind\":\"fix_type_mismatch\",",
        ],
    );

    // Sema: неверная арность builtin и пользовательской функции.
    let (_, json, _) = compile_json(
        &dir,
        "arity_builtin.sl",
        "(fn _start () void (sys.exit (i64.add 1)))\n",
        &["--check"],
    );
    let details = json.get("diagnostics").array()[0].get("details");
    assert_eq!(details.get("operation").string(), "i64.add");
    assert_eq!(details.get("expected").string(), "2");
    assert_eq!(details.get("actual").string(), "1");

    let arity_user = "(fn f ((a i64)) i64 (ret a)) (fn _start () void (call f) (sys.exit 0))\n";
    let (_, json, _) = compile_json(&dir, "arity_user.sl", arity_user, &["--check"]);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_ARITY_MISMATCH");
    assert_eq!(diagnostic.get("kind").string(), "arity_mismatch");
    let details = diagnostic.get("details");
    assert_eq!(details.get("function").string(), "f");
    assert_eq!(details.get("expected").string(), "1");
    assert_eq!(details.get("actual").string(), "0");

    // Sema: неизвестное имя (переменная/функция) и неизвестная операция.
    let (_, json, _) = compile_json(
        &dir,
        "name.sl",
        "(fn _start () void (sys.exit missing))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("kind").string(), "unknown_name");
    assert_eq!(diagnostic.get("details").get("name").string(), "missing");
    assert_eq!(
        diagnostic.get("details").get("namespace").string(),
        "variable"
    );

    let (_, json, _) = compile_json(
        &dir,
        "fn.sl",
        "(fn _start () void (call nope) (sys.exit 0))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("kind").string(), "unknown_name");
    assert_eq!(diagnostic.get("details").get("name").string(), "nope");
    assert_eq!(
        diagnostic.get("details").get("namespace").string(),
        "function"
    );

    let (_, json, _) = compile_json(
        &dir,
        "op.sl",
        "(fn _start () void (sys.exit (i64.frob 1 2)))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_UNKNOWN_OPERATION");
    assert_eq!(diagnostic.get("kind").string(), "unknown_operation");
    assert_eq!(
        diagnostic.get("details").get("operation").string(),
        "i64.frob"
    );

    // Sema: запрещённая на Sandy Bridge инструкция — operation/feature.
    let (_, json, _) = compile_json(
        &dir,
        "unsupported.sl",
        "(fn _start () void (sys.exit (i64.add 1 (avx2.frob))))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(
        diagnostic.get("code").string(),
        "E_SEMA_UNSUPPORTED_INSTRUCTION"
    );
    assert_eq!(diagnostic.get("kind").string(), "unsupported_instruction");
    assert_eq!(
        diagnostic.get("details").get("operation").string(),
        "avx2.frob"
    );
    assert_eq!(diagnostic.get("details").get("feature").string(), "avx2");
    assert!(
        diagnostic
            .get("recommendation")
            .string()
            .contains("Sandy Bridge"),
        "{:?}",
        diagnostic.get("recommendation")
    );

    // Sema: недопустимый аргумент alloc_aligned.
    let (_, json, _) = compile_json(
        &dir,
        "alloc.sl",
        "(fn _start () void (let (p ptr) (alloc_aligned 0 64)) (sys.exit 0))\n",
        &["--check"],
    );
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_INVALID_ARGUMENT");
    assert_eq!(diagnostic.get("kind").string(), "invalid_argument");
    let details = diagnostic.get("details");
    assert_eq!(details.get("operation").string(), "alloc_aligned");
    assert_eq!(details.get("argument").string(), "1");
    assert_eq!(details.get("value").string(), "0");
    assert!(details.get("expected").string().contains('>'));

    // IO: span null, структурированные details (operation/path), рекомендация
    // и структурированное предложение check_path.
    let missing = dir.join("no-such-file.sl");
    let out = invoke(&dir, &[missing.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_single_json(&out);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_IO");
    assert_eq!(diagnostic.get("kind").string(), "io");
    assert_eq!(diagnostic.get("stage").string(), "io");
    assert!(diagnostic.get("span").is_null());
    assert_eq!(diagnostic.get("details").get("operation").string(), "read");
    assert!(
        diagnostic
            .get("details")
            .get("path")
            .string()
            .ends_with("no-such-file.sl"),
        "{:?}",
        diagnostic.get("details").get("path")
    );
    assert!(!diagnostic.get("recommendation").string().is_empty());
    let suggestion = &diagnostic.get("suggestions").array()[0];
    assert_eq!(suggestion.get("kind").string(), "check_path");
    assert_eq!(suggestion.get("safe").bool(), false);
    assert_eq!(suggestion.get("certainty").string(), "certain");
    assert!(suggestion.get("example").is_null());

    // Tool: не найден nasm (PATH и HOME без инструментов) — span null, details.tool.
    let src = write_source(&dir, "tool.sl", VALID_SRC);
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&src)
        .arg("--llm")
        .env_remove("SANDY_NASM")
        .env("PATH", "")
        .env("HOME", dir.join("nohome"))
        .output()
        .expect("sandyc");
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_single_json(&out);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_TOOL_NOT_FOUND");
    assert_eq!(diagnostic.get("kind").string(), "tool_not_found");
    assert_eq!(diagnostic.get("stage").string(), "assemble");
    assert_eq!(diagnostic.get("details").get("tool").string(), "nasm");
    assert_eq!(diagnostic.get("details").get("env").string(), "SANDY_NASM");
    assert!(diagnostic.get("span").is_null());
    assert!(
        diagnostic
            .get("recommendation")
            .string()
            .contains("SANDY_NASM")
    );

    // Tool failed: ненулевой код инструмента — details.tool и exit_code.
    let fake_nasm = dir.join("fake-nasm");
    std::fs::write(&fake_nasm, "#!/bin/sh\nexit 3\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_nasm, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&src)
        .arg("--llm")
        .env("SANDY_NASM", &fake_nasm)
        .output()
        .expect("sandyc");
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_single_json(&out);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_TOOL_FAILED");
    assert_eq!(diagnostic.get("details").get("tool").string(), "nasm");
    assert_eq!(diagnostic.get("details").get("exit_code").string(), "3");
    assert_eq!(
        diagnostic.get("details").get("reason").string(),
        "nonzero_exit"
    );
    assert_eq!(diagnostic.get("details").get("env").string(), "SANDY_NASM");
}

#[test]
fn recommendations_use_details_not_message() {
    use sandyc::diagnostic::{DiagnosticCode, recommendation_for};

    let dir = workdir("recommendations");
    let (_, json_a, _) = compile_json(
        &dir,
        "a.sl",
        "(fn _start () void (let (v vec8f) (avx.all_ones_ps)) (sys.exit (i64.add 1 v)))\n",
        &["--check"],
    );
    let rec_a = json_a.get("diagnostics").array()[0]
        .get("recommendation")
        .string()
        .to_string();
    assert!(rec_a.contains("i64.add"));
    assert!(rec_a.contains("i64"));
    assert!(rec_a.contains("vec8f"));

    let (_, json_b, _) = compile_json(
        &dir,
        "b.sl",
        "(fn _start () void (sys.exit (f64.add 1.0 2)))\n",
        &["--check"],
    );
    let rec_b = json_b.get("diagnostics").array()[0]
        .get("recommendation")
        .string()
        .to_string();
    assert!(rec_b.contains("f64.add"));
    assert!(rec_b.contains("f64"));
    assert!(rec_b.contains("i64"));
    assert_ne!(rec_a, rec_b);

    let (_, json_unsupported, _) = compile_json(
        &dir,
        "c.sl",
        "(fn _start () void (sys.exit (i64.add 1 (vfmadd 1 1 1))))\n",
        &["--check"],
    );
    let unsupported = &json_unsupported.get("diagnostics").array()[0];
    assert_eq!(
        unsupported.get("code").string(),
        "E_SEMA_UNSUPPORTED_INSTRUCTION"
    );
    assert_eq!(unsupported.get("details").get("feature").string(), "fma");
    assert!(
        unsupported
            .get("recommendation")
            .string()
            .contains("Sandy Bridge")
    );

    // --dump-spec: базовая рекомендация каталога совпадает с recommendation_for(code, {}).
    let out = invoke(&dir, &["--dump-spec"]);
    assert!(out.status.success());
    let (spec, _) = parse_single_json(&out);
    let catalog = spec.get("diagnostic_catalog").array();
    assert_eq!(catalog.len(), DiagnosticCode::ALL.len());
    let empty = BTreeMap::new();
    for (entry, code) in catalog.iter().zip(DiagnosticCode::ALL.iter()) {
        assert_eq!(entry.get("code").string(), code.as_str());
        assert_eq!(
            entry.get("recommendation").string(),
            recommendation_for(*code, &empty),
            "рекомендация каталога разошлась с recommendation_for({}, {{}})",
            code.as_str()
        );
        assert!(!entry.get("recommendation").string().is_empty());
    }

    // Структурированные предложения зависят только от code + details,
    // а не от текста message (схема отчёта 3, этап 49).
    use sandyc::diagnostic::{Diagnostic, Stage};
    let make = |message: &str| {
        let mut diagnostic =
            Diagnostic::new(DiagnosticCode::SemaTypeMismatch, Stage::Sema, None, message);
        diagnostic
            .details
            .insert("operation", "i64.add".to_string());
        diagnostic.details.insert("argument", "2".to_string());
        diagnostic.details.insert("expected", "i64".to_string());
        diagnostic.details.insert("actual", "f64".to_string());
        diagnostic
    };
    let first = make("первое сообщение");
    let second = make("совсем другой текст");
    assert_eq!(first.suggestions(), second.suggestions());
    assert_eq!(first.suggestions()[0].kind.as_str(), "fix_type_mismatch");
    assert_eq!(first.suggestions()[0].certainty, "speculative");
    assert_eq!(
        first.suggestions()[0].example.as_deref(),
        Some("(f64.to_i64 x)")
    );

    let mut empty = BTreeMap::new();
    empty.insert("operation", "i64.ad".to_string());
    let unknown =
        sandyc::suggestions::suggestions_for(DiagnosticCode::SemaUnknownOperation, &empty);
    assert_eq!(unknown[0].kind.as_str(), "use_known_operation");
    assert_eq!(
        unknown[0].example, None,
        "без details.did_you_mean примера нет"
    );
}

#[test]
fn report_v2_optimizations_and_determinism() {
    let dir = workdir("optimizations");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(root.join("bench/vs_c/b4_axpy_f64.sl")).unwrap();
    let file = write_source(&dir, "b4.sl", &source);
    let path = file.to_str().unwrap();

    let out = invoke(&dir, &[path, "--llm", "-S"]);
    assert_eq!(out.status.code(), Some(0));
    let (json, text) = parse_single_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);
    assert_eq!(
        json.get("artifact").string(),
        dir.join("b4.asm").to_str().unwrap()
    );
    let notes = json.get("optimizations").array();
    assert!(!notes.is_empty(), "{text}");
    let note = notes
        .iter()
        .find(|note| note.get("reason").string() == "applied_elementwise")
        .unwrap_or_else(|| panic!("нет заметки applied_elementwise: {text}"));
    let reason_at = text
        .find("\"reason\":\"applied_elementwise\"")
        .expect("нет applied_elementwise в отчёте");
    let note_start = text[..reason_at]
        .rfind("{\"function\":")
        .expect("нет начала заметки optimizations");
    assert_in_order(
        &text[note_start..],
        &[
            "\"function\":",
            "\"span\":{\"line\":",
            "\"loop_span\":{\"line\":",
            "\"pass\":\"vectorize\"",
            "\"status\":\"applied\"",
            "\"reason\":\"applied_elementwise\"",
            "\"category\":\"applied\"",
        ],
    );
    assert_eq!(note.get("category").string(), "applied");
    assert_eq!(note.get("status").string(), "applied");
    assert!(note.get("span").get("line").number() > 0);
    assert!(note.get("loop_span").get("column").number() > 0);

    // Пустой массив optimizations при --check/--no-vec/--bounds-check.
    for extra in [
        &["--check"][..],
        &["--no-vec", "-S"][..],
        &["--bounds-check", "-S"][..],
    ] {
        let out = invoke(
            &dir,
            &[path, "--llm"]
                .iter()
                .chain(extra.iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        assert_eq!(out.status.code(), Some(0), "{extra:?}");
        let (json, _) = parse_single_json(&out);
        assert!(json.get("optimizations").array().is_empty(), "{extra:?}");
    }

    // Детерминизм: два запуска дают побайтово одинаковый JSON и .asm.
    let first = invoke(&dir, &[path, "--llm", "-S"]);
    let first_asm = std::fs::read(dir.join("b4.asm")).unwrap();
    let second = invoke(&dir, &[path, "--llm", "-S"]);
    assert_eq!(first.stdout, second.stdout);
    assert_eq!(first_asm, std::fs::read(dir.join("b4.asm")).unwrap());

    // Text-режим не изменился: путь .asm в stdout, stderr пуст, .asm тот же.
    let text = invoke(&dir, &[path, "-S"]);
    assert_eq!(text.status.code(), Some(0));
    assert!(text.stderr.is_empty());
    assert_eq!(
        String::from_utf8(text.stdout).unwrap().trim(),
        dir.join("b4.asm").to_str().unwrap()
    );
    assert_eq!(first_asm, std::fs::read(dir.join("b4.asm")).unwrap());
}

#[test]
fn dump_spec_v2_catalog() {
    use sandyc::diagnostic::{DiagnosticCode, DiagnosticKind};
    use sandyc::vectorize::{OptimizationCategory, OptimizationReason};

    let dir = workdir("spec");
    let first = invoke(&dir, &["--dump-spec"]);
    let second = invoke(&dir, &["--dump-spec"]);
    assert!(first.status.success());
    assert!(first.status.code() == Some(0));
    assert_eq!(first.stdout, second.stdout);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "манифест создал файлы"
    );
    let (json, text) = parse_single_json(&first);

    assert_eq!(json.get("spec_version").number(), 3);
    assert_eq!(json.get("report_schema_version").number(), 3);
    // Порядок полей манифеста зафиксирован (SPEC §10.1): 12 ключей схемы 2
    // без изменений + 7 разделов схемы 3 в фиксированном порядке (этап 47).
    assert_in_order(
        &text,
        &[
            "\"spec_version\":3",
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
    assert_eq!(json.get("types").array().len(), 11);
    let operations = json.get("operations").array();
    assert_eq!(operations.len(), 171);
    for pair in operations.windows(2) {
        assert!(pair[0].get("name").string() < pair[1].get("name").string());
    }

    // diagnostic_codes и diagnostic_catalog согласованы по составу и порядку.
    let codes: Vec<&str> = json
        .get("diagnostic_codes")
        .array()
        .iter()
        .map(Json::string)
        .collect();
    assert_eq!(codes.len(), 23);
    assert_eq!(
        codes,
        DiagnosticCode::ALL
            .iter()
            .map(|code| code.as_str())
            .collect::<Vec<_>>()
    );
    let catalog = json.get("diagnostic_catalog").array();
    assert_eq!(catalog.len(), 23);
    assert!(
        text.contains(
            "\"diagnostic_catalog\":[{\"code\":\"E_CLI_USAGE\",\"kind\":\"cli_usage\",\"severity\":\"error\",\"stage\":\"cli\",\"recommendation\":\""
        ),
        "порядок полей diagnostic_catalog: {text}"
    );
    let mut kinds = Vec::new();
    for (entry, code) in catalog.iter().zip(DiagnosticCode::ALL.iter()) {
        assert_eq!(entry.get("code").string(), code.as_str());
        assert_eq!(entry.get("kind").string(), code.kind().as_str());
        assert_eq!(entry.get("severity").string(), "error");
        assert_eq!(entry.get("stage").string(), code.stage().as_str());
        assert!(!entry.get("recommendation").string().is_empty());
        let stages = entry.get("stages").array();
        assert!(!stages.is_empty());
        assert_eq!(stages[0].string(), code.stage().as_str());
        if !kinds.contains(&entry.get("kind").string()) {
            kinds.push(entry.get("kind").string());
        }
    }
    assert_eq!(kinds.len(), 19);
    for kind in DiagnosticKind::ALL {
        assert!(kinds.contains(&kind.as_str()), "нет kind {}", kind.as_str());
    }

    // Категории и причины: 4 и 12, optimization_catalog согласован с причинами.
    let categories: Vec<&str> = json
        .get("optimization_categories")
        .array()
        .iter()
        .map(Json::string)
        .collect();
    assert_eq!(
        categories,
        OptimizationCategory::ALL
            .iter()
            .map(|category| category.as_str())
            .collect::<Vec<_>>()
    );
    let reasons: Vec<&str> = json
        .get("optimization_reasons")
        .array()
        .iter()
        .map(Json::string)
        .collect();
    assert_eq!(reasons.len(), 12);
    let reason_catalog = json.get("optimization_catalog").array();
    assert_eq!(reason_catalog.len(), 12);
    assert!(
        text.contains(
            "\"optimization_catalog\":[{\"reason\":\"applied_elementwise\",\"category\":\"applied\"}"
        ),
        "порядок полей optimization_catalog: {text}"
    );
    for ((entry, reason), expected) in reason_catalog
        .iter()
        .zip(OptimizationReason::ALL.iter())
        .zip(reasons.iter())
    {
        assert_eq!(entry.get("reason").string(), *expected);
        assert_eq!(entry.get("reason").string(), reason.as_str());
        assert_eq!(entry.get("category").string(), reason.category().as_str());
    }

    // Конфликты с --dump-spec: E_CLI_CONFLICT и код 2; с --diagnostics=json — JSON.
    // Комбинация --dump-spec --llm с этапа 47 разрешена (A46-11) и проверена
    // в llm_mode_is_json_contract.
    let file = write_source(&dir, "prog.sl", VALID_SRC);
    for (args, expect_json) in [
        (vec!["--dump-spec", "--no-vec", "--diagnostics=json"], true),
        (vec!["--dump-spec", file.to_str().unwrap()], false),
    ] {
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        if expect_json {
            let (json, _) = parse_single_json(&out);
            let diagnostic = &json.get("diagnostics").array()[0];
            assert_eq!(diagnostic.get("code").string(), "E_CLI_CONFLICT");
            assert_eq!(diagnostic.get("kind").string(), "cli_conflict");
        } else {
            assert!(out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("несовместим"));
        }
    }
}
