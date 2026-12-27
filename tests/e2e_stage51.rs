//! Этап 51: объяснение оптимизаций (`sandyc [<файл.sl>] --llm --explain`,
//! схема 1, `kind: "explain"`).
//!
//! Проверяет каталог и детерминизм, применённые стратегии и `target_forms`,
//! все 12 причин с точными `span`/`loop_span`/`affected`/`alias`/`constraints`,
//! сайты IR-проходов и инлайна, реальные программы и L6-генератор, ошибки без
//! артефактов, CLI-конфликты и `capabilities.explain`, совпадение
//! `target_forms` с `.asm`, документацию/SPEC и смоук в `scripts/ci.sh`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const SLGEN: &str = env!("CARGO_BIN_EXE_slgen");

/// 12 видов оптимизаций каталога в фиксированном порядке.
const OPT_IDS: [&str; 12] = [
    "auto_vectorization",
    "inline",
    "commutative_canonicalization",
    "mul_add_fusion",
    "left_spine_coalescing",
    "select_diamond",
    "loop_invariant_hoisting",
    "latch_increment_deferral",
    "constant_folding",
    "algebraic_simplification",
    "copy_propagation",
    "dead_code_elimination",
];

/// 11 проходов в `passes[]` (все, кроме кандидата `auto_vectorization`).
const PASS_IDS: [&str; 11] = [
    "inline",
    "commutative_canonicalization",
    "mul_add_fusion",
    "left_spine_coalescing",
    "select_diamond",
    "loop_invariant_hoisting",
    "latch_increment_deferral",
    "constant_folding",
    "algebraic_simplification",
    "copy_propagation",
    "dead_code_elimination",
];

/// 12 причин §9.3: `(reason, category)` в порядке `OptimizationReason::ALL`.
const REASONS: [(&str, &str); 12] = [
    ("applied_elementwise", "applied"),
    ("applied_masked", "applied"),
    ("applied_reduction", "applied"),
    ("unsupported_loop_form", "unsupported"),
    ("unsupported_expression", "unsupported"),
    ("possible_alias", "unsafe"),
    ("conditional_store", "unsafe"),
    ("conditional_load", "unsafe"),
    ("external_accumulator", "unsafe"),
    ("float_reassociation_disabled", "unsafe"),
    ("not_implemented_integer_elementwise", "not_implemented"),
    ("not_implemented_float_to_int", "not_implemented"),
];

/// 6 кодов ограничений цели/языка (`constraints`).
const CONSTRAINTS: [&str; 6] = [
    "avx_256_vectors",
    "wide_int_vectors_unsupported",
    "float_to_int_vector_unsupported",
    "vec_reduce_required",
    "masked_memory_unavailable",
    "aliasing_unproven",
];

/// 4 значения `alias` и 4 стратегии.
const ALIASES: [&str; 4] = [
    "proven_independent",
    "not_applicable",
    "may_alias",
    "not_evaluated",
];
const STRATEGIES: [&str; 4] = ["avx_256", "masked", "reduction", "scalar"];

/// Маппинг «причина → constraints» (таблица §9.3/§10.6).
fn constraints_for(reason: &str) -> &'static [&'static str] {
    match reason {
        "applied_elementwise" | "applied_masked" | "applied_reduction" => &["avx_256_vectors"],
        "possible_alias" => &["aliasing_unproven"],
        "conditional_store" | "conditional_load" => &["masked_memory_unavailable"],
        "float_reassociation_disabled" => &["vec_reduce_required"],
        "not_implemented_integer_elementwise" => &["wide_int_vectors_unsupported"],
        "not_implemented_float_to_int" => &["float_to_int_vector_unsupported"],
        "unsupported_loop_form" | "unsupported_expression" | "external_accumulator" => &[],
        other => panic!("неизвестная причина {other}"),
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s51_{name}"));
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

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h = [
            h[0].wrapping_add(a),
            h[1].wrapping_add(b),
            h[2].wrapping_add(c),
            h[3].wrapping_add(d),
            h[4].wrapping_add(e),
            h[5].wrapping_add(f),
            h[6].wrapping_add(g),
            h[7].wrapping_add(hh),
        ];
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

fn explain(dir: &Path, file: Option<&str>, extra: &[&str]) -> (Output, String) {
    let mut args = vec!["--llm"];
    if let Some(file) = file {
        args.push(file);
    }
    args.push("--explain");
    args.extend_from_slice(extra);
    let out = run(&args, dir);
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    (out, text)
}

fn explain_ok(dir: &Path, file: &str, extra: &[&str]) -> (String, Json) {
    let (out, text) = explain(dir, Some(file), extra);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{file}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty(), "{file}: stderr не пуст");
    assert_eq!(text.lines().count(), 1, "{file}: stdout не одна строка");
    assert!(
        text.ends_with("}\n"),
        "{file}: нет завершающего перевода строки"
    );
    let json = parse_json(&text);
    (text, json)
}

fn span(json: &Json) -> (u64, u64) {
    (json.get("line").number(), json.get("column").number())
}

fn affected_list(candidate: &Json) -> Vec<(String, u64, u64)> {
    candidate
        .get("affected")
        .array()
        .iter()
        .map(|item| {
            let (line, column) = span(item.get("span"));
            (item.get("operation").string().to_string(), line, column)
        })
        .collect()
}

fn strings(json: &Json) -> Vec<String> {
    json.array()
        .iter()
        .map(|item| item.string().to_string())
        .collect()
}

// ---------- фикстуры ----------

/// Два независимых массива f64: load x, mul 2.0, add 1.0, store y.
const ELEM_XY_F64: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8) (f64.add (f64.mul (load.f64 x (i64.mul i 8)) 2.0) 1.0))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

/// Маскированный цикл: `if (f64.gt v 0.0) (set r v)`.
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

/// Редукция: `acc += x[i]`.
const REDUCTION: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

/// Простой элемент-wise цикл (эталон для `--opt-report` и отчёта сборки).
const ELEMENTWISE: &str = "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) (load.f64 x (i64.mul i 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
";

/// Явный `inline fn twice`, автоинлайн `sq`/`step`, все 10 IR-проходов:
/// `commutative_canonicalization` и `left_spine_coalescing` в `kern`,
/// `mul_add_fusion` и `select_diamond` в `step`, `loop_invariant_hoisting` в
/// `kern`, `latch_increment_deferral` в целочисленном цикле `_start`.
const PASSES_SRC: &str = "(inline fn twice ((v i64)) i64
  (ret (i64.add v v)))
(fn sq ((x i64)) i64
  (ret (i64.mul x x)))
(fn step ((n i64)) i64
  (if (i64.eq (i64.and n 1) 0)
    (set n (i64.shr n 1))
    (else (set n (i64.add (i64.mul n 3) 1))))
  (ret n))
(fn kern ((p ptr) (n i64)) void
  (let (i i64) 0)
  (while (i64.lt i n)
    (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (x vec8f) (avx.load_ps p 0))
    (set acc (avx.add_ps x acc))
    (set acc (avx.add_ps (avx.mul_ps acc x) x))
    (avx.store_ps p 0 acc)
    (set i (i64.add i 1))))
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 2))
  (call kern p 4)
  (let (s i64) 0)
  (let (k i64) 0)
  (while (i64.lt k 5)
    (set s (i64.add s (call step k)))
    (set k (i64.add k 1)))
  (let (a i64) 0)
  (let (b i64) 1)
  (let (j i64) 0)
  (while (i64.lt j 10)
    (set a (i64.add a j))
    (set b (i64.mul b 3))
    (set j (i64.add j 1)))
  (print.i64 (i64.add (i64.add s a) (i64.add b (call sq (call twice 4)))))
  (sys.exit 0))
";

/// Малая функция для проверки `--no-inline`: только автоинлайн.
const AUTO_INLINE: &str = "(fn sq ((x i64)) i64
  (ret (i64.mul x x)))
(fn _start () void
  (sys.exit (i64.and (call sq 3) 127)))
";

// ---------- 1. каталог ----------

#[test]
fn explain_catalog_schema_and_determinism() {
    let dir = workdir("catalog");
    let (out, text) = explain(&dir, None, &[]);
    assert_eq!(out.status.code(), Some(0), "каталог: код не 0");
    assert!(out.stderr.is_empty(), "каталог: stderr не пуст");
    assert_eq!(text.lines().count(), 1, "каталог: не одна строка");
    let json = parse_json(&text);

    assert_eq!(json.get("schema_version").number(), 1);
    assert_eq!(json.get("kind").string(), "explain");
    assert_eq!(json.get("status").string(), "ok");
    assert_eq!(json.get("scope").string(), "catalog");
    assert_eq!(
        json.keys(),
        vec![
            "constraints",
            "diagnostics",
            "kind",
            "optimizations",
            "schema_version",
            "scope",
            "status",
            "target"
        ]
    );
    assert_in_order(
        &text,
        &[
            "\"schema_version\":1",
            "\"kind\":\"explain\"",
            "\"status\":\"ok\"",
            "\"scope\":\"catalog\"",
            "\"target\":{",
            "\"optimizations\":[",
            "\"constraints\":[",
            "\"diagnostics\":[]",
        ],
    );

    let optimizations = json.get("optimizations").array();
    assert_eq!(optimizations.len(), OPT_IDS.len(), "должно быть 12 видов");
    for (entry, id) in optimizations.iter().zip(OPT_IDS) {
        assert_eq!(entry.get("id").string(), id);
        if id == "auto_vectorization" {
            assert_eq!(
                entry.keys(),
                vec!["candidates", "id", "reasons", "stage", "strategies"]
            );
            assert!(entry.get("candidates").bool());
            assert_eq!(entry.get("stage").string(), "vectorization");
            assert_eq!(strings(entry.get("strategies")), STRATEGIES.to_vec());
            let reasons = entry.get("reasons").array();
            assert_eq!(reasons.len(), REASONS.len());
            for (reason, (code, category)) in reasons.iter().zip(REASONS) {
                assert_eq!(reason.keys(), vec!["category", "reason"]);
                assert_eq!(reason.get("reason").string(), code);
                assert_eq!(reason.get("category").string(), category);
            }
        } else {
            assert_eq!(entry.keys(), vec!["candidates", "id", "stage"]);
            assert!(!entry.get("candidates").bool());
            let stage = entry.get("stage").string();
            if id == "inline" {
                assert_eq!(stage, "inline");
            } else {
                assert_eq!(stage, "ir_opt");
            }
        }
    }
    assert_eq!(
        strings(json.get("constraints")),
        CONSTRAINTS.to_vec(),
        "словарь ограничений или его порядок изменились"
    );
    assert!(json.get("diagnostics").array().is_empty());

    // target совпадает с --dump-spec.target.
    let spec_text = String::from_utf8(run(&["--dump-spec"], &repo()).stdout).unwrap();
    let spec = parse_json(&spec_text);
    assert_eq!(
        json.get("target"),
        spec.get("target"),
        "target != --dump-spec.target"
    );

    // --diagnostics=json --explain == --llm --explain, повтор детерминирован.
    let diag = run(&["--diagnostics=json", "--explain"], &dir);
    assert_eq!(diag.status.code(), Some(0));
    assert!(diag.stderr.is_empty());
    assert_eq!(
        String::from_utf8(diag.stdout).unwrap(),
        text,
        "--diagnostics=json отличается от --llm"
    );
    let (_, again) = explain(&dir, None, &[]);
    assert_eq!(text, again, "каталог недетерминирован");
}

// ---------- 2. применённые стратегии и формы ----------

#[test]
fn explain_applied_strategies_and_forms() {
    let dir = workdir("applied");
    struct Case<'a> {
        file: &'a str,
        src: &'a str,
        extra: &'a [&'a str],
        reason: &'a str,
        strategy: &'a str,
        alias: &'a str,
        span: (u64, u64),
        loop_span: (u64, u64),
        affected: &'a [(&'a str, u64, u64)],
        forms: &'a [&'a str],
    }
    let cases = [
        Case {
            file: "elem.sl",
            src: ELEM_XY_F64,
            extra: &[],
            reason: "applied_elementwise",
            strategy: "avx_256",
            alias: "proven_independent",
            span: (6, 5),
            loop_span: (5, 3),
            affected: &[
                ("load.f64", 6, 50),
                ("f64.mul", 6, 41),
                ("f64.add", 6, 32),
                ("store.f64", 6, 5),
            ],
            forms: &[
                "avx.broadcast_sd",
                "avx.load_pd",
                "avx.mul_pd",
                "avx.add_pd",
                "avx.store_pd",
            ],
        },
        Case {
            file: "masked.sl",
            src: MASKED,
            extra: &[],
            reason: "applied_masked",
            strategy: "masked",
            alias: "proven_independent",
            span: (5, 5),
            loop_span: (4, 3),
            affected: &[("load.f64", 5, 18), ("f64.gt", 7, 9), ("store.f64", 8, 5)],
            forms: &[
                "avx.all_ones_pd",
                "avx.broadcast_sd",
                "avx.load_pd",
                "avx.cmp_gt_pd",
                "avx.blendv_pd",
                "avx.store_pd",
            ],
        },
        Case {
            file: "reduction.sl",
            src: REDUCTION,
            extra: &["--vec-reduce"],
            reason: "applied_reduction",
            strategy: "reduction",
            alias: "not_applicable",
            span: (6, 5),
            loop_span: (5, 3),
            affected: &[("load.f64", 6, 27), ("f64.add", 6, 14)],
            forms: &[
                "avx.broadcast_sd",
                "avx.load_pd",
                "avx.add_pd",
                "avx.reduce_add_pd",
            ],
        },
    ];
    for case in &cases {
        let file = write(&dir, case.file, case.src);
        let (_, json) = explain_ok(&dir, &file, case.extra);
        let candidates = json.get("candidates").array();
        assert_eq!(candidates.len(), 1, "{}", case.file);
        let candidate = &candidates[0];
        assert_eq!(
            candidate.keys(),
            vec![
                "affected",
                "alias",
                "category",
                "constraints",
                "estimated_speedup",
                "function",
                "loop_span",
                "optimization",
                "reason",
                "span",
                "status",
                "strategy",
                "target_forms"
            ],
            "{}",
            case.file
        );
        assert_eq!(candidate.get("function").string(), "_start");
        assert_eq!(candidate.get("optimization").string(), "auto_vectorization");
        assert_eq!(candidate.get("status").string(), "applied", "{}", case.file);
        assert_eq!(candidate.get("reason").string(), case.reason);
        assert_eq!(candidate.get("category").string(), "applied");
        assert_eq!(candidate.get("strategy").string(), case.strategy);
        assert_eq!(span(candidate.get("span")), case.span, "{} span", case.file);
        assert_eq!(
            span(candidate.get("loop_span")),
            case.loop_span,
            "{} loop_span",
            case.file
        );
        let got_affected: Vec<(&str, u64, u64)> = candidate
            .get("affected")
            .array()
            .iter()
            .map(|item| {
                let (line, column) = span(item.get("span"));
                (item.get("operation").string(), line, column)
            })
            .collect();
        assert_eq!(
            got_affected,
            case.affected.to_vec(),
            "{} affected",
            case.file
        );
        assert_eq!(
            strings(candidate.get("target_forms")),
            case.forms.to_vec(),
            "{} target_forms",
            case.file
        );
        assert_eq!(candidate.get("alias").string(), case.alias, "{}", case.file);
        assert_eq!(
            strings(candidate.get("constraints")),
            vec!["avx_256_vectors"],
            "{} constraints",
            case.file
        );
        assert!(candidate.get("estimated_speedup").is_null());

        let summary = json.get("summary");
        assert_eq!(
            summary.keys(),
            vec!["applied", "candidates", "passes_applied", "rejected"]
        );
        assert_eq!(summary.get("candidates").number(), 1);
        assert_eq!(summary.get("applied").number(), 1);
        assert_eq!(summary.get("rejected").number(), 0);
    }
}

// ---------- 3. все 12 причин ----------

#[test]
fn explain_all_twelve_reasons() {
    let dir = workdir("reasons");
    struct Case {
        file: &'static str,
        src: &'static str,
        extra: &'static [&'static str],
        status: &'static str,
        reason: &'static str,
        category: &'static str,
        strategy: &'static str,
        alias: &'static str,
        span: (u64, u64),
        loop_span: (u64, u64),
        affected: &'static [(&'static str, u64, u64)],
    }
    let cases = [
        Case {
            file: "a_elem.sl",
            src: ELEMENTWISE,
            extra: &[],
            status: "applied",
            reason: "applied_elementwise",
            category: "applied",
            strategy: "avx_256",
            alias: "proven_independent",
            span: (5, 5),
            loop_span: (4, 3),
            affected: &[("load.f64", 5, 32), ("store.f64", 5, 5)],
        },
        Case {
            file: "a_masked.sl",
            src: MASKED,
            extra: &[],
            status: "applied",
            reason: "applied_masked",
            category: "applied",
            strategy: "masked",
            alias: "proven_independent",
            span: (5, 5),
            loop_span: (4, 3),
            affected: &[("load.f64", 5, 18), ("f64.gt", 7, 9), ("store.f64", 8, 5)],
        },
        Case {
            file: "a_reduction.sl",
            src: REDUCTION,
            extra: &["--vec-reduce"],
            status: "applied",
            reason: "applied_reduction",
            category: "applied",
            strategy: "reduction",
            alias: "not_applicable",
            span: (6, 5),
            loop_span: (5, 3),
            affected: &[("load.f64", 6, 27), ("f64.add", 6, 14)],
        },
        Case {
            file: "r_alias.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8)
      (load.f64 x (i64.mul (i64.sub i 1) 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "possible_alias",
            category: "unsafe",
            strategy: "scalar",
            alias: "may_alias",
            span: (5, 5),
            loop_span: (4, 3),
            affected: &[("load.f64", 6, 7), ("store.f64", 5, 5)],
        },
        Case {
            file: "r_cond_store.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (if 1
      (store.f64 x (i64.mul i 8) 1.0))
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "conditional_store",
            category: "unsafe",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (6, 7),
            loop_span: (4, 3),
            affected: &[("store.f64", 6, 7)],
        },
        Case {
            file: "r_cond_load.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (let (r f64) 0.0)
    (if (f64.gt v 0.0)
      (set r (f64.sub (load.f64 y (i64.mul i 8)) 1.0)))
    (store.f64 y (i64.mul i 8) r)
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "conditional_load",
            category: "unsafe",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (9, 23),
            loop_span: (5, 3),
            affected: &[
                ("load.f64", 6, 18),
                ("f64.gt", 8, 9),
                ("load.f64", 9, 23),
                ("f64.sub", 9, 14),
                ("store.f64", 10, 5),
            ],
        },
        Case {
            file: "r_ext_acc.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.mul acc 2.0))
    (store.f64 y (i64.mul i 8) (load.f64 x (i64.mul i 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "external_accumulator",
            category: "unsafe",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (7, 5),
            loop_span: (6, 3),
            affected: &[("f64.mul", 7, 14), ("load.f64", 8, 32), ("store.f64", 8, 5)],
        },
        Case {
            file: "r_reassoc.sl",
            src: REDUCTION,
            extra: &[],
            status: "rejected",
            reason: "float_reassociation_disabled",
            category: "unsafe",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (6, 5),
            loop_span: (5, 3),
            affected: &[("load.f64", 6, 27), ("f64.add", 6, 14)],
        },
        Case {
            file: "r_loop_form.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while
    (i64.le i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "unsupported_loop_form",
            category: "unsupported",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (5, 5),
            loop_span: (4, 3),
            affected: &[("store.f64", 6, 5)],
        },
        Case {
            file: "r_expression.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (print.i64 i)
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "unsupported_expression",
            category: "unsupported",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (6, 5),
            loop_span: (4, 3),
            affected: &[("store.f64", 5, 5)],
        },
        Case {
            file: "r_integer.sl",
            src: "(fn _start () void
  (let (a ptr) (alloc_aligned 256 64))
  (let (b ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.i64 b (i64.mul i 8)
      (i64.add (load.i64 a (i64.mul i 8)) 1))
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "not_implemented_integer_elementwise",
            category: "not_implemented",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (6, 5),
            loop_span: (5, 3),
            affected: &[("load.i64", 7, 16), ("store.i64", 6, 5)],
        },
        Case {
            file: "r_float_to_int.sl",
            src: "(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8)
      (i64.to_f64 (f64.to_i64 (load.f64 x (i64.mul i 8)))))
    (set i (i64.add i 1)))
  (sys.exit 0))
",
            extra: &[],
            status: "rejected",
            reason: "not_implemented_float_to_int",
            category: "not_implemented",
            strategy: "scalar",
            alias: "not_evaluated",
            span: (7, 19),
            loop_span: (5, 3),
            affected: &[
                ("load.f64", 7, 31),
                ("f64.to_i64", 7, 19),
                ("i64.to_f64", 7, 7),
                ("store.f64", 6, 5),
            ],
        },
    ];
    assert_eq!(cases.len(), REASONS.len(), "нужны все 12 причин");

    let mut seen_reasons = Vec::new();
    for case in &cases {
        let file = write(&dir, case.file, case.src);
        let (_, json) = explain_ok(&dir, &file, case.extra);
        let candidates = json.get("candidates").array();
        assert_eq!(candidates.len(), 1, "{}: {json:?}", case.file);
        let candidate = &candidates[0];
        assert_eq!(
            candidate.get("status").string(),
            case.status,
            "{}",
            case.file
        );
        assert_eq!(
            candidate.get("reason").string(),
            case.reason,
            "{}",
            case.file
        );
        assert_eq!(
            candidate.get("category").string(),
            case.category,
            "{}",
            case.file
        );
        assert_eq!(
            candidate.get("strategy").string(),
            case.strategy,
            "{}",
            case.file
        );
        assert_eq!(candidate.get("alias").string(), case.alias, "{}", case.file);
        assert_eq!(span(candidate.get("span")), case.span, "{} span", case.file);
        assert_eq!(
            span(candidate.get("loop_span")),
            case.loop_span,
            "{} loop_span",
            case.file
        );
        let got_affected: Vec<(String, u64, u64)> = affected_list(candidate);
        assert_eq!(
            got_affected,
            case.affected
                .iter()
                .map(|(op, line, column)| (op.to_string(), *line, *column))
                .collect::<Vec<_>>(),
            "{} affected",
            case.file
        );
        assert_eq!(
            strings(candidate.get("constraints")),
            constraints_for(case.reason).to_vec(),
            "{} constraints",
            case.file
        );
        let forms = strings(candidate.get("target_forms"));
        if case.status == "applied" {
            assert!(!forms.is_empty(), "{}: applied без target_forms", case.file);
        } else {
            assert!(forms.is_empty(), "{}: rejected с target_forms", case.file);
        }
        let summary = json.get("summary");
        assert_eq!(
            summary.get("candidates").number() as usize,
            candidates.len()
        );
        let applied = if case.status == "applied" { 1 } else { 0 };
        assert_eq!(summary.get("applied").number() as usize, applied);
        assert_eq!(summary.get("rejected").number() as usize, 1 - applied);
        seen_reasons.push(case.reason);
    }
    for (code, _) in REASONS {
        assert!(seen_reasons.contains(&code), "причина {code} не покрыта");
    }

    // --no-vec: кандидатов нет, options.vectorize=false.
    let file = write(&dir, "novec.sl", ELEMENTWISE);
    let (_, json) = explain_ok(&dir, &file, &["--no-vec"]);
    assert!(!json.get("options").get("vectorize").bool());
    assert!(json.get("options").get("inline").bool());
    assert!(json.get("candidates").array().is_empty());
    assert_eq!(json.get("summary").get("candidates").number(), 0);

    // --no-inline: options.inline=false, автоинлайн не срабатывает.
    let file = write(&dir, "autoinline.sl", AUTO_INLINE);
    let (_, json) = explain_ok(&dir, &file, &[]);
    let inline_pass = |json: &Json| -> (u64, Vec<String>) {
        let pass = json
            .get("passes")
            .array()
            .iter()
            .find(|p| p.get("id").string() == "inline")
            .expect("нет прохода inline");
        let mut callees = Vec::new();
        for site in pass.get("sites").array() {
            callees.push(site.get("callee").string().to_string());
            assert_eq!(site.get("kind").string(), "auto");
        }
        (pass.get("applied").number(), callees)
    };
    let (applied, callees) = inline_pass(&json);
    assert_eq!(applied, 1, "автоинлайн должен срабатывать");
    assert_eq!(callees, vec!["sq".to_string()]);
    assert!(json.get("options").get("inline").bool());
    let (_, json) = explain_ok(&dir, &file, &["--no-inline"]);
    assert!(!json.get("options").get("inline").bool());
    let (applied, callees) = inline_pass(&json);
    assert_eq!(applied, 0, "--no-inline должен отключить автоинлайн");
    assert!(callees.is_empty());
}

// ---------- 4. IR-проходы и сайты инлайна ----------

#[test]
fn explain_ir_passes_and_inline_sites() {
    let dir = workdir("passes");
    let file = write(&dir, "passes.sl", PASSES_SRC);
    let (text, json) = explain_ok(&dir, &file, &[]);

    let passes = json.get("passes").array();
    assert_eq!(passes.len(), PASS_IDS.len(), "должно быть 11 проходов");
    let mut sum_applied = 0u64;
    for (pass, id) in passes.iter().zip(PASS_IDS) {
        assert_eq!(pass.keys(), vec!["applied", "id", "sites", "stage"]);
        assert_eq!(pass.get("id").string(), id);
        let expected_stage = if id == "inline" { "inline" } else { "ir_opt" };
        assert_eq!(pass.get("stage").string(), expected_stage);
        let sites = pass.get("sites").array();
        assert_eq!(
            pass.get("applied").number() as usize,
            sites.len(),
            "{id}: applied != sites.len()"
        );
        assert!(
            id == "constant_folding"
                || id == "algebraic_simplification"
                || id == "copy_propagation"
                || id == "dead_code_elimination"
                || !sites.is_empty(),
            "{id}: проход не сработал"
        );
        if id == "constant_folding"
            || id == "algebraic_simplification"
            || id == "copy_propagation"
            || id == "dead_code_elimination"
        {
            // В фикстуре нет `i64`-операций с константными операндами, тождеств
            // (`x + 0`, `x * 1`, ...) и читаемых в том же блоке копий в пределах
            // одного базового блока (аргументы инлайна передаются через
            // отдельный блок), а все присваивания чистых значений читаются
            // (`kern`/`_start` используют свои слоты), поэтому сайтов у
            // `constant_folding`/`algebraic_simplification`/`copy_propagation`/
            // `dead_code_elimination` 0.
            assert!(sites.is_empty(), "{id}: неожиданные сайты {sites:?}");
        }
        sum_applied += pass.get("applied").number();
        for site in sites {
            let function = site.get("function").string();
            assert!(!function.is_empty(), "{id}: пустая функция");
            let (line, column) = span(site.get("span"));
            assert!(line >= 1 && column >= 1, "{id}: span вне файла");
            if id == "inline" {
                assert_eq!(site.keys(), vec!["callee", "function", "kind", "span"]);
                assert!(
                    matches!(site.get("kind").string(), "explicit" | "auto"),
                    "{id}: kind"
                );
                assert!(!site.get("callee").string().is_empty());
            } else {
                assert_eq!(site.keys(), vec!["function", "span"], "{id}");
            }
        }
    }
    assert_eq!(
        json.get("summary").get("passes_applied").number(),
        sum_applied,
        "summary.passes_applied != сумме applied"
    );

    // Точные сайты: inline (явный + два авто), затем по одному на проход.
    let sites_of = |id: &str| -> Vec<(String, String, u64, u64)> {
        json.get("passes")
            .array()
            .iter()
            .find(|p| p.get("id").string() == id)
            .unwrap()
            .get("sites")
            .array()
            .iter()
            .map(|site| {
                let (line, column) = span(site.get("span"));
                let extra = if id == "inline" {
                    format!(
                        "{}:{}",
                        site.get("callee").string(),
                        site.get("kind").string()
                    )
                } else {
                    String::new()
                };
                (
                    site.get("function").string().to_string(),
                    extra,
                    line,
                    column,
                )
            })
            .collect()
    };
    let inline_sites = sites_of("inline");
    assert_eq!(
        inline_sites,
        vec![
            ("_start".to_string(), "twice:explicit".to_string(), 35, 57),
            ("_start".to_string(), "step:auto".to_string(), 26, 23),
            ("_start".to_string(), "sq:auto".to_string(), 35, 48),
        ],
        "сайты инлайна"
    );
    let expected: [(&str, &str, u64, u64); 6] = [
        ("commutative_canonicalization", "kern", 15, 14),
        ("mul_add_fusion", "_start", 8, 18),
        ("left_spine_coalescing", "kern", 16, 14),
        ("select_diamond", "_start", 6, 3),
        ("loop_invariant_hoisting", "kern", 13, 40),
        ("latch_increment_deferral", "_start", 34, 12),
    ];
    for (id, function, line, column) in expected {
        assert_eq!(
            sites_of(id),
            vec![(function.to_string(), String::new(), line, column)],
            "сайты {id}"
        );
    }
    assert_eq!(
        sites_of("constant_folding"),
        Vec::new(),
        "в PASSES_SRC нет сворачиваемых i64-выражений в одном блоке"
    );
    assert_eq!(
        sites_of("algebraic_simplification"),
        Vec::new(),
        "в PASSES_SRC нет i64-тождеств (`x + 0`, `x * 1`, ...) в одном блоке"
    );
    assert_eq!(
        sites_of("copy_propagation"),
        Vec::new(),
        "в PASSES_SRC нет читаемых в том же блоке копий"
    );
    assert_eq!(
        sites_of("dead_code_elimination"),
        Vec::new(),
        "в PASSES_SRC все чистые присваивания читаются (мёртвых нет)"
    );

    // Все сайты имеют span внутри файла и видны в тексте в фиксированном порядке.
    assert_eq!(
        sum_applied,
        9 + sites_of("constant_folding").len() as u64
            + sites_of("algebraic_simplification").len() as u64
            + sites_of("copy_propagation").len() as u64
            + sites_of("dead_code_elimination").len() as u64
    );
    assert_in_order(
        &text,
        &[
            "\"id\":\"inline\"",
            "\"id\":\"commutative_canonicalization\"",
            "\"id\":\"mul_add_fusion\"",
            "\"id\":\"left_spine_coalescing\"",
            "\"id\":\"select_diamond\"",
            "\"id\":\"loop_invariant_hoisting\"",
            "\"id\":\"latch_increment_deferral\"",
            "\"id\":\"constant_folding\"",
            "\"id\":\"algebraic_simplification\"",
            "\"id\":\"copy_propagation\"",
            "\"id\":\"dead_code_elimination\"",
        ],
    );
    assert_in_order(
        &text,
        &[
            "\"callee\":\"twice\",\"kind\":\"explicit\"",
            "\"callee\":\"step\",\"kind\":\"auto\"",
            "\"callee\":\"sq\",\"kind\":\"auto\"",
        ],
    );
}

// ---------- 5. реальные программы и L6 ----------

fn check_invariants(json: &Json, lines: u64, label: &str) {
    assert_eq!(json.get("schema_version").number(), 1, "{label}");
    assert_eq!(json.get("kind").string(), "explain", "{label}");
    assert_eq!(json.get("status").string(), "ok", "{label}");
    assert_eq!(json.get("scope").string(), "file", "{label}");
    assert!(json.get("diagnostics").array().is_empty(), "{label}");
    let options = json.get("options");
    let candidates = json.get("candidates").array();
    let passes = json.get("passes").array();
    assert_eq!(passes.len(), PASS_IDS.len(), "{label}: passes.len");
    let mut passes_applied = 0u64;
    for (pass, id) in passes.iter().zip(PASS_IDS) {
        assert_eq!(pass.get("id").string(), id, "{label}");
        let sites = pass.get("sites").array();
        assert_eq!(
            pass.get("applied").number() as usize,
            sites.len(),
            "{label}"
        );
        passes_applied += pass.get("applied").number();
        for site in sites {
            let (line, column) = span(site.get("span"));
            assert!(
                line >= 1 && line <= lines && column >= 1,
                "{label}: span сайта вне файла"
            );
            let function = site.get("function").string();
            assert!(!function.is_empty(), "{label}: пустая функция сайта");
            if id == "inline" {
                assert!(matches!(site.get("kind").string(), "explicit" | "auto"));
                assert!(!site.get("callee").string().is_empty());
                assert_eq!(site.keys(), vec!["callee", "function", "kind", "span"]);
            } else {
                assert_eq!(site.keys(), vec!["function", "span"]);
            }
        }
    }
    let mut applied = 0u64;
    for candidate in candidates {
        let reason = candidate.get("reason").string();
        let (_, category) = REASONS
            .iter()
            .find(|(code, _)| *code == reason)
            .unwrap_or_else(|| panic!("{label}: причина {reason} вне словаря"));
        assert_eq!(candidate.get("category").string(), *category, "{label}");
        assert_eq!(
            candidate.get("optimization").string(),
            "auto_vectorization",
            "{label}"
        );
        assert!(!candidate.get("function").string().is_empty(), "{label}");
        let strategy = candidate.get("strategy").string();
        assert!(
            STRATEGIES.contains(&strategy),
            "{label}: стратегия {strategy}"
        );
        let candidate_status = candidate.get("status").string();
        let (line, column) = span(candidate.get("span"));
        assert!(
            line >= 1 && line <= lines && column >= 1,
            "{label}: span кандидата вне файла"
        );
        let (loop_line, loop_column) = span(candidate.get("loop_span"));
        assert!(
            loop_line >= 1 && loop_line <= lines && loop_column >= 1,
            "{label}: loop_span вне файла"
        );
        for item in candidate.get("affected").array() {
            assert!(!item.get("operation").string().is_empty(), "{label}");
            let (line, column) = span(item.get("span"));
            assert!(
                line >= 1 && line <= lines && column >= 1,
                "{label}: affected.span вне файла"
            );
        }
        let forms = strings(candidate.get("target_forms"));
        let alias = candidate.get("alias").string();
        assert!(ALIASES.contains(&alias), "{label}: alias {alias}");
        assert_eq!(
            strings(candidate.get("constraints")),
            constraints_for(reason).to_vec(),
            "{label}: constraints для {reason}"
        );
        assert!(candidate.get("estimated_speedup").is_null(), "{label}");
        match candidate_status {
            "applied" => {
                applied += 1;
                assert!(!forms.is_empty(), "{label}: applied без target_forms");
                assert!(
                    matches!(alias, "proven_independent" | "not_applicable"),
                    "{label}: alias {alias} у applied"
                );
                assert!(
                    matches!(strategy, "avx_256" | "masked" | "reduction"),
                    "{label}: стратегия {strategy} у applied"
                );
                for form in &forms {
                    assert!(
                        form.starts_with("avx.") || form.starts_with("sse."),
                        "{label}: target_form {form}"
                    );
                }
            }
            "rejected" => {
                assert!(forms.is_empty(), "{label}: rejected с target_forms");
                assert_eq!(strategy, "scalar", "{label}: стратегия rejected");
                if reason == "possible_alias" {
                    assert_eq!(alias, "may_alias", "{label}");
                } else {
                    assert_eq!(alias, "not_evaluated", "{label}: alias у {reason}");
                }
            }
            other => panic!("{label}: status {other}"),
        }
    }
    let summary = json.get("summary");
    assert_eq!(
        summary.get("candidates").number() as usize,
        candidates.len()
    );
    assert_eq!(summary.get("applied").number(), applied);
    assert_eq!(
        summary.get("rejected").number() as usize,
        candidates.len() - applied as usize
    );
    assert_eq!(summary.get("passes_applied").number(), passes_applied);
    if !options.get("vectorize").bool() {
        assert!(candidates.is_empty(), "{label}: --no-vec с кандидатами");
    }
}

#[test]
fn explain_real_programs_and_l6() {
    let examples: Vec<PathBuf> = std::fs::read_dir(repo().join("examples"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "sl"))
        .collect();
    assert_eq!(examples.len(), 6, "ожидалось 6 примеров");
    let projects = [
        "projects/fastgrep/fastgrep.sl",
        "projects/mandelbrot/mandelbrot.sl",
        "projects/mlp_engine/mlp_engine.sl",
        "projects/nbody/nbody.sl",
        "projects/raytracer/raytracer.sl",
        "projects/synth/synth.sl",
    ];
    let benchmarks: Vec<PathBuf> = std::fs::read_dir(repo().join("bench/vs_c"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "sl")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('b'))
        })
        .collect();
    assert_eq!(benchmarks.len(), 7, "ожидалось 7 бенчмарков b*.sl");

    let mut sources: Vec<(String, String)> = Vec::new();
    for path in &examples {
        let name = path.file_name().unwrap().to_str().unwrap();
        sources.push((
            format!("example_{name}"),
            std::fs::read_to_string(path).unwrap(),
        ));
    }
    for rel in projects {
        sources.push((format!("project_{}", rel.replace('/', "_")), read(rel)));
    }
    for path in &benchmarks {
        let name = path.file_name().unwrap().to_str().unwrap();
        sources.push((
            format!("bench_{name}"),
            std::fs::read_to_string(path).unwrap(),
        ));
    }

    let mut deterministic_samples: Vec<String> = Vec::new();
    for (label, src) in &sources {
        let subdir = workdir(&format!("real/{label}"));
        let file = write(&subdir, "prog.sl", src);
        assert_eq!(
            std::fs::read_dir(&subdir).unwrap().count(),
            1,
            "{label}: лишние файлы до запуска"
        );
        let (text, json) = explain_ok(&subdir, &file, &[]);
        check_invariants(&json, src.lines().count() as u64, label);
        assert_eq!(
            std::fs::read_dir(&subdir).unwrap().count(),
            1,
            "{label}: --explain создал артефакты"
        );
        if label.ends_with("03_vec8f.sl") || label.ends_with("b4_axpy_f64.sl") {
            let (_, again) = explain(&subdir, Some(&file), &[]);
            assert_eq!(text, again, "{label}: недетерминирован");
            deterministic_samples.push(label.clone());
        }
    }
    assert_eq!(deterministic_samples.len(), 2);

    // slgen L6, seeds 1..=3: схема и инварианты, без артефактов.
    for seed in 1..=3u32 {
        let subdir = workdir(&format!("real/l6_{seed}"));
        let out_file = subdir.join("l6.sl");
        let out = Command::new(SLGEN)
            .current_dir(&subdir)
            .args([
                "--level",
                "6",
                "--seed",
                &seed.to_string(),
                "--out",
                out_file.to_str().unwrap(),
            ])
            .output()
            .expect("slgen не запустился");
        assert!(out.status.success(), "slgen seed {seed}: {:?}", out.status);
        let src = std::fs::read_to_string(&out_file).unwrap();
        let (text, json) = explain_ok(&subdir, "l6.sl", &[]);
        let lines = src.lines().count() as u64;
        check_invariants(&json, lines, &format!("l6_{seed}"));
        assert_eq!(
            std::fs::read_dir(&subdir).unwrap().count(),
            1,
            "l6: --explain создал артефакты"
        );
        let (_, again) = explain(&subdir, Some("l6.sl"), &[]);
        assert_eq!(text, again, "l6 seed {seed}: недетерминирован");
    }
}

// ---------- 6. ошибки без артефактов ----------

#[test]
fn explain_errors_and_no_artifacts() {
    let dir = workdir("errors");
    write(&dir, "lex.sl", "(fn _start () void (let (x i64) @))\n");
    write(
        &dir,
        "sema.sl",
        "(fn _start () void (let (x i64) true) (sys.exit 0))\n",
    );
    let before: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let cases = [
        ("missing.sl", "E_IO", "io"),
        ("lex.sl", "E_LEX_INVALID_CHAR", "lex"),
        ("sema.sl", "E_SEMA_UNKNOWN_NAME", "sema"),
    ];
    for (file, code, stage) in cases {
        let (out, text) = explain(&dir, Some(file), &[]);
        assert_eq!(out.status.code(), Some(1), "{file}: код не 1");
        assert!(out.stderr.is_empty(), "{file}: stderr не пуст");
        assert_eq!(text.lines().count(), 1, "{file}: не один JSON-объект");
        let json = parse_json(&text);
        assert_eq!(
            json.keys(),
            vec![
                "candidates",
                "diagnostics",
                "file",
                "kind",
                "options",
                "passes",
                "schema_version",
                "scope",
                "status",
                "summary",
                "target"
            ],
            "{file}"
        );
        assert_eq!(json.get("schema_version").number(), 1);
        assert_eq!(json.get("kind").string(), "explain");
        assert_eq!(json.get("status").string(), "error", "{file}");
        assert_eq!(json.get("scope").string(), "file");
        assert_eq!(json.get("file").string(), file);
        assert!(json.get("candidates").array().is_empty(), "{file}");
        assert!(json.get("passes").array().is_empty(), "{file}");
        let summary = json.get("summary");
        assert_eq!(summary.get("candidates").number(), 0);
        assert_eq!(summary.get("applied").number(), 0);
        assert_eq!(summary.get("rejected").number(), 0);
        assert_eq!(summary.get("passes_applied").number(), 0);
        let diagnostics = json.get("diagnostics").array();
        assert_eq!(diagnostics.len(), 1, "{file}: ожидалась одна диагностика");
        let diagnostic = &diagnostics[0];
        assert_eq!(
            diagnostic.keys(),
            vec![
                "code",
                "details",
                "kind",
                "message",
                "recommendation",
                "severity",
                "span",
                "stage",
                "suggestions"
            ],
            "{file}: диагностика не схемы 3"
        );
        assert_eq!(diagnostic.get("code").string(), code, "{file}");
        assert_eq!(diagnostic.get("stage").string(), stage, "{file}");
        assert_eq!(diagnostic.get("severity").string(), "error");
    }
    let after: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after, "каталог изменился после --explain");
}

// ---------- 7. CLI-правила и capabilities ----------

#[test]
fn explain_cli_rules_and_capabilities() {
    let dir = workdir("cli");
    let file = write(&dir, "prog.sl", ELEMENTWISE);
    let path = file.as_str();

    // Конфликты: каждый флаг из списка → код 2, E_CLI_CONFLICT.
    let conflicts: [(&[&str], &str, &str); 12] = [
        (&["-o", "out"], "--explain", "-o"),
        (&["-S"], "--explain", "-S"),
        (&["--check"], "--explain", "--check"),
        (&["--dump-spec"], "--explain", "--dump-spec"),
        (&["--context"], "--explain", "--context"),
        (&["--dump-capabilities"], "--explain", "--dump-capabilities"),
        (&["--token-budget", "400"], "--explain", "--token-budget"),
        (&["-v"], "--explain", "-v"),
        (&["--bounds-check"], "--explain", "--bounds-check"),
        (&["--strip"], "--explain", "--strip"),
        (&["--verify"], "--verify", "--explain"),
        (&["--opt-report"], "--opt-report", "--explain"),
    ];
    for (flags, flag, other) in conflicts {
        let mut args = vec!["--llm", "--explain", path];
        args.extend_from_slice(flags);
        let out = run(&args, &dir);
        assert_eq!(out.status.code(), Some(2), "{flags:?}");
        assert!(out.stderr.is_empty(), "{flags:?}: stderr не пуст");
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text.lines().count(), 1, "{flags:?}");
        let json = parse_json(&text);
        assert_eq!(json.get("schema_version").number(), 3, "{flags:?}");
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(
            diagnostic.get("code").string(),
            "E_CLI_CONFLICT",
            "{flags:?}"
        );
        assert_eq!(
            diagnostic.get("details").get("flag").string(),
            flag,
            "{flags:?}"
        );
        assert_eq!(
            diagnostic.get("details").get("conflicts_with").string(),
            other,
            "{flags:?}"
        );
    }

    // --explain без JSON-режима: E_CLI_USAGE (код 2, текст в stderr).
    for args in [vec!["--explain"], vec!["--diagnostics=text", "--explain"]] {
        let out = run(&args, &dir);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}: stdout не пуст");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--explain") && stderr.contains("JSON-режиме"),
            "{args:?}: {stderr}"
        );
    }

    // Отсутствие файла допустимо (каталог).
    let out = run(&["--diagnostics=json", "--explain"], &dir);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        parse_json(&String::from_utf8(out.stdout).unwrap())
            .get("scope")
            .string(),
        "catalog"
    );

    // --no-inline/--no-vec/--vec-reduce без файла конфликтуют (conflicts_with: input).
    for flag in ["--no-inline", "--no-vec", "--vec-reduce"] {
        let out = run(&["--llm", "--explain", flag], &dir);
        assert_eq!(out.status.code(), Some(2), "{flag}");
        assert!(out.stderr.is_empty(), "{flag}: stderr не пуст");
        let json = parse_json(&String::from_utf8(out.stdout).unwrap());
        let diagnostic = &json.get("diagnostics").array()[0];
        assert_eq!(diagnostic.get("code").string(), "E_CLI_CONFLICT", "{flag}");
        assert_eq!(diagnostic.get("details").get("flag").string(), "--explain");
        assert_eq!(
            diagnostic.get("details").get("conflicts_with").string(),
            "input",
            "{flag}"
        );
    }
    // С файлом те же флаги допустимы.
    for flag in ["--no-inline", "--no-vec", "--vec-reduce"] {
        let out = run(&["--llm", "--explain", path, flag], &dir);
        assert_eq!(out.status.code(), Some(0), "{flag}: {:?}", out.status);
        let json = parse_json(&String::from_utf8(out.stdout).unwrap());
        assert_eq!(json.get("status").string(), "ok");
        let options = json.get("options");
        match flag {
            "--no-inline" => assert!(!options.get("inline").bool()),
            "--no-vec" => assert!(!options.get("vectorize").bool()),
            _ => assert!(options.get("vec_reduce").bool()),
        }
    }

    // Справка.
    let help = run(&["-h"], &dir);
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8(help.stdout).unwrap();
    assert!(
        help_text.contains("sandyc [<файл.sl>] --llm --explain"),
        "{help_text}"
    );
    assert!(help_text.contains("--explain"));

    // capabilities.explain == true в --dump-spec и --dump-capabilities.
    let spec_text = String::from_utf8(run(&["--dump-spec"], &repo()).stdout).unwrap();
    let spec = parse_json(&spec_text);
    assert_eq!(spec.get("spec_version").number(), 5);
    let capabilities = spec.get("capabilities");
    assert_eq!(capabilities.keys().len(), 19, "число полей capabilities");
    assert!(capabilities.get("explain").bool());
    assert!(capabilities.get("mcp").bool());
    assert!(capabilities.get("docs_ai").bool());
    let ai_commands = strings(spec.get("unsupported").get("ai_commands"));
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("--explain")),
        "ai_commands: {ai_commands:?}"
    );
    assert!(
        !ai_commands.iter().any(|cmd| cmd.starts_with("MCP")),
        "этап 52 реализовал MCP-сервер: {ai_commands:?}"
    );
    assert!(ai_commands.is_empty(), "{ai_commands:?}");
    let caps_out = run(&["--dump-capabilities"], &repo());
    assert_eq!(caps_out.status.code(), Some(0));
    let caps = parse_json(&String::from_utf8(caps_out.stdout).unwrap());
    assert!(caps.get("capabilities").get("explain").bool());
    assert_eq!(caps.get("capabilities"), capabilities);

    // --opt-report и отчёт сборки схемы 3 побайтово совпадают с эталоном
    // HEAD d7ee9bf (фикстура и относительный путь `prog.sl` одинаковы).
    let opt = run(&["prog.sl", "--llm", "--opt-report"], &dir);
    assert_eq!(opt.status.code(), Some(0));
    assert!(opt.stderr.is_empty());
    assert_eq!(
        sha256_hex(&opt.stdout),
        "f25dbe9c8840e112d3b34445ab305a1e201aa42d5be31e258c9de1e842b2e769",
        "--opt-report изменился относительно эталона d7ee9bf"
    );
    let report = run(&["prog.sl", "--llm", "--check"], &dir);
    assert_eq!(report.status.code(), Some(0));
    assert!(report.stderr.is_empty());
    assert_eq!(
        sha256_hex(&report.stdout),
        "09503ae156c398052dfeb05e54c479f13976ada6be9ea9b273d77a3a7cc0477d",
        "отчёт сборки схемы 3 изменился относительно эталона d7ee9bf"
    );
}

// ---------- 8. target_forms совпадают с .asm ----------

fn asm_mnemonics(form: &str) -> &'static [&'static str] {
    match form {
        "avx.load_pd" | "avx.load_ps" => &["vmovups", "vmovupd", "vmovaps", "vmovapd"],
        "avx.store_pd" | "avx.store_ps" => &["vmovups", "vmovupd", "vmovaps", "vmovapd"],
        "avx.broadcast_sd" => &["vbroadcastsd", "vxorpd", "vinsertf128", "vpermilpd"],
        "avx.broadcast_ss" => &["vbroadcastss", "vxorps", "vinsertf128", "vpermilps"],
        "avx.add_pd" => &["vaddpd"],
        "avx.add_ps" => &["vaddps"],
        "avx.sub_pd" => &["vsubpd"],
        "avx.sub_ps" => &["vsubps"],
        "avx.mul_pd" => &["vmulpd"],
        "avx.mul_ps" => &["vmulps"],
        "avx.div_pd" => &["vdivpd"],
        "avx.div_ps" => &["vdivps"],
        "avx.max_pd" => &["vmaxpd"],
        "avx.max_ps" => &["vmaxps"],
        "avx.min_pd" => &["vminpd"],
        "avx.min_ps" => &["vminps"],
        "avx.and_pd" => &["vandpd"],
        "avx.and_ps" => &["vandps"],
        "avx.or_pd" => &["vorpd"],
        "avx.or_ps" => &["vorps"],
        "avx.xor_pd" => &["vxorpd"],
        "avx.xor_ps" => &["vxorps"],
        "avx.all_ones_pd" => &["vcmppd"],
        "avx.all_ones_ps" => &["vcmpps"],
        "avx.cmp_eq_pd" | "avx.cmp_ne_pd" | "avx.cmp_lt_pd" | "avx.cmp_le_pd" | "avx.cmp_gt_pd"
        | "avx.cmp_ge_pd" => &["vcmppd"],
        "avx.cmp_eq_ps" | "avx.cmp_ne_ps" | "avx.cmp_lt_ps" | "avx.cmp_le_ps" | "avx.cmp_gt_ps"
        | "avx.cmp_ge_ps" => &["vcmpps"],
        "avx.blendv_pd" => &["vblendvpd"],
        "avx.blendv_ps" => &["vblendvps"],
        "avx.hadd_pd" => &["vhaddpd"],
        "avx.hadd_ps" => &["vhaddps"],
        "avx.reduce_add_pd" => &["vextractf128", "vhaddpd", "vaddpd"],
        "avx.reduce_add_ps" => &["vextractf128", "vhaddps", "vaddps"],
        "avx.movemask_pd" => &["vmovmskpd"],
        "avx.movemask_ps" => &["vmovmskps"],
        "avx.extract_f128_hi" => &["vextractf128"],
        "avx.sqrt_pd" => &["vsqrtpd"],
        "avx.sqrt_ps" => &["vsqrtps"],
        "avx.rsqrt_ps" => &["vrsqrtps"],
        other => panic!("нет маппинга target_form `{other}` на инструкцию .asm"),
    }
}

fn asm_has_instruction(asm: &str, mnemonic: &str) -> bool {
    asm.lines().any(|line| {
        let code = line.split(';').next().unwrap_or("").trim();
        code.split_whitespace().next() == Some(mnemonic)
    })
}

fn asm_has_fused_memory_operand(asm: &str) -> bool {
    asm.lines().any(|line| {
        let code = line.split(';').next().unwrap_or("").trim();
        code.starts_with('v') && code.contains('[')
    })
}

#[test]
fn explain_matches_lowering() {
    let dir = workdir("lowering");
    let cases: [(&str, &str, &[&str]); 3] = [
        ("elem.sl", ELEM_XY_F64, &[]),
        ("masked.sl", MASKED, &[]),
        ("reduction.sl", REDUCTION, &["--vec-reduce"]),
    ];
    for (file, src, extra) in cases {
        let name = write(&dir, file, src);
        let (_, json) = explain_ok(&dir, &name, extra);
        let candidates = json.get("candidates").array();
        assert_eq!(candidates.len(), 1, "{file}");
        let candidate = &candidates[0];
        assert_eq!(candidate.get("status").string(), "applied", "{file}");
        let forms = strings(candidate.get("target_forms"));
        assert!(!forms.is_empty(), "{file}: пустые target_forms");

        let stem = file.trim_end_matches(".sl");
        let asm_name = format!("{stem}.asm");
        let _ = std::fs::remove_file(dir.join(&asm_name));
        let mut args = vec![name.as_str(), "-S"];
        args.extend_from_slice(extra);
        let out = run(&args, &dir);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{file}: -S: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let asm = std::fs::read_to_string(dir.join(&asm_name))
            .unwrap_or_else(|_| panic!("{file}: нет {asm_name}"));
        for form in &forms {
            let mnemonics = asm_mnemonics(form);
            let found = mnemonics
                .iter()
                .any(|mnemonic| asm_has_instruction(&asm, mnemonic));
            let fused = form.starts_with("avx.load_") && asm_has_fused_memory_operand(&asm);
            assert!(
                found || fused,
                "{file}: target_form `{form}` не встречается в .asm как инструкция ({mnemonics:?})"
            );
        }
    }
}

// ---------- 9. документация, SPEC и смоук CI ----------

#[test]
fn explain_docs_and_spec() {
    let spec = read("SPEC.md");
    assert!(spec.contains("### 9.3. Причины автовекторизации"));
    assert!(
        spec.contains("### 10.6. Объяснение оптимизаций"),
        "SPEC.md: нет §10.6"
    );
    let section = spec
        .split("### 10.6. Объяснение оптимизаций")
        .nth(1)
        .expect("§10.6");
    let section = section.split("\n---").next().unwrap_or(section);
    for needle in [
        "schema_version: 1",
        "kind: \"explain\"",
        "scope: \"catalog\"",
        "scope: \"file\"",
        "options",
        "summary",
        "candidates",
        "passes",
        "passes_applied",
        "affected",
        "target_forms",
        "estimated_speedup",
        "proven_independent",
        "not_applicable",
        "may_alias",
        "not_evaluated",
        "explain_requires_json_mode",
    ] {
        assert!(section.contains(needle), "SPEC.md §10.6: нет `{needle}`");
    }
    for id in OPT_IDS {
        assert!(section.contains(id), "SPEC.md §10.6: нет вида {id}");
    }
    for (reason, _) in REASONS {
        assert!(
            section.contains(reason),
            "SPEC.md §10.6: нет причины {reason}"
        );
    }
    for code in CONSTRAINTS {
        assert!(
            section.contains(code),
            "SPEC.md §10.6: нет ограничения {code}"
        );
    }
    // §9.3: ссылка на --explain и таблица «причина → alias/constraints/target_forms».
    let reason_section = spec
        .split("### 9.3. Причины автовекторизации")
        .nth(1)
        .unwrap()
        .split("## 10. CLI")
        .next()
        .unwrap();
    assert!(
        reason_section.contains("--llm --explain"),
        "§9.3 без ссылки на --explain"
    );
    for needle in ["`alias`", "`constraints`", "`target_forms`"] {
        assert!(reason_section.contains(needle), "§9.3: нет {needle}");
    }
    for (reason, _) in REASONS {
        assert!(
            reason_section.contains(reason),
            "§9.3: нет причины {reason}"
        );
    }
    assert!(spec.contains("capabilities.explain"));

    for doc in ["README.md", "STATUS.md", "docs/ci.md", "docs/results.md"] {
        let text = read(doc);
        assert!(text.contains("--explain"), "{doc}: нет `--explain`");
    }
    assert!(read("README.md").contains("--llm --explain"));
    assert!(read("STATUS.md").contains("--llm --explain"));

    let ci = read("scripts/ci.sh");
    assert!(
        ci.contains("Объяснение оптимизаций"),
        "ci.sh: нет шага объяснения"
    );
    assert!(ci.contains("explain-src"), "ci.sh: нет explain-src");
    assert!(
        ci.contains("--llm --explain"),
        "ci.sh: нет вызова --llm --explain"
    );
    assert!(
        ci.contains("\"explain\""),
        "ci.sh: нет проверки kind=explain"
    );
    let ci_doc = read("docs/ci.md");
    assert!(
        ci_doc.contains("Объяснение оптимизаций"),
        "docs/ci.md: нет строки шага"
    );
}

// ---------- 10. закрытие этапа в документации ----------

#[test]
fn stage_closed_in_docs() {
    let plan = read("docs/plans/stage-51.md");
    assert!(plan.contains("Статус: **завершён"), "stage-51.md: статус");
    assert!(plan.contains("E51-05"), "stage-51.md: нет E51-05");
    assert!(plan.contains("Результат этапа"), "stage-51.md: нет итога");
    assert!(plan.contains("A46-06"), "stage-51.md: нет A46-06");
    assert!(
        !plan.contains("Не начат."),
        "stage-51.md: осталась заглушка"
    );

    let plans = read("docs/plans/README.md");
    let line = plans
        .lines()
        .find(|line| line.contains("[51](stage-51.md)"))
        .expect("docs/plans/README.md: нет строки 51");
    assert!(line.contains("Завершён 26.12.2026"), "{line}");
    assert!(line.contains("539 тестов"), "{line}");

    let roadmap = read("docs/plans/ROADMAP-AI.md");
    assert!(
        roadmap.contains("Первый следующий этап: **54** (эргономика разработки"),
        "ROADMAP-AI: следующий этап не 54"
    );
    assert!(
        !roadmap.contains("Первый следующий этап: **52**"),
        "ROADMAP-AI: остался следующий этап 52"
    );
    assert!(
        roadmap.contains("этап 51 завершён"),
        "ROADMAP-AI: статус этапа 51"
    );
    let stage51 = roadmap
        .split("### Этап 51. Объяснимость оптимизаций")
        .nth(1)
        .expect("ROADMAP-AI: нет раздела этапа 51")
        .split("### Этап 52.")
        .next()
        .unwrap();
    assert!(
        stage51.contains("(завершён 26.12.2026"),
        "ROADMAP-AI: план этапа 51 не помечен завершённым"
    );
    assert!(
        !stage51.contains("- [ ]"),
        "ROADMAP-AI: в этапе 51 остались незакрытые пункты"
    );
    assert!(
        stage51.contains("38 099") && stage51.contains("b235aa4b"),
        "ROADMAP-AI: нет чисел --dump-spec"
    );

    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 51 — завершён 26.12.2026"),
        "docs/results.md: нет итогового раздела этапа 51"
    );
    assert!(
        results.contains("b235aa4b4fa15b106a5295cccc8a85434711cb8fcb456c8f7be0a065656049cc"),
        "docs/results.md: нет sha --dump-spec"
    );
    assert!(results.contains("A46-06"), "docs/results.md: нет A46-06");

    let status = read("STATUS.md");
    let tests_facts = status
        .split("<!-- status:facts:begin -->")
        .nth(1)
        .and_then(|rest| rest.split("<!-- status:facts:end -->").next())
        .expect("STATUS.md: нет блока facts");
    let tests_count = tests_facts
        .lines()
        .find_map(|line| line.strip_prefix("- tests: "))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("STATUS.md: нет строки `- tests:` в блоке facts");

    let ci = read("docs/ci.md");
    assert!(
        ci.contains("этап 53 завершён"),
        "docs/ci.md: нет статуса завершения этапа 53"
    );
    assert!(
        ci.contains(&format!("**{tests_count} тест")),
        "docs/ci.md: счётчик тестов не совпадает со STATUS.md facts ({tests_count})"
    );
    assert!(status.contains("A46-06"), "STATUS.md: нет A46-06");
    assert!(
        status.contains("Этап 51 завершён"),
        "STATUS.md: нет закрытия этапа 51"
    );

    let docs = read("docs/README.md");
    assert!(
        docs.contains("этапы 46–53 завершены"),
        "docs/README.md: нет статуса этапов 46–53"
    );

    let readme = read("README.md");
    assert!(
        readme.contains("Этап 51 завершён"),
        "README.md: нет закрытия"
    );
    assert!(readme.contains("591 тестами"), "README.md: счётчик");
}
