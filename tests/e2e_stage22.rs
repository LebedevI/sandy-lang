//! Этап 23: автономный ML-рантайм — `export_model` (обучение + запись
//! `model.slm`) и `ml_infer` (mmap, проверка magic/CRC32C, инференс на 4 ядрах).

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const PROJ: &str = env!("CARGO_MANIFEST_DIR");

/// CRC32C (Castagnoli) — независимая реализация для сверки с `sse4.crc32_u64`.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

/// Компилирует программу проекта в `dir`, возвращает путь к ELF.
fn build(dir: &Path, project: &str, extra: &[&str]) -> PathBuf {
    // Компилятор кладёт .asm рядом с ИСХОДНИКОМ, поэтому каждый тест
    // компилирует свою копию: иначе параллельные тесты затирают друг другу
    // один и тот же `projects/ml_runtime/*.asm`.
    let src = dir.join(project);
    std::fs::copy(
        Path::new(PROJ).join("projects/ml_runtime").join(project),
        &src,
    )
    .expect("не удалось скопировать исходник");
    let exe = dir.join(project.trim_end_matches(".sl"));
    let out = Command::new(BIN)
        .current_dir(dir)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция {project} не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}

fn run(exe: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(exe)
        .current_dir(exe.parent().unwrap())
        .args(args)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Экспортирует модель в `<dir>/model.slm` и возвращает путь.
fn export(dir: &Path, extra: &[&str]) -> PathBuf {
    let exe = build(dir, "export_model.sl", extra);
    let model = dir.join("model.slm");
    let (code, out, err) = run(&exe, &[model.to_str().unwrap()]);
    assert_eq!(code, 0, "export_model упал: {err}");
    assert!(
        out.contains("accuracy = 100.0%"),
        "обучение не вышло на 100%:\n{out}"
    );
    model
}

/// Формат файла: 18 752 байта, magic, размер блока и CRC32C весов.
#[test]
fn export_writes_valid_model_file() {
    let d = workdir("s23_export");
    let model = export(&d, &[]);
    let data = std::fs::read(&model).expect("файл модели не создан");

    assert_eq!(data.len(), 18752, "размер файла модели");
    assert_eq!(data.len() % 64, 0, "размер файла кратен 64-байтной линии");

    let magic = u64::from_le_bytes(data[0..8].try_into().unwrap());
    let block = u64::from_le_bytes(data[8..16].try_into().unwrap());
    let crc = u64::from_le_bytes(data[16..24].try_into().unwrap());
    let reserve = u64::from_le_bytes(data[24..32].try_into().unwrap());

    assert_eq!(magic, 0x4D4C_535F_5944_4E53, "magic SNDY_SLM");
    assert_eq!(block, 18720, "размер блока весов");
    assert_eq!(reserve, 0, "резерв заголовка");
    assert_eq!(
        crc as u32,
        crc32c(&data[32..]),
        "аппаратный CRC32C не совпал с независимой реализацией"
    );
}

/// Инференс: валидация проходит, контрольный прогон 8/8, сумма = 3 500 000.
#[test]
fn infer_validates_and_predicts() {
    let d = workdir("s23_infer");
    let model = export(&d, &[]);
    let exe = build(&d, "ml_infer.sl", &[]);
    let (code, out, err) = run(&exe, &[model.to_str().unwrap()]);
    assert_eq!(code, 0, "ml_infer упал: {err}");
    assert!(out.contains("magic  = SNDY_SLM ok"), "нет проверки magic");
    assert!(out.contains("(ok)"), "нет проверки CRC32C");
    assert!(
        out.contains("8 of 8 classes correct"),
        "контрольный прогон не 8/8:\n{out}"
    );
    assert!(
        out.contains("sum of predicted classes (expect 3500000): 3500000"),
        "неверная сумма предсказаний:\n{out}"
    );
}

/// Один испорченный бит в весах — мгновенный отказ по CRC32C с кодом 2.
#[test]
fn infer_rejects_corrupted_weights() {
    let d = workdir("s23_corrupt");
    let model = export(&d, &[]);
    let mut data = std::fs::read(&model).unwrap();
    data[5000] ^= 0x01;
    std::fs::write(&model, &data).unwrap();

    let exe = build(&d, "ml_infer.sl", &[]);
    let (code, _out, err) = run(&exe, &[model.to_str().unwrap()]);
    assert_eq!(code, 2, "ожидался код возврата 2, stderr: {err}");
    assert!(
        err.contains("CRC32C mismatch"),
        "нет сообщения о повреждении: {err}"
    );
}

/// Подменённый magic ловится до всякой арифметики.
#[test]
fn infer_rejects_bad_magic() {
    let d = workdir("s23_magic");
    let model = export(&d, &[]);
    let mut data = std::fs::read(&model).unwrap();
    data[0] = b'X';
    std::fs::write(&model, &data).unwrap();

    let exe = build(&d, "ml_infer.sl", &[]);
    let (code, _out, err) = run(&exe, &[model.to_str().unwrap()]);
    assert_eq!(code, 2, "ожидался код возврата 2, stderr: {err}");
    assert!(err.contains("bad magic"), "нет сообщения о magic: {err}");
}

/// Файл неверной длины отвергается по fstat.
#[test]
fn infer_rejects_wrong_size() {
    let d = workdir("s23_size");
    let model = export(&d, &[]);
    let data = std::fs::read(&model).unwrap();
    std::fs::write(&model, &data[..18751]).unwrap();

    let exe = build(&d, "ml_infer.sl", &[]);
    let (code, _out, err) = run(&exe, &[model.to_str().unwrap()]);
    assert_eq!(code, 2, "ожидался код возврата 2, stderr: {err}");
    assert!(
        err.contains("bad file size"),
        "нет сообщения о размере: {err}"
    );
}

/// Обе программы работают с --bounds-check: запись файла и чтение весов
/// из mmap-страницы не должны давать ложный PANIC.
#[test]
fn bounds_check_keeps_runtime_working() {
    let d = workdir("s23_bc");
    let model = export(&d, &["--bounds-check"]);
    let exe = build(&d, "ml_infer.sl", &["--bounds-check"]);
    let (code, out, err) = run(&exe, &[model.to_str().unwrap()]);
    assert_eq!(code, 0, "ml_infer --bounds-check упал: {err}");
    assert!(!err.contains("PANIC"), "ложный PANIC: {err}");
    assert!(
        out.contains("8 of 8 classes correct") && out.contains("expect 3500000): 3500000"),
        "неверный результат под --bounds-check:\n{out}"
    );
}
