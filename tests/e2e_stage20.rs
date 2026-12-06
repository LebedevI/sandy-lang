//! Этап 20: детерминированная генерация ассемблера и воспроизводимые сборки.
//!
//! Раньше порядок обхода `HashMap` (случайный seed на процесс) менял порядок
//! двух инструкций в `.asm` больших программ. Теперь все таблицы компилятора —
//! `BTreeMap`/`BTreeSet`: повторная компиляция того же `.sl` даёт байт-в-байт
//! идентичный `.asm` и идентичный ELF — как в обычном режиме, так и с
//! `--bounds-check`.
//!
//! Оговорка про путь: `nasm` пишет имя исходного `.asm` в таблицу символов ELF
//! (STT_FILE), поэтому побайтное равенство ELF проверяется при ОДНОМ и том же
//! пути к исходнику (два прогона подряд), а независимость от каталога
//! проверяется по тексту `.asm` — он путей не содержит.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

/// Копирует исходник в `dir` и компилирует его. Возвращает (текст .asm, ELF).
fn build(dir: &Path, src_rel: &str, extra: &[&str]) -> (String, Vec<u8>) {
    let src_abs = Path::new(ROOT).join(src_rel);
    let file = dir.join("prog.sl");
    std::fs::copy(&src_abs, &file).unwrap_or_else(|e| panic!("нет {}: {e}", src_abs.display()));
    let exe = dir.join("prog");
    let out = Command::new(BIN)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция {} не удалась:\n{}",
        src_rel,
        String::from_utf8_lossy(&out.stderr)
    );
    let asm = std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm");
    let elf = std::fs::read(&exe).expect("нет ELF");
    (asm, elf)
}

/// Два прогона компилятора на ОДНОМ И ТОМ ЖЕ пути дают одинаковые .asm и ELF.
fn assert_reproducible(name: &str, src_rel: &str, extra: &[&str]) {
    let src_dir = workdir(&format!("{name}_src"));
    let out_a = workdir(&format!("{name}_a"));
    let out_b = workdir(&format!("{name}_b"));

    // Исходник лежит по одному пути, меняется только -o.
    let src_file = src_dir.join("prog.sl");
    std::fs::copy(Path::new(ROOT).join(src_rel), &src_file)
        .unwrap_or_else(|e| panic!("нет {src_rel}: {e}"));

    let run = |out_dir: &Path| -> (String, Vec<u8>) {
        let exe = out_dir.join("prog");
        let out = Command::new(BIN)
            .arg(&src_file)
            .arg("-o")
            .arg(&exe)
            .args(extra)
            .output()
            .expect("компилятор не запустился");
        assert!(
            out.status.success(),
            "компиляция {src_rel} не удалась:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // .asm всегда кладётся рядом с исходником — забираем копию.
        let asm = std::fs::read_to_string(src_dir.join("prog.asm")).expect("нет .asm");
        let elf = std::fs::read(&exe).expect("нет ELF");
        (asm, elf)
    };

    let (asm_a, elf_a) = run(&out_a);
    let (asm_b, elf_b) = run(&out_b);

    assert!(!asm_a.is_empty(), "пустой .asm");
    assert_eq!(
        asm_a, asm_b,
        "{src_rel} (режим {extra:?}): .asm различается между запусками"
    );
    assert_eq!(
        elf_a.len(),
        elf_b.len(),
        "{src_rel} (режим {extra:?}): размер ELF различается"
    );
    assert_eq!(
        elf_a, elf_b,
        "{src_rel} (режим {extra:?}): ELF различается между запусками"
    );
}

#[test]
fn raytracer_is_reproducible() {
    assert_reproducible("det_rt", "projects/raytracer/raytracer.sl", &[]);
}

#[test]
fn raytracer_bounds_check_is_reproducible() {
    assert_reproducible(
        "det_rt_bc",
        "projects/raytracer/raytracer.sl",
        &["--bounds-check"],
    );
}

#[test]
fn http_server_is_reproducible() {
    assert_reproducible("det_http", "projects/http_server/http_server.sl", &[]);
}

#[test]
fn http_server_bounds_check_is_reproducible() {
    assert_reproducible(
        "det_http_bc",
        "projects/http_server/http_server.sl",
        &["--bounds-check"],
    );
}

/// Текст `.asm` не зависит от каталога, куда положили исходник: в него не
/// просачиваются ни пути, ни имена временных файлов.
#[test]
fn asm_does_not_depend_on_path() {
    let a = workdir("det_path_a");
    let b = workdir("det_path_b");
    let (asm_a, _) = build(&a, "examples/03_vec8f.sl", &[]);
    let (asm_b, _) = build(&b, "examples/03_vec8f.sl", &[]);
    assert_eq!(asm_a, asm_b, "путь к исходнику влияет на .asm");
    assert!(!asm_a.contains("det_path_"), "в .asm попал путь сборки");
}
