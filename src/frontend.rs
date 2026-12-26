//! Загрузка модуля с импортами (этап 54, E54-05).
//!
//! Директива верхнего уровня `(import "<относительный путь>")` подключает
//! другой файл в один общий модуль: top-level `fn`/`inline fn`/`const`
//! импортируемого файла доступны как свои. Путь разрешается относительно
//! каталога файла с директивой; абсолютные пути и NUL запрещены. Повторный
//! импорт того же канонического пути игнорируется (однократное включение),
//! цикл — `E_IO` (`reason="cycle"`).
//!
//! Каждый файл получает `Span.file_id` (0 — вход, 1.. — импорты); позиция
//! остаётся строкой/колонкой файла, а `annotate_origin` добавляет в
//! диагностики импортированных файлов `details.origin_file` — путь импорта
//! в том виде, как он написан в директиве.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::{ConstDef, FnDef, ImportDef, Program, Span};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::limits::read_source_limited;
use crate::{lexer, parser};

/// Файл, участвующий в сборке модуля. `id` совпадает со `Span.file_id`.
#[derive(Clone, Debug)]
pub struct SourceFile {
    pub id: u32,
    /// Разрешённый путь на диске (для входного файла — как передан).
    pub path: PathBuf,
    /// Путь импорта как в директиве; `None` для входного файла.
    pub origin: Option<String>,
}

type LoadError = Diagnostic;

fn import_error(
    span: Span,
    reason: &'static str,
    message: String,
    path: &str,
    extra: &[(&'static str, String)],
) -> LoadError {
    let mut diagnostic = Diagnostic::source(DiagnosticCode::Io, Stage::Io, span, message)
        .with_detail("operation", "import")
        .with_detail("reason", reason)
        .with_detail("path", path);
    for (key, value) in extra {
        diagnostic = diagnostic.with_detail(*key, value.clone());
    }
    diagnostic
}

struct Loader {
    files: Vec<SourceFile>,
    index: BTreeMap<PathBuf, u32>,
    active: Vec<PathBuf>,
    chain: Vec<String>,
}

impl Loader {
    fn new() -> Self {
        Loader {
            files: Vec::new(),
            index: BTreeMap::new(),
            active: Vec::new(),
            chain: Vec::new(),
        }
    }

    /// Добавить `origin_file` к диагностикам импортированных файлов.
    fn annotate(&self, mut diags: Vec<Diagnostic>) -> Vec<Diagnostic> {
        annotate_origin(&mut diags, &self.files);
        diags
    }

    fn load_file(
        &mut self,
        path: &Path,
        src: &str,
        file_id: u32,
    ) -> Result<(Vec<FnDef>, Vec<ConstDef>), Vec<LoadError>> {
        let tokens = match lexer::tokenize_file(src, file_id) {
            Ok(tokens) => tokens,
            Err(errs) => return Err(self.annotate(errs)),
        };
        let prog = match parser::parse(&tokens) {
            Ok(prog) => prog,
            Err(errs) => return Err(self.annotate(errs)),
        };
        let dir = path.parent().unwrap_or_else(|| Path::new("."));

        // Свои объявления идут раньше импортированных: дубликат в импорте
        // получает `origin_file` этого импорта, а порядок файлов совпадает
        // с порядком `file_id` (0 — вход, далее DFS).
        let mut fns = prog.fns;
        let mut consts = prog.consts;

        for imp in &prog.imports {
            let (child_fns, child_consts) = self.load_import(imp, dir)?;
            fns.extend(child_fns);
            consts.extend(child_consts);
        }
        Ok((fns, consts))
    }

    fn load_import(
        &mut self,
        imp: &ImportDef,
        dir: &Path,
    ) -> Result<(Vec<FnDef>, Vec<ConstDef>), Vec<LoadError>> {
        let written = imp.path.as_str();
        if written.contains('\0') {
            return Err(self.annotate(vec![import_error(
                imp.span,
                "nul_in_path",
                "путь импорта содержит NUL-символ".to_string(),
                &written.replace('\0', "\\0"),
                &[],
            )]));
        }
        if Path::new(written).is_absolute() {
            return Err(self.annotate(vec![import_error(
                imp.span,
                "absolute_path",
                format!("путь импорта `{written}` должен быть относительным"),
                written,
                &[],
            )]));
        }

        let resolved = dir.join(written);
        let canonical = fs::canonicalize(&resolved).ok();

        if let Some(canon) = &canonical {
            if let Some(pos) = self.active.iter().position(|p| p == canon) {
                let mut chain: Vec<String> = self.chain[pos..].to_vec();
                chain.push(written.to_string());
                return Err(self.annotate(vec![import_error(
                    imp.span,
                    "cycle",
                    format!("циклический импорт `{written}`: {}", chain.join(" -> ")),
                    written,
                    &[("chain", chain.join(" -> "))],
                )]));
            }
            if self.index.contains_key(canon) {
                // Повторный импорт того же канонического пути — однократное
                // включение, объявления уже в общем модуле.
                return Ok((Vec::new(), Vec::new()));
            }
        }

        let child_src = match read_source_limited(&resolved) {
            Ok(src) => src,
            Err(err) => {
                let reason = err
                    .details
                    .get("reason")
                    .map(|s| match s.as_str() {
                        "not_found" => "not_found",
                        "permission_denied" => "permission_denied",
                        "too_large" => "too_large",
                        "invalid_utf8" => "invalid_utf8",
                        _ => "io_error",
                    })
                    .unwrap_or("io_error");
                return Err(self.annotate(vec![import_error(
                    imp.span,
                    reason,
                    format!("не удалось импортировать `{written}`: {}", err.message),
                    written,
                    &[("resolved", resolved.display().to_string())],
                )]));
            }
        };

        let canon = canonical.unwrap_or_else(|| resolved.clone());
        let child_id = self.files.len() as u32;
        self.files.push(SourceFile {
            id: child_id,
            path: resolved.clone(),
            origin: Some(written.to_string()),
        });
        self.index.insert(canon.clone(), child_id);
        self.active.push(canon);
        self.chain.push(written.to_string());
        let result = self.load_file(&resolved, &child_src, child_id);
        self.active.pop();
        self.chain.pop();
        result
    }
}

/// Загрузить программу с импортами. Возвращает объединённый `Program`
/// (свои объявления файла, затем импортированные в порядке директив) и
/// таблицу файлов; при ошибке — диагностики (у импортированных уже есть
/// `details.origin_file`).
pub fn load_module(entry: &Path) -> Result<(Program, Vec<SourceFile>), Vec<Diagnostic>> {
    let src = match read_source_limited(entry) {
        Ok(src) => src,
        Err(diagnostic) => return Err(vec![diagnostic]),
    };
    let canonical = fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    let mut loader = Loader::new();
    loader.files.push(SourceFile {
        id: 0,
        path: entry.to_path_buf(),
        origin: None,
    });
    loader.index.insert(canonical.clone(), 0);
    loader.active.push(canonical);
    loader.chain.push(entry.display().to_string());
    match loader.load_file(entry, &src, 0) {
        Ok((fns, consts)) => Ok((
            Program {
                fns,
                consts,
                imports: Vec::new(),
            },
            loader.files,
        )),
        Err(diags) => Err(diags),
    }
}

/// Добавить `details.origin_file` ко всем диагностикам из импортированных
/// файлов (по `Span.file_id`).
pub fn annotate_origin(diags: &mut [Diagnostic], files: &[SourceFile]) {
    for diagnostic in diags {
        annotate_diagnostic(diagnostic, files);
    }
}

pub fn annotate_diagnostic(diagnostic: &mut Diagnostic, files: &[SourceFile]) {
    let Some(span) = diagnostic.span else {
        return;
    };
    if span.file_id == 0 {
        return;
    }
    if let Some(file) = files.get(span.file_id as usize) {
        if let Some(origin) = &file.origin {
            diagnostic
                .details
                .entry("origin_file")
                .or_insert_with(|| origin.clone());
        }
    }
}
