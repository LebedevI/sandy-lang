//! Этап 55: `TargetDescription` — единый источник истины о цели сборки.
//!
//! Проверяет профиль `sandyc::target` (поля, регистровые пулы, отображение),
//! побайтовую неизменность `--dump-spec` (sha256 baseline), что `spec` и
//! `context` собирают раздел `target` из профиля, что заголовок `.asm` и
//! справка берутся из профиля, что тексты диагностик называют
//! микроархитектуру из профиля, и страж: вне `src/target/` в некомментарном
//! коде нет литералов цели.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::spec;
use sandyc::target;
use sandyc::target::{
    GPR_ALL, GPR_CALLEE_SAVED, GPR_CALLER_SAVED, GPR_SCRATCH, INT_POOL, INT_POOL8, INT_POOL16,
    INT_POOL32, SANDYBRIDGE, VEC_CALLER_SAVED, VEC_POOL, VEC_SCRATCH,
};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

/// Baseline `--dump-spec` (схема 3) после этапа 57: к `HEAD 0fc8a02` (37 371 Б,
/// `8a546eb9…`) добавлено ровно поле `capabilities.opt_report: true`.
const SPEC_BYTES: usize = 39_299;
const SPEC_SHA256: &str = "3bf6c45d573c47c49ba24864787bb2b3393c5abdc5c4e7af6dd5fcd0d7317b9a";
/// Baseline `.asm` для `examples/02_while_sum.sl` (кодоген не менялся).
const ASM_02_WHILE_SUM_SHA256: &str =
    "a2c910f102db71d9629187a94087302698930ecb5b5572f0bea90b8f33a3ef0e";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s55_{name}"));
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

fn json_array(items: &[&str]) -> String {
    let body: Vec<String> = items.iter().map(|item| format!("\"{item}\"")).collect();
    format!("[{}]", body.join(","))
}

/// Ожидаемый JSON `registers` (этап 61, E61-02).
fn expected_registers_json() -> String {
    let t = target::active();
    format!(
        "{{\"gpr_pool\":{},\"vec_pool\":{},\"allocatable_gpr\":{},\"allocatable_vec\":{},\"caller_saved\":{},\"callee_saved\":{},\"scratch\":{},\"vec_scratch\":{}}}",
        t.registers.gpr_pool,
        t.registers.vec_pool,
        t.registers.allocatable_gpr(),
        t.registers.allocatable_vec(),
        json_array(
            &t.registers
                .caller_saved
                .iter()
                .map(|r| r.name64)
                .collect::<Vec<_>>()
        ),
        json_array(
            &t.registers
                .callee_saved
                .iter()
                .map(|r| r.name64)
                .collect::<Vec<_>>()
        ),
        json_array(
            &t.registers
                .scratch
                .iter()
                .map(|r| r.name64)
                .collect::<Vec<_>>()
        ),
        json_array(t.registers.vec_scratch)
    )
}

fn expected_target_json() -> String {
    let t = target::active();
    format!(
        "{{\"os\":\"{}\",\"arch\":\"{}\",\"microarchitecture\":\"{}\",\"features\":{},\"forbidden\":{}}}",
        t.os,
        t.arch,
        t.microarch,
        json_array(t.features),
        json_array(t.forbidden)
    )
}

#[test]
fn profile_matches_contract() {
    let t = target::active();
    assert_eq!(t, &SANDYBRIDGE);
    assert_eq!(t.os, "linux");
    assert_eq!(t.arch, "x86_64");
    assert_eq!(t.arch_display, "x86-64");
    assert_eq!(t.microarch, "sandybridge");
    assert_eq!(t.microarch_display, "Sandy Bridge");
    assert_eq!(
        t.features.to_vec(),
        vec![
            "x86-64-v2",
            "AVX",
            "SSE4.2",
            "AES-NI",
            "PCLMULQDQ",
            "POPCNT"
        ]
    );
    assert_eq!(
        t.forbidden.to_vec(),
        vec!["AVX2", "FMA", "BMI1", "BMI2", "AVX-512", "VAES"]
    );
    assert_eq!(t.vector_width_bits, 256);
    assert_eq!(t.cache_line_bytes, 64);
    assert_eq!(t.abi, "System V AMD64 ABI");
    assert_eq!(t.asm_syntax, "NASM");
    assert_eq!(t.registers.gpr_pool, 14);
    assert_eq!(t.registers.vec_pool, 16);
    assert_eq!(t.display(), "x86-64 / Sandy Bridge");
    assert_eq!(
        t.asm_target_comment,
        "; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)"
    );
    // Регистровые пулы профиля (E61-02): явные списки и общее число.
    let registers = t.registers;
    assert_eq!(GPR_ALL.len(), registers.gpr_pool);
    assert_eq!(registers.caller_saved, GPR_CALLER_SAVED);
    assert_eq!(registers.callee_saved, GPR_CALLEE_SAVED);
    assert_eq!(registers.scratch, GPR_SCRATCH);
    assert_eq!(registers.vec_scratch, VEC_SCRATCH);
    assert_eq!(GPR_CALLER_SAVED.len(), 9);
    assert_eq!(GPR_CALLEE_SAVED.len(), 5);
    assert_eq!(GPR_SCRATCH.len(), 2);
    assert_eq!(registers.allocatable_gpr(), 12);
    assert_eq!(registers.allocatable_vec(), 14);
    assert_eq!(VEC_CALLER_SAVED.len(), t.registers.vec_pool);
    assert_eq!(VEC_POOL, t.registers.vec_pool);
    // Фактический пул текущего кодогена — прежние 9 caller-saved GPR
    // (поведение `.asm` не меняется до E61-03); ширины синхронны с PhysReg.
    assert_eq!(
        INT_POOL,
        ["rax", "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11"]
    );
    assert_eq!(INT_POOL.len(), GPR_CALLER_SAVED.len());
    assert_eq!(INT_POOL32[0], "eax");
    assert_eq!(INT_POOL16[0], "ax");
    assert_eq!(INT_POOL8[0], "al");
    assert_eq!(INT_POOL32.len(), INT_POOL.len());
    assert_eq!(INT_POOL16.len(), INT_POOL.len());
    assert_eq!(INT_POOL8.len(), INT_POOL.len());
    // Новые callee-saved регистры с формами имён 64/32/16/8.
    let new_regs: Vec<(&str, [&str; 4])> = GPR_CALLEE_SAVED
        .iter()
        .map(|reg| (reg.name64, reg.names()))
        .collect();
    assert_eq!(
        new_regs,
        vec![
            ("rbx", ["rbx", "ebx", "bx", "bl"]),
            ("r12", ["r12", "r12d", "r12w", "r12b"]),
            ("r13", ["r13", "r13d", "r13w", "r13b"]),
            ("r14", ["r14", "r14d", "r14w", "r14b"]),
            ("r15", ["r15", "r15d", "r15w", "r15b"]),
        ]
    );
    // `--dump-spec` экспортирует registers из профиля цели.
    assert_eq!(spec::registers_json(), expected_registers_json());
    // Ни один запрещённый набор не входит в разрешённые.
    for forbidden in t.forbidden {
        assert!(!t.features.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn dump_spec_matches_baseline() {
    let out = run(&["--dump-spec"], &repo());
    assert!(out.status.success());
    assert!(
        out.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.len(), SPEC_BYTES, "--dump-spec изменил размер");
    assert_eq!(
        sha256_hex(&out.stdout),
        SPEC_SHA256,
        "--dump-spec изменил байты"
    );
    let library = spec::dump();
    assert!(
        out.stdout.len() == library.len() + 1
            && out.stdout.starts_with(library.as_bytes())
            && out.stdout.last() == Some(&b'\n'),
        "CLI --dump-spec разошёлся с библиотечным dump(): CLI {} Б, dump() {} Б",
        out.stdout.len(),
        library.len()
    );
    // Два запуска детерминированы.
    let again = run(&["--dump-spec"], &repo());
    assert_eq!(out.stdout, again.stdout);
}

#[test]
fn spec_and_context_use_target_profile() {
    let text = spec::dump();
    let t = target::active();
    let target_json = expected_target_json();
    assert!(
        text.contains(&format!("\"target\":{target_json},")),
        "target не совпадает с профилем"
    );
    assert!(text.contains(&format!("\"forbidden\":{}", json_array(t.forbidden))));
    assert!(text.contains(&format!("\"instruction_sets\":{}", json_array(t.forbidden))));
    assert!(text.contains(&format!(
        "операции запрещённых для {} наборов отвергаются",
        t.microarch_display
    )));

    let dir = workdir("context");
    let out = run(&["--llm", "--context", "--token-budget", "200000"], &dir);
    assert!(out.status.success());
    let context = String::from_utf8_lossy(&out.stdout);
    assert!(
        context.contains(&format!("\"target\":{target_json}")),
        "context.target не собран из профиля"
    );
    assert!(context.contains("\"microarchitecture\":\"sandybridge\""));
}

#[test]
fn guard_no_target_literals_outside_target() {
    const TOKENS: &[&str] = &[
        "sandy bridge",
        "sandybridge",
        "x86-64-v2",
        "pclmulqdq",
        "aes-ni",
        "sse4.2",
        "popcnt",
    ];
    let src = repo().join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    files.sort();
    assert!(files.len() >= 24, "файлов src: {}", files.len());
    let target_dir = src.join("target");
    let mut checked = 0;
    let mut violations = Vec::new();
    for file in &files {
        if file.starts_with(&target_dir) {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        checked += 1;
        for (number, line) in text.lines().enumerate() {
            let code = strip_line_comment(line).to_lowercase();
            for token in TOKENS {
                if code.contains(token) {
                    violations.push(format!("{}:{}: `{token}`", file.display(), number + 1));
                }
            }
        }
    }
    assert!(checked >= 20, "страж проверил мало файлов: {checked}");
    assert!(
        violations.is_empty(),
        "литералы цели вне src/target/: {violations:#?}"
    );
    // Профиль на месте и содержит факты цели.
    let profile = read("src/target/sandybridge.rs");
    for marker in [
        "microarch_display: \"Sandy Bridge\"",
        "x86-64-v2",
        "PCLMULQDQ",
        "vector_width_bits: 256",
    ] {
        assert!(profile.contains(marker), "нет `{marker}` в профиле");
    }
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

/// Строка без комментария `//` (строковые литералы учитываются).
fn strip_line_comment(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index] as char;
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '/' && bytes.get(index + 1) == Some(&b'/') {
            break;
        } else {
            out.push(ch);
        }
        index += 1;
    }
    out
}

#[test]
fn asm_header_and_bytes_from_target() {
    let dir = workdir("asm_header");
    let source = repo().join("examples/02_while_sum.sl");
    std::fs::copy(&source, dir.join("02_while_sum.sl")).unwrap();
    let out = run(&["-S", "02_while_sum.sl"], &dir);
    assert!(
        out.status.success(),
        "сборка -S: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let asm = std::fs::read_to_string(dir.join("02_while_sum.asm")).unwrap();
    let lines: Vec<&str> = asm.lines().collect();
    let t = target::active();
    assert_eq!(lines[0], "; Сгенерировано компилятором SandyLang");
    assert_eq!(lines[1], t.asm_target_comment);
    assert_eq!(
        lines[2],
        format!("; Синтаксис: {}, {}", t.asm_syntax, t.abi)
    );
    assert_eq!(lines[4], "default rel");
    assert_eq!(
        sha256_hex(asm.as_bytes()),
        ASM_02_WHILE_SUM_SHA256,
        ".asm изменился относительно этапа 54"
    );
}

#[test]
fn usage_text_from_target() {
    let out = run(&["-h"], &repo());
    assert!(out.status.success());
    assert!(
        out.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap_or("");
    let t = target::active();
    assert_eq!(
        first,
        format!(
            "sandyc — компилятор SandyLang v{} ({})",
            env!("CARGO_PKG_VERSION"),
            t.display()
        )
    );
    assert!(text.contains("--dump-spec"));
    assert!(text.contains("-h, --help"));
}

#[test]
fn diagnostics_use_target_name() {
    let name = target::active().microarch_display;
    let dir = workdir("diagnostics");
    let probes = [
        ("avx2.add_epi32", "avx2"),
        ("fma.mul_ps", "fma"),
        ("bmi.tzcnt", "bmi"),
        ("avx512.add_ps", "avx512"),
    ];
    for (op, feature) in probes {
        let file = dir.join(format!("{feature}.sl"));
        std::fs::write(
            &file,
            format!(
                "(fn _start () void\n  (let (x i64) ({op} (avx.all_ones_ps) (avx.all_ones_ps)))\n  (sys.exit 0))\n"
            ),
        )
        .unwrap();
        let out = run(&["--llm", "--check", &format!("{feature}.sl")], &dir);
        assert_eq!(
            out.status.code(),
            Some(1),
            "операция {op} должна быть отвергнута"
        );
        let report = String::from_utf8_lossy(&out.stdout);
        assert!(report.contains("\"code\":\"E_SEMA_UNSUPPORTED_INSTRUCTION\""));
        assert!(report.contains(&format!("\"feature\":\"{feature}\"")));
        assert!(report.contains(&format!("\"recommendation\":\"{name} не поддерживает")));
        assert!(
            report.contains(&format!("{name} ")),
            "сообщение без имени микроархитектуры: {report}"
        );
    }
}

#[test]
fn stage_closed_in_docs() {
    let plans = read("docs/plans/README.md");
    assert!(plans.contains("stage-55.md"), "нет ссылки на план этапа 55");
    assert!(plans.contains("Этап **55"));
    let stage = read("docs/plans/stage-55.md");
    assert!(stage.contains("# Этап 55."));
    assert!(stage.contains("## Критерии приёмки"));
    let status = read("STATUS.md");
    let src_files: usize = status
        .lines()
        .find_map(|line| line.strip_prefix("- src_files: "))
        .and_then(|value| value.trim().parse().ok())
        .expect("в STATUS.md нет поля src_files");
    assert!(src_files >= 24, "src_files: {src_files}");
    assert!(status.contains("- target: linux/x86_64 (sandybridge;"));
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 55"),
        "нет записи этапа 55 в results.md"
    );
    let rfc = read("docs/architecture/multi-target-design.md");
    assert!(rfc.contains("Этап 55"));
}
