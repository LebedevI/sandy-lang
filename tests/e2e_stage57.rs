//! Этап 57: отчёт об оптимизациях (`--llm --opt-report`, схема 1) и
//! измерительный контур для LLM (`scripts/opt-loop.sh`, `kind:
//! "optimization_loop"`; с этапа 63 — схема 2).
//!
//! Проверяет схему отчёта и детерминизм, strategies/причины/категории и точные
//! span, ошибки исходника без артефактов, CLI-конфликты и `capabilities.
//! opt_report`, гейты контура схемы 2 (компиляция, парный `slcmp`, опциональный
//! `compiler_sldiff` выключен по умолчанию, `outputs`), замер `instructions`/
//! `wall_ns` с шумовыми полями и решение accepted/rejected по порогу, а также
//! закрытие этапа в документации.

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

    fn float(&self) -> f64 {
        match self {
            Json::Number(value) => *value,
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
                        other => panic!("неизвестный escape \\{}", other as char),
                    }
                }
                _ => {
                    // UTF-8: копируем байт как символ (для ASCII) либо
                    // собираем многобайтовую последовательность.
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s57_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("sandyc не запустился")
}

fn write(dir: &Path, name: &str, src: &str) -> String {
    std::fs::write(dir.join(name), src).unwrap();
    name.to_string()
}

fn assert_in_order(text: &str, needles: &[&str]) {
    let mut offset = 0usize;
    for needle in needles {
        let found = text[offset..]
            .find(needle)
            .unwrap_or_else(|| panic!("в JSON нет `{needle}` после позиции {offset}\n{text}"));
        offset += found + needle.len();
    }
}

fn opt_report(dir: &Path, file: &str, extra: &[&str]) -> (Output, String) {
    let mut args = vec![file, "--llm", "--opt-report"];
    args.extend_from_slice(extra);
    let out = run(&args, dir);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out, text)
}

const ELEMENTWISE: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) (load.f64 x (i64.mul i 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

const MASKED: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (let (r f64) 0.0)
    (if (f64.gt v 0.0) (set r v))
    (store.f64 x (i64.mul i 8) r)
    (set i (i64.add i 1)))
  (sys.exit 0))
";

const REDUCTION: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

const INTEGER_LOOP: &str = "(fn _start () void
  (let (a ptr) (alloc_aligned 256 64))
  (let (b ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.i64 b (i64.mul i 8)
      (i64.add (load.i64 a (i64.mul i 8)) 1))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

const FLOAT_TO_INT: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8)
      (i64.to_f64 (f64.to_i64 (load.f64 x (i64.mul i 8)))))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

const POSSIBLE_ALIAS: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8)
      (load.f64 x (i64.mul (i64.sub i 1) 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

// SLOW_BASELINE (~130 мс) и FAST_CANDIDATE (~25 мс) — эквивалентные программы
// с одинаковым наблюдаемым исходом (пустой вывод, код 42): различие работы
// намного выше шума и достаточно для дефолтного --min-wall-ms 30 в wall-режиме.
const SLOW_BASELINE: &str = "(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 200000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (sys.exit 42))
";

const FAST_CANDIDATE: &str = "(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 40000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (sys.exit 42))
";

const NONDETERMINISTIC: &str = "(fn _start () void
  (let (t i64) (time.now_ns))
  (sys.exit (i64.and t 0)))
";

#[test]
fn opt_report_schema_and_determinism() {
    let dir = workdir("schema");
    let file = write(&dir, "prog.sl", ELEMENTWISE);
    let (out, text) = opt_report(&dir, &file, &[]);
    assert!(
        out.status.success(),
        "opt-report: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty(), "stderr не пуст");
    assert!(text.trim_start().starts_with('{') && text.ends_with("}\n"));

    let json = parse_json(&text);
    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("kind").string(), "optimization_report");
    assert_eq!(json.get("status").string(), "ok");
    assert_eq!(json.get("file").string(), "prog.sl");
    assert_eq!(
        json.keys(),
        vec![
            "diagnostics",
            "file",
            "kind",
            "optimizations",
            "options",
            "schema_version",
            "status",
            "summary",
            "target"
        ]
    );
    assert_in_order(
        &text,
        &[
            "\"schema_version\":1",
            "\"kind\":\"optimization_report\"",
            "\"status\":\"ok\"",
            "\"file\":\"prog.sl\"",
            "\"target\":{",
            "\"options\":{\"inline\":true,\"vectorize\":true,\"vec_reduce\":false}",
            "\"summary\":{\"total\":1,\"applied\":1,\"rejected\":0}",
            "\"optimizations\":[{",
            "\"diagnostics\":[]",
        ],
    );

    // target совпадает с --dump-spec.target (единый профиль цели).
    let spec_text = String::from_utf8(run(&["--dump-spec"], &repo()).stdout).unwrap();
    let spec = parse_json(&spec_text);
    assert_eq!(json.get("target"), spec.get("target"));

    let notes = json.get("optimizations").array();
    assert_eq!(notes.len(), 1);
    let note = &notes[0];
    assert_eq!(
        note.keys(),
        vec![
            "category",
            "estimated_speedup",
            "function",
            "loop_span",
            "optimization",
            "reason",
            "span",
            "status",
            "strategy",
            "target"
        ]
    );
    assert_in_order(
        &text,
        &[
            "\"function\":\"_start\"",
            "\"optimization\":\"auto_vectorization\"",
            "\"status\":\"applied\"",
            "\"reason\":\"applied_elementwise\"",
            "\"category\":\"applied\"",
            "\"strategy\":\"avx_256\"",
            "\"span\":{\"line\":5,\"column\":5}",
            "\"loop_span\":{\"line\":4,\"column\":3}",
            "\"target\":\"sandybridge\"",
            "\"estimated_speedup\":null",
        ],
    );
    assert!(
        note.get("estimated_speedup").is_null(),
        "прогноз скорости запрещён"
    );
    let summary = json.get("summary");
    assert_eq!(summary.get("total").number() as usize, notes.len());
    let applied = notes
        .iter()
        .filter(|n| n.get("status").string() == "applied")
        .count();
    assert_eq!(summary.get("applied").number() as usize, applied);
    assert_eq!(
        summary.get("rejected").number() as usize,
        notes.len() - applied
    );
    assert!(json.get("diagnostics").array().is_empty());

    // Детерминизм: два запуска — одинаковые байты.
    let (_, again) = opt_report(&dir, &file, &[]);
    assert_eq!(text, again, "отчёт недетерминирован");
}

#[test]
fn opt_report_strategies_and_spans() {
    let dir = workdir("strategies");
    let cases: [(&str, &str, &[&str], &str, &str); 3] = [
        (
            "elem.sl",
            ELEMENTWISE,
            &[],
            "applied_elementwise",
            "avx_256",
        ),
        ("masked.sl", MASKED, &[], "applied_masked", "masked"),
        (
            "reduction.sl",
            REDUCTION,
            &["--vec-reduce"],
            "applied_reduction",
            "reduction",
        ),
    ];
    for (name, src, extra, reason, strategy) in cases {
        let file = write(&dir, name, src);
        let (out, text) = opt_report(&dir, &file, extra);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json = parse_json(&text);
        let notes = json.get("optimizations").array();
        assert_eq!(notes.len(), 1, "{name}");
        let note = &notes[0];
        assert_eq!(note.get("status").string(), "applied", "{name}");
        assert_eq!(note.get("reason").string(), reason, "{name}");
        assert_eq!(note.get("category").string(), "applied", "{name}");
        assert_eq!(note.get("strategy").string(), strategy, "{name}");
        assert_eq!(note.get("optimization").string(), "auto_vectorization");
        assert!(note.get("estimated_speedup").is_null());

        // span/loop_span/function совпадают с заметками обычной сборки --llm.
        let mut compile_args = vec![file.as_str(), "--llm"];
        compile_args.extend_from_slice(extra);
        let compiled = run(&compile_args, &dir);
        assert!(
            compiled.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let report = parse_json(&String::from_utf8(compiled.stdout).unwrap());
        let build_note = &report.get("optimizations").array()[0];
        for key in [
            "function",
            "span",
            "loop_span",
            "status",
            "reason",
            "category",
        ] {
            assert_eq!(note.get(key), build_note.get(key), "{name}: {key}");
        }
    }
}

#[test]
fn opt_report_rejections_and_flags() {
    let dir = workdir("rejections");
    let cases: [(&str, &str, &str, &str); 3] = [
        (
            "integer.sl",
            INTEGER_LOOP,
            "not_implemented_integer_elementwise",
            "not_implemented",
        ),
        (
            "float_to_int.sl",
            FLOAT_TO_INT,
            "not_implemented_float_to_int",
            "not_implemented",
        ),
        ("alias.sl", POSSIBLE_ALIAS, "possible_alias", "unsafe"),
    ];
    for (name, src, reason, category) in cases {
        let file = write(&dir, name, src);
        let (out, text) = opt_report(&dir, &file, &[]);
        assert!(out.status.success(), "{name}");
        let json = parse_json(&text);
        let notes = json.get("optimizations").array();
        assert_eq!(notes.len(), 1, "{name}");
        let note = &notes[0];
        assert_eq!(note.get("status").string(), "rejected", "{name}");
        assert_eq!(note.get("reason").string(), reason, "{name}");
        assert_eq!(note.get("category").string(), category, "{name}");
        assert_eq!(note.get("strategy").string(), "scalar", "{name}");
        assert!(note.get("estimated_speedup").is_null());
        assert_eq!(json.get("summary").get("applied").number(), 0);
        assert_eq!(json.get("summary").get("rejected").number(), 1);
    }

    // --no-vec: проход векторизации не запускался — заметок нет.
    let file = write(&dir, "elem.sl", ELEMENTWISE);
    let (out, text) = opt_report(&dir, &file, &["--no-vec"]);
    assert!(out.status.success());
    let json = parse_json(&text);
    assert_eq!(json.get("options").get("vectorize").bool(), false);
    assert_eq!(json.get("options").get("inline").bool(), true);
    assert!(json.get("optimizations").array().is_empty());
    assert_eq!(json.get("summary").get("total").number(), 0);

    // --no-inline отражается в options.
    let (out, text) = opt_report(&dir, &file, &["--no-inline"]);
    assert!(out.status.success());
    let json = parse_json(&text);
    assert_eq!(json.get("options").get("inline").bool(), false);
    assert_eq!(json.get("options").get("vectorize").bool(), true);

    // Все три флага вместе допустимы и отражаются в options.
    let (out, text) = opt_report(&dir, &file, &["--no-inline", "--no-vec", "--vec-reduce"]);
    assert!(out.status.success());
    let json = parse_json(&text);
    assert_eq!(json.get("options").get("inline").bool(), false);
    assert_eq!(json.get("options").get("vectorize").bool(), false);
    assert_eq!(json.get("options").get("vec_reduce").bool(), true);
}

#[test]
fn opt_report_errors_and_no_artifacts() {
    let dir = workdir("errors");
    let bad = write(
        &dir,
        "bad.sl",
        "(fn _start () void\n  (sys.exit unknown_var))\n",
    );
    let (out, text) = opt_report(&dir, &bad, &[]);
    assert_eq!(out.status.code(), Some(1));
    let json = parse_json(&text);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(json.get("summary").get("total").number(), 0);
    assert!(json.get("optimizations").array().is_empty());
    let diagnostics = json.get("diagnostics").array();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].get("code").string(), "E_SEMA_UNKNOWN_NAME");
    assert_eq!(diagnostics[0].get("severity").string(), "error");
    // Артефакты не созданы: в каталоге только исходник.
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["bad.sl"]);

    // Валидная программа: тоже никаких .asm/.o/ELF.
    let dir = workdir("errors_ok");
    let good = write(&dir, "good.sl", ELEMENTWISE);
    let (out, text) = opt_report(&dir, &good, &[]);
    assert!(out.status.success());
    assert_eq!(parse_json(&text).get("status").string(), "ok");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["good.sl"]);

    // Отсутствующий файл: status error, E_IO, код 1.
    let (out, text) = opt_report(&dir, "nope.sl", &[]);
    assert_eq!(out.status.code(), Some(1));
    let json = parse_json(&text);
    assert_eq!(json.get("status").string(), "error");
    assert_eq!(
        json.get("diagnostics").array()[0].get("code").string(),
        "E_IO"
    );
}

#[test]
fn opt_report_cli_conflicts_and_capability() {
    let dir = workdir("cli");
    let file = write(&dir, "prog.sl", ELEMENTWISE);

    let conflict_cases: Vec<Vec<&str>> = vec![
        vec!["-o", "out.bin"],
        vec!["-S"],
        vec!["--check"],
        vec!["--dump-spec"],
        vec!["--context"],
        vec!["--dump-capabilities"],
        vec!["--verify"],
        vec!["--bounds-check"],
        vec!["--strip"],
        vec!["-v"],
        vec!["--token-budget", "4000"],
    ];
    for extra in conflict_cases {
        let mut args = vec!["prog.sl", "--llm", "--opt-report"];
        args.extend_from_slice(&extra);
        let out = run(&args, &dir);
        assert_eq!(
            out.status.code(),
            Some(2),
            "флаги {extra:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let json = parse_json(&text);
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(
            diagnostic.get("code").string(),
            "E_CLI_CONFLICT",
            "{extra:?}"
        );
        assert_eq!(
            diagnostic.get("details").get("flag").string(),
            "--opt-report",
            "{extra:?}"
        );
    }

    // Без JSON-режима — E_CLI_USAGE-подобная ошибка в текстовом виде, код 2.
    let out = run(&["prog.sl", "--opt-report"], &dir);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("`--opt-report` допустим только в JSON-режиме"),
        "stderr: {stderr}"
    );
    // --diagnostics=json — допустимый JSON-режим без --llm.
    let out = run(&["prog.sl", "--diagnostics=json", "--opt-report"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(
        parse_json(&String::from_utf8(out.stdout).unwrap())
            .get("kind")
            .string(),
        "optimization_report"
    );

    // capabilities.opt_report: true в --dump-spec и --dump-capabilities.
    let spec = parse_json(&String::from_utf8(run(&["--dump-spec"], &repo()).stdout).unwrap());
    assert!(spec.get("capabilities").get("opt_report").bool());
    let caps =
        parse_json(&String::from_utf8(run(&["--dump-capabilities"], &repo()).stdout).unwrap());
    assert!(caps.get("capabilities").get("opt_report").bool());
    assert!(caps.get("capabilities").get("explain").bool());
}

fn run_loop(args: &[&str]) -> Output {
    Command::new(repo().join("scripts/opt-loop.sh"))
        .current_dir(repo())
        .args(args)
        .output()
        .expect("scripts/opt-loop.sh не запустился")
}

// Копия examples/exit42.sl в приватный каталог теста: sandyc пишет .asm/.o
// рядом с исходником, поэтому параллельные тесты не должны компилировать один
// и тот же файл репозитория одновременно.
fn exit42_copy(dir: &Path) -> String {
    let dst = dir.join("exit42.sl");
    std::fs::copy(repo().join("examples/exit42.sl"), &dst).expect("копия exit42.sl");
    dst.to_str().unwrap().to_string()
}

#[test]
fn opt_loop_script_gates_measure_accept_reject() {
    let dir = workdir("loop");

    // 1. measured: кандидат без baseline — компиляция, замер и шумовые поля.
    //    Старые флаги --levels/--sldiff-count принимаются, но sldiff не
    //    запускается без --compiler-sldiff (enabled: false, ok: null).
    let exit42 = exit42_copy(&dir);
    let out_json = dir.join("measured.json");
    let out = run_loop(&[
        "--levels",
        "1",
        "--sldiff-count",
        "1",
        "--runs",
        "3",
        "--out",
        out_json.to_str().unwrap(),
        &exit42,
    ]);
    assert!(
        out.status.success(),
        "measured: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parse_json(&std::fs::read_to_string(&out_json).unwrap());
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("kind").string(), "optimization_loop");
    assert_eq!(report.get("status").string(), "measured");
    assert_eq!(report.get("reason").string(), "measured");
    assert_eq!(report.get("exit_code").number(), 0);
    assert!(report.get("baseline").is_null());
    assert_eq!(report.get("threshold").float(), 0.02);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "not_checked");
    assert!(report.get("pair").is_null());
    let gates = report.get("gates");
    assert!(gates.get("compile").get("ok").bool());
    assert!(gates.get("compile").get("candidate").bool());
    assert!(gates.get("compile").get("baseline").is_null());
    assert!(!gates.get("pair").get("enabled").bool());
    assert!(gates.get("pair").get("ok").is_null());
    assert_eq!(
        gates.get("pair").get("status").string(),
        "skipped_no_baseline"
    );
    assert!(!gates.get("compiler_sldiff").get("enabled").bool());
    assert!(gates.get("compiler_sldiff").get("ok").is_null());
    assert!(
        gates
            .get("compiler_sldiff")
            .get("levels")
            .array()
            .is_empty()
    );
    assert!(gates.get("outputs").get("ok").is_null());
    assert_eq!(gates.get("outputs").get("basis").string(), "not_checked");
    let meas = report.get("measurements");
    let metric = meas.get("metric").string();
    assert!(
        metric == "instructions" || metric == "wall_ns",
        "metric: {metric}"
    );
    assert_eq!(meas.get("runs").number(), 3);
    assert_eq!(meas.get("cpu").string(), "2");
    assert_eq!(meas.get("perf_available").is_null(), false);
    let cand = meas.get("candidate");
    assert_eq!(cand.get("values").array().len(), 3);
    assert!(cand.get("median").number() > 0);
    assert!(cand.get("min").number() <= cand.get("median").number());
    assert!(cand.get("max").number() >= cand.get("median").number());
    assert_eq!(cand.get("exit_code").number(), 42);
    if metric == "wall_ns" {
        assert_eq!(cand.get("median_ns").number(), cand.get("median").number());
        assert_eq!(cand.get("runs_ns").array().len(), 3);
    }
    assert!(meas.get("baseline").is_null());
    assert!(meas.get("speedup").is_null());
    assert!(meas.get("improvement").is_null());
    let noise = meas.get("noise");
    assert!(noise.get("baseline_rel_spread").is_null());
    assert!(noise.get("candidate_rel_spread").float() >= 0.0);
    assert!(noise.get("max_rel_spread").is_null());
    assert_eq!(noise.get("max_spread").float(), 0.10);
    assert_eq!(noise.get("noise_factor").float(), 2.0);
    assert!(noise.get("noise_margin").is_null());
    assert!(noise.get("required_improvement").is_null());

    // 2. rejected: одинаковые программы, порог 100% недостижим; парный гейт
    //    slcmp при этом полностью зелёный (разница между семантическим гейтом
    //    и порогом скорости). --min-wall-ms 0/--max-spread 1000 убирают
    //    шумовые ветки, чтобы тест был детерминирован на metrics wall/instructions.
    let rej_json = dir.join("rejected.json");
    let out = run_loop(&[
        "--runs",
        "3",
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
        "--out",
        rej_json.to_str().unwrap(),
        &exit42,
        &exit42,
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = parse_json(&std::fs::read_to_string(&rej_json).unwrap());
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("status").string(), "rejected");
    assert_eq!(report.get("reason").string(), "below_threshold");
    assert_eq!(report.get("exit_code").number(), 1);
    assert_eq!(report.get("threshold").float(), 1.0);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    let gates = report.get("gates");
    assert!(gates.get("compile").get("ok").bool());
    assert!(gates.get("compile").get("candidate").bool());
    assert!(gates.get("compile").get("baseline").bool());
    let pair_gate = gates.get("pair");
    assert!(pair_gate.get("enabled").bool());
    assert!(pair_gate.get("ok").bool());
    assert_eq!(
        pair_gate.get("status").string(),
        "equivalent_on_tested_inputs"
    );
    assert!(pair_gate.get("reason").is_null());
    assert_eq!(pair_gate.get("exit_code").number(), 0);
    let checked = pair_gate.get("checked_cases").number();
    assert!(checked >= 24, "checked_cases: {checked}");
    assert_eq!(pair_gate.get("passed_cases").number(), checked);
    assert!(pair_gate.get("mismatches").array().is_empty());
    assert!(gates.get("outputs").get("ok").bool());
    assert_eq!(
        gates.get("outputs").get("basis").string(),
        "slcmp_tested_inputs"
    );
    assert_eq!(gates.get("outputs").get("checked_cases").number(), checked);
    assert!(!gates.get("compiler_sldiff").get("enabled").bool());
    let pair = report.get("pair");
    assert_eq!(pair.get("schema_version").number(), 1);
    assert_eq!(pair.get("kind").string(), "pair_compare");
    assert_eq!(pair.get("status").string(), "equivalent_on_tested_inputs");
    assert!(!pair.get("full_equivalence").bool());
    assert_eq!(pair.get("equivalence_basis").string(), "tested_inputs");
    assert!(pair.get("mismatches").array().is_empty());
    assert!(pair.get("planned_cases").number() >= 24);
    let meas = report.get("measurements");
    let improvement = meas.get("improvement").float();
    assert!(improvement < 1.0, "improvement: {improvement}");
    assert!(meas.get("speedup").float() > 0.0);
    assert!(!meas.get("baseline").is_null());

    // 3. accepted: эквивалентный ускоренный кандидат против медленного baseline
    //    (различие работы ~5x, выше шума и порога на обеих метриках).
    let slow = dir.join("slow.sl");
    let fast = dir.join("fast.sl");
    std::fs::write(&slow, SLOW_BASELINE).unwrap();
    std::fs::write(&fast, FAST_CANDIDATE).unwrap();
    let acc_json = dir.join("accepted.json");
    let out = run_loop(&[
        "--runs",
        "5",
        "--inputs",
        "4",
        "--max-spread",
        "0.5",
        "--noise-factor",
        "1.0",
        "--out",
        acc_json.to_str().unwrap(),
        fast.to_str().unwrap(),
        slow.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "accepted: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parse_json(&std::fs::read_to_string(&acc_json).unwrap());
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("status").string(), "accepted");
    assert_eq!(report.get("reason").string(), "accepted");
    assert_eq!(report.get("exit_code").number(), 0);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    let gates = report.get("gates");
    assert!(gates.get("pair").get("ok").bool());
    assert_eq!(gates.get("pair").get("checked_cases").number(), 4);
    assert_eq!(gates.get("pair").get("passed_cases").number(), 4);
    assert!(gates.get("outputs").get("ok").bool());
    assert!(!gates.get("compiler_sldiff").get("enabled").bool());
    let meas = report.get("measurements");
    let improvement = meas.get("improvement").float();
    assert!(
        improvement >= 0.02,
        "improvement: {}",
        meas.get("improvement").float()
    );
    assert!(meas.get("speedup").float() > 1.0);
    let noise = meas.get("noise");
    assert!(noise.get("max_rel_spread").float() <= 0.5);
    assert!(
        improvement > noise.get("noise_margin").float(),
        "improvement {improvement} должно превышать шумовой запас"
    );
    assert_eq!(
        meas.get("baseline").get("exit_code").number(),
        42,
        "вывод и код baseline должны совпадать с кандидатом"
    );
    assert_eq!(meas.get("candidate").get("exit_code").number(), 42);
}

#[test]
fn opt_loop_script_gate_failures() {
    let dir = workdir("loop_gate");
    // Парный гейт: time.now_ns кандидата → статический nondeterministic,
    // code 3, measurements не заполняются.
    let ndt = dir.join("ndt.sl");
    std::fs::write(&ndt, NONDETERMINISTIC).unwrap();
    let exit42 = exit42_copy(&dir);
    let out_json = dir.join("gate.json");
    let out = run_loop(&[
        "--runs",
        "1",
        "--out",
        out_json.to_str().unwrap(),
        ndt.to_str().unwrap(),
        &exit42,
    ]);
    assert_eq!(out.status.code(), Some(3));
    let report = parse_json(&std::fs::read_to_string(&out_json).unwrap());
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("status").string(), "gate_failed");
    assert_eq!(report.get("reason").string(), "pair_nondeterministic");
    assert_eq!(report.get("exit_code").number(), 3);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    let gates = report.get("gates");
    assert!(gates.get("compile").get("ok").bool());
    assert!(gates.get("pair").get("enabled").bool());
    assert!(!gates.get("pair").get("ok").bool());
    assert_eq!(gates.get("pair").get("status").string(), "nondeterministic");
    assert_eq!(
        gates.get("pair").get("reason").string(),
        "candidate_static_nondeterministic"
    );
    assert_eq!(gates.get("pair").get("exit_code").number(), 1);
    assert!(!gates.get("outputs").get("ok").bool());
    assert_eq!(
        gates.get("outputs").get("basis").string(),
        "slcmp_tested_inputs"
    );
    let pair = report.get("pair");
    assert_eq!(pair.get("status").string(), "nondeterministic");
    assert_eq!(pair.get("checked_cases").number(), 0);
    assert!(report.get("measurements").is_null());

    // Ошибки использования: нет файла кандидата, неверный уровень.
    let out = run_loop(&["--levels", "1", "/nonexistent/cand.sl"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("нет файла кандидата"));
    let out = run_loop(&["--levels", "7", "examples/exit42.sl"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--levels"));
}

#[test]
fn stage_closed_in_docs() {
    let plans = read("docs/plans/README.md");
    assert!(plans.contains("stage-57.md"), "нет ссылки на план этапа 57");
    assert!(plans.contains("Этап **57"));
    let stage = read("docs/plans/stage-57.md");
    assert!(stage.contains("# Этап 57."));
    assert!(stage.contains("## Критерии приёмки"));
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 57"),
        "нет записи этапа 57 в results.md"
    );
    let doc = read("docs/optimization-loop.md");
    assert!(doc.contains("optimization_loop"));
    assert!(doc.contains("opt_report_requires_json_mode"));
    let status = read("STATUS.md");
    let src_files: usize = status
        .lines()
        .find_map(|line| line.strip_prefix("- src_files: "))
        .and_then(|value| value.trim().parse().ok())
        .expect("в STATUS.md нет поля src_files");
    assert!(src_files >= 34, "src_files: {src_files}");
    let spec = read("SPEC.md");
    assert!(spec.contains("--opt-report"));
    assert!(spec.contains("optimization_report"));
}
