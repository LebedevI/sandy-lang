//! Этап 63 (E63-01): библиотечный запуск ELF с `argv`/`stdin`
//! (`verify::run_elf_io_limited`) и парный компаратор `slcmp`.
//!
//! Покрывает: argv/stdin/спецсимволы/NUL/лимиты в `run_elf_io_limited`;
//! CLI и JSON-отчёт `slcmp`; формат `--cases` (`stdin`/`stdin_hex`/
//! `files`/`files_hex`/`timeout_ms`, ошибки формата → код 2); «хитрый»
//! кандидат (совпадает на штатном входе, расходится на других) и repro-пакет;
//! таймаут кандидата и лимит baseline (`unsupported`); статический
//! `nondeterministic`; `--stderr-policy strict|ignore`; `--model` (сверка с
//! `slref`, пропуск непустого stdin, `model_unsupported`); `compile_error`;
//! `--bounds-check`; `--report`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use sandyc::ast::Program;
use sandyc::verify::{
    RunLimits, Verdict, outcome_to_run, run_elf_io_limited, run_elf_limited, run_model_limited,
};

const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");
const SLCMP: &str = env!("CARGO_BIN_EXE_slcmp");

// ===========================================================================
// Временные каталоги и JSON-хелпер
// ===========================================================================

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "sandyc-s63-{name}-{}-{nanos}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("временный каталог");
        Tmp(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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
        self.array()
            .iter()
            .map(|item| item.string())
            .collect::<Vec<_>>()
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

    fn hex4(&mut self) -> u16 {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = *self.bytes.get(self.pos).expect("hex4");
            self.pos += 1;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => panic!("hex4: {}", byte as char),
            };
            value = (value << 4) | digit as u16;
        }
        value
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
                            let unit = self.hex4();
                            if (0xD800..=0xDBFF).contains(&unit) {
                                assert_eq!(
                                    &self.bytes[self.pos..self.pos + 2],
                                    b"\\u",
                                    "ожидался low surrogate"
                                );
                                self.pos += 2;
                                let low = self.hex4();
                                let code = 0x10000
                                    + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                out.push(char::from_u32(code).expect("кодовая точка"));
                            } else {
                                out.push(char::from_u32(unit as u32).expect("кодовая точка"));
                            }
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
    Parser::new(text).parse()
}

// ===========================================================================
// Хелперы компиляции/запуска
// ===========================================================================

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap_or_else(|e| panic!("запись {}: {e}", path.display()));
}

fn build_elf(dir: &Path, name: &str, source: &str) -> PathBuf {
    let sl = dir.join(format!("{name}.sl"));
    let elf = dir.join(format!("{name}.elf"));
    write(&sl, source);
    let out = Command::new(SANDYC)
        .arg(&sl)
        .arg("-o")
        .arg(&elf)
        .output()
        .expect("запуск sandyc");
    assert!(
        out.status.success(),
        "сборка {name} не удалась: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    elf
}

fn parse_program(source: &str) -> Program {
    let tokens = sandyc::lexer::tokenize(source).expect("лексер");
    let program = sandyc::parser::parse(&tokens).expect("парсер");
    sandyc::sema::check(&program).expect("sema");
    program
}

fn run_slcmp(args: &[&str]) -> Output {
    Command::new(SLCMP)
        .args(args)
        .output()
        .expect("запуск slcmp")
}

fn report_of(out: &Output) -> Json {
    assert!(
        out.stderr.is_empty(),
        "stderr при коде 0/1 обязан быть пуст: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout.clone()).expect("stdout UTF-8");
    parse_json(&stdout)
}

fn assert_cli_error(args: &[&str]) {
    let out = run_slcmp(args);
    assert_eq!(
        out.status.code(),
        Some(2),
        "ожидался код 2, stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "при коде 2 stdout обязан быть пуст: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("slcmp: error: "),
        "stderr обязан начинаться с `slcmp: error: `: {stderr}"
    );
}

// ===========================================================================
// Тесты
// ===========================================================================

const CLEN: &str = r#"
(fn clen ((p ptr)) i64
  (let (i i64) 0)
  (while (i64.ne (load.u8 p i) 0)
    (set i (i64.add i 1)))
  (ret i))
"#;

#[test]
fn verify_run_elf_io_limited_argv_stdin_and_safety() {
    let tmp = Tmp::new("verify-io");
    let src = format!(
        "{CLEN}
(fn _start () void
  (let (acc i64) (i64.mul (sys.argc) 1000))
  (if (i64.eq (call clen (sys.argv 0)) 4)
    (set acc (i64.add acc 500)))
  (if (i64.gt (sys.argc) 1)
    (set acc (i64.add acc (call clen (sys.argv 1)))))
  (sys.exit acc))
"
    );
    let elf = build_elf(tmp.path(), "argv", &src);
    let program = parse_program(&src);
    let limits = RunLimits {
        timeout_ms: 5_000,
        memory_bytes: 0,
        max_output_bytes: 65_536,
    };

    // argv[1] = "hello": argc=2 → 2000+500+5 = 2505 → 2505 % 256 = 201;
    // argv[0] = "prog" (длина 4). Модель видит те же argc/argv.
    let dir = tmp.join("run-argv");
    fs::create_dir_all(&dir).unwrap();
    let args = vec!["hello".to_string()];
    let native = run_elf_io_limited(&elf, &dir, &args, &[], &limits).expect("запуск с argv");
    assert_eq!(native.verdict, Verdict::Exit(2505 % 256));
    assert!(native.stdout.is_empty());
    assert!(native.stderr.is_empty());
    let model = outcome_to_run(&run_model_limited(&program, 1_000_000, 65_536, &args))
        .expect("модель обязана поддержать программу");
    assert_eq!(
        model.verdict, native.verdict,
        "натив и модель видят одинаковый sys.argc/sys.argv"
    );

    // Прежний run_elf_limited: без аргументов, argc=1 → 1000+500 = 1500 → 220.
    let dir_old = tmp.join("run-old");
    fs::create_dir_all(&dir_old).unwrap();
    let old = run_elf_limited(&elf, &dir_old, &limits).expect("старый запуск");
    assert_eq!(old.verdict, Verdict::Exit(1500 % 256));

    // Спецсимволы/пробелы/пустая строка передаются буквально как данные.
    let special = vec![
        "a b; $(touch pwn)".to_string(),
        "-n".to_string(),
        String::new(),
    ];
    let dir_special = tmp.join("run-special");
    fs::create_dir_all(&dir_special).unwrap();
    let out = run_elf_io_limited(&elf, &dir_special, &special, &[], &limits)
        .expect("запуск со спецсимволами");
    // argc=4 → 4000+500+len("a b; $(touch pwn)")=17 → 4517; 4517 % 256 = 165.
    assert_eq!(out.verdict, Verdict::Exit(4517 % 256));
    assert!(
        !dir_special.join("pwn").exists(),
        "argv не должен исполняться shell-ом"
    );
    assert!(!tmp.join("pwn").exists());

    // NUL в argv отвергается до создания файлов запуска и spawn.
    let dir_nul = tmp.join("run-nul");
    fs::create_dir_all(&dir_nul).unwrap();
    let err = run_elf_io_limited(&elf, &dir_nul, &["a\0b".to_string()], &[], &limits)
        .expect_err("NUL в argv обязан дать Err");
    assert!(err.contains("NUL"), "сообщение: {err}");
    assert!(!dir_nul.join("run.out").exists());

    // stdin: точное содержимое stdout и код возврата; пустой stdin — EOF.
    let echo_src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (n i64) (sys.read 0 p 64))
  (if (i64.gt n 0)
    (sys.write 1 p n))
  (sys.exit n))
"#;
    let echo = build_elf(tmp.path(), "echo", echo_src);
    let dir_in = tmp.join("run-stdin");
    fs::create_dir_all(&dir_in).unwrap();
    let out = run_elf_io_limited(&echo, &dir_in, &[], b"hello\n", &limits).expect("запуск stdin");
    assert_eq!(out.verdict, Verdict::Exit(6));
    assert_eq!(out.stdout, b"hello\n");
    assert!(out.stderr.is_empty());
    assert!(dir_in.join("run.stdin").exists());

    let dir_eof = tmp.join("run-eof");
    fs::create_dir_all(&dir_eof).unwrap();
    let out_old = run_elf_limited(&echo, &dir_eof, &limits).expect("EOF старый");
    assert_eq!(out_old.verdict, Verdict::Exit(0));
    assert!(out_old.stdout.is_empty());

    let dir_eof2 = tmp.join("run-eof2");
    fs::create_dir_all(&dir_eof2).unwrap();
    let out_io = run_elf_io_limited(&echo, &dir_eof2, &[], &[], &limits).expect("EOF новый");
    assert_eq!(out_io.verdict, Verdict::Exit(0));
    assert!(out_io.stdout.is_empty());
    assert!(
        !dir_eof2.join("run.stdin").exists(),
        "при пустом stdin run.stdin не создаётся"
    );
}

fn equivalent_pair_sources() -> (&'static str, &'static str) {
    (
        r#"
(fn clen ((p ptr)) i64
  (let (i i64) 0)
  (while (i64.ne (load.u8 p i) 0)
    (set i (i64.add i 1)))
  (ret i))

(fn _start () void
  (let (acc i64) (i64.mul (sys.argc) 10))
  (if (i64.gt (sys.argc) 1)
    (set acc (i64.add acc (call clen (sys.argv 1)))))
  (let (buf ptr) (alloc_aligned 128 64))
  (let (n i64) (sys.read 0 buf 128))
  (if (i64.gt n 0)
    (sys.write 1 buf n))
  (sys.exit acc))
"#,
        r#"
(fn clen2 ((p ptr)) i64
  (let (i i64) 0)
  (while (i64.eq 1 1)
    (if (i64.eq (load.u8 p i) 0)
      (ret i))
    (set i (i64.add i 1)))
  (ret i))

(fn calc ((argc i64) (extra i64)) i64
  (ret (i64.add (i64.mul argc 10) extra)))

(fn _start () void
  (let (extra i64) 0)
  (if (i64.gt (sys.argc) 1)
    (set extra (call clen2 (sys.argv 1))))
  (let (buf ptr) (alloc_aligned 128 64))
  (let (n i64) (sys.read 0 buf 128))
  (if (i64.gt n 0)
    (sys.write 1 buf n))
  (sys.exit (call calc (sys.argc) extra)))
"#,
    )
}

#[test]
fn slcmp_equivalent_pair_report_and_bounds_check() {
    let tmp = Tmp::new("equivalent");
    let (base_src, cand_src) = equivalent_pair_sources();
    let base = tmp.join("base.sl");
    let cand = tmp.join("cand.sl");
    write(&base, base_src);
    write(&cand, cand_src);
    let cases = tmp.join("cases.json");
    write(
        &cases,
        r#"{"cases":[{"name":"explicit","argv":["abc","de"],"stdin":"hello\n"}]}"#,
    );
    let report_path = tmp.join("report.json");

    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--cases",
        cases.to_str().unwrap(),
        "--inputs",
        "24",
        "--seed",
        "7",
        "--report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_of(&out);
    assert_eq!(report.get("schema_version").number(), 1);
    assert_eq!(report.get("kind").string(), "pair_compare");
    assert_eq!(report.get("status").string(), "equivalent_on_tested_inputs");
    assert!(report.get("reason").is_null());
    assert_eq!(report.get("exit_code").number(), 0);
    assert!(report.get("compile_error").is_null());
    assert_eq!(
        report.get("baseline").get("path").string(),
        base.to_str().unwrap()
    );
    assert!(report.get("baseline").get("source_bytes").number() > 0);
    assert_eq!(
        report.get("candidate").get("path").string(),
        cand.to_str().unwrap()
    );
    let options = report.get("options");
    assert_eq!(options.get("inputs").number(), 24);
    assert_eq!(options.get("seed").number(), 7);
    assert_eq!(options.get("timeout_ms").number(), 5000);
    assert_eq!(options.get("memory_bytes").number(), 268_435_456);
    assert_eq!(options.get("max_output_bytes").number(), 1_048_576);
    assert_eq!(options.get("max_steps").number(), 5_000_000);
    assert!(!options.get("model").bool());
    assert!(!options.get("bounds_check").bool());
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    assert_eq!(report.get("stderr_policy").string(), "strict");
    assert_eq!(report.get("checked_cases").number(), 25);
    assert_eq!(report.get("passed_cases").number(), 25);
    assert_eq!(report.get("planned_cases").number(), 25);
    assert_eq!(report.get("model_checked_cases").number(), 0);
    assert!(report.get("mismatches").array().is_empty());
    assert!(report.get("repro_dir").is_null());
    let coverage = report.get("coverage");
    assert_eq!(
        coverage.get("baseline_external_effects").strings(),
        vec!["sys.read", "sys.write"]
    );
    assert_eq!(
        coverage.get("candidate_external_effects").strings(),
        vec!["sys.read", "sys.write"]
    );
    assert!(coverage.get("baseline_nondeterministic").array().is_empty());
    assert!(
        coverage
            .get("candidate_nondeterministic")
            .array()
            .is_empty()
    );
    let limitations = report.get("limitations").strings();
    assert!(limitations.iter().any(|s| s.contains("tested_inputs")));
    assert!(limitations.iter().any(|s| s.contains("rlimits")));
    assert!(limitations.iter().any(|s| s.contains("slref")));
    assert!(limitations.iter().any(|s| s.contains("внешние операции")));

    // --report пишет тот же JSON, что и stdout.
    let saved = fs::read_to_string(&report_path).unwrap();
    let stdout = String::from_utf8(out.stdout.clone()).unwrap();
    assert_eq!(saved.trim_end(), stdout.trim_end());

    // Детерминированный порядок ключей верхнего уровня.
    let mut last = 0usize;
    for key in [
        "\"schema_version\"",
        "\"kind\"",
        "\"status\"",
        "\"reason\"",
        "\"exit_code\"",
        "\"compile_error\"",
        "\"baseline\"",
        "\"candidate\"",
        "\"options\"",
        "\"full_equivalence\"",
        "\"equivalence_basis\"",
        "\"stderr_policy\"",
        "\"checked_cases\"",
        "\"passed_cases\"",
        "\"planned_cases\"",
        "\"model_checked_cases\"",
        "\"mismatches\"",
        "\"repro_dir\"",
        "\"coverage\"",
        "\"limitations\"",
    ] {
        let pos = stdout
            .find(key)
            .unwrap_or_else(|| panic!("нет ключа {key}"));
        assert!(pos >= last, "ключ {key} нарушил порядок полей отчёта");
        last = pos;
    }

    // --bounds-check собирает обе стороны с флагом и отражается в options.
    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
        "--seed",
        "3",
        "--bounds-check",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "equivalent_on_tested_inputs");
    assert!(report.get("options").get("bounds_check").bool());
    assert_eq!(report.get("checked_cases").number(), 1);
    assert_eq!(report.get("passed_cases").number(), 1);
    assert!(report.get("repro_dir").is_null());
}

#[test]
fn slcmp_tricky_candidate_mismatch_and_repro() {
    let tmp = Tmp::new("tricky");
    let base_src = r#"
(fn _start () void
  (sys.exit 7))
"#;
    let cand_src = r#"
(fn _start () void
  (if (i64.gt (sys.argc) 1)
    (sys.exit 9)
    (else (sys.exit 7))))
"#;
    let base = tmp.join("base.sl");
    let cand = tmp.join("cand.sl");
    write(&base, base_src);
    write(&cand, cand_src);
    let cases = tmp.join("cases.json");
    write(
        &cases,
        r#"{"cases":[{"name":"empty"},{"argv":["1"]},{"argv":["2"]},{"argv":["3"]}]}"#,
    );
    let repro = tmp.join("repro");

    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--cases",
        cases.to_str().unwrap(),
        "--inputs",
        "0",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "mismatch");
    assert_eq!(report.get("reason").string(), "verdict_mismatch");
    assert_eq!(report.get("exit_code").number(), 1);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    assert_eq!(report.get("checked_cases").number(), 2);
    assert_eq!(report.get("passed_cases").number(), 1);
    assert_eq!(report.get("planned_cases").number(), 4);
    let mismatches = report.get("mismatches").array();
    assert_eq!(mismatches.len(), 1);
    let mismatch = &mismatches[0];
    assert_eq!(mismatch.get("case_index").number(), 1);
    assert_eq!(mismatch.get("case_name").string(), "case-1");
    assert_eq!(mismatch.get("reason").string(), "verdict_mismatch");
    assert_eq!(mismatch.get("argv").strings(), vec!["1"]);
    assert_eq!(mismatch.get("stdin_len").number(), 0);
    assert!(mismatch.get("files").array().is_empty());
    assert_eq!(mismatch.get("baseline_verdict").string(), "exit:7");
    assert_eq!(mismatch.get("baseline_second_verdict").string(), "exit:7");
    assert_eq!(mismatch.get("candidate_verdict").string(), "exit:9");
    assert!(mismatch.get("model_verdict").is_null());
    assert_eq!(mismatch.get("baseline_stdout_len").number(), 0);
    assert_eq!(mismatch.get("candidate_stdout_len").number(), 0);
    assert_eq!(mismatch.get("baseline_stdout_hex_prefix").string(), "");
    assert_eq!(mismatch.get("candidate_stdout_hex_prefix").string(), "");
    let repro_str = report.get("repro_dir").string();
    assert_eq!(mismatch.get("repro_dir").string(), repro_str);

    // Repro-пакет реально записан и содержит вход и выводы.
    let repro_dir = Path::new(repro_str);
    for name in [
        "case.json",
        "baseline.stdout",
        "baseline.stderr",
        "candidate.stdout",
        "candidate.stderr",
        "report.txt",
    ] {
        assert!(repro_dir.join(name).is_file(), "нет repro-файла {name}");
    }
    let case_json = parse_json(&fs::read_to_string(repro_dir.join("case.json")).unwrap());
    assert_eq!(case_json.get("name").string(), "case-1");
    assert_eq!(case_json.get("argv").strings(), vec!["1"]);
    assert_eq!(case_json.get("stdin_hex").string(), "");
    assert!(case_json.get("files").array().is_empty());
    assert_eq!(case_json.get("files_hex"), &Json::Object(BTreeMap::new()));
    let report_txt = fs::read_to_string(repro_dir.join("report.txt")).unwrap();
    assert!(report_txt.contains("verdict_mismatch"));
    assert!(report_txt.contains("exit:7"));
    assert!(report_txt.contains("exit:9"));
    assert!(report_txt.contains("case_index: 1"));

    // Само свойство «хитрого» кандидата: совпадает на пустом argv и
    // расходится на трёх других входах (проверяем прямым запуском ELF).
    let base_elf = build_elf(tmp.path(), "base", base_src);
    let cand_elf = build_elf(tmp.path(), "cand", cand_src);
    let run_elf = |elf: &Path, args: &[&str]| -> i32 {
        let out = Command::new(elf).args(args).output().expect("запуск ELF");
        out.status.code().expect("код выхода")
    };
    assert_eq!(run_elf(&base_elf, &[]), 7);
    assert_eq!(run_elf(&cand_elf, &[]), 7);
    for arg in ["1", "2", "3"] {
        assert_eq!(run_elf(&base_elf, &[arg]), 7);
        assert_eq!(run_elf(&cand_elf, &[arg]), 9);
    }
}

#[test]
fn slcmp_cases_stdin_files_and_cli_errors() {
    let tmp = Tmp::new("cases");

    // Программа читает файл data.txt; candidate проверяет, что это ровно
    // "hello" (длина 5 и первый байт 'h'), иначе даёт другой код — равенство
    // пары доказывает, что файл из кейса реально виден ELF.
    let file_base_src = r#"
(fn _start () void
  (let (fd i64) (sys.open "data.txt" 0 0))
  (if (i64.lt fd 0)
    (sys.exit 99))
  (let (buf ptr) (alloc_aligned 64 64))
  (let (n i64) (sys.read fd buf 64))
  (let (cr i64) (sys.close fd))
  (sys.exit n))
"#;
    let file_cand_src = r#"
(fn _start () void
  (let (fd i64) (sys.open "data.txt" 0 0))
  (if (i64.lt fd 0)
    (sys.exit 42))
  (let (buf ptr) (alloc_aligned 64 64))
  (let (n i64) (sys.read fd buf 64))
  (let (cr i64) (sys.close fd))
  (if (i64.ne n 5)
    (sys.exit 8))
  (if (i64.ne (load.u8 buf 0) 104)
    (sys.exit 7))
  (sys.exit (i64.add (i64.sub 1 1) 5)))
"#;
    let file_base = tmp.join("file_base.sl");
    let file_cand = tmp.join("file_cand.sl");
    write(&file_base, file_base_src);
    write(&file_cand, file_cand_src);
    let file_cases = tmp.join("file_cases.json");
    write(
        &file_cases,
        r#"[
          {"name":"file-text","files":{"data.txt":"hello"},"timeout_ms":2000},
          {"name":"file-hex","files_hex":{"data.txt":"68656c6c6f"}},
          {"name":"mixed","files":{"data.txt":"hello"},"files_hex":{"extra.bin":"00ff"}}
        ]"#,
    );
    let out = run_slcmp(&[
        "--baseline",
        file_base.to_str().unwrap(),
        "--candidate",
        file_cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--cases",
        file_cases.to_str().unwrap(),
        "--inputs",
        "0",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "equivalent_on_tested_inputs");
    assert_eq!(report.get("checked_cases").number(), 3);
    assert_eq!(report.get("passed_cases").number(), 3);
    assert_eq!(report.get("planned_cases").number(), 3);
    let limitations = report.get("limitations").strings();
    assert!(limitations.iter().any(|s| s.contains("sys.open")));

    // stdin / stdin_hex: программа читает stdin, пишет его в stdout и
    // возвращает длину.
    let echo_base_src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 128 64))
  (let (n i64) (sys.read 0 buf 128))
  (if (i64.gt n 0)
    (sys.write 1 buf n))
  (sys.exit n))
"#;
    let echo_cand_src = r#"
(fn rd0 ((buf ptr)) i64
  (ret (sys.read 0 buf 128)))

(fn _start () void
  (let (buf ptr) (alloc_aligned 128 64))
  (let (n i64) (call rd0 buf))
  (if (i64.gt n 0)
    (sys.write 1 buf n))
  (sys.exit n))
"#;
    let echo_base = tmp.join("echo_base.sl");
    let echo_cand = tmp.join("echo_cand.sl");
    write(&echo_base, echo_base_src);
    write(&echo_cand, echo_cand_src);
    let echo_cases = tmp.join("echo_cases.json");
    write(
        &echo_cases,
        r#"[{"name":"text","stdin":"hi\n"},{"name":"hex","stdin_hex":"68690a"},{"name":"empty"}]"#,
    );
    let out = run_slcmp(&[
        "--baseline",
        echo_base.to_str().unwrap(),
        "--candidate",
        echo_cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--cases",
        echo_cases.to_str().unwrap(),
        "--inputs",
        "0",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let report = report_of(&out);
    assert_eq!(report.get("checked_cases").number(), 3);
    assert_eq!(report.get("passed_cases").number(), 3);
    assert!(report.get("mismatches").array().is_empty());

    // Ошибки формата --cases и CLI → код 2, stdout пуст, stderr `slcmp: error:`.
    let base_args = [
        "--baseline",
        echo_base.to_str().unwrap(),
        "--candidate",
        echo_cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
    ];
    let bad_files: [(&str, &str); 6] = [
        ("bad.json", "{not json"),
        ("both_stdin.json", r#"[{"stdin":"a","stdin_hex":"61"}]"#),
        ("dotdot.json", r#"[{"files":{"..":"x"}}]"#),
        ("dupkey.json", r#"[{"argv":["a"],"argv":["b"]}]"#),
        ("nul.json", r#"[{"argv":["a\u0000b"]}]"#),
        ("timeout.json", r#"[{"timeout_ms":0}]"#),
    ];
    for (name, content) in bad_files {
        let path = tmp.join(name);
        write(&path, content);
        let mut args: Vec<&str> = base_args.to_vec();
        args.extend(["--cases", path.to_str().unwrap(), "--inputs", "0"]);
        assert_cli_error(&args);
    }
    // Пустой набор кейсов (--inputs 0 без --cases).
    let mut args: Vec<&str> = base_args.to_vec();
    args.extend(["--inputs", "0"]);
    assert_cli_error(&args);
    // Ошибки CLI-флагов.
    let mut args: Vec<&str> = base_args.to_vec();
    args.extend(["--inputs", "10001"]);
    assert_cli_error(&args);
    let mut args: Vec<&str> = base_args.to_vec();
    args.extend(["--timeout-ms", "0"]);
    assert_cli_error(&args);
    let mut args: Vec<&str> = base_args.to_vec();
    args.extend(["--stderr-policy", "weird"]);
    assert_cli_error(&args);
    let mut args: Vec<&str> = base_args.to_vec();
    args.push("--unknown-flag");
    assert_cli_error(&args);
    let missing = tmp.join("missing.sl");
    let mut args: Vec<&str> = base_args.to_vec();
    args.extend(["--baseline", missing.to_str().unwrap()]);
    // (повторный --baseline перекрывает значение; отсутствующий файл → IO код 2)
    assert_cli_error(&args);
    assert_cli_error(&["--baseline", echo_base.to_str().unwrap()]);
}

#[test]
fn slcmp_timeout_candidate_and_baseline_limit() {
    let tmp = Tmp::new("timeout");
    let fast_src = r#"
(fn _start () void
  (sys.exit 3))
"#;
    let loop_src = r#"
(fn _start () void
  (let (i i64) 0)
  (while (i64.eq i i)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let fast = tmp.join("fast.sl");
    let loop_sl = tmp.join("loop.sl");
    write(&fast, fast_src);
    write(&loop_sl, loop_src);

    // Бесконечный кандидат упирается в --timeout-ms → mismatch по verdict.
    let repro = tmp.join("repro-cand");
    let started = Instant::now();
    let out = run_slcmp(&[
        "--baseline",
        fast.to_str().unwrap(),
        "--candidate",
        loop_sl.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
        "--timeout-ms",
        "300",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    let elapsed = started.elapsed();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        elapsed.as_secs() < 20,
        "slcmp завис на таймауте: {elapsed:?}"
    );
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "mismatch");
    assert_eq!(report.get("reason").string(), "verdict_mismatch");
    assert_eq!(report.get("checked_cases").number(), 1);
    assert_eq!(report.get("passed_cases").number(), 0);
    assert_eq!(report.get("planned_cases").number(), 1);
    let mismatch = &report.get("mismatches").array()[0];
    assert_eq!(mismatch.get("baseline_verdict").string(), "exit:3");
    assert_eq!(mismatch.get("candidate_verdict").string(), "timeout");
    assert!(repro.join("report.txt").is_file());
    assert!(repro.join("candidate.stdout").is_file());

    // Бесконечный baseline — инфраструктурный лимит эталона → unsupported.
    let repro2 = tmp.join("repro-base");
    let started = Instant::now();
    let out = run_slcmp(&[
        "--baseline",
        loop_sl.to_str().unwrap(),
        "--candidate",
        fast.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
        "--timeout-ms",
        "300",
        "--repro-dir",
        repro2.to_str().unwrap(),
    ]);
    let elapsed = started.elapsed();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        elapsed.as_secs() < 20,
        "slcmp завис на таймауте baseline: {elapsed:?}"
    );
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "unsupported");
    assert_eq!(report.get("reason").string(), "baseline_limit_timeout");
    assert_eq!(report.get("checked_cases").number(), 0);
    assert_eq!(report.get("passed_cases").number(), 0);
    assert_eq!(report.get("planned_cases").number(), 1);
    let mismatch = &report.get("mismatches").array()[0];
    assert_eq!(mismatch.get("baseline_verdict").string(), "timeout");
    assert!(mismatch.get("candidate_verdict").is_null());
    assert!(repro2.join("case.json").is_file());
}

#[test]
fn slcmp_stderr_policy_and_static_nondeterministic() {
    let tmp = Tmp::new("stderr");
    let base_src = r#"
(fn _start () void
  (let (w1 i64) (sys.write 1 "ok" 2))
  (let (w2 i64) (sys.write 2 "base\n" 5))
  (sys.exit 0))
"#;
    let cand_src = r#"
(fn _start () void
  (let (w1 i64) (sys.write 1 "ok" 2))
  (let (w2 i64) (sys.write 2 "cand\n" 5))
  (sys.exit 0))
"#;
    let base = tmp.join("base.sl");
    let cand = tmp.join("cand.sl");
    write(&base, base_src);
    write(&cand, cand_src);

    let repro = tmp.join("repro-strict");
    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "mismatch");
    assert_eq!(report.get("reason").string(), "stderr_mismatch");
    assert_eq!(report.get("stderr_policy").string(), "strict");
    let mismatch = &report.get("mismatches").array()[0];
    assert_eq!(mismatch.get("baseline_stdout_len").number(), 2);
    assert_eq!(mismatch.get("baseline_stderr_len").number(), 5);
    assert_eq!(mismatch.get("candidate_stderr_len").number(), 5);
    assert_eq!(
        mismatch.get("baseline_stderr_hex_prefix").string(),
        "626173650a"
    );
    assert_eq!(
        mismatch.get("candidate_stderr_hex_prefix").string(),
        "63616e640a"
    );

    let repro_ignore = tmp.join("repro-ignore");
    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
        "--stderr-policy",
        "ignore",
        "--repro-dir",
        repro_ignore.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "equivalent_on_tested_inputs");
    assert_eq!(report.get("stderr_policy").string(), "ignore");
    assert!(report.get("repro_dir").is_null());
    assert!(
        !repro_ignore.exists(),
        "на успехе repro-каталог не создаётся даже при --repro-dir"
    );
    let limitations = report.get("limitations").strings();
    assert!(limitations.iter().any(|s| s.contains("ignore")));
    assert!(
        !limitations
            .iter()
            .any(|s| s.contains("stderr не сравнивался") && s.contains("strict"))
    );

    // Статический nondeterministic: time.now_ns с & 0 (выход константный).
    let stat_src = r#"
(fn _start () void
  (sys.exit (i64.and (time.now_ns) 0)))
"#;
    let stat = tmp.join("stat.sl");
    write(&stat, stat_src);
    let out = run_slcmp(&[
        "--baseline",
        stat.to_str().unwrap(),
        "--candidate",
        stat.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "4",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "nondeterministic");
    assert_eq!(
        report.get("reason").string(),
        "baseline_static_nondeterministic"
    );
    assert_eq!(report.get("checked_cases").number(), 0);
    assert_eq!(report.get("passed_cases").number(), 0);
    assert_eq!(report.get("planned_cases").number(), 4);
    assert!(report.get("mismatches").array().is_empty());
    assert!(report.get("repro_dir").is_null());
    let coverage = report.get("coverage");
    assert_eq!(
        coverage.get("baseline_nondeterministic").strings(),
        vec!["time.now_ns"]
    );
    assert_eq!(
        coverage.get("candidate_nondeterministic").strings(),
        vec!["time.now_ns"]
    );
}

#[test]
fn slcmp_model_gate_and_model_unsupported() {
    let tmp = Tmp::new("model");
    let base_src = r#"
(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 10)
    (set s (i64.add s i))
    (set i (i64.add i 1)))
  (sys.exit (i64.add s 3)))
"#;
    let cand_src = r#"
(fn _start () void
  (let (i i64) 10)
  (let (s i64) 0)
  (while (i64.gt i 0)
    (set i (i64.sub i 1))
    (set s (i64.add s i)))
  (sys.exit (i64.add s 3)))
"#;
    let base = tmp.join("base.sl");
    let cand = tmp.join("cand.sl");
    write(&base, base_src);
    write(&cand, cand_src);
    let cases = tmp.join("cases.json");
    write(&cases, r#"[{"name":"empty"},{"name":"arg","argv":["x"]}]"#);

    // Чистая пара с пустым stdin: модель проверяет все кейсы.
    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--cases",
        cases.to_str().unwrap(),
        "--inputs",
        "0",
        "--model",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "equivalent_on_tested_inputs");
    assert!(report.get("options").get("model").bool());
    assert_eq!(report.get("checked_cases").number(), 2);
    assert_eq!(report.get("passed_cases").number(), 2);
    assert_eq!(report.get("model_checked_cases").number(), 2);
    let limitations = report.get("limitations").strings();
    assert!(!limitations.iter().any(|s| s.contains("непустым stdin")));

    // Кейс с непустым stdin пропускается моделью с честной записью.
    let stdin_cases = tmp.join("stdin_cases.json");
    write(
        &stdin_cases,
        r#"[{"name":"empty"},{"name":"with-stdin","stdin":"x\n"}]"#,
    );
    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--cases",
        stdin_cases.to_str().unwrap(),
        "--inputs",
        "0",
        "--model",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let report = report_of(&out);
    assert_eq!(report.get("checked_cases").number(), 2);
    assert_eq!(report.get("passed_cases").number(), 2);
    assert_eq!(report.get("model_checked_cases").number(), 1);
    let limitations = report.get("limitations").strings();
    assert!(
        limitations
            .iter()
            .any(|s| s.contains("stdin") && s.contains("slref")),
        "нет записи о пропуске непустого stdin: {limitations:?}"
    );

    // Внешняя операция при --model → честный model_unsupported (код 1).
    let ext_src = r#"
(fn _start () void
  (let (fd i64) (sys.open "none.txt" 0 0))
  (sys.exit 0))
"#;
    let ext = tmp.join("ext.sl");
    write(&ext, ext_src);
    let repro = tmp.join("repro-model");
    let out = run_slcmp(&[
        "--baseline",
        ext.to_str().unwrap(),
        "--candidate",
        ext.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
        "--model",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "model_unsupported");
    assert!(
        report.get("reason").string().contains("модель"),
        "reason: {}",
        report.get("reason").string()
    );
    assert_eq!(report.get("checked_cases").number(), 1);
    assert_eq!(report.get("passed_cases").number(), 0);
    assert_eq!(report.get("model_checked_cases").number(), 0);
    let mismatch = &report.get("mismatches").array()[0];
    assert_eq!(mismatch.get("reason").string(), "model_unsupported");
    assert_eq!(
        report
            .get("coverage")
            .get("baseline_external_effects")
            .strings(),
        vec!["sys.open"]
    );
    let limitations = report.get("limitations").strings();
    assert!(limitations.iter().any(|s| s.contains("внешние операции")));
    assert!(repro.join("report.txt").is_file());
}

#[test]
fn slcmp_compile_error() {
    let tmp = Tmp::new("compile");
    let good = tmp.join("good.sl");
    let bad = tmp.join("bad.sl");
    write(
        &good,
        r#"
(fn _start () void
  (sys.exit 42))
"#,
    );
    write(
        &bad,
        r#"
(fn _start () void
  (sys.exit (i64.add 1 "x")))
"#,
    );

    let out = run_slcmp(&[
        "--baseline",
        bad.to_str().unwrap(),
        "--candidate",
        good.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "compile_error");
    assert_eq!(report.get("reason").string(), "baseline_compile_failed");
    assert_eq!(report.get("exit_code").number(), 1);
    assert_eq!(report.get("checked_cases").number(), 0);
    assert_eq!(report.get("passed_cases").number(), 0);
    assert_eq!(report.get("planned_cases").number(), 1);
    assert!(report.get("mismatches").array().is_empty());
    assert!(report.get("repro_dir").is_null());
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    assert!(
        !report.get("compile_error").string().is_empty(),
        "compile_error должен содержать вывод компилятора"
    );

    let out = run_slcmp(&[
        "--baseline",
        good.to_str().unwrap(),
        "--candidate",
        bad.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "compile_error");
    assert_eq!(report.get("reason").string(), "candidate_compile_failed");
    assert!(!report.get("compile_error").string().is_empty());
}

#[test]
fn slcmp_supports_relative_imports_in_pair() {
    let tmp = Tmp::new("relative-import");
    let helper = tmp.join("proj/lib/helper.sl");
    let base = tmp.join("proj/src/base.sl");
    let cand = tmp.join("proj/src/cand.sl");
    write(
        &helper,
        r#"
(const SCALE 3)

(fn helper ((x i64)) i64
  (ret (i64.add (i64.mul x SCALE) 1)))
"#,
    );
    let head = r#"
(import "../lib/helper.sl")

(fn slen ((p ptr)) i64
  (let (i i64) 0)
  (while (i64.ne (load.u8 p i) 0)
    (set i (i64.add i 1)))
  (ret i))

(fn _start () void
  (let (n i64) (sys.argc))
  (if (i64.gt (sys.argc) 1)
    (set n (i64.add n (call slen (sys.argv 1)))))
"#;
    write(
        &base,
        &format!("{head}  (sys.exit (i64.and (call helper n) 255)))\n"),
    );
    write(
        &cand,
        &format!("{head}  (sys.exit (i64.and (i64.add (i64.add (i64.mul n 2) n) 1) 255)))\n"),
    );

    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "12",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "equivalent_on_tested_inputs");
    assert_eq!(
        report.get("checked_cases").number(),
        report.get("passed_cases").number()
    );
    assert!(
        report.get("checked_cases").number() >= 12,
        "checked_cases: {}",
        report.get("checked_cases").number()
    );
}

#[test]
fn slcmp_detects_nondeterministic_op_in_imported_helper() {
    let tmp = Tmp::new("import-nondet");
    let helper = tmp.join("proj/lib/helper.sl");
    let base = tmp.join("proj/src/base.sl");
    let cand = tmp.join("proj/src/cand.sl");
    write(
        &helper,
        r#"
(fn noisy () i64
  (ret (time.now_ns)))
"#,
    );
    write(
        &base,
        r#"
(import "../lib/helper.sl")

(fn _start () void
  (sys.exit (i64.and (call noisy) 0)))
"#,
    );
    write(
        &cand,
        r#"
(import "../lib/helper.sl")

(fn _start () void
  (sys.exit 0))
"#,
    );

    let out = run_slcmp(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate",
        cand.to_str().unwrap(),
        "--sandyc",
        SANDYC,
        "--inputs",
        "4",
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = report_of(&out);
    assert_eq!(report.get("status").string(), "nondeterministic");
    assert!(
        report.get("reason").string().contains("nondeterministic"),
        "reason: {}",
        report.get("reason").string()
    );
    assert_eq!(report.get("checked_cases").number(), 0);
}
