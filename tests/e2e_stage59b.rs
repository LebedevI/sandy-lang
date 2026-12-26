//! Этап 59б (E59-02): ADR-001 по семантике `vec8f`/`vec4d` на 128-битном
//! target и переносимые операции слоя 1 `vec.add`/`vec.mul`/`vec.load`/
//! `vec.store`/`vec.splat`.
//!
//! Проверяет: семантику на всех четырёх типах векторов (натив == `slref`),
//! переполнение `vec4i` и невыровненные `vec.load`/`vec.store`, границы под
//! `--bounds-check`, диагностику типа/арности/опечаток, переносимость IR
//! (операция остаётся `vec.*`, а не `avx.*`), `--dump-spec` схемы 4 с
//! параметрическими сигнатурами, `context`/справку, покрытие `slgen`/`sldiff`
//! и запись ADR/документов этапа.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::ast::Ty;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const SLGEN: &str = env!("CARGO_BIN_EXE_slgen");
const SLREF: &str = env!("CARGO_BIN_EXE_slref");
const SLDIFF: &str = env!("CARGO_BIN_EXE_sldiff");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo().join(rel)).unwrap_or_else(|err| panic!("не читается {rel}: {err}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s59b_{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, src).unwrap();
    path
}

fn run(bin: &str, args: &[&str], cwd: &Path) -> Output {
    Command::new(bin)
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("{bin} не запустился: {err}"))
}

/// Скомпилировать `.sl` в ELF во временном каталоге и исполнить.
fn compile_and_run(
    dir: &Path,
    stem: &str,
    src: &str,
    extra: &[&str],
) -> (std::process::ExitStatus, String, String) {
    let path = write(dir, &format!("{stem}.sl"), src);
    let bin = dir.join(stem);
    let mut args: Vec<&str> = extra.to_vec();
    let path_s = path.to_str().unwrap();
    let bin_s = bin.to_str().unwrap();
    args.push(path_s);
    args.push("-o");
    args.push(bin_s);
    let out = run(BIN, &args, dir);
    assert!(
        out.status.success(),
        "{stem}: компиляция упала: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let exec = Command::new(&bin).current_dir(dir).output().unwrap();
    (
        exec.status,
        String::from_utf8_lossy(&exec.stdout).into_owned(),
        String::from_utf8_lossy(&exec.stderr).into_owned(),
    )
}

/// Ответ эталонной модели `slref` (stdout + код возврата).
fn model_run(dir: &Path, path: &Path) -> (Option<i32>, String) {
    let out = run(SLREF, &[path.to_str().unwrap()], dir);
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

const VEC_ALL: &str = "(fn _start () void
  (let (p ptr) (alloc_aligned 512 64))
  (let (ia vec4i) (vec.splat 7))
  (let (ib vec4i) (vec.splat 6))
  (vec.store p 0 (vec.mul ia ib))
  (print.i64 (load.i64 p 0))
  (let (va vec8f) (vec.splat (f64.to_f32 2.5)))
  (let (vb vec8f) (vec.splat (f64.to_f32 4.0)))
  (vec.store p 32 (vec.add va vb))
  (let (vc vec8f) (vec.load p 32))
  (vec.store p 32 (vec.mul vc vb))
  (print.f64 (f32.to_f64 (load.f32 p 32)))
  (print.f64 (f32.to_f64 (load.f32 p 60)))
  (let (da vec4d) (vec.splat 1.25))
  (let (db vec4d) (vec.splat 8.0))
  (vec.store p 64 (vec.mul (vec.add da db) db))
  (print.f64 (load.f64 p 64))
  (print.f64 (load.f64 p 88))
  (let (fa vec4f) (vec.splat (f64.to_f32 1.5)))
  (let (fb vec4f) (vec.splat (f64.to_f32 2.0)))
  (vec.store p 128 (vec.mul fa fb))
  (print.f64 (f32.to_f64 (load.f32 p 140)))
  (sys.exit 42))
";

#[test]
fn vec_ops_run_native_and_match_model() {
    let dir = workdir("all");
    let path = write(&dir, "all.sl", VEC_ALL);
    let (status, stdout, stderr) = compile_and_run(&dir, "all", VEC_ALL, &[]);
    assert_eq!(status.code(), Some(42), "stderr: {stderr}");
    assert!(stderr.is_empty());
    let (model_code, model_stdout) = model_run(&dir, &path);
    assert_eq!(model_code, Some(42));
    assert_eq!(
        stdout, model_stdout,
        "нативный stdout разошёлся с моделью\n{stdout}"
    );
    assert!(
        stdout.contains("180388626474"),
        "vec4i: 42 в двух младших ланках: {stdout}"
    ); // 42 + 42·2^32
    assert!(stdout.contains("26.000000000000000"), "vec8f: {stdout}");
    assert!(stdout.contains("74.000000000000000"), "vec4d: {stdout}");
    assert!(stdout.contains("3.000000000000000"), "vec4f: {stdout}");
}

#[test]
fn vec_ops_wrapping_and_unaligned() {
    let dir = workdir("wrap");
    let src = "(fn _start () void
  (let (p ptr) (alloc_aligned 256 64))
  ; vec4i: 2^30 * 4 = 4*2^30 -> переполнение по модулю 2^32 = 0
  (let (a vec4i) (vec.splat 1073741824))
  (let (b vec4i) (vec.splat 4))
  (vec.store p 0 (vec.mul a b))
  (print.hex64 (load.i64 p 0))
  ; -1 + 2 = 1 в каждой ланке
  (vec.store p 16 (vec.add (vec.splat -1) (vec.splat 2)))
  (print.hex64 (load.i64 p 16))
  ; невыровненные vec.store/vec.load (смещение 8)
  (let (v vec4f) (vec.splat (f64.to_f32 1.5)))
  (vec.store p 8 v)
  (let (w vec4f) (vec.load p 8))
  (vec.store p 24 w)
  (print.f64 (f32.to_f64 (load.f32 p 24)))
  (print.f64 (f32.to_f64 (load.f32 p 36)))
  ; vec4d по смещению 8 (32 байта с 8..40)
  (let (d vec4d) (vec.splat 2.5))
  (vec.store p 8 d)
  (print.f64 (load.f64 p 8))
  (print.f64 (load.f64 p 32))
  (sys.exit 42))";
    let path = write(&dir, "wrap.sl", src);
    let (status, stdout, stderr) = compile_and_run(&dir, "wrap", src, &[]);
    assert_eq!(status.code(), Some(42), "stderr: {stderr}");
    let (model_code, model_stdout) = model_run(&dir, &path);
    assert_eq!(model_code, Some(42));
    assert_eq!(stdout, model_stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "0x0000000000000000", "wrapping mul: {stdout}");
    assert_eq!(lines[1], "0x0000000100000001", "wrapping add: {stdout}");
    assert_eq!(lines[2], "1.500000000000000");
    assert_eq!(lines[3], "1.500000000000000");
    assert_eq!(lines[4], "2.500000000000000");
    assert_eq!(lines[5], "2.500000000000000");
}

#[test]
fn vec_ops_bounds_check_guards_load_and_store() {
    let dir = workdir("bounds");
    let ok_src = "(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec8f) (vec.splat (i64.to_f32 3)))
  (vec.store p 32 v)
  (let (w vec8f) (vec.load p 32))
  (vec.store p 0 w)
  (let (q ptr) (alloc_aligned 64 64))
  (let (x vec4i) (vec.load q 48))
  (vec.store q 0 x)
  (sys.exit 42))";
    let (status, _, stderr) = compile_and_run(&dir, "ok", ok_src, &["--bounds-check"]);
    assert_eq!(status.code(), Some(42), "stderr: {stderr}");

    // vec.load за конец буфера (64 Б, смещение 4096) -> PANIC 101.
    let oob_load = "(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec4f) (vec.load p 4096))
  (sys.exit (i64.add 0 0)))";
    let (status, _, stderr) = compile_and_run(&dir, "oob_load", oob_load, &["--bounds-check"]);
    assert_eq!(status.code(), Some(101), "vec.load OOB: stderr={stderr}");
    assert!(stderr.contains("PANIC"), "stderr: {stderr}");
    assert!(
        stderr.contains("memory out-of-bounds access"),
        "stderr: {stderr}"
    );

    // vec.store за конец буфера -> PANIC 101.
    let oob_store = "(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec8f) (vec.splat (i64.to_f32 1)))
  (vec.store p 4096 v)
  (sys.exit 0))";
    let (status, _, stderr) = compile_and_run(&dir, "oob_store", oob_store, &["--bounds-check"]);
    assert_eq!(status.code(), Some(101), "vec.store OOB: stderr={stderr}");
    assert!(
        stderr.contains("memory out-of-bounds access"),
        "stderr: {stderr}"
    );
}

fn check_json(dir: &Path, stem: &str, src: &str) -> String {
    let path = write(dir, &format!("{stem}.sl"), src);
    let out = run(BIN, &["--llm", "--check", path.to_str().unwrap()], dir);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{stem}: ожидалась ошибка sema, stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn vec_ops_type_diagnostics_and_hints() {
    let dir = workdir("diag");

    // vec.add на скалярах: тип не векторный, код SEMA_TYPE_MISMATCH с деталями.
    let text = check_json(
        &dir,
        "scalar",
        "(fn _start () void\n  (let (x i64) (vec.add 1 2))\n  (sys.exit 0))",
    );
    assert!(text.contains("\"code\":\"E_SEMA_TYPE_MISMATCH\""), "{text}");
    assert!(text.contains("\"operation\":\"vec.add\""), "{text}");
    assert!(text.contains("vec4i|vec4f|vec8f|vec4d"), "{text}");

    // vec.load без контекста типа: actual unknown.
    let text = check_json(
        &dir,
        "load_ctx",
        "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (vec.load p 0)\n  (sys.exit 0))",
    );
    assert!(text.contains("\"code\":\"E_SEMA_TYPE_MISMATCH\""), "{text}");
    assert!(text.contains("\"operation\":\"vec.load\""), "{text}");
    assert!(text.contains("\"actual\":\"unknown\""), "{text}");

    // vec.splat f32 без контекста: неоднозначен vec4f/vec8f.
    let text = check_json(
        &dir,
        "splat_ctx",
        "(fn _start () void\n  (vec.splat (i64.to_f32 1))\n  (sys.exit 0))",
    );
    assert!(text.contains("\"operation\":\"vec.splat\""), "{text}");
    assert!(text.contains("vec4f|vec8f"), "{text}");

    // Разные типы операндов vec.mul: ожидался vec8f.
    let text = check_json(
        &dir,
        "mixed",
        "(fn _start () void\n  (let (a vec8f) (vec.splat (i64.to_f32 1)))\n  (let (b vec4f) (vec.splat (i64.to_f32 2)))\n  (let (c vec8f) (vec.mul a b))\n  (sys.exit 0))",
    );
    assert!(text.contains("\"argument\":\"2\""), "{text}");
    assert!(text.contains("\"expected\":\"vec8f\""), "{text}");
    assert!(text.contains("\"actual\":\"vec4f\""), "{text}");

    // Арность vec.add.
    let text = check_json(
        &dir,
        "arity",
        "(fn _start () void\n  (let (a vec4i) (vec.splat 1))\n  (let (c vec4i) (vec.add a))\n  (sys.exit 0))",
    );
    assert!(
        text.contains("\"code\":\"E_SEMA_ARITY_MISMATCH\""),
        "{text}"
    );
    assert!(text.contains("\"expected\":\"2\""), "{text}");

    // Опечатка vec.ad -> did_you_mean vec.add.
    let text = check_json(
        &dir,
        "typo",
        "(fn _start () void\n  (let (a vec4i) (vec.splat 1))\n  (let (c vec4i) (vec.ad a a))\n  (sys.exit 0))",
    );
    assert!(
        text.contains("\"code\":\"E_SEMA_UNKNOWN_OPERATION\""),
        "{text}"
    );
    assert!(text.contains("\"did_you_mean\":\"vec.add\""), "{text}");
}

#[test]
fn vec_ops_ir_stays_portable_and_lowers_to_arch() {
    let src = VEC_ALL;
    let tokens = sandyc::lexer::tokenize(src).expect("лексер");
    let prog = sandyc::parser::parse(&tokens).expect("парсер");
    sandyc::sema::check(&prog).expect("sema");
    let module = sandyc::ir::build(&prog).expect("IR");
    sandyc::ir::verify(&module, sandyc::target::active()).expect("verify IR");
    let dump = sandyc::ir::dump(&module);
    for op in ["vec.add", "vec.mul", "vec.load", "vec.store", "vec.splat"] {
        assert!(
            dump.contains(op),
            "в IR пропала переносимая операция {op}:\n{dump}"
        );
    }
    for arch in ["avx.add_ps", "sse.add_epi32", "vmovups"] {
        assert!(
            !dump.contains(arch),
            "IR не должен содержать архитектурную форму {arch}:\n{dump}"
        );
    }

    // Нижний уровень (x86_64, Sandy Bridge) — понижение в sse/avx есть в .asm.
    let dir = workdir("ir");
    let path = write(&dir, "all.sl", src);
    let out = run(BIN, &[path.to_str().unwrap(), "-S"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let asm = fs::read_to_string(dir.join("all.asm")).unwrap();
    for needle in [
        "vaddps",
        "vmulps",
        "vmovups",
        "vbroadcastss",
        "vpmulld",
        "vpshufd",
        "vmovdqu",
    ] {
        assert!(asm.contains(needle), "в .asm нет {needle}:\n{asm}");
    }
    assert!(
        !asm.contains("(vec.add"),
        "комментарий vec.* не должен протекать в asm: {asm}"
    );
}

#[test]
fn dump_spec_schema4_lists_parametric_vec_ops() {
    let dir = workdir("spec");
    let out = run(BIN, &["--dump-spec"], &dir);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        text.starts_with("{\"spec_version\":4,\"report_schema_version\":3,"),
        "{}",
        &text[..80]
    );
    let spec = sandyc::spec::dump();
    assert_eq!(spec.trim_end(), text.trim_end());
    let json = parse_json(&text);
    assert_eq!(json.get("operations").array().len(), 176);
    for (name, params, result) in [
        ("vec.add", vec!["T", "T"], "T"),
        ("vec.mul", vec!["T", "T"], "T"),
        ("vec.load", vec!["ptr", "i64"], "T"),
        ("vec.store", vec!["ptr", "i64", "T"], "void"),
        ("vec.splat", vec!["elem(T)"], "T"),
    ] {
        let entry = json
            .get("operations")
            .array()
            .into_iter()
            .find(|op| op.get("name").string() == name)
            .unwrap_or_else(|| panic!("нет операции {name}"));
        assert_eq!(entry.get("params").strings(), params, "{name} params");
        assert_eq!(entry.get("result").string(), result, "{name} result");
        assert_eq!(entry.get("category").string(), "vector", "{name} category");
        assert_eq!(entry.get("type_parameter").string(), "T");
        assert_eq!(
            entry.get("type_arguments").strings(),
            vec!["vec4i", "vec4f", "vec8f", "vec4d"],
            "{name} type_arguments"
        );
    }
    // --llm --dump-spec побайтово равен обычному.
    let llm = run(BIN, &["--llm", "--dump-spec"], &dir);
    assert_eq!(llm.stdout, out.stdout);
    // Стабильный help говорит spec_version 4.
    let help = run(BIN, &["-h"], &dir);
    assert!(String::from_utf8_lossy(&help.stdout).contains("spec_version 4"));
}

#[test]
fn context_and_capabilities_reflect_vec_ops() {
    let dir = workdir("ctx");
    let out = run(
        BIN,
        &["--llm", "--context", "--token-budget", "200000"],
        &dir,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    for name in ["vec.add", "vec.mul", "vec.load", "vec.store", "vec.splat"] {
        assert!(
            text.contains(&format!("\"name\":\"{name}\"")),
            "нет {name} в context"
        );
    }
    assert!(
        text.contains("vec.splat"),
        "пример должен использовать переносимые vec.*"
    );
    assert!(
        text.contains("\"spec_version\":4"),
        "context несёт spec_version 4"
    );
    let cap = run(BIN, &["--dump-capabilities"], &dir);
    let cap_text = String::from_utf8(cap.stdout).unwrap();
    assert!(cap_text.contains("\"spec_version\":4"), "{cap_text}");
}

#[test]
fn model_eval_vec_ops_by_type() {
    use sandyc::interp::Value;
    use sandyc::simd::{SimdError, eval, eval_vec};

    let add = eval_vec(
        "vec.add",
        Ty::Vec4i,
        &[Value::Vec4i([1, -1, 2, 3]), Value::Vec4i([4, 1, 2, 3])],
    )
    .unwrap();
    assert_eq!(add, Value::Vec4i([5, 0, 4, 6]));
    // Переполнение по модулю 2^32, как vpmulld.
    let mul = eval_vec(
        "vec.mul",
        Ty::Vec4i,
        &[Value::Vec4i([1 << 30, 0, 0, 0]), Value::Vec4i([4, 1, 1, 1])],
    )
    .unwrap();
    assert_eq!(mul, Value::Vec4i([0, 0, 0, 0]));

    let splat8 = eval_vec("vec.splat", Ty::Vec8f, &[Value::F32(1.5)]).unwrap();
    assert_eq!(splat8, Value::Vec8f([1.5; 8]));
    let splat4 = eval_vec("vec.splat", Ty::Vec4f, &[Value::F32(1.5)]).unwrap();
    assert_eq!(splat4, Value::Vec4f([1.5; 4]));
    let splat_d = eval_vec("vec.splat", Ty::Vec4d, &[Value::F64(2.5)]).unwrap();
    assert_eq!(splat_d, Value::Vec4d([2.5; 4]));
    let splat_i = eval_vec("vec.splat", Ty::Vec4i, &[Value::I64((1i64 << 32) + 7)]).unwrap();
    assert_eq!(
        splat_i,
        Value::Vec4i([7; 4]),
        "старшие 32 бита отбрасываются"
    );

    // Обобщённый вход по типу значений; f32-splat без типа неоднозначен.
    assert_eq!(
        eval("vec.add", &[Value::Vec4d([1.0; 4]), Value::Vec4d([2.0; 4])]).unwrap(),
        Value::Vec4d([3.0; 4])
    );
    assert!(matches!(
        eval("vec.splat", &[Value::F32(1.0)]),
        Err(SimdError::Unsupported(_))
    ));
    assert!(matches!(
        eval_vec("vec.load", Ty::Vec8f, &[]),
        Err(SimdError::Unsupported(_))
    ));
}

#[test]
fn slgen_level4_covers_vec_ops_and_matches_model() {
    let dir = workdir("slgen");
    let mut with_vec = Vec::new();
    for seed in 1..=16u64 {
        let out = run(SLGEN, &["--seed", &seed.to_string(), "--level", "4"], &dir);
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        if text.contains("vec.") {
            with_vec.push((seed, text));
        }
    }
    assert!(
        with_vec.len() >= 3,
        "генератор L4 почти не порождает vec.*: {}/16",
        with_vec.len()
    );
    for (seed, text) in with_vec.iter().take(3) {
        let path = write(&dir, &format!("g{seed}.sl"), text);
        let bin = dir.join(format!("g{seed}"));
        let out = run(
            BIN,
            &[path.to_str().unwrap(), "-o", bin.to_str().unwrap()],
            &dir,
        );
        assert!(
            out.status.success(),
            "seed {seed}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let native = Command::new(&bin).current_dir(&dir).output().unwrap();
        let model = run(SLREF, &[path.to_str().unwrap()], &dir);
        assert_eq!(
            native.status.code(),
            model.status.code(),
            "seed {seed}: код возврата"
        );
        assert_eq!(
            native.stdout, model.stdout,
            "seed {seed}: stdout разошёлся с моделью"
        );
    }
    // sldiff на L4 с новыми операциями: 6 вариантов компиляции против модели.
    let out = run(
        SLDIFF,
        &[
            "--sandyc",
            BIN,
            "--level",
            "4",
            "--count",
            "2",
            "--seed",
            "4321",
            "--repro-dir",
            dir.join("repro").to_str().unwrap(),
        ],
        &dir,
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "sldiff L4: {text}");
    assert!(text.contains("fail=0"), "sldiff L4: {text}");
}

#[test]
fn adr_and_docs_record_e59_02() {
    let adr = read("docs/architecture/adr-001-vec-types-and-128bit-target.md");
    for needle in [
        "vec8f",
        "vec4d",
        "128",
        "split",
        "vec.add",
        "vec.mul",
        "vec.load",
        "vec.store",
        "vec.splat",
        "sema",
        "simd",
        "interp",
        "spec",
        "context",
        "vectorize",
        "slgen",
        "диагност",
        "requires_split",
    ] {
        assert!(adr.contains(needle), "ADR-001: нет {needle:?}");
    }
    let spec = read("SPEC.md");
    for needle in [
        "### 6.15.",
        "vec.add",
        "vec.splat",
        "схема 4",
        "type_parameter",
    ] {
        assert!(spec.contains(needle), "SPEC.md: нет {needle:?}");
    }
    let docs_readme = read("docs/README.md");
    assert!(docs_readme.contains("adr-001-vec-types-and-128bit-target.md"));
    let plan = read("docs/plans/stage-59.md");
    assert!(
        plan.contains("E59-02") && plan.contains("[x]"),
        "stage-59: E59-02 не закрыт"
    );
    let plans = read("docs/plans/README.md");
    assert!(plans.contains("E59-02"), "docs/plans/README.md: нет E59-02");
    let results = read("docs/results.md");
    assert!(results.contains("E59-02"), "docs/results.md: нет E59-02");
    let status = read("STATUS.md");
    assert!(
        status.contains("E59-02") && status.contains("ADR-001"),
        "STATUS.md"
    );
    let ci = read("docs/ci.md");
    assert!(ci.contains("E59-02"), "docs/ci.md: нет E59-02");
    let readme = read("README.md");
    assert!(
        readme.contains("vec.add") || readme.contains("vec.*"),
        "README.md: нет переносимых vec.*"
    );
    let arch = read("docs/architecture/multi-target-design.md");
    assert!(arch.contains("ADR-001"), "RFC: нет ссылки на ADR-001");
}

// ---------------------------------------------------------------------------
// Минимальный JSON-парсер (как в e2e_stage47/48) для проверки --dump-spec.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> &Json {
        static NULL: Json = Json::Null;
        match self {
            Json::Object(pairs) => pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .unwrap_or(&NULL),
            _ => &NULL,
        }
    }

    fn array(&self) -> Vec<&Json> {
        match self {
            Json::Array(items) => items.iter().collect(),
            _ => panic!("ожидался массив"),
        }
    }

    fn strings(&self) -> Vec<&str> {
        self.array().iter().map(|v| v.string()).collect()
    }

    fn string(&self) -> &str {
        match self {
            Json::Str(s) => s,
            _ => panic!("ожидалась строка"),
        }
    }
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        JsonParser {
            b: text.as_bytes(),
            i: 0,
            depth: 0,
        }
    }

    fn parse(mut self) -> Json {
        self.skip_ws();
        let value = self.value();
        self.skip_ws();
        assert_eq!(self.i, self.b.len(), "мусор в JSON");
        value
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }

    fn expect(&mut self, ch: u8) {
        assert_eq!(
            self.b.get(self.i),
            Some(&ch),
            "ожидался {} в JSON",
            ch as char
        );
        self.i += 1;
    }

    fn value(&mut self) -> Json {
        self.skip_ws();
        let ch = *self.b.get(self.i).unwrap_or_else(|| panic!("конец JSON"));
        match ch {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Json::Str(self.string()),
            b't' => {
                self.i += 4;
                Json::Bool(true)
            }
            b'f' => {
                self.i += 5;
                Json::Bool(false)
            }
            b'n' => {
                self.i += 4;
                Json::Null
            }
            _ => self.number(),
        }
    }

    fn object(&mut self) -> Json {
        self.depth += 1;
        assert!(self.depth <= 64, "слишком глубокая вложенность JSON");
        self.expect(b'{');
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.i) == Some(&b'}') {
                self.i += 1;
                break;
            }
            let key = self.string();
            self.skip_ws();
            self.expect(b':');
            let value = self.value();
            pairs.push((key, value));
            self.skip_ws();
            match self.b.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    break;
                }
                _ => panic!("ожидался ',' или '}}'"),
            }
        }
        self.depth -= 1;
        Json::Object(pairs)
    }

    fn array(&mut self) -> Json {
        self.depth += 1;
        assert!(self.depth <= 64);
        self.expect(b'[');
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.i) == Some(&b']') {
                self.i += 1;
                break;
            }
            items.push(self.value());
            self.skip_ws();
            match self.b.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    break;
                }
                _ => panic!("ожидался ',' или ']'"),
            }
        }
        self.depth -= 1;
        Json::Array(items)
    }

    fn string(&mut self) -> String {
        self.expect(b'"');
        let mut out = String::new();
        loop {
            let ch = *self.b.get(self.i).expect("конец строки JSON");
            self.i += 1;
            match ch {
                b'"' => break,
                b'\\' => {
                    let esc = *self.b.get(self.i).expect("конец escape");
                    self.i += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(&self.b[self.i..self.i + 4]).unwrap();
                            let code = u32::from_str_radix(hex, 16).unwrap();
                            self.i += 4;
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        other => panic!("неизвестный escape \\{}", other as char),
                    }
                }
                _ => {
                    let start = self.i - 1;
                    let mut end = self.i;
                    while end < self.b.len() && self.b[end] >= 0x80 {
                        end += 1;
                    }
                    let chunk = std::str::from_utf8(&self.b[start..end]).expect("UTF-8 в JSON");
                    out.push_str(chunk);
                    self.i = end;
                }
            }
        }
        out
    }

    fn number(&mut self) -> Json {
        let start = self.i;
        while self.i < self.b.len()
            && matches!(
                self.b[self.i],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.i += 1;
        }
        let text = std::str::from_utf8(&self.b[start..self.i]).unwrap();
        Json::Number(text.parse().unwrap_or_else(|_| panic!("число {text}")))
    }
}

fn parse_json(text: &str) -> Json {
    JsonParser::new(text).parse()
}
