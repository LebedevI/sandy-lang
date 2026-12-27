//! Этап 62: проверка локальных относительных markdown-ссылок в основных
//! документах репозитория (E62-00).
//!
//! Перед поиском ссылок из текста вырезаются fenced-блоки кода (` ``` `) и
//! inline-code спаны в обратных кавычках, чтобы примеры команд не давали
//! ложных срабатываний. Путь цели резолвится от каталога `.md`-файла; все
//! битые пары собираются и выводятся одним assert.

use std::path::PathBuf;

/// Основные документы, для которых проверяются относительные ссылки.
const DOCS: [&str; 10] = [
    "README.md",
    "SPEC.md",
    "STATUS.md",
    "AGENTS.md",
    "docs/README.md",
    "docs/ci.md",
    "docs/results.md",
    "docs/plans/README.md",
    "docs/plans/ROADMAP-NEXT.md",
    "docs/plans/stage-62.md",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Удаляет fenced-блоки кода (строки, начинающиеся с ` ``` `) и inline-code
/// спаны в обратных кавычках.
fn strip_code(text: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut in_code = false;
        for ch in line.chars() {
            if ch == '`' {
                in_code = !in_code;
                continue;
            }
            if !in_code {
                out.push(ch);
            }
        }
        out.push('\n');
    }
    out
}

/// Возвращает относительные пути-цели из markdown-ссылок `[текст](цель)`.
fn relative_links(text: &str) -> Vec<String> {
    let clean = strip_code(text);
    let bytes = clean.as_bytes();
    let mut links = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b']' && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b')' {
                end += 1;
            }
            if end < bytes.len() {
                let raw = clean[start..end].trim();
                // `[текст](цель "заголовок")` — берём только путь.
                let target = raw.split_whitespace().next().unwrap_or("");
                let target = target.trim_matches(|c| c == '<' || c == '>');
                if !target.is_empty()
                    && !target.starts_with('#')
                    && !target.starts_with("http://")
                    && !target.starts_with("https://")
                    && !target.starts_with("mailto:")
                {
                    let path = target.split('#').next().unwrap();
                    if !path.is_empty() {
                        links.push(path.to_string());
                    }
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    links
}

#[test]
fn relative_markdown_links_exist() {
    let root = repo();
    let mut broken = Vec::new();
    for rel in DOCS {
        let file = root.join(rel);
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("нет {rel}: {e}"));
        let base = file.parent().unwrap();
        for link in relative_links(&text) {
            let target = base.join(&link);
            if !target.exists() {
                broken.push(format!("  {rel} → {link} (нет {})", target.display()));
            }
        }
    }
    assert!(
        broken.is_empty(),
        "битые локальные относительные markdown-ссылки:\n{}",
        broken.join("\n")
    );
}
