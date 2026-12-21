//! Этап 40: CI и воспроизводимость.
//!
//! Проверяется контракт инфраструктуры проверок:
//! * `scripts/check-elf.py` принимает настоящий бинарник `sandyc` (ELF64
//!   статический `EXEC` без libc) и отвергает ELF с запрещёнными на Sandy
//!   Bridge инструкциями (AVX2 `vpmulld ymm` и регистровый `vbroadcastss`);
//! * `scripts/check-determinism.sh` подтверждает побайтовое совпадение `.asm`
//!   и ELF двух прогонов `sandyc` в обоих режимах;
//! * `scripts/check-sandybridge.sh` пропускает профиль Sandy Bridge и
//!   отказывается на CPU с AVX2/FMA или без обязательных флагов;
//! * `.github/workflows/ci.yml` вызывает `scripts/ci.sh`, закрепляет Rust через
//!   `rust-toolchain.toml` и сохраняет repro-артефакты; shell-скрипты проходят
//!   `bash -n`.

use std::path::{Path, PathBuf};
use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_stage40_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

#[test]
fn elf_checker_accepts_compiled_program() {
    let dir = workdir("elf_ok");
    let src = dir.join("prog.sl");
    std::fs::copy(root().join("examples/03_vec8f.sl"), &src).unwrap();
    let exe = dir.join("prog");
    let build = Command::new(SANDYC)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "компиляция не удалась: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let out = Command::new("python3")
        .arg(root().join("scripts/check-elf.py"))
        .arg(&exe)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "check-elf отверг бинарник: {stderr}"
    );
    assert!(
        stdout.contains("нарушений 0"),
        "неожиданный вывод check-elf: {stdout}"
    );
}

#[test]
fn elf_checker_rejects_avx2_instructions() {
    let dir = workdir("elf_bad");
    let asm = dir.join("bad.asm");
    std::fs::write(
        &asm,
        "BITS 64\nglobal _start\nsection .text\n_start:\n    vpmulld ymm0, ymm1, ymm2\n    vbroadcastss xmm0, xmm1\n    vzeroupper\n    mov eax, 60\n    xor edi, edi\n    syscall\nsection .note.GNU-stack noalloc noexec nowrite progbits\n",
    )
    .unwrap();
    let obj = dir.join("bad.o");
    let exe = dir.join("bad");
    let nasm = Command::new("nasm")
        .args(["-f", "elf64"])
        .arg(&asm)
        .arg("-o")
        .arg(&obj)
        .output()
        .unwrap();
    assert!(
        nasm.status.success(),
        "nasm: {}",
        String::from_utf8_lossy(&nasm.stderr)
    );
    let ld = Command::new("ld")
        .arg("-o")
        .arg(&exe)
        .arg(&obj)
        .output()
        .unwrap();
    assert!(
        ld.status.success(),
        "ld: {}",
        String::from_utf8_lossy(&ld.stderr)
    );

    let out = Command::new("python3")
        .arg(root().join("scripts/check-elf.py"))
        .arg(&exe)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "check-elf обязан отвергнуть AVX2-бинарник, stderr: {stderr}"
    );
    assert!(
        stderr.contains("vpmulld") && stderr.contains("256-битная целочисленная AVX2"),
        "нет диагностики vpmulld ymm: {stderr}"
    );
    assert!(
        stderr.contains("vbroadcastss") && stderr.contains("vbroadcast из регистра"),
        "нет диагностики регистрового vbroadcastss: {stderr}"
    );
    assert!(stderr.contains("нарушений 2"), "неожиданный итог: {stderr}");
}

#[test]
fn determinism_script_compiles_twice() {
    let dir = workdir("determinism");
    let src = dir.join("vec.sl");
    std::fs::copy(root().join("examples/03_vec8f.sl"), &src).unwrap();
    let out = Command::new(root().join("scripts/check-determinism.sh"))
        .arg(&src)
        .env("SANDYC", SANDYC)
        .env("SANDY_CI_WORK", dir.join("work"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "check-determinism провалился:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("совпали (default, --bounds-check)"),
        "неожиданный вывод: {stdout}"
    );
    assert!(
        dir.join("work/determinism/vec/prog.asm").exists(),
        "скрипт не сохранил .asm временного прогона"
    );
}

#[test]
fn sandybridge_gate_checks_cpu_flags() {
    let dir = workdir("cpu_gate");
    let script = root().join("scripts/check-sandybridge.sh");

    let good = dir.join("cpuinfo_good");
    std::fs::write(
        &good,
        "processor\t: 0\nmodel name\t: Intel(R) Xeon(R) CPU E31270 @ 3.40GHz\nflags\t\t: fpu sse sse2 ssse3 sse4_1 sse4_2 av x aes pclmulqdq popcnt\n",
    )
    .unwrap();
    // Опечатка `av x` выше намеренно не должна проходить: проверим точные токены.
    let out = Command::new(&script)
        .arg("--cpu-only")
        .env("SANDY_CPUINFO", &good)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "гейт пропустил cpuinfo без точного флага avx"
    );

    std::fs::write(
        &good,
        "processor\t: 0\nmodel name\t: Intel(R) Xeon(R) CPU E31270 @ 3.40GHz\nflags\t\t: fpu sse sse2 ssse3 sse4_1 sse4_2 avx aes pclmulqdq popcnt\n",
    )
    .unwrap();
    let out = Command::new(&script)
        .arg("--cpu-only")
        .env("SANDY_CPUINFO", &good)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "гейт отверг Sandy Bridge: {stderr}"
    );
    assert!(
        stdout.contains("профиль Sandy Bridge подтверждён"),
        "неожиданный вывод: {stdout}"
    );

    let modern = dir.join("cpuinfo_modern");
    std::fs::write(
        &modern,
        "model name\t: Intel(R) Xeon(R) Platinum 8272CL\nflags\t\t: sse4_1 sse4_2 ssse3 avx avx2 fma aes pclmulqdq popcnt bmi1 bmi2\n",
    )
    .unwrap();
    let out = Command::new(&script)
        .arg("--cpu-only")
        .env("SANDY_CPUINFO", &modern)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "гейт пропустил современный CPU");
    assert!(
        stderr.contains("не-Sandy-Bridge") && stderr.contains("avx2") && stderr.contains("fma"),
        "нет диагностики запрещённых флагов: {stderr}"
    );
}

#[test]
fn ci_workflow_and_scripts_contract() {
    let workflow = std::fs::read_to_string(root().join(".github/workflows/ci.yml"))
        .expect("нет .github/workflows/ci.yml");
    for needle in [
        "push",
        "pull_request",
        "ubuntu-24.04",
        "actions/checkout@v4",
        "rust-toolchain.toml",
        "scripts/ci.sh",
        "actions/upload-artifact@v4",
        "target/ci-repro",
        "if: failure()",
    ] {
        assert!(
            workflow.contains(needle),
            "в workflow нет `{needle}`:\n{workflow}"
        );
    }

    let ci = std::fs::read_to_string(root().join("scripts/ci.sh")).unwrap();
    for needle in [
        "cargo fmt --check",
        "cargo build --release",
        "cargo test",
        "projects/*/*.sl",
        "examples/*.sl",
        "check-elf.py",
        "check-determinism.sh",
        "sldiff",
        "CI OK",
    ] {
        assert!(ci.contains(needle), "в scripts/ci.sh нет `{needle}`");
    }

    let toolchain = std::fs::read_to_string(root().join("rust-toolchain.toml")).unwrap();
    let channel = toolchain
        .lines()
        .find_map(|l| l.strip_prefix("channel = "))
        .map(|v| v.trim().trim_matches('"').to_string())
        .expect("в rust-toolchain.toml нет channel");
    assert!(
        channel.split('.').count() == 3
            && channel.chars().next().is_some_and(|c| c.is_ascii_digit()),
        "канал тулчейна не закреплён точной версией: {channel}"
    );

    for script in [
        "scripts/ci.sh",
        "scripts/check-determinism.sh",
        "scripts/check-sandybridge.sh",
        "scripts/diff-fuzz.sh",
    ] {
        let out = Command::new("bash")
            .arg("-n")
            .arg(root().join(script))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "bash -n {script}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let py = Command::new("python3")
        .args([
            "-c",
            "import ast, sys; ast.parse(open(sys.argv[1], encoding='utf-8').read())",
        ])
        .arg(root().join("scripts/check-elf.py"))
        .output()
        .unwrap();
    assert!(
        py.status.success(),
        "check-elf.py не компилируется: {}",
        String::from_utf8_lossy(&py.stderr)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for script in [
            "scripts/ci.sh",
            "scripts/check-determinism.sh",
            "scripts/check-sandybridge.sh",
            "scripts/check-elf.py",
        ] {
            let mode = std::fs::metadata(root().join(script))
                .unwrap_or_else(|_| panic!("нет {script}"))
                .permissions()
                .mode();
            assert!(
                mode & 0o111 != 0,
                "{script} не исполняемый (режим {mode:o})"
            );
        }
    }
}
