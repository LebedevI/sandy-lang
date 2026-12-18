//! Этап 34: режим `--check` останавливается после семантического анализа.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const VALID_SRC: &str = "(fn _start () void (sys.exit 0))\n";

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn check(dir: &Path, src: &str, extra: &[&str]) -> Output {
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    Command::new(BIN)
        .current_dir(dir)
        .arg(&file)
        .arg("--check")
        .args(extra)
        .env("SANDY_NASM", dir.join("missing-nasm"))
        .env("SANDY_LD", dir.join("missing-ld"))
        .output()
        .expect("компилятор не запустился")
}

fn assert_no_artifacts(dir: &Path) {
    for name in ["prog.asm", "prog.o", "prog"] {
        assert!(!dir.join(name).exists(), "создан артефакт {name}");
    }
}

#[test]
fn check_succeeds_without_tools_or_artifacts() {
    let d = workdir("s34_check_ok");
    let out = check(
        &d,
        VALID_SRC,
        &[
            "-v",
            "--no-inline",
            "--no-vec",
            "--vec-reduce",
            "--bounds-check",
        ],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[3/7]"), "stdout: {stdout}");
    assert!(!stdout.contains("[4/7]"), "stdout: {stdout}");
    assert_no_artifacts(&d);
}

#[test]
fn check_preserves_existing_artifacts() {
    let d = workdir("s34_check_preserve");
    for name in ["prog.asm", "prog.o", "prog"] {
        std::fs::write(d.join(name), format!("старый {name}")).unwrap();
    }
    let out = check(&d, VALID_SRC, &[]);
    assert!(out.status.success());
    for name in ["prog.asm", "prog.o", "prog"] {
        assert_eq!(
            std::fs::read_to_string(d.join(name)).unwrap(),
            format!("старый {name}")
        );
    }
}

#[test]
fn check_reports_frontend_errors_without_tools() {
    let cases = [
        (
            "lex",
            "(fn _start () void (sys.exit 0)) @\n",
            "недопустимый символ",
        ),
        (
            "parse",
            "(fn _start () void (sys.exit 0)\n",
            "синтаксических",
        ),
        (
            "sema",
            "(fn _start () void (sys.exit missing))\n",
            "семантических",
        ),
    ];
    for (name, src, expected) in cases {
        let d = workdir(&format!("s34_check_{name}"));
        let out = check(&d, src, &[]);
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_no_artifacts(&d);
    }
}

#[test]
fn check_conflicts_with_output_options() {
    for (name, extra) in [("asm", vec!["-S"]), ("output", vec!["-o", "custom-output"])] {
        let d = workdir(&format!("s34_check_conflict_{name}"));
        let out = check(&d, VALID_SRC, &extra);
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("несовместим"),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_no_artifacts(&d);
        assert!(!d.join("custom-output").exists());
    }
}
