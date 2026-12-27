//! Этап 56: backend trait, `backend/x86_64` и платформенный слой.
//!
//! Проверяет контракт `sandyc::backend::Backend` (`active()`, `name()`,
//! `target()`, `emit_ir()` = CLI `-S`), golden `.asm` пути по умолчанию
//! (E58-07: IR-lowering), границу backend'а (вне `src/backend/` и
//! `src/target/` нет x86-регистров в коде), перенос тулчейна в
//! `src/platform/linux_x86_64.rs` (round-trip nasm+ld, `--strip`, диагностики
//! `E_TOOL_NOT_FOUND`), детерминизм `.asm`/ELF и закрытие этапа.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::backend::{self, Backend, EmitOptions};
use sandyc::{codegen, ir, lexer, parser, platform, sema, target};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
/// Golden `.asm` пути по умолчанию (E58-07: единственный путь — IR-lowering).
const ASM_02_WHILE_SUM_SHA256: &str =
    "fc00eca0e0701cca3a92181abcf77e8cdeb477cb021f0f94a2d726237c1397ba";
const ASM_03_VEC8F_SHA256: &str =
    "00da08cdcc67610d5e56c2ca38e71dee9dbcb7c915e08845c99c21484f6bc799";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s56_{name}"));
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

const SAMPLE: &str = "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (store.i64 p 0 7)\n  (sys.exit 7))\n";

#[test]
fn backend_trait_contract() {
    let active: &dyn Backend = backend::active();
    assert_eq!(active.name(), "x86_64");
    assert_eq!(active.target(), target::active());
    assert_eq!(active.target().microarch, "sandybridge");
    // Совместимый реэкспорт `sandyc::codegen` остался рабочим.
    assert_eq!(codegen::MMAP_CAP, 64);
    assert_eq!(sandyc::backend::x86_64::X86_64.name(), "x86_64");

    let prog = parse_program(SAMPLE);
    // E62-01: IR-проходы применяются явным конвейером перед `emit_ir`
    // (backend сам оптимизации не запускает); базовый модуль — до проходов,
    // чтобы каждый вариант (`bounds_check`/`plain`) оптимизировался со свежего.
    let mut base_module = ir::build(&prog).expect("build");
    ir::inline::run(&mut base_module, ir::inline::Options { auto_inline: true });
    ir::verify(&base_module, target::active()).expect("verify");
    let run_pipeline = |module: &mut ir::Module, bounds_check: bool| {
        let opts = ir::pipeline::PipelineOptions {
            bounds_check,
            disabled: std::collections::BTreeSet::new(),
            verify_each_pass: true,
        };
        ir::pipeline::optimize_module(module, &opts, None).expect("конвейер IR-проходов");
    };
    let dir = workdir("emit_ir");
    std::fs::write(dir.join("sample.sl"), SAMPLE).unwrap();
    for bounds_check in [false, true] {
        let mut module = base_module.clone();
        run_pipeline(&mut module, bounds_check);
        let opts = EmitOptions {
            bounds_check,
            source_path: Some("sample.sl".to_string()),
        };
        let artifact = active.emit_ir(&module, &opts).expect("emit_ir без ошибок");
        let mut args = vec!["sample.sl", "-S"];
        if bounds_check {
            args.push("--bounds-check");
        }
        let out = run(&args, &dir);
        assert!(
            out.status.success(),
            "CLI -S: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cli = std::fs::read_to_string(dir.join("sample.asm")).unwrap();
        assert_eq!(artifact.asm, cli, "backend::emit_ir разошёлся с CLI -S");
        assert!(artifact.asm.contains("default rel"));
        assert!(artifact.asm.lines().nth(1).unwrap().starts_with("; Цель:"));
    }

    // Дефолтные опции переносимые и не зависят от x86.
    let defaults = EmitOptions::default();
    assert!(!defaults.bounds_check);
    assert!(defaults.source_path.is_none());
    let mut plain_module = base_module.clone();
    run_pipeline(&mut plain_module, false);
    let plain = active
        .emit_ir(&plain_module, &defaults)
        .expect("emit_ir defaults");
    assert!(plain.asm.contains("default rel"));
}

#[test]
fn asm_baseline_unchanged() {
    let dir = workdir("asm_baseline");
    for (file, expected) in [
        ("02_while_sum.sl", ASM_02_WHILE_SUM_SHA256),
        ("03_vec8f.sl", ASM_03_VEC8F_SHA256),
    ] {
        std::fs::copy(repo().join("examples").join(file), dir.join(file)).unwrap();
        let out = run(&["-S", file], &dir);
        assert!(
            out.status.success(),
            "-S {file}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let asm = std::fs::read(dir.join(file.replace(".sl", ".asm"))).unwrap();
        assert_eq!(
            sha256_hex(&asm),
            expected,
            "{file}: .asm изменился относительно этапа 55"
        );
    }
}

#[test]
fn backend_boundary_guard() {
    let tokens = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rsp", "rbp", "eax", "ebx", "ecx", "edx", "esi",
        "edi", "r8", "r9", "r10", "r11", "r8d", "r9d", "r10d", "r11d", "al", "cl", "dl", "sil",
        "dil", "elf64",
    ];
    let src = repo().join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();
    let mut checked = 0;
    let mut violations = Vec::new();
    for file in &files {
        let rel = file.strip_prefix(&src).unwrap();
        let first = rel
            .components()
            .next()
            .unwrap()
            .as_os_str()
            .to_string_lossy();
        if first == "backend" || first == "target" || first == "platform" {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        checked += 1;
        let code_text = strip_code(&text);
        for (number, line) in code_text.lines().enumerate() {
            let lowered = line.to_lowercase();
            for word in lowered
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| !w.is_empty())
            {
                let is_reg = tokens.contains(&word)
                    || word.starts_with("xmm")
                    || word.starts_with("ymm")
                    || word.starts_with("zmm");
                if is_reg && word != "al" {
                    violations.push(format!("{}:{}: `{word}`", file.display(), number + 1));
                }
            }
        }
    }
    assert!(checked >= 22, "страж проверил мало файлов: {checked}");
    assert!(
        violations.is_empty(),
        "x86-сущности вне backend/target/platform: {violations:#?}"
    );
    // Backend действительно содержит регистры, а платформа — флаги тулчейна.
    let abi = read("src/backend/x86_64/abi.rs");
    assert!(abi.contains("\"rdi\"") && abi.contains("\"xmm0\""));
    let platform_src = read("src/platform/linux_x86_64.rs");
    assert!(platform_src.contains("SANDY_NASM") && platform_src.contains("noseparate-code"));
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Исходник без комментариев и без содержимого строковых литералов (строки
/// могут переноситься через `\`-продолжение, поэтому состояние сквозное).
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
fn platform_owns_toolchain() {
    // main.rs больше не знает про nasm/ld: ни Command::new, ни флагов тулчейна.
    let main_text = read("src/main.rs");
    let main_code = strip_code(&main_text);
    for forbidden in [
        "Command::new",
        "find_tool",
        "\"-f\"",
        "elf64",
        "noseparate-code",
    ] {
        assert!(
            !main_code.contains(forbidden),
            "main.rs всё ещё содержит `{forbidden}`"
        );
    }
    assert!(main_code.contains("platform::linux_x86_64::find_assembler"));
    assert!(main_code.contains("platform::linux_x86_64::link"));
    assert!(main_code.contains("backend::active().emit_ir"));

    // Платформенный модуль содержит тулчейн и константы окружения.
    let platform_src = read("src/platform/linux_x86_64.rs");
    for needle in [
        "ASSEMBLER_NAME: &str = \"nasm\"",
        "ASSEMBLER_ENV: &str = \"SANDY_NASM\"",
        "LINKER_NAME: &str = \"ld\"",
        "LINKER_ENV: &str = \"SANDY_LD\"",
        "\"-f\", \"elf64\"",
        "\"-s\", \"-z\", \"noseparate-code\"",
        "fn find_assembler()",
        "fn find_linker()",
        "fn assemble(",
        "fn link(",
    ] {
        assert!(
            platform_src.contains(needle),
            "в platform/linux_x86_64.rs нет `{needle}`"
        );
    }
    // Константы совпадают с теми, что видны в диагностиках.
    assert_eq!(platform::linux_x86_64::ASSEMBLER_NAME, "nasm");
    assert_eq!(platform::linux_x86_64::ASSEMBLER_ENV, "SANDY_NASM");
    assert_eq!(platform::linux_x86_64::LINKER_NAME, "ld");
    assert_eq!(platform::linux_x86_64::LINKER_ENV, "SANDY_LD");
}

#[test]
fn platform_toolchain_roundtrip() {
    use platform::linux_x86_64;
    let dir = workdir("toolchain");
    std::fs::copy(repo().join("examples/exit42.sl"), dir.join("exit42.sl")).unwrap();
    let out = run(&["-S", "exit42.sl"], &dir);
    assert!(out.status.success());

    let nasm = linux_x86_64::find_assembler().expect("nasm обязателен для тестов");
    let ld = linux_x86_64::find_linker().expect("ld обязателен для тестов");
    let asm = dir.join("exit42.asm");
    let obj = dir.join("exit42.o");
    let exe = dir.join("exit42");
    let exe_stripped = dir.join("exit42.stripped");

    let assembled = linux_x86_64::assemble(&nasm, &asm, &obj);
    assert!(
        assembled.ok && assembled.spawn_error.is_none(),
        "nasm: {:?} {}",
        assembled.spawn_error,
        assembled.stderr
    );
    assert!(obj.is_file());

    let linked = linux_x86_64::link(&ld, &obj, &exe, false);
    assert!(
        linked.ok && linked.spawn_error.is_none(),
        "ld: {:?} {}",
        linked.spawn_error,
        linked.stderr
    );
    let status = Command::new(&exe).status().expect("запуск ELF");
    assert_eq!(status.code(), Some(42));

    let linked_stripped = linux_x86_64::link(&ld, &obj, &exe_stripped, true);
    assert!(linked_stripped.ok && linked_stripped.spawn_error.is_none());
    let size_plain = std::fs::metadata(&exe).unwrap().len();
    let size_stripped = std::fs::metadata(&exe_stripped).unwrap().len();
    assert!(
        size_stripped < size_plain,
        "--strip не уменьшил ELF: {size_stripped} vs {size_plain}"
    );
    let status = Command::new(&exe_stripped).status().expect("запуск ELF");
    assert_eq!(status.code(), Some(42));

    // Несуществующий инструмент: ошибка запуска в ToolRun, не паника.
    let missing = linux_x86_64::assemble(Path::new("/nonexistent/nasm"), &asm, &obj);
    assert!(!missing.ok);
    assert!(missing.spawn_error.is_some());
    let missing_link = linux_x86_64::link(Path::new("/nonexistent/ld"), &obj, &exe, true);
    assert!(!missing_link.ok && missing_link.spawn_error.is_some());
}

#[test]
fn cli_toolchain_behaviour_unchanged() {
    // 1. Без тулчейна `-S` работает: nasm/ld не вызываются.
    let dir = workdir("cli_no_tools");
    std::fs::copy(repo().join("examples/exit42.sl"), dir.join("exit42.sl")).unwrap();
    let out = Command::new(BIN)
        .current_dir(&dir)
        .args(["-S", "exit42.sl"])
        .env("PATH", "/nonexistent")
        .env("HOME", "/nonexistent")
        .env("SANDY_NASM", "/nonexistent/nasm")
        .env("SANDY_LD", "/nonexistent/ld")
        .output()
        .expect("sandyc");
    assert!(
        out.status.success(),
        "-S без тулчейна: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("exit42.asm").is_file());

    // 2. Полная сборка без тулчейна: E_TOOL_NOT_FOUND/ToolNotFound с env/tool.
    let out = Command::new(BIN)
        .current_dir(&dir)
        .args(["--llm", "exit42.sl", "-o", "exit42.bin"])
        .env("PATH", "/nonexistent")
        .env("HOME", "/nonexistent")
        .env("SANDY_NASM", "/nonexistent/nasm")
        .env("SANDY_LD", "/nonexistent/ld")
        .output()
        .expect("sandyc");
    assert_eq!(out.status.code(), Some(1));
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("\"code\":\"E_TOOL_NOT_FOUND\""), "{report}");
    assert!(report.contains("\"tool\":\"nasm\""), "{report}");
    assert!(report.contains("\"env\":\"SANDY_NASM\""), "{report}");

    // 3. Полная сборка и запуск с реальным тулчейном по-прежнему дают код 42.
    let dir = workdir("cli_full");
    std::fs::copy(repo().join("examples/exit42.sl"), dir.join("exit42.sl")).unwrap();
    let out = run(&["exit42.sl", "-o", "exit42"], &dir);
    assert!(
        out.status.success(),
        "сборка: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status = Command::new(dir.join("exit42")).status().expect("запуск");
    assert_eq!(status.code(), Some(42));
}

#[test]
fn determinism_asm_elf() {
    let mut asms = Vec::new();
    let mut elfs = Vec::new();
    for name in ["det_a", "det_b"] {
        let dir = workdir(name);
        std::fs::copy(repo().join("examples/03_vec8f.sl"), dir.join("prog.sl")).unwrap();
        let out = run(&["prog.sl", "-o", "prog"], &dir);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        asms.push(std::fs::read(dir.join("prog.asm")).unwrap());
        elfs.push(std::fs::read(dir.join("prog")).unwrap());
    }
    assert_eq!(asms[0], asms[1], ".asm недетерминирован");
    assert_eq!(elfs[0], elfs[1], "ELF недетерминирован");
    assert!(!asms[0].is_empty() && !elfs[0].is_empty());
}

#[test]
fn stage_closed_in_docs() {
    let plans = read("docs/plans/README.md");
    assert!(plans.contains("stage-56.md"), "нет ссылки на план этапа 56");
    assert!(plans.contains("Этап **56"));
    let stage = read("docs/plans/stage-56.md");
    assert!(stage.contains("# Этап 56."));
    assert!(stage.contains("## Критерии приёмки"));
    let status = read("STATUS.md");
    let src_files: usize = status
        .lines()
        .find_map(|line| line.strip_prefix("- src_files: "))
        .and_then(|value| value.trim().parse().ok())
        .expect("в STATUS.md нет поля src_files");
    assert!(src_files >= 33, "src_files: {src_files}");
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 56"),
        "нет записи этапа 56 в results.md"
    );
    let rfc = read("docs/architecture/multi-target-design.md");
    assert!(rfc.contains("Этап 56"));
}
