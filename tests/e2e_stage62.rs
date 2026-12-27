//! Этап 62: проверка локальных относительных markdown-ссылок в основных
//! документах репозитория (E62-00), единого конвейера/`--opt-disable` (E62-01)
//! и проходов `constant_folding` (E62-02a), `algebraic_simplification` (E62-02b),
//! `copy_propagation` (E62-03a) и `dead_code_elimination` (E62-03b); флаг
//! `--extra-variant` дифференциального стенда `sldiff` для pass-differential
//! проверок (E62-04).
//!
//! Перед поиском ссылок из текста вырезаются fenced-блоки кода (` ``` `) и
//! inline-code спаны в обратных кавычках, чтобы примеры команд не давали
//! ложных срабатываний. Путь цели резолвится от каталога `.md`-файла; все
//! битые пары собираются и выводятся одним assert.

use std::collections::BTreeSet;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::{ir, lexer, parser, sema};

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

// ---------- E62-02b: проход algebraic_simplification ----------

/// Переменные `+0`, `*1`, `^0`, `|0`, `&-1`, `<<0`, `/1`, `%1` (упрощаемые)
/// и контрольные `0 - x`, `x * 0` (не упрощаются) — все на параметре `x`,
/// чтобы `constant_folding` не сработал.
const ALGEBRAIC_SRC: &str = "(fn f ((x i64)) i64\n\
  (let (a i64) (i64.add x 0))\n\
  (let (b i64) (i64.mul x 1))\n\
  (let (c i64) (i64.xor x 0))\n\
  (let (d i64) (i64.or x 0))\n\
  (let (e i64) (i64.and x -1))\n\
  (let (g i64) (i64.shl x 0))\n\
  (let (h i64) (i64.div x 1))\n\
  (let (j i64) (i64.rem x 1))\n\
  (let (c0 i64) (i64.sub 0 x))\n\
  (let (c1 i64) (i64.mul x 0))\n\
  (ret (i64.add (i64.add (i64.add (i64.add (i64.add a b) (i64.add c d)) (i64.add e g)) (i64.add h j)) (i64.add c0 c1))))\n\
(fn _start () void\n\
  (print.i64 (call f 7))\n\
  (sys.exit 0))\n";

/// Строки-инструкции тела между заголовком `header` и маркером `next_marker`
/// (комментарии и метки отброшены).
fn asm_body_lines(asm: &str, header: &str, next_marker: &str) -> Vec<String> {
    let start = asm
        .find(header)
        .unwrap_or_else(|| panic!("нет заголовка {header:?} в .asm:\n{asm}"))
        + header.len();
    let rest = &asm[start..];
    let end = rest.find(next_marker).unwrap_or(rest.len());
    rest[..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(';') && !line.ends_with(':'))
        .map(str::to_string)
        .collect()
}

#[test]
fn algebraic_simplification_cli_probe_and_disable() {
    let dir = workdir("algebraic");
    std::fs::write(dir.join("prog.sl"), ALGEBRAIC_SRC).unwrap();

    // `-S` по умолчанию: в `f` не остаётся `idiv`/`imul`/`shl` от тождеств,
    // инструкций в теле функции меньше, чем с отключённым проходом.
    let base = run(&["prog.sl", "-S"], &dir);
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stdout)
    );
    let on_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    let on_body = asm_body_lines(&on_asm, "\nf:\n", "\n    ; ---- функция _start");
    for bad in ["idiv", "imul", "shl "] {
        assert!(
            on_body.iter().all(|line| !line.contains(bad)),
            "в оптимизированной f осталось `{bad}`:\n{on_body:?}"
        );
    }

    let off = run(
        &["prog.sl", "-S", "--opt-disable", "algebraic_simplification"],
        &dir,
    );
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stdout)
    );
    let off_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    let off_body = asm_body_lines(&off_asm, "\nf:\n", "\n    ; ---- функция _start");
    for present in ["idiv", "shl ", "add rsi, 0"] {
        assert!(
            off_body.iter().any(|line| line.contains(present)),
            "без прохода в f пропало `{present}`:\n{off_body:?}"
        );
    }
    assert!(
        on_body.len() < off_body.len(),
        "проход должен сокращать тело f: on={} off={}",
        on_body.len(),
        off_body.len()
    );

    // Объяснение: 8 сайтов прохода в `f` (контрольные `0 - x` и `x * 0` не
    // считаются).
    let ex = run(&["prog.sl", "--llm", "--explain"], &dir);
    assert!(
        ex.status.success(),
        "{}",
        String::from_utf8_lossy(&ex.stdout)
    );
    let text = String::from_utf8_lossy(&ex.stdout);
    assert!(
        text.contains(
            r#""id":"algebraic_simplification","stage":"ir_opt","applied":8,"sites":[{"function":"f","span":{"line":2,"column":14}},{"function":"f","span":{"line":3,"column":14}},{"function":"f","span":{"line":4,"column":14}},{"function":"f","span":{"line":5,"column":14}},{"function":"f","span":{"line":6,"column":14}},{"function":"f","span":{"line":7,"column":14}},{"function":"f","span":{"line":8,"column":14}},{"function":"f","span":{"line":9,"column":14}}]"#
        ),
        "{text}"
    );

    // Сборка ELF: по умолчанию и с отключённым проходом вывод и код совпадают.
    let on_exe = run(&["prog.sl", "-o", "prog_on"], &dir);
    assert!(
        on_exe.status.success(),
        "{}",
        String::from_utf8_lossy(&on_exe.stdout)
    );
    let off_exe = run(
        &[
            "prog.sl",
            "-o",
            "prog_off",
            "--opt-disable",
            "algebraic_simplification",
        ],
        &dir,
    );
    assert!(
        off_exe.status.success(),
        "{}",
        String::from_utf8_lossy(&off_exe.stdout)
    );
    for stem in ["prog_on", "prog_off"] {
        let out = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{stem}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n", "{stem}");
        assert!(out.stderr.is_empty(), "{stem}");
    }
}

#[test]
fn algebraic_simplification_min_div_rem_and_trap() {
    let dir = workdir("algebraic_min");

    // `i64::MIN / 1` и `i64::MIN % 1`: упрощаются до `Copy(m)` и `Const 0`, но
    // значение натива совпадает с моделью (`-9223372036854775808` и `0`).
    const MIN_SRC: &str = "(fn _start () void\n\
      (let (m i64) (i64.sub -9223372036854775807 1))\n\
      (print.i64 (i64.div m 1))\n\
      (print.i64 (i64.rem m 1))\n\
      (sys.exit 0))\n";
    for (stem, extra) in [
        ("min_on", Vec::<&str>::new()),
        ("min_off", vec!["--opt-disable", "algebraic_simplification"]),
        (
            "min_bare",
            vec!["--opt-disable", "constant_folding,algebraic_simplification"],
        ),
    ] {
        assert_matches_model(&dir, stem, MIN_SRC, &extra);
        let native = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(native.status.code(), Some(0), "{stem}");
        assert_eq!(
            String::from_utf8_lossy(&native.stdout),
            "-9223372036854775808\n0\n",
            "{stem}"
        );
    }
    let on_asm = run(&["min_on.sl", "-S"], &dir);
    assert!(
        on_asm.status.success(),
        "{}",
        String::from_utf8_lossy(&on_asm.stdout)
    );
    let text = std::fs::read_to_string(dir.join("min_on.asm")).unwrap();
    assert!(!text.contains("idiv"), "div/rem на 1 должны уйти:\n{text}");
    let off_asm = run(
        &[
            "min_bare.sl",
            "-S",
            "--opt-disable",
            "constant_folding,algebraic_simplification",
        ],
        &dir,
    );
    assert!(
        off_asm.status.success(),
        "{}",
        String::from_utf8_lossy(&off_asm.stdout)
    );
    let text = std::fs::read_to_string(dir.join("min_bare.asm")).unwrap();
    assert!(
        text.contains("idiv"),
        "без обоих проходов деление остаётся:\n{text}"
    );

    // `i64::MIN / -1` — trap, а не тождество: `idiv` остаётся, натив падает
    // SIGFPE, модель — trap-код 3; с отключённым проходом поведение то же.
    const TRAP_SRC: &str = "(fn _start () void\n\
      (let (m i64) (i64.sub -9223372036854775807 1))\n\
      (let (q i64) (i64.div m -1))\n\
      (print.i64 q)\n\
      (sys.exit 0))\n";
    std::fs::write(dir.join("trap.sl"), TRAP_SRC).unwrap();
    let asm = run(&["trap.sl", "-S"], &dir);
    assert!(
        asm.status.success(),
        "{}",
        String::from_utf8_lossy(&asm.stdout)
    );
    let text = std::fs::read_to_string(dir.join("trap.asm")).unwrap();
    assert!(
        text.contains("idiv"),
        "MIN / -1 не должен сворачиваться:\n{text}"
    );
    for (stem, extra) in [
        ("trap_on", Vec::<&str>::new()),
        (
            "trap_off",
            vec!["--opt-disable", "algebraic_simplification"],
        ),
    ] {
        assert_matches_model(&dir, stem, TRAP_SRC, &extra);
        let native = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(native.status.signal(), Some(8), "{stem}");
    }
}

// ---------- E62-03a: проход copy_propagation ----------

/// Цепочки копий в `_start` (без инлайна), инвалидация при `set b 5`,
/// перезапись `x` через `set x (+ x 1)` и `if w` в конце блока; все значения
/// получены из `str.len`, чтобы `constant_folding` не свёл их в константы.
const COPY_SRC: &str = "(fn _start () void\n\
  (let (b i64) (str.len \"abcdef\"))\n\
  (let (a i64) b)\n\
  (let (c i64) a)\n\
  (set b 5)\n\
  (let (d i64) c)\n\
  (print.i64 (i64.add d d))\n\
  (let (x i64) (i64.add (str.len \"xy\") 10))\n\
  (let (y i64) x)\n\
  (set x (i64.add x 1))\n\
  (print.i64 y)\n\
  (print.i64 x)\n\
  (let (v i64) (str.len \"abcde\"))\n\
  (let (w i64) v)\n\
  (if w\n\
    (print.i64 w)\n\
    (else (print.i64 0)))\n\
  (sys.exit 0))\n";

/// Критический случай инвалидации: `a=b; c=a; b=5; d=c` — печать `d` обязана
/// дать СТАРОЕ значение `b` (6), а не новое (5).
const COPY_INVALIDATE_SRC: &str = "(fn _start () void\n\
  (let (v i64) (str.len \"abcdef\"))\n\
  (let (b i64) v)\n\
  (let (a i64) b)\n\
  (let (c i64) a)\n\
  (set b 5)\n\
  (let (d i64) c)\n\
  (print.i64 d)\n\
  (print.i64 b)\n\
  (sys.exit 7))\n";

#[test]
fn copy_propagation_cli_probe_and_disable() {
    let dir = workdir("copy_prop");
    std::fs::write(dir.join("prog.sl"), COPY_SRC).unwrap();

    let base = run(&["prog.sl", "-S"], &dir);
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stdout)
    );
    let on_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    let off = run(
        &["prog.sl", "-S", "--opt-disable", "copy_propagation"],
        &dir,
    );
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stdout)
    );
    let off_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    assert_ne!(
        on_asm, off_asm,
        "отключение copy_propagation должно менять .asm"
    );

    // Объяснение: 3 сайта прохода — `c = Copy(a)` (строка 4), чтение `d` в
    // `i64.add` (строка 7) и условие `Branch` в конце блока (строка 15).
    let ex = run(&["prog.sl", "--llm", "--explain"], &dir);
    assert!(
        ex.status.success(),
        "{}",
        String::from_utf8_lossy(&ex.stdout)
    );
    let text = String::from_utf8_lossy(&ex.stdout);
    assert!(
        text.contains(
            r#""id":"copy_propagation","stage":"ir_opt","applied":3,"sites":[{"function":"_start","span":{"line":4,"column":14}},{"function":"_start","span":{"line":7,"column":12}},{"function":"_start","span":{"line":15,"column":1}}]"#
        ),
        "{text}"
    );

    // ELF on/off (и `--bounds-check`) совпадают с моделью и печатают одно и то же.
    let mut flag_sets: Vec<(&str, Vec<&str>)> = vec![
        ("copy_on", Vec::new()),
        ("copy_off", vec!["--opt-disable", "copy_propagation"]),
        ("copy_bc_on", vec!["--bounds-check"]),
        (
            "copy_bc_off",
            vec!["--bounds-check", "--opt-disable", "copy_propagation"],
        ),
    ];
    for (stem, extra) in flag_sets.drain(..) {
        assert_matches_model(&dir, stem, COPY_SRC, &extra);
        let out = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{stem}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "12\n12\n13\n5\n",
            "{stem}"
        );
        assert!(out.stderr.is_empty(), "{stem}");
    }
}

#[test]
fn copy_propagation_invalidation_keeps_old_value_native() {
    let dir = workdir("copy_prop_invalidate");
    for (stem, extra) in [
        ("inv_on", Vec::<&str>::new()),
        ("inv_off", vec!["--opt-disable", "copy_propagation"]),
        ("inv_bc_on", vec!["--bounds-check"]),
        (
            "inv_bc_off",
            vec!["--bounds-check", "--opt-disable", "copy_propagation"],
        ),
    ] {
        assert_matches_model(&dir, stem, COPY_INVALIDATE_SRC, &extra);
        let out = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7), "{stem}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "6\n5\n",
            "{stem}: `d = c` обязан печатать старое значение b"
        );
        assert!(out.stderr.is_empty(), "{stem}");
    }
}

fn module_from(src: &str) -> ir::Module {
    let tokens = lexer::tokenize(src).expect("лексер");
    let prog = parser::parse(&tokens).expect("парсер");
    sema::check(&prog).expect("sema");
    ir::build(&prog).expect("build")
}

fn stats_sum(stats: &ir::opt::Stats) -> usize {
    stats.vec_swap
        + stats.mul_scale
        + stats.left_spine
        + stats.cmov_rombus
        + stats.zero_hoist
        + stats.latch_defer
        + stats.const_fold
        + stats.algebraic
        + stats.copy_prop
        + stats.dce
}

fn slot_id_named(f: &ir::Func, name: &str) -> ir::SlotId {
    f.slots
        .iter()
        .find(|slot| slot.name == name)
        .unwrap_or_else(|| panic!("нет слота {name}"))
        .id
}

fn assign_rvalue(f: &ir::Func, slot: ir::SlotId) -> Option<ir::Rvalue> {
    let mut found = None;
    for block in &f.blocks {
        for inst in &block.insts {
            if let ir::InstKind::Assign { dst, value } = &inst.kind {
                if *dst == slot {
                    found = Some(value.clone());
                }
            }
        }
    }
    found
}

fn branch_cond(f: &ir::Func) -> Option<ir::Operand> {
    f.blocks.iter().find_map(|block| match &block.term {
        ir::Term::Branch { cond, .. } => Some(cond.clone()),
        _ => None,
    })
}

#[test]
fn copy_propagation_ir_operands_and_blocks() {
    let mut on = module_from(COPY_SRC);
    let mut sites = Vec::new();
    let stats_on = ir::pipeline::optimize_module(
        &mut on,
        &ir::pipeline::PipelineOptions {
            bounds_check: false,
            disabled: BTreeSet::new(),
            verify_each_pass: true,
        },
        Some(&mut sites),
    )
    .expect("verify после конвейера");
    assert_eq!(stats_on.copy_prop, 3);
    assert_eq!(
        sites
            .iter()
            .filter(|site| site.pass == ir::opt::PASS_COPY_PROP)
            .count(),
        3
    );
    assert_eq!(sites.len(), stats_sum(&stats_on));

    let mut off = module_from(COPY_SRC);
    let mut off_sites = Vec::new();
    let stats_off = ir::pipeline::optimize_module(
        &mut off,
        &ir::pipeline::PipelineOptions {
            bounds_check: false,
            disabled: BTreeSet::from(["copy_propagation".to_string()]),
            verify_each_pass: true,
        },
        Some(&mut off_sites),
    )
    .expect("verify после конвейера");
    assert_eq!(stats_off.copy_prop, 0);
    assert_eq!(off_sites.len(), stats_sum(&stats_off));
    assert!(
        off_sites
            .iter()
            .all(|site| site.pass != ir::opt::PASS_COPY_PROP)
    );

    // IR-дамп: чтение `d` (в `i64.add d d`) заменено на `c` в ON и осталось `d`
    // в OFF; условие `Branch` — на `v` в ON и `w` в OFF; при этом само
    // присваивание `c = Copy(b)` осталось (DCE — отдельный подэтап).
    let f_on = on.fns.iter().find(|f| f.name == "_start").unwrap();
    let c_on = slot_id_named(f_on, "c");
    let d_on = slot_id_named(f_on, "d");
    let v_on = slot_id_named(f_on, "v");
    let dump_on = ir::dump(&on);
    assert!(
        dump_on.contains(&format!("builtin i64.add (${}, ${})", c_on.0, c_on.0)),
        "{dump_on}"
    );
    assert!(
        !dump_on.contains(&format!("builtin i64.add (${}, ${})", d_on.0, d_on.0)),
        "{dump_on}"
    );
    assert_eq!(branch_cond(f_on), Some(ir::Operand::Slot(v_on)));

    let f_off = off.fns.iter().find(|f| f.name == "_start").unwrap();
    let d_off = slot_id_named(f_off, "d");
    let w_off = slot_id_named(f_off, "w");
    let dump_off = ir::dump(&off);
    assert!(
        dump_off.contains(&format!("builtin i64.add (${}, ${})", d_off.0, d_off.0)),
        "{dump_off}"
    );
    assert_eq!(branch_cond(f_off), Some(ir::Operand::Slot(w_off)));

    // Таблица копий не переносится между блоками: `let (c i64) a` в ветви
    // после `a = Copy(b)` остаётся чтением `a`.
    // Для этой проверки DCE отключён: `c` и `d` здесь мёртвые и без отключения
    // проход удалил бы их `Copy(a)`, проверяемые ниже (`copy_propagation` —
    // отдельный проход, его контракт не про удаление кода).
    const CROSS_BLOCK_SRC: &str = "(fn _start () void\n\
      (let (b i64) (str.len \"abc\"))\n\
      (let (a i64) b)\n\
      (if a\n\
        (let (c i64) a)\n\
        (else (let (d i64) a)))\n\
      (sys.exit 0))\n";
    let mut cross = module_from(CROSS_BLOCK_SRC);
    let stats_cross = ir::pipeline::optimize_module(
        &mut cross,
        &ir::pipeline::PipelineOptions {
            bounds_check: false,
            disabled: BTreeSet::from(["dead_code_elimination".to_string()]),
            verify_each_pass: true,
        },
        None,
    )
    .expect("verify после конвейера");
    assert!(stats_cross.copy_prop > 0, "условие Branch подставилось");
    let f_cross = cross.fns.iter().find(|f| f.name == "_start").unwrap();
    let a = slot_id_named(f_cross, "a");
    let c = slot_id_named(f_cross, "c");
    let d = slot_id_named(f_cross, "d");
    assert_eq!(assign_rvalue(f_cross, c), Some(ir::Rvalue::Copy(a)));
    assert_eq!(assign_rvalue(f_cross, d), Some(ir::Rvalue::Copy(a)));
}

/// Регрессия E62-03a: на `b7_mask_f32.sl` самоперезапись аккумулятора
/// (`Slot = avx.blendv_ps(Slot, ...)`) не должна подставлять корень слота —
/// иначе растёт живучесть корня и в AVX-цикле появляется лишний `vmovaps`
/// (+9,1 % инструкций в `bench/vs_c`). Сейчас `.asm` с пасом и с
/// `--opt-disable copy_propagation` для этого файла совпадают побайтово.
#[test]
fn copy_propagation_no_self_overwrite_on_b7_mask_f32() {
    let dir = workdir("copy_prop_b7");
    let bench = repo().join("bench/vs_c/b7_mask_f32.sl");
    let src = std::fs::read_to_string(&bench).expect("нет bench/vs_c/b7_mask_f32.sl");
    std::fs::write(dir.join("b7.sl"), src).unwrap();

    let base = run(&["b7.sl", "-S"], &dir);
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stdout)
    );
    let on_asm = std::fs::read_to_string(dir.join("b7.asm")).unwrap();

    let off = run(&["b7.sl", "-S", "--opt-disable", "copy_propagation"], &dir);
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stdout)
    );
    let off_asm = std::fs::read_to_string(dir.join("b7.asm")).unwrap();

    assert!(
        on_asm.contains("vblendvps"),
        "в b7_mask_f32 должен остаться AVX-цикл с vblendvps"
    );
    assert_eq!(
        on_asm, off_asm,
        "copy_propagation не должен менять .asm b7_mask_f32 (самоперезапись аккумулятора)"
    );

    // Проход не стал пустым: на обычных копиях читаемый не-`dst` слот
    // по-прежнему подставляется.
    const SIMPLE_COPIES: &str = "(fn _start () void\n\
      (let (b i64) (str.len \"abcdef\"))\n\
      (let (a i64) b)\n\
      (let (c i64) (i64.add a 1))\n\
      (print.i64 c)\n\
      (sys.exit 0))\n";
    let mut module = module_from(SIMPLE_COPIES);
    let stats = ir::pipeline::optimize_module(
        &mut module,
        &ir::pipeline::PipelineOptions {
            bounds_check: false,
            disabled: BTreeSet::new(),
            verify_each_pass: true,
        },
        None,
    )
    .expect("verify после конвейера");
    assert!(
        stats.copy_prop > 0,
        "copy_propagation должен срабатывать на обычных копиях"
    );
}

// ---------- E62-03b: проход dead_code_elimination ----------

/// Мёртвая цепочка `dead1 = n*3; dead2 = dead1+7; dead3 = dead2` при живом
/// `print(live)`; `n` берётся из `str.len`, чтобы `constant_folding` не свёл
/// арифметику в константы.
const DCE_SRC: &str = "(fn _start () void\n\
(let (n i64) (str.len \"abcdef\"))\n\
(let (dead1 i64) (i64.mul n 3))\n\
(let (dead2 i64) (i64.add dead1 7))\n\
(let (dead3 i64) dead2)\n\
(let (live i64) (i64.add n 1))\n\
(print.i64 live)\n\
(sys.exit 0))\n";

#[test]
fn dead_code_elimination_cli_probe_and_disable() {
    let dir = workdir("dce");
    std::fs::write(dir.join("prog.sl"), DCE_SRC).unwrap();

    let base = run(&["prog.sl", "-S"], &dir);
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stdout)
    );
    let on_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    // Мёртвая арифметика (n*3+7) в оптимизированном `_start` отсутствует.
    assert!(
        !on_asm.contains("lea rdx, [rdx+rdx*2]"),
        "мёртвый mul в .asm остался:\n{on_asm}"
    );
    assert!(
        !on_asm.contains("add rdx, 7"),
        "мёртвый add в .asm остался:\n{on_asm}"
    );

    let off = run(
        &["prog.sl", "-S", "--opt-disable", "dead_code_elimination"],
        &dir,
    );
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stdout)
    );
    let off_asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    assert!(
        off_asm.contains("lea rdx, [rdx+rdx*2]"),
        "без DCE мёртвый mul должен остаться:\n{off_asm}"
    );
    assert!(
        off_asm.contains("add rdx, 7"),
        "без DCE мёртвый add должен остаться:\n{off_asm}"
    );
    assert_ne!(
        on_asm, off_asm,
        "отключение dead_code_elimination должно менять .asm"
    );

    // Объяснение: 3 сайта прохода в порядке раундов (dead3 → dead2 → dead1).
    let ex = run(&["prog.sl", "--llm", "--explain"], &dir);
    assert!(
        ex.status.success(),
        "{}",
        String::from_utf8_lossy(&ex.stdout)
    );
    let text = String::from_utf8_lossy(&ex.stdout);
    assert!(
        text.contains(
            r#""id":"dead_code_elimination","stage":"ir_opt","applied":3,"sites":[{"function":"_start","span":{"line":5,"column":18}},{"function":"_start","span":{"line":4,"column":18}},{"function":"_start","span":{"line":3,"column":18}}]"#
        ),
        "{text}"
    );
    assert!(
        text.contains(r#""summary":{"candidates":0,"applied":0,"rejected":0,"passes_applied":3}"#),
        "{text}"
    );

    // ELF on/off (и `--bounds-check`) дают одинаковый вывод и совпадают с моделью.
    for (stem, extra) in [
        ("dce_on", Vec::<&str>::new()),
        ("dce_off", vec!["--opt-disable", "dead_code_elimination"]),
        ("dce_bc_on", vec!["--bounds-check"]),
        (
            "dce_bc_off",
            vec!["--bounds-check", "--opt-disable", "dead_code_elimination"],
        ),
    ] {
        assert_matches_model(&dir, stem, DCE_SRC, &extra);
        let out = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{stem}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "7\n", "{stem}");
        assert!(out.stderr.is_empty(), "{stem}");
    }
}

#[test]
fn dead_code_elimination_ir_pipeline_and_disable() {
    let mut on = module_from(DCE_SRC);
    let mut sites = Vec::new();
    let stats_on = ir::pipeline::optimize_module(
        &mut on,
        &ir::pipeline::PipelineOptions {
            bounds_check: false,
            disabled: BTreeSet::new(),
            verify_each_pass: true,
        },
        Some(&mut sites),
    )
    .expect("verify после конвейера");
    assert_eq!(stats_on.dce, 3, "{}", ir::dump(&on));
    assert_eq!(
        sites
            .iter()
            .filter(|site| site.pass == ir::opt::PASS_DCE)
            .count(),
        3
    );
    assert_eq!(sites.len(), stats_sum(&stats_on));
    let f_on = on.fns.iter().find(|f| f.name == "_start").unwrap();
    for name in ["dead1", "dead2", "dead3"] {
        let slot = slot_id_named(f_on, name);
        assert_eq!(
            assign_rvalue(f_on, slot),
            None,
            "{name} должна быть удалена: {}",
            ir::dump(&on)
        );
    }

    let mut off = module_from(DCE_SRC);
    let mut off_sites = Vec::new();
    let stats_off = ir::pipeline::optimize_module(
        &mut off,
        &ir::pipeline::PipelineOptions {
            bounds_check: false,
            disabled: BTreeSet::from(["dead_code_elimination".to_string()]),
            verify_each_pass: true,
        },
        Some(&mut off_sites),
    )
    .expect("verify после конвейера");
    assert_eq!(stats_off.dce, 0);
    assert_eq!(off_sites.len(), stats_sum(&stats_off));
    assert!(off_sites.iter().all(|site| site.pass != ir::opt::PASS_DCE));
    let f_off = off.fns.iter().find(|f| f.name == "_start").unwrap();
    for name in ["dead1", "dead2", "dead3"] {
        let slot = slot_id_named(f_off, name);
        assert!(
            assign_rvalue(f_off, slot).is_some(),
            "без DCE {name} должна остаться: {}",
            ir::dump(&off)
        );
    }
}

#[test]
fn dead_code_elimination_preserves_div_trap_in_dead_assign() {
    let dir = workdir("dce_trap");

    // Мёртвое деление на 0: `Assign i64.div` не удаляется, натив падает SIGFPE.
    const DIV_ZERO: &str = "(fn _start () void\n\
(let (x i64) (str.len \"abcdef\"))\n\
(let (dead i64) (i64.div x 0))\n\
(print.i64 1)\n\
(sys.exit 0))\n";
    std::fs::write(dir.join("divzero.sl"), DIV_ZERO).unwrap();
    let asm = run(&["divzero.sl", "-S"], &dir);
    assert!(
        asm.status.success(),
        "{}",
        String::from_utf8_lossy(&asm.stdout)
    );
    let text = std::fs::read_to_string(dir.join("divzero.asm")).unwrap();
    assert!(
        text.contains("idiv"),
        "мёртвое деление должно остаться в .asm:\n{text}"
    );
    for (stem, extra) in [
        ("dce_div_on", Vec::<&str>::new()),
        (
            "dce_div_off",
            vec!["--opt-disable", "dead_code_elimination"],
        ),
        (
            "dce_div_bc_off",
            vec!["--bounds-check", "--opt-disable", "dead_code_elimination"],
        ),
    ] {
        assert_matches_model(&dir, stem, DIV_ZERO, &extra);
        let native = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(native.status.signal(), Some(8), "{stem}");
    }

    // `i64::MIN / -1` в мёртвом присваивании — тоже trap, не удаляется.
    const MIN_DIV: &str = "(fn _start () void\n\
(let (m i64) (i64.sub -9223372036854775807 1))\n\
(let (dead i64) (i64.div m -1))\n\
(print.i64 1)\n\
(sys.exit 0))\n";
    for (stem, extra) in [
        ("dce_mindiv_on", Vec::<&str>::new()),
        (
            "dce_mindiv_off",
            vec!["--opt-disable", "dead_code_elimination"],
        ),
    ] {
        assert_matches_model(&dir, stem, MIN_DIV, &extra);
        let native = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(native.status.signal(), Some(8), "{stem}");
    }
}

#[test]
fn dead_code_elimination_preserves_call_side_effects() {
    let dir = workdir("dce_call");

    // `mark` не инлайнится (`--no-inline`): `Assign` с `Rvalue::Call` и
    // неиспользуемым результатом не удаляется, маркеры печатаются оба раза.
    const CALL_SRC: &str = "(fn mark ((v i64)) i64\n\
(print.i64 v)\n\
(ret (i64.add v 1)))\n\
(fn _start () void\n\
(let (unused i64) (call mark 5))\n\
(let (unused2 i64) (call mark 6))\n\
(print.i64 9)\n\
(sys.exit 0))\n";
    for (stem, extra) in [
        ("dce_call_on", vec!["--no-inline"]),
        (
            "dce_call_off",
            vec!["--no-inline", "--opt-disable", "dead_code_elimination"],
        ),
        (
            "dce_call_bc_off",
            vec![
                "--no-inline",
                "--bounds-check",
                "--opt-disable",
                "dead_code_elimination",
            ],
        ),
    ] {
        assert_matches_model(&dir, stem, CALL_SRC, &extra);
        let out = Command::new(dir.join(stem))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{stem}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "5\n6\n9\n",
            "{stem}: побочные эффекты Call сохранены"
        );
        assert!(out.stderr.is_empty(), "{stem}");
    }

    // В `.asm` без инлайна вызов `mark` реально присутствует и с DCE.
    let asm = run(&["dce_call_on.sl", "-S", "--no-inline"], &dir);
    assert!(
        asm.status.success(),
        "{}",
        String::from_utf8_lossy(&asm.stdout)
    );
    let text = std::fs::read_to_string(dir.join("dce_call_on.asm")).unwrap();
    assert!(text.contains("call mark"), "{text}");
}

const SLDIFF: &str = env!("CARGO_BIN_EXE_sldiff");

fn run_sldiff(args: &[&str]) -> Output {
    Command::new(SLDIFF)
        .args(args)
        .output()
        .expect("sldiff не запустился")
}

/// E62-04: pass-differential через `--extra-variant` на `default` (все 4 новых
/// прохода отключены) — короткий смоук L1 без расхождений; repro-каталог не
/// создаётся.
#[test]
fn sldiff_extra_variant_pass_differential_smoke() {
    let dir = workdir("sldiff_extra_pass");
    let repro = dir.join("repro");
    let out = run_sldiff(&[
        "--seed",
        "6204",
        "--count",
        "3",
        "--level",
        "1",
        "--sandyc",
        BIN,
        "--variants",
        "default,p_off",
        "--extra-variant",
        "p_off=--opt-disable constant_folding,algebraic_simplification,copy_propagation,dead_code_elimination",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "sldiff pass-diff L1:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("sldiff: seeds=3 ok=3 fail=0 (level L1)"),
        "неожиданный вывод sldiff: {stdout}"
    );
    assert!(
        !repro.exists(),
        "каталог репро не должен создаваться без расхождений"
    );
}

/// E62-04: pass-differential на паре `bounds-check`/`--bounds-check
/// --opt-disable copy_propagation` (L2, 2 seed-а).
#[test]
fn sldiff_extra_variant_bounds_check_smoke() {
    let dir = workdir("sldiff_extra_bc");
    let repro = dir.join("repro");
    let out = run_sldiff(&[
        "--seed",
        "6205",
        "--count",
        "2",
        "--level",
        "2",
        "--sandyc",
        BIN,
        "--variants",
        "bounds-check,p_off_bc",
        "--extra-variant",
        "p_off_bc=--bounds-check --opt-disable copy_propagation",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "sldiff pass-diff bounds-check L2:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("sldiff: seeds=2 ok=2 fail=0 (level L2)"),
        "неожиданный вывод sldiff: {stdout}"
    );
    assert!(!repro.exists(), "repro не должен создаваться без ошибок");
}

/// E62-04: без `--extra-variant` формат вывода прежний (только итоговая
/// строка, без имён пользовательских вариантов).
#[test]
fn sldiff_default_output_format_unchanged() {
    let dir = workdir("sldiff_extra_default");
    let repro = dir.join("repro");
    let out = run_sldiff(&[
        "--seed",
        "1",
        "--count",
        "1",
        "--level",
        "1",
        "--sandyc",
        BIN,
        "--variants",
        "default,no-vec",
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout, "sldiff: seeds=1 ok=1 fail=0 (level L1)\n");
    assert!(out.stderr.is_empty());
}

/// E62-04: ошибки `--extra-variant`/`--variants` — `sldiff: error:` в stderr,
/// пустой stdout, код 2.
#[test]
fn sldiff_extra_variant_cli_errors_exit_2() {
    let cases: &[&[&str]] = &[
        &["--extra-variant", "p_off"],
        &["--extra-variant", "=--no-vec"],
        &["--extra-variant", "p x=1"],
        &["--extra-variant", "default=--no-vec"],
        &["--extra-variant", "bounds-check=--no-vec"],
        &["--extra-variant", "all=--no-vec"],
        &[
            "--extra-variant",
            "p=--no-vec",
            "--extra-variant",
            "p=--vec-reduce",
        ],
        &["--variants", "default,p_off"],
        &["--variants", "nope"],
        &["--extra-variant"],
        &["--extra-variant", "--variants"],
    ];
    for args in cases {
        let out = run_sldiff(args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "ожидался код 2 для {args:?}; stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "stdout должен быть пуст для {args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("sldiff: error:"),
            "нет sldiff: error: для {args:?}: {stderr}"
        );
    }
}

/// E62-04: расхождение пользовательского варианта ловится с его именем,
/// сохраняется в repro и минимизируется через объединённый список вариантов.
#[test]
fn sldiff_extra_variant_detects_mismatch_and_minimizes() {
    let dir = workdir("sldiff_extra_fake");
    let repro = dir.join("repro");
    let fake = dir.join("fake_sandyc.sh");
    // Псевдо-компилятор: при наличии `--opt-disable` в флагах компилирует
    // настоящим sandyc, но вставляет лишний `(print.i64 987654)` в `_start`.
    let script = format!(
        "#!/bin/bash\nset -e\nsrc=\"$1\"; shift\nout=\"\"; flags=(); off=0\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; shift 2; else\n    flags+=(\"$1\")\n    case \"$1\" in --opt-disable) off=1;; esac\n    shift\n  fi\ndone\nif [ \"$off\" = 1 ]; then\n  tmp=\"${{src%.sl}}.fake.sl\"\n  awk '1; /^\\(fn _start \\(\\) void$/ {{print \"  (print.i64 987654)\"}}' \"$src\" > \"$tmp\"\n  src=\"$tmp\"\nfi\nexec \"{BIN}\" \"$src\" \"${{flags[@]}}\" -o \"$out\"\n",
    );
    std::fs::write(&fake, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake, perms).unwrap();
    }

    let out = run_sldiff(&[
        "--seed",
        "2",
        "--count",
        "1",
        "--level",
        "1",
        "--variants",
        "default,p_bad",
        "--extra-variant",
        "p_bad=--opt-disable constant_folding",
        "--sandyc",
        fake.to_str().unwrap(),
        "--repro-dir",
        repro.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "стенд не заметил расхождение extra-варианта:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("MISMATCH seed=2 level=L1"), "{stdout}");
    assert!(stdout.contains("вариант p_bad vs модель"), "{stdout}");
    assert!(stdout.contains("fail=1"), "{stdout}");
    assert!(
        !stdout.contains("вариант default vs"),
        "сломаться должен был только p_bad:\n{stdout}"
    );
    assert!(repro.join("seed-2-L1.sl").exists(), "нет исходника repro");
    let report = repro.join("seed-2-L1.report.txt");
    assert!(report.exists(), "нет отчёта repro");
    let report_text = std::fs::read_to_string(&report).unwrap();
    assert!(report_text.contains("вариант p_bad"), "{report_text}");
    assert!(report_text.contains("minimized:"), "{report_text}");
}
