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
            _ => panic!("ожидался JSON-массив"),
        }
    }

    fn number(&self) -> u64 {
        match self {
            Json::Number(value) => *value,
            _ => panic!("ожидалось JSON-число"),
        }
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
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

fn compile_json(dir: &Path, source: &str, extra: &[&str]) -> (Output, Json) {
    let file = dir.join("prog.sl");
    std::fs::write(&file, source).unwrap();
    let mut args = vec![file.to_str().unwrap(), "--diagnostics=json"];
    args.extend_from_slice(extra);
    let out = invoke(dir, &args);
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "stdout: {text}");
    let json = JsonParser::new(text.trim_end()).parse();
    (out, json)
}

fn reasons(json: &Json) -> Vec<&str> {
    json.get("optimizations")
        .array()
        .iter()
        .map(|note| note.get("reason").string())
        .collect()
}

#[test]
fn json_check_build_and_elf_preservation() {
    let dir = workdir("s35_json_build");
    let file = dir.join("prog.sl");
    std::fs::write(&file, VALID_SRC).unwrap();
    let path = file.to_str().unwrap();
    let out = invoke(&dir, &[path, "--check", "--diagnostics=json"]);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "{{\"schema_version\":2,\"status\":\"ok\",\"file\":\"{}\",\"artifact\":null,\"diagnostics\":[],\"optimizations\":[]}}\n",
            file.display()
        )
    );

    let (out, json) = compile_json(&dir, VALID_SRC, &[]);
    assert!(out.status.success());
    assert_eq!(json.get("status").string(), "ok");
    assert_eq!(
        json.get("artifact").string(),
        dir.join("prog").to_str().unwrap()
    );
    assert!(json.get("optimizations").array().is_empty());
    let elf = std::fs::read(dir.join("prog")).unwrap();
    let run = Command::new(dir.join("prog")).output().unwrap();
    assert_eq!(run.stdout, b"ok\n");

    let out = invoke(&dir, &[path, "--check", "--diagnostics=json", "-v"]);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    assert_eq!(std::fs::read(dir.join("prog")).unwrap(), elf);
}

#[test]
fn json_frontend_errors_details_and_escaping() {
    let dir = workdir("s35_json_errors");
    let cases = [
        ("@ @", "E_LEX_INVALID_CHAR", "lex", 2),
        ("(bad) (worse)", "E_PARSE_UNEXPECTED_TOKEN", "parse", 2),
        (
            "(fn _start () void (let (a i64) missing) (let (b i64) other) (sys.exit 0))",
            "E_SEMA_UNKNOWN_NAME",
            "sema",
            2,
        ),
    ];
    for (source, code, stage, count) in cases {
        let (out, json) = compile_json(&dir, source, &["--check"]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(json.get("status").string(), "error");
        assert_eq!(json.get("diagnostics").array().len(), count);
        for diagnostic in json.get("diagnostics").array() {
            assert_eq!(diagnostic.get("code").string(), code);
            assert_eq!(diagnostic.get("stage").string(), stage);
            assert!(
                matches!(diagnostic.get("details"), Json::Object(_)),
                "details должен быть объектом"
            );
            assert_eq!(diagnostic.get("severity").string(), "error");
            assert!(!diagnostic.get("kind").string().is_empty());
            assert!(!diagnostic.get("recommendation").string().is_empty());
        }
    }

    let source = "(fn _start () void (let (v vec8f) (avx.all_ones_ps)) (sys.exit (i64.add 1 v)))";
    let (_, json) = compile_json(&dir, source, &["--check"]);
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_SEMA_TYPE_MISMATCH");
    let details = diagnostic.get("details");
    assert_eq!(details.get("operation").string(), "i64.add");
    assert_eq!(details.get("argument").string(), "2");
    assert_eq!(details.get("expected").string(), "i64");
    assert_eq!(details.get("actual").string(), "vec8f");

    let unicode = dir.join("прог\"\\.sl");
    std::fs::write(&unicode, "(fn _start () void 😀)").unwrap();
    let out = invoke(
        &dir,
        &[unicode.to_str().unwrap(), "--check", "--diagnostics=json"],
    );
    assert_eq!(out.status.code(), Some(1));
    let json = JsonParser::new(std::str::from_utf8(&out.stdout).unwrap().trim()).parse();
    assert_eq!(json.get("file").string(), unicode.to_str().unwrap());
    assert!(
        json.get("diagnostics").array()[0]
            .get("message")
            .string()
            .contains('😀')
    );

    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let mut bytes = dir.as_os_str().as_bytes().to_vec();
        bytes.extend_from_slice(b"/bad-\xff.sl");
        let file = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        std::fs::write(&file, VALID_SRC).unwrap();
        let out = Command::new(BIN)
            .arg(&file)
            .args(["--check", "--diagnostics=json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        let json = JsonParser::new(std::str::from_utf8(&out.stdout).unwrap().trim()).parse();
        assert!(json.get("file").string().contains('\u{fffd}'));
    }
}

#[test]
fn cli_modes_and_dump_spec_conflicts() {
    let dir = workdir("s35_cli");
    let file = dir.join("prog.sl");
    std::fs::write(&file, VALID_SRC).unwrap();
    for (flag, expected) in [("--diagnostics=text", 0), ("--diagnostics=json", 0)] {
        let out = invoke(&dir, &[file.to_str().unwrap(), "--check", flag]);
        assert_eq!(out.status.code(), Some(expected));
    }
    for args in [
        vec![file.to_str().unwrap(), "--diagnostics"],
        vec![file.to_str().unwrap(), "--diagnostics=yaml"],
        vec![
            file.to_str().unwrap(),
            "--check",
            "-S",
            "--diagnostics=json",
        ],
        vec!["--dump-spec", file.to_str().unwrap(), "--diagnostics=json"],
        vec!["--dump-spec", "--no-vec", "--diagnostics=json"],
    ] {
        let out = invoke(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "args: {args:?}");
        if args.contains(&"--diagnostics=json") {
            assert!(out.stderr.is_empty());
            let json = JsonParser::new(std::str::from_utf8(&out.stdout).unwrap().trim()).parse();
            assert_eq!(
                json.get("diagnostics").array()[0].get("code").string(),
                "E_CLI_CONFLICT"
            );
        }
    }
}

#[test]
fn tool_failures_are_single_json_reports() {
    let dir = workdir("s35_tools");
    let file = dir.join("prog.sl");
    std::fs::write(&file, VALID_SRC).unwrap();
    let nasm = dir.join("fake-nasm");
    std::fs::write(
        &nasm,
        "#!/bin/sh\nprintf 'tool \\\"x\\\" \\\\ \\t\\001\\n'\nprintf 'stderr-line\\n' >&2\nexit 7\n",
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&nasm).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
    }
    std::fs::set_permissions(&nasm, permissions).unwrap();
    let out = Command::new(BIN)
        .arg(&file)
        .arg("--diagnostics=json")
        .env("SANDY_NASM", &nasm)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let json = JsonParser::new(std::str::from_utf8(&out.stdout).unwrap().trim()).parse();
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_TOOL_FAILED");
    assert_eq!(diagnostic.get("stage").string(), "assemble");
    assert_eq!(diagnostic.get("details").get("tool").string(), "nasm");
    assert_eq!(diagnostic.get("details").get("exit_code").string(), "7");
    let message = diagnostic.get("message").string();
    assert!(message.contains("stderr-line"));
    assert!(message.contains("nasm завершился с ошибкой"));

    let ok_nasm = dir.join("ok-nasm");
    let ld = dir.join("fake-ld");
    std::fs::write(&ok_nasm, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(
        &ld,
        "#!/bin/sh\nprintf 'ld-stdout\\n'\nprintf 'ld-stderr\\n' >&2\nexit 9\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ok_nasm, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&ld, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = Command::new(BIN)
        .arg(&file)
        .arg("--diagnostics=json")
        .env("SANDY_NASM", &ok_nasm)
        .env("SANDY_LD", &ld)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let json = JsonParser::new(std::str::from_utf8(&out.stdout).unwrap().trim()).parse();
    let diagnostic = &json.get("diagnostics").array()[0];
    assert_eq!(diagnostic.get("code").string(), "E_TOOL_FAILED");
    assert_eq!(diagnostic.get("stage").string(), "link");
    assert_eq!(diagnostic.get("details").get("tool").string(), "ld");
    assert_eq!(diagnostic.get("details").get("exit_code").string(), "9");
    let message = diagnostic.get("message").string();
    assert!(message.contains("ld-stdout"));
    assert!(message.contains("ld-stderr"));
    assert!(message.contains("ld завершился с ошибкой"));
}

#[test]
fn dump_spec_is_complete_sorted_and_deterministic() {
    let dir = workdir("s35_spec");
    let first = invoke(&dir, &["--dump-spec"]);
    let second = invoke(&dir, &["--dump-spec"]);
    assert!(first.status.success());
    assert!(first.stderr.is_empty());
    assert_eq!(first.stdout, second.stdout);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let json = JsonParser::new(std::str::from_utf8(&first.stdout).unwrap().trim()).parse();
    assert_eq!(json.get("spec_version").number(), 3);
    assert_eq!(json.get("report_schema_version").number(), 2);
    assert_eq!(
        json.get("compiler_version").string(),
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        json.get("target").get("microarchitecture").string(),
        "sandybridge"
    );
    assert_eq!(json.get("diagnostic_codes").array().len(), 23);
    assert_eq!(json.get("diagnostic_catalog").array().len(), 23);
    assert_eq!(json.get("optimization_categories").array().len(), 4);
    assert_eq!(json.get("optimization_reasons").array().len(), 12);
    assert_eq!(json.get("optimization_catalog").array().len(), 12);
    assert_eq!(json.get("types").array().len(), 11);

    let operations = json.get("operations").array();
    assert_eq!(operations.len(), 171);
    for pair in operations.windows(2) {
        assert!(pair[0].get("name").string() < pair[1].get("name").string());
    }
    for (name, params, result) in [
        ("i64.add", &["i64", "i64"][..], "i64"),
        ("avx.add_ps", &["vec8f", "vec8f"][..], "vec8f"),
        ("f64.to_i64", &["f64"][..], "i64"),
        ("thread.spawn", &["ptr", "ptr", "ptr"][..], "i64"),
    ] {
        let operation = operations
            .iter()
            .find(|operation| operation.get("name").string() == name)
            .unwrap();
        assert_eq!(operation.get("result").string(), result);
        assert_eq!(
            operation
                .get("params")
                .array()
                .iter()
                .map(Json::string)
                .collect::<Vec<_>>(),
            params
        );
    }
}

fn optimization_program(body: &str) -> String {
    format!(
        "(fn _start () void (let (x ptr) (alloc_aligned 256 64)) (let (y ptr) (alloc_aligned 256 64)) (let (acc f64) 0.0) (let (i i64) 0) (while (i64.lt i 8) {body} (set i (i64.add i 1))) (sys.exit 0))"
    )
}

#[test]
fn optimization_applied_and_disabled_modes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (name, source, extra, expected) in [
        (
            "element",
            "bench/vs_c/b4_axpy_f64.sl",
            &[][..],
            "applied_elementwise",
        ),
        (
            "masked",
            "bench/vs_c/b7_mask_f32.sl",
            &[][..],
            "applied_masked",
        ),
        (
            "reduction",
            "bench/vs_c/b6_dot_f64.sl",
            &["--vec-reduce"][..],
            "applied_reduction",
        ),
    ] {
        let dir = workdir(&format!("s35_applied_{name}"));
        let source = std::fs::read_to_string(root.join(source)).unwrap();
        let (out, json) = compile_json(&dir, &source, &[extra, &["-S"]].concat());
        assert!(out.status.success());
        assert!(reasons(&json).contains(&expected), "{:?}", reasons(&json));
    }

    let dir = workdir("s35_vec_disabled");
    let source = std::fs::read_to_string(root.join("bench/vs_c/b4_axpy_f64.sl")).unwrap();
    for extra in [
        &["--check"][..],
        &["--no-vec", "-S"][..],
        &["--bounds-check", "-S"][..],
    ] {
        let (_, json) = compile_json(&dir, &source, extra);
        assert!(json.get("optimizations").array().is_empty());
    }
}

#[test]
fn optimization_rejection_reasons_and_scalar_silence() {
    let dir = workdir("s35_rejections");
    let cases = [
        (
            "possible_alias",
            "(store.f64 x (i64.mul i 8) (load.f64 x (i64.mul (i64.sub i 1) 8)))",
            "possible_alias",
        ),
        (
            "conditional_store",
            "(if 1 (store.f64 y (i64.mul i 8) (load.f64 x (i64.mul i 8))))",
            "conditional_store",
        ),
        (
            "conditional_load",
            "(let (v f64) (load.f64 x (i64.mul i 8))) (let (r f64) 0.0) (if (f64.gt v 0.0) (set r (load.f64 y (i64.mul i 8)))) (store.f64 y (i64.mul i 8) r)",
            "conditional_load",
        ),
        (
            "external_accumulator",
            "(set acc (f64.mul acc 2.0)) (store.f64 y (i64.mul i 8) (load.f64 x (i64.mul i 8)))",
            "external_accumulator",
        ),
        (
            "float_reassociation_disabled",
            "(set acc (f64.add acc (load.f64 x (i64.mul i 8))))",
            "float_reassociation_disabled",
        ),
    ];
    for (name, body, expected) in cases {
        let source = optimization_program(body);
        let (out, json) = compile_json(&dir, &source, &["-S"]);
        assert!(out.status.success(), "{name}");
        assert_eq!(reasons(&json), vec![expected], "{name}");
        let note = &json.get("optimizations").array()[0];
        assert_eq!(note.get("function").string(), "_start");
        assert_eq!(note.get("pass").string(), "vectorize");
        assert_eq!(note.get("status").string(), "rejected");
        assert!(note.get("span").get("line").number() > 0);
    }

    let aliased_names = "(fn _start () void (let (x ptr) (alloc_aligned 256 64)) (let (a ptr) x) (let (b ptr) x) (let (i i64) 0) (while (i64.lt i 8) (store.f64 a (i64.add (i64.mul i 8) 8) (load.f64 b (i64.mul i 8))) (set i (i64.add i 1))) (sys.exit 0))";
    let (out, json) = compile_json(&dir, aliased_names, &["-S"]);
    assert!(out.status.success());
    assert_eq!(reasons(&json), vec!["possible_alias"]);

    let scalar = "(fn _start () void (let (i i64) 0) (while (i64.lt i 8) (set i (i64.add i 1))) (sys.exit 0))";
    let (_, json) = compile_json(&dir, scalar, &["-S"]);
    assert!(json.get("optimizations").array().is_empty());

    let malformed = "(fn _start () void (let (x ptr) (alloc_aligned 256 64)) (let (i i64) 0) (while (i64.le i 8) (store.f64 x (i64.mul i 8) 1.0) (set i (i64.add i 1))) (sys.exit 0))";
    let (_, json) = compile_json(&dir, malformed, &["-S"]);
    assert_eq!(reasons(&json), vec!["unsupported_loop_form"]);
}

#[test]
fn json_and_asm_are_deterministic() {
    let dir = workdir("s35_determinism");
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/vs_c/b5_scale_f32.sl"),
    )
    .unwrap();
    let file = dir.join("prog.sl");
    std::fs::write(&file, source).unwrap();
    let args = [file.to_str().unwrap(), "-S", "--diagnostics=json"];
    let first = invoke(&dir, &args);
    let first_asm = std::fs::read(dir.join("prog.asm")).unwrap();
    let second = invoke(&dir, &args);
    assert_eq!(first.stdout, second.stdout);
    assert_eq!(first_asm, std::fs::read(dir.join("prog.asm")).unwrap());
    let text = invoke(&dir, &[file.to_str().unwrap(), "-S"]);
    assert!(text.status.success());
    assert_eq!(first_asm, std::fs::read(dir.join("prog.asm")).unwrap());
}
