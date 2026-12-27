//! `slcmp` — парный компаратор двух программ SandyLang на явном наборе входов
//! (этап 63, E63-01).
//!
//! Собирает baseline и candidate через `sandyc` во временный каталог, дважды
//! прогоняет baseline на каждом кейсе (проверка фактической повторяемости),
//! один раз — candidate, и сравнивает наблюдаемое (`verdict`, `stdout`,
//! `stderr` с учётом `--stderr-policy`). Дополнительно (`--model`) сверяет
//! нативный baseline с эталонной моделью `slref` для кейсов с пустым stdin.
//! Эквивалентность никогда не заявляется полной: в отчёте всегда
//! `full_equivalence: false`, `equivalence_basis: "tested_inputs"`.
//!
//! Коды возврата: `0` — `equivalent_on_tested_inputs`; `1` — содержательный
//! отказ гейта (`mismatch`, `nondeterministic`, `unsupported`,
//! `model_unsupported`, `compile_error`); `2` — ошибка CLI/IO/формата
//! `--cases`/NUL в аргументах (`slcmp: error: …` в stderr, stdout пуст).
//! При кодах 0 и 1 stdout — ровно один JSON-объект отчёта (`schema_version: 1`,
//! `kind: "pair_compare"`); при `--report <path>` тот же JSON пишется в файл.

#![forbid(unsafe_code)]

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use sandyc::ast::Program;
use sandyc::diagnostic::escape_json;
use sandyc::spec::{
    DEFAULT_SLDIFF_MAX_STEPS, VERIFY_MAX_OUTPUT_BYTES_DEFAULT, VERIFY_MAX_STEPS_MAX,
    VERIFY_MAX_STEPS_MIN, VERIFY_MEMORY_BYTES_DEFAULT, VERIFY_TIMEOUT_MS_DEFAULT,
};
use sandyc::verify::{
    Coverage, RunLimits, RunOutcome, Verdict, collect_coverage, outcome_to_run, run_elf_io_limited,
    run_model_limited,
};
use sandyc::{consts, frontend, scope, sema};

const USAGE: &str = "\
slcmp — парный компаратор SandyLang: baseline vs candidate на наборе входов (этап 63)

Использование:
  slcmp --baseline <base.sl> --candidate <cand.sl> [--sandyc <path>]
        [--inputs <N>] [--seed <S>] [--cases <cases.json>]
        [--timeout-ms <ms>] [--memory-bytes <bytes>] [--max-output-bytes <bytes>]
        [--max-steps <N>] [--model] [--bounds-check]
        [--stderr-policy strict|ignore] [--repro-dir <dir>] [--report <path>]

Параметры:
  --baseline <file>      исходник эталона (обязателен)
  --candidate <file>     исходник кандидата (обязателен)
  --sandyc <path>        компилятор (по умолчанию $SANDYC или `sandyc` из PATH)
  --inputs <N>           число сгенерированных кейсов (0..=10000, по умолчанию 24;
                         первый сгенерированный кейс — пустые argv/stdin)
  --seed <S>             seed детерминированного генератора (по умолчанию 1)
  --cases <file.json>    файл явных кейсов: массив или {\"cases\": [...]}
  --timeout-ms <ms>      таймаут ELF (1..=600000, по умолчанию 5000)
  --memory-bytes <N>     RLIMIT_AS в байтах (0 — без лимита, по умолчанию 268435456)
  --max-output-bytes <N> лимит вывода в байтах (0 — без лимита, по умолчанию 1048576)
  --max-steps <N>        лимит шагов модели (по умолчанию 5000000)
  --model                дополнительно сверять baseline с моделью slref
                         (только кейсы с пустым stdin)
  --bounds-check         собирать обе программы с --bounds-check
  --stderr-policy <p>    strict (по умолчанию) или ignore (stderr не сравнивается)
  --repro-dir <dir>      каталог repro при сбое (по умолчанию временный)
  --report <path>        дополнительно записать JSON-отчёт в файл
  -h, --help             эта справка (stdout, код 0)

Коды возврата: 0 — equivalent_on_tested_inputs; 1 — mismatch/nondeterministic/
unsupported/model_unsupported/compile_error (JSON в stdout); 2 — ошибка CLI/IO/
формата (stderr `slcmp: error: …`, stdout пуст).
";

const MAX_ARGS_PER_CASE: usize = 256;
const MAX_ARGV_BYTES: usize = 64 * 1024;
const MAX_FILES_PER_CASE: usize = 64;
const MAX_FILE_BYTES_TOTAL: usize = 4 * 1024 * 1024;
const MAX_STDIN_BYTES: usize = 4 * 1024 * 1024;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_INPUTS: u64 = 10_000;
const JSON_MAX_DEPTH: usize = 32;
const HEX_PREFIX_BYTES: usize = 64;
const COMPILE_ERROR_PREVIEW_CHARS: usize = 2000;

const LIM_TESTED: &str = "эквивалентность подтверждена только на тестовых входах (tested_inputs); формального доказательства нет (full_equivalence: false)";
const LIM_ENV: &str = "ограниченная среда запуска (rlimits, таймаут, env_clear, приватный cwd), но не ОС-песочница: seccomp/namespaces не используются, сетевые и файловые syscall вне cwd не запрещены";
const LIM_MODEL_OFF: &str =
    "модель slref не запускалась (флаг --model не задан): сравнение выполнено только нативными ELF";
const LIM_IGNORE: &str =
    "политика stderr: ignore — stderr не сравнивался, совпадение stderr не заявляется";
const LIM_MODEL_STDIN: &str = "кейсы с непустым stdin не проверялись моделью slref: модель не получает произвольный поток stdin";
const LIM_FAILURE_CASE: &str = "mismatches содержит конкретный сбойный кейс из набора входов; глобальная минимальность длины входа не утверждается";

fn main() -> ExitCode {
    let args = match parse_os_args() {
        Ok(args) => args,
        Err(message) => return fail(&message),
    };
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => fail(&message),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("slcmp: error: {message}");
    eprint!("{USAGE}");
    ExitCode::from(2)
}

fn parse_os_args() -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (index, arg) in env::args_os().skip(1).enumerate() {
        let text = arg
            .into_string()
            .map_err(|_| format!("аргумент #{index} не является корректным UTF-8"))?;
        out.push(text);
    }
    Ok(out)
}

// ===========================================================================
// CLI
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StderrPolicy {
    Strict,
    Ignore,
}

impl StderrPolicy {
    fn as_str(self) -> &'static str {
        match self {
            StderrPolicy::Strict => "strict",
            StderrPolicy::Ignore => "ignore",
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "strict" => Ok(StderrPolicy::Strict),
            "ignore" => Ok(StderrPolicy::Ignore),
            _ => Err(format!(
                "некорректное значение --stderr-policy `{text}`: ожидается strict или ignore"
            )),
        }
    }
}

#[derive(Clone, Debug)]
struct Config {
    baseline: PathBuf,
    candidate: PathBuf,
    baseline_real: PathBuf,
    candidate_real: PathBuf,
    sandyc: PathBuf,
    inputs: u64,
    seed: u64,
    cases: Option<PathBuf>,
    timeout_ms: u64,
    memory_bytes: u64,
    max_output_bytes: u64,
    max_steps: u64,
    model: bool,
    bounds_check: bool,
    stderr_policy: StderrPolicy,
    repro_dir: Option<PathBuf>,
    report: Option<PathBuf>,
}

fn parse_u64(flag: &str, value: &str) -> Result<u64, String> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("некорректное значение {flag} `{value}`"));
    }
    value
        .parse::<u64>()
        .map_err(|_| format!("некорректное значение {flag} `{value}`"))
}

fn parse_path(flag: &str, value: &str) -> Result<PathBuf, String> {
    if value.is_empty() {
        return Err(format!("пустое значение {flag}"));
    }
    if value.contains('\0') {
        return Err(format!("значение {flag} содержит NUL байт"));
    }
    Ok(PathBuf::from(value))
}

fn canonical_source(flag: &str, path: &Path) -> Result<PathBuf, String> {
    let meta = fs::metadata(path)
        .map_err(|error| format!("файл {flag} `{}` недоступен: {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{flag} `{}` не является обычным файлом",
            path.display()
        ));
    }
    fs::canonicalize(path).map_err(|error| {
        format!(
            "не удалось разрешить путь {flag} `{}`: {error}",
            path.display()
        )
    })
}

fn parse_config(args: &[String]) -> Result<Config, String> {
    let mut baseline: Option<PathBuf> = None;
    let mut candidate: Option<PathBuf> = None;
    let mut sandyc = env::var_os("SANDYC")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("sandyc"));
    let mut inputs = 24u64;
    let mut seed = 1u64;
    let mut cases: Option<PathBuf> = None;
    let mut timeout_ms = VERIFY_TIMEOUT_MS_DEFAULT;
    let mut memory_bytes = VERIFY_MEMORY_BYTES_DEFAULT;
    let mut max_output_bytes = VERIFY_MAX_OUTPUT_BYTES_DEFAULT;
    let mut max_steps = DEFAULT_SLDIFF_MAX_STEPS;
    let mut model = false;
    let mut bounds_check = false;
    let mut stderr_policy = StderrPolicy::Strict;
    let mut repro_dir: Option<PathBuf> = None;
    let mut report: Option<PathBuf> = None;

    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let mut next = |flag: &str| -> Result<&String, String> {
            index += 1;
            args.get(index)
                .ok_or_else(|| format!("у аргумента {flag} нет значения"))
        };
        match flag {
            "--baseline" => baseline = Some(parse_path(flag, next(flag)?)?),
            "--candidate" => candidate = Some(parse_path(flag, next(flag)?)?),
            "--sandyc" => sandyc = parse_path(flag, next(flag)?)?,
            "--inputs" => {
                let value = parse_u64(flag, next(flag)?)?;
                if value > MAX_INPUTS {
                    return Err(format!("--inputs должно быть в диапазоне 0..={MAX_INPUTS}"));
                }
                inputs = value;
            }
            "--seed" => seed = parse_u64(flag, next(flag)?)?,
            "--cases" => cases = Some(parse_path(flag, next(flag)?)?),
            "--timeout-ms" => {
                let value = parse_u64(flag, next(flag)?)?;
                if value == 0 || value > MAX_TIMEOUT_MS {
                    return Err(format!(
                        "--timeout-ms должно быть в диапазоне 1..={MAX_TIMEOUT_MS}"
                    ));
                }
                timeout_ms = value;
            }
            "--memory-bytes" => memory_bytes = parse_u64(flag, next(flag)?)?,
            "--max-output-bytes" => max_output_bytes = parse_u64(flag, next(flag)?)?,
            "--max-steps" => {
                let value = parse_u64(flag, next(flag)?)?;
                if value < VERIFY_MAX_STEPS_MIN || value > VERIFY_MAX_STEPS_MAX {
                    return Err(format!(
                        "--max-steps должно быть в диапазоне {VERIFY_MAX_STEPS_MIN}..={VERIFY_MAX_STEPS_MAX}"
                    ));
                }
                max_steps = value;
            }
            "--model" => model = true,
            "--bounds-check" => bounds_check = true,
            "--stderr-policy" => stderr_policy = StderrPolicy::parse(next(flag)?)?,
            "--repro-dir" => repro_dir = Some(parse_path(flag, next(flag)?)?),
            "--report" => report = Some(parse_path(flag, next(flag)?)?),
            "-h" | "--help" => {
                return Err("справка запрашивается только отдельным аргументом -h/--help".into());
            }
            other if other.starts_with('-') => {
                return Err(format!("неизвестный флаг `{other}`"));
            }
            other => return Err(format!("лишний аргумент `{other}`")),
        }
        index += 1;
    }
    let baseline = baseline.ok_or_else(|| "не задан --baseline <base.sl>".to_string())?;
    let candidate = candidate.ok_or_else(|| "не задан --candidate <cand.sl>".to_string())?;
    Ok(Config {
        baseline: baseline.clone(),
        candidate: candidate.clone(),
        baseline_real: baseline,
        candidate_real: candidate,
        sandyc,
        inputs,
        seed,
        cases,
        timeout_ms,
        memory_bytes,
        max_output_bytes,
        max_steps,
        model,
        bounds_check,
        stderr_policy,
        repro_dir,
        report,
    })
}

// ===========================================================================
// Локальный JSON-парсер (без внешних crate)
// ===========================================================================

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn parse_document(text: &'a str) -> Result<Json, String> {
        let mut parser = Self {
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        parser.skip_ws();
        let value = parser.value()?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err(format!("хвост JSON на позиции {}", parser.pos));
        }
        Ok(value)
    }

    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.bytes.get(self.pos).copied() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.number().map(Json::Int),
            Some(other) => Err(format!(
                "неожиданный символ `{}` на позиции {}",
                other as char, self.pos
            )),
            None => Err("неожиданный конец JSON".to_string()),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(())
        } else {
            Err(format!("ожидалось `{word}` на позиции {}", self.pos))
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        if self.depth >= JSON_MAX_DEPTH {
            return Err(format!(
                "превышена максимальная глубина JSON ({JSON_MAX_DEPTH})"
            ));
        }
        self.depth += 1;
        let result = self.object_inner();
        self.depth -= 1;
        result
    }

    fn object_inner(&mut self) -> Result<Json, String> {
        self.pos += 1; // '{'
        let mut fields: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Json::Obj(fields));
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err(format!(
                    "ожидался ключ объекта JSON на позиции {}",
                    self.pos
                ));
            }
            let key = self.string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("ожидался `:` после ключа на позиции {}", self.pos));
            }
            self.pos += 1;
            let value = self.value()?;
            if fields.iter().any(|(existing, _)| existing == &key) {
                return Err(format!("дубликат ключа объекта JSON `{key}`"));
            }
            fields.push((key, value));
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(fields));
                }
                Some(other) => {
                    return Err(format!(
                        "ожидалась `,` или `}}` на позиции {}, получено `{}`",
                        self.pos, *other as char
                    ));
                }
                None => return Err("неожиданный конец JSON".to_string()),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        if self.depth >= JSON_MAX_DEPTH {
            return Err(format!(
                "превышена максимальная глубина JSON ({JSON_MAX_DEPTH})"
            ));
        }
        self.depth += 1;
        let result = self.array_inner();
        self.depth -= 1;
        result
    }

    fn array_inner(&mut self) -> Result<Json, String> {
        self.pos += 1; // '['
        let mut values = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Json::Arr(values));
        }
        loop {
            values.push(self.value()?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(values));
                }
                Some(other) => {
                    return Err(format!(
                        "ожидалась `,` или `]` на позиции {}, получено `{}`",
                        self.pos, *other as char
                    ));
                }
                None => return Err("неожиданный конец JSON".to_string()),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("ожидалась строка JSON на позиции {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        let mut raw_start = self.pos;
        loop {
            let Some(&byte) = self.bytes.get(self.pos) else {
                return Err("обрыв строки JSON".to_string());
            };
            match byte {
                b'"' => {
                    out.push_str(
                        std::str::from_utf8(&self.bytes[raw_start..self.pos])
                            .map_err(|_| "некорректный UTF-8 в строке JSON".to_string())?,
                    );
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    out.push_str(
                        std::str::from_utf8(&self.bytes[raw_start..self.pos])
                            .map_err(|_| "некорректный UTF-8 в строке JSON".to_string())?,
                    );
                    self.pos += 1;
                    let escaped = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "обрыв escape-последовательности JSON".to_string())?;
                    self.pos += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let unit = self.hex4()?;
                            let ch =
                                if (0xD800..=0xDBFF).contains(&unit) {
                                    if !self.bytes[self.pos..].starts_with(b"\\u") {
                                        return Err("непарный суррогат UTF-16 в \\u escape JSON"
                                            .to_string());
                                    }
                                    self.pos += 2;
                                    let low = self.hex4()?;
                                    if !(0xDC00..=0xDFFF).contains(&low) {
                                        return Err("непарный суррогат UTF-16 в \\u escape JSON"
                                            .to_string());
                                    }
                                    let code = 0x10000
                                        + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    char::from_u32(code).ok_or_else(|| {
                                        "некорректная кодовая точка UTF-16".to_string()
                                    })?
                                } else if (0xDC00..=0xDFFF).contains(&unit) {
                                    return Err(
                                        "непарный суррогат UTF-16 в \\u escape JSON".to_string()
                                    );
                                } else {
                                    char::from_u32(unit as u32)
                                        .ok_or_else(|| "некорректная кодовая точка".to_string())?
                                };
                            out.push(ch);
                        }
                        other => {
                            return Err(format!(
                                "неизвестная escape-последовательность `\\{}` в JSON",
                                other as char
                            ));
                        }
                    }
                    raw_start = self.pos;
                }
                0x00..=0x1f => {
                    return Err(format!(
                        "управляющий символ 0x{byte:02x} в строке JSON на позиции {}",
                        self.pos
                    ));
                }
                _ => self.pos += 1,
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("обрыв \\u escape JSON".to_string());
        }
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.bytes[self.pos];
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => {
                    return Err(format!(
                        "некорректная hex-цифра в \\u escape на позиции {}",
                        self.pos
                    ));
                }
            };
            value = (value << 4) | digit as u16;
            self.pos += 1;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<i64, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos).copied() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while self.bytes.get(self.pos).is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("некорректное число JSON на позиции {start}")),
        }
        if matches!(self.bytes.get(self.pos), Some(b'.' | b'e' | b'E')) {
            return Err(format!(
                "дробные/экспоненциальные числа JSON не поддерживаются (позиция {start})"
            ));
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "некорректное число JSON".to_string())?;
        text.parse::<i64>()
            .map_err(|_| format!("число JSON вне диапазона i64: `{text}`"))
    }
}

// ===========================================================================
// Кейсы: формат --cases и генератор
// ===========================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct CaseSpec {
    name: String,
    argv: Vec<String>,
    stdin: Vec<u8>,
    files: Vec<(String, Vec<u8>)>,
    timeout_ms: Option<u64>,
}

struct ParsedCase {
    name: Option<String>,
    argv: Vec<String>,
    stdin: Vec<u8>,
    files: Vec<(String, Vec<u8>)>,
    timeout_ms: Option<u64>,
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err("hex-строка нечётной длины".to_string());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let digit = |byte: u8| -> Result<u8, String> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(format!("некорректный hex-символ `{}`", byte as char)),
        }
    };
    for pair in bytes.chunks(2) {
        out.push((digit(pair[0])? << 4) | digit(pair[1])?);
    }
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_prefix(bytes: &[u8]) -> String {
    hex_encode(&bytes[..bytes.len().min(HEX_PREFIX_BYTES)])
}

fn validate_file_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("недопустимое имя файла в кейсе: {name:?}"));
    }
    Ok(())
}

fn parse_stdin_value(value: &Json, label: &str) -> Result<Vec<u8>, String> {
    match value {
        Json::Str(text) => {
            if text.len() > MAX_STDIN_BYTES {
                return Err(format!(
                    "{label}: stdin больше лимита {MAX_STDIN_BYTES} байт"
                ));
            }
            Ok(text.as_bytes().to_vec())
        }
        _ => Err(format!("{label}: ожидалась строка")),
    }
}

fn parse_files_obj(value: &Json, label: &str, hex: bool) -> Result<Vec<(String, Vec<u8>)>, String> {
    let Json::Obj(fields) = value else {
        return Err(format!("{label}: ожидался объект"));
    };
    let mut out = Vec::with_capacity(fields.len());
    for (name, content) in fields {
        validate_file_name(name)?;
        let bytes = match content {
            Json::Str(text) => {
                if hex {
                    decode_hex(text).map_err(|e| format!("{label} `{name}`: {e}"))?
                } else {
                    text.as_bytes().to_vec()
                }
            }
            _ => return Err(format!("{label} `{name}`: ожидалась строка")),
        };
        out.push((name.clone(), bytes));
    }
    Ok(out)
}

fn cases_from_json(root: Json) -> Result<Vec<ParsedCase>, String> {
    let items = match root {
        Json::Arr(items) => items,
        Json::Obj(fields) => {
            let mut found = None;
            for (key, value) in fields {
                if key == "cases" {
                    found = Some(value);
                }
            }
            match found {
                Some(Json::Arr(items)) => items,
                Some(_) => return Err("--cases: поле `cases` должно быть массивом".to_string()),
                None => return Err("--cases: в объекте нет поля `cases`".to_string()),
            }
        }
        _ => {
            return Err("--cases: ожидался массив кейсов или объект с полем `cases`".to_string());
        }
    };
    let mut cases = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let Json::Obj(fields) = item else {
            return Err(format!("--cases: кейс #{index} должен быть объектом"));
        };
        let label = format!("--cases: кейс #{index}");
        let mut name: Option<String> = None;
        let mut argv: Vec<String> = Vec::new();
        let mut stdin: Option<Vec<u8>> = None;
        let mut stdin_hex: Option<Vec<u8>> = None;
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut files_hex: Vec<(String, Vec<u8>)> = Vec::new();
        let mut timeout_ms: Option<u64> = None;
        for (key, value) in fields {
            match key.as_str() {
                "name" => match value {
                    Json::Str(text) => {
                        if text.contains('\0') {
                            return Err(format!("{label}: name содержит NUL байт"));
                        }
                        name = Some(text);
                    }
                    _ => return Err(format!("{label}: поле `name` должно быть строкой")),
                },
                "argv" => {
                    let Json::Arr(items) = value else {
                        return Err(format!("{label}: поле `argv` должно быть массивом строк"));
                    };
                    if items.len() > MAX_ARGS_PER_CASE {
                        return Err(format!(
                            "{label}: более {MAX_ARGS_PER_CASE} аргументов argv"
                        ));
                    }
                    let mut total = 0usize;
                    for arg in items {
                        let Json::Str(text) = arg else {
                            return Err(format!("{label}: элементы `argv` должны быть строками"));
                        };
                        if text.contains('\0') {
                            return Err(format!("{label}: аргумент argv содержит NUL байт"));
                        }
                        total = total.saturating_add(text.len());
                        if total > MAX_ARGV_BYTES {
                            return Err(format!(
                                "{label}: суммарная длина argv больше {MAX_ARGV_BYTES} байт"
                            ));
                        }
                        argv.push(text);
                    }
                }
                "stdin" => stdin = Some(parse_stdin_value(&value, &label)?),
                "stdin_hex" => {
                    let Json::Str(text) = value else {
                        return Err(format!("{label}: поле `stdin_hex` должно быть строкой"));
                    };
                    let bytes =
                        decode_hex(&text).map_err(|e| format!("{label}: stdin_hex: {e}"))?;
                    if bytes.len() > MAX_STDIN_BYTES {
                        return Err(format!(
                            "{label}: stdin_hex больше лимита {MAX_STDIN_BYTES} байт"
                        ));
                    }
                    stdin_hex = Some(bytes);
                }
                "files" => files = parse_files_obj(&value, &format!("{label}: files"), false)?,
                "files_hex" => {
                    files_hex = parse_files_obj(&value, &format!("{label}: files_hex"), true)?;
                }
                "timeout_ms" => {
                    let Json::Int(value) = value else {
                        return Err(format!("{label}: поле `timeout_ms` должно быть целым"));
                    };
                    if !(1..=MAX_TIMEOUT_MS as i64).contains(&value) {
                        return Err(format!(
                            "{label}: timeout_ms должно быть в диапазоне 1..={MAX_TIMEOUT_MS}"
                        ));
                    }
                    timeout_ms = Some(value as u64);
                }
                _ => {
                    // Неизвестные поля кейса допускаются (типы известных строгие).
                }
            }
        }
        if stdin.is_some() && stdin_hex.is_some() {
            return Err(format!(
                "{label}: нельзя задавать одновременно `stdin` и `stdin_hex`"
            ));
        }
        let stdin_bytes = stdin.or(stdin_hex).unwrap_or_default();
        for (hex_name, _) in &files_hex {
            if files.iter().any(|(name, _)| name == hex_name) {
                return Err(format!(
                    "{label}: файл `{hex_name}` задан и в `files`, и в `files_hex`"
                ));
            }
        }
        files.extend(files_hex);
        if files.len() > MAX_FILES_PER_CASE {
            return Err(format!(
                "{label}: более {MAX_FILES_PER_CASE} файлов в кейсе"
            ));
        }
        let total_file_bytes: usize = files.iter().map(|(_, bytes)| bytes.len()).sum();
        if total_file_bytes > MAX_FILE_BYTES_TOTAL {
            return Err(format!(
                "{label}: суммарный размер файлов больше {MAX_FILE_BYTES_TOTAL} байт"
            ));
        }
        cases.push(ParsedCase {
            name,
            argv,
            stdin: stdin_bytes,
            files,
            timeout_ms,
        });
    }
    Ok(cases)
}

fn parse_cases_file(path: &Path) -> Result<Vec<ParsedCase>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("не удалось прочитать --cases `{}`: {e}", path.display()))?;
    let root = JsonParser::parse_document(&text)
        .map_err(|e| format!("--cases `{}`: {e}", path.display()))?;
    cases_from_json(root).map_err(|e| format!("--cases `{}`: {e}", path.display()))
}

/// Детерминированный PRNG SplitMix64 (без внешних crate; константы
/// зафиксированы, чтобы последовательность не зависела от версий библиотек).
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

const GEN_INT_POOL: [&str; 16] = [
    "0",
    "1",
    "-1",
    "2",
    "3",
    "5",
    "10",
    "16",
    "32",
    "100",
    "127",
    "256",
    "1000",
    "65535",
    "2147483647",
    "-2147483648",
];
const GEN_STR_POOL: [&str; 2] = ["a", "test"];
const GEN_STDIN_POOL: [&str; 4] = ["0\n", "1\n", "5 7\n", "abc\n"];

fn generate_cases(seed: u64, count: usize) -> Vec<CaseSpec> {
    let mut rng = SplitMix64::new(seed);
    let mut cases = Vec::with_capacity(count);
    for index in 0..count {
        if index == 0 {
            cases.push(CaseSpec {
                name: "gen-0".to_string(),
                argv: Vec::new(),
                stdin: Vec::new(),
                files: Vec::new(),
                timeout_ms: None,
            });
            continue;
        }
        let argc = (rng.next() % 5) as usize;
        let mut argv = Vec::with_capacity(argc);
        for _ in 0..argc {
            let kind = rng.next() % 100;
            let value = if kind < 20 {
                GEN_INT_POOL[(rng.next() as usize) % GEN_INT_POOL.len()].to_string()
            } else if kind < 80 {
                let value = (rng.next() % 20_001) as i64 - 10_000;
                format!("{value}")
            } else {
                GEN_STR_POOL[(rng.next() as usize) % GEN_STR_POOL.len()].to_string()
            };
            argv.push(value);
        }
        let stdin = if rng.next() % 4 == 0 {
            GEN_STDIN_POOL[(rng.next() as usize) % GEN_STDIN_POOL.len()]
                .as_bytes()
                .to_vec()
        } else {
            Vec::new()
        };
        cases.push(CaseSpec {
            name: format!("gen-{index}"),
            argv,
            stdin,
            files: Vec::new(),
            timeout_ms: None,
        });
    }
    cases
}

// ===========================================================================
// Временный каталог и сборка
// ===========================================================================

struct WorkDirGuard {
    path: PathBuf,
}

impl WorkDirGuard {
    fn create() -> Result<Self, String> {
        let base = env::temp_dir();
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for attempt in 0..32u32 {
            let path = base.join(format!("slcmp-work-{pid}-{nanos}-{attempt}"));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(WorkDirGuard { path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("не удалось создать временный каталог: {error}"));
                }
            }
        }
        Err("не удалось создать временный каталог".to_string())
    }
}

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

enum BuildFailure {
    Spawn(String),
    Failed(String),
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(limit).collect();
        out.push('…');
        out
    }
}

fn compile_program(
    sandyc: &Path,
    source: &Path,
    exe: &Path,
    bounds_check: bool,
) -> Result<(), BuildFailure> {
    let mut cmd = Command::new(sandyc);
    cmd.arg(source);
    if bounds_check {
        cmd.arg("--bounds-check");
    }
    cmd.arg("-o").arg(exe);
    let output = cmd.output().map_err(|error| {
        BuildFailure::Spawn(format!(
            "не удалось запустить компилятор `{}`: {error}",
            sandyc.display()
        ))
    })?;
    if output.status.success() {
        return Ok(());
    }
    let mut message = String::new();
    for part in [&output.stderr, &output.stdout] {
        if !part.is_empty() {
            message.push_str(&String::from_utf8_lossy(part));
            if !message.ends_with('\n') {
                message.push('\n');
            }
        }
    }
    if message.trim().is_empty() {
        message = match output.status.code() {
            Some(code) => format!("sandyc завершился с кодом {code}\n"),
            None => "sandyc завершился по сигналу\n".to_string(),
        };
    }
    Err(BuildFailure::Failed(truncate_chars(
        &message,
        COMPILE_ERROR_PREVIEW_CHARS,
    )))
}

fn parse_program_for_coverage(path: &Path) -> Result<Program, String> {
    let first_error = |errors: &[sandyc::diagnostic::Diagnostic]| {
        errors
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_else(|| "нет описания".to_string())
    };
    let (mut program, files) = frontend::load_module(path).map_err(|errors| {
        format!(
            "загрузка модуля: {} ошибок; первая: {}",
            errors.len(),
            first_error(&errors)
        )
    })?;
    if let Err(mut errors) = consts::resolve(&mut program) {
        frontend::annotate_origin(&mut errors, &files);
        return Err(format!(
            "consts: {} ошибок; первая: {}",
            errors.len(),
            first_error(&errors)
        ));
    }
    if let Err(mut errors) = sema::check(&program) {
        frontend::annotate_origin(&mut errors, &files);
        return Err(format!(
            "sema: {} ошибок; первая: {}",
            errors.len(),
            first_error(&errors)
        ));
    }
    scope::resolve(&mut program);
    Ok(program)
}

// ===========================================================================
// Сравнение исходов
// ===========================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct PairDiff {
    kind: &'static str,
    message: String,
}

fn verdict_str(verdict: Verdict) -> String {
    match verdict {
        Verdict::Exit(code) => format!("exit:{code}"),
        Verdict::Signal(signal) => format!("signal:{signal}"),
        Verdict::Timeout => "timeout".to_string(),
        Verdict::MemoryLimit => "memory_limit".to_string(),
        Verdict::OutputLimit => "output_limit".to_string(),
    }
}

fn verdict_label(verdict: Verdict) -> String {
    match verdict {
        Verdict::Exit(code) => format!("exit {code}"),
        Verdict::Signal(signal) => format!("signal {signal}"),
        Verdict::Timeout => "timeout".to_string(),
        Verdict::MemoryLimit => "memory limit".to_string(),
        Verdict::OutputLimit => "output limit".to_string(),
    }
}

fn is_limit_verdict(verdict: Verdict) -> bool {
    matches!(
        verdict,
        Verdict::Timeout | Verdict::MemoryLimit | Verdict::OutputLimit
    )
}

fn baseline_limit_reason(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Timeout => "baseline_limit_timeout",
        Verdict::MemoryLimit => "baseline_limit_memory",
        Verdict::OutputLimit => "baseline_limit_output",
        _ => "baseline_limit_unknown",
    }
}

/// Чистая функция сравнения двух исходов запуска: `verdict` (код/сигнал/
/// лимит), `stdout` побайтово и `stderr` побайтово при `StderrPolicy::Strict`
/// (при `Ignore` stderr не сравнивается).
fn compare_pair_outcomes(
    a: &RunOutcome,
    b: &RunOutcome,
    stderr_policy: StderrPolicy,
) -> Result<(), PairDiff> {
    if a.verdict != b.verdict {
        return Err(PairDiff {
            kind: "verdict_mismatch",
            message: format!(
                "вердикт: {} против {}",
                verdict_label(a.verdict),
                verdict_label(b.verdict)
            ),
        });
    }
    if a.stdout != b.stdout {
        return Err(PairDiff {
            kind: "stdout_mismatch",
            message: format!(
                "stdout отличается: {} байт против {} байт",
                a.stdout.len(),
                b.stdout.len()
            ),
        });
    }
    if stderr_policy == StderrPolicy::Strict && a.stderr != b.stderr {
        return Err(PairDiff {
            kind: "stderr_mismatch",
            message: format!(
                "stderr отличается: {} байт против {} байт",
                a.stderr.len(),
                b.stderr.len()
            ),
        });
    }
    Ok(())
}

// ===========================================================================
// Отчёт
// ===========================================================================

fn jstr(text: &str) -> String {
    format!("\"{}\"", escape_json(text))
}

fn opt_jstr(value: &Option<String>) -> String {
    match value {
        Some(text) => jstr(text),
        None => "null".to_string(),
    }
}

fn opt_usize(value: Option<usize>) -> String {
    match value {
        Some(number) => number.to_string(),
        None => "null".to_string(),
    }
}

fn str_array(values: &[String]) -> String {
    let mut out = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&jstr(value));
    }
    out.push(']');
    out
}

fn unique_ops(sites: &[sandyc::verify::Site]) -> Vec<String> {
    let mut out = Vec::new();
    for site in sites {
        if !out.iter().any(|existing| existing == &site.operation) {
            out.push(site.operation.clone());
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
struct CoverageOut {
    baseline_nondeterministic: Vec<String>,
    candidate_nondeterministic: Vec<String>,
    baseline_external_effects: Vec<String>,
    candidate_external_effects: Vec<String>,
}

impl CoverageOut {
    fn from_coverage(baseline: &Coverage, candidate: &Coverage) -> Self {
        Self {
            baseline_nondeterministic: unique_ops(&baseline.nondeterministic),
            candidate_nondeterministic: unique_ops(&candidate.nondeterministic),
            baseline_external_effects: unique_ops(&baseline.external_effects),
            candidate_external_effects: unique_ops(&candidate.external_effects),
        }
    }

    fn write_json(&self, out: &mut String) {
        let _ = write!(
            out,
            "\"coverage\":{{\"baseline_nondeterministic\":{},\"candidate_nondeterministic\":{},\"baseline_external_effects\":{},\"candidate_external_effects\":{}}}",
            str_array(&self.baseline_nondeterministic),
            str_array(&self.candidate_nondeterministic),
            str_array(&self.baseline_external_effects),
            str_array(&self.candidate_external_effects),
        );
    }
}

struct MismatchFields {
    verdict: Option<String>,
    stdout_len: Option<usize>,
    stderr_len: Option<usize>,
    stdout_hex_prefix: Option<String>,
    stderr_hex_prefix: Option<String>,
}

fn outcome_fields(outcome: Option<&RunOutcome>) -> MismatchFields {
    match outcome {
        Some(outcome) => MismatchFields {
            verdict: Some(verdict_str(outcome.verdict)),
            stdout_len: Some(outcome.stdout.len()),
            stderr_len: Some(outcome.stderr.len()),
            stdout_hex_prefix: Some(hex_prefix(&outcome.stdout)),
            stderr_hex_prefix: Some(hex_prefix(&outcome.stderr)),
        },
        None => MismatchFields {
            verdict: None,
            stdout_len: None,
            stderr_len: None,
            stdout_hex_prefix: None,
            stderr_hex_prefix: None,
        },
    }
}

struct Mismatch {
    case_index: usize,
    case_name: String,
    reason: String,
    argv: Vec<String>,
    stdin_len: usize,
    files: Vec<String>,
    baseline: MismatchFields,
    baseline_second: MismatchFields,
    candidate: MismatchFields,
    model: MismatchFields,
    repro_dir: Option<String>,
}

impl Mismatch {
    fn new(
        case: &CaseSpec,
        case_index: usize,
        reason: &str,
        baseline: Option<&RunOutcome>,
        baseline_second: Option<&RunOutcome>,
        candidate: Option<&RunOutcome>,
        model: Option<&RunOutcome>,
    ) -> Self {
        Self {
            case_index,
            case_name: case.name.clone(),
            reason: reason.to_string(),
            argv: case.argv.clone(),
            stdin_len: case.stdin.len(),
            files: case.files.iter().map(|(name, _)| name.clone()).collect(),
            baseline: outcome_fields(baseline),
            baseline_second: outcome_fields(baseline_second),
            candidate: outcome_fields(candidate),
            model: outcome_fields(model),
            repro_dir: None,
        }
    }

    fn write_json(&self, out: &mut String) {
        let _ = write!(
            out,
            "{{\"case_index\":{},\"case_name\":{},\"reason\":{},\"argv\":{},\"stdin_len\":{},\"files\":{},",
            self.case_index,
            jstr(&self.case_name),
            jstr(&self.reason),
            str_array(&self.argv),
            self.stdin_len,
            str_array(&self.files),
        );
        let _ = write!(
            out,
            "\"baseline_verdict\":{},\"baseline_second_verdict\":{},\"candidate_verdict\":{},\"model_verdict\":{},",
            opt_jstr(&self.baseline.verdict),
            opt_jstr(&self.baseline_second.verdict),
            opt_jstr(&self.candidate.verdict),
            opt_jstr(&self.model.verdict),
        );
        let _ = write!(
            out,
            "\"baseline_stdout_len\":{},\"baseline_stderr_len\":{},\"baseline_stdout_hex_prefix\":{},\"baseline_stderr_hex_prefix\":{},",
            opt_usize(self.baseline.stdout_len),
            opt_usize(self.baseline.stderr_len),
            opt_jstr(&self.baseline.stdout_hex_prefix),
            opt_jstr(&self.baseline.stderr_hex_prefix),
        );
        let _ = write!(
            out,
            "\"baseline_second_stdout_len\":{},\"baseline_second_stderr_len\":{},\"baseline_second_stdout_hex_prefix\":{},\"baseline_second_stderr_hex_prefix\":{},",
            opt_usize(self.baseline_second.stdout_len),
            opt_usize(self.baseline_second.stderr_len),
            opt_jstr(&self.baseline_second.stdout_hex_prefix),
            opt_jstr(&self.baseline_second.stderr_hex_prefix),
        );
        let _ = write!(
            out,
            "\"candidate_stdout_len\":{},\"candidate_stderr_len\":{},\"candidate_stdout_hex_prefix\":{},\"candidate_stderr_hex_prefix\":{},",
            opt_usize(self.candidate.stdout_len),
            opt_usize(self.candidate.stderr_len),
            opt_jstr(&self.candidate.stdout_hex_prefix),
            opt_jstr(&self.candidate.stderr_hex_prefix),
        );
        let _ = write!(
            out,
            "\"model_stdout_len\":{},\"model_stderr_len\":{},\"model_stdout_hex_prefix\":{},\"model_stderr_hex_prefix\":{},",
            opt_usize(self.model.stdout_len),
            opt_usize(self.model.stderr_len),
            opt_jstr(&self.model.stdout_hex_prefix),
            opt_jstr(&self.model.stderr_hex_prefix),
        );
        let _ = write!(out, "\"repro_dir\":{}}}", opt_jstr(&self.repro_dir));
    }
}

struct Report {
    status: String,
    reason: Option<String>,
    exit_code: u8,
    baseline_path: String,
    baseline_source_bytes: usize,
    candidate_path: String,
    candidate_source_bytes: usize,
    inputs: u64,
    seed: u64,
    timeout_ms: u64,
    memory_bytes: u64,
    max_output_bytes: u64,
    max_steps: u64,
    model: bool,
    bounds_check: bool,
    stderr_policy: StderrPolicy,
    checked_cases: usize,
    passed_cases: usize,
    planned_cases: usize,
    model_checked_cases: usize,
    compile_error: Option<String>,
    mismatches: Vec<Mismatch>,
    repro_dir: Option<String>,
    coverage: CoverageOut,
    limitations: Vec<String>,
}

impl Report {
    fn new(
        cfg: &Config,
        planned_cases: usize,
        baseline_source_bytes: usize,
        candidate_source_bytes: usize,
    ) -> Self {
        let mut limitations = vec![LIM_TESTED.to_string(), LIM_ENV.to_string()];
        if !cfg.model {
            limitations.push(LIM_MODEL_OFF.to_string());
        }
        if cfg.stderr_policy == StderrPolicy::Ignore {
            limitations.push(LIM_IGNORE.to_string());
        }
        Self {
            status: "error".to_string(),
            reason: None,
            exit_code: 1,
            baseline_path: cfg.baseline.display().to_string(),
            baseline_source_bytes,
            candidate_path: cfg.candidate.display().to_string(),
            candidate_source_bytes,
            inputs: cfg.inputs,
            seed: cfg.seed,
            timeout_ms: cfg.timeout_ms,
            memory_bytes: cfg.memory_bytes,
            max_output_bytes: cfg.max_output_bytes,
            max_steps: cfg.max_steps,
            model: cfg.model,
            bounds_check: cfg.bounds_check,
            stderr_policy: cfg.stderr_policy,
            checked_cases: 0,
            passed_cases: 0,
            planned_cases,
            model_checked_cases: 0,
            compile_error: None,
            mismatches: Vec::new(),
            repro_dir: None,
            coverage: CoverageOut::default(),
            limitations,
        }
    }

    fn push_limitation(&mut self, text: &str) {
        if !self.limitations.iter().any(|existing| existing == text) {
            self.limitations.push(text.to_string());
        }
    }

    fn finish(mut self) -> Self {
        self.exit_code = if self.status == "equivalent_on_tested_inputs" {
            0
        } else {
            1
        };
        self
    }

    fn render_json(&self) -> String {
        let mut out = String::new();
        out.push('{');
        let _ = write!(
            out,
            "\"schema_version\":1,\"kind\":\"pair_compare\",\"status\":{},\"reason\":{},\"exit_code\":{},\"compile_error\":{},\"baseline\":{{\"path\":{},\"source_bytes\":{}}},\"candidate\":{{\"path\":{},\"source_bytes\":{}}},",
            jstr(&self.status),
            opt_jstr(&self.reason),
            self.exit_code,
            opt_jstr(&self.compile_error),
            jstr(&self.baseline_path),
            self.baseline_source_bytes,
            jstr(&self.candidate_path),
            self.candidate_source_bytes,
        );
        let _ = write!(
            out,
            "\"options\":{{\"inputs\":{},\"seed\":{},\"timeout_ms\":{},\"memory_bytes\":{},\"max_output_bytes\":{},\"max_steps\":{},\"model\":{},\"bounds_check\":{}}},",
            self.inputs,
            self.seed,
            self.timeout_ms,
            self.memory_bytes,
            self.max_output_bytes,
            self.max_steps,
            self.model,
            self.bounds_check,
        );
        let _ = write!(
            out,
            "\"full_equivalence\":false,\"equivalence_basis\":\"tested_inputs\",\"stderr_policy\":{},\"checked_cases\":{},\"passed_cases\":{},\"planned_cases\":{},\"model_checked_cases\":{},",
            jstr(self.stderr_policy.as_str()),
            self.checked_cases,
            self.passed_cases,
            self.planned_cases,
            self.model_checked_cases,
        );
        out.push_str("\"mismatches\":[");
        for (index, mismatch) in self.mismatches.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            mismatch.write_json(&mut out);
        }
        out.push_str("],");
        let _ = write!(out, "\"repro_dir\":{},", opt_jstr(&self.repro_dir));
        self.coverage.write_json(&mut out);
        out.push(',');
        let _ = write!(out, "\"limitations\":{}", str_array(&self.limitations));
        out.push('}');
        out
    }
}

fn describe_failure(status: &str, reason: &str, mismatch: &Mismatch) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "slcmp: failure");
    let _ = writeln!(out, "status: {status}");
    let _ = writeln!(out, "reason: {reason}");
    let _ = writeln!(
        out,
        "case_index: {} (name: {})",
        mismatch.case_index, mismatch.case_name
    );
    let _ = writeln!(
        out,
        "argv: {}",
        mismatch
            .argv
            .iter()
            .map(|arg| format!("{arg:?}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let _ = writeln!(out, "stdin_len: {}", mismatch.stdin_len);
    let _ = writeln!(out, "files: {}", mismatch.files.join(", "));
    let field = |name: &str, fields: &MismatchFields| -> String {
        format!(
            "{name}: verdict={:?} stdout_len={:?} stderr_len={:?} stdout_prefix={:?} stderr_prefix={:?}",
            fields.verdict,
            fields.stdout_len,
            fields.stderr_len,
            fields.stdout_hex_prefix,
            fields.stderr_hex_prefix
        )
    };
    let _ = writeln!(out, "{}", field("baseline", &mismatch.baseline));
    let _ = writeln!(
        out,
        "{}",
        field("baseline_second", &mismatch.baseline_second)
    );
    let _ = writeln!(out, "{}", field("candidate", &mismatch.candidate));
    let _ = writeln!(out, "{}", field("model", &mismatch.model));
    let _ = writeln!(out, "mismatch_reason: {}", mismatch.reason);
    out
}

fn save_repro(
    cfg: &Config,
    case: &CaseSpec,
    case_index: usize,
    baseline: Option<&RunOutcome>,
    baseline_second: Option<&RunOutcome>,
    candidate: Option<&RunOutcome>,
    model: Option<&RunOutcome>,
    report_text: &str,
) -> Result<PathBuf, String> {
    let dir = match &cfg.repro_dir {
        Some(path) => path.clone(),
        None => env::temp_dir().join(format!("slcmp-repro-{}", std::process::id())),
    };
    fs::create_dir_all(&dir).map_err(|error| {
        format!(
            "не удалось создать каталог repro `{}`: {error}",
            dir.display()
        )
    })?;

    let mut case_json = String::new();
    case_json.push('{');
    let _ = write!(
        case_json,
        "\"case_index\":{},\"name\":{},\"argv\":{},",
        case_index,
        jstr(&case.name),
        str_array(&case.argv)
    );
    let _ = write!(
        case_json,
        "\"stdin_hex\":{},\"timeout_ms\":{},",
        jstr(&hex_encode(&case.stdin)),
        match case.timeout_ms {
            Some(value) => value.to_string(),
            None => "null".to_string(),
        }
    );
    let _ = write!(
        case_json,
        "\"files\":{},\"files_hex\":{{",
        str_array(
            &case
                .files
                .iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>()
        )
    );
    for (index, (name, bytes)) in case.files.iter().enumerate() {
        if index > 0 {
            case_json.push(',');
        }
        let _ = write!(case_json, "{}:{}", jstr(name), jstr(&hex_encode(bytes)));
    }
    case_json.push_str("}}");

    let write = |name: &str, bytes: &[u8]| -> Result<(), String> {
        fs::write(dir.join(name), bytes)
            .map_err(|error| format!("не удалось записать repro-файл `{name}`: {error}"))
    };
    write("case.json", case_json.as_bytes())?;
    let empty: &[u8] = &[];
    write(
        "baseline.stdout",
        baseline.map(|o| o.stdout.as_slice()).unwrap_or(empty),
    )?;
    write(
        "baseline.stderr",
        baseline.map(|o| o.stderr.as_slice()).unwrap_or(empty),
    )?;
    write(
        "candidate.stdout",
        candidate.map(|o| o.stdout.as_slice()).unwrap_or(empty),
    )?;
    write(
        "candidate.stderr",
        candidate.map(|o| o.stderr.as_slice()).unwrap_or(empty),
    )?;
    if let Some(second) = baseline_second {
        write("baseline.second.stdout", &second.stdout)?;
        write("baseline.second.stderr", &second.stderr)?;
    }
    if let Some(model) = model {
        write("model.stdout", &model.stdout)?;
        write("model.stderr", &model.stderr)?;
    }
    write("report.txt", report_text.as_bytes())?;
    Ok(dir)
}

fn fail_case(
    report: &mut Report,
    cfg: &Config,
    case: &CaseSpec,
    case_index: usize,
    status: &str,
    reason: &str,
    mismatch_reason: &str,
    baseline: Option<&RunOutcome>,
    baseline_second: Option<&RunOutcome>,
    candidate: Option<&RunOutcome>,
    model: Option<&RunOutcome>,
) -> Result<(), String> {
    let mut mismatch = Mismatch::new(
        case,
        case_index,
        mismatch_reason,
        baseline,
        baseline_second,
        candidate,
        model,
    );
    let text = describe_failure(status, reason, &mismatch);
    let repro = save_repro(
        cfg,
        case,
        case_index,
        baseline,
        baseline_second,
        candidate,
        model,
        &text,
    )?;
    let repro_str = repro.display().to_string();
    mismatch.repro_dir = Some(repro_str.clone());
    report.mismatches.push(mismatch);
    report.repro_dir = Some(repro_str);
    report.status = status.to_string();
    report.reason = Some(reason.to_string());
    report.push_limitation(LIM_FAILURE_CASE);
    Ok(())
}

// ===========================================================================
// Основной сценарий сравнения
// ===========================================================================

fn prepare_run_dir(case_dir: &Path, name: &str, case: &CaseSpec) -> Result<PathBuf, String> {
    let dir = case_dir.join(name);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("создание рабочего каталога `{}`: {error}", dir.display()))?;
    for (file_name, bytes) in &case.files {
        fs::write(dir.join(file_name), bytes).map_err(|error| {
            format!(
                "запись входного файла `{file_name}` в `{}`: {error}",
                dir.display()
            )
        })?;
    }
    Ok(dir)
}

fn execute(cfg: &Config, cases: &[CaseSpec]) -> Result<Report, String> {
    let base_src = fs::read_to_string(&cfg.baseline_real).map_err(|error| {
        format!(
            "не удалось прочитать baseline `{}`: {error}",
            cfg.baseline.display()
        )
    })?;
    let cand_src = fs::read_to_string(&cfg.candidate_real).map_err(|error| {
        format!(
            "не удалось прочитать candidate `{}`: {error}",
            cfg.candidate.display()
        )
    })?;
    let work = WorkDirGuard::create()?;
    let mut report = Report::new(cfg, cases.len(), base_src.len(), cand_src.len());

    let base_exe = work.path.join("baseline.elf");
    let cand_exe = work.path.join("candidate.elf");

    match compile_program(&cfg.sandyc, &cfg.baseline_real, &base_exe, cfg.bounds_check) {
        Ok(()) => {}
        Err(BuildFailure::Spawn(message)) => return Err(message),
        Err(BuildFailure::Failed(message)) => {
            report.status = "compile_error".to_string();
            report.reason = Some("baseline_compile_failed".to_string());
            report.compile_error = Some(message);
            return Ok(report.finish());
        }
    }
    match compile_program(
        &cfg.sandyc,
        &cfg.candidate_real,
        &cand_exe,
        cfg.bounds_check,
    ) {
        Ok(()) => {}
        Err(BuildFailure::Spawn(message)) => return Err(message),
        Err(BuildFailure::Failed(message)) => {
            report.status = "compile_error".to_string();
            report.reason = Some("candidate_compile_failed".to_string());
            report.compile_error = Some(message);
            return Ok(report.finish());
        }
    }

    let base_prog = match parse_program_for_coverage(&cfg.baseline_real) {
        Ok(program) => program,
        Err(message) => {
            report.status = "compile_error".to_string();
            report.reason = Some("baseline_compile_failed".to_string());
            report.compile_error = Some(format!("внутренний разбор baseline: {message}"));
            return Ok(report.finish());
        }
    };
    let cand_prog = match parse_program_for_coverage(&cfg.candidate_real) {
        Ok(program) => program,
        Err(message) => {
            report.status = "compile_error".to_string();
            report.reason = Some("candidate_compile_failed".to_string());
            report.compile_error = Some(format!("внутренний разбор candidate: {message}"));
            return Ok(report.finish());
        }
    };
    let base_cov = collect_coverage(&base_prog);
    let cand_cov = collect_coverage(&cand_prog);
    report.coverage = CoverageOut::from_coverage(&base_cov, &cand_cov);

    let mut external_ops: Vec<String> = Vec::new();
    for op in report
        .coverage
        .baseline_external_effects
        .iter()
        .chain(report.coverage.candidate_external_effects.iter())
    {
        if !external_ops.contains(op) {
            external_ops.push(op.clone());
        }
    }
    if !external_ops.is_empty() {
        report.push_limitation(&format!(
            "программы используют внешние операции ({}): сравнение выполнено в изолированных копиях рабочего каталога, но сетевые и файловые syscall вне cwd не запрещены (seccomp/namespaces не используются)",
            external_ops.join(", ")
        ));
    }

    if !base_cov.nondeterministic.is_empty() || !cand_cov.nondeterministic.is_empty() {
        report.status = "nondeterministic".to_string();
        report.reason = Some(
            if !base_cov.nondeterministic.is_empty() {
                "baseline_static_nondeterministic"
            } else {
                "candidate_static_nondeterministic"
            }
            .to_string(),
        );
        return Ok(report.finish());
    }

    let mut model_stdin_note_added = false;
    for (index, case) in cases.iter().enumerate() {
        let case_dir = work.path.join(format!("case-{index}"));
        fs::create_dir_all(&case_dir)
            .map_err(|error| format!("создание каталога кейса {index}: {error}"))?;
        let limits = RunLimits {
            timeout_ms: case.timeout_ms.unwrap_or(cfg.timeout_ms),
            memory_bytes: cfg.memory_bytes,
            max_output_bytes: cfg.max_output_bytes,
        };

        let base1_dir = prepare_run_dir(&case_dir, "base-1", case)?;
        let base1 = run_elf_io_limited(&base_exe, &base1_dir, &case.argv, &case.stdin, &limits)
            .map_err(|error| format!("запуск baseline (кейс {index}): {error}"))?;
        if is_limit_verdict(base1.verdict) {
            let reason = baseline_limit_reason(base1.verdict);
            fail_case(
                &mut report,
                cfg,
                case,
                index,
                "unsupported",
                reason,
                reason,
                Some(&base1),
                None,
                None,
                None,
            )?;
            return Ok(report.finish());
        }

        let base2_dir = prepare_run_dir(&case_dir, "base-2", case)?;
        let base2 = run_elf_io_limited(&base_exe, &base2_dir, &case.argv, &case.stdin, &limits)
            .map_err(|error| format!("повторный запуск baseline (кейс {index}): {error}"))?;
        if is_limit_verdict(base2.verdict) {
            let reason = baseline_limit_reason(base2.verdict);
            fail_case(
                &mut report,
                cfg,
                case,
                index,
                "unsupported",
                reason,
                reason,
                Some(&base1),
                Some(&base2),
                None,
                None,
            )?;
            return Ok(report.finish());
        }
        if let Err(diff) = compare_pair_outcomes(&base1, &base2, cfg.stderr_policy) {
            fail_case(
                &mut report,
                cfg,
                case,
                index,
                "nondeterministic",
                "baseline_runtime_nondeterministic",
                &format!(
                    "baseline_nondeterministic: {} ({})",
                    diff.kind, diff.message
                ),
                Some(&base1),
                Some(&base2),
                None,
                None,
            )?;
            return Ok(report.finish());
        }

        let cand_dir = prepare_run_dir(&case_dir, "cand-1", case)?;
        let cand = run_elf_io_limited(&cand_exe, &cand_dir, &case.argv, &case.stdin, &limits)
            .map_err(|error| format!("запуск candidate (кейс {index}): {error}"))?;
        report.checked_cases += 1;
        if let Err(diff) = compare_pair_outcomes(&base1, &cand, cfg.stderr_policy) {
            fail_case(
                &mut report,
                cfg,
                case,
                index,
                "mismatch",
                diff.kind,
                diff.kind,
                Some(&base1),
                Some(&base2),
                Some(&cand),
                None,
            )?;
            return Ok(report.finish());
        }

        if cfg.model {
            if case.stdin.is_empty() {
                let model_result =
                    run_model_limited(&base_prog, cfg.max_steps, cfg.max_output_bytes, &case.argv);
                match outcome_to_run(&model_result) {
                    Err(message) => {
                        fail_case(
                            &mut report,
                            cfg,
                            case,
                            index,
                            "model_unsupported",
                            &message,
                            "model_unsupported",
                            Some(&base1),
                            Some(&base2),
                            Some(&cand),
                            None,
                        )?;
                        return Ok(report.finish());
                    }
                    Ok(model_outcome) => {
                        report.model_checked_cases += 1;
                        if let Err(diff) =
                            compare_pair_outcomes(&base1, &model_outcome, cfg.stderr_policy)
                        {
                            fail_case(
                                &mut report,
                                cfg,
                                case,
                                index,
                                "mismatch",
                                "model_vs_baseline_mismatch",
                                "model_vs_baseline_mismatch",
                                Some(&base1),
                                Some(&base2),
                                Some(&cand),
                                Some(&model_outcome),
                            )?;
                            let _ = diff;
                            return Ok(report.finish());
                        }
                    }
                }
            } else if !model_stdin_note_added {
                report.push_limitation(LIM_MODEL_STDIN);
                model_stdin_note_added = true;
            }
        }

        report.passed_cases += 1;
    }

    report.status = "equivalent_on_tested_inputs".to_string();
    report.reason = None;
    Ok(report.finish())
}

fn run(args: &[String]) -> Result<u8, String> {
    if args.len() == 1 && (args[0] == "-h" || args[0] == "--help") {
        print!("{USAGE}");
        return Ok(0);
    }
    let mut cfg = parse_config(args)?;
    cfg.baseline_real = canonical_source("--baseline", &cfg.baseline)?;
    cfg.candidate_real = canonical_source("--candidate", &cfg.candidate)?;
    let explicit = match &cfg.cases {
        Some(path) => parse_cases_file(path)?,
        None => Vec::new(),
    };
    let generated = generate_cases(cfg.seed, cfg.inputs as usize);
    let mut cases: Vec<CaseSpec> = Vec::with_capacity(explicit.len() + generated.len());
    for (index, parsed) in explicit.into_iter().enumerate() {
        let name = parsed.name.unwrap_or_else(|| format!("case-{index}"));
        cases.push(CaseSpec {
            name,
            argv: parsed.argv,
            stdin: parsed.stdin,
            files: parsed.files,
            timeout_ms: parsed.timeout_ms,
        });
    }
    cases.extend(generated);
    if cases.is_empty() {
        return Err(
            "пустой набор кейсов: задайте --cases с хотя бы одним кейсом или --inputs > 0"
                .to_string(),
        );
    }
    let report = execute(&cfg, &cases)?;
    let json = report.render_json();
    if let Some(path) = &cfg.report {
        fs::write(path, format!("{json}\n")).map_err(|error| {
            format!("не удалось записать --report `{}`: {error}", path.display())
        })?;
    }
    println!("{json}");
    Ok(report.exit_code)
}

// ===========================================================================
// Unit-тесты
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(verdict: Verdict, stdout: &[u8], stderr: &[u8]) -> RunOutcome {
        RunOutcome {
            verdict,
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    #[test]
    fn json_parser_handles_escapes_unicode_and_duplicates() {
        let value = JsonParser::parse_document(
            r#"{"a":"x\n\u041f\ud83d\ude00","b":[1,-2,true,false,null]}"#,
        )
        .expect("валидный JSON");
        let Json::Obj(fields) = value else {
            panic!("ожидался объект");
        };
        assert_eq!(fields[0].0, "a");
        assert_eq!(fields[0].1, Json::Str("x\nП😀".to_string()));
        assert_eq!(
            fields[1].1,
            Json::Arr(vec![
                Json::Int(1),
                Json::Int(-2),
                Json::Bool(true),
                Json::Bool(false),
                Json::Null
            ])
        );
        assert!(JsonParser::parse_document(r#"{"a":1,"a":2}"#).is_err());
        assert!(JsonParser::parse_document(r#""\ud83d""#).is_err());
        assert!(JsonParser::parse_document(r#""\udc00""#).is_err());
        assert!(JsonParser::parse_document("1.5").is_err());
        assert!(JsonParser::parse_document("01").is_err());
        assert!(JsonParser::parse_document("{}x").is_err());
        let deep = format!("{}0{}", "[".repeat(40), "]".repeat(40));
        let err = JsonParser::parse_document(&deep).expect_err("глубина > 32");
        assert!(err.contains("глубина"), "{err}");
    }

    #[test]
    fn hex_and_file_names_are_validated() {
        assert_eq!(hex_encode(&[0, 0xab, 0xff]), "00abff");
        assert_eq!(decode_hex("00abFF").unwrap(), vec![0, 0xab, 0xff]);
        assert!(decode_hex("0").is_err());
        assert!(decode_hex("zz").is_err());
        assert_eq!(hex_prefix(&[1; 100]).len(), 128);
        assert!(validate_file_name("data.txt").is_ok());
        assert!(validate_file_name("..").is_err());
        assert!(validate_file_name(".").is_err());
        assert!(validate_file_name("").is_err());
        assert!(validate_file_name("a/b").is_err());
        assert!(validate_file_name("a\\b").is_err());
        assert!(validate_file_name("a\0b").is_err());
    }

    #[test]
    fn compare_pair_outcomes_checks_verdict_stdout_and_stderr() {
        let a = outcome(Verdict::Exit(0), b"same", b"err");
        assert!(compare_pair_outcomes(&a, &a, StderrPolicy::Strict).is_ok());

        let diff_verdict = outcome(Verdict::Exit(1), b"same", b"err");
        let err = compare_pair_outcomes(&a, &diff_verdict, StderrPolicy::Strict)
            .expect_err("вердикт отличается");
        assert_eq!(err.kind, "verdict_mismatch");
        assert!(err.message.contains("exit 0"));
        assert!(err.message.contains("exit 1"));

        let diff_stdout = outcome(Verdict::Exit(0), b"other", b"err");
        let err = compare_pair_outcomes(&a, &diff_stdout, StderrPolicy::Strict)
            .expect_err("stdout отличается");
        assert_eq!(err.kind, "stdout_mismatch");
        assert!(err.message.contains("5"));

        let diff_stderr = outcome(Verdict::Exit(0), b"same", b"other");
        let err = compare_pair_outcomes(&a, &diff_stderr, StderrPolicy::Strict)
            .expect_err("stderr отличается при strict");
        assert_eq!(err.kind, "stderr_mismatch");
        assert!(
            compare_pair_outcomes(&a, &diff_stderr, StderrPolicy::Ignore).is_ok(),
            "при ignore stderr не сравнивается"
        );

        let timeout = outcome(Verdict::Timeout, b"", b"");
        let err = compare_pair_outcomes(&a, &timeout, StderrPolicy::Strict)
            .expect_err("timeout — другой вердикт");
        assert_eq!(err.kind, "verdict_mismatch");
        assert!(is_limit_verdict(Verdict::Timeout));
        assert!(is_limit_verdict(Verdict::MemoryLimit));
        assert!(is_limit_verdict(Verdict::OutputLimit));
        assert!(!is_limit_verdict(Verdict::Exit(0)));
        assert_eq!(
            baseline_limit_reason(Verdict::Timeout),
            "baseline_limit_timeout"
        );
        assert_eq!(
            baseline_limit_reason(Verdict::MemoryLimit),
            "baseline_limit_memory"
        );
        assert_eq!(
            baseline_limit_reason(Verdict::OutputLimit),
            "baseline_limit_output"
        );
    }

    #[test]
    fn generator_is_deterministic_and_first_case_is_empty() {
        let first = generate_cases(1, 10);
        let second = generate_cases(1, 10);
        assert_eq!(first, second);
        assert!(first[0].argv.is_empty());
        assert!(first[0].stdin.is_empty());
        assert!(first[0].files.is_empty());
        assert!(first[0].timeout_ms.is_none());
        for case in &first {
            assert!(case.argv.len() <= 4);
            assert!(!case.argv.iter().any(|arg| arg.contains('\0')));
        }
        assert_ne!(generate_cases(2, 10), first);
        assert!(generate_cases(1, 0).is_empty());
    }

    #[test]
    fn cases_json_validates_known_fields() {
        let root = JsonParser::parse_document(
            r#"[{"name":"a","argv":["x","y"],"stdin_hex":"6869","files":{"f.txt":"ok"},"timeout_ms":200,"extra":1}]"#,
        )
        .unwrap();
        let cases = cases_from_json(root).unwrap();
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].name.as_deref(), Some("a"));
        assert_eq!(cases[0].argv, vec!["x".to_string(), "y".to_string()]);
        assert_eq!(cases[0].stdin, b"hi");
        assert_eq!(cases[0].files, vec![("f.txt".to_string(), b"ok".to_vec())]);
        assert_eq!(cases[0].timeout_ms, Some(200));

        for bad in [
            r#"[{"stdin":"a","stdin_hex":"61"}]"#,
            r#"[{"argv":["a\u0000b"]}]"#,
            r#"[{"files":{"../x":"a"}}]"#,
            r#"[{"timeout_ms":0}]"#,
            r#"[{"timeout_ms":600001}]"#,
            r#"{"nope":[]}"#,
            r#"[{"files":{"x":"a"},"files_hex":{"x":"61"}}]"#,
        ] {
            let root = JsonParser::parse_document(bad).unwrap();
            assert!(cases_from_json(root).is_err(), "должно быть ошибкой: {bad}");
        }
    }

    #[test]
    fn cli_parsing_validates_ranges() {
        let base = [
            "--baseline".to_string(),
            "a.sl".to_string(),
            "--candidate".to_string(),
            "b.sl".to_string(),
        ];
        let cfg = parse_config(&base).expect("минимальный CLI");
        assert_eq!(cfg.inputs, 24);
        assert_eq!(cfg.timeout_ms, VERIFY_TIMEOUT_MS_DEFAULT);
        assert_eq!(cfg.memory_bytes, VERIFY_MEMORY_BYTES_DEFAULT);
        assert_eq!(cfg.max_output_bytes, VERIFY_MAX_OUTPUT_BYTES_DEFAULT);
        assert_eq!(cfg.max_steps, DEFAULT_SLDIFF_MAX_STEPS);
        assert_eq!(cfg.stderr_policy, StderrPolicy::Strict);
        assert!(!cfg.model);

        assert!(parse_config(&["--baseline".to_string(), "a.sl".to_string()]).is_err());
        let mut args = base.to_vec();
        args.extend(["--timeout-ms".to_string(), "0".to_string()]);
        assert!(parse_config(&args).is_err());
        let mut args = base.to_vec();
        args.extend(["--inputs".to_string(), "10001".to_string()]);
        assert!(parse_config(&args).is_err());
        let mut args = base.to_vec();
        args.extend(["--max-steps".to_string(), "0".to_string()]);
        assert!(parse_config(&args).is_err());
        let mut args = base.to_vec();
        args.extend(["--stderr-policy".to_string(), "weird".to_string()]);
        assert!(parse_config(&args).is_err());
        let mut args = base.to_vec();
        args.extend(["--nope".to_string()]);
        assert!(parse_config(&args).is_err());
        let mut args = base.to_vec();
        args.extend(["--stderr-policy".to_string(), "ignore".to_string()]);
        args.extend(["--model".to_string(), "--bounds-check".to_string()]);
        let cfg = parse_config(&args).unwrap();
        assert_eq!(cfg.stderr_policy, StderrPolicy::Ignore);
        assert!(cfg.model && cfg.bounds_check);
    }
}
