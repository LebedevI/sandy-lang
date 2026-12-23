//! Лимиты недоверенного ввода и безопасные временные файлы (этап 50).
//!
//! Единственное место, где читается исходник с жёстким пределом размера
//! (`MAX_SOURCE_BYTES`, действует всегда), создаются приватные временные
//! каталоги верификатора (`TempDir`, права 0700, RAII-удаление) и пишутся
//! файлы repro без перезаписи и без выхода за каталог (`write_new`,
//! `safe_stem`). Внешних крейтов нет — только `std` и POSIX-права.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};

/// Жёсткий предел размера входного `.sl` (2 МиБ). Действует для `sandyc`,
/// `slref` и верификатора; больше не настраивается (см. SPEC §10.4).
pub const MAX_SOURCE_BYTES: u64 = 2_097_152;

fn io_diagnostic(
    path: &Path,
    reason: &'static str,
    message: String,
    extra: &[(&'static str, String)],
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(DiagnosticCode::Io, Stage::Io, None, message)
        .with_detail("operation", "read")
        .with_detail("path", path.display().to_string())
        .with_detail("reason", reason);
    for (key, value) in extra {
        diagnostic = diagnostic.with_detail(key, value.clone());
    }
    diagnostic
}

/// Прочитать исходник `.sl` не более `MAX_SOURCE_BYTES` байт.
///
/// Чтение останавливается на `MAX_SOURCE_BYTES + 1` байте (`Read::take`),
/// поэтому гигантский файл не разрастается в памяти. Ошибки —
/// `E_IO` (`details.operation="read"`, `path`, `reason` ∈ `too_large` /
/// `invalid_utf8` / `not_found` / `permission_denied` / `io_error`;
/// для `too_large` дополнительно `details.limit`).
pub fn read_source_limited(path: &Path) -> Result<String, Diagnostic> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            let reason = match error.kind() {
                io::ErrorKind::NotFound => "not_found",
                io::ErrorKind::PermissionDenied => "permission_denied",
                _ => "io_error",
            };
            let message = format!("не удалось прочитать `{}`: {error}", path.display());
            return Err(io_diagnostic(path, reason, message, &[]));
        }
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes) {
        let message = format!("не удалось прочитать `{}`: {error}", path.display());
        return Err(io_diagnostic(path, "io_error", message, &[]));
    }
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        let message = format!(
            "файл `{}` слишком большой: превышен лимит {MAX_SOURCE_BYTES} байт",
            path.display()
        );
        return Err(io_diagnostic(
            path,
            "too_large",
            message,
            &[("limit", MAX_SOURCE_BYTES.to_string())],
        ));
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(_) => {
            let message = format!("файл `{}` не является корректным UTF-8", path.display());
            Err(io_diagnostic(path, "invalid_utf8", message, &[]))
        }
    }
}

/// Приватный временный каталог (0700) с RAII-удалением: `Drop` делает
/// `remove_dir_all`. Имя — `sandyc-verify-<pid>-<nanos>-<attempt>` в
/// `std::env::temp_dir()`, создание через `create_dir` (не идёт по
/// существующему симлинку, коллизия — следующая попытка).
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new() -> io::Result<TempDir> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for attempt in 0..32u32 {
            let path = base.join(format!("sandyc-verify-{pid}-{nanos}-{attempt}"));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
                    return Ok(TempDir { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "не удалось создать приватный временный каталог",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Безопасное имя (stem) для файлов repro: только ASCII `[A-Za-z0-9_-]`,
/// не длиннее 40 символов; пустой результат — `"program"`. Никогда не
/// содержит `/`, `\`, `..` и NUL.
pub fn safe_stem(input: &Path) -> String {
    let raw = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "program".to_string()
    } else {
        cleaned
    }
}

/// Записать новый файл в каталог `dir` без перезаписи и без перехода по
/// симлинку (`create_new(true)`): если имя занято, пробуются суффиксы
/// `.1`..`.99`. Имя с `/`, `\`, `..` или NUL отвергается.
pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "недопустимое имя файла repro",
        ));
    }
    for attempt in 0..100u32 {
        let candidate = if attempt == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{name}.{attempt}"))
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return Ok(candidate);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "все имена repro заняты",
    ))
}

#[cfg(test)]
mod tests {
    use super::{MAX_SOURCE_BYTES, TempDir, read_source_limited, safe_stem, write_new};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sandyc-limits-unit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_source_limited_accepts_exact_limit_and_rejects_limit_plus_one() {
        let dir = scratch_dir("size");
        let exact = dir.join("exact.sl");
        let text = "a".repeat(MAX_SOURCE_BYTES as usize);
        fs::write(&exact, &text).unwrap();
        let got = read_source_limited(&exact).expect("файл ровно 2 МиБ обязан читаться");
        assert_eq!(got.len() as u64, MAX_SOURCE_BYTES);

        let over = dir.join("over.sl");
        let mut bytes = text.into_bytes();
        bytes.push(b' ');
        fs::write(&over, &bytes).unwrap();
        let diagnostic = read_source_limited(&over).expect_err("2 МиБ + 1 байт обязан отвергаться");
        assert_eq!(diagnostic.code.as_str(), "E_IO");
        assert_eq!(
            diagnostic.details.get("reason").map(String::as_str),
            Some("too_large")
        );
        assert_eq!(
            diagnostic.details.get("limit").map(String::as_str),
            Some("2097152")
        );
    }

    #[test]
    fn read_source_limited_reports_reasons_without_panic() {
        let dir = scratch_dir("reasons");

        let missing = read_source_limited(&dir.join("nope.sl")).unwrap_err();
        assert_eq!(
            missing.details.get("reason").map(String::as_str),
            Some("not_found")
        );

        let bad = dir.join("bad.sl");
        fs::write(&bad, [0xff, 0xfe, b'\n']).unwrap();
        let invalid = read_source_limited(&bad).unwrap_err();
        assert_eq!(
            invalid.details.get("reason").map(String::as_str),
            Some("invalid_utf8")
        );

        // Каталог вместо файла: read даёт ошибку, паники нет.
        let as_dir = read_source_limited(&dir).unwrap_err();
        assert!(
            matches!(
                as_dir.details.get("reason").map(String::as_str),
                Some("io_error") | Some("not_found") | Some("permission_denied")
            ),
            "{:?}",
            as_dir.details
        );
    }

    #[test]
    fn temp_dir_is_private_and_removed_on_drop() {
        let path;
        {
            let temp = TempDir::new().expect("создание TempDir");
            path = temp.path().to_path_buf();
            assert!(path.is_dir());
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "права TempDir: {mode:o}");
            fs::write(path.join("x"), b"1").unwrap();
        }
        assert!(!path.exists(), "TempDir должен удаляться в Drop");
    }

    #[test]
    fn safe_stem_filters_path_characters() {
        assert_eq!(safe_stem(Path::new("main.sl")), "main");
        assert_eq!(safe_stem(Path::new("/etc/../../passwd.sl")), "passwd");
        assert_eq!(safe_stem(Path::new("..")), "program");
        assert_eq!(safe_stem(Path::new("\"\\\n.sl")), "program");
        let long = format!("{}.sl", "a".repeat(80));
        assert_eq!(safe_stem(Path::new(&long)).len(), 40);
    }

    #[test]
    fn write_new_never_overwrites_or_follows_symlinks() {
        let dir = scratch_dir("write_new");
        let outside = dir.join("outside.txt");
        fs::write(&outside, b"keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("a.sl")).unwrap();

        let first = write_new(&dir, "a.sl", b"one").unwrap();
        assert_eq!(first, dir.join("a.sl.1"));
        let second = write_new(&dir, "a.sl", b"two").unwrap();
        assert_eq!(second, dir.join("a.sl.2"));
        assert_eq!(
            fs::read(&outside).unwrap(),
            b"keep",
            "симлинк-цель не тронута"
        );
        assert_eq!(fs::read(&first).unwrap(), b"one");

        assert!(write_new(&dir, "../escape.sl", b"x").is_err());
        assert!(write_new(&dir, "sub/dir.sl", b"x").is_err());
    }
}
