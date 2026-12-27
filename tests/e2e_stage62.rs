//! Этап 62: проверка локальных относительных markdown-ссылок в основных
//! документах репозитория (E62-00), единого конвейера/`--opt-disable` (E62-01)
//! и прохода `constant_folding` (E62-02a).
//!
//! Перед поиском ссылок из текста вырезаются fenced-блоки кода (` ``` `) и
//! inline-code спаны в обратных кавычках, чтобы примеры команд не давали
//! ложных срабатываний. Путь цели резолвится от каталога `.md`-файла; все
//! битые пары собираются и выводятся одним assert.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const SLREF: &str = env!("CARGO_BIN_EXE_slref");

fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s62_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("запуск sandyc")
}

/// Программа, где срабатывают `select_diamonds` (ромб `if/else`) и
/// `defer_latch_increment` (чистый целочисленный инкремент счётчика цикла).
const OPT_SRC: &str = "(fn f ((n i64)) i64\n\
                        (if (i64.eq (i64.and n 1) 0)\n\
                          (set n (i64.shr n 1))\n\
                          (else (set n (i64.add (i64.mul n 3) 1))))\n\
                        (ret n))\n\
                        (fn _start () void\n\
                        (let (i i64) 0)\n\
                        (let (a i64) 0)\n\
                        (while (i64.lt i 10)\n\
                          (set a (i64.add a i))\n\
                          (set i (i64.add i 1)))\n\
                        (sys.exit (i64.add a (call f 3))))\n";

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

// ---------- E62-01: единый конвейер IR-проходов и `--opt-disable` ----------

#[test]
fn opt_disable_cli_contract() {
    let dir = workdir("opt_disable");
    std::fs::write(dir.join("prog.sl"), OPT_SRC).unwrap();

    // По умолчанию и с отключённым проходом `-S` работает, `.asm` отличается.
    let base = run(&["prog.sl", "-S"], &dir);
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stdout)
    );
    let default_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    let off = run(&["prog.sl", "-S", "--opt-disable", "select_diamond"], &dir);
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stdout)
    );
    let off_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    assert_ne!(
        default_asm, off_asm,
        "отключение select_diamond должно менять .asm"
    );

    // Повтор флага объединяется как множество, элементы обрезаются по краям,
    // дубликаты внутри списка дедуплицируются.
    let combo = run(
        &[
            "prog.sl",
            "-S",
            "--opt-disable",
            " select_diamond , latch_increment_deferral ",
        ],
        &dir,
    );
    assert!(
        combo.status.success(),
        "{}",
        String::from_utf8_lossy(&combo.stdout)
    );
    let combo_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    let repeated = run(
        &[
            "prog.sl",
            "-S",
            "--opt-disable",
            "select_diamond",
            "--opt-disable",
            "latch_increment_deferral",
            "--opt-disable",
            "select_diamond",
        ],
        &dir,
    );
    assert!(
        repeated.status.success(),
        "{}",
        String::from_utf8_lossy(&repeated.stdout)
    );
    let repeated_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    assert_eq!(
        combo_asm, repeated_asm,
        "повтор --opt-disable не объединился"
    );

    // Совместимость с `--bounds-check`, `-o`, `--llm`/`--diagnostics=json`.
    let bounds = run(
        &[
            "prog.sl",
            "-S",
            "--bounds-check",
            "--opt-disable",
            "select_diamond",
        ],
        &dir,
    );
    assert!(
        bounds.status.success(),
        "{}",
        String::from_utf8_lossy(&bounds.stdout)
    );
    let out = run(
        &[
            "prog.sl",
            "-o",
            "prog_out",
            "--opt-disable",
            "select_diamond",
        ],
        &dir,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(dir.join("prog_out").exists());
    let json = run(
        &[
            "prog.sl",
            "--llm",
            "--opt-disable",
            "select_diamond,latch_increment_deferral",
        ],
        &dir,
    );
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stdout)
    );
    let text = String::from_utf8_lossy(&json.stdout);
    assert!(text.contains("\"status\":\"ok\""), "{text}");
    assert!(text.contains("\"artifact\":"), "{text}");
}

#[test]
fn opt_disable_cli_errors() {
    let dir = workdir("opt_disable_errors");
    std::fs::write(dir.join("prog.sl"), OPT_SRC).unwrap();

    // Нет значения после флага.
    let out = run(&["prog.sl", "--llm", "--opt-disable"], &dir);
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("\"code\":\"E_CLI_USAGE\""), "{text}");
    assert!(text.contains("\"reason\":\"missing_value\""), "{text}");
    assert!(text.contains("\"option\":\"--opt-disable\""), "{text}");

    // Пустой список и пустой элемент.
    for raw in ["", ",", "a,", "a,,b", "select_diamond,", " , "] {
        let out = run(&["prog.sl", "--llm", "--opt-disable", raw], &dir);
        assert_eq!(out.status.code(), Some(2), "значение {raw:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("\"code\":\"E_CLI_USAGE\""), "{raw:?}: {text}");
        assert!(
            text.contains("\"reason\":\"invalid_value\""),
            "{raw:?}: {text}"
        );
        assert!(
            text.contains("\"option\":\"--opt-disable\""),
            "{raw:?}: {text}"
        );
    }

    // Неизвестный ID прохода.
    let out = run(
        &["prog.sl", "--llm", "--opt-disable", "select_diamond,nope"],
        &dir,
    );
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("\"code\":\"E_CLI_USAGE\""), "{text}");
    assert!(text.contains("\"reason\":\"unknown_opt_pass\""), "{text}");
    assert!(text.contains("\"value\":\"nope\""), "{text}");
    assert!(
        out.stderr.is_empty(),
        "stderr должен быть пуст в JSON-режиме"
    );
}

#[test]
fn opt_disable_cli_conflicts() {
    let dir = workdir("opt_disable_conflicts");
    std::fs::write(dir.join("prog.sl"), OPT_SRC).unwrap();
    let cases: [(&[&str], &str); 7] = [
        (
            &[
                "prog.sl",
                "--llm",
                "--opt-disable",
                "select_diamond",
                "--check",
            ],
            "--check",
        ),
        (
            &[
                "prog.sl",
                "--llm",
                "--verify",
                "--opt-disable",
                "select_diamond",
            ],
            "--verify",
        ),
        (
            &[
                "prog.sl",
                "--llm",
                "--opt-report",
                "--opt-disable",
                "select_diamond",
            ],
            "--opt-report",
        ),
        (
            &[
                "prog.sl",
                "--llm",
                "--explain",
                "--opt-disable",
                "select_diamond",
            ],
            "--explain",
        ),
        (
            &[
                "prog.sl",
                "--llm",
                "--context",
                "--opt-disable",
                "select_diamond",
            ],
            "--context",
        ),
        (
            &["--llm", "--dump-spec", "--opt-disable", "select_diamond"],
            "--dump-spec",
        ),
        (
            &[
                "--llm",
                "--dump-capabilities",
                "--opt-disable",
                "select_diamond",
            ],
            "--dump-capabilities",
        ),
    ];
    for (args, other) in cases {
        let out = run(args, &dir);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("\"code\":\"E_CLI_CONFLICT\""),
            "{args:?}: {text}"
        );
        assert!(
            text.contains("\"flag\":\"--opt-disable\""),
            "{args:?}: {text}"
        );
        assert!(
            text.contains(&format!("\"conflicts_with\":\"{other}\"")),
            "{args:?}: {text}"
        );
        assert!(
            out.stderr.is_empty(),
            "{args:?}: stderr должен быть пуст в JSON-режиме"
        );
    }
}

// ---------- E62-02a: проход constant_folding ----------

const FOLD_SRC: &str = "(fn _start () void\n\
  (let (a i64) (i64.add 20 22))\n\
  (let (b i64) (i64.mul a 5))\n\
  (let (d i64) (i64.add b 10))\n\
  (print.i64 d)\n\
  (sys.exit 0))\n";

#[test]
fn const_folding_cli_probe_and_disable() {
    let dir = workdir("const_fold");
    std::fs::write(dir.join("prog.sl"), FOLD_SRC).unwrap();

    // `-S` по умолчанию: в `_start` до печати нет арифметики констант.
    let base = run(&["prog.sl", "-S"], &dir);
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stdout)
    );
    let on_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    let start = on_asm.find("_start:").expect("нет _start");
    let call = on_asm.find("call __rt_print_i64").expect("нет print");
    let body = &on_asm[start..call];
    for bad in ["add ", "imul"] {
        assert!(
            !body.contains(bad),
            "в оптимизированном _start осталось `{bad}`:\n{body}"
        );
    }
    assert!(body.contains("mov rdi, 220"), "{body}");

    // Объяснение видит три сайта прохода на свёрнутых выражениях 20+22,
    // a*5 и b+10.
    let ex = run(&["prog.sl", "--llm", "--explain"], &dir);
    assert!(
        ex.status.success(),
        "{}",
        String::from_utf8_lossy(&ex.stdout)
    );
    let text = String::from_utf8_lossy(&ex.stdout);
    assert!(
        text.contains(
            r#""id":"constant_folding","stage":"ir_opt","applied":3,"sites":[{"function":"_start","span":{"line":2,"column":14}},{"function":"_start","span":{"line":3,"column":14}},{"function":"_start","span":{"line":4,"column":14}}]"#
        ),
        "{text}"
    );

    // Сборка ELF и вывод.
    let exe = run(&["prog.sl", "-o", "prog"], &dir);
    assert!(
        exe.status.success(),
        "{}",
        String::from_utf8_lossy(&exe.stdout)
    );
    let out = Command::new(dir.join("prog"))
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "220\n");
    assert!(out.stderr.is_empty());

    // Тот же исходник с отключённым проходом: арифметика возвращается,
    // а вывод и код возврата совпадают.
    let off = run(
        &["prog.sl", "-S", "--opt-disable", "constant_folding"],
        &dir,
    );
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stdout)
    );
    let off_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    assert!(off_asm.contains("add rax, 22"), "{off_asm}");
    assert!(off_asm.contains("add rdi, 10"), "{off_asm}");
    let off_exe = run(
        &[
            "prog.sl",
            "-o",
            "prog_off",
            "--opt-disable",
            "constant_folding",
        ],
        &dir,
    );
    assert!(
        off_exe.status.success(),
        "{}",
        String::from_utf8_lossy(&off_exe.stdout)
    );
    let off_out = Command::new(dir.join("prog_off"))
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(off_out.status.code(), Some(0));
    assert_eq!(off_out.stdout, out.stdout);
    assert!(off_out.stderr.is_empty());
}

/// Скомпилировать `src` в ELF `stem`, запустить нативный бинарник и `slref`
/// и сверить наблюдаемое поведение: сигнал `SIGFPE` ↔ код 3 `slref`, иначе
/// совпадение кода возврата и stdout.
fn assert_matches_model(dir: &Path, stem: &str, src: &str, extra: &[&str]) {
    let src_name = format!("{stem}.sl");
    std::fs::write(dir.join(&src_name), src).unwrap();
    let mut args = vec![src_name.as_str(), "-o", stem];
    args.extend_from_slice(extra);
    let build = run(&args, dir);
    assert!(
        build.status.success(),
        "{stem}: сборка не удалась: {}",
        String::from_utf8_lossy(&build.stdout)
    );
    let native = Command::new(dir.join(stem))
        .current_dir(dir)
        .output()
        .unwrap();
    let model = Command::new(SLREF)
        .current_dir(dir)
        .arg(&src_name)
        .output()
        .unwrap();
    let model_stderr = String::from_utf8_lossy(&model.stderr);
    if native.status.signal() == Some(8) {
        assert_eq!(
            model.status.code(),
            Some(3),
            "{stem}: slref должен дать trap-код 3: {model_stderr}"
        );
        assert!(
            model_stderr.starts_with("slref: trap: SIGFPE:"),
            "{stem}: {model_stderr}"
        );
    } else {
        assert_eq!(
            native.status.code(),
            model.status.code(),
            "{stem}: код возврата не совпал с моделью"
        );
        assert_eq!(native.stdout, model.stdout, "{stem}: stdout не совпал");
        assert!(native.stderr.is_empty(), "{stem}: лишний stderr");
    }
}

#[test]
fn const_folding_preserves_div_trap_and_branch_order() {
    let dir = workdir("const_fold_trap");

    // Живое деление на 0: инструкция не сворачивается (idiv остаётся),
    // натив падает SIGFPE, модель — trap-код 3.
    const DIV_ZERO: &str = "(fn _start () void\n\
      (let (x i64) (i64.div 7 0))\n\
      (print.i64 x)\n\
      (sys.exit 0))\n";
    std::fs::write(dir.join("divzero.sl"), DIV_ZERO).unwrap();
    let asm = run(&["divzero.sl", "-S"], &dir);
    assert!(
        asm.status.success(),
        "{}",
        String::from_utf8_lossy(&asm.stdout)
    );
    let text = std::fs::read_to_string(dir.join("divzero.asm")).unwrap();
    assert!(text.contains("idiv"), "деление должно остаться:\n{text}");
    assert_matches_model(&dir, "divzero_on", DIV_ZERO, &[]);
    assert_matches_model(
        &dir,
        "divzero_off",
        DIV_ZERO,
        &["--opt-disable", "constant_folding"],
    );

    // Условие ветвления сворачивается в константу (1 == 2 → 0), но сам
    // `Branch` не перестраивается: исполняется ветка else, мёртвая ветка с
    // делением на 0 не вычисляется — и натив, и модель дают 5/код 3.
    const BRANCH: &str = "(fn _start () void\n\
      (if (i64.eq 1 2)\n\
        (print.i64 (i64.div 7 0))\n\
        (else (print.i64 5)))\n\
      (sys.exit 3))\n";
    for (stem, extra) in [
        ("branch_on", Vec::<&str>::new()),
        ("branch_off", vec!["--opt-disable", "constant_folding"]),
    ] {
        assert_matches_model(&dir, stem, BRANCH, &extra);
        let native = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(native.status.code(), Some(3), "{stem}");
        assert_eq!(String::from_utf8_lossy(&native.stdout), "5\n", "{stem}");
    }
}
