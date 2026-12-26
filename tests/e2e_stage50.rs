//! Этап 50: верификация программ и безопасность недоверенного ввода.
//!
//! Проверяет `sandyc --llm --verify [--allow-exec]` (отчёт схемы 1
//! `kind: "verification"`): совпадение с эталонной моделью L1–L5 по
//! exit_status/stdout/stderr, политику исполнения по умолчанию запретительную,
//! статусы unsupported/undefined/nondeterministic/error/timeout/limit/denied,
//! лимиты входа (2 МиБ), компиляции, исполнения и модели, repro при
//! расхождении/таймауте/лимите, чистую функцию сравнения, CLI-конфликты,
//! обновлённый `--dump-spec`/`capabilities`/`--context`, экранирование JSON и
//! закрытие этапа в реестрах документации.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::sema::BUILTIN_OPS;
use sandyc::verify::{
    EXTERNAL_EFFECT_OPS, NONDETERMINISTIC_OPS, RunOutcome, UNSUPPORTED_MODEL_OPS, Verdict,
    compare_observables,
};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const SLREF: &str = env!("CARGO_BIN_EXE_slref");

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
        self.array().iter().map(|value| value.string()).collect()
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s50_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, name: &str, src: &str) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(&file, src).unwrap();
    file
}

fn invoke(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("компилятор не запустился")
}

fn invoke_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(dir).args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.output().expect("компилятор не запустился")
}

fn parse_json(out: &Output) -> (Json, String) {
    let text = String::from_utf8(out.stdout.clone()).expect("stdout не UTF-8");
    assert!(
        text.ends_with('\n'),
        "вывод обязан заканчиваться одним переводом строки"
    );
    assert_eq!(
        text.matches('\n').count(),
        1,
        "вывод — ровно один JSON-объект одной строкой"
    );
    let json = JsonParser::new(text.trim_end()).parse();
    (json, text)
}

fn verify_ok(dir: &Path, args: &[&str]) -> (Json, String) {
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

fn verify_json(dir: &Path, args: &[&str]) -> (Json, String, Option<i32>) {
    let out = invoke(dir, args);
    assert!(
        out.stderr.is_empty(),
        "{args:?}: stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (json, text) = parse_json(&out);
    (json, text, out.status.code())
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

fn file_name(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn verify_examples_schema_order_and_determinism() {
    let dir = repo();
    let tmp = workdir("tmp_verified");
    let tmp_s = tmp.to_str().unwrap();
    let cases: [(&str, &[&str]); 4] = [
        ("examples/exit42.sl", &["L1", "L2"]),
        ("examples/02_while_sum.sl", &["L1", "L2"]),
        ("examples/03_vec8f.sl", &["L1", "L2", "L3", "L4"]),
        ("examples/demo_report.sl", &["L1", "L2", "L3", "L4"]),
    ];
    for (file, expected_levels) in cases {
        let out = invoke_env(
            &dir,
            &[file, "--llm", "--verify", "--allow-exec"],
            &[("TMPDIR", tmp_s)],
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "{file}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{file}: stderr не пуст");
        let (json, text) = parse_json(&out);

        assert_eq!(json.get("schema_version").number(), 1);
        assert_eq!(json.get("kind").string(), "verification");
        assert_eq!(json.get("spec_version").number(), 4);
        assert_eq!(
            json.get("compiler_version").string(),
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(json.get("status").string(), "verified");
        assert!(json.get("reason").is_null());
        assert_eq!(json.get("file").string(), file);

        let policy = json.get("policy");
        assert_eq!(policy.get("execute").bool(), true);
        assert_eq!(policy.get("flag").string(), "--allow-exec");
        assert_eq!(policy.get("default").string(), "deny");

        let limits = json.get("limits");
        assert_eq!(limits.keys().len(), 8);
        assert_eq!(limits.get("source_bytes").number(), 2_097_152);
        assert_eq!(limits.get("model_memory_bytes").number(), 268_435_456);
        assert_in_order(
            &text,
            &[
                "\"limits\":{\"source_bytes\":2097152,\"compile_timeout_ms\":",
                "\"compile_memory_bytes\":",
                "\"run_timeout_ms\":",
                "\"run_memory_bytes\":",
                "\"model_max_steps\":",
                "\"model_max_output_bytes\":",
                "\"model_memory_bytes\":268435456}",
            ],
        );

        let coverage = json.get("coverage");
        assert_eq!(coverage.keys().len(), 7);
        assert_in_order(
            &text,
            &[
                "\"coverage\":{\"model_levels\":[",
                "\"generator_levels\":[",
                "\"levels_used\":[",
                "\"operations\":[",
                "\"nondeterministic\":[",
                "\"external_effects\":[",
                "\"unsupported\":[",
            ],
        );
        assert_eq!(
            coverage.get("model_levels").strings(),
            vec!["L1", "L2", "L3", "L4", "L5"]
        );
        assert_eq!(
            coverage.get("generator_levels").strings(),
            vec!["L1", "L2", "L3", "L4", "L5", "L6"]
        );
        assert_eq!(
            coverage.get("levels_used").strings(),
            expected_levels.to_vec()
        );
        assert!(coverage.get("operations").strings().contains(&"sys.exit"));
        assert!(coverage.get("nondeterministic").array().is_empty());
        assert!(coverage.get("external_effects").array().is_empty());
        assert!(coverage.get("unsupported").array().is_empty());

        let model = json.get("model");
        assert_eq!(model.keys().len(), 5);
        assert_in_order(
            &text,
            &[
                "\"model\":{\"status\":\"completed\",\"outcome\":\"exit\",\"exit_code\":",
                "\"signal\":null,\"steps\":",
            ],
        );
        assert_eq!(model.get("status").string(), "completed");
        assert_eq!(model.get("outcome").string(), "exit");
        assert!(model.get("signal").is_null());
        assert!(model.get("steps").number() > 0);

        let native = json.get("native");
        assert_eq!(native.keys().len(), 4);
        assert_in_order(
            &text,
            &["\"native\":{\"status\":\"completed\",\"outcome\":\"exit\""],
        );
        assert_eq!(native.get("status").string(), "completed");
        assert_eq!(native.get("outcome").string(), "exit");
        assert_eq!(
            native.get("exit_code").number(),
            model.get("exit_code").number()
        );

        let comparison = json.get("comparison");
        assert_eq!(comparison.keys().len(), 4);
        assert_eq!(comparison.get("full_equivalence").bool(), false);
        assert_eq!(
            comparison.get("scope").strings(),
            vec!["exit_status", "stdout", "stderr"]
        );
        let observables = comparison.get("observables").array();
        assert_eq!(observables.len(), 4);
        assert_eq!(observables[0].get("name").string(), "exit_status");
        assert_eq!(observables[0].get("status").string(), "match");
        assert_eq!(
            observables[0].get("model").string(),
            observables[0].get("native").string()
        );
        assert_eq!(observables[1].get("name").string(), "stdout");
        assert_eq!(observables[1].get("status").string(), "match");
        assert_eq!(
            observables[1].get("model_bytes").number(),
            observables[1].get("native_bytes").number()
        );
        assert_eq!(observables[2].get("name").string(), "stderr");
        assert_eq!(observables[2].get("status").string(), "match");
        assert_eq!(observables[3].get("name").string(), "memory_effects");
        assert_eq!(observables[3].get("status").string(), "not_compared");
        assert_eq!(observables[3].get("reason").string(), "not_observable");
        assert!(comparison.get("differences").array().is_empty());
        assert!(json.get("diagnostics").array().is_empty());
        assert!(json.get("repro").is_null());

        // Фиксированный порядок полей верхнего уровня.
        assert_in_order(
            &text,
            &[
                "\"schema_version\":1",
                "\"kind\":\"verification\"",
                "\"spec_version\":4",
                &format!("\"compiler_version\":\"{}\"", env!("CARGO_PKG_VERSION")),
                "\"status\":\"verified\"",
                "\"reason\":null",
                &format!("\"file\":\"{file}\""),
                "\"policy\":{",
                "\"limits\":{",
                "\"coverage\":{",
                "\"model\":{",
                "\"native\":{",
                "\"comparison\":{",
                "\"diagnostics\":[]",
                "\"repro\":null",
            ],
        );

        // demo_report печатает непустой stdout — сравнение реально не пустое.
        if file.ends_with("demo_report.sl") {
            assert!(
                observables[1].get("model_bytes").number() > 0,
                "demo_report обязан печатать в stdout"
            );
        }

        // Детерминизм: повторный прогон байт-идентичен.
        let again = invoke_env(
            &dir,
            &[file, "--llm", "--verify", "--allow-exec"],
            &[("TMPDIR", tmp_s)],
        );
        assert_eq!(again.status.code(), Some(0));
        assert_eq!(again.stdout, out.stdout, "{file}: отчёт недетерминирован");
    }
    assert_eq!(
        std::fs::read_dir(&tmp).unwrap().count(),
        0,
        "временные каталоги sandyc-verify-* обязаны удаляться"
    );
}

#[test]
fn verify_denied_by_default_and_no_artifacts() {
    let dir = workdir("denied");
    let tmp = workdir("denied_tmp");
    let src = write(
        &dir,
        "prog.sl",
        "(fn _start () void (let (x i64) 40) (sys.exit x))\n",
    );
    let out = invoke_env(
        &dir,
        &[src.to_str().unwrap(), "--llm", "--verify"],
        &[("TMPDIR", tmp.to_str().unwrap())],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("status").string(), "denied");
    assert_eq!(json.get("reason").string(), "execution_denied");
    assert_eq!(json.get("policy").get("execute").bool(), false);
    assert_eq!(json.get("model").get("status").string(), "completed");
    assert_eq!(json.get("model").get("exit_code").number(), 40);
    assert_eq!(json.get("native").get("status").string(), "not_run");
    assert!(json.get("native").get("exit_code").is_null());
    let comparison = json.get("comparison");
    for obs in comparison.get("observables").array() {
        assert_eq!(obs.get("status").string(), "not_compared");
    }
    assert_eq!(
        comparison.get("observables").array()[0]
            .get("reason")
            .string(),
        "execution_denied"
    );
    assert_eq!(
        comparison.get("observables").array()[3]
            .get("reason")
            .string(),
        "not_observable"
    );
    assert!(comparison.get("differences").array().is_empty());
    assert!(json.get("repro").is_null());
    // Артефактов рядом с исходником нет, временный каталог не создавался.
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["prog.sl".to_string()]);
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
}

#[test]
fn verify_unsupported_and_undefined() {
    let dir = workdir("unsupported");
    let rsqrt = write(
        &dir,
        "rsqrt.sl",
        "(fn _start () void\n  (let (v vec8f) (avx.broadcast_ss (i64.to_f32 4)))\n  (let (r vec8f) (avx.rsqrt_ps v))\n  (avx.store_ps (alloc_aligned 64 64) 0 r)\n  (sys.exit 0))\n",
    );
    for extra in [&[][..], &["--allow-exec"][..]] {
        let mut args = vec![rsqrt.to_str().unwrap(), "--llm", "--verify"];
        args.extend_from_slice(extra);
        let (json, _, code) = verify_json(&dir, &args);
        assert_eq!(code, Some(1));
        assert_eq!(json.get("status").string(), "unsupported");
        assert_eq!(json.get("reason").string(), "model_unsupported");
        assert_eq!(json.get("model").get("status").string(), "unsupported");
        assert_eq!(json.get("native").get("status").string(), "not_run");
        let unsupported = json.get("coverage").get("unsupported").array();
        assert_eq!(unsupported.len(), 1);
        assert_eq!(unsupported[0].get("operation").string(), "avx.rsqrt_ps");
        assert_eq!(unsupported[0].get("line").number(), 3);
        assert!(unsupported[0].get("column").number() > 0);
        assert_eq!(
            json.get("comparison").get("observables").array()[0]
                .get("reason")
                .string(),
            "model_unsupported"
        );
    }

    let ctz = write(
        &dir,
        "ctz.sl",
        "(fn _start () void\n  (let (x i64) (i64.ctz 0))\n  (sys.exit x))\n",
    );
    let (json, _, code) = verify_json(
        &dir,
        &[ctz.to_str().unwrap(), "--llm", "--verify", "--allow-exec"],
    );
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "unsupported");
    assert_eq!(json.get("reason").string(), "model_undefined");
    assert_eq!(json.get("model").get("status").string(), "undefined");
    assert_eq!(json.get("native").get("status").string(), "not_run");
    assert!(json.get("coverage").get("unsupported").array().is_empty());
}

#[test]
fn verify_nondeterministic_and_external_effects() {
    let dir = workdir("nondet");
    let time = write(
        &dir,
        "time.sl",
        "(fn _start () void\n  (let (t i64) (time.now_ns))\n  (sys.exit 0))\n",
    );
    let (json, _, code) = verify_json(
        &dir,
        &[time.to_str().unwrap(), "--llm", "--verify", "--allow-exec"],
    );
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "nondeterministic");
    assert_eq!(json.get("reason").string(), "nondeterministic_operation");
    assert_eq!(json.get("model").get("status").string(), "not_run");
    assert_eq!(json.get("native").get("status").string(), "not_run");
    let sites = json.get("coverage").get("nondeterministic").array();
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].get("operation").string(), "time.now_ns");
    assert_eq!(sites[0].get("line").number(), 2);
    assert_eq!(
        json.get("comparison").get("observables").array()[0]
            .get("reason")
            .string(),
        "nondeterministic_operation"
    );

    let threads = write(
        &dir,
        "threads.sl",
        "(fn worker ((arg ptr)) void\n  (ret))\n(fn _start () void\n  (let (st ptr) (alloc_aligned 65536 64))\n  (let (t i64) (thread.spawn worker st st))\n  (sys.exit 0))\n",
    );
    let (json, _, code) = verify_json(
        &dir,
        &[
            threads.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
        ],
    );
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "nondeterministic");
    assert_eq!(json.get("reason").string(), "nondeterministic_operation");
    assert_eq!(
        json.get("coverage").get("nondeterministic").array()[0]
            .get("operation")
            .string(),
        "thread.spawn"
    );
    assert_eq!(json.get("native").get("status").string(), "not_run");

    let io = write(
        &dir,
        "io.sl",
        "(fn _start () void\n  (let (fd i64) (sys.open \"/nonexistent\" 0 0))\n  (sys.exit 0))\n",
    );
    let (json, _, code) = verify_json(
        &dir,
        &[io.to_str().unwrap(), "--llm", "--verify", "--allow-exec"],
    );
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "nondeterministic");
    assert_eq!(json.get("reason").string(), "external_effect_operation");
    assert_eq!(json.get("native").get("status").string(), "not_run");
    let effects = json.get("coverage").get("external_effects").array();
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].get("operation").string(), "sys.open");
    assert_eq!(
        json.get("comparison").get("observables").array()[0]
            .get("reason")
            .string(),
        "external_effect_operation"
    );

    // Списки классов сверены с реестром операций (ни одного вымышленного имени).
    for (list, label) in [
        (NONDETERMINISTIC_OPS, "nondeterministic"),
        (EXTERNAL_EFFECT_OPS, "external_effects"),
        (UNSUPPORTED_MODEL_OPS, "unsupported"),
    ] {
        assert!(!list.is_empty(), "{label}: список пуст");
        for name in list {
            assert!(
                BUILTIN_OPS.iter().any(|op| op.name == *name),
                "{label}: операции `{name}` нет в BUILTIN_OPS"
            );
        }
    }
}

#[test]
fn verify_source_errors_and_source_limit() {
    let dir = workdir("source_errors");
    let tmp = workdir("source_errors_tmp");
    let tmp_env = [("TMPDIR", tmp.to_str().unwrap())];

    // Ошибка sema → status error, reason compile_error, диагностика схемы 3.
    let sema_err = write(&dir, "sema.sl", "(fn _start () void (sys.exit missing))\n");
    let (json, _, code) = verify_json(&dir, &[sema_err.to_str().unwrap(), "--llm", "--verify"]);
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("reason").string(), "compile_error");
    assert_eq!(json.get("model").get("status").string(), "not_run");
    assert_eq!(json.get("native").get("status").string(), "not_run");
    let diagnostics = json.get("diagnostics").array();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert!(diagnostics[0].get("suggestions").array().len() >= 1);
    assert!(json.get("coverage").get("levels_used").array().is_empty());

    // Ошибка парсера → тоже compile_error (несколько диагностик).
    let parse_err = write(&dir, "parse.sl", "(fn _start () void (sys.exit 0)\n");
    let (json, _, code) = verify_json(&dir, &[parse_err.to_str().unwrap(), "--llm", "--verify"]);
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("reason").string(), "compile_error");
    assert!(!json.get("diagnostics").array().is_empty());

    // Ровно 2 МиБ читается (ошибка sema, не лимит), 2 МиБ + 1 — отвергается.
    let exact = dir.join("exact.sl");
    let mut exact_bytes = " ".repeat(2_097_152).into_bytes();
    // В конце — валидный комментарий-пустышка, чтобы текст был валидным UTF-8.
    exact_bytes.extend_from_slice(b"");
    std::fs::write(&exact, &exact_bytes).unwrap();
    let out = invoke_env(
        &dir,
        &[exact.to_str().unwrap(), "--llm", "--verify"],
        &tmp_env,
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("reason").string(), "compile_error");

    let huge = dir.join("huge.sl");
    let mut huge_bytes = " ".repeat(2_097_153).into_bytes();
    huge_bytes.push(b'\n');
    std::fs::write(&huge, &huge_bytes).unwrap();
    let out = invoke_env(
        &dir,
        &[huge.to_str().unwrap(), "--llm", "--verify"],
        &tmp_env,
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("reason").string(), "source_too_large");
    assert_eq!(json.get("model").get("status").string(), "not_run");
    assert_eq!(json.get("native").get("status").string(), "not_run");
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_IO");
    assert_eq!(
        diagnostic.get("details").get("reason").string(),
        "too_large"
    );
    assert_eq!(diagnostic.get("details").get("limit").string(), "2097152");
    assert_eq!(diagnostic.get("details").get("operation").string(), "read");

    // Тот же лимит действует для обычной сборки, --check и --context.
    let out = invoke(&dir, &[huge.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 3);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "too_large"
    );
    let out = invoke(&dir, &["--llm", "--context", huge.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "too_large"
    );
    let out = Command::new(SLREF)
        .arg(huge.to_str().unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("слишком большой"),
        "slref: {}",
        file_name(&out)
    );

    // Битый UTF-8 и отсутствующий файл.
    let invalid = dir.join("invalid.sl");
    std::fs::write(&invalid, [0xff, 0xfe, b'\n']).unwrap();
    let (json, _, code) = verify_json(&dir, &[invalid.to_str().unwrap(), "--llm", "--verify"]);
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("reason").string(), "io_error");
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "invalid_utf8"
    );
    let missing = dir.join("no-such.sl");
    let (json, _, code) = verify_json(&dir, &[missing.to_str().unwrap(), "--llm", "--verify"]);
    assert_eq!(code, Some(1));
    assert_eq!(json.get("reason").string(), "io_error");
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "not_found"
    );
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
}

#[test]
fn verify_model_step_and_output_limits() {
    let dir = workdir("model_limits");
    let repro = dir.join("repro");
    let repro_s = repro.to_str().unwrap();

    let spin = write(
        &dir,
        "spin.sl",
        "(fn _start () void\n  (let (i i64) 0)\n  (while (i64.lt i 10)\n    (set i (i64.add i 0)))\n  (sys.exit 0))\n",
    );
    let (json, _, code) = verify_json(
        &dir,
        &[
            spin.to_str().unwrap(),
            "--llm",
            "--verify",
            "--max-steps",
            "1000",
            "--repro-dir",
            repro_s,
        ],
    );
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "limit");
    assert_eq!(json.get("reason").string(), "model_step_limit");
    assert_eq!(json.get("model").get("status").string(), "step_limit");
    assert_eq!(json.get("model").get("steps").number(), 1001);
    assert_eq!(json.get("native").get("status").string(), "not_run");
    // Натив не участвовал — repro не пишется, каталог не создаётся.
    assert!(json.get("repro").is_null());
    assert!(!repro.exists());
    assert_eq!(
        json.get("comparison").get("observables").array()[0]
            .get("reason")
            .string(),
        "model_step_limit"
    );

    let chatty = write(
        &dir,
        "chatty.sl",
        "(fn _start () void\n  (let (i i64) 0)\n  (while (i64.lt i 1000000)\n    (print.i64 i)\n    (set i (i64.add i 1)))\n  (sys.exit 0))\n",
    );
    let (json, _, code) = verify_json(
        &dir,
        &[
            chatty.to_str().unwrap(),
            "--llm",
            "--verify",
            "--max-steps",
            "1000000",
            "--max-output-bytes",
            "16",
        ],
    );
    assert_eq!(code, Some(1));
    assert_eq!(json.get("status").string(), "limit");
    assert_eq!(json.get("reason").string(), "model_output_limit");
    assert_eq!(json.get("model").get("status").string(), "output_limit");
    assert_eq!(json.get("native").get("status").string(), "not_run");
    assert_eq!(
        json.get("limits").get("model_max_output_bytes").number(),
        16
    );
}

#[test]
fn verify_compile_limits_and_compile_error() {
    let dir = workdir("compile_limits");
    let tmp = workdir("compile_limits_tmp");
    let tmp_s = tmp.to_str().unwrap();
    let src = repo().join("examples/exit42.sl");
    let src_s = src.to_str().unwrap().to_string();

    // Таймаут компиляции 1 мс.
    let out = invoke_env(
        &dir,
        &[
            &src_s,
            "--llm",
            "--verify",
            "--allow-exec",
            "--compile-timeout-ms",
            "1",
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "timeout");
    assert_eq!(json.get("reason").string(), "compile_timeout");
    assert_eq!(json.get("model").get("status").string(), "completed");
    assert_eq!(json.get("native").get("status").string(), "compile_timeout");
    assert_eq!(
        json.get("comparison").get("observables").array()[0]
            .get("reason")
            .string(),
        "compile_timeout"
    );
    assert_eq!(json.get("limits").get("compile_timeout_ms").number(), 1);

    // Лимит памяти компиляции 1 МиБ.
    let out = invoke_env(
        &dir,
        &[
            &src_s,
            "--llm",
            "--verify",
            "--allow-exec",
            "--compile-memory-bytes",
            "1048576",
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "limit");
    assert_eq!(json.get("reason").string(), "compile_memory_limit");
    assert_eq!(
        json.get("native").get("status").string(),
        "compile_memory_limit"
    );

    // Ошибка инструмента (nasm=/bin/false) → compile_failed с native.error.
    let out = invoke_env(
        &dir,
        &[&src_s, "--llm", "--verify", "--allow-exec"],
        &[("TMPDIR", tmp_s), ("SANDY_NASM", "/bin/false")],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("reason").string(), "compile_failed");
    assert_eq!(json.get("native").get("status").string(), "compile_error");
    let error = json.get("native").get("error");
    assert_eq!(error.get("exit_code").number(), 1);
    assert!(error.get("signal").is_null());
    let preview = error.get("preview").string();
    assert!(preview.contains("E_TOOL_FAILED"), "preview: {preview}");
    assert!(
        !preview.contains("sandyc-verify-"),
        "временный путь в отчёте: {preview}"
    );
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
}

#[test]
fn verify_native_timeout_memory_limit_and_repro() {
    let dir = workdir("native_limits");
    let tmp = workdir("native_limits_tmp");
    let tmp_s = tmp.to_str().unwrap();
    // Натив обязан не успевать за --timeout-ms 1 на любом раннере: 32
    // вложенных i64.div на итерацию (модель тратит ~3 шага на итерацию, натив —
    // ~32 idiv), поэтому порог не зависит от скорости CPU.
    let mut expr = String::from("s");
    for _ in 0..32 {
        expr = format!("(i64.div {expr} 3)");
    }
    let slow_src = format!(
        "(fn _start () void\n  (let (i i64) 0)\n  (let (s i64) 1000000)\n  (while (i64.lt i 20000)\n    (set s {expr})\n    (set i (i64.add i 1)))\n  (sys.exit 0))\n"
    );
    let slow_src = slow_src.as_str();
    let slow = write(&dir, "slow.sl", slow_src);
    let repro = dir.join("repro");

    let out = invoke_env(
        &dir,
        &[
            slow.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
            "--timeout-ms",
            "1",
            "--max-steps",
            "50000000",
            "--repro-dir",
            repro.to_str().unwrap(),
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "timeout");
    assert_eq!(json.get("reason").string(), "native_timeout");
    assert_eq!(json.get("model").get("status").string(), "completed");
    assert_eq!(json.get("model").get("exit_code").number(), 0);
    assert_eq!(json.get("native").get("status").string(), "timeout");
    assert!(json.get("native").get("exit_code").is_null());
    // Сравнение отражает наблюдавшееся: exit_status mismatch с native=timeout.
    let comparison = json.get("comparison");
    let observables = comparison.get("observables").array();
    assert_eq!(observables[0].get("status").string(), "mismatch");
    assert_eq!(observables[0].get("model").string(), "exit:0");
    assert_eq!(observables[0].get("native").string(), "timeout");
    let differences = comparison.get("differences").array();
    assert_eq!(differences.len(), 1);
    assert_eq!(differences[0].get("observable").string(), "exit_status");
    assert_eq!(differences[0].get("kind").string(), "value_mismatch");
    assert_eq!(differences[0].get("model").string(), "exit:0");
    assert_eq!(differences[0].get("native").string(), "timeout");

    // repro: исходник байт-в-байт и текстовый отчёт с нужными разделами.
    let repro_json = json.get("repro");
    assert_eq!(repro_json.get("dir").string(), repro.to_str().unwrap());
    let source_path = PathBuf::from(repro_json.get("source").string());
    let report_path = PathBuf::from(repro_json.get("report").string());
    assert_eq!(source_path, repro.join("slow.sl"));
    assert_eq!(report_path, repro.join("slow.report.txt"));
    assert_eq!(
        std::fs::read(&source_path).unwrap(),
        slow_src.as_bytes(),
        "repro-исходник обязан совпадать байт-в-байт"
    );
    let report = std::fs::read_to_string(&report_path).unwrap();
    let source_line = report
        .lines()
        .find(|line| line.starts_with("source: "))
        .expect("в отчёте нет строки source:");
    assert!(source_line.ends_with("slow.sl"), "source: {source_line}");
    for needle in [
        &format!("compiler: sandyc {}", env!("CARGO_PKG_VERSION")),
        "status: timeout",
        "reason: native_timeout",
        "differences:",
        "observable=exit_status",
        "native=timeout",
        "limits: source_bytes=2097152",
    ] {
        assert!(
            report.contains(needle),
            "в отчёте нет `{needle}`:\n{report}"
        );
    }
    let command = repro_json.get("command").string();
    assert!(command.contains("--verify") && command.contains("--allow-exec"));
    // Повторный запуск сохранённого исходника даёт verified.
    let (again, _, again_code) = verify_json(
        &dir,
        &[
            source_path.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
            "--max-steps",
            "50000000",
        ],
    );
    assert_eq!(again_code, Some(0));
    assert_eq!(again.get("status").string(), "verified");

    // Занятое имя → суффикс `.1`, существующие файлы не перезаписаны.
    let out = invoke_env(
        &dir,
        &[
            slow.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
            "--timeout-ms",
            "1",
            "--max-steps",
            "50000000",
            "--repro-dir",
            repro.to_str().unwrap(),
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(
        PathBuf::from(json.get("repro").get("source").string()),
        repro.join("slow.sl.1")
    );
    assert_eq!(
        PathBuf::from(json.get("repro").get("report").string()),
        repro.join("slow.report.txt.1")
    );
    assert_eq!(std::fs::read(&source_path).unwrap(), slow_src.as_bytes());

    // Симлинк на чужой файл не ведёт к записи вне каталога repro.
    let repro2 = workdir("repro_symlink");
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, b"keep").unwrap();
    std::os::unix::fs::symlink(&outside, repro2.join("slow.sl")).unwrap();
    let out = invoke_env(
        &dir,
        &[
            slow.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
            "--timeout-ms",
            "1",
            "--max-steps",
            "50000000",
            "--repro-dir",
            repro2.to_str().unwrap(),
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(
        PathBuf::from(json.get("repro").get("source").string()),
        repro2.join("slow.sl.1")
    );
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");

    // Имя входа с `..`/недопустимыми символами чистится (safe_stem).
    let weird = write(&dir, "..slow.sl", slow_src);
    let repro3 = dir.join("repro3");
    let out = invoke_env(
        &dir,
        &[
            weird.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
            "--timeout-ms",
            "1",
            "--max-steps",
            "50000000",
            "--repro-dir",
            repro3.to_str().unwrap(),
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    let saved = PathBuf::from(json.get("repro").get("source").string());
    assert_eq!(saved.parent().unwrap(), repro3.as_path());
    assert_eq!(saved.file_name().unwrap().to_string_lossy(), "slow.sl");

    // Лимит памяти натива: большой статический буфер при 1 МиБ.
    let bigmem = write(
        &dir,
        "bigmem.sl",
        "(fn _start () void\n  (let (p ptr) (alloc_aligned 16777216 64))\n  (store.i64 p 0 7)\n  (sys.exit 0))\n",
    );
    let out = invoke_env(
        &dir,
        &[
            bigmem.to_str().unwrap(),
            "--llm",
            "--verify",
            "--allow-exec",
            "--memory-bytes",
            "1048576",
        ],
        &[("TMPDIR", tmp_s)],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "верификатор не должен падать: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "limit");
    assert_eq!(json.get("reason").string(), "native_memory_limit");
    assert_eq!(json.get("native").get("status").string(), "memory_limit");
    assert_eq!(json.get("model").get("status").string(), "completed");
    let observables = json.get("comparison").get("observables").array();
    assert_eq!(observables[0].get("status").string(), "mismatch");
    assert_eq!(observables[0].get("native").string(), "memory_limit");
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
}

#[test]
fn compare_observables_unit() {
    let outcome = |verdict, stdout: &[u8], stderr: &[u8]| RunOutcome {
        verdict,
        stdout: stdout.to_vec(),
        stderr: stderr.to_vec(),
    };

    // Полное совпадение.
    let model = outcome(Verdict::Exit(0), b"AB\n", b"");
    let native = outcome(Verdict::Exit(0), b"AB\n", b"");
    let comparison = compare_observables(&model, &native);
    assert!(comparison.equal);
    assert!(comparison.differences.is_empty());
    assert!(
        comparison
            .observables
            .iter()
            .all(|obs| obs.status == "match")
    );

    // Расхождение байт stdout: offset/line/column (1-based) и kind.
    let model = outcome(Verdict::Exit(0), b"AB\nC", b"");
    let native = outcome(Verdict::Exit(0), b"AB\nD", b"");
    let comparison = compare_observables(&model, &native);
    assert!(!comparison.equal);
    assert_eq!(comparison.observables[0].status, "match");
    assert_eq!(comparison.observables[1].status, "mismatch");
    let diff = &comparison.differences[0];
    assert_eq!(diff.observable, "stdout");
    assert_eq!(diff.kind, "byte_mismatch");
    assert_eq!(diff.offset, Some(3));
    assert_eq!(diff.line, Some(2));
    assert_eq!(diff.column, Some(1));
    assert_eq!(diff.model_preview.as_deref(), Some("AB\\nC"));
    assert_eq!(diff.native_preview.as_deref(), Some("AB\\nD"));

    // Расхождение длины (один поток — префикс другого).
    let model = outcome(Verdict::Exit(0), b"AB", b"");
    let native = outcome(Verdict::Exit(0), b"ABC", b"");
    let comparison = compare_observables(&model, &native);
    let diff = &comparison.differences[0];
    assert_eq!(diff.kind, "length_mismatch");
    assert_eq!(diff.offset, Some(2));
    assert_eq!(diff.line, Some(1));
    assert_eq!(diff.column, Some(3));

    let model = outcome(Verdict::Exit(0), b"", b"");
    let native = outcome(Verdict::Exit(0), b"x", b"");
    let comparison = compare_observables(&model, &native);
    let diff = &comparison.differences[0];
    assert_eq!(diff.kind, "length_mismatch");
    assert_eq!(diff.offset, Some(0));
    assert_eq!(diff.line, Some(1));
    assert_eq!(diff.column, Some(1));

    // Непустой stderr натива.
    let model = outcome(Verdict::Exit(0), b"", b"");
    let native = outcome(Verdict::Exit(0), b"", b"boom\n");
    let comparison = compare_observables(&model, &native);
    assert_eq!(comparison.observables[2].status, "mismatch");
    assert_eq!(comparison.differences.len(), 1);
    let diff = &comparison.differences[0];
    assert_eq!(diff.observable, "stderr");
    assert_eq!(diff.kind, "unexpected_stderr");
    assert_eq!(diff.native_preview.as_deref(), Some("boom\\n"));

    // Расхождение исхода: exit vs exit, trap ↔ SIGFPE (8), timeout/limit.
    let model = outcome(Verdict::Exit(0), b"", b"");
    let native = outcome(Verdict::Exit(1), b"", b"");
    let comparison = compare_observables(&model, &native);
    assert_eq!(comparison.observables[0].status, "mismatch");
    assert_eq!(comparison.differences[0].kind, "value_mismatch");
    assert_eq!(comparison.differences[0].observable, "exit_status");

    let trap = outcome(Verdict::Signal(8), b"", b"");
    let crash = outcome(Verdict::Signal(8), b"", b"");
    assert!(compare_observables(&trap, &crash).equal);

    let stop = outcome(Verdict::Exit(0), b"", b"");
    for verdict in [
        Verdict::Timeout,
        Verdict::MemoryLimit,
        Verdict::OutputLimit,
        Verdict::Signal(11),
    ] {
        let native = outcome(verdict, b"", b"");
        let comparison = compare_observables(&stop, &native);
        assert!(!comparison.equal, "{verdict:?}");
        assert_eq!(comparison.observables[0].status, "mismatch");
        assert_eq!(comparison.differences[0].kind, "value_mismatch");
    }

    // Несколько расхождений сразу.
    let model = outcome(Verdict::Exit(0), b"a", b"");
    let native = outcome(Verdict::Exit(2), b"b", b"oops");
    let comparison = compare_observables(&model, &native);
    let names: Vec<&str> = comparison
        .differences
        .iter()
        .map(|diff| diff.observable)
        .collect();
    assert_eq!(names, vec!["exit_status", "stdout", "stderr"]);
}

#[test]
fn verify_cli_conflicts_and_ranges() {
    let dir = workdir("cli");
    let src = write(&dir, "ok.sl", "(fn _start () void (sys.exit 0))\n");
    let path = src.to_str().unwrap().to_string();

    // --verify без JSON-режима — текстовая ошибка, код 2, stdout пуст.
    let out = invoke(&dir, &[&path, "--verify"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("JSON-режиме"),
        "{}",
        file_name(&out)
    );

    // Конфликты с --verify (JSON-режим, схема 3, код 2).
    for (other, conflict) in [
        ("--check", "--check"),
        ("-S", "-S"),
        ("--dump-spec", "--dump-spec"),
        ("--context", "--context"),
        ("--dump-capabilities", "--dump-capabilities"),
        ("--bounds-check", "--bounds-check"),
        ("--no-inline", "--no-inline"),
        ("--no-vec", "--no-vec"),
        ("--vec-reduce", "--vec-reduce"),
        ("--strip", "--strip"),
    ] {
        let out = invoke(&dir, &[&path, "--llm", "--verify", other]);
        assert_eq!(out.status.code(), Some(2), "{other}");
        assert!(out.stderr.is_empty(), "{other}: stderr");
        let (json, _) = parse_json(&out);
        assert_eq!(json.get("schema_version").number(), 3);
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(diagnostic.get("code").string(), "E_CLI_CONFLICT");
        assert_eq!(diagnostic.get("details").get("flag").string(), "--verify");
        assert_eq!(
            diagnostic.get("details").get("conflicts_with").string(),
            conflict,
            "{other}"
        );
        assert_eq!(
            diagnostic.get("suggestions").array()[0]
                .get("kind")
                .string(),
            "check_cli_arguments"
        );
    }
    let out = invoke(&dir, &[&path, "--llm", "--verify", "-o", "/tmp/x"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("conflicts_with")
            .string(),
        "-o"
    );
    let out = invoke(&dir, &[&path, "--llm", "--verify", "-v"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("conflicts_with")
            .string(),
        "-v"
    );

    // Флаги без --verify — E_CLI_USAGE requires_verify.
    for (option, value) in [
        ("--allow-exec", None),
        ("--compile-timeout-ms", Some("100")),
        ("--compile-memory-bytes", Some("100")),
        ("--timeout-ms", Some("100")),
        ("--memory-bytes", Some("100")),
        ("--max-steps", Some("100")),
        ("--max-output-bytes", Some("100")),
    ] {
        let mut args = vec![path.as_str(), "--llm", "--check", option];
        if let Some(value) = value {
            args.push(value);
        }
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{option}");
        let (json, _) = parse_json(&out);
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(diagnostic.get("code").string(), "E_CLI_USAGE", "{option}");
        assert_eq!(
            diagnostic.get("details").get("reason").string(),
            "requires_verify",
            "{option}"
        );
        assert_eq!(
            diagnostic.get("details").get("option").string(),
            option,
            "{option}"
        );
    }
    let out = invoke(&dir, &[&path, "--llm", "--check", "--repro-dir", "r"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("option")
            .string(),
        "--repro-dir"
    );

    // Диапазоны значений.
    for (option, value) in [
        ("--max-steps", "0"),
        ("--max-output-bytes", "99999999999"),
        ("--timeout-ms", "0"),
        ("--memory-bytes", "abc"),
        ("--compile-timeout-ms", "600001"),
        ("--compile-memory-bytes", "0"),
    ] {
        let out = invoke(&dir, &[&path, "--llm", "--verify", option, value]);
        assert_eq!(out.status.code(), Some(2), "{option} {value}");
        let (json, _) = parse_json(&out);
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(diagnostic.get("code").string(), "E_CLI_USAGE");
        assert_eq!(
            diagnostic.get("details").get("reason").string(),
            "invalid_value"
        );
        assert_eq!(diagnostic.get("details").get("option").string(), option);
        assert_eq!(diagnostic.get("details").get("value").string(), value);
    }
    let out = invoke(&dir, &[&path, "--llm", "--verify", "--repro-dir"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "missing_value"
    );

    // --verify без входа — missing_input; --verify с --diagnostics=json работает.
    let out = invoke(&dir, &["--llm", "--verify"]);
    assert_eq!(out.status.code(), Some(2));
    let (json, _) = parse_json(&out);
    assert_eq!(
        json.get("diagnostics").array()[0]
            .get("details")
            .get("reason")
            .string(),
        "missing_input"
    );
    let out = invoke(&dir, &[&path, "--llm", "--verify", "--diagnostics=text"]);
    assert_eq!(out.status.code(), Some(2));
    let out = invoke(&dir, &[&path, "--diagnostics=json", "--verify"]);
    assert_eq!(out.status.code(), Some(1));
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "denied");

    // Справка: --verify/--allow-exec/лимиты/--repro-dir и «схема 3» (не v2).
    let out = invoke(&dir, &["-h"]);
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8(out.stdout).unwrap();
    for needle in [
        "--verify",
        "--allow-exec",
        "--repro-dir",
        "--compile-timeout-ms",
        "--max-output-bytes",
        "схемы 3",
    ] {
        assert!(help.contains(needle), "в справке нет `{needle}`");
    }
    assert!(!help.contains("схемы v2"), "устаревшая строка «схемы v2»");
}

#[test]
fn verify_spec_capabilities_and_context_updated() {
    let dir = repo();
    let out = invoke(&dir, &["--dump-spec"]);
    assert_eq!(out.status.code(), Some(0));
    let (spec, spec_text) = parse_json(&out);
    let again = invoke(&dir, &["--dump-spec"]);
    assert_eq!(again.stdout, out.stdout, "--dump-spec недетерминирован");

    assert_eq!(spec.get("spec_version").number(), 4);
    assert_eq!(spec.get("report_schema_version").number(), 3);
    assert_eq!(spec.get("operations").array().len(), 176);
    assert_eq!(spec.get("diagnostic_catalog").array().len(), 23);

    let limits = spec.get("limits");
    assert_eq!(limits.keys().len(), 5);
    let compiler = limits.get("compiler");
    assert_eq!(compiler.get("source_bytes").number(), 2_097_152);
    assert!(!compiler.get("source_bytes_note").string().is_empty());
    assert!(
        !compiler
            .get("source_bytes_note")
            .string()
            .contains("A46-04")
    );
    let verification = limits.get("verification");
    assert_eq!(verification.keys().len(), 8);
    assert_eq!(verification.get("model_memory_bytes").number(), 268_435_456);
    assert_eq!(verification.get("source_bytes").number(), 2_097_152);
    assert_in_order(
        &spec_text,
        &[
            "\"compiler\":{",
            "\"abi\":{",
            "\"runtime\":{",
            "\"model\":{",
            "\"verification\":{",
        ],
    );

    let capabilities = spec.get("capabilities");
    assert_eq!(capabilities.get("verify").bool(), true);
    let ai_commands = spec.get("unsupported").get("ai_commands").strings();
    assert!(!ai_commands.iter().any(|cmd| cmd.starts_with("--verify")));
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("--explain")),
        "этап 51 реализовал --explain: {ai_commands:?}"
    );
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("MCP")),
        "этап 52 реализовал MCP-сервер: {ai_commands:?}"
    );
    assert!(
        ai_commands.is_empty(),
        "этап 53 закрыл последнюю AI-команду docs/ai/*: {ai_commands:?}"
    );

    let out = invoke(&dir, &["--dump-capabilities"]);
    assert_eq!(out.status.code(), Some(0));
    let (caps, _) = parse_json(&out);
    assert_eq!(caps.get("capabilities").get("verify").bool(), true);
    assert_eq!(
        caps.get("capabilities").get("verify").bool(),
        capabilities.get("verify").bool()
    );

    let out = invoke(&dir, &["--llm", "--context", "--token-budget", "200000"]);
    assert_eq!(out.status.code(), Some(0));
    let (context, _) = parse_json(&out);
    assert_eq!(context.get("schema_version").number(), 1);
    let ctx_limits = context.get("context").get("limits");
    assert_eq!(
        ctx_limits.get("compiler").get("source_bytes").number(),
        2_097_152
    );
    assert_eq!(
        ctx_limits.get("verification").get("source_bytes").number(),
        2_097_152
    );
    assert_eq!(ctx_limits.get("verification").keys().len(), 8);
}

#[test]
fn verify_json_escaping_on_hostile_paths() {
    let dir = workdir("escape");
    let hostile_name = "we\"ird\na\tb\\c";
    let sub = dir.join(hostile_name);
    std::fs::create_dir_all(&sub).unwrap();
    let src = write(&sub, "prog.sl", "(fn _start () void (sys.exit 0))\n");
    let path = src.to_str().unwrap().to_string();
    let (json, _) = verify_ok(&dir, &[&path, "--llm", "--verify", "--allow-exec"]);
    assert_eq!(json.get("status").string(), "verified");
    assert_eq!(json.get("file").string(), path);

    // Имя файла с невалидным UTF-8: путь в отчёте — lossy, JSON валиден.
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let bad_name = OsString::from_vec(b"bad-\xff.sl".to_vec());
    let bad_path = dir.join(&bad_name);
    std::fs::write(&bad_path, "(fn _start () void (sys.exit 0))\n").unwrap();
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&bad_path)
        .args(["--llm", "--verify"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let (json, _) = parse_json(&out);
    assert_eq!(json.get("status").string(), "denied");
    let reported = json.get("file").string();
    assert!(reported.contains('\u{FFFD}'), "lossy-путь: {reported}");
    assert!(reported.ends_with(".sl"));
}

#[test]
fn stage50_docs_and_registries_closed() {
    let stage = read("docs/plans/stage-50.md");
    assert!(
        stage.contains("Статус: **завершён"),
        "stage-50.md обязан фиксировать завершение"
    );
    assert!(stage.contains("## Результат этапа"));

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    // После закрытия этапа 53 (26.12.2026) карта 46–53 выполнена, следующим
    // указан внеочередной этап 54.
    assert!(
        roadmap.contains("Первый следующий этап: **54**"),
        "ROADMAP-AI обязан указать следующий этап 54"
    );
    assert!(roadmap.contains("### Этап 50."));
    assert!(roadmap.contains("- [x] Добавить CLI-интерфейс верификации"));
    assert!(roadmap.contains("- [x] Безопасность (ARCH.md §12)"));

    let plans = read("docs/plans/README.md");
    assert!(
        plans.contains("| [50](stage-50.md) |")
            && plans
                .contains("| Верификация программ и безопасность недоверенного ввода | Завершён"),
        "таблица планов: строка этапа 50 не «Завершён»"
    );

    let results = read("docs/results.md");
    assert!(
        results.contains("Этап 50"),
        "docs/results.md без раздела этапа 50"
    );
    assert!(results.contains("--llm --verify") || results.contains("verify"));

    let audit = read("docs/audit-stage-46.md");
    assert!(
        audit.contains("A46-03") && audit.contains("A46-04"),
        "аудит без A46-03/A46-04"
    );
    assert!(
        audit.contains("закрыт") || audit.contains("Закрыт"),
        "журнал аудита не закрывает A46-03/A46-04"
    );

    let readme = read("README.md");
    assert!(
        readme.contains("--llm --verify"),
        "README без команды verify"
    );
    assert!(readme.contains("verify"), "README без раздела verify");

    let agents = read("AGENTS.md");
    assert!(
        agents.contains("--llm --verify"),
        "AGENTS.md без сценария верификации"
    );
    let spec = read("SPEC.md");
    assert!(
        spec.contains("--llm --verify") && spec.contains("verification"),
        "SPEC.md без раздела верификации"
    );
    let ci = read("docs/ci.md");
    assert!(ci.contains("verify"), "docs/ci.md без шага verify");
}
