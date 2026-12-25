//! Этап 58 (E58-01): ядро типизированного IR — типы, инструкции, CFG,
//! builder `AST → IR` и верификатор.
//!
//! Проверяет: сборку и верификацию IR на всех 29 исходниках репозитория
//! (после `sema`, `inline`, `vectorize`), детерминизм и структуру дампа,
//! отказ верификатора на каждом классе испорченного IR, проверку ширины
//! вектора целью, неизменность `.asm`/`--dump-spec` при работе IR в
//! конвейере, архитектурную нейтральность `src/ir/` и закрытие E58-01 в
//! документации.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::ast::Ty;
use sandyc::backend::{self, EmitOptions};
use sandyc::ir::{self, Block, BlockId, Const, InstKind, Operand, Rvalue, SlotId, SlotKind, Term};
use sandyc::{inline, lexer, parser, sema, target, vectorize};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const ASM_02_WHILE_SUM_SHA256: &str =
    "ae73a6ab033cbe47944478f05653409029023766aaa2a5591a6d3bc8dad6f69a";
const ASM_03_VEC8F_SHA256: &str =
    "dad5d94edd67fc19e5a707aaf301f656f2f1589f2bab797d99851fad06bedd46";
const SPEC_BYTES: usize = 37_389;
const SPEC_SHA256: &str = "89ee73d81d351b1c47eef4c23561696eadcae0cb53751a22b0bdf237fcf68023";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s58_{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("sandyc не запустился")
}

/// SHA-256 (FIPS 180-4) без внешних крейтов — для сверки baseline-байтов.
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
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

fn parse_program(src: &str) -> sandyc::ast::Program {
    let tokens = lexer::tokenize(src).expect("лексер");
    let prog = parser::parse(&tokens).expect("парсер");
    sema::check(&prog).expect("sema");
    prog
}

fn module(src: &str) -> ir::Module {
    ir::build(&parse_program(src)).expect("build")
}

fn verify_codes(module: &ir::Module) -> Vec<&'static str> {
    match ir::verify(module, target::active()) {
        Ok(()) => Vec::new(),
        Err(errors) => errors.into_iter().map(|error| error.code).collect(),
    }
}

fn expect_code(module: &ir::Module, code: &str) {
    let codes = verify_codes(module);
    assert!(
        codes.contains(&code),
        "ожидался код `{code}`, получено {codes:?}"
    );
}

fn source_list() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let examples = repo().join("examples");
    for entry in fs::read_dir(&examples).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "sl") {
            out.push(path);
        }
    }
    let projects = repo().join("projects");
    for project in fs::read_dir(&projects).unwrap() {
        let dir = project.unwrap().path();
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "sl") {
                out.push(path);
            }
        }
    }
    let bench = repo().join("bench/vs_c");
    for entry in fs::read_dir(&bench).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with('b') && name.ends_with(".sl"))
        {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// Все 29 исходников проходят `AST → IR` и верификатор на каждом этапе
/// конвейера: после sema, после inline и после vectorize (обычный и
/// `--vec-reduce`).
#[test]
fn ir_builds_and_verifies_all_sources() {
    let files = source_list();
    assert_eq!(files.len(), 29, "ожидались 29 исходников: {files:?}");
    for path in &files {
        let src = fs::read_to_string(path).unwrap();
        let prog = parse_program(&src);
        let after_sema = ir::build(&prog).expect("build после sema");
        ir::verify(&after_sema, target::active())
            .unwrap_or_else(|errors| panic!("{}: {errors:?}", path.display()));
        assert_eq!(after_sema.fns.len(), prog.fns.len());

        let (inlined, _) = inline::run(prog, inline::Options { auto_inline: true });
        let after_inline = ir::build(&inlined).expect("build после inline");
        ir::verify(&after_inline, target::active())
            .unwrap_or_else(|errors| panic!("{} (inline): {errors:?}", path.display()));

        for vec_reduce in [false, true] {
            let (vectorized, _) =
                vectorize::run(inlined.clone(), vectorize::Options { vec_reduce });
            let built = ir::build(&vectorized).expect("build после vectorize");
            ir::verify(&built, target::active()).unwrap_or_else(|errors| {
                panic!("{} (vec={vec_reduce}): {errors:?}", path.display())
            });
            assert!(!ir::dump(&built).is_empty());
        }
    }
}

#[test]
fn dump_is_deterministic_and_structured() {
    let src = "(fn add ((a i64) (b i64)) i64 (ret (i64.add a b)))\n\
               (fn _start () void\n\
                 (let (i i64) 0)\n\
                 (while (i64.lt i 3)\n\
                   (if (i64.lt i 1) (set i (call add i 1)) (else (set i (i64.add i 1)))))\n\
                 (sys.exit i))\n";
    let prog = parse_program(src);
    let first = ir::dump(&ir::build(&prog).expect("build"));
    let second = ir::dump(&ir::build(&prog).expect("build"));
    assert_eq!(first, second, "дамп недетерминирован");
    for needle in [
        "fn add ($0, $1) -> i64",
        "fn _start () -> void",
        "call add",
        "branch",
        "jump bb1",
        "builtin i64.add",
        "ret $2",
        "ret",
    ] {
        assert!(first.contains(needle), "в дампе нет `{needle}`:\n{first}");
    }
    let module = ir::build(&prog).expect("build");
    let start = &module.fns[1];
    assert_eq!(start.entry, BlockId(0));
    assert_eq!(start.slots[0].kind, SlotKind::Local);
    // Времена имеют имена `$tN` и вид temp.
    assert!(
        start
            .slots
            .iter()
            .any(|slot| slot.kind == SlotKind::Temp && slot.name.starts_with("$t")),
        "нет временных слотов: {:?}",
        start.slots
    );
}

const BASE: &str = "(fn add ((a i64) (b i64)) i64 (ret (i64.add a b)))\n\
                    (fn _start () void (let (x i64) (call add 1 2)) (sys.exit x))\n";

fn base_module() -> ir::Module {
    let module = module(BASE);
    assert_eq!(verify_codes(&module), Vec::<&'static str>::new());
    module
}

fn set_builtin_op(module: &mut ir::Module, fn_index: usize, inst: usize, new_op: &str) {
    match &mut module.fns[fn_index].blocks[0].insts[inst].kind {
        InstKind::Assign {
            value: Rvalue::Builtin { op, .. },
            ..
        } => *op = new_op.to_string(),
        other => panic!("ожидался builtin Assign: {other:?}"),
    }
}

#[test]
fn verifier_rejects_instruction_errors() {
    // type_mismatch: i64-аргументы у f64.add.
    let mut m = base_module();
    set_builtin_op(&mut m, 0, 0, "f64.add");
    expect_code(&m, "type_mismatch");

    // arity_mismatch: лишний аргумент.
    let mut m = base_module();
    if let InstKind::Assign {
        value: Rvalue::Builtin { args, .. },
        ..
    } = &mut m.fns[0].blocks[0].insts[0].kind
    {
        args.push(Operand::Const(Const::int(1, Ty::I64)));
    }
    expect_code(&m, "arity_mismatch");

    // unknown_op.
    let mut m = base_module();
    set_builtin_op(&mut m, 0, 0, "i64.nope");
    expect_code(&m, "unknown_op");

    // forbidden_op: операция запрещённого целью набора.
    let mut m = base_module();
    set_builtin_op(&mut m, 0, 0, "avx2.add_epi32");
    expect_code(&m, "forbidden_op");

    // unknown_fn.
    let mut m = base_module();
    if let InstKind::Assign {
        value: Rvalue::Call { callee, .. },
        ..
    } = &mut m.fns[1].blocks[0].insts[0].kind
    {
        *callee = "nope".to_string();
    }
    expect_code(&m, "unknown_fn");

    // bad_const: отрицательный литерал в слоте/u64-константе.
    let mut m = module("(fn _start () void (let (x i64) 1) (ret))");
    if let InstKind::Assign {
        value: Rvalue::Const(c),
        ..
    } = &mut m.fns[0].blocks[0].insts[0].kind
    {
        *c = Const::int(-1, Ty::U64);
    }
    expect_code(&m, "bad_const");

    // void_in_value: результат void присваивается слоту.
    let mut m = module("(fn _start () void (let (x i64) 0) (print.i64 1) (ret))");
    assert!(matches!(
        m.fns[0].blocks[0].insts[1].kind,
        InstKind::Eval { .. }
    ));
    let rvalue = match &m.fns[0].blocks[0].insts[1].kind {
        InstKind::Eval { value } => value.clone(),
        _ => unreachable!(),
    };
    m.fns[0].blocks[0].insts[1].kind = InstKind::Assign {
        dst: SlotId(0),
        value: rvalue,
    };
    expect_code(&m, "void_in_value");

    // unused_value: Eval от операции, возвращающей значение.
    let mut m = module("(fn _start () void (let (x i64) 0) (print.i64 1) (ret))");
    let rvalue = match &m.fns[0].blocks[0].insts[1].kind {
        InstKind::Eval { value } => value.clone(),
        other => panic!("ожидался Eval: {other:?}"),
    };
    let new_rvalue = match rvalue {
        Rvalue::Builtin { args, .. } => Rvalue::Builtin {
            op: "i64.add".to_string(),
            args: if args.len() == 2 {
                args
            } else {
                vec![
                    Operand::Const(Const::int(1, Ty::I64)),
                    Operand::Const(Const::int(2, Ty::I64)),
                ]
            },
        },
        other => panic!("ожидался Builtin: {other:?}"),
    };
    m.fns[0].blocks[0].insts[1].kind = InstKind::Eval { value: new_rvalue };
    expect_code(&m, "unused_value");

    // never_in_value: результат `!` (sys.exit) присваивается слоту.
    let mut m = module("(fn _start () void (let (x i64) 0) (sys.exit x))");
    let rvalue = match &m.fns[0].blocks[0].insts[1].kind {
        InstKind::Eval { value } => value.clone(),
        other => panic!("ожидался Eval: {other:?}"),
    };
    m.fns[0].blocks[0].insts[1].kind = InstKind::Assign {
        dst: SlotId(0),
        value: rvalue,
    };
    expect_code(&m, "never_in_value");

    // bad_worker: воркер с не-void возвратом.
    let mut m = module(
        "(fn w ((a ptr)) void (ret))\n\
         (fn _start () void\n\
           (let (st ptr) (alloc_aligned 65536 64))\n\
           (let (t i64) (thread.spawn w st 0))\n\
           (ret))",
    );
    assert_eq!(verify_codes(&m), Vec::<&'static str>::new());
    m.fns[0].ret = Ty::I64;
    expect_code(&m, "bad_worker");
}

#[test]
fn verifier_rejects_control_and_structure_errors() {
    // bad_return: значение у ret в void-функции.
    let mut m = module("(fn _start () void (ret))");
    m.fns[0].blocks[0].term = Term::Ret {
        value: Some(Operand::Const(Const::int(0, Ty::I64))),
        span: Default::default(),
    };
    expect_code(&m, "bad_return");

    // bad_return: ret без значения в не-void функции.
    let mut m = module("(fn f () i64 (ret 1)) (fn _start () void (sys.exit (call f)))");
    m.fns[0].blocks[0].term = Term::Ret {
        value: None,
        span: Default::default(),
    };
    expect_code(&m, "bad_return");

    // unreachable_without_never: Unreachable без операции с результатом `!`.
    let mut m = module("(fn _start () void (ret))");
    m.fns[0].blocks[0].term = Term::Unreachable {
        span: Default::default(),
    };
    expect_code(&m, "unreachable_without_never");

    // unreachable_block: лишний блок, не достижимый из входа.
    let mut m = module("(fn _start () void (ret))");
    let clone = Block {
        id: BlockId(1),
        label: "bb1".to_string(),
        insts: Vec::new(),
        term: Term::Ret {
            value: None,
            span: Default::default(),
        },
    };
    m.fns[0].blocks.push(clone);
    expect_code(&m, "unreachable_block");

    // bad_target: переход на несуществующий блок.
    let mut m = module("(fn _start () void (if (i64.lt 1 2) (ret)) (ret))");
    match &mut m.fns[0].blocks[0].term {
        Term::Branch { else_bb, .. } => *else_bb = BlockId(99),
        other => panic!("ожидался Branch: {other:?}"),
    }
    expect_code(&m, "bad_target");

    // bad_slot: присваивание в несуществующий слот.
    let mut m = base_module();
    if let InstKind::Assign { dst, .. } = &mut m.fns[1].blocks[0].insts[0].kind {
        *dst = SlotId(99);
    }
    expect_code(&m, "bad_slot");

    // bad_type: слот с типом void.
    let mut m = base_module();
    m.fns[1].slots[0].ty = Ty::Void;
    expect_code(&m, "bad_type");

    // duplicate_fn: два одинаковых имени функции.
    let mut m = base_module();
    let clone = m.fns[0].clone();
    m.fns.push(clone);
    expect_code(&m, "duplicate_fn");

    // use_before_def: чтение слота до присваивания (self-copy первым).
    let mut m = module(
        "(fn f () i64 (let (x i64) 5) (ret x))\n\
         (fn _start () void (sys.exit (call f)))",
    );
    assert_eq!(verify_codes(&m), Vec::<&'static str>::new());
    m.fns[0].blocks[0].insts[0].kind = InstKind::Assign {
        dst: SlotId(0),
        value: Rvalue::Copy(SlotId(0)),
    };
    expect_code(&m, "use_before_def");
}

#[test]
fn verifier_checks_target_vector_width() {
    let m = module(
        "(fn _start () void\n\
           (let (v vec8f) (avx.broadcast_ss (i64.to_f32 0)))\n\
           (let (p ptr) (alloc_aligned 64 64))\n\
           (avx.store_ps p 0 v)\n\
           (sys.exit 0))",
    );
    assert_eq!(verify_codes(&m), Vec::<&'static str>::new());
    let mut narrow = *target::active();
    narrow.vector_width_bits = 128;
    let errors = ir::verify(&m, &narrow).expect_err("vec8f на 128-битной цели");
    assert!(
        errors
            .iter()
            .any(|error| error.code == "type_not_supported"),
        "{errors:?}"
    );
}

#[test]
fn cli_asm_and_spec_baseline_unchanged() {
    let dir = workdir("cli");
    for (name, expected) in [
        ("examples/02_while_sum.sl", ASM_02_WHILE_SUM_SHA256),
        ("examples/03_vec8f.sl", ASM_03_VEC8F_SHA256),
    ] {
        let stem = Path::new(name)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let copy = dir.join(format!("{stem}.sl"));
        fs::write(&copy, read(name)).unwrap();
        let out = run(&[copy.to_str().unwrap(), "-S"], &dir);
        assert!(
            out.status.success(),
            "-S {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let asm = fs::read(dir.join(format!("{stem}.asm"))).unwrap();
        assert_eq!(sha256_hex(&asm), expected, "`.asm` {name} изменился");
    }
    let out = run(&["--dump-spec"], &dir);
    assert!(out.status.success());
    assert_eq!(out.stdout.len(), SPEC_BYTES, "`--dump-spec` изменил размер");
    assert_eq!(sha256_hex(&out.stdout), SPEC_SHA256, "`--dump-spec` sha256");
    // `-h` не изменился по содержанию (версия и цель на месте).
    let out = run(&["-h"], &dir);
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains(env!("CARGO_PKG_VERSION")));
    assert!(help.contains("--dump-spec"));
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Исходник без комментариев и содержимого строк (сквозной сканер).
fn strip_code(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index] as char;
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
                out.push(' ');
            } else if ch == '\n' {
                out.push('\n');
            }
        } else if ch == '"' {
            in_string = true;
        } else if ch == '/' && bytes.get(index + 1) == Some(&b'/') {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        } else {
            out.push(ch);
        }
        index += 1;
    }
    out
}

#[test]
fn ir_module_is_target_neutral_and_deterministic() {
    let mut files = Vec::new();
    collect_rs(&repo().join("src/ir"), &mut files);
    files.sort();
    assert_eq!(files.len(), 11, "ожидались 11 файлов src/ir: {files:?}");
    let names: BTreeSet<String> = files
        .iter()
        .map(|file| file.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    for need in [
        "mod.rs",
        "types.rs",
        "inst.rs",
        "block.rs",
        "builder.rs",
        "verify.rs",
        "dump.rs",
        "opt.rs",
        "inline.rs",
        "loops.rs",
        "plan.rs",
    ] {
        assert!(names.contains(need), "нет src/ir/{need}");
    }
    let banned_tokens = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rsp", "rbp", "nasm", "elf64",
    ];
    let banned_words = ["sandybridge", "sandy", "avx2", "pclmulqdq"];
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        let code = strip_code(&text);
        let lowered = code.to_lowercase();
        for (number, line) in lowered.lines().enumerate() {
            for word in line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|word| !word.is_empty())
            {
                assert!(
                    !banned_tokens.contains(&word)
                        && !banned_words.contains(&word)
                        && !word.starts_with("xmm")
                        && !word.starts_with("ymm"),
                    "{}:{}: архитектурная сущность `{word}` в IR",
                    file.display(),
                    number + 1
                );
            }
        }
        assert!(
            !code.contains("HashMap") && !code.contains("HashSet"),
            "{}: HashMap/HashSet нарушает детерминизм обхода",
            file.display()
        );
    }
}

#[test]
fn stage58_e58_01_closed_in_docs() {
    let plans = read("docs/plans/README.md");
    assert!(plans.contains("stage-58.md"), "нет ссылки на план этапа 58");
    assert!(plans.contains("Этап **58"), "нет абзаца этапа 58");
    assert!(plans.contains("E58-01"), "нет упоминания E58-01");
    let stage = read("docs/plans/stage-58.md");
    assert!(stage.contains("# Этап 58."));
    assert!(stage.contains("## Критерии приёмки"));
    assert!(stage.contains("### E58-01"));
    assert!(stage.contains("E58-02"));
    assert!(stage.contains("### E58-05"));
    assert!(stage.contains("ir::loops"));
    assert!(
        read("docs/results.md").contains("E58-05"),
        "нет E58-05 в results.md"
    );
    assert!(
        plans.contains("E58-05"),
        "нет E58-05 в docs/plans/README.md"
    );
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 58"),
        "нет записи этапа 58 в results.md"
    );
    let arch = read("docs/architecture/multi-target-design.md");
    assert!(arch.contains("stage-58.md"));
    let status = read("STATUS.md");
    let src_files: usize = status
        .lines()
        .find_map(|line| line.strip_prefix("- src_files: "))
        .and_then(|value| value.trim().parse().ok())
        .expect("в STATUS.md нет поля src_files");
    assert!(src_files >= 41, "src_files: {src_files}");
    let spec = read("SPEC.md");
    assert!(spec.contains("src/ir/") || spec.contains("IR"));
}

// ---------- E58-02: понижение IR → x86_64 и флаг --ir ----------

/// Golden `.asm` пути `--ir` (E58-02): побайтовый baseline понижения.
const ASM_IR_02_WHILE_SUM_SHA256: &str =
    "a9adbb2dc9e420ca76f3079cb5c173a2388f1a0696291c7b20d5eb37f8c7d8fb";
const ASM_IR_03_VEC8F_SHA256: &str =
    "4dfc3b289caf608da8dbddf5ea1e7770f4cf0f6cfd446f34d29db6391288b2ba";

/// Скомпилировать и запустить программу; вернуть (stdout, stderr, код).
fn compile_and_run(
    dir: &Path,
    stem: &str,
    src: &str,
    flags: &[&str],
) -> (String, String, Option<i32>) {
    fs::write(dir.join(format!("{stem}.sl")), src).unwrap();
    let mut args: Vec<String> = vec![format!("{stem}.sl")];
    args.extend(flags.iter().map(|f| f.to_string()));
    args.push("-o".to_string());
    args.push(stem.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(&refs, dir);
    assert!(
        out.status.success(),
        "{stem}: сборка не удалась: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let exe = dir.join(stem);
    let run_out = Command::new(&exe).current_dir(dir).output().expect("ELF");
    (
        String::from_utf8_lossy(&run_out.stdout).into_owned(),
        String::from_utf8_lossy(&run_out.stderr).into_owned(),
        run_out.status.code(),
    )
}

/// `--ir` и путь по умолчанию дают одинаковые stdout/stderr/код возврата на
/// `examples/` и с флагами `--no-vec`/`--no-inline`/`--vec-reduce`/`--bounds-check`.
#[test]
fn ir_lowering_matches_ast_behavior() {
    let dir = workdir("lower");
    for (rel, stem) in [
        ("examples/02_while_sum.sl", "02_while_sum"),
        ("examples/03_vec8f.sl", "03_vec8f"),
        ("examples/04_vec4d.sl", "04_vec4d"),
        ("examples/05_vec4i.sl", "05_vec4i"),
        ("examples/demo_report.sl", "demo_report"),
        ("examples/exit42.sl", "exit42"),
    ] {
        let src = read(rel);
        let ast = compile_and_run(&dir, &format!("{stem}_ast"), &src, &[]);
        let ir = compile_and_run(&dir, &format!("{stem}_ir"), &src, &["--ir"]);
        assert_eq!(ir.0, ast.0, "{stem}: stdout разошёлся");
        assert_eq!(ir.1, ast.1, "{stem}: stderr разошёлся");
        assert_eq!(ir.2, ast.2, "{stem}: код возврата разошёлся");
    }

    // Варианты флагов: тот же исходник, те же флаги ± `--ir`.
    let src = read("examples/03_vec8f.sl");
    for (index, flags) in [
        vec!["--no-vec"],
        vec!["--no-inline"],
        vec!["--vec-reduce"],
        vec!["--bounds-check"],
    ]
    .iter()
    .enumerate()
    {
        let ast = compile_and_run(&dir, &format!("var{index}_ast"), &src, flags);
        let mut ir_flags = flags.clone();
        ir_flags.push("--ir");
        let ir = compile_and_run(&dir, &format!("var{index}_ir"), &src, &ir_flags);
        assert_eq!(ir.0, ast.0, "{flags:?}: stdout");
        assert_eq!(ir.1, ast.1, "{flags:?}: stderr");
        assert_eq!(ir.2, ast.2, "{flags:?}: код возврата");
    }
}

/// Семантика на программе с рекурсией, циклом, вызовом, f64 и `--bounds-check`.
#[test]
fn ir_lowering_preserves_semantics() {
    const PROGRAM: &str = "(fn fib ((n i64)) i64\n\
      (if (i64.lt n 2) (ret n) (else (set n (i64.add (call fib (i64.sub n 1)) (call fib (i64.sub n 2))))))\n\
      (ret n))\n\
      (fn _start () void\n\
        (let (i i64) 0)\n\
        (let (sum i64) 0)\n\
        (while (i64.lt i 10)\n\
          (set sum (i64.add sum (call fib i)))\n\
          (set i (i64.add i 1)))\n\
        (print.i64 sum)\n\
        (let (x f64) 1.5)\n\
        (let (y f64) (f64.mul x 2.0))\n\
        (print.i64 (f64.to_i64 y))\n\
        (sys.exit (i64.and sum 255)))\n";
    let dir = workdir("semantics");
    for (stem, flags) in [("plain", vec![]), ("bc", vec!["--bounds-check"])] {
        let ast = compile_and_run(&dir, &format!("{stem}_ast"), PROGRAM, &flags);
        let mut ir_flags = flags.clone();
        ir_flags.push("--ir");
        let ir = compile_and_run(&dir, &format!("{stem}_ir"), PROGRAM, &ir_flags);
        assert_eq!(ast.0, "88\n3\n", "{stem}: эталонный вывод");
        assert_eq!(ir.0, ast.0, "{stem}: stdout");
        assert_eq!(ir.1, "", "{stem}: stderr");
        assert_eq!(ir.2, Some(88), "{stem}: код возврата");
    }
}

/// Golden `.asm` `--ir` и детерминизм: 29 исходников дают один и тот же
/// сводный sha256 при повторной сборке; `-S`/`-o`/`--strip` работают.
#[test]
fn ir_lowering_asm_golden_and_deterministic() {
    let dir = workdir("golden");
    let files = source_list();
    assert_eq!(files.len(), 29);
    let mut combined = Vec::new();
    for (index, path) in files.iter().enumerate() {
        let stem = path.file_stem().unwrap().to_string_lossy().to_string();
        let sub = dir.join(format!("s{index}"));
        fs::create_dir_all(&sub).unwrap();
        let copy = sub.join(format!("{stem}.sl"));
        fs::copy(path, &copy).unwrap();
        let rel = format!("s{index}/{stem}.sl");
        let out = run(&[&rel, "--ir", "-S"], &dir);
        assert!(
            out.status.success(),
            "{rel}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let asm = fs::read(sub.join(format!("{stem}.asm"))).unwrap();
        if stem == "02_while_sum" {
            assert_eq!(sha256_hex(&asm), ASM_IR_02_WHILE_SUM_SHA256);
        }
        if stem == "03_vec8f" {
            assert_eq!(sha256_hex(&asm), ASM_IR_03_VEC8F_SHA256);
        }
        assert!(
            String::from_utf8_lossy(&asm).contains("__ir_bb_0_"),
            "{stem}: в .asm нет IR-меток"
        );
        combined.extend_from_slice(&asm);
    }
    // Сводный даigest 29 файлов в порядке `source_list()` — фиксируется в
    // docs/results.md (E58-02, обновлён E58-03/E58-04/E58-05) и повторяется при каждом
    // прогоне.
    assert_eq!(
        sha256_hex(&combined),
        "56e36acb672ba1eb2ad2f1eee5c7377f04c53c22ab58f19bd4133b37f9612929",
        "сводный sha256 `.asm` пути --ir изменился"
    );

    // Повторная сборка побайтово совпадает; -o и --strip работают.
    let src = read("examples/03_vec8f.sl");
    let one = compile_and_run(&dir, "det_a", &src, &["--ir", "--strip"]);
    let two = compile_and_run(&dir, "det_b", &src, &["--ir", "--strip"]);
    assert_eq!(one, two);
    let asm_a = fs::read(dir.join("det_a.asm")).unwrap();
    let asm_b = fs::read(dir.join("det_b.asm")).unwrap();
    assert_eq!(asm_a, asm_b, ".asm пути --ir недетерминирован");
}

/// Контракт backend'а: `Backend::emit_ir` совпадает с CLI `--ir -S`, а
/// `Backend::emit` по-прежнему равен прежнему `codegen::generate_with`.
#[test]
fn backend_emit_ir_matches_cli() {
    let dir = workdir("emit_ir");
    let src = read("examples/03_vec8f.sl");
    let prog = parse_program(&src);
    // E58-05: путь `--ir` — `AST → IR → ir::inline → ir::loops → lowering`.
    let mut module = ir::build(&prog).expect("build");
    ir::inline::run(&mut module, ir::inline::Options { auto_inline: true });
    ir::loops::run(
        &mut module,
        target::active(),
        ir::loops::Options { vec_reduce: false },
    );
    ir::verify(&module, target::active()).expect("verify");
    let artifact = backend::active()
        .emit_ir(&module, &EmitOptions::default())
        .expect("emit_ir");
    fs::write(dir.join("v.sl"), &src).unwrap();
    let out = run(&["v.sl", "--ir", "-S"], &dir);
    assert!(out.status.success());
    let cli = fs::read_to_string(dir.join("v.asm")).unwrap();
    assert_eq!(artifact.asm, cli, "emit_ir разошёлся с CLI --ir -S");

    let ast_emit = backend::active()
        .emit(&prog, &EmitOptions::default())
        .expect("emit");
    let legacy = sandyc::codegen::generate_with(&prog, sandyc::codegen::CodegenConfig::default())
        .expect("legacy");
    assert_eq!(ast_emit.asm, legacy);
    assert_ne!(
        ast_emit.asm, artifact.asm,
        "--ir должен быть отдельным путём кодогенерации"
    );
}

/// CLI: `-h` знает `--ir`; конфликты с `--verify`/`--opt-report`/`--dump-spec`/
/// `--context` дают `E_CLI_CONFLICT` (код 2), `--ir --check` разрешён.
#[test]
fn ir_flag_cli_contract() {
    let dir = workdir("cli_ir");
    let out = run(&["-h"], &dir);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--ir"));

    let src = "(fn _start () void (sys.exit 3))\n";
    fs::write(dir.join("t.sl"), src).unwrap();
    let ok = run(&["t.sl", "--ir", "--check"], &dir);
    assert!(ok.status.success(), "--ir --check должен быть допустим");
    let (out_txt, err_txt, code) = compile_and_run(&dir, "run3", src, &["--ir"]);
    assert_eq!(
        (out_txt.as_str(), err_txt.as_str(), code),
        ("", "", Some(3))
    );

    for args in [
        vec!["--llm", "--ir", "--dump-spec"],
        vec!["--llm", "--ir", "--dump-capabilities"],
        vec!["t.sl", "--llm", "--ir", "--context"],
        vec!["t.sl", "--llm", "--ir", "--verify", "--allow-exec"],
        vec!["t.sl", "--llm", "--ir", "--opt-report"],
    ] {
        let out = run(&args, &dir);
        assert_eq!(out.status.code(), Some(2), "{args:?}: код возврата");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("\"code\":\"E_CLI_CONFLICT\""),
            "{args:?}: {text}"
        );
        assert!(
            text.contains("\"conflicts_with\":\"--ir\"") || text.contains("\"flag\":\"--ir\""),
            "{args:?}: {text}"
        );
    }
}

// ---------- E58-03: AST-оптимизации кодогена → IR-проходы ----------

/// Программа, на которой срабатывают все пять проходов `ir::opt`:
/// `vec_swap` (`avx.add_ps x acc` → приёмник слева), `left_spine`
/// (цепочка `mul`/`add` с переменной по левой ветке), `mul_scale`
/// (`(i64.mul n 3) + 1`), `cmov_rombus` (ромб `if/else` в `step`),
/// `zero_add_arms` (нулевой broadcast-аккумулятор в теле `while`).
const OPT_PATTERNS_SRC: &str = "(fn step ((n i64)) i64\n\
  (if (i64.eq (i64.and n 1) 0)\n\
    (set n (i64.shr n 1))\n\
    (else (set n (i64.add (i64.mul n 3) 1))))\n\
  (ret n))\n\
(fn kern ((p ptr) (n i64)) void\n\
  (let (i i64) 0)\n\
  (while (i64.lt i n)\n\
    (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))\n\
    (let (x vec8f) (avx.load_ps p 0))\n\
    (set acc (avx.add_ps x acc))\n\
    (set acc (avx.add_ps (avx.mul_ps acc x) x))\n\
    (avx.store_ps p 0 acc)\n\
    (set i (i64.add i 1))))\n\
(fn _start () void\n\
  (let (p ptr) (alloc_aligned 64 64))\n\
  (store.f32 p 0 (i64.to_f32 2))\n\
  (call kern p 4)\n\
  (let (s i64) 0)\n\
  (let (k i64) 0)\n\
  (while (i64.lt k 5)\n\
    (set s (i64.add s (call step k)))\n\
    (set k (i64.add k 1)))\n\
  (print.i64 s)\n\
  (sys.exit (i64.and s 127)))\n";

/// Каждый IR-проход срабатывает на своём паттерне, результат проходит
/// верификатор и детерминирован; дамп содержит новые формы (`select`,
/// `muladd`).
#[test]
fn opt_passes_fire_and_stay_verified() {
    let parse = |src: &str| parse_program(src);
    let mut first = ir::build(&parse(OPT_PATTERNS_SRC)).expect("build");
    ir::verify(&first, target::active()).expect("verify до оптимизации");
    let before = ir::dump(&first);
    let stats = ir::opt::optimize(&mut first);
    ir::verify(&first, target::active()).expect("verify после оптимизации");
    assert!(stats.vec_swap >= 1, "vec_swap: {stats:?}");
    assert!(stats.left_spine >= 1, "left_spine: {stats:?}");
    assert!(stats.mul_scale >= 1, "mul_scale: {stats:?}");
    assert!(stats.cmov_rombus >= 1, "cmov_rombus: {stats:?}");
    assert!(stats.zero_hoist >= 1, "zero_hoist: {stats:?}");
    let after = ir::dump(&first);
    assert_ne!(before, after, "проходы не изменили дамп");
    assert!(after.contains("select "), "{after}");
    assert!(after.contains("muladd "), "{after}");

    let mut second = ir::build(&parse(OPT_PATTERNS_SRC)).expect("build");
    let stats2 = ir::opt::optimize(&mut second);
    assert_eq!(stats, stats2, "счётчики проходов недетерминированы");
    assert_eq!(
        after,
        ir::dump(&second),
        "дамп после оптимизации недетерминирован"
    );
}

/// `--ir` с IR-проходами даёт то же поведение, что и путь по умолчанию
/// (обычный, `--no-inline`, `--bounds-check`), а `.asm` пути `--ir`
/// детерминирован и содержит результат свёрток (`cmovnz`, `lea`).
#[test]
fn opt_ir_matches_ast_behavior_and_emits_fused_code() {
    let dir = workdir("opt_equiv");
    for (index, flags) in [vec![], vec!["--no-inline"], vec!["--bounds-check"]]
        .into_iter()
        .enumerate()
    {
        let ast = compile_and_run(&dir, &format!("ast{index}"), OPT_PATTERNS_SRC, &flags);
        let mut ir_flags = flags.clone();
        ir_flags.push("--ir");
        let ir = compile_and_run(&dir, &format!("ir{index}"), OPT_PATTERNS_SRC, &ir_flags);
        assert_eq!(ir.0, ast.0, "{flags:?}: stdout");
        assert_eq!(ir.1, ast.1, "{flags:?}: stderr");
        assert_eq!(ir.2, ast.2, "{flags:?}: код возврата");
    }
    let ir_once = compile_and_run(&dir, "ir_plain_a", OPT_PATTERNS_SRC, &["--ir"]);
    let ir_twice = compile_and_run(&dir, "ir_plain_b", OPT_PATTERNS_SRC, &["--ir"]);
    assert_eq!(ir_once, ir_twice);
    let asm = fs::read_to_string(dir.join("ir_plain_a.asm")).expect("asm");
    assert!(asm.contains("cmovnz"), "нет cmov из select:\n{asm}");
    assert!(asm.contains("*2"), "нет lea с масштабом из muladd:\n{asm}");
}

// ---------- E58-04: inline → IR-инлайн ----------

/// Программа со всеми случаями IR-инлайна: явный `inline fn`, авто-кандидат
/// `add3`, рекурсивная `rec` (не встраивается), `withalloc` (не встраивается
/// из-за `alloc_aligned`), вызовы в цикле и в выражениях.
const INLINE_SRC: &str = "(fn add3 ((a i64) (b i64) (c i64)) i64\n\
  (ret (i64.add (i64.add a b) c)))\n\
(inline fn sq ((x i64)) i64\n\
  (ret (i64.mul x x)))\n\
(fn rec ((n i64)) i64\n\
  (let (r i64) 0)\n\
  (if (i64.lt n 1)\n\
    (set r 0)\n\
    (else (set r (i64.add (call rec (i64.sub n 1)) 1))))\n\
  (ret r))\n\
(fn withalloc ((x i64)) i64\n\
  (let (p ptr) (alloc_aligned 64 64))\n\
  (store.i64 p 0 x)\n\
  (ret (load.i64 p 0)))\n\
(fn _start () void\n\
  (let (acc i64) 0)\n\
  (let (i i64) 0)\n\
  (while (i64.lt i 4)\n\
    (set acc (i64.add acc (call add3 i 1 2)))\n\
    (set i (i64.add i 1)))\n\
  (set acc (i64.add acc (call sq acc)))\n\
  (set acc (i64.add acc (call rec 3)))\n\
  (set acc (i64.add acc (call withalloc acc)))\n\
  (print.i64 acc)\n\
  (sys.exit (i64.and acc 127)))\n";

/// `--ir` с IR-инлайном эквивалентен пути по умолчанию (обычный,
/// `--no-inline`, `--bounds-check`), а `.asm` действительно без встроенных
/// функций и детерминирован.
#[test]
fn inline_ir_matches_ast_behavior_and_removes_calls() {
    let dir = workdir("inline_equiv");
    for (index, flags) in [
        vec![],
        vec!["--no-inline"],
        vec!["--bounds-check"],
        vec!["--no-inline", "--bounds-check"],
    ]
    .into_iter()
    .enumerate()
    {
        let ast = compile_and_run(&dir, &format!("ast{index}"), INLINE_SRC, &flags);
        let mut ir_flags = flags.clone();
        ir_flags.push("--ir");
        let ir = compile_and_run(&dir, &format!("ir{index}"), INLINE_SRC, &ir_flags);
        assert_eq!(ir.0, ast.0, "{flags:?}: stdout");
        assert_eq!(ir.1, ast.1, "{flags:?}: stderr");
        assert_eq!(ir.2, ast.2, "{flags:?}: код возврата");
    }
    let plain = fs::read_to_string(dir.join("ir0.asm")).expect("asm ir0");
    assert!(
        !plain.contains("add3:"),
        "add3 должна быть встроена:\n{plain}"
    );
    assert!(!plain.contains("call add3"), "вызов add3 остался:\n{plain}");
    assert!(!plain.contains("sq:"), "inline fn sq должна быть встроена");
    assert!(plain.contains("rec:"), "рекурсивная rec должна остаться");
    assert!(
        plain.contains("withalloc:"),
        "withalloc (alloc_aligned) должна остаться"
    );
    let no_inline = fs::read_to_string(dir.join("ir1.asm")).expect("asm ir1");
    assert!(
        no_inline.contains("call add3") || no_inline.contains("add3:"),
        "--no-inline должен сохранить add3:\n{no_inline}"
    );
    assert!(
        !no_inline.contains("sq:"),
        "явный inline fn sq встраивается даже с --no-inline"
    );
}

/// IR-инлайн проходит на всех 29 исходниках (после `vectorize`, с
/// `vec_reduce` и без), результат верифицируется и детерминирован.
#[test]
fn inline_ir_passes_all_sources_and_is_deterministic() {
    let files = source_list();
    assert_eq!(files.len(), 29);
    for path in &files {
        let src = fs::read_to_string(path).unwrap();
        let prog = parse_program(&src);
        for vec_reduce in [false, true] {
            let (vectorized, _) = vectorize::run(prog.clone(), vectorize::Options { vec_reduce });
            let mut first = ir::build(&vectorized).expect("build");
            ir::verify(&first, target::active())
                .unwrap_or_else(|errors| panic!("{}: {errors:?}", path.display()));
            let n1 = ir::inline::run(&mut first, ir::inline::Options { auto_inline: true });
            ir::verify(&first, target::active()).unwrap_or_else(|errors| {
                panic!("{} (inline, vec={vec_reduce}): {errors:?}", path.display())
            });
            let dump1 = ir::dump(&first);
            assert!(!dump1.is_empty());

            let mut second = ir::build(&vectorized).expect("build");
            let n2 = ir::inline::run(&mut second, ir::inline::Options { auto_inline: true });
            assert_eq!(
                n1,
                n2,
                "{}: счётчик раскрытий недетерминирован",
                path.display()
            );
            assert_eq!(
                dump1,
                ir::dump(&second),
                "{}: дамп недетерминирован",
                path.display()
            );

            let mut no_auto = ir::build(&vectorized).expect("build");
            ir::inline::run(&mut no_auto, ir::inline::Options { auto_inline: false });
            ir::verify(&no_auto, target::active()).unwrap_or_else(|errors| {
                panic!("{} (no auto, vec={vec_reduce}): {errors:?}", path.display())
            });
        }
    }
}

// ---------- E58-05: vectorize → ir::loops + ir::plan + lowering ----------

/// Программа со всеми тремя стратегиями: поэлементный цикл (инициализация),
/// маскированный (`if` по сравнению float) и редукция суммы под `--vec-reduce`.
const VECTORIZE_SRC: &str = "(fn _start () void\n\
  (let (p ptr) (alloc_aligned 256 64))\n\
  (let (i i64) 0)\n\
  (while (i64.lt i 8)\n\
    (store.f64 p (i64.mul i 8) 2.0)\n\
    (set i (i64.add i 1)))\n\
  (let (k i64) 0)\n\
  (while (i64.lt k 8)\n\
    (let (v f64) (load.f64 p (i64.mul k 8)))\n\
    (let (r f64) 0.0)\n\
    (if (f64.gt v 1.0) (set r (f64.mul v 2.0)))\n\
    (store.f64 p (i64.mul k 8) r)\n\
    (set k (i64.add k 1)))\n\
  (let (acc f64) 0.0)\n\
  (let (j i64) 0)\n\
  (while (i64.lt j 8)\n\
    (set acc (f64.add acc (load.f64 p (i64.mul j 8))))\n\
    (set j (i64.add j 1)))\n\
  (print.f64 acc)\n\
  (sys.exit (i64.and (f64.to_i64 acc) 127)))\n";

/// `ir::loops::analyze` даёт те же заметки и точные `span`, что AST-проход
/// `vectorize`, на всех 29 исходниках при `vec_reduce` и `--no-inline`
/// (именно эти заметки печатает `--opt-report`).
#[test]
fn ir_loops_analysis_matches_ast_vectorizer_notes() {
    let files = source_list();
    assert_eq!(files.len(), 29);
    for path in &files {
        let src = fs::read_to_string(path).unwrap();
        let prog = parse_program(&src);
        for auto_inline in [true, false] {
            let (inlined, _) = inline::run(prog.clone(), inline::Options { auto_inline });
            let module = ir::build(&inlined).expect("build");
            ir::verify(&module, target::active()).expect("verify");
            for vec_reduce in [false, true] {
                let (_, ast_notes) =
                    vectorize::run(inlined.clone(), vectorize::Options { vec_reduce });
                let ir_notes = ir::loops::analyze(
                    &module,
                    target::active(),
                    ir::loops::Options { vec_reduce },
                );
                let key = |note: &sandyc::vectorize::OptimizationNote| {
                    (
                        note.function.clone(),
                        note.span,
                        note.loop_span,
                        note.status.as_str(),
                        note.reason.as_str(),
                    )
                };
                let ast_keys: Vec<_> = ast_notes.iter().map(key).collect();
                let ir_keys: Vec<_> = ir_notes.iter().map(key).collect();
                assert_eq!(
                    ast_keys,
                    ir_keys,
                    "{} (inline={auto_inline}, vec_reduce={vec_reduce}): заметки разошлись",
                    path.display()
                );
                let again = ir::loops::analyze(
                    &module,
                    target::active(),
                    ir::loops::Options { vec_reduce },
                );
                assert_eq!(ir_keys, again.iter().map(key).collect::<Vec<_>>());
            }
        }
    }
}

/// Векторизация IR включается в `--ir`-конвейер: три стратегии дают
/// `avx.*`-операции в IR/`.asm`, а поведение ELF совпадает с путём по
/// умолчанию при `[]`, `--vec-reduce`, `--no-vec` и `--bounds-check`.
#[test]
fn ir_vectorize_emits_vector_code_and_preserves_behavior() {
    // Библиотечный контур: заметки и содержимое дампа.
    let prog = parse_program(VECTORIZE_SRC);
    let mut m = ir::build(&prog).expect("build");
    ir::inline::run(&mut m, ir::inline::Options { auto_inline: true });
    let notes = ir::loops::run(
        &mut m,
        target::active(),
        ir::loops::Options { vec_reduce: true },
    );
    ir::verify(&m, target::active()).expect("verify после ir::loops");
    let reasons: Vec<_> = notes
        .iter()
        .map(|n| (n.status.as_str(), n.reason.as_str()))
        .collect();
    assert!(
        reasons.contains(&("applied", "applied_elementwise")),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&("applied", "applied_masked")),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&("applied", "applied_reduction")),
        "{reasons:?}"
    );
    let dump = ir::dump(&m);
    for needle in [
        "avx.load_pd",
        "avx.store_pd",
        "avx.blendv_pd",
        "avx.reduce_add_pd",
    ] {
        assert!(dump.contains(needle), "в IR нет `{needle}`:\n{dump}");
    }
    // Повторная сборка даёт тот же дамп и те же заметки.
    let mut m2 = ir::build(&prog).expect("build");
    ir::inline::run(&mut m2, ir::inline::Options { auto_inline: true });
    let notes2 = ir::loops::run(
        &mut m2,
        target::active(),
        ir::loops::Options { vec_reduce: true },
    );
    assert_eq!(dump, ir::dump(&m2), "IR-векторизация недетерминирована");
    assert_eq!(notes.len(), notes2.len());

    // CLI: поведение `--ir` и default совпадает; `.asm` пути `--ir`
    // содержит AVX-инструкции (vmovups/vbroadcastsd/vblendvpd).
    let dir = workdir("vec_equiv");
    for (index, flags) in [
        vec![],
        vec!["--vec-reduce"],
        vec!["--no-vec"],
        vec!["--bounds-check"],
    ]
    .into_iter()
    .enumerate()
    {
        let ast = compile_and_run(&dir, &format!("ast{index}"), VECTORIZE_SRC, &flags);
        let mut ir_flags = flags.clone();
        ir_flags.push("--ir");
        let ir = compile_and_run(&dir, &format!("ir{index}"), VECTORIZE_SRC, &ir_flags);
        assert_eq!(ir.0, ast.0, "{flags:?}: stdout");
        assert_eq!(ir.1, ast.1, "{flags:?}: stderr");
        assert_eq!(ir.2, ast.2, "{flags:?}: код возврата");
    }
    let plain = fs::read_to_string(dir.join("ir0.asm")).expect("asm ir0");
    assert!(
        plain.contains("vmovups"),
        "нет векторных загрузок:\n{plain}"
    );
    assert!(
        plain.contains("vblendvpd"),
        "нет маскированного blend:\n{plain}"
    );
    let reduced = fs::read_to_string(dir.join("ir1.asm")).expect("asm ir1");
    assert!(
        reduced.contains("avx.reduce_add_pd") || reduced.contains("vhaddpd"),
        "нет редукции:\n{reduced}"
    );
    let no_vec = fs::read_to_string(dir.join("ir2.asm")).expect("asm ir2");
    assert!(
        !no_vec.contains("avx.load_pd"),
        "--no-vec не должен векторизовать:\n{no_vec}"
    );
}

/// `ir::loops::run` проходит на всех 29 исходниках (после `ir::inline`,
/// `vec_reduce=false/true`): IR верифицируется, заметки и дамп детерминированы.
#[test]
fn ir_vectorize_all_sources_verified_and_deterministic() {
    let files = source_list();
    assert_eq!(files.len(), 29);
    for path in &files {
        let src = fs::read_to_string(path).unwrap();
        let prog = parse_program(&src);
        for vec_reduce in [false, true] {
            let build = || {
                let mut m = ir::build(&prog).expect("build");
                ir::inline::run(&mut m, ir::inline::Options { auto_inline: true });
                m
            };
            let mut first = build();
            let notes1 = ir::loops::run(
                &mut first,
                target::active(),
                ir::loops::Options { vec_reduce },
            );
            ir::verify(&first, target::active()).unwrap_or_else(|errors| {
                panic!("{} (vec={vec_reduce}): {errors:?}", path.display())
            });
            let dump1 = ir::dump(&first);
            assert!(!dump1.is_empty());
            let mut second = build();
            let notes2 = ir::loops::run(
                &mut second,
                target::active(),
                ir::loops::Options { vec_reduce },
            );
            let key = |n: &sandyc::vectorize::OptimizationNote| {
                (n.span, n.loop_span, n.status.as_str(), n.reason.as_str())
            };
            assert_eq!(
                notes1.iter().map(key).collect::<Vec<_>>(),
                notes2.iter().map(key).collect::<Vec<_>>(),
                "{}: заметки недетерминированы",
                path.display()
            );
            assert_eq!(
                dump1,
                ir::dump(&second),
                "{}: дамп недетерминирован",
                path.display()
            );
        }
    }
}

/// На 128-битной цели `vec4d`/`vec8f` не поддержаны: план не применяется,
/// IR остаётся неизменным (и верифицируемым).
#[test]
fn ir_vectorize_respects_target_vector_width() {
    let prog = parse_program(VECTORIZE_SRC);
    let mut m = ir::build(&prog).expect("build");
    let before = ir::dump(&m);
    let mut narrow = *target::active();
    narrow.vector_width_bits = 128;
    let notes = ir::loops::run(&mut m, &narrow, ir::loops::Options { vec_reduce: true });
    assert!(
        notes.iter().all(|n| n.status.as_str() != "applied"),
        "на 128-битной цели не должно быть applied: {notes:?}"
    );
    assert_eq!(before, ir::dump(&m), "IR изменён на неподдержанной цели");
    ir::verify(&m, &narrow).expect("verify");
}

// ---------- E58-06: текстовые пепхолы — явная пометка AST-only ----------

/// Решение E58-06 зафиксировано в коде/документации: `peephole.rs` —
/// явно помеченный временный текстовый этап только AST-кодогена; `--ir`-путь
/// (`lower.rs` и `src/ir/`) от `peephole`/`deferred_insert_offset` не зависит;
/// замер отключения и пробного IR-прохода записан в план и результаты.
#[test]
fn peephole_is_marked_ast_only_text_stage() {
    let peephole = read("src/backend/x86_64/peephole.rs");
    for needle in ["E58-06", "текстовый этап", "AST-кодоген", "E58-07", "--ir"]
    {
        assert!(
            peephole.contains(needle),
            "в peephole.rs нет пометки `{needle}`"
        );
    }
    let codegen = read("src/backend/x86_64/codegen.rs");
    for needle in ["E58-06", "E58-07", "text-only", "try_deferred_increment"] {
        let needle = if needle == "text-only" {
            "текстовый этап только AST-кодогена"
        } else {
            needle
        };
        assert!(
            codegen.contains(needle),
            "в codegen.rs нет пометки `{needle}`"
        );
    }
    // AST-путь по умолчанию по-прежнему использует текстовый этап.
    assert!(
        codegen.contains("use super::peephole::{deferred_insert_offset, stmt_blocks_deferred};")
    );
    assert!(codegen.contains("try_deferred_increment(body)?"));

    // `--ir` lowering не ссылается на текстовый пепхол (комментарии не в счёт).
    let lower = read("src/backend/x86_64/lower.rs");
    let lower_code = strip_code(&lower);
    for banned in [
        "peephole",
        "deferred_insert_offset",
        "stmt_blocks_deferred",
        "try_deferred_increment",
    ] {
        assert!(
            !lower_code.contains(banned),
            "lower.rs ссылается на `{banned}`"
        );
    }
    // Архитектурно-нейтральный src/ir/ не зависит от AST-пепхола.
    let mut files = Vec::new();
    collect_rs(&repo().join("src/ir"), &mut files);
    files.sort();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        let code = strip_code(&text);
        for banned in [
            "peephole",
            "deferred_insert_offset",
            "stmt_blocks_deferred",
            "try_deferred_increment",
            "line_rw",
        ] {
            assert!(
                !code.contains(banned),
                "{}: ссылка на `{banned}` в src/ir/",
                file.display()
            );
        }
    }

    // Документы фиксируют решение и замер.
    let stage = read("docs/plans/stage-58.md");
    assert!(stage.contains("### E58-06"));
    assert!(stage.contains("Статус: **закрыт 25.12.2026**"));
    for needle in [
        "400 834 919",
        "493 983 661",
        "1 632 735 267",
        "1 711 804 685",
        "текстовым этапом",
    ] {
        assert!(stage.contains(needle), "в stage-58.md нет `{needle}`");
    }
    let results = read("docs/results.md");
    assert!(results.contains("E58-06"));
    for needle in ["400 834 919", "493 983 661"] {
        assert!(results.contains(needle), "в results.md нет `{needle}`");
    }
}
