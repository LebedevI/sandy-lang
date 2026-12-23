//! Этап 43, пункт 4: смысловые категории причин векторизации, точный span
//! операции/выражения внутри цикла, новые коды «не реализовано». Этап 44
//! перевёл отчёт и манифест на схему 2 (schema_version/spec_version = 2) без
//! изменения полей заметок `optimizations`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

#[derive(Clone, Debug, PartialEq, Eq)]
enum Field {
    Text(String),
    Span(u64, u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Note {
    function: String,
    span: Field,
    loop_span: Field,
    pass: String,
    status: String,
    reason: String,
    category: String,
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s43diag_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Scan<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scan<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }
    fn expect(&mut self, byte: u8) {
        self.skip_ws();
        assert_eq!(
            self.peek(),
            Some(byte),
            "ожидался {:?} на {}",
            byte as char,
            self.pos
        );
        self.pos += 1;
    }
    fn string(&mut self) -> String {
        self.expect(b'"');
        let mut out = String::new();
        loop {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return out,
                b'\\' => {
                    let e = self.bytes[self.pos];
                    self.pos += 1;
                    out.push(match e {
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        other => other as char,
                    });
                }
                other => out.push(other as char),
            }
        }
    }
    fn number(&mut self) -> u64 {
        self.skip_ws();
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .unwrap()
            .parse()
            .unwrap()
    }
    fn span(&mut self) -> Field {
        self.expect(b'{');
        let mut line = None;
        let mut column = None;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                break;
            }
            let key = self.string();
            self.expect(b':');
            let value = self.number();
            match key.as_str() {
                "line" => line = Some(value),
                "column" => column = Some(value),
                other => panic!("неожиданное поле span: {other}"),
            }
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            }
        }
        Field::Span(line.unwrap(), column.unwrap())
    }
    fn notes(&mut self) -> Vec<Note> {
        let marker = "\"optimizations\":[";
        let found = std::str::from_utf8(&self.bytes[self.pos..])
            .unwrap()
            .find(marker)
            .expect("в отчёте нет optimizations");
        self.pos += found + marker.len();
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    return out;
                }
                Some(b'{') => {
                    self.pos += 1;
                    let mut fields = BTreeMap::new();
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                            break;
                        }
                        let key = self.string();
                        self.expect(b':');
                        self.skip_ws();
                        let value = if self.peek() == Some(b'"') {
                            Field::Text(self.string())
                        } else {
                            self.span()
                        };
                        fields.insert(key, value);
                        self.skip_ws();
                        if self.peek() == Some(b',') {
                            self.pos += 1;
                        }
                    }
                    let text = |key: &str| match fields.get(key) {
                        Some(Field::Text(v)) => v.clone(),
                        other => panic!("поле {key}: {other:?}"),
                    };
                    let span = fields.get("span").cloned().expect("span");
                    let loop_span = fields.get("loop_span").cloned().expect("loop_span");
                    out.push(Note {
                        function: text("function"),
                        span,
                        loop_span,
                        pass: text("pass"),
                        status: text("status"),
                        reason: text("reason"),
                        category: text("category"),
                    });
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    }
                }
                other => panic!("неожиданный символ в optimizations: {other:?}"),
            }
        }
    }
}

fn compile(dir: &Path, name: &str, source: &str, extra: &[&str]) -> (Output, Vec<Note>, String) {
    let file = dir.join(format!("{name}.sl"));
    std::fs::write(&file, source).unwrap();
    let mut args = vec![
        file.to_str().unwrap().to_string(),
        "--diagnostics=json".to_string(),
        "-S".to_string(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    let out = Command::new(BIN)
        .args(&args)
        .output()
        .expect("sandyc не запустился");
    assert!(
        out.stderr.is_empty(),
        "{name}: stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{name}: stdout: {text}");
    let notes = Scan::new(&text).notes();
    (out, notes, text)
}

fn assert_single(
    notes: &[Note],
    reason: &str,
    status: &str,
    category: &str,
    span: (u64, u64),
    loop_span: (u64, u64),
) {
    assert_eq!(notes.len(), 1, "ожидалась одна заметка: {notes:?}");
    let note = &notes[0];
    assert_eq!(note.function, "_start");
    assert_eq!(note.pass, "vectorize");
    assert_eq!(note.status, status, "status {reason}");
    assert_eq!(note.reason, reason);
    assert_eq!(note.category, category, "category {reason}");
    assert_eq!(note.span, Field::Span(span.0, span.1), "span {reason}");
    assert_eq!(
        note.loop_span,
        Field::Span(loop_span.0, loop_span.1),
        "loop_span {reason}"
    );
}

#[test]
fn categories_new_codes_and_exact_spans() {
    let dir = workdir("spans");

    // applied_elementwise: заметка применённого преобразования тоже указывает
    // на первую операцию тела, а не только на while.
    let applied_elementwise = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) (load.f64 x (i64.mul i 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (out, notes, _) = compile(&dir, "applied_elementwise", applied_elementwise, &[]);
    assert!(out.status.success());
    assert_single(
        &notes,
        "applied_elementwise",
        "applied",
        "applied",
        (5, 5),
        (4, 3),
    );

    // applied_masked: первая операция — let с загрузкой.
    let applied_masked = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (let (r f64) 0.0)
    (if (f64.gt v 0.0) (set r v))
    (store.f64 x (i64.mul i 8) r)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "applied_masked", applied_masked, &[]);
    assert_single(
        &notes,
        "applied_masked",
        "applied",
        "applied",
        (5, 5),
        (4, 3),
    );

    // applied_reduction: set аккумулятора внутри цикла.
    let applied_reduction = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(
        &dir,
        "applied_reduction",
        applied_reduction,
        &["--vec-reduce"],
    );
    assert_single(
        &notes,
        "applied_reduction",
        "applied",
        "applied",
        (6, 5),
        (5, 3),
    );

    // possible_alias (unsafe): span указывает на store внутри цикла.
    let possible_alias = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8)
      (load.f64 x (i64.mul (i64.sub i 1) 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "possible_alias", possible_alias, &[]);
    assert_single(
        &notes,
        "possible_alias",
        "rejected",
        "unsafe",
        (5, 5),
        (4, 3),
    );

    // conditional_store (unsafe): span указывает на store в ветви if.
    let conditional_store = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (if 1
      (store.f64 x (i64.mul i 8) 1.0))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "conditional_store", conditional_store, &[]);
    assert_single(
        &notes,
        "conditional_store",
        "rejected",
        "unsafe",
        (6, 7),
        (4, 3),
    );

    // conditional_load (unsafe): span указывает на спекулятивную load в ветви.
    let conditional_load = r#"(fn _start () void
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
"#;
    let (_, notes, _) = compile(&dir, "conditional_load", conditional_load, &[]);
    assert_single(
        &notes,
        "conditional_load",
        "rejected",
        "unsafe",
        (9, 23),
        (5, 3),
    );

    // external_accumulator (unsafe): span указывает на set внешней переменной.
    let external_accumulator = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.mul acc 2.0))
    (store.f64 y (i64.mul i 8) (load.f64 x (i64.mul i 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "external_accumulator", external_accumulator, &[]);
    assert_single(
        &notes,
        "external_accumulator",
        "rejected",
        "unsafe",
        (7, 5),
        (6, 3),
    );

    // float_reassociation_disabled (unsafe): span указывает на set редукции.
    let float_reassociation_disabled = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(
        &dir,
        "float_reassociation_disabled",
        float_reassociation_disabled,
        &[],
    );
    assert_single(
        &notes,
        "float_reassociation_disabled",
        "rejected",
        "unsafe",
        (6, 5),
        (5, 3),
    );

    // unsupported_loop_form (unsupported): span указывает на условие while.
    let unsupported_loop_form = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while
    (i64.le i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "unsupported_loop_form", unsupported_loop_form, &[]);
    assert_single(
        &notes,
        "unsupported_loop_form",
        "rejected",
        "unsupported",
        (5, 5),
        (4, 3),
    );

    // unsupported_expression (unsupported): span указывает на print.i64.
    let unsupported_expression = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (print.i64 i)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "unsupported_expression", unsupported_expression, &[]);
    assert_single(
        &notes,
        "unsupported_expression",
        "rejected",
        "unsupported",
        (6, 5),
        (4, 3),
    );

    // not_implemented_integer_elementwise (not_implemented): целочисленный
    // цикл по массивам распознан, но векторизация i64 ещё не реализована.
    let integer_loop = r#"(fn _start () void
  (let (a ptr) (alloc_aligned 256 64))
  (let (b ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.i64 b (i64.mul i 8)
      (i64.add (load.i64 a (i64.mul i 8)) 1))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "integer_loop", integer_loop, &[]);
    assert_single(
        &notes,
        "not_implemented_integer_elementwise",
        "rejected",
        "not_implemented",
        (6, 5),
        (5, 3),
    );

    // not_implemented_float_to_int (not_implemented): span указывает на
    // конверсию f64.to_i64 внутри значения store.
    let float_to_int = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8)
      (i64.to_f64 (f64.to_i64 (load.f64 x (i64.mul i 8)))))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (_, notes, _) = compile(&dir, "float_to_int", float_to_int, &[]);
    assert_single(
        &notes,
        "not_implemented_float_to_int",
        "rejected",
        "not_implemented",
        (7, 19),
        (5, 3),
    );
}

#[test]
fn json_report_shape_and_dump_spec_v2() {
    let dir = workdir("schema");
    // Сырой JSON (схема 2): поля optimizations не изменились этапом 44.
    let src = r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8)
      (load.f64 x (i64.mul (i64.sub i 1) 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    let (out, notes, text) = compile(&dir, "raw", src, &[]);
    assert!(out.status.success());
    assert_eq!(notes.len(), 1);
    assert!(text.starts_with("{\"schema_version\":3,"), "{text}");
    assert!(
        text.contains(
            "\"span\":{\"line\":5,\"column\":5},\"loop_span\":{\"line\":4,\"column\":3},\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"possible_alias\",\"category\":\"unsafe\""
        ),
        "порядок и состав полей заметки изменились без согласования схемы: {text}"
    );

    // --dump-spec: spec_version 3 и report_schema_version 3, причины — 10 старых
    // + 2 новых, категории перечислены явно (схема 3 — этап 47, отчёт — этап 49).
    let spec = Command::new(BIN)
        .arg("--dump-spec")
        .output()
        .expect("sandyc --dump-spec");
    assert!(spec.status.success());
    assert!(spec.stderr.is_empty());
    let text = String::from_utf8(spec.stdout).unwrap();
    assert!(
        text.starts_with("{\"spec_version\":3,\"report_schema_version\":3,"),
        "{text}"
    );
    assert!(
        text.contains(
            "\"optimization_categories\":[\"applied\",\"unsafe\",\"unsupported\",\"not_implemented\"]"
        ),
        "{text}"
    );
    let reasons_part = {
        let start =
            text.find("\"optimization_reasons\":[").unwrap() + "\"optimization_reasons\":[".len();
        let end = text[start..].find(']').unwrap() + start;
        &text[start..end]
    };
    let reasons: Vec<&str> = reasons_part
        .split(',')
        .map(|s| s.trim_matches('"'))
        .collect();
    assert_eq!(reasons.len(), 12, "{reasons:?}");
    for old in [
        "applied_elementwise",
        "applied_masked",
        "applied_reduction",
        "unsupported_loop_form",
        "unsupported_expression",
        "possible_alias",
        "conditional_store",
        "conditional_load",
        "external_accumulator",
        "float_reassociation_disabled",
    ] {
        assert!(
            reasons.contains(&old),
            "потерян стабильный код {old}: {reasons:?}"
        );
    }
    for new in [
        "not_implemented_integer_elementwise",
        "not_implemented_float_to_int",
    ] {
        assert!(reasons.contains(&new), "нет нового кода {new}: {reasons:?}");
    }
}

/// Этап 43, пункт 5: за время этапа набор применённых преобразований не
/// расширялся — ровно три `applied_*` (elementwise/masked/reduction над
/// f64/f32), остальные девять кодов — только отказы; новые коды этапа 43
/// (`conditional_load`, `not_implemented_*`) не являются новыми
/// преобразованиями. Реестр заморожен, чтобы новое преобразование нельзя было
/// добавить без отдельного этапа и приёмки.
#[test]
fn point5_no_new_vectorization_kinds() {
    use sandyc::vectorize::{OptimizationCategory, OptimizationReason};

    let applied: Vec<&str> = OptimizationReason::ALL
        .iter()
        .filter(|reason| reason.category() == OptimizationCategory::Applied)
        .map(|reason| reason.as_str())
        .collect();
    assert_eq!(
        applied,
        vec!["applied_elementwise", "applied_masked", "applied_reduction"]
    );
    assert_eq!(OptimizationReason::ALL.len(), 12);
    let count = |category: OptimizationCategory| {
        OptimizationReason::ALL
            .iter()
            .filter(|reason| reason.category() == category)
            .count()
    };
    assert_eq!(count(OptimizationCategory::Applied), 3);
    assert_eq!(count(OptimizationCategory::Unsafe), 5);
    assert_eq!(count(OptimizationCategory::Unsupported), 2);
    assert_eq!(count(OptimizationCategory::NotImplemented), 2);
    for reason in OptimizationReason::ALL {
        if reason.as_str().starts_with("not_implemented_") {
            assert_eq!(reason.category(), OptimizationCategory::NotImplemented);
            assert_ne!(reason.category(), OptimizationCategory::Applied);
        }
    }
}
