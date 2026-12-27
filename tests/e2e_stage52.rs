//! Этап 52: MCP-сервер (`mcp/sandy-mcp`, JSON-RPC 2.0 stdio).
//!
//! Проверяет протокол с mock-клиентом: `initialize`/`ping`/`tools/list`/
//! `tools/call`, 6 инструментов (`dump_spec`, `context`, `check`, `compile`,
//! `verify`, `explain`) и совпадение их JSON с CLI `sandyc`, сквозной сценарий
//! ARCH.md §18, malformed-запросы, безопасность путей, таймауты и ошибки
//! запуска `sandyc`, политику исполнения этапа 50, отсутствие человекочитаемого
//! текста в stdout, `--dump-spec`/`capabilities`, документацию и закрытие этапа.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const INIT: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"e2e\",\"version\":\"0\"}}}";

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

    fn get_opt(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields.get(key),
            _ => None,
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

fn mcp_script() -> PathBuf {
    repo().join("mcp/sandy-mcp")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s52_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, src).unwrap();
    path
}

fn copy_example(dir: &Path, name: &str, example: &str) -> PathBuf {
    let src = read(&format!("examples/{example}"));
    write(dir, name, &src)
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("sandyc не запустился")
}

/// Один ответ сервера: сырая строка stdout и разобранный JSON.
struct Resp {
    raw: String,
    json: Json,
}

impl Resp {
    fn id(&self) -> &Json {
        self.json.get("id")
    }

    fn error(&self) -> &Json {
        self.json.get("error")
    }

    fn error_code(&self) -> i64 {
        self.error().get("code").int()
    }

    fn result(&self) -> &Json {
        self.json.get("result")
    }

    /// Результат успешного `tools/call` (`isError: false`).
    fn tool_result(&self) -> &Json {
        let result = self.result();
        assert!(
            !result.get("isError").bool(),
            "неожиданный isError=true: {}",
            self.raw
        );
        result
    }

    /// Текст `content[0].text` успешного `tools/call` (он же JSON CLI).
    fn tool_text(&self) -> &str {
        let content = self.tool_result().get("content").array();
        assert_eq!(content.len(), 1, "{}", self.raw);
        assert_eq!(content[0].get("type").string(), "text");
        content[0].get("text").string()
    }

    fn tool_structured(&self) -> &Json {
        self.tool_result().get("structuredContent")
    }

    /// Код ошибки инструмента (`isError: true`, `structuredContent.error.code`).
    fn tool_error_code(&self) -> String {
        let result = self.result();
        assert!(
            result.get("isError").bool(),
            "ожидалась ошибка инструмента: {}",
            self.raw
        );
        let structured = result.get("structuredContent");
        let code = structured.get("error").get("code").string().to_string();
        assert!(!structured.get("error").get("message").string().is_empty());
        let content = result.get("content").array();
        assert_eq!(content.len(), 1);
        let text = content[0].get("text").string();
        assert_eq!(
            parse_json(text),
            structured.clone(),
            "text != structuredContent"
        );
        code
    }
}

fn mcp_args(root: &Path, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        mcp_script().to_str().unwrap().to_string(),
        "--sandyc".to_string(),
        BIN.to_string(),
        "--root".to_string(),
        root.to_str().unwrap().to_string(),
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    args
}

fn run_mcp_lines(
    root: &Path,
    extra: &[&str],
    lines: &[String],
) -> (Vec<Resp>, String, Option<i32>) {
    let bytes: Vec<Vec<u8>> = lines.iter().map(|line| line.as_bytes().to_vec()).collect();
    run_mcp_bytes(root, extra, &bytes)
}

fn run_mcp_bytes(
    root: &Path,
    extra: &[&str],
    lines: &[Vec<u8>],
) -> (Vec<Resp>, String, Option<i32>) {
    run_mcp_full(root, &mcp_args(root, extra), &[], &[], lines)
}

/// Запустить `python3 <argv...>` с piped stdio, отправить все строки, закрыть
/// stdin, собрать ответы (по строке stdout) и stderr. Сторож — 60 с.
fn run_mcp_full(
    cwd: &Path,
    argv: &[String],
    envs: &[(&str, &str)],
    removals: &[&str],
    lines: &[Vec<u8>],
) -> (Vec<Resp>, String, Option<i32>) {
    let mut cmd = Command::new("python3");
    cmd.args(argv);
    cmd.current_dir(cwd);
    for key in removals {
        cmd.env_remove(key);
    }
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("python3 mcp/sandy-mcp не запустился");
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            stdin.write_all(line).unwrap();
            if !line.ends_with(b"\n") {
                stdin.write_all(b"\n").unwrap();
            }
        }
    }
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::BufReader::new(stdout), &mut buf).unwrap();
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::BufReader::new(stderr), &mut buf).unwrap();
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("MCP-сервер не завершился за 60 с");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let out = out_handle.join().unwrap();
    let err = String::from_utf8(err_handle.join().unwrap()).unwrap();
    let out_text = String::from_utf8(out).expect("stdout сервера не UTF-8");
    let mut resps = Vec::new();
    for line in out_text.lines() {
        resps.push(Resp {
            raw: line.to_string(),
            json: parse_json(line),
        });
    }
    (resps, err, status.code())
}

fn call_line(id: u64, tool: &str, arguments: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"{tool}\",\"arguments\":{arguments}}}}}"
    )
}

/// Вызвать один инструмент (после initialize) и вернуть ответ `tools/call`.
fn call_tool(root: &Path, extra: &[&str], tool: &str, arguments: &str) -> Resp {
    let (mut resps, stderr, code) = run_mcp_lines(
        root,
        extra,
        &[INIT.to_string(), call_line(2, tool, arguments)],
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty(), "stderr сервера: {stderr}");
    assert_eq!(resps.len(), 2, "ответов: {}", resps.len());
    resps.remove(1)
}

/// Инструмент обязан вернуть тот же JSON, что эквивалентная команда CLI.
fn assert_tool_matches_cli(root: &Path, tool: &str, arguments: &str, cli_args: &[&str]) -> String {
    let resp = call_tool(root, &[], tool, arguments);
    let text = resp.tool_text().to_string();
    let structured = resp.tool_structured().clone();
    assert_eq!(
        parse_json(&text),
        structured,
        "text не равен structuredContent"
    );
    let cli = run_cli(root, cli_args);
    let cli_text = String::from_utf8(cli.stdout).unwrap();
    assert_eq!(
        text,
        cli_text.trim_end_matches('\n'),
        "MCP и CLI дали разный JSON для {tool} {arguments}"
    );
    assert_eq!(structured, parse_json(&cli_text));
    text
}

// ---------- 1. initialize, ping, tools/list ----------

#[test]
fn mcp_initialize_and_tools_list() {
    let dir = workdir("init");
    write(&dir, "prog.sl", "(fn _start () void (sys.exit 0))\n");
    let lines = vec![
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{},\"clientInfo\":{\"name\":\"test\",\"version\":\"0\"}}}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":\"ping-1\",\"method\":\"ping\"}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}".to_string(),
    ];
    let (resps, stderr, code) = run_mcp_lines(&dir, &[], &lines);
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(resps.len(), 3, "уведомление не должно порождать ответ");
    assert_eq!(resps[0].id().number(), 1);
    assert_eq!(resps[1].id().string(), "ping-1");

    let init = resps[0].result();
    assert_eq!(init.get("protocolVersion").string(), "2025-03-26");
    assert_eq!(
        init.keys(),
        vec![
            "capabilities",
            "instructions",
            "protocolVersion",
            "serverInfo"
        ]
    );
    let tools_cap = init.get("capabilities").get("tools");
    assert!(!tools_cap.get("listChanged").bool());
    let info = init.get("serverInfo");
    assert_eq!(info.get("name").string(), "sandy-mcp");
    assert_eq!(info.get("version").string(), env!("CARGO_PKG_VERSION"));
    let instructions = init.get("instructions").string();
    assert!(instructions.contains("dump_spec") && instructions.contains("--allow-exec"));
    assert!(resps[1].result().keys().is_empty(), "ping -> {{}}");

    let tools = resps[2].result().get("tools").array();
    let names: Vec<&str> = tools.iter().map(|tool| tool.get("name").string()).collect();
    assert_eq!(
        names,
        [
            "dump_spec",
            "context",
            "check",
            "compile",
            "verify",
            "explain"
        ]
    );
    for tool in tools {
        assert!(!tool.get("description").string().is_empty());
        let schema = tool.get("inputSchema");
        assert_eq!(schema.get("type").string(), "object");
        assert!(!schema.get("additionalProperties").bool());
        assert!(
            schema.get("properties").keys().is_empty()
                == (tool.get("name").string() == "dump_spec")
        );
    }
    let ctx = &tools[1].get("inputSchema");
    let budget = ctx.get("properties").get("token_budget");
    assert_eq!(budget.get("type").string(), "integer");
    assert_eq!(budget.get("minimum").number(), 256);
    assert_eq!(budget.get("maximum").number(), 200_000);
    assert_eq!(budget.get("default").number(), 4000);
    assert!(ctx.get_opt("required").is_none());
    for index in [2usize, 3, 4] {
        let schema = tools[index].get("inputSchema");
        assert_eq!(
            schema.get("required").array(),
            &[Json::String("path".into())]
        );
    }
    let explain = &tools[5].get("inputSchema");
    let props = explain.get("properties");
    assert_eq!(
        props.keys(),
        vec!["inline", "path", "vec_reduce", "vectorize"]
    );
    assert!(props.get("inline").get("default").bool());
    assert!(props.get("vectorize").get("default").bool());
    assert!(!props.get("vec_reduce").get("default").bool());

    // Неизвестная версия протокола -> последняя поддерживаемая; без params -> тоже.
    let (resps, _, _) = run_mcp_lines(
        &dir,
        &[],
        &[
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"1999-01-01\"}}".to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\"}".to_string(),
        ],
    );
    assert_eq!(
        resps[0].result().get("protocolVersion").string(),
        "2025-06-18"
    );
    assert_eq!(
        resps[1].result().get("protocolVersion").string(),
        "2025-06-18"
    );

    // Неверный тип protocolVersion -> -32602.
    let (resps, _, _) = run_mcp_lines(
        &dir,
        &[],
        &[
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":5}}".to_string(),
        ],
    );
    assert_eq!(resps[0].error_code(), -32602);
    assert_eq!(
        resps[0].error().get("data").get("reason").string(),
        "invalid_type"
    );
    assert_eq!(
        resps[0].error().get("data").get("argument").string(),
        "protocolVersion"
    );
}

// ---------- 2. все инструменты совпадают с CLI ----------

#[test]
fn mcp_tools_match_cli() {
    let dir = workdir("parity");
    copy_example(&dir, "exit42.sl", "exit42.sl");
    write(&dir, "bad.sl", "(fn _start () void (sys.exit \"x\"))\n");

    // dump_spec
    let spec_text = assert_tool_matches_cli(&dir, "dump_spec", "{}", &["--dump-spec"]);
    let spec = parse_json(&spec_text);
    assert_eq!(spec.get("spec_version").number(), 5);
    assert!(spec.get("capabilities").get("mcp").bool());

    // context: глобальный по умолчанию, явный бюджет, локальный по файлу.
    assert_tool_matches_cli(
        &dir,
        "context",
        "{}",
        &["--llm", "--context", "--token-budget", "4000"],
    );
    assert_tool_matches_cli(
        &dir,
        "context",
        "{\"token_budget\":500}",
        &["--llm", "--context", "--token-budget", "500"],
    );
    let ctx_text = assert_tool_matches_cli(
        &dir,
        "context",
        "{\"path\":\"exit42.sl\",\"token_budget\":800}",
        &["--llm", "--context", "exit42.sl", "--token-budget", "800"],
    );
    let ctx = parse_json(&ctx_text);
    assert_eq!(ctx.get("kind").string(), "context");
    assert_eq!(ctx.get("scope").string(), "file");
    assert_eq!(ctx.get("token_budget").number(), 800);

    // check: успех и ошибка с suggestions.
    let ok_text = assert_tool_matches_cli(
        &dir,
        "check",
        "{\"path\":\"exit42.sl\"}",
        &["--llm", "--check", "exit42.sl"],
    );
    assert_eq!(parse_json(&ok_text).get("status").string(), "ok");
    let bad_text = assert_tool_matches_cli(
        &dir,
        "check",
        "{\"path\":\"bad.sl\"}",
        &["--llm", "--check", "bad.sl"],
    );
    let bad = parse_json(&bad_text);
    assert_eq!(bad.get("status").string(), "error");
    let diag = &bad.get("diagnostics").array()[0];
    assert_eq!(diag.get("code").string(), "E_SEMA_TYPE_MISMATCH");
    assert!(!diag.get("suggestions").array().is_empty());

    // verify без --allow-exec: политика запретительная (как CLI).
    let verify_denied = assert_tool_matches_cli(
        &dir,
        "verify",
        "{\"path\":\"exit42.sl\"}",
        &["--llm", "--verify", "exit42.sl"],
    );
    let denied = parse_json(&verify_denied);
    assert_eq!(denied.get("status").string(), "denied");
    assert!(!denied.get("policy").get("execute").bool());

    // verify с --allow-exec сервера.
    let (resps, stderr, code) = run_mcp_lines(
        &dir,
        &["--allow-exec"],
        &[
            INIT.to_string(),
            call_line(2, "verify", "{\"path\":\"exit42.sl\"}"),
        ],
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    let text = resps[1].tool_text();
    let cli = run_cli(&dir, &["--llm", "--verify", "exit42.sl", "--allow-exec"]);
    assert_eq!(
        text,
        String::from_utf8(cli.stdout)
            .unwrap()
            .trim_end_matches('\n')
    );
    let verified = parse_json(text);
    assert_eq!(verified.get("kind").string(), "verification");
    assert_eq!(verified.get("status").string(), "verified");
    assert!(verified.get("policy").get("execute").bool());
    assert!(!verified.get("comparison").get("full_equivalence").bool());

    // compile: артефакт создаётся, исполняется и возвращает 42.
    let compile_parity = workdir("parity-compile");
    copy_example(&compile_parity, "exit42.sl", "exit42.sl");
    let out_text = assert_tool_matches_cli(
        &compile_parity,
        "compile",
        "{\"path\":\"exit42.sl\",\"output\":\"prog_out\"}",
        &["--llm", "exit42.sl", "-o", "prog_out"],
    );
    let report = parse_json(&out_text);
    assert_eq!(report.get("schema_version").number(), 3);
    assert_eq!(report.get("status").string(), "ok");
    assert_eq!(report.get("artifact").string(), "prog_out");
    let elf = compile_parity.join("prog_out");
    assert!(elf.is_file(), "ELF не создан");
    assert!(compile_parity.join("exit42.asm").is_file());
    assert!(compile_parity.join("exit42.o").is_file());
    let status = Command::new(&elf).status().unwrap();
    assert_eq!(status.code(), Some(42));

    // compile без output: артефакт рядом с исходником (имя без .sl).
    let default_dir = workdir("parity-compile-default");
    copy_example(&default_dir, "exit42.sl", "exit42.sl");
    let out_text = assert_tool_matches_cli(
        &default_dir,
        "compile",
        "{\"path\":\"exit42.sl\"}",
        &["--llm", "exit42.sl"],
    );
    assert_eq!(parse_json(&out_text).get("artifact").string(), "exit42");
    assert!(default_dir.join("exit42").is_file());

    // explain: каталог, файл, опции.
    let catalog_text = assert_tool_matches_cli(&dir, "explain", "{}", &["--llm", "--explain"]);
    let catalog = parse_json(&catalog_text);
    assert_eq!(catalog.get("kind").string(), "explain");
    assert_eq!(catalog.get("scope").string(), "catalog");
    assert_eq!(catalog.get("optimizations").array().len(), 12);
    let explain_text = assert_tool_matches_cli(
        &dir,
        "explain",
        "{\"path\":\"exit42.sl\"}",
        &["exit42.sl", "--llm", "--explain"],
    );
    let explain = parse_json(&explain_text);
    assert_eq!(explain.get("scope").string(), "file");
    assert_eq!(explain.get("passes").array().len(), 11);
    assert_tool_matches_cli(
        &dir,
        "explain",
        "{\"path\":\"exit42.sl\",\"inline\":false,\"vectorize\":false,\"vec_reduce\":true}",
        &[
            "exit42.sl",
            "--llm",
            "--explain",
            "--no-inline",
            "--no-vec",
            "--vec-reduce",
        ],
    );

    // Детерминизм: два одинаковых вызова дают побайтово одинаковый ответ.
    let first = call_tool(&dir, &[], "explain", "{\"path\":\"exit42.sl\"}");
    let second = call_tool(&dir, &[], "explain", "{\"path\":\"exit42.sl\"}");
    assert_eq!(first.raw, second.raw);
}

// ---------- 3. сквозной сценарий ARCH.md §18 через MCP ----------

#[test]
fn mcp_end_to_end_scenario() {
    let dir = workdir("scenario");
    write(&dir, "prog.sl", "(fn _start () void (sys.exit \"x\"))\n");

    let lines = vec![
        INIT.to_string(),
        call_line(2, "dump_spec", "{}"),
        call_line(3, "context", "{\"path\":\"prog.sl\",\"token_budget\":600}"),
        call_line(4, "check", "{\"path\":\"prog.sl\"}"),
        call_line(5, "explain", "{\"path\":\"prog.sl\"}"),
    ];
    let (resps, stderr, code) = run_mcp_lines(&dir, &["--allow-exec"], &lines);
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert_eq!(resps.len(), 5);

    // 1) Обнаружение возможностей.
    let caps = resps[1].tool_structured().get("capabilities");
    assert!(caps.get("compile").bool() && caps.get("check").bool() && caps.get("mcp").bool());
    assert!(caps.get("verify").bool() && caps.get("explain").bool());

    // 2) Контекст по файлу.
    let ctx = resps[2].tool_structured();
    assert_eq!(ctx.get("kind").string(), "context");
    assert_eq!(ctx.get("scope").string(), "file");

    // 4) check -> структурированная диагностика с рекомендациями.
    let report = resps[3].tool_structured();
    assert_eq!(report.get("status").string(), "error");
    let diag = &report.get("diagnostics").array()[0];
    assert_eq!(diag.get("code").string(), "E_SEMA_TYPE_MISMATCH");
    assert_eq!(diag.get("details").get("expected").string(), "i64");
    assert_eq!(diag.get("details").get("actual").string(), "ptr");
    let suggestion = &diag.get("suggestions").array()[0];
    assert_eq!(suggestion.get("kind").string(), "fix_type_mismatch");
    assert!(!suggestion.get("safe").bool());

    // 5) explain на ошибочном исходнике: status error, но валидная схема 1.
    let explain_err = resps[4].tool_structured();
    assert_eq!(explain_err.get("kind").string(), "explain");
    assert_eq!(explain_err.get("status").string(), "error");
    assert!(explain_err.get("candidates").array().is_empty());

    // 6) Исправление исходника и продолжение сценария.
    write(&dir, "prog.sl", "(fn _start () void (sys.exit 42))\n");
    let lines = vec![
        INIT.to_string(),
        call_line(2, "check", "{\"path\":\"prog.sl\"}"),
        call_line(3, "compile", "{\"path\":\"prog.sl\",\"output\":\"prog\"}"),
        call_line(4, "verify", "{\"path\":\"prog.sl\"}"),
        call_line(5, "explain", "{\"path\":\"prog.sl\"}"),
    ];
    let (resps, stderr, code) = run_mcp_lines(&dir, &["--allow-exec"], &lines);
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert_eq!(resps.len(), 5);

    assert_eq!(resps[1].tool_structured().get("status").string(), "ok");
    assert!(
        resps[1]
            .tool_structured()
            .get("diagnostics")
            .array()
            .is_empty()
    );

    let compile_report = resps[2].tool_structured();
    assert_eq!(compile_report.get("status").string(), "ok");
    assert_eq!(compile_report.get("artifact").string(), "prog");
    let status = Command::new(dir.join("prog")).status().unwrap();
    assert_eq!(status.code(), Some(42), "ELF должен вернуть 42");

    let verified = resps[3].tool_structured();
    assert_eq!(verified.get("kind").string(), "verification");
    assert_eq!(verified.get("status").string(), "verified");
    assert!(verified.get("policy").get("execute").bool());
    assert_eq!(verified.get("native").get("exit_code").number(), 42);

    let explain = resps[4].tool_structured();
    assert_eq!(explain.get("status").string(), "ok");
    assert_eq!(explain.get("scope").string(), "file");
    assert_eq!(explain.get("passes").array().len(), 11);

    // Сравнение с CLI: те же шаги дают те же JSON.
    let cli_check = run_cli(&dir, &["--llm", "--check", "prog.sl"]);
    assert_eq!(
        resps[1].tool_text(),
        String::from_utf8(cli_check.stdout)
            .unwrap()
            .trim_end_matches('\n')
    );
    let cli_verify = run_cli(&dir, &["--llm", "--verify", "prog.sl", "--allow-exec"]);
    assert_eq!(
        resps[3].tool_text(),
        String::from_utf8(cli_verify.stdout)
            .unwrap()
            .trim_end_matches('\n')
    );
    let cli_explain = run_cli(&dir, &["prog.sl", "--llm", "--explain"]);
    assert_eq!(
        resps[4].tool_text(),
        String::from_utf8(cli_explain.stdout)
            .unwrap()
            .trim_end_matches('\n')
    );
}

// ---------- 4. malformed-запросы и ошибки протокола ----------

#[test]
fn mcp_malformed_and_protocol_errors() {
    let dir = workdir("malformed");
    copy_example(&dir, "exit42.sl", "exit42.sl");

    // До initialize допустимы только initialize и ping.
    let (resps, stderr, code) = run_mcp_lines(
        &dir,
        &[],
        &[
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}".to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"dump_spec\",\"arguments\":{}}}".to_string(),
            INIT.to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}".to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/list\"}".to_string(),
        ],
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert_eq!(resps.len(), 5);
    assert_eq!(resps[0].error_code(), -32002);
    assert_eq!(resps[1].error_code(), -32002);
    assert_eq!(resps[3].result().keys().len(), 0);
    assert_eq!(resps[4].result().get("tools").array().len(), 6);

    let mut oversized = String::from("{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\",\"x\":\"");
    oversized.push_str(&"a".repeat(1_048_576));
    oversized.push_str("\"}");
    let lines: Vec<String> = vec![
        INIT.to_string(),
        "not json".to_string(),
        "[{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}]".to_string(),
        "{\"jsonrpc\":\"1.0\",\"id\":3,\"method\":\"ping\"}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":4}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"nope\"}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"ping\"}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{}}".to_string(),
        "   ".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"nope\",\"arguments\":{}}}".to_string(),
        call_line(8, "check", "{}"),
        call_line(9, "check", "{\"path\":\"exit42.sl\",\"extra\":true}"),
        call_line(10, "check", "{\"path\":5}"),
        call_line(11, "context", "{\"token_budget\":0}"),
        call_line(12, "context", "{\"token_budget\":200001}"),
        call_line(13, "context", "{\"token_budget\":\"5\"}"),
        call_line(14, "context", "{\"token_budget\":1.5}"),
        call_line(15, "explain", "{\"vec_reduce\":true}"),
        "{\"jsonrpc\":\"2.0\",\"id\":16,\"method\":\"tools/call\",\"params\":{\"name\":\"check\",\"arguments\":[]}}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":17,\"method\":\"tools/call\",\"params\":{\"arguments\":{}}}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":18,\"method\":\"tools/call\",\"params\":{\"name\":\"check\",\"arguments\":{},\"extra\":1}}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":19,\"method\":\"tools/call\",\"params\":{\"name\":\"check\",\"arguments\":{}}}".to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":20,\"method\":\"ping\"}".to_string(),
        oversized,
        "{\"jsonrpc\":\"2.0\",\"id\":21,\"method\":\"ping\"}".to_string(),
    ];
    let resps_res = run_mcp_lines(&dir, &[], &lines);

    // Невалидный UTF-8 отдельным прогоном (пишется байтами).
    let mut raw: Vec<Vec<u8>> = lines
        .iter()
        .map(|line| {
            let mut bytes = line.as_bytes().to_vec();
            bytes.push(b'\n');
            bytes
        })
        .collect();
    raw.insert(2, b"\xff\xfe\n".to_vec());
    let (mut resps_utf8, stderr_utf8, code_utf8) = run_mcp_bytes(&dir, &[], &raw);
    assert_eq!(code_utf8, Some(0));
    assert!(stderr_utf8.is_empty());
    // Вставляем отсутствующий ответ в основной прогон для единой проверки? Нет:
    // проверяем отдельно, что на невалидный UTF-8 пришёл ровно один лишний ответ.
    assert_eq!(resps_utf8.len(), resps_res.0.len() + 1);
    let utf8_resp = resps_utf8.remove(2);
    assert_eq!(utf8_resp.error_code(), -32700);

    let (resps, stderr, code) = resps_res;
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty(), "stderr: {stderr}");
    // Ответы: init(1) + 22 ответа (невалидный JSON, batch, ошибки протокола
    // и инструментов, oversize, ping); уведомления и пустая строка пропущены.
    assert_eq!(resps.len(), 1 + 22, "ответов: {}", resps.len());

    let mut index = 1usize;
    let next = |i: &mut usize| {
        let value = &resps[*i];
        *i += 1;
        value
    };
    assert_eq!(resps[0].id().number(), 1);
    let not_json = next(&mut index);
    assert!(not_json.id().is_null());
    assert_eq!(not_json.error_code(), -32700);
    let batch = next(&mut index);
    assert!(batch.id().is_null());
    assert_eq!(batch.error_code(), -32600);
    let old_version = next(&mut index);
    assert_eq!(old_version.id().number(), 3);
    assert_eq!(old_version.error_code(), -32600);
    let no_method = next(&mut index);
    assert_eq!(no_method.id().number(), 4);
    assert_eq!(no_method.error_code(), -32600);
    let unknown_method = next(&mut index);
    assert_eq!(unknown_method.id().number(), 5);
    assert_eq!(unknown_method.error_code(), -32601);
    let ping6 = next(&mut index);
    assert_eq!(ping6.id().number(), 6);
    assert_eq!(ping6.result().keys().len(), 0);

    let unknown = next(&mut index); // id 7: неизвестный инструмент
    assert_eq!(unknown.error_code(), -32602);
    assert_eq!(
        unknown.error().get("data").get("reason").string(),
        "unknown_tool"
    );
    assert_eq!(unknown.error().get("data").get("tool").string(), "nope");

    let missing = next(&mut index); // id 8: нет path
    assert_eq!(missing.error_code(), -32602);
    assert_eq!(
        missing.error().get("data").get("reason").string(),
        "missing_argument"
    );
    assert_eq!(missing.error().get("data").get("argument").string(), "path");
    assert_eq!(missing.error().get("data").get("tool").string(), "check");

    let extra = next(&mut index); // id 9
    assert_eq!(extra.error_code(), -32602);
    assert_eq!(
        extra.error().get("data").get("reason").string(),
        "unexpected_argument"
    );
    assert_eq!(extra.error().get("data").get("argument").string(), "extra");

    let wrong_type = next(&mut index); // id 10
    assert_eq!(wrong_type.error_code(), -32602);
    assert_eq!(
        wrong_type.error().get("data").get("reason").string(),
        "invalid_type"
    );
    assert_eq!(
        wrong_type.error().get("data").get("argument").string(),
        "path"
    );

    for expected in [11u64, 12] {
        let resp = next(&mut index);
        assert_eq!(resp.id().number(), expected);
        assert_eq!(resp.error_code(), -32602);
        assert_eq!(
            resp.error().get("data").get("reason").string(),
            "out_of_range"
        );
        assert_eq!(
            resp.error().get("data").get("argument").string(),
            "token_budget"
        );
    }
    for expected in [13u64, 14] {
        let resp = next(&mut index);
        assert_eq!(resp.id().number(), expected);
        assert_eq!(resp.error_code(), -32602);
        assert_eq!(
            resp.error().get("data").get("reason").string(),
            "invalid_type"
        );
        assert_eq!(
            resp.error().get("data").get("argument").string(),
            "token_budget"
        );
    }

    let options_without_path = next(&mut index); // id 15
    assert_eq!(options_without_path.error_code(), -32602);
    assert_eq!(
        options_without_path
            .error()
            .get("data")
            .get("reason")
            .string(),
        "options_require_path"
    );
    assert_eq!(
        options_without_path
            .error()
            .get("data")
            .get("argument")
            .string(),
        "path"
    );

    let bad_args = next(&mut index); // id 16: arguments = []
    assert_eq!(bad_args.error_code(), -32602);
    assert_eq!(
        bad_args.error().get("data").get("reason").string(),
        "invalid_type"
    );
    assert_eq!(
        bad_args.error().get("data").get("argument").string(),
        "arguments"
    );

    let missing_name = next(&mut index); // id 17: нет name
    assert_eq!(missing_name.error_code(), -32602);
    assert_eq!(
        missing_name.error().get("data").get("reason").string(),
        "missing_argument"
    );
    assert_eq!(
        missing_name.error().get("data").get("argument").string(),
        "name"
    );

    let extra_params = next(&mut index); // id 18: лишний ключ в params
    assert_eq!(extra_params.error_code(), -32602);
    assert_eq!(
        extra_params.error().get("data").get("reason").string(),
        "unexpected_argument"
    );
    assert_eq!(
        extra_params.error().get("data").get("argument").string(),
        "extra"
    );

    let missing_path = next(&mut index); // id 19: check без path
    assert_eq!(missing_path.error_code(), -32602);
    assert_eq!(
        missing_path.error().get("data").get("reason").string(),
        "missing_argument"
    );

    let alive = next(&mut index); // id 20: ping
    assert_eq!(alive.id().number(), 20);
    assert_eq!(alive.result().keys().len(), 0);

    let too_big = next(&mut index); // oversized
    assert!(too_big.id().is_null());
    assert_eq!(too_big.error_code(), -32700);
    assert_eq!(too_big.error().get("message").string(), "message too large");

    let alive2 = next(&mut index); // id 21
    assert_eq!(alive2.id().number(), 21);
    assert_eq!(alive2.result().keys().len(), 0);
    assert_eq!(index, resps.len());

    // Строковый id сохраняется как строка; null-id запрос получает ответ с null.
    let (resps, _, _) = run_mcp_lines(
        &dir,
        &[],
        &[
            INIT.to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":\"req-7\",\"method\":\"ping\"}".to_string(),
            "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}".to_string(),
        ],
    );
    assert_eq!(resps[1].id().string(), "req-7");
    assert!(resps[2].id().is_null());
    assert_eq!(resps[2].result().keys().len(), 0);
}

// ---------- 5. безопасность путей ----------

#[test]
fn mcp_path_security() {
    let base = workdir("paths");
    let root = base.join("root");
    let outside = base.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    write(&root, "prog.sl", "(fn _start () void (sys.exit 0))\n");
    write(&root, "notes.txt", "not sandyland\n");
    write(&outside, "secret.sl", "(fn _start () void (sys.exit 7))\n");
    std::os::unix::fs::symlink(outside.join("secret.sl"), root.join("link.sl")).unwrap();

    let (resps, stderr, code) = run_mcp_lines(
        &root,
        &[],
        &[
            INIT.to_string(),
            call_line(2, "check", "{\"path\":\"prog.sl\"}"),
            call_line(3, "check", "{\"path\":\"../outside/secret.sl\"}"),
            call_line(4, "check", "{\"path\":\"/etc/passwd\"}"),
            call_line(5, "check", "{\"path\":\"link.sl\"}"),
            call_line(6, "check", "{\"path\":\"notes.txt\"}"),
            call_line(7, "check", "{\"path\":\"\"}"),
            call_line(8, "check", "{\"path\":\"a\\u0000b.sl\"}"),
            call_line(9, "verify", "{\"path\":\"../outside/secret.sl\"}"),
            call_line(10, "explain", "{\"path\":\"/etc/passwd\"}"),
            call_line(11, "context", "{\"path\":\"../outside/secret.sl\"}"),
            call_line(
                12,
                "compile",
                "{\"path\":\"prog.sl\",\"output\":\"../escape_out\"}",
            ),
            call_line(
                13,
                "compile",
                "{\"path\":\"prog.sl\",\"output\":\"/tmp/escape_out\"}",
            ),
            call_line(
                14,
                "compile",
                "{\"path\":\"prog.sl\",\"output\":\"prog.sl\"}",
            ),
            call_line(
                15,
                "compile",
                "{\"path\":\"prog.sl\",\"output\":\"prog.asm\"}",
            ),
            call_line(
                16,
                "compile",
                "{\"path\":\"prog.sl\",\"output\":\"prog.o\"}",
            ),
            call_line(17, "compile", "{\"path\":\"prog.sl\",\"output\":\".\"}"),
            call_line(18, "compile", "{\"path\":\"prog.sl\",\"output\":\"\"}"),
            call_line(
                19,
                "compile",
                "{\"path\":\"prog.sl\",\"output\":\"sub/prog\"}",
            ),
            "{\"jsonrpc\":\"2.0\",\"id\":20,\"method\":\"ping\"}".to_string(),
        ],
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(resps.len(), 20);
    // Валидный check и ping.
    assert_eq!(resps[1].tool_structured().get("status").string(), "ok");
    assert_eq!(resps[19].result().keys().len(), 0);

    for (index, expected) in [
        (2usize, "path_outside_root"),
        (3, "path_outside_root"),
        (4, "path_outside_root"),
        (5, "invalid_path"),
        (6, "invalid_path"),
        (7, "invalid_path"),
        (8, "path_outside_root"),
        (9, "path_outside_root"),
        (10, "path_outside_root"),
        (11, "path_outside_root"),
        (12, "path_outside_root"),
        (13, "invalid_path"),
        (14, "invalid_path"),
        (15, "invalid_path"),
        (16, "invalid_path"),
        (17, "invalid_path"),
    ] {
        let resp = &resps[index];
        assert_eq!(
            resp.tool_error_code(),
            expected,
            "ответ {index}: {}",
            resp.raw
        );
    }
    // output в несуществующий каталог внутри корня: инструмент вернул отчёт
    // CLI (E_TOOL_FAILED), а не ошибку MCP-уровня.
    let ld_fail = resps[18].tool_structured();
    assert_eq!(ld_fail.get("status").string(), "error");
    assert_eq!(
        ld_fail.get("diagnostics").array()[0].get("code").string(),
        "E_TOOL_FAILED"
    );
    // Выход за корень не создаёт файлов.
    let mut names: Vec<String> = std::fs::read_dir(&outside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["secret.sl"]);
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.sl")).unwrap(),
        "(fn _start () void (sys.exit 7))\n"
    );
    // В корне после невалидных compile не появилось escape_out/escape_out.asm.
    assert!(
        !root.join("escape_out").exists(),
        "путь вне корня не создан"
    );
    assert!(!base.join("escape_out").exists());
    assert!(!base.join("escape_out.asm").exists());
    assert!(!root.join("sub").exists(), "каталог из output не создан");
    assert!(
        !root.join("link.asm").exists(),
        "симлинк наружу не должен привести к сборке"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("prog.sl")).unwrap(),
        "(fn _start () void (sys.exit 0))\n"
    );
}

// ---------- 6. таймауты и ошибки запуска sandyc ----------

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

#[test]
fn mcp_timeouts_and_child_failures() {
    let dir = workdir("timeouts");
    write(&dir, "prog.sl", "(fn _start () void (sys.exit 0))\n");
    let sleep = write_script(&dir, "sleep.sh", "#!/bin/sh\nsleep 5\nprintf '{}\\n'\n");
    let garbage = write_script(&dir, "garbage.sh", "#!/bin/sh\nprintf 'not json\\n'\n");
    let empty = write_script(&dir, "empty.sh", "#!/bin/sh\nexit 0\n");
    let big = write_script(
        &dir,
        "big.py",
        "#!/usr/bin/env python3\nimport sys\nsys.stdout.write('{\"x\":\"' + 'a' * 9000000 + '\"}')\n",
    );
    let okfail = write_script(
        &dir,
        "okfail.sh",
        "#!/bin/sh\nprintf '{\"schema_version\":3,\"status\":\"ok\",\"custom\":true}\\n'\nprintf 'warning' >&2\nexit 1\n",
    );
    let plain = dir.join("plain.sh");
    std::fs::write(&plain, "#!/bin/sh\nexit 0\n").unwrap();

    // Таймаут: 150 мс при спящем sandyc, ответ быстрее 5 с.
    let started = Instant::now();
    let timeout_argv: Vec<String> = vec![
        mcp_script().to_str().unwrap().to_string(),
        "--sandyc".to_string(),
        sleep.to_str().unwrap().to_string(),
        "--root".to_string(),
        dir.to_str().unwrap().to_string(),
        "--timeout-ms".to_string(),
        "150".to_string(),
    ];
    let (resps, stderr, code) = run_mcp_full(
        &dir,
        &timeout_argv,
        &[],
        &[],
        &[
            INIT.as_bytes().to_vec(),
            call_line(2, "check", "{\"path\":\"prog.sl\"}").into_bytes(),
        ],
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "таймаут не сработал"
    );
    assert_eq!(resps[1].tool_error_code(), "timeout");

    let missing_binary = dir.join("does-not-exist");
    let cases: Vec<(&Path, &str)> = vec![
        (&garbage, "invalid_output"),
        (&empty, "invalid_output"),
        (&big, "output_too_large"),
        (&plain, "spawn_failed"),
        (&missing_binary, "sandyc_not_found"),
        (&okfail, ""),
    ];
    for (binary, expected) in cases {
        let (resps, stderr, code) = run_mcp_full(
            &dir,
            &[
                mcp_script().to_str().unwrap().to_string(),
                "--sandyc".to_string(),
                binary.to_str().unwrap().to_string(),
                "--root".to_string(),
                dir.to_str().unwrap().to_string(),
            ],
            &[],
            &[],
            &[
                INIT.as_bytes().to_vec(),
                call_line(2, "check", "{\"path\":\"prog.sl\"}").into_bytes(),
            ],
        );
        assert_eq!(code, Some(0));
        assert!(stderr.is_empty(), "stderr: {stderr}");
        if expected.is_empty() {
            // Код возврата sandyc не ошибка инструмента: валидный JSON — успех.
            let result = resps[1].tool_result();
            assert!(!result.get("isError").bool());
            assert!(result.get("structuredContent").get("custom").bool());
            assert_eq!(
                result.get("content").array()[0].get("text").string(),
                "{\"schema_version\":3,\"status\":\"ok\",\"custom\":true}"
            );
        } else {
            assert_eq!(
                resps[1].tool_error_code(),
                expected,
                "бинарник {}: {}",
                binary.display(),
                resps[1].raw
            );
        }
    }
}

// ---------- 7. политика исполнения: по умолчанию запрет ----------

#[test]
fn mcp_exec_policy_default_deny() {
    let dir = workdir("policy");
    copy_example(&dir, "exit42.sl", "exit42.sl");

    // По умолчанию: verify не компилирует и не запускает натив.
    let denied = call_tool(&dir, &[], "verify", "{\"path\":\"exit42.sl\"}");
    let denied_json = denied.tool_structured();
    assert_eq!(denied_json.get("status").string(), "denied");
    let policy = denied_json.get("policy");
    assert_eq!(policy.keys(), vec!["default", "execute", "flag"]);
    assert!(!policy.get("execute").bool());
    assert_eq!(policy.get("flag").string(), "--allow-exec");
    assert_eq!(policy.get("default").string(), "deny");
    assert_eq!(denied_json.get("reason").string(), "execution_denied");

    // Явный --allow-exec у сервера включает политику этапа 50.
    let allowed = call_tool(
        &dir,
        &["--allow-exec"],
        "verify",
        "{\"path\":\"exit42.sl\"}",
    );
    let allowed_json = allowed.tool_structured();
    assert_eq!(allowed_json.get("status").string(), "verified");
    assert!(allowed_json.get("policy").get("execute").bool());

    // Агент не может передать allow_exec аргументом инструмента.
    let (resps, _, code) = run_mcp_lines(
        &dir,
        &[],
        &[
            INIT.to_string(),
            call_line(2, "verify", "{\"path\":\"exit42.sl\",\"allow_exec\":true}"),
        ],
    );
    assert_eq!(code, Some(0));
    assert_eq!(resps[1].error_code(), -32602);
    assert_eq!(
        resps[1].error().get("data").get("reason").string(),
        "unexpected_argument"
    );
    assert_eq!(
        resps[1].error().get("data").get("argument").string(),
        "allow_exec"
    );
}

// ---------- 8. чистота stdout и отсутствие человекочитаемого текста ----------

#[test]
fn mcp_no_human_text_and_stdout_purity() {
    let dir = workdir("purity");
    copy_example(&dir, "exit42.sl", "exit42.sl");
    write(&dir, "bad.sl", "(fn _start () void (sys.exit \"x\"))\n");
    let lines = vec![
        INIT.to_string(),
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}".to_string(),
        call_line(3, "dump_spec", "{}"),
        call_line(4, "context", "{}"),
        call_line(5, "check", "{\"path\":\"exit42.sl\"}"),
        call_line(6, "check", "{\"path\":\"bad.sl\"}"),
        call_line(7, "verify", "{\"path\":\"exit42.sl\"}"),
        call_line(8, "explain", "{}"),
        call_line(9, "explain", "{\"path\":\"exit42.sl\"}"),
        call_line(10, "check", "{\"path\":\"../escape.sl\"}"),
        call_line(11, "check", "{\"path\":\"nope.sl\",\"x\":1}"),
        call_line(12, "nope", "{}"),
        "not json".to_string(),
    ];
    let (resps, stderr, code) = run_mcp_lines(&dir, &[], &lines);
    assert_eq!(code, Some(0));
    assert!(
        stderr.is_empty(),
        "stderr сервера обязан быть пуст: {stderr}"
    );
    assert_eq!(resps.len(), lines.len());
    for (index, resp) in resps.iter().enumerate() {
        assert!(resp.raw.starts_with('{'), "строка {index}: {}", resp.raw);
        assert!(!resp.raw.contains('\n'), "в строке {index} перевод строки");
        assert!(
            !resp.raw.contains("Traceback"),
            "traceback в ответе {index}"
        );
        let parsed = parse_json(&resp.raw);
        assert_eq!(parsed.get("jsonrpc").string(), "2.0");
        // Только ключи конверта JSON-RPC.
        for key in parsed.keys() {
            assert!(
                matches!(key, "jsonrpc" | "id" | "result" | "error"),
                "лишний ключ {key} в ответе {index}"
            );
        }
    }
    // Ошибки инструментов: text — валидный JSON с error.code/message.
    let _ = resps[9].tool_error_code();
    // Лишний аргумент check -> ошибка протокола -32602 (не результат инструмента).
    assert_eq!(resps[10].error_code(), -32602);
    assert_eq!(
        resps[10].error().get("data").get("reason").string(),
        "unexpected_argument"
    );
    // Ответы на check bad: в JSON нет свободного человекочитаемого префикса.
    let bad_report = resps[5].tool_structured();
    assert_eq!(bad_report.get("schema_version").number(), 3);
    assert!(bad_report.get("status").string() == "error");
    // Ошибки протокола не содержат data вне структуры {reason,tool,argument}.
    let unknown = &resps[11].json.get("error");
    assert_eq!(unknown.get("code").int(), -32602);
    for key in unknown.get("data").keys() {
        assert!(matches!(key, "reason" | "tool" | "argument"));
    }
    assert_eq!(resps[12].error_code(), -32700);
}

// ---------- 9. CLI сервера: справка, версия, опции, env ----------

fn run_server_cli(args: &[&str], cwd: &Path) -> Output {
    Command::new("python3")
        .arg(mcp_script())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("python3 mcp/sandy-mcp не запустился")
}

#[test]
fn mcp_server_cli_help_version_and_config() {
    let dir = workdir("servercli");
    copy_example(&dir, "exit42.sl", "exit42.sl");

    let help = run_server_cli(&["--help"], &dir);
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stderr.is_empty());
    let help_text = String::from_utf8(help.stdout).unwrap();
    for needle in [
        "sandy-mcp",
        "--sandyc",
        "--root",
        "--timeout-ms",
        "--allow-exec",
    ] {
        assert!(help_text.contains(needle), "справка без {needle}");
    }
    let short = run_server_cli(&["-h"], &dir);
    assert_eq!(short.status.code(), Some(0));

    let version = run_server_cli(&["--version"], &dir);
    assert_eq!(version.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(version.stdout).unwrap(),
        format!("sandy-mcp {}\n", env!("CARGO_PKG_VERSION"))
    );

    for args in [
        vec!["--nope"],
        vec!["--timeout-ms", "0"],
        vec!["--timeout-ms", "600001"],
        vec!["--timeout-ms", "abc"],
        vec!["--sandyc"],
        vec!["--root"],
    ] {
        let out = run_server_cli(&args, &dir);
        assert_eq!(out.status.code(), Some(2), "args {args:?}");
        assert!(out.stdout.is_empty(), "args {args:?}: stdout не пуст");
        assert!(!out.stderr.is_empty(), "args {args:?}: stderr пуст");
    }
    let bad_root = run_server_cli(&["--root", "/nonexistent/sandy-root-52"], &dir);
    assert_eq!(bad_root.status.code(), Some(2));
    assert!(
        String::from_utf8(bad_root.stderr)
            .unwrap()
            .contains("корень")
    );

    // Пустой stdin: сервер выходит с кодом 0 и ничего не печатает.
    let (resps, stderr, code) = run_mcp_lines(&dir, &[], &[]);
    assert_eq!(code, Some(0));
    assert!(resps.is_empty() && stderr.is_empty());

    let init_and_check = vec![
        INIT.to_string(),
        call_line(2, "check", "{\"path\":\"exit42.sl\"}"),
    ];

    // SANDY_MCP_SANDYC важнее SANDYC.
    let argv: Vec<String> = vec![mcp_script().to_str().unwrap().to_string()];
    let (resps, stderr, code) = run_mcp_full(
        &dir,
        &argv,
        &[
            ("SANDY_MCP_SANDYC", BIN),
            ("SANDY_MCP_ROOT", dir.to_str().unwrap()),
            ("SANDYC", "/nonexistent/sandyc"),
        ],
        &[],
        &init_and_check
            .iter()
            .map(|line| line.as_bytes().to_vec())
            .collect::<Vec<_>>(),
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert_eq!(resps[1].tool_structured().get("status").string(), "ok");

    // SANDYC как запасной вариант.
    let (resps, stderr, code) = run_mcp_full(
        &dir,
        &argv,
        &[("SANDYC", BIN), ("SANDY_MCP_ROOT", dir.to_str().unwrap())],
        &["SANDY_MCP_SANDYC"],
        &init_and_check
            .iter()
            .map(|line| line.as_bytes().to_vec())
            .collect::<Vec<_>>(),
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert_eq!(resps[1].tool_structured().get("status").string(), "ok");

    // Корень по умолчанию — текущий каталог (cwd).
    let (resps, stderr, code) = run_mcp_full(
        &dir,
        &argv,
        &[("SANDY_MCP_SANDYC", BIN)],
        &["SANDY_MCP_ROOT", "SANDYC"],
        &init_and_check
            .iter()
            .map(|line| line.as_bytes().to_vec())
            .collect::<Vec<_>>(),
    );
    assert_eq!(code, Some(0));
    assert!(stderr.is_empty());
    assert_eq!(resps[1].tool_structured().get("status").string(), "ok");
}

// ---------- 10. --dump-spec, документация и смоук CI ----------

#[test]
fn mcp_spec_capabilities_and_docs() {
    let spec_out = run_cli(&repo(), &["--dump-spec"]);
    assert_eq!(spec_out.status.code(), Some(0));
    let spec = parse_json(&String::from_utf8(spec_out.stdout).unwrap());
    let caps = spec.get("capabilities");
    assert_eq!(caps.keys().len(), 19);
    assert!(caps.get("mcp").bool(), "capabilities.mcp должен быть true");
    assert!(caps.get("docs_ai").bool());
    assert_eq!(spec.get("spec_version").number(), 5);
    assert_eq!(spec.get("report_schema_version").number(), 3);
    let ai_commands: Vec<&str> = spec
        .get("unsupported")
        .get("ai_commands")
        .array()
        .iter()
        .map(Json::string)
        .collect();
    assert!(ai_commands.is_empty(), "ai_commands: {ai_commands:?}");
    let dump_caps = run_cli(&repo(), &["--dump-capabilities"]);
    let dump_caps = parse_json(&String::from_utf8(dump_caps.stdout).unwrap());
    assert_eq!(dump_caps.get("capabilities"), caps);

    // Зависимостей нет: MCP — отдельный stdlib-скрипт, не Rust-крейт.
    let cargo = read("Cargo.toml");
    assert!(
        cargo.trim_end().ends_with("[dependencies]"),
        "Cargo.toml: [dependencies] должен остаться пустым"
    );
    let script = read("mcp/sandy-mcp");
    assert!(script.contains("tools/call") && script.contains("jsonrpc"));
    assert!(script.contains("MAX_MESSAGE_BYTES = 1_048_576"));
    assert!(script.contains("MAX_CHILD_OUTPUT_BYTES = 8_388_608"));

    let guide = read("docs/ai/agent-integration.md");
    for needle in [
        "mcpServers",
        "\"command\"",
        "sandy-mcp",
        "--allow-exec",
        "dump_spec",
        "context",
        "check",
        "compile",
        "verify",
        "explain",
        "path_outside_root",
        "output_too_large",
    ] {
        assert!(guide.contains(needle), "agent-integration.md без {needle}");
    }

    let spec_md = read("SPEC.md");
    assert!(spec_md.contains("### 10.7."), "SPEC.md без §10.7");
    for needle in [
        "mcp/sandy-mcp",
        "tools/call",
        "dump_spec",
        "context",
        "check",
        "compile",
        "verify",
        "explain",
        "invalid_path",
        "path_outside_root",
        "sandyc_not_found",
        "spawn_failed",
        "timeout",
        "output_too_large",
        "invalid_output",
        "1 048 576",
        "8 388 608",
    ] {
        assert!(spec_md.contains(needle), "SPEC.md без {needle}");
    }

    let readme = read("README.md");
    assert!(readme.contains("mcp/sandy-mcp"), "README без mcp/sandy-mcp");
    assert!(readme.contains("agent-integration.md"));
    let status = read("STATUS.md");
    assert!(status.contains("mcp/sandy-mcp"), "STATUS без mcp/sandy-mcp");
    let ci_doc = read("docs/ci.md");
    assert!(ci_doc.contains("MCP-сервер"), "docs/ci.md без шага MCP");
    assert!(ci_doc.contains("mcp/sandy-mcp"));
    let results = read("docs/results.md");
    assert!(results.contains("Этап 52"), "docs/results.md без этапа 52");
    assert!(
        results.contains("e38770df"),
        "docs/results.md без sha --dump-spec"
    );
    let docs_readme = read("docs/README.md");
    assert!(docs_readme.contains("agent-integration.md"));

    let ci = read("scripts/ci.sh");
    assert!(
        ci.contains("mcp/sandy-mcp"),
        "ci.sh без запуска mcp/sandy-mcp"
    );
    assert!(ci.contains("MCP-сервер"), "ci.sh без заголовка шага MCP");
}

// ---------- 11. закрытие этапа в документации ----------

#[test]
fn stage_closed_in_docs() {
    let plan = read("docs/plans/stage-52.md");
    assert!(plan.contains("Статус: **завершён"), "stage-52.md: статус");
    assert!(plan.contains("E52-01") && plan.contains("E52-04"));
    assert!(plan.contains("## Результат этапа"));
    assert!(
        !plan.contains("_Заполняется по факту закрытия._"),
        "stage-52.md: осталась заглушка результата"
    );

    let plans = read("docs/plans/README.md");
    let line = plans
        .lines()
        .find(|line| line.contains("[52](stage-52.md)"))
        .expect("docs/plans/README.md: нет строки 52");
    assert!(line.contains("Завершён 26.12.2026"), "{line}");

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    assert!(
        roadmap.contains("Первый следующий этап: **54** (эргономика разработки"),
        "ROADMAP-AI: следующий этап не 54"
    );
    assert!(!roadmap.contains("Первый следующий этап: **52**"));
    let section = roadmap
        .split("### Этап 52. MCP-сервер и интеграция с агентами")
        .nth(1)
        .expect("ROADMAP-AI: нет раздела этапа 52")
        .split("### Этап 53.")
        .next()
        .unwrap();
    assert!(!section.contains("- [ ]"), "в этапе 52 остались пункты");
    assert!(section.contains("(завершён 26.12.2026"));
    assert!(section.contains("e38770df"));

    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 52 — завершён 26.12.2026"),
        "docs/results.md: нет итогового раздела этапа 52"
    );
    assert!(results.contains("e38770df5158c4d53efe9f3c764c6730769db9675e0a58065694dd2bb66b39af"));

    let ci = read("docs/ci.md");
    assert!(
        ci.contains("этап 53 завершён"),
        "docs/ci.md: статус этапа 53"
    );
    let status = read("STATUS.md");
    assert!(
        status.contains("Этап 52 завершён"),
        "STATUS.md: закрытие этапа 52"
    );
    let docs = read("docs/README.md");
    assert!(
        docs.contains("этапы 46–53 завершены"),
        "docs/README.md: статус этапов 46–53"
    );
    let readme = read("README.md");
    assert!(
        readme.contains("Этап 52 завершён"),
        "README.md: закрытие этапа 52"
    );
}
