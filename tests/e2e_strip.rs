//! `--strip`: минимальный ELF (без таблицы символов и без раздельных страниц
//! кода/данных).
//!
//! Проверяется:
//! * `--strip` уменьшает файл, убирает `.symtab`, но бинарник запускается и
//!   возвращает тот же код; сборка детерминирована и проходит ISA-гейт;
//! * без флага таблица символов на месте (на неё опираются тесты раскладки);
//! * `--strip` конфликтует с `--dump-spec`/`--context`/`--dump-capabilities`
//!   (`E_CLI_CONFLICT`) и не действует с `-S`/`--check` (компоновки нет).

use std::path::{Path, PathBuf};
use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

const SRC: &str = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 7)
  (sys.exit (load.i64 buf 0)))
"#;

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_strip_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn build(dir: &Path, flags: &[&str], out: &str) -> PathBuf {
    let src = dir.join("prog.sl");
    if !src.exists() {
        std::fs::write(&src, SRC).unwrap();
    }
    let exe = dir.join(out);
    let result = Command::new(SANDYC)
        .args(flags)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("sandyc не запустился");
    assert!(
        result.status.success(),
        "сборка {flags:?} не удалась: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    exe
}

fn readelf(exe: &Path, flag: &str) -> String {
    let out = Command::new("readelf")
        .arg(flag)
        .arg(exe)
        .output()
        .expect("readelf не запустился");
    assert!(out.status.success(), "readelf {flag} завершился с ошибкой");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_code(exe: &Path) -> Option<i32> {
    Command::new(exe)
        .status()
        .expect("бинарник не запустился")
        .code()
}

#[test]
fn strip_shrinks_elf_and_keeps_behavior() {
    let dir = workdir("size");
    let plain = build(&dir, &[], "plain");
    let stripped = build(&dir, &["--strip"], "stripped");

    let plain_size = std::fs::metadata(&plain).unwrap().len();
    let stripped_size = std::fs::metadata(&stripped).unwrap().len();
    assert!(
        stripped_size < plain_size,
        "--strip не уменьшил файл: {plain_size} -> {stripped_size}"
    );

    // Без флага символы на месте, с флагом — ни таблицы, ни строк.
    let plain_sections = readelf(&plain, "-SW");
    let stripped_sections = readelf(&stripped, "-SW");
    assert!(plain_sections.contains(".symtab"), "{plain_sections}");
    assert!(readelf(&plain, "-sW").contains("buf_1"));
    assert!(
        !stripped_sections.contains(".symtab"),
        "{stripped_sections}"
    );
    assert!(
        !stripped_sections.contains(".strtab"),
        "{stripped_sections}"
    );

    // Поведение то же, ISA Sandy Bridge та же.
    assert_eq!(run_code(&plain), Some(7));
    assert_eq!(run_code(&stripped), Some(7));
    let check = Command::new("python3")
        .arg(Path::new(ROOT).join("scripts/check-elf.py"))
        .arg(&stripped)
        .output()
        .expect("python3 не запустился");
    assert!(
        check.status.success(),
        "check-elf отверг --strip ELF: {}",
        String::from_utf8_lossy(&check.stdout) + String::from_utf8_lossy(&check.stderr)
    );

    // Детерминизм: две сборки --strip побайтно совпадают.
    let again = build(&dir, &["--strip"], "stripped2");
    assert_eq!(
        std::fs::read(&stripped).unwrap(),
        std::fs::read(&again).unwrap(),
        "ELF двух сборок --strip различается"
    );
}

#[test]
fn strip_cli_contract() {
    let dir = workdir("cli");
    std::fs::write(dir.join("prog.sl"), SRC).unwrap();
    let src = dir.join("prog.sl");

    // Конфликты с режимами без компоновки.
    for flag in ["--dump-spec", "--dump-capabilities"] {
        let out = Command::new(SANDYC)
            .args(["--llm", flag, "--strip"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(2), "{flag}: {stdout}");
        assert!(
            stdout.contains("E_CLI_CONFLICT") && stdout.contains("--strip"),
            "{flag}: {stdout}"
        );
    }
    let out = Command::new(SANDYC)
        .args(["--llm", "--context", "--strip"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains("E_CLI_CONFLICT"), "{stdout}");

    // С -S и --check компоновки нет: флаг принимается и ни на что не влияет.
    let asm = Command::new(SANDYC)
        .args(["-S", "--strip"])
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(
        asm.status.code(),
        Some(0),
        "-S --strip: {}",
        String::from_utf8_lossy(&asm.stderr)
    );
    assert!(
        String::from_utf8_lossy(&asm.stdout)
            .trim()
            .ends_with(".asm")
    );
    let check = Command::new(SANDYC)
        .args(["--check", "--strip"])
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(0),
        "--check --strip: {}",
        String::from_utf8_lossy(&check.stderr)
    );
}
