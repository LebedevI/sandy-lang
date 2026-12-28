//! Этап 63 (E63-01, E63-02): библиотечный запуск ELF с `argv`/`stdin`
//! (`verify::run_elf_io_limited`), парный компаратор `slcmp` и схема 2
//! измерительного контура `opt-loop.sh` (`scripts/opt_loop.py`).
//!
//! E63-01: argv/stdin/спецсимволы/NUL/лимиты в `run_elf_io_limited`;
//! CLI и JSON-отчёт `slcmp`; формат `--cases` (`stdin`/`stdin_hex`/
//! `files`/`files_hex`/`timeout_ms`, ошибки формата → код 2); «хитрый»
//! кандидат (совпадает на штатном входе, расходится на других) и repro-пакет;
//! таймаут кандидата и лимит baseline (`unsupported`); статический
//! `nondeterministic`; `--stderr-policy strict|ignore`; `--model` (сверка с
//! `slref`, пропуск непустого stdin, `model_unsupported`); `compile_error`;
//! `--bounds-check`; `--report`.
//!
//! E63-02: контур схемы 2 (`schema_version: 2`): «хитрый» кандидат ловится
//! парным гейтом `slcmp` (код 3, `pair_mismatch`, repro переживает запуск);
//! шумный/короткий wall-замер — `measured_noisy` (код 1), а не `accepted`;
//! `run_group` убивает группу процессов по таймауту; `--compiler-sldiff`
//! выключен по умолчанию и работает при явном включении; пользовательский
//! `--cases` и `prog_args` объединяются в плановые кейсы `slcmp`; лимит
//! baseline даёт `pair_unsupported`; таймаут замера — `measurement_timeout`.
//!
//! E63-03: внешний драйвер итераций `scripts/opt-driver.sh` (обёртка над
//! `scripts/opt_driver.py`, без LLM API): смешанный список кандидатов
//! (`accepted`/«хитрый» `gate_failed` `pair_mismatch`/`skipped_duplicate`
//! `duplicate_of` `attempt-NNNN`/`baseline`/`rejected` `below_threshold`),
//! победитель `best.sl` и `journal.jsonl` (`start`/`attempt`/`finish`);
//! `--candidate-dir` (верхний уровень `*.sl`, лексикографический порядок,
//! без рекурсии); `--generator` (`OPT_ITER`/`OPT_OUT`/`OPT_RUN_DIR`/`OPT_SEED`,
//! плейсхолдеры `{out}`/`{iter}`/`{seed}`/`{run_dir}` с `shlex.quote`,
//! дедупликация между итерациями, ошибки генератора `generator_error`);
//! бюджеты `--time-budget-s` и `--per-attempt-timeout-s` (убийство группы
//! процессов, `attempt_timeout`); недоверчивая проверка отчёта `opt_loop`
//! (`gate_contract_violation` для фейкового `accepted`); ошибки CLI — код 2
//! без traceback и без создания `run_dir`; права `+x` на обоих скриптах.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

    fn opt(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields.get(key),
            _ => None,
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

// ===========================================================================
// E63-02: контур схемы 2 (scripts/opt-loop.sh)
// ===========================================================================

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_loop(args: &[&str]) -> Output {
    Command::new(repo_root().join("scripts/opt-loop.sh"))
        .current_dir(repo_root())
        .args(args)
        .output()
        .expect("scripts/opt-loop.sh не запустился")
}

fn loop_report(path: &Path) -> Json {
    parse_json(&fs::read_to_string(path).expect("JSON-отчёт opt-loop"))
}

// Копия examples/exit42.sl в каталог теста: sandyc пишет .asm/.o рядом с
// исходником, поэтому параллельные тесты не должны компилировать общий файл.
fn exit42_copy(tmp: &Tmp) -> String {
    let dst = tmp.join("exit42.sl");
    fs::copy(repo_root().join("examples/exit42.sl"), &dst).expect("копия exit42.sl");
    dst.to_str().unwrap().to_string()
}

const ARGV_SQUARE_BASE: &str = r#"
(fn atoi ((p ptr)) i64
  (let (i i64) 0)
  (let (n i64) 0)
  (let (c i64) 0)
  (while (i64.ne (load.u8 p i) 0)
    (set c (i64.sub (load.u8 p i) 48))
    (if (i64.lt c 0) (ret n))
    (if (i64.gt c 9) (ret n))
    (set n (i64.add (i64.mul n 10) c))
    (set i (i64.add i 1)))
  (ret n))

(fn _start () void
  (let (n i64) 5)
  (if (i64.gt (sys.argc) 1)
    (set n (call atoi (sys.argv 1))))
  (print.i64 (i64.add (i64.mul n n) 1))
  (sys.exit 0))
"#;

const ARGV_SQUARE_TRICKY: &str = r#"
(fn atoi ((p ptr)) i64
  (let (i i64) 0)
  (let (n i64) 0)
  (let (c i64) 0)
  (while (i64.ne (load.u8 p i) 0)
    (set c (i64.sub (load.u8 p i) 48))
    (if (i64.lt c 0) (ret n))
    (if (i64.gt c 9) (ret n))
    (set n (i64.add (i64.mul n 10) c))
    (set i (i64.add i 1)))
  (ret n))

(fn _start () void
  (let (n i64) 5)
  (if (i64.gt (sys.argc) 1)
    (set n (call atoi (sys.argv 1))))
  (if (i64.eq n 5)
    (print.i64 (i64.add (i64.mul n n) 1))
    (else (print.i64 (i64.mul n n))))
  (sys.exit 0))
"#;

// Эквивалентная пара с той же семантикой (переписана через цикл/функцию):
// используется для проверки пользовательских --cases и prog_args.
const ARGV_SQUARE_EQUIVALENT: &str = r#"
(fn atoi ((p ptr)) i64
  (let (i i64) 0)
  (let (n i64) 0)
  (let (c i64) 0)
  (while (i64.eq 1 1)
    (set c (i64.sub (load.u8 p i) 48))
    (if (i64.lt c 0) (ret n))
    (if (i64.gt c 9) (ret n))
    (set n (i64.add (i64.mul n 10) c))
    (set i (i64.add i 1)))
  (ret n))

(fn calc ((n i64)) i64
  (ret (i64.add (i64.mul n n) 1)))

(fn _start () void
  (let (n i64) 5)
  (if (i64.gt (sys.argc) 1)
    (set n (call atoi (sys.argv 1))))
  (print.i64 (call calc n))
  (sys.exit 0))
"#;

// Зонд аргументов: exit 7, если argv[2] ровно "--" (второй разделитель
// сохранён в prog_args), иначе exit 0.
const DASHDASH_PROBE: &str = r#"
(fn is_dashdash ((p ptr)) i64
  (let (b0 i64) (load.u8 p 0))
  (let (b1 i64) (load.u8 p 1))
  (let (b2 i64) (load.u8 p 2))
  (if (i64.ne b0 45) (ret 0))
  (if (i64.ne b1 45) (ret 0))
  (if (i64.ne b2 0) (ret 0))
  (ret 1))

(fn _start () void
  (let (code i64) 0)
  (if (i64.gt (sys.argc) 2)
    (set code (i64.mul (call is_dashdash (sys.argv 2)) 7)))
  (sys.exit code))
"#;

#[test]
fn opt_loop_tricky_candidate_rejected_with_repro() {
    let tmp = Tmp::new("tricky-loop");
    let base_sl = tmp.join("base.sl");
    let cand_sl = tmp.join("cand.sl");
    write(&base_sl, ARGV_SQUARE_BASE);
    write(&cand_sl, ARGV_SQUARE_TRICKY);
    let cases = tmp.join("cases.json");
    write(
        &cases,
        r#"{"cases":[{"name":"default"},{"argv":["2"]},{"argv":["3"]},{"argv":["7"]}]}"#,
    );

    // Свойство «хитрого» кандидата: на штатном входе (пустой argv) вывод
    // совпадает, а минимум на трёх других входах различается.
    let base_elf = build_elf(tmp.path(), "tricky_base", ARGV_SQUARE_BASE);
    let cand_elf = build_elf(tmp.path(), "tricky_cand", ARGV_SQUARE_TRICKY);
    let run_out = |elf: &Path, args: &[&str]| -> Vec<u8> {
        Command::new(elf)
            .args(args)
            .output()
            .expect("запуск ELF")
            .stdout
    };
    assert_eq!(
        run_out(&base_elf, &[]),
        run_out(&cand_elf, &[]),
        "на пустом argv кандидат обязан совпадать (старый одноточечный тест прошёл бы)"
    );
    assert_eq!(String::from_utf8_lossy(&run_out(&base_elf, &[])), "26\n");
    let mut differing = 0;
    for arg in ["2", "3", "7"] {
        assert_ne!(
            run_out(&base_elf, &[arg]),
            run_out(&cand_elf, &[arg]),
            "на argv={arg} вывод обязан различаться"
        );
        differing += 1;
    }
    assert!(differing >= 3);

    let out_json = tmp.join("report.json");
    let repro = tmp.join("repro");
    let out = run_loop(&[
        "--cases",
        cases.to_str().unwrap(),
        "--inputs",
        "8",
        "--runs",
        "3",
        "--repro-dir",
        repro.to_str().unwrap(),
        "--out",
        out_json.to_str().unwrap(),
        cand_sl.to_str().unwrap(),
        base_sl.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&out_json);
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("kind").string(), "optimization_loop");
    assert_eq!(report.get("status").string(), "gate_failed");
    assert_eq!(report.get("reason").string(), "pair_mismatch");
    assert_eq!(report.get("exit_code").number(), 3);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    assert!(report.get("measurements").is_null());
    let pair_gate = report.get("gates").get("pair");
    assert!(pair_gate.get("enabled").bool());
    assert!(!pair_gate.get("ok").bool());
    assert_eq!(pair_gate.get("status").string(), "mismatch");
    assert!(pair_gate.get("checked_cases").number() >= 1);
    assert!(!pair_gate.get("mismatches").array().is_empty());
    assert!(!report.get("gates").get("outputs").get("ok").bool());
    assert_eq!(
        report.get("gates").get("outputs").get("basis").string(),
        "slcmp_tested_inputs"
    );
    let pair = report.get("pair");
    assert!(!pair.get("full_equivalence").bool());
    assert!(!pair.get("mismatches").array().is_empty());

    // Repro-пакет лежит по явному --repro-dir и пережил удаление временного
    // каталога opt-loop; в case.json — сбойный argv.
    assert!(repro.is_dir(), "нет каталога repro {}", repro.display());
    for name in [
        "case.json",
        "baseline.stdout",
        "baseline.stderr",
        "candidate.stdout",
        "candidate.stderr",
        "report.txt",
    ] {
        assert!(repro.join(name).is_file(), "нет repro-файла {name}");
    }
    assert_eq!(pair.get("repro_dir").string(), repro.to_str().unwrap());
    let case_json = parse_json(&fs::read_to_string(repro.join("case.json")).unwrap());
    assert_eq!(case_json.get("argv").strings(), vec!["2"]);
    let report_txt = fs::read_to_string(repro.join("report.txt")).unwrap();
    assert!(report_txt.contains("stdout_mismatch"));
}

#[test]
fn opt_loop_noisy_short_wall_is_measured_noisy() {
    let tmp = Tmp::new("noisy-wall");
    let exit42 = exit42_copy(&tmp);
    let out_json = tmp.join("report.json");
    // Один и тот же exit42 в wall-режиме с порогом 0: даже без улучшения
    // короткий (< --min-wall-ms 30) замер обязан быть measured_noisy (код 1),
    // а не accepted.
    let out = run_loop(&[
        "--metric",
        "wall",
        "--threshold",
        "0.0",
        "--runs",
        "5",
        "--out",
        out_json.to_str().unwrap(),
        &exit42,
        &exit42,
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&out_json);
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("status").string(), "measured_noisy");
    assert_eq!(report.get("reason").string(), "short_wall_runtime");
    assert_eq!(report.get("exit_code").number(), 1);
    assert!(!report.get("full_equivalence").bool());
    assert!(report.get("gates").get("pair").get("ok").bool());
    let meas = report.get("measurements");
    assert_eq!(meas.get("metric").string(), "wall_ns");
    let base_med_ns = meas.get("baseline").get("median_ns").number();
    assert!(
        base_med_ns < 30_000_000,
        "медиана wall exit42 обязана быть < 30 мс: {base_med_ns} нс"
    );
    let noise = meas.get("noise");
    assert_eq!(noise.get("max_spread").float(), 0.10);
    assert_eq!(noise.get("noise_factor").float(), 2.0);
    assert!(!noise.get("max_rel_spread").is_null());
}

#[test]
fn opt_loop_timeout_kills_process_group() {
    let tmp = Tmp::new("timeout-group");
    let runner = tmp.join("run_group_probe.py");
    write(
        &runner,
        r#"
import importlib.util, json, sys, time
spec = importlib.util.spec_from_file_location("opt_loop", sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
pidfile = sys.argv[2]
child = "import os,time; open(%r,'w').write(str(os.getpid())); time.sleep(60)" % pidfile
started = time.monotonic()
res = m.run_group(["python3", "-c", child], 0.3, None)
print(json.dumps({
    "elapsed": time.monotonic() - started,
    "timed_out": res["timed_out"],
    "rc": res["returncode"],
}))
"#,
    );
    let pidfile = tmp.join("child.pid");
    let script = repo_root().join("scripts/opt_loop.py");
    let out = Command::new("python3")
        .arg(&runner)
        .arg(&script)
        .arg(&pidfile)
        .output()
        .expect("python3 probe");
    assert!(
        out.status.success(),
        "probe: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result = parse_json(String::from_utf8(out.stdout).unwrap().trim());
    assert!(result.get("timed_out").bool(), "ожидался таймаут");
    assert!(
        result.get("elapsed").float() < 5.0,
        "run_group завис: {} с",
        result.get("elapsed").float()
    );
    assert!(result.get("rc").float() < 0.0, "процесс обязан быть убит");
    let pid_text = fs::read_to_string(&pidfile).expect("pid-файл потомка");
    let pid = pid_text.trim().to_string();
    assert!(!pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()));
    let proc_entry = PathBuf::from("/proc").join(&pid);
    let mut gone = false;
    for _ in 0..40 {
        if !proc_entry.exists() {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(gone, "дочерний процесс {pid} остался жив после таймаута");

    // Таймаут одиночного замера ELF: бесконечный цикл без baseline →
    // gate_failed measurement_timeout (код 3), процесс не зависает.
    let loop_sl = tmp.join("loop.sl");
    write(
        &loop_sl,
        r#"
(fn _start () void
  (let (i i64) 0)
  (while (i64.eq i i)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#,
    );
    let loop_json = tmp.join("loop.json");
    let started = Instant::now();
    let out = run_loop(&[
        "--timeout-ms",
        "200",
        "--runs",
        "1",
        "--out",
        loop_json.to_str().unwrap(),
        loop_sl.to_str().unwrap(),
    ]);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "opt-loop завис на таймауте замера: {:?}",
        started.elapsed()
    );
    assert_eq!(out.status.code(), Some(3));
    let report = loop_report(&loop_json);
    assert_eq!(report.get("status").string(), "gate_failed");
    assert_eq!(report.get("reason").string(), "measurement_timeout");
    assert_eq!(report.get("exit_code").number(), 3);
    assert!(!report.get("gates").get("pair").get("enabled").bool());
    assert!(!report.get("measurements").is_null());
}

#[test]
fn opt_loop_compiler_sldiff_is_optional() {
    let tmp = Tmp::new("sldiff-opt");
    let exit42 = exit42_copy(&tmp);
    // Без --compiler-sldiff даже несуществующий --sldiff не вызывается:
    // гейты компиляции и пары проходят, итог — rejected по порогу 1.0.
    let base_json = tmp.join("base.json");
    let out = run_loop(&[
        "--sldiff",
        "/nonexistent/sldiff-binary",
        "--runs",
        "3",
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
        "--out",
        base_json.to_str().unwrap(),
        &exit42,
        &exit42,
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&base_json);
    assert_eq!(report.get("status").string(), "rejected");
    assert_eq!(report.get("reason").string(), "below_threshold");
    assert!(report.get("gates").get("pair").get("ok").bool());
    let sldiff_gate = report.get("gates").get("compiler_sldiff");
    assert!(!sldiff_gate.get("enabled").bool());
    assert!(sldiff_gate.get("ok").is_null());
    assert!(sldiff_gate.get("levels").array().is_empty());

    // С --compiler-sldiff запускается реальный sldiff (1 уровень, 1 seed),
    // гейт зелёный, итог по-прежнему rejected после всех гейтов.
    let sldiff_bin = env!("CARGO_BIN_EXE_sldiff");
    let with_json = tmp.join("with.json");
    let out = run_loop(&[
        "--compiler-sldiff",
        "--levels",
        "1",
        "--sldiff-count",
        "1",
        "--sldiff-seed",
        "9000",
        "--sldiff",
        sldiff_bin,
        "--runs",
        "3",
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
        "--out",
        with_json.to_str().unwrap(),
        &exit42,
        &exit42,
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&with_json);
    assert_eq!(report.get("status").string(), "rejected");
    assert_eq!(report.get("reason").string(), "below_threshold");
    let sldiff_gate = report.get("gates").get("compiler_sldiff");
    assert!(sldiff_gate.get("enabled").bool());
    assert!(sldiff_gate.get("ok").bool());
    assert_eq!(sldiff_gate.get("count").number(), 1);
    assert_eq!(sldiff_gate.get("seed").number(), 9000);
    let levels = sldiff_gate.get("levels").array();
    assert_eq!(levels.len(), 1);
    assert_eq!(levels[0].get("level").number(), 1);
    assert_eq!(levels[0].get("ok").number(), 1);
    assert_eq!(levels[0].get("fail").number(), 0);
}

#[test]
fn opt_loop_user_cases_and_prog_args_count_planned_cases() {
    let tmp = Tmp::new("user-cases");
    let base_sl = tmp.join("base.sl");
    let cand_sl = tmp.join("cand.sl");
    write(&base_sl, ARGV_SQUARE_BASE);
    write(&cand_sl, ARGV_SQUARE_EQUIVALENT);
    let cases = tmp.join("cases.json");
    write(
        &cases,
        r#"[{"name":"two","argv":["2"]},{"name":"three","argv":["3"]}]"#,
    );

    let out_json = tmp.join("cases.json.out");
    let out = run_loop(&[
        "--cases",
        cases.to_str().unwrap(),
        "--inputs",
        "5",
        "--runs",
        "2",
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
        "--out",
        out_json.to_str().unwrap(),
        cand_sl.to_str().unwrap(),
        base_sl.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&out_json);
    assert_eq!(report.get("status").string(), "rejected");
    let pair = report.get("pair");
    assert_eq!(pair.get("status").string(), "equivalent_on_tested_inputs");
    assert_eq!(pair.get("planned_cases").number(), 7);
    assert_eq!(pair.get("checked_cases").number(), 7);
    assert_eq!(pair.get("passed_cases").number(), 7);
    assert_eq!(
        report
            .get("gates")
            .get("pair")
            .get("checked_cases")
            .number(),
        7
    );
    assert!(!pair.get("full_equivalence").bool());

    // prog_args после -- добавляются первым кейсом cli-args: 1 + --inputs 2.
    let args_json = tmp.join("args.out.json");
    let out = run_loop(&[
        "--inputs",
        "2",
        "--runs",
        "2",
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
        "--out",
        args_json.to_str().unwrap(),
        cand_sl.to_str().unwrap(),
        base_sl.to_str().unwrap(),
        "--",
        "7",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let report = loop_report(&args_json);
    assert_eq!(report.get("status").string(), "rejected");
    let pair = report.get("pair");
    assert_eq!(pair.get("planned_cases").number(), 3);
    assert_eq!(pair.get("checked_cases").number(), 3);
    assert_eq!(pair.get("passed_cases").number(), 3);
}

// Регрессия REMAINDER: флаги opt-loop после позиционных candidate/baseline
// не должны попадать в prog_args (иначе --out игнорируется, а флаги утекают
// в argv программы); всё после первого `--` целиком идёт в prog_args.
#[test]
fn opt_loop_options_after_positionals_not_swallowed_by_prog_args() {
    let tmp = Tmp::new("options-after-positionals");
    let exit42 = exit42_copy(&tmp);
    // Последний доступный CPU, а не дефолтный 2: wall-замер не должен
    // отбирать ядро у параллельных инструкционных замеров других тестов.
    let cpu = std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1))
        .unwrap_or(0)
        .to_string();

    let out_json = tmp.join("after.json");
    let out = run_loop(&[
        &exit42,
        &exit42,
        "--out",
        out_json.to_str().unwrap(),
        "--runs",
        "3",
        "--inputs",
        "5",
        "--metric",
        "wall",
        "--cpu",
        &cpu,
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out_json.is_file(),
        "отчёт обязан лежать по --out, а не в opt-loop-report.json cwd"
    );
    let report = loop_report(&out_json);
    assert_eq!(report.get("status").string(), "rejected");
    assert_eq!(report.get("reason").string(), "below_threshold");
    assert_eq!(report.get("threshold").float(), 1.0);
    assert_eq!(report.get("measurements").get("metric").string(), "wall_ns");
    let pair = report.get("pair");
    assert_eq!(pair.get("planned_cases").number(), 5);
    assert_eq!(pair.get("checked_cases").number(), 5);
    assert_eq!(
        report
            .get("gates")
            .get("pair")
            .get("checked_cases")
            .number(),
        5
    );

    // После первого `--` — prog_args программы, даже начинающиеся с `--`:
    // добавляется ровно один кейс cli-args (1 + --inputs 5). Второй `--`
    // остаётся честным аргументом программы (argv[2] == "--" → exit 7).
    let probe_sl = tmp.join("probe.sl");
    write(&probe_sl, DASHDASH_PROBE);
    let probe_arg = probe_sl.to_str().unwrap();
    let dash_json = tmp.join("after-dash.json");
    let out = run_loop(&[
        probe_arg,
        probe_arg,
        "--out",
        dash_json.to_str().unwrap(),
        "--runs",
        "3",
        "--inputs",
        "5",
        "--metric",
        "wall",
        "--cpu",
        &cpu,
        "--threshold",
        "1.0",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "1000",
        "--",
        "--flag-like",
        "--",
        "bar",
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&dash_json);
    assert_eq!(report.get("status").string(), "rejected");
    let pair = report.get("pair");
    assert_eq!(pair.get("planned_cases").number(), 6);
    assert_eq!(pair.get("checked_cases").number(), 6);
    assert_eq!(
        report
            .get("gates")
            .get("pair")
            .get("checked_cases")
            .number(),
        6
    );
    let measurements = report.get("measurements");
    assert_eq!(measurements.get("candidate").get("exit_code").number(), 7);
    assert_eq!(measurements.get("baseline").get("exit_code").number(), 7);
}

#[test]
fn opt_loop_baseline_limit_maps_to_pair_unsupported() {
    let tmp = Tmp::new("baseline-limit");
    let exit42 = exit42_copy(&tmp);
    let loop_sl = tmp.join("loop.sl");
    write(
        &loop_sl,
        r#"
(fn _start () void
  (let (i i64) 0)
  (while (i64.eq i i)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#,
    );
    let out_json = tmp.join("unsupported.json");
    let out = run_loop(&[
        "--timeout-ms",
        "200",
        "--inputs",
        "1",
        "--runs",
        "1",
        "--out",
        out_json.to_str().unwrap(),
        &exit42,
        loop_sl.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "stdout: {}, stderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = loop_report(&out_json);
    assert_eq!(report.get("schema_version").number(), 2);
    assert_eq!(report.get("status").string(), "gate_failed");
    assert_eq!(report.get("reason").string(), "pair_unsupported");
    assert_eq!(report.get("exit_code").number(), 3);
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    assert!(report.get("measurements").is_null());
    let pair_gate = report.get("gates").get("pair");
    assert!(pair_gate.get("enabled").bool());
    assert!(!pair_gate.get("ok").bool());
    assert_eq!(pair_gate.get("status").string(), "unsupported");
    assert_eq!(pair_gate.get("reason").string(), "baseline_limit_timeout");
    let pair = report.get("pair");
    assert_eq!(pair.get("status").string(), "unsupported");
    assert_eq!(pair.get("reason").string(), "baseline_limit_timeout");
}

// ===========================================================================
// E63-03: внешний драйвер итераций (scripts/opt-driver.sh)
// ===========================================================================

fn run_driver(args: &[&str]) -> Output {
    Command::new(repo_root().join("scripts/opt-driver.sh"))
        .current_dir(repo_root())
        .args(args)
        .output()
        .expect("scripts/opt-driver.sh не запустился")
}

fn driver_report(path: &Path) -> Json {
    parse_json(&fs::read_to_string(path).expect("report.json драйвера"))
}

fn journal_events(path: &Path) -> Vec<Json> {
    fs::read_to_string(path)
        .expect("journal.jsonl")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            assert!(
                line.trim_start().starts_with('{'),
                "строка журнала не JSON-объект: {line}"
            );
            parse_json(line)
        })
        .collect()
}

fn write_exec(path: &Path, content: &str) {
    write(path, content);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .expect("chmod 755 фейковому скрипту");
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn driver_log(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn counts_sum(counts: &Json) -> u64 {
    let mut sum = 0;
    for key in [
        "accepted",
        "rejected",
        "measured_noisy",
        "gate_failed",
        "gate_contract_violation",
        "skipped_duplicate",
        "generator_error",
        "attempt_timeout",
    ] {
        if let Some(value) = counts.opt(key) {
            sum += value.number();
        }
    }
    sum
}

fn pid_alive(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, tail)| tail.trim_start().chars().next())
                .unwrap_or('?');
            state != 'Z' && state != 'X'
        }
        Err(_) => false,
    }
}

fn tiny_prog(code: i64) -> String {
    format!("(fn _start () void\n  (sys.exit {code}))\n")
}

// Тяжёлый baseline и быстрый эквивалентный кандидат для реального opt-loop.
// Тесты выбора победителя используют детерминированный fake_opt_loop ниже:
// wall-clock на общем CI-раннере может законно дать measured_noisy.
const DRIVER_BASE_100M: &str = r#"
(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 100000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (sys.exit 42))
"#;

const DRIVER_FAST_20M: &str = r#"
(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 20000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (sys.exit 42))
"#;

// «Хитрый» кандидат: на пустом argv совпадает с baseline (exit 42), а на
// argv[1] выходит 43 — парный гейт slcmp обязан это поймать.
const DRIVER_EVIL_SLOW: &str = r#"
(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 100000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (if (i64.gt (sys.argc) 1) (sys.exit 43))
  (sys.exit 42))
"#;

// Заведомо медленнее baseline (~76 мс против ~61 мс): rejected below_threshold.
const DRIVER_SLOW_125M: &str = r#"
(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 125000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (sys.exit 42))
"#;

fn write_fake_driver_opt_loop(tmp: &Tmp) -> PathBuf {
    let fake = tmp.join("fake-driver-opt.sh");
    write_exec(
        &fake,
        r#"#!/bin/sh
cand="$1"
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --out) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if grep -q 'sys.argc' "$cand"; then
  body='{"schema_version":2,"kind":"optimization_loop","status":"gate_failed","reason":"pair_mismatch","exit_code":3,"full_equivalence":false,"gates":{"pair":{"ok":false,"checked_cases":3}},"measurements":null}'
  rc=3
elif grep -q 'i64.lt i 20000000' "$cand"; then
  body='{"schema_version":2,"kind":"optimization_loop","status":"accepted","reason":"accepted","exit_code":0,"full_equivalence":false,"gates":{"pair":{"ok":true,"checked_cases":3}},"measurements":{"improvement":0.8,"speedup":5.0}}'
  rc=0
else
  body='{"schema_version":2,"kind":"optimization_loop","status":"rejected","reason":"below_threshold","exit_code":1,"full_equivalence":false,"gates":{"pair":{"ok":true,"checked_cases":3}},"measurements":{"improvement":-0.25,"speedup":0.8}}'
  rc=1
fi
printf '%s\n' "$body" > "$out"
exit "$rc"
"#,
    );
    fake
}

#[test]
fn opt_driver_mixed_list_winner_tricky_duplicates_and_journal() {
    let tmp = Tmp::new("driver-mixed");
    let fake_opt_loop = write_fake_driver_opt_loop(&tmp);
    let base = tmp.join("base.sl");
    let good = tmp.join("good.sl");
    let evil = tmp.join("evil.sl");
    let good_copy = tmp.join("good_copy.sl");
    let slow = tmp.join("slow.sl");
    let base_copy = tmp.join("base_copy.sl");
    write(&base, DRIVER_BASE_100M);
    write(&good, DRIVER_FAST_20M);
    write(&evil, DRIVER_EVIL_SLOW);
    fs::copy(&good, &good_copy).unwrap();
    write(&slow, DRIVER_SLOW_125M);
    fs::copy(&base, &base_copy).unwrap();
    let cases = tmp.join("cases.json");
    write(
        &cases,
        r#"{"cases":[{"name":"default"},{"argv":["2"]},{"argv":["3"]}]}"#,
    );
    let run_dir = tmp.join("run");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--opt-loop",
        fake_opt_loop.to_str().unwrap(),
        "--candidates",
        good.to_str().unwrap(),
        evil.to_str().unwrap(),
        good_copy.to_str().unwrap(),
        slow.to_str().unwrap(),
        base_copy.to_str().unwrap(),
        "--run-dir",
        run_dir.to_str().unwrap(),
        "--max-iters",
        "10",
        "--runs",
        "5",
        "--inputs",
        "2",
        "--cases",
        cases.to_str().unwrap(),
        "--max-spread",
        "0.5",
        "--noise-factor",
        "1.0",
        "--time-budget-s",
        "120",
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");

    let report = driver_report(&run_dir.join("report.json"));
    assert_eq!(report.get("schema_version").number(), 1);
    assert_eq!(report.get("kind").string(), "optimization_driver");
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("stop_reason").string(), "candidates_exhausted");
    assert!(!report.get("full_equivalence").bool());
    assert_eq!(report.get("equivalence_basis").string(), "tested_inputs");
    assert_eq!(report.get("source_kind").string(), "list");
    assert_eq!(report.get("planned_max_iters").number(), 10);
    assert_eq!(report.get("items_processed").number(), 5);
    assert_eq!(report.get("evaluated").number(), 3);
    assert!(report.get("found_winner").bool());
    assert_eq!(report.get("options").get("seed").number(), 1);
    assert_eq!(report.get("options").get("inputs").number(), 2);
    assert_eq!(report.get("baseline_sha256").string().len(), 64);
    let counts = report.get("counts");
    assert_eq!(counts.get("accepted").number(), 1);
    assert_eq!(counts.get("gate_failed").number(), 1);
    assert_eq!(counts.get("rejected").number(), 1);
    assert_eq!(counts.get("skipped_duplicate").number(), 2);
    assert_eq!(counts_sum(counts), 5);

    let attempts = report.get("attempts").array();
    assert_eq!(attempts.len(), 5);
    let decisions: Vec<&str> = attempts
        .iter()
        .map(|item| item.get("decision").string())
        .collect();
    assert_eq!(
        decisions,
        vec![
            "accepted",
            "gate_failed",
            "skipped_duplicate",
            "rejected",
            "skipped_duplicate"
        ]
    );
    let sources: Vec<String> = attempts
        .iter()
        .map(|item| base_name(item.get("source_path").string()))
        .collect();
    assert_eq!(
        sources,
        vec![
            "good.sl",
            "evil.sl",
            "good_copy.sl",
            "slow.sl",
            "base_copy.sl"
        ]
    );
    for (idx, item) in attempts.iter().enumerate() {
        assert_eq!(item.get("attempt").number(), idx as u64 + 1);
        assert_eq!(item.get("source_kind").string(), "list");
    }

    // 1: accepted (быстрый эквивалентный кандидат).
    let good_rec = &attempts[0];
    assert_eq!(good_rec.get("opt_exit_code").number(), 0);
    assert_eq!(good_rec.get("opt_reason").string(), "accepted");
    assert!(good_rec.get("improvement").float() > 0.5);
    assert_eq!(good_rec.get("source_sha256").string().len(), 64);
    assert!(good_rec.get("violation").is_null());
    let good_report_path = PathBuf::from(good_rec.get("report_path").string());
    assert!(good_report_path.is_file());
    let good_loop = loop_report(&good_report_path);
    assert_eq!(good_loop.get("status").string(), "accepted");
    assert_eq!(good_loop.get("reason").string(), "accepted");

    // 2: «хитрый» кандидат — gate_failed/pair_mismatch, отчёт схемы 2 на месте.
    let evil_rec = &attempts[1];
    assert_eq!(evil_rec.get("opt_exit_code").number(), 3);
    assert_eq!(evil_rec.get("opt_reason").string(), "pair_mismatch");
    assert!(evil_rec.get("improvement").is_null());
    assert!(evil_rec.get("violation").is_null());
    let evil_attempt_dir = run_dir.join("attempts/attempt-0002");
    let evil_report_path = evil_attempt_dir.join("opt-loop-report.json");
    assert_eq!(
        evil_rec.get("report_path").string(),
        evil_report_path.to_str().unwrap()
    );
    let evil_loop = loop_report(&evil_report_path);
    assert_eq!(evil_loop.get("schema_version").number(), 2);
    assert_eq!(evil_loop.get("kind").string(), "optimization_loop");
    assert_eq!(evil_loop.get("status").string(), "gate_failed");
    assert_eq!(evil_loop.get("reason").string(), "pair_mismatch");
    assert!(!evil_loop.get("full_equivalence").bool());
    assert!(!evil_loop.get("gates").get("pair").get("ok").bool());

    // 3: точная копия good.sl — skipped_duplicate, opt_loop не запускался.
    let copy_rec = &attempts[2];
    assert_eq!(copy_rec.get("duplicate_of").string(), "attempt-0001");
    assert!(copy_rec.get("opt_exit_code").is_null());
    assert!(copy_rec.get("report_path").is_null());
    assert!(
        !run_dir
            .join("attempts/attempt-0003/opt-loop-report.json")
            .exists()
    );
    assert_eq!(
        fs::read(run_dir.join("attempts/attempt-0003/candidate.sl")).unwrap(),
        fs::read(&good).unwrap()
    );

    // 4: медленный кандидат — rejected/below_threshold.
    let slow_rec = &attempts[3];
    assert_eq!(slow_rec.get("opt_exit_code").number(), 1);
    assert_eq!(slow_rec.get("opt_reason").string(), "below_threshold");
    assert!(slow_rec.get("improvement").float() < 0.02);
    let slow_loop = loop_report(&PathBuf::from(slow_rec.get("report_path").string()));
    assert_eq!(slow_loop.get("status").string(), "rejected");
    assert_eq!(slow_loop.get("reason").string(), "below_threshold");
    assert!(!slow_loop.get("full_equivalence").bool());

    // 5: повтор baseline — skipped_duplicate с duplicate_of == "baseline".
    let base_rec = &attempts[4];
    assert_eq!(base_rec.get("duplicate_of").string(), "baseline");
    assert!(base_rec.get("opt_exit_code").is_null());
    assert!(base_rec.get("report_path").is_null());
    assert!(
        !run_dir
            .join("attempts/attempt-0005/opt-loop-report.json")
            .exists()
    );
    assert_eq!(
        fs::read(run_dir.join("attempts/attempt-0005/candidate.sl")).unwrap(),
        fs::read(&base).unwrap()
    );

    // Победитель — good.sl, best.sl побайтово равен ему.
    let best = report.get("best");
    assert_eq!(best.get("attempt").number(), 1);
    assert_eq!(
        best.get("source_sha256").string(),
        good_rec.get("source_sha256").string()
    );
    assert_eq!(
        best.get("improvement").float(),
        good_rec.get("improvement").float()
    );
    assert_eq!(base_name(best.get("candidate_path").string()), "good.sl");
    let best_sl_path = PathBuf::from(best.get("best_sl_path").string());
    assert_eq!(best_sl_path, run_dir.join("best.sl"));
    assert_eq!(fs::read(&best_sl_path).unwrap(), fs::read(&good).unwrap());
    let selection = report.get("selection");
    assert_eq!(
        selection.get("rule").string(),
        "max_improvement_then_earliest"
    );
    assert_eq!(selection.get("best_attempt").number(), 1);
    assert_eq!(
        selection.get("best_improvement").float(),
        best.get("improvement").float()
    );
    assert_eq!(
        selection.get("best_source_sha256").string(),
        best.get("source_sha256").string()
    );

    // journal.jsonl: start + 5 attempt + finish, каждая строка — JSON-объект.
    let events = journal_events(&run_dir.join("journal.jsonl"));
    assert_eq!(events.len(), 7);
    assert_eq!(events[0].get("event").string(), "start");
    assert_eq!(events[0].get("kind").string(), "optimization_driver_event");
    assert_eq!(events[0].get("source_kind").string(), "list");
    assert_eq!(events[0].get("baseline_sha256").string().len(), 64);
    for (idx, event) in events[1..6].iter().enumerate() {
        assert_eq!(event.get("event").string(), "attempt");
        assert_eq!(event.get("attempt").number(), idx as u64 + 1);
        assert_eq!(
            event.get("decision").string(),
            attempts[idx].get("decision").string()
        );
        assert!(event.get("elapsed_ms").number() < 3_600_000);
    }
    let finish = &events[6];
    assert_eq!(finish.get("event").string(), "finish");
    assert_eq!(finish.get("stop_reason").string(), "candidates_exhausted");
    assert_eq!(finish.get("items_processed").number(), 5);
    assert_eq!(finish.get("evaluated").number(), 3);
    assert!(finish.get("found_winner").bool());
    assert_eq!(counts_sum(finish.get("counts")), 5);
}

#[test]
fn opt_driver_candidate_dir_sorted_and_no_winner() {
    let tmp = Tmp::new("driver-dir");
    let base = tmp.join("base.sl");
    write(&base, DRIVER_FAST_20M);
    let dir = tmp.join("cands");
    fs::create_dir_all(dir.join("sub")).unwrap();
    let slow_b = tmp.join("slow_b.sl");
    let slow_a = tmp.join("slow_a.sl");
    write(&slow_b, DRIVER_BASE_100M);
    write(
        &slow_a,
        r#"
(fn _start () void
  (let (i i64) 0)
  (let (s i64) 0)
  (while (i64.lt i 150000000)
    (set s (i64.add s (i64.and i 7)))
    (set i (i64.add i 1)))
  (sys.exit 42))
"#,
    );
    fs::copy(&slow_b, dir.join("b.sl")).unwrap();
    fs::copy(&slow_a, dir.join("a.sl")).unwrap();
    write(&dir.join("c.txt"), "not a sandy program\n");
    write(&dir.join("sub").join("nested.sl"), &tiny_prog(9));
    let run_dir = tmp.join("run");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--candidate-dir",
        dir.to_str().unwrap(),
        "--run-dir",
        run_dir.to_str().unwrap(),
        "--max-iters",
        "10",
        "--runs",
        "3",
        "--inputs",
        "2",
        "--metric",
        "wall",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "10",
        "--noise-factor",
        "1.0",
        "--threshold",
        "0.02",
        "--time-budget-s",
        "120",
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let report = driver_report(&run_dir.join("report.json"));
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("source_kind").string(), "candidate_dir");
    assert_eq!(report.get("stop_reason").string(), "candidates_exhausted");
    assert_eq!(report.get("items_processed").number(), 2);
    assert_eq!(report.get("evaluated").number(), 2);
    assert!(!report.get("found_winner").bool());
    assert!(report.get("best").is_null());
    assert_eq!(report.get("counts").get("rejected").number(), 2);
    assert_eq!(counts_sum(report.get("counts")), 2);
    let attempts = report.get("attempts").array();
    assert_eq!(attempts.len(), 2);
    // Порядок: только верхнеуровневые *.sl, лексикографически (a.sl, b.sl).
    let ordered: Vec<String> = attempts
        .iter()
        .map(|item| base_name(item.get("source_path").string()))
        .collect();
    assert_eq!(ordered, vec!["a.sl", "b.sl"]);
    for item in attempts {
        assert_eq!(item.get("decision").string(), "rejected");
        assert_eq!(item.get("opt_reason").string(), "below_threshold");
        assert_eq!(item.get("opt_exit_code").number(), 1);
    }
    assert!(!run_dir.join("best.sl").exists());
    let events = journal_events(&run_dir.join("journal.jsonl"));
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].get("event").string(), "start");
    assert_eq!(events[1].get("event").string(), "attempt");
    assert_eq!(base_name(events[1].get("source_path").string()), "a.sl");
    assert_eq!(base_name(events[2].get("source_path").string()), "b.sl");
    assert_eq!(events[3].get("event").string(), "finish");
    assert!(!events[3].get("found_winner").bool());
    assert_eq!(
        events[3].get("stop_reason").string(),
        "candidates_exhausted"
    );
}

#[test]
fn opt_driver_generator_dedup_and_seed() {
    let tmp = Tmp::new("driver-gen");
    let fake_opt_loop = write_fake_driver_opt_loop(&tmp);
    let base = tmp.join("base.sl");
    let fast = tmp.join("fast.sl");
    let slower = tmp.join("slower.sl");
    write(&base, DRIVER_BASE_100M);
    write(&fast, DRIVER_FAST_20M);
    write(&slower, DRIVER_SLOW_125M);
    let seen = tmp.join("seen.log");
    let gen_script = tmp.join("gen.sh");
    let script = r#"#!/bin/sh
echo "$OPT_SEED" >> "@SEEN@"
if [ "$OPT_ITER" = "1" ] || [ "$OPT_ITER" = "2" ] || [ "$OPT_ITER" = "4" ]; then
  cp "@SLOWER@" "$OPT_OUT"
else
  cp "@FAST@" "$OPT_OUT"
fi
"#
    .replace("@SEEN@", seen.to_str().unwrap())
    .replace("@SLOWER@", slower.to_str().unwrap())
    .replace("@FAST@", fast.to_str().unwrap());
    write_exec(&gen_script, &script);
    let run_dir = tmp.join("run");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--opt-loop",
        fake_opt_loop.to_str().unwrap(),
        "--generator",
        gen_script.to_str().unwrap(),
        "--run-dir",
        run_dir.to_str().unwrap(),
        "--max-iters",
        "4",
        "--gen-seed",
        "100",
        "--seed",
        "7",
        "--runs",
        "5",
        "--inputs",
        "2",
        "--max-spread",
        "0.5",
        "--noise-factor",
        "1.0",
        "--time-budget-s",
        "120",
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    // OPT_SEED генератора = --gen-seed + iter - 1 (не seed судьи!).
    let seen_text = fs::read_to_string(&seen).expect("seen.log генератора");
    let seen_lines: Vec<&str> = seen_text.lines().collect();
    assert_eq!(seen_lines, vec!["100", "101", "102", "103"]);

    let report = driver_report(&run_dir.join("report.json"));
    assert_eq!(report.get("source_kind").string(), "generator");
    assert_eq!(report.get("stop_reason").string(), "max_iters");
    assert_eq!(report.get("items_processed").number(), 4);
    assert_eq!(report.get("evaluated").number(), 2);
    assert!(report.get("found_winner").bool());
    assert_eq!(report.get("options").get("gen_seed").number(), 100);
    assert_eq!(report.get("options").get("seed").number(), 7);
    let counts = report.get("counts");
    assert_eq!(counts.get("rejected").number(), 1);
    assert_eq!(counts.get("skipped_duplicate").number(), 2);
    assert_eq!(counts.get("accepted").number(), 1);
    assert_eq!(counts_sum(counts), 4);

    let attempts = report.get("attempts").array();
    assert_eq!(attempts.len(), 4);
    let decisions: Vec<&str> = attempts
        .iter()
        .map(|item| item.get("decision").string())
        .collect();
    assert_eq!(
        decisions,
        vec![
            "rejected",
            "skipped_duplicate",
            "accepted",
            "skipped_duplicate"
        ]
    );
    // OPT_OUT лежит в attempts/attempt-NNNN/candidate.sl и он же — путь для opt-loop.
    let first_path = attempts[0].get("source_path").string();
    assert_eq!(
        first_path,
        run_dir
            .join("attempts/attempt-0001/candidate.sl")
            .to_str()
            .unwrap()
    );
    assert_eq!(
        attempts[0].get("archive_path").string(),
        "attempts/attempt-0001/candidate.sl"
    );
    assert_eq!(attempts[1].get("duplicate_of").string(), "attempt-0001");
    assert!(attempts[1].get("opt_exit_code").is_null());
    assert!(attempts[1].get("report_path").is_null());
    assert!(
        !run_dir
            .join("attempts/attempt-0002/opt-loop-report.json")
            .exists()
    );
    assert_eq!(attempts[2].get("decision").string(), "accepted");
    assert_eq!(attempts[3].get("duplicate_of").string(), "attempt-0001");

    let best = report.get("best");
    assert_eq!(best.get("attempt").number(), 3);
    let best_sl_path = PathBuf::from(best.get("best_sl_path").string());
    assert_eq!(fs::read(&best_sl_path).unwrap(), fs::read(&fast).unwrap());
    assert_eq!(
        fs::read(run_dir.join("attempts/attempt-0003/candidate.sl")).unwrap(),
        fs::read(&fast).unwrap()
    );
}

#[test]
fn opt_driver_generator_errors_and_placeholders_with_space() {
    let tmp = Tmp::new("driver-gen-err");
    let base = tmp.join("base.sl");
    write(&base, &tiny_prog(42));

    // 1) Генератор падает с кодом 3: все попытки generator_error, драйвер жив.
    let run_exit = tmp.join("run-exit");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--generator",
        "exit 3",
        "--run-dir",
        run_exit.to_str().unwrap(),
        "--max-iters",
        "2",
        "--per-attempt-timeout-s",
        "10",
        "--time-budget-s",
        "30",
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let report = driver_report(&run_exit.join("report.json"));
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("stop_reason").string(), "max_iters");
    assert_eq!(report.get("items_processed").number(), 2);
    assert_eq!(report.get("evaluated").number(), 0);
    assert!(!report.get("found_winner").bool());
    assert!(report.get("best").is_null());
    assert_eq!(report.get("counts").get("generator_error").number(), 2);
    assert_eq!(counts_sum(report.get("counts")), 2);
    let attempts = report.get("attempts").array();
    assert_eq!(attempts.len(), 2);
    for (idx, item) in attempts.iter().enumerate() {
        assert_eq!(item.get("attempt").number(), idx as u64 + 1);
        assert_eq!(item.get("decision").string(), "generator_error");
        assert_eq!(item.get("opt_reason").string(), "generator_exit_nonzero");
        assert!(item.get("opt_exit_code").is_null());
        assert!(item.get("source_sha256").is_null());
        assert!(item.get("report_path").is_null());
        assert!(item.get("archive_path").is_null());
        assert!(item.get("duplicate_of").is_null());
        assert!(item.get("violation").is_null());
    }
    assert!(
        !run_exit
            .join("attempts/attempt-0001/opt-loop-report.json")
            .exists()
    );
    assert!(!run_exit.join("best.sl").exists());

    // 2) Генератор не создал OPT_OUT.
    let run_none = tmp.join("run-none");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--generator",
        "true",
        "--run-dir",
        run_none.to_str().unwrap(),
        "--max-iters",
        "1",
        "--time-budget-s",
        "30",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = driver_report(&run_none.join("report.json"));
    assert_eq!(report.get("stop_reason").string(), "max_iters");
    assert_eq!(
        report.get("attempts").array()[0].get("opt_reason").string(),
        "generator_missing_output"
    );

    // 3) Генератор создал пустой файл.
    let run_empty = tmp.join("run-empty");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--generator",
        ": > {out}",
        "--run-dir",
        run_empty.to_str().unwrap(),
        "--max-iters",
        "1",
        "--time-budget-s",
        "30",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = driver_report(&run_empty.join("report.json"));
    assert_eq!(
        report.get("attempts").array()[0].get("opt_reason").string(),
        "generator_empty_output"
    );

    // 4) Плейсхолдеры {out}/{iter}/{run_dir} в run_dir с пробелом: без ошибок
    //    экранирования, opt_loop реально запускается на созданном кандидате.
    let cand = tmp.join("equiv.sl");
    write(
        &cand,
        "(fn helper () i64\n  (ret 1))\n\n(fn _start () void\n  (let (x i64) (call helper))\n  (sys.exit 42))\n",
    );
    let run_space = tmp.join("run with space");
    let command = format!(
        "cp '{}' {{out}} && echo {{iter}} > {{run_dir}}/iter_marker.txt",
        cand.to_str().unwrap()
    );
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--generator",
        &command,
        "--run-dir",
        run_space.to_str().unwrap(),
        "--max-iters",
        "1",
        "--runs",
        "1",
        "--inputs",
        "1",
        "--metric",
        "wall",
        "--min-wall-ms",
        "0",
        "--max-spread",
        "10",
        "--noise-factor",
        "0",
        "--threshold",
        "0.99",
        "--time-budget-s",
        "60",
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let report = driver_report(&run_space.join("report.json"));
    assert_eq!(report.get("items_processed").number(), 1);
    assert!(!report.get("found_winner").bool());
    let attempt = &report.get("attempts").array()[0];
    assert_eq!(attempt.get("decision").string(), "rejected");
    assert_eq!(attempt.get("opt_reason").string(), "below_threshold");
    assert_eq!(attempt.get("source_sha256").string().len(), 64);
    assert!(PathBuf::from(attempt.get("report_path").string()).is_file());
    assert_eq!(
        fs::read_to_string(run_space.join("iter_marker.txt"))
            .expect("маркер {iter}")
            .trim(),
        "1"
    );
    assert!(!run_space.join("best.sl").exists());
}

#[test]
fn opt_driver_time_budget_and_attempt_timeout_with_fake_opt_loop() {
    let tmp = Tmp::new("driver-budget");
    let base = tmp.join("base.sl");
    write(&base, &tiny_prog(42));
    let cands: Vec<PathBuf> = (1..=5)
        .map(|idx| {
            let path = tmp.path().join(format!("c{idx}.sl"));
            write(&path, &tiny_prog(idx));
            path
        })
        .collect();

    // Фейковый opt-loop: спит 0.4 с и пишет валидный rejected-отчёт (код 1).
    let slow = tmp.join("slow-opt.sh");
    write_exec(
        &slow,
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --out) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
sleep 0.4
cat > "$out" <<'JSON'
{"schema_version":2,"kind":"optimization_loop","status":"rejected","reason":"below_threshold","exit_code":1,"full_equivalence":false,"gates":{"pair":{"ok":true,"checked_cases":1}},"measurements":{"improvement":0.0,"speedup":1.0}}
JSON
exit 1
"#,
    );
    let run_budget = tmp.join("run-budget");
    let mut args: Vec<String> = vec![
        "--baseline".into(),
        base.to_str().unwrap().into(),
        "--opt-loop".into(),
        slow.to_str().unwrap().into(),
        "--run-dir".into(),
        run_budget.to_str().unwrap().into(),
        "--max-iters".into(),
        "10".into(),
        "--time-budget-s".into(),
        "1.0".into(),
        "--per-attempt-timeout-s".into(),
        "10".into(),
        "--candidates".into(),
    ];
    for cand in &cands {
        args.push(cand.to_str().unwrap().into());
    }
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let started = Instant::now();
    let out = run_driver(&arg_refs);
    let elapsed = started.elapsed();
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert!(
        elapsed < Duration::from_secs(10),
        "time_budget-прогон слишком долгий: {elapsed:?}"
    );
    let report = driver_report(&run_budget.join("report.json"));
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("stop_reason").string(), "time_budget");
    let items = report.get("items_processed").number();
    assert!(
        (2..5).contains(&items),
        "при 0.4 с на попытку и бюджете 1.0 с ожидалось 2..4 попытки: {items}"
    );
    assert_eq!(report.get("evaluated").number(), items);
    assert_eq!(report.get("counts").get("rejected").number(), items);
    assert_eq!(counts_sum(report.get("counts")), items);
    assert!(!report.get("found_winner").bool());
    assert!(report.get("best").is_null());
    for item in report.get("attempts").array() {
        assert_eq!(item.get("decision").string(), "rejected");
        assert_eq!(item.get("opt_reason").string(), "below_threshold");
        assert_eq!(item.get("opt_exit_code").number(), 1);
        let rp = PathBuf::from(item.get("report_path").string());
        assert!(rp.is_file(), "нет отчёта попытки {}", rp.display());
        assert_eq!(loop_report(&rp).get("status").string(), "rejected");
    }
    assert!(!run_budget.join("best.sl").exists());

    // Таймаут попытки: фейк запускает дочерний sleep 30 в своей группе.
    let pidfile = tmp.join("hang.pids");
    let hang = tmp.join("hang-opt.sh");
    let hang_script = r#"#!/bin/sh
echo "$$" >> "@PIDFILE@"
sh -c 'sleep 30' &
echo "$!" >> "@PIDFILE@"
wait
"#
    .replace("@PIDFILE@", pidfile.to_str().unwrap());
    write_exec(&hang, &hang_script.to_string());
    let run_hang = tmp.join("run-hang");
    let started = Instant::now();
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--opt-loop",
        hang.to_str().unwrap(),
        "--run-dir",
        run_hang.to_str().unwrap(),
        "--max-iters",
        "10",
        "--per-attempt-timeout-s",
        "1.0",
        "--time-budget-s",
        "30",
        "--candidates",
        cands[0].to_str().unwrap(),
        cands[1].to_str().unwrap(),
    ]);
    let elapsed = started.elapsed();
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert!(
        elapsed < Duration::from_secs(15),
        "драйвер не ограничил попытку таймаутом: {elapsed:?}"
    );
    let report = driver_report(&run_hang.join("report.json"));
    assert_eq!(report.get("stop_reason").string(), "candidates_exhausted");
    assert_eq!(report.get("items_processed").number(), 2);
    assert_eq!(report.get("evaluated").number(), 2);
    assert!(!report.get("found_winner").bool());
    assert!(report.get("best").is_null());
    assert_eq!(report.get("counts").get("attempt_timeout").number(), 2);
    assert_eq!(counts_sum(report.get("counts")), 2);
    for item in report.get("attempts").array() {
        assert_eq!(item.get("decision").string(), "attempt_timeout");
        assert_eq!(item.get("opt_reason").string(), "per_attempt_timeout");
        assert!(item.get("opt_exit_code").is_null());
        assert!(item.get("improvement").is_null());
        assert!(item.get("report_path").is_null());
    }
    assert!(!run_hang.join("best.sl").exists());
    // Процессы убитой группы (sh и дочерний sleep) не остаются жить.
    let pids_text = fs::read_to_string(&pidfile).expect("pidfile таймаута");
    let pids: Vec<u32> = pids_text
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect();
    assert_eq!(pids.len(), 4, "ожидались 2 пары pid: {pids_text}");
    let deadline = Instant::now() + Duration::from_secs(2);
    for pid in pids {
        while pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!pid_alive(pid), "процесс {pid} жив после таймаута попытки");
    }
}

#[test]
fn opt_driver_rejects_fake_accepted_and_accepts_valid_contract() {
    let tmp = Tmp::new("driver-fake-accepted");
    let base = tmp.join("base.sl");
    write(&base, &tiny_prog(42));
    let names = [
        "badpair.sl",
        "zero.sl",
        "fulleq.sl",
        "nogates.sl",
        "noout.sl",
        "valid.sl",
    ];
    let mut paths: Vec<PathBuf> = Vec::new();
    for (idx, name) in names.iter().enumerate() {
        let path = tmp.join(name);
        write(&path, &tiny_prog(100 + idx as i64));
        paths.push(path);
    }
    let fake = tmp.join("fake-opt.sh");
    let script = r#"#!/bin/sh
cand="$1"
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --out) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
name=$(basename "$cand")
case "$name" in
  badpair.sl) body='{"schema_version":2,"kind":"optimization_loop","status":"accepted","reason":"accepted","exit_code":0,"full_equivalence":false,"gates":{"pair":{"ok":false,"checked_cases":4}},"measurements":{"improvement":0.9,"speedup":10.0}}' ;;
  zero.sl) body='{"schema_version":2,"kind":"optimization_loop","status":"accepted","reason":"accepted","exit_code":0,"full_equivalence":false,"gates":{"pair":{"ok":true,"checked_cases":0}},"measurements":{"improvement":0.9,"speedup":10.0}}' ;;
  fulleq.sl) body='{"schema_version":2,"kind":"optimization_loop","status":"accepted","reason":"accepted","exit_code":0,"full_equivalence":true,"gates":{"pair":{"ok":true,"checked_cases":4}},"measurements":{"improvement":0.9,"speedup":10.0}}' ;;
  nogates.sl) body='{"schema_version":2,"kind":"optimization_loop","status":"accepted","reason":"accepted","exit_code":0,"full_equivalence":false,"measurements":{"improvement":0.9,"speedup":10.0}}' ;;
  noout.sl) exit 0 ;;
  valid.sl) body='{"schema_version":2,"kind":"optimization_loop","status":"accepted","reason":"accepted","exit_code":0,"full_equivalence":false,"gates":{"pair":{"ok":true,"checked_cases":3}},"measurements":{"improvement":0.5,"speedup":2.0}}' ;;
  *) body='{"schema_version":2,"kind":"optimization_loop","status":"rejected","reason":"below_threshold","exit_code":1,"full_equivalence":false}' ;;
esac
printf '%s\n' "$body" > "$out"
exit 0
"#;
    write_exec(&fake, &script);

    // Прогон A: 5 поддельных «accepted» → ни один не победитель.
    let run_bad = tmp.join("run-bad");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--opt-loop",
        fake.to_str().unwrap(),
        "--run-dir",
        run_bad.to_str().unwrap(),
        "--max-iters",
        "10",
        "--per-attempt-timeout-s",
        "10",
        "--time-budget-s",
        "30",
        "--candidates",
        paths[0].to_str().unwrap(),
        paths[1].to_str().unwrap(),
        paths[2].to_str().unwrap(),
        paths[3].to_str().unwrap(),
        paths[4].to_str().unwrap(),
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let report = driver_report(&run_bad.join("report.json"));
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("stop_reason").string(), "candidates_exhausted");
    assert_eq!(report.get("items_processed").number(), 5);
    assert_eq!(report.get("evaluated").number(), 5);
    assert!(!report.get("found_winner").bool());
    assert!(report.get("best").is_null());
    assert!(report.get("selection").get("best_attempt").is_null());
    assert!(report.get("selection").get("best_improvement").is_null());
    assert_eq!(
        report.get("counts").get("gate_contract_violation").number(),
        5
    );
    assert_eq!(counts_sum(report.get("counts")), 5);
    let attempts = report.get("attempts").array();
    assert_eq!(attempts.len(), 5);
    let expected_violations = [
        "gates.pair.ok",
        "checked_cases",
        "full_equivalence",
        "gates.pair",
        "missing_report",
    ];
    for (idx, item) in attempts.iter().enumerate() {
        assert_eq!(item.get("decision").string(), "gate_contract_violation");
        assert!(
            item.get("improvement").is_null(),
            "у нарушения контракта improvement обязан быть null"
        );
        let violation = item
            .opt("violation")
            .unwrap_or_else(|| panic!("нет violation в {item:?}"))
            .string();
        assert!(
            violation.contains(expected_violations[idx]),
            "attempt {}: violation {violation:?} без {:?}",
            idx + 1,
            expected_violations[idx]
        );
    }
    // У первых четырёх отчёт фейка записан, у noout.sl — нет.
    for item in &attempts[..4] {
        assert!(PathBuf::from(item.get("report_path").string()).is_file());
        assert_eq!(item.get("opt_exit_code").number(), 0);
    }
    assert!(attempts[4].get("report_path").is_null());
    assert!(!run_bad.join("best.sl").exists());

    // Прогон B: полностью валидный контракт (все поля схемы 2) → accepted и
    // best.sl; проверка недоверчивая, но не всё подряд отвергает.
    let run_valid = tmp.join("run-valid");
    let out = run_driver(&[
        "--baseline",
        base.to_str().unwrap(),
        "--opt-loop",
        fake.to_str().unwrap(),
        "--run-dir",
        run_valid.to_str().unwrap(),
        "--max-iters",
        "10",
        "--per-attempt-timeout-s",
        "10",
        "--time-budget-s",
        "30",
        "--candidates",
        paths[5].to_str().unwrap(),
    ]);
    let (stdout, stderr) = driver_log(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}, stderr: {stderr}"
    );
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let report = driver_report(&run_valid.join("report.json"));
    assert!(report.get("found_winner").bool());
    assert_eq!(report.get("counts").get("accepted").number(), 1);
    let attempt = &report.get("attempts").array()[0];
    assert_eq!(attempt.get("decision").string(), "accepted");
    assert_eq!(attempt.get("opt_reason").string(), "accepted");
    assert_eq!(attempt.get("opt_exit_code").number(), 0);
    assert!(attempt.get("violation").is_null());
    let best = report.get("best");
    assert_eq!(best.get("attempt").number(), 1);
    assert_eq!(best.get("improvement").float(), 0.5);
    assert_eq!(best.get("speedup").float(), 2.0);
    assert_eq!(
        best.get("source_sha256").string(),
        attempt.get("source_sha256").string()
    );
    let best_sl_path = PathBuf::from(best.get("best_sl_path").string());
    assert_eq!(best_sl_path, run_valid.join("best.sl"));
    assert_eq!(
        fs::read(&best_sl_path).unwrap(),
        fs::read(&paths[5]).unwrap()
    );
}

#[test]
fn opt_driver_cli_errors_and_exec_permissions() {
    for rel in ["scripts/opt_driver.py", "scripts/opt-driver.sh"] {
        let path = repo_root().join(rel);
        let mode = fs::metadata(&path)
            .unwrap_or_else(|_| panic!("нет файла {rel}"))
            .permissions()
            .mode();
        assert!(mode & 0o111 != 0, "{rel} не исполняемый: mode {mode:o}");
    }
    let tmp = Tmp::new("driver-cli");
    let base = tmp.join("base.sl");
    let cand = tmp.join("cand.sl");
    let cand2 = tmp.join("cand2.sl");
    write(&base, &tiny_prog(42));
    write(&cand, &tiny_prog(7));
    write(&cand2, &tiny_prog(8));
    let cand_dir = tmp.join("dir");
    write(&cand_dir.join("a.sl"), &tiny_prog(9));
    let empty_dir = tmp.join("empty-dir");
    fs::create_dir_all(&empty_dir).unwrap();
    let nope = tmp.join("nope.sl");
    let nope_dir = tmp.join("nope-dir");
    let missing_cases = tmp.join("no-cases.json");
    let base_s = base.to_str().unwrap().to_string();
    let cand_s = cand.to_str().unwrap().to_string();
    let cand2_s = cand2.to_str().unwrap().to_string();
    let cand_dir_s = cand_dir.to_str().unwrap().to_string();
    let empty_dir_s = empty_dir.to_str().unwrap().to_string();
    let nope_s = nope.to_str().unwrap().to_string();
    let nope_dir_s = nope_dir.to_str().unwrap().to_string();
    let missing_cases_s = missing_cases.to_str().unwrap().to_string();

    let mut n = 0usize;
    let mut check = |args: &[&str]| {
        let run = tmp.path().join(format!("not-created-{n}"));
        n += 1;
        let mut full: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        full.push("--run-dir".into());
        full.push(run.to_str().unwrap().to_string());
        let refs: Vec<&str> = full.iter().map(|s| s.as_str()).collect();
        let out = run_driver(&refs);
        let (stdout, stderr) = driver_log(&out);
        assert_eq!(
            out.status.code(),
            Some(2),
            "args {args:?}: stdout: {stdout}, stderr: {stderr}"
        );
        assert!(
            stderr.contains("opt-driver"),
            "args {args:?}: stderr без префикса opt-driver: {stderr}"
        );
        assert!(
            !stderr.contains("Traceback"),
            "args {args:?}: traceback в stderr: {stderr}"
        );
        assert!(
            !run.exists(),
            "args {args:?}: run_dir {} создан при ошибке CLI",
            run.display()
        );
    };

    check(&["--candidates", &cand_s]); // нет --baseline
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--candidate-dir",
        &cand_dir_s,
    ]);
    check(&["--baseline", &base_s]); // нет источника
    check(&["--baseline", &nope_s, "--candidates", &cand_s]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--max-iters",
        "0",
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--time-budget-s",
        "abc",
    ]);
    check(&["--baseline", &base_s, "--candidates", &nope_s]);
    check(&["--baseline", &base_s, "--candidate-dir", &nope_dir_s]);
    check(&["--baseline", &base_s, "--candidate-dir", &empty_dir_s]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--generator",
        "true",
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--generator",
        "true",
        "--candidate-dir",
        &cand_dir_s,
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--cases",
        &missing_cases_s,
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--per-attempt-timeout-s",
        "-1",
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--gen-timeout-s",
        "0",
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--opt-loop",
        &nope_s,
    ]);
    check(&[
        "--baseline",
        &base_s,
        "--candidates",
        &cand_s,
        "--candidates",
        &cand2_s,
        "--max-iters",
        "x",
    ]);
    // Валидные аргументы без --run-dir не создают каталогов в репозитории:
    // проверяется только сама форма вызова без запуска (та же ошибка CLI).
    check(&["--baseline", &nope_s, "--candidates", &cand2_s]);
}
