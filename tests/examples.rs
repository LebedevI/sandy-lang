//! Регрессия по документации: каждый пример из `examples/` должен давать
//! ровно тот код возврата, который обещан в SPEC.md.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandy-lang");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// (файл, ожидаемый код возврата)
const CASES: &[(&str, i32)] = &[
    ("exit42.sl", 42),       // SPEC 11.1
    ("02_while_sum.sl", 45), // SPEC 11.2
    ("03_vec8f.sl", 0),      // SPEC 11.3
    ("04_vec4d.sl", 20),     // SPEC 11.4
    ("05_vec4i.sl", 2),      // SPEC 11.5
];

fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("examples")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

#[test]
fn every_documented_example_matches_spec() {
    for (file, want) in CASES {
        let src_path = Path::new(ROOT).join("examples").join(file);
        let src = std::fs::read_to_string(&src_path)
            .unwrap_or_else(|e| panic!("нет {}: {e}", src_path.display()));

        let dir = tmp(&file.replace('.', "_"));
        let local = dir.join("prog.sl");
        std::fs::write(&local, &src).unwrap();

        let out = Command::new(BIN)
            .arg(&local)
            .output()
            .expect("компилятор не запустился");
        assert!(
            out.status.success(),
            "пример {file} не компилируется:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let run = Command::new(dir.join("prog"))
            .output()
            .expect("ELF не запустился");
        let code = run.status.code().expect("процесс убит сигналом");
        assert_eq!(
            code, *want,
            "пример {file}: ожидался код {want}, получен {code}"
        );
    }
}
