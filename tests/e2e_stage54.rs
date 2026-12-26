//! E2E этапа 54: информативная диагностика `--bounds-check` (E54-01).
//!
//! PANIC по границам памяти печатает стабильный префикс
//! `[sandyc] PANIC: memory out-of-bounds access` и поля
//! `addr=0x… size=0x… site=<file>:<line>:<col> tid=0x…`,
//! завершает процесс кодом 101 и не меняет сборку без флага.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e54_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> (PathBuf, PathBuf) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, file)
}

fn run(exe: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(exe)
        .args(args)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn parse_hex(err: &str, key: &str) -> u64 {
    let pat = format!("{key}=0x");
    let start = err
        .find(&pat)
        .unwrap_or_else(|| panic!("в stderr нет `{pat}`: {err:?}"))
        + pat.len();
    let digits: String = err[start..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    assert_eq!(digits.len(), 16, "ожидалось 16 hex-цифр для {key}: {err:?}");
    u64::from_str_radix(&digits, 16).expect("не hex")
}

fn site_of(err: &str) -> String {
    let start = err
        .find("site=")
        .unwrap_or_else(|| panic!("в stderr нет `site=`: {err:?}"))
        + 5;
    let tail = &err[start..];
    let end = tail.find(' ').unwrap_or(tail.len());
    tail[..end].to_string()
}

const OOB_READ: &str = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (x i64) (load.i64 buf 64))
  (sys.exit 0))
"#;

#[test]
fn oob_read_reports_addr_size_site_tid() {
    let (dir, file) = compile("oob_read", OOB_READ, &["--bounds-check"]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout:?}");
    assert!(
        stderr.starts_with("[sandyc] PANIC: memory out-of-bounds access "),
        "stderr: {stderr:?}"
    );
    assert_eq!(parse_hex(&stderr, "size"), 8, "stderr: {stderr:?}");
    assert_ne!(parse_hex(&stderr, "addr"), 0);
    assert_ne!(parse_hex(&stderr, "tid"), 0);
    let expect = format!("{}:4:16", file.display());
    assert_eq!(site_of(&stderr), expect, "stderr: {stderr:?}");
    assert!(stderr.ends_with('\n'));
}

#[test]
fn oob_write_reports_width_and_site() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.u32 buf 64 7)
  (sys.exit 0))
"#;
    let (dir, file) = compile("oob_write", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(parse_hex(&stderr, "size"), 4, "stderr: {stderr:?}");
    assert_eq!(site_of(&stderr), format!("{}:4:3", file.display()));
}

#[test]
fn oob_vector_load_reports_32_bytes() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (v vec8f) (avx.load_ps buf 64))
  (sys.exit 0))
"#;
    let (dir, file) = compile("oob_vec", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(parse_hex(&stderr, "size"), 32, "stderr: {stderr:?}");
    assert_eq!(site_of(&stderr), format!("{}:4:18", file.display()));
}

#[test]
fn oob_inside_function_points_to_its_load() {
    let src = r#"
(fn bad ((p ptr)) i64
  (let (x i64) (load.i64 p 70000))
  (ret x))
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (x i64) (call bad buf))
  (sys.exit 0))
"#;
    let (dir, file) = compile("oob_fn", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(site_of(&stderr), format!("{}:3:16", file.display()));
}

#[test]
fn oob_in_worker_reports_worker_tid() {
    let src = r#"
(fn worker ((p ptr)) void
  (while (i64.eq (atomic.load_i64 p 0) 0)
    (sys.futex_wait p 0))
  (load.i64 p 70000))
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (stk ptr) (alloc_aligned 65536 64))
  (let (tid i64) (thread.spawn worker (ptr.add stk 65536) buf))
  (print.i64 tid)
  (atomic.store_i64 buf 0 1)
  (sys.futex_wake buf 1)
  (while (i64.eq 1 1) (cpu.pause)))
"#;
    let (dir, file) = compile("oob_worker", src, &["--bounds-check"]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stdout: {stdout:?}\nstderr: {stderr}");
    let spawned: i64 = stdout.trim().parse().expect("tid в stdout не число");
    assert!(spawned > 0, "tid={spawned}");
    assert_eq!(
        parse_hex(&stderr, "tid") as i64,
        spawned,
        "stderr: {stderr:?}"
    );
    assert_eq!(parse_hex(&stderr, "size"), 8);
    assert_eq!(site_of(&stderr), format!("{}:5:3", file.display()));
}

#[test]
fn bounds_panic_works_with_strip() {
    let (dir, file) = compile("oob_strip", OOB_READ, &["--bounds-check", "--strip"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert_eq!(parse_hex(&stderr, "size"), 8);
    assert_eq!(site_of(&stderr), format!("{}:4:16", file.display()));
    assert_ne!(parse_hex(&stderr, "tid"), 0);
}

#[test]
fn valid_program_under_bounds_check_is_unchanged() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 42)
  (let (x i64) (load.i64 buf 0))
  (print.i64 x)
  (sys.exit 0))
"#;
    let (dir, _) = compile("ok_run", src, &["--bounds-check"]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "42\n");
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
}

#[test]
fn without_flag_program_is_unchanged_and_oob_is_sigsegv() {
    let (dir, _) = compile("no_flag", OOB_READ, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
    // Без --bounds-check защита отсутствует: процесс падает сигналом (код 139
    // у оболочки/None у Command::status.code(), здесь проверяем отсутствие 101).
    assert_ne!(code, 101);
}

#[test]
fn munmap_oob_still_reports_extended_panic() {
    let src = r#"
(fn _start () void
  (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
  (sys.munmap p 4096)
  (sys.munmap p 4096)
  (sys.exit 0))
"#;
    let (dir, _) = compile("munmap_oob", src, &["--bounds-check"]);
    let (code, _, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 101, "stderr: {stderr}");
    assert!(
        stderr.starts_with("[sandyc] PANIC: memory out-of-bounds access "),
        "stderr: {stderr:?}"
    );
    assert!(stderr.contains("addr=0x"), "stderr: {stderr:?}");
    assert!(stderr.contains("size=0x"), "stderr: {stderr:?}");
    assert!(stderr.contains("site="), "stderr: {stderr:?}");
    assert!(stderr.contains("tid=0x"), "stderr: {stderr:?}");
}

// ---------- E54-02: пул регистров, спил и liveness ----------

const SLREF: &str = env!("CARGO_BIN_EXE_slref");

fn run_model(file: &Path) -> (i32, String) {
    let out = Command::new(SLREF)
        .arg(file)
        .output()
        .expect("slref не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn json_string_field(json: &str, key: &str) -> String {
    let pat = format!("\"{key}\":\"");
    let start = json
        .find(&pat)
        .unwrap_or_else(|| panic!("в JSON нет поля {key}: {json}"))
        + pat.len();
    json[start..].split('"').next().unwrap_or("").to_string()
}

fn json_number_field(json: &str, key: &str) -> String {
    let pat = format!("\"{key}\":");
    let start = json
        .find(&pat)
        .unwrap_or_else(|| panic!("в JSON нет числового поля {key}: {json}"))
        + pat.len();
    json[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect()
}

/// 10 локальных переменных в функции (проба `pool.sl` из stage-54.md):
/// раньше это была фатальная ошибка `scratch_exhausted`, теперь функция
/// компилируется (часть переменных продвигается в регистры, остальные живут
/// в слотах кадра; перебор по расписанию — спил продвинутых слотов назад в
/// слоты).
const POOL_LOCALS: &str = r#"
(fn f ((p ptr)) i64
  (let (a0 i64) (load.i64 p 0))
  (let (a1 i64) (load.i64 p 8))
  (let (a2 i64) (load.i64 p 16))
  (let (a3 i64) (load.i64 p 24))
  (let (a4 i64) (load.i64 p 32))
  (let (a5 i64) (load.i64 p 40))
  (let (a6 i64) (load.i64 p 48))
  (let (a7 i64) (load.i64 p 56))
  (let (a8 i64) (load.i64 p 64))
  (let (a9 i64) (load.i64 p 72))
  (ret (i64.add (i64.add (i64.add (i64.add a0 a1) (i64.add a2 a3)) (i64.add (i64.add a4 a5) (i64.add a6 a7))) (i64.add a8 a9))))
(fn _start () void
  (let (buf ptr) (alloc_aligned 128 64))
  (store.i64 buf 0 1)
  (store.i64 buf 8 2)
  (store.i64 buf 16 3)
  (store.i64 buf 24 4)
  (store.i64 buf 32 5)
  (store.i64 buf 40 6)
  (store.i64 buf 48 7)
  (store.i64 buf 56 8)
  (store.i64 buf 64 9)
  (store.i64 buf 72 10)
  (sys.exit (call f buf)))
"#;

#[test]
fn register_pool_locals_spill_and_sum_matches_model() {
    let (dir, file) = compile("pool_locals", POOL_LOCALS, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
    assert_eq!(code, 55, "сумма 1..10");
    let (mcode, mout) = run_model(&file);
    assert_eq!(mcode, code, "slref");
    assert_eq!(mout, stdout, "slref stdout");
    let (dir_bc, _) = compile("pool_locals_bc", POOL_LOCALS, &["--bounds-check"]);
    let (code_bc, stdout_bc, stderr_bc) = run(&dir_bc.join("prog"), &[]);
    assert_eq!(code_bc, 55, "stderr: {stderr_bc:?}");
    assert!(stdout_bc.is_empty());
    assert!(stderr_bc.is_empty());
}

/// Горячие локальные переменные (продвигаются в регистры) плюс глубокое
/// выражение, которому нужно больше скретч-регистров, чем осталось: сборка
/// обязана откатиться на меньшее продвижение (спил локальных в слоты), а не
/// упасть с `E_CODEGEN`.
const PROMOTED_PLUS_DEEP: &str = r#"
(fn f ((p ptr)) i64
  (let (v0 i64) (load.i64 p 0))
  (let (v1 i64) (load.i64 p 8))
  (let (v2 i64) (load.i64 p 16))
  (let (v3 i64) (load.i64 p 24))
  (let (v4 i64) (load.i64 p 32))
  (let (v5 i64) (load.i64 p 40))
  (let (v6 i64) (load.i64 p 48))
  (let (v7 i64) (load.i64 p 56))
  (let (acc i64) 0)
  (set acc (i64.add (i64.add v0 v1) (i64.add v2 v3)))
  (set acc (i64.add acc (i64.add (i64.add v4 v5) (i64.add v6 v7))))
  (set acc (i64.add acc v0))
  (set acc (i64.add acc v1))
  (set acc (i64.add acc v2))
  (set acc (i64.add acc v3))
  (set acc (i64.add acc v4))
  (set acc (i64.add acc v5))
  (set acc (i64.add acc v6))
  (set acc (i64.add acc v7))
  (let (s i64) (i64.shl 1 (i64.shl 1 (i64.shl 1 (i64.shl 1 (i64.shl 1 (i64.shl 1 (i64.shl 1 1))))))))
  (ret (i64.add acc s)))
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 1)
  (store.i64 buf 8 2)
  (store.i64 buf 16 3)
  (store.i64 buf 24 4)
  (store.i64 buf 32 5)
  (store.i64 buf 40 6)
  (store.i64 buf 48 7)
  (store.i64 buf 56 8)
  (let (r i64) (call f buf))
  (print.i64 r)
  (sys.exit 0))
"#;

#[test]
fn promoted_locals_with_deep_expression_spill_fallback_matches_model() {
    let (dir, file) = compile("spill_fallback", PROMOTED_PLUS_DEEP, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 0, "stderr: {stderr:?}");
    assert_eq!(stdout, "76\n");
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
    let (mcode, mout) = run_model(&file);
    assert_eq!(mcode, 0, "slref");
    assert_eq!(mout, stdout);
    // Детерминизм: повторная сборка даёт побайтово тот же .asm.
    let (dir2, _) = compile("spill_fallback_again", PROMOTED_PLUS_DEEP, &[]);
    let asm1 = std::fs::read(dir.join("prog.asm")).expect(".asm первого прогона");
    let asm2 = std::fs::read(dir2.join("prog.asm")).expect(".asm второго прогона");
    assert_eq!(asm1, asm2, ".asm спиливаемой функции недетерминирован");
}

/// 32 локальных переменных и вложенные циклы: функция обязана собраться
/// (продвижение по расписанию + слоты) и дать тот же результат, что модель.
#[test]
fn many_locals_with_nested_loops_compile_and_match_model() {
    let mut src = String::from("(fn work ((p ptr)) i64\n");
    for i in 0..32 {
        src.push_str(&format!("  (let (v{i} i64) (load.i64 p {}))\n", i * 8));
    }
    src.push_str(
        "  (let (i i64) 0)\n  (let (sum i64) 0)\n  (while (i64.lt i 4)\n    (let (j i64) 0)\n    (while (i64.lt j 4)\n      (set sum (i64.add sum (i64.mul i j)))\n      (set j (i64.add j 1)))\n    (set i (i64.add i 1)))\n  (ret (i64.add (i64.add (i64.add v0 v1) (i64.add v31 sum)) v16)))\n",
    );
    src.push_str(
        "(fn _start () void\n  (let (buf ptr) (alloc_aligned 1024 64))\n  (let (k i64) 0)\n  (while (i64.lt k 32) (store.i64 buf (i64.mul k 8) (i64.add k 1)) (set k (i64.add k 1)))\n  (let (r i64) (call work buf))\n  (print.i64 r)\n  (sys.exit 0))\n",
    );
    let (dir, file) = compile("many_locals", &src, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 0, "stderr: {stderr:?}");
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
    // v0=1, v1=2, v31=32, v16=17, sum(Σ i*j для i,j в 0..4)=36 → 88
    assert_eq!(stdout, "88\n");
    let (mcode, mout) = run_model(&file);
    assert_eq!(mcode, 0, "slref");
    assert_eq!(mout, stdout);
    let (dir_bc, _) = compile("many_locals_bc", &src, &["--bounds-check"]);
    let (code_bc, stdout_bc, stderr_bc) = run(&dir_bc.join("prog"), &[]);
    assert_eq!(code_bc, 0, "stderr: {stderr_bc:?}");
    assert_eq!(stdout_bc, stdout);
    assert!(stderr_bc.is_empty());
}

#[test]
fn snake_projects_compile_and_self_test_in_both_modes() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = workdir("snake_projects");
    for rel in [
        "projects/snake_10x10_ai/snake10.sl",
        "projects/snake_10x10_ai/train_evo.sl",
        "projects/snake/snake.sl",
    ] {
        let name = Path::new(rel).file_name().unwrap().to_owned();
        std::fs::copy(repo.join(rel), dir.join(&name)).expect("копия исходника");
    }
    for stem in ["snake10", "train_evo", "snake"] {
        let file = dir.join(format!("{stem}.sl"));
        for (label, extra) in [
            ("plain", Vec::<&str>::new()),
            ("bc", vec!["--bounds-check"]),
        ] {
            let exe = dir.join(format!("{stem}_{label}"));
            let out = Command::new(BIN)
                .arg(&file)
                .args(&extra)
                .arg("-o")
                .arg(&exe)
                .output()
                .expect("компилятор не запустился");
            assert!(
                out.status.success(),
                "{stem} {label}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    for stem in ["snake10", "snake"] {
        let plain = run(&dir.join(format!("{stem}_plain")), &["--self-test"]);
        assert_eq!(plain.0, 0, "{stem} --self-test: {plain:?}");
        assert!(plain.1.contains("self-test: ok"), "{stem}: {:?}", plain.1);
        let bc = run(&dir.join(format!("{stem}_bc")), &["--self-test"]);
        assert_eq!(bc.0, 0, "{stem} bc --self-test: {bc:?}");
        assert_eq!(bc.1, plain.1, "{stem}: вывод self-test различается");
    }
}

#[test]
fn too_deep_single_expression_reports_function_and_live() {
    let mut deep = String::from("1");
    for _ in 0..16 {
        deep = format!("(i64.shl 1 {deep})");
    }
    let src = format!(
        "(fn heavy () i64\n  (let (x i64) {deep})\n  (ret x))\n(fn _start () void\n  (sys.exit (call heavy)))\n"
    );
    let dir = workdir("too_deep");
    let file = dir.join("prog.sl");
    std::fs::write(&file, &src).unwrap();
    // --check кодоген не запускает — ошибка только на генерации.
    let check = Command::new(BIN)
        .arg(&file)
        .arg("--llm")
        .arg("--check")
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
    // Без `--no-inline` маленькая `heavy` встраивается в `_start` — тогда
    // `details.function` честно называет `_start`; с `--no-inline` — `heavy`.
    let inlined = Command::new(BIN)
        .arg(&file)
        .arg("--llm")
        .arg("-S")
        .output()
        .unwrap();
    assert_eq!(
        inlined.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&inlined.stdout)
    );
    let inlined_json = String::from_utf8_lossy(&inlined.stdout).to_string();
    assert_eq!(
        json_string_field(&inlined_json, "function"),
        "_start",
        "{inlined_json}"
    );
    let out = Command::new(BIN)
        .arg(&file)
        .arg("--llm")
        .arg("--no-inline")
        .arg("-S")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let json = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(json.contains("\"code\":\"E_CODEGEN\""), "{json}");
    assert!(json.contains("\"reason\":\"scratch_exhausted\""), "{json}");
    assert_eq!(json_string_field(&json, "function"), "heavy", "{json}");
    let live: usize = json_string_field(&json, "live")
        .parse()
        .expect("live не число");
    assert_eq!(live, 9, "заняты все 9 целых регистров: {json}");
    assert!(
        json.contains("\"kind\":\"inspect_internal_error\""),
        "{json}"
    );
    let rec = json_string_field(&json, "recommendation");
    assert!(rec.contains("спилинга"), "{rec}");
    assert!(rec.contains("уменьшите глубину одного выражения"), "{rec}");
    // Та же функция с умеренной глубиной (8) собирается и исполняется:
    // ошибка не «залипает» на модуле.
    let mut ok_expr = String::from("1");
    for _ in 0..8 {
        ok_expr = format!("(i64.shl 1 {ok_expr})");
    }
    let ok_src = format!(
        "(fn heavy () i64\n  (let (x i64) {ok_expr})\n  (ret x))\n(fn _start () void\n  (sys.exit (call heavy)))\n"
    );
    let (ok_dir, _) = compile("too_deep_ok", &ok_src, &[]);
    let (code, _, stderr) = run(&ok_dir.join("prog"), &[]);
    assert_eq!(code, 16, "stderr: {stderr:?}");
}

// ---------- E54-03: области видимости и дубликаты имён ----------

const DUP_BRANCHES: &str = r#"
(fn _start () void
  (if (i64.gt (sys.argc) 1)
    (let (x i64) 7)
    (sys.exit x)
    (else
      (let (x i64) 5)
      (sys.exit x))))
"#;

/// Одинаковое имя в непесекающихся ветках `if`: привязки независимы, обе
/// ветки исполняются и совпадают с эталонной моделью (5 без аргумента,
/// 7 с аргументом).
#[test]
fn duplicate_names_in_disjoint_if_branches_run_both_paths() {
    for extra in [Vec::<&str>::new(), vec!["--bounds-check"]] {
        let (dir, file) = compile("e54_03_dup", DUP_BRANCHES, &extra);
        let exe = dir.join("prog");
        let plain = run(&exe, &[]);
        assert_eq!(plain.0, 5, "{extra:?}: {plain:?}");
        let with_arg = run(&exe, &["a"]);
        assert_eq!(with_arg.0, 7, "{extra:?}: {with_arg:?}");
        for (args, expect) in [(&[][..], 5), (&["--", "a"][..], 7)] {
            let out = Command::new(SLREF)
                .arg(&file)
                .args(args)
                .output()
                .expect("slref не запустился");
            assert_eq!(out.status.code(), Some(expect), "slref {args:?}");
        }
    }
    // --check: валидная программа с повторным именем в ветках — ok, без
    // диагностик.
    let dir = workdir("e54_03_dup_check");
    let file = dir.join("prog.sl");
    std::fs::write(&file, DUP_BRANCHES).unwrap();
    let check = Command::new(BIN)
        .arg(&file)
        .arg("--llm")
        .arg("--check")
        .output()
        .unwrap();
    assert!(check.status.success());
    let json = String::from_utf8_lossy(&check.stdout);
    assert!(json.contains("\"status\":\"ok\""), "{json}");
    assert!(!json.contains("\"code\":"), "{json}");
}

/// Повтор имени в соседних блоках (второй `if`, `while`) и внутри вложенных
/// веток: натив == эталонная модель.
#[test]
fn reused_names_in_sibling_blocks_match_model() {
    let src = r#"
(fn work ((c i64)) i64
  (let (r i64) 0)
  (if c
    (let (t i64) 10)
    (set r (i64.add r t))
    (else
      (let (t i64) 20)
      (set r (i64.add r t))))
  (let (k i64) 0)
  (while (i64.lt k 2)
    (let (t i64) (i64.add k 1))
    (set r (i64.add r t))
    (if (i64.eq k 0)
      (let (u i64) 100)
      (else
        (let (u i64) 100)))
    (set k (i64.add k 1)))
  (if (i64.eq c 1)
    (let (t i64) 3)
    (set r (i64.add r t))
    (else
      (let (t i64) 4)
      (set r (i64.add r t))))
  (ret r))
(fn _start () void
  (let (c i64) (i64.sub (sys.argc) 1))
  (sys.exit (call work c)))
"#;
    let (dir, file) = compile("e54_03_sibling", src, &[]);
    let exe = dir.join("prog");
    for (args, expect, model_args) in [(&[][..], 27, vec!["--"]), (&["a"][..], 16, vec!["--", "a"])]
    {
        let got = run(&exe, args);
        assert_eq!(got.0, expect, "{args:?}: {got:?}");
        let model = Command::new(SLREF)
            .arg(&file)
            .args(&model_args)
            .output()
            .unwrap();
        assert_eq!(model.status.code(), Some(expect), "slref {model_args:?}");
    }
}

fn check_llm(file: &Path) -> (i32, String) {
    let out = Command::new(BIN)
        .arg(file)
        .arg("--llm")
        .arg("--check")
        .output()
        .expect("компилятор не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

/// `dup3.sl` из stage-54: после `if` имя из веток не видно — ровно одна
/// диагностика `E_SEMA_UNKNOWN_NAME`, без каскада `DUPLICATE_NAME`.
#[test]
fn use_after_if_branches_with_same_name_gives_one_unknown_name() {
    let src = r#"
(fn _start () void
  (let (c i64) 1)
  (if c
    (let (x i64) 5)
    (else (let (x i64) 7)))
  (sys.exit x))
"#;
    let dir = workdir("e54_03_dup3");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let (code, json) = check_llm(&file);
    assert_eq!(code, 1, "{json}");
    assert_eq!(json.matches("\"code\":").count(), 1, "{json}");
    assert!(json.contains("\"code\":\"E_SEMA_UNKNOWN_NAME\""), "{json}");
    assert!(!json.contains("E_SEMA_DUPLICATE_NAME"), "{json}");
    assert!(json.contains("\"name\":\"x\""), "{json}");
    assert!(json.contains("\"did_you_mean\":\"c\""), "{json}");
}

/// Вложенное затенение, дубликат в одном блоке и совпадение с параметром —
/// одна диагностика `E_SEMA_DUPLICATE_NAME` с `first_line/first_column/name`
/// и без каскада `E_SEMA_UNKNOWN_NAME` на последующих использованиях.
#[test]
fn shadowing_and_same_block_duplicate_report_once_without_cascade() {
    let cases = [
        (
            "shadow",
            r#"
(fn _start () void
  (let (x i64) 1)
  (if 1
    (let (x i64) 2))
  (sys.exit x))
"#,
            "3",
            "3",
        ),
        (
            "same_block",
            r#"
(fn _start () void
  (let (x i64) 1)
  (let (x i64) 2)
  (sys.exit x))
"#,
            "3",
            "3",
        ),
        (
            "param",
            r#"
(fn f ((p i64)) i64
  (let (p i64) 2)
  (ret p))
(fn _start () void (sys.exit 0))
"#,
            "2",
            "8",
        ),
    ];
    for (name, src, first_line, first_col) in cases {
        let dir = workdir(&format!("e54_03_{name}"));
        let file = dir.join("prog.sl");
        std::fs::write(&file, src).unwrap();
        let (code, json) = check_llm(&file);
        assert_eq!(code, 1, "{name}: {json}");
        assert_eq!(json.matches("\"code\":").count(), 1, "{name}: {json}");
        assert!(
            json.contains("\"code\":\"E_SEMA_DUPLICATE_NAME\""),
            "{name}: {json}"
        );
        assert!(!json.contains("E_SEMA_UNKNOWN_NAME"), "{name}: {json}");
        let expect_name = if name == "param" { "p" } else { "x" };
        assert_eq!(
            json_string_field(&json, "name"),
            expect_name,
            "{name}: {json}"
        );
        assert_eq!(
            json_string_field(&json, "first_line"),
            first_line,
            "{name}: {json}"
        );
        assert_eq!(
            json_string_field(&json, "first_column"),
            first_col,
            "{name}: {json}"
        );
        // Текстовый режим: сообщение о дубликате, без «не объявлена».
        let text = Command::new(BIN)
            .arg(&file)
            .arg("--llm")
            .arg("-S")
            .output()
            .unwrap();
        assert_eq!(text.status.code(), Some(1), "{name}");
        let tjson = String::from_utf8_lossy(&text.stdout);
        assert_eq!(tjson.matches("\"code\":").count(), 1, "{name}: {tjson}");
        assert!(tjson.contains("уже объявлена"), "{name}: {tjson}");
        assert!(!tjson.contains("не объявлена"), "{name}: {tjson}");
    }
}

// ---------- E54-04: целочисленные константы `const` ----------

const CONST_PROGRAM: &str = r#"
(const N 10)
(const NEG -7)
(const SZ 8192)
(const OFF 256)
(const LIMIT 5)
(fn _start () void
  (let (buf ptr) (alloc_aligned SZ 64))
  (let (i i64) 0)
  (while (i64.lt i LIMIT)
    (store.i64 buf (i64.add OFF (i64.mul i 8)) (i64.add i 1))
    (set i (i64.add i 1)))
  (let (v i64) (load.i64 buf (i64.add OFF 8)))
  (print.i64 (i64.add N v))
  (print.i64 (i64.add NEG i))
  (if (i64.gt LIMIT 3)
    (print.i64 LIMIT)
    (else (print.i64 0)))
  (sys.exit (i64.add (i64.add N NEG) (i64.lt i LIMIT))))
"#;

/// `(const ...)` подставляется до sema: `alloc_aligned SZ`, смещение
/// `(i64.add OFF ...)`, условие `while`/`if`, отрицательная константа; натив
/// совпадает с `slref` в default и `--bounds-check`.
#[test]
fn const_literals_compile_and_match_model_in_both_modes() {
    let (dir, file) = compile("e54_04_const", CONST_PROGRAM, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert!(stderr.is_empty(), "stderr: {stderr:?}");
    assert_eq!(code, 3, "stdout: {stdout:?}");
    assert_eq!(stdout, "12\n-2\n5\n");
    let (mcode, mout) = run_model(&file);
    assert_eq!((mcode, mout.as_str()), (code, stdout.as_str()), "slref");
    let (dir_bc, file_bc) = compile("e54_04_const_bc", CONST_PROGRAM, &["--bounds-check"]);
    let (code_bc, stdout_bc, stderr_bc) = run(&dir_bc.join("prog"), &[]);
    assert!(stderr_bc.is_empty(), "stderr: {stderr_bc:?}");
    assert_eq!((code_bc, stdout_bc.as_str()), (code, stdout.as_str()));
    let (mcode_bc, mout_bc) = run_model(&file_bc);
    assert_eq!((mcode_bc, mout_bc.as_str()), (code, stdout.as_str()));
}

/// Коллизии константы с функцией, другой константой, параметром и локальной
/// переменной — ровно одна `E_SEMA_DUPLICATE_NAME` с
/// `first_line/first_column/name`.
#[test]
fn const_name_collisions_report_duplicate_with_first_position() {
    let cases = [
        (
            "const_const",
            "(const N 1)\n(const N 2)\n(fn _start () void (sys.exit N))\n",
            "1",
            "1",
            "function_or_const_check",
        ),
        (
            "const_fn",
            "(const N 1)\n(fn N () void (ret))\n(fn _start () void (sys.exit 0))\n",
            "1",
            "1",
            "function",
        ),
        (
            "fn_const",
            "(fn N () void (ret))\n(const N 1)\n(fn _start () void (sys.exit 0))\n",
            "1",
            "1",
            "const",
        ),
        (
            "const_param",
            "(const N 1)\n(fn f ((N i64)) void (ret))\n(fn _start () void (sys.exit 0))\n",
            "1",
            "1",
            "parameter",
        ),
        (
            "const_local",
            "(const N 1)\n(fn _start () void (let (N i64) 0) (sys.exit N))\n",
            "1",
            "1",
            "variable",
        ),
    ];
    for (name, src, first_line, first_col, namespace) in cases {
        let dir = workdir(&format!("e54_04_dup_{name}"));
        let file = dir.join("prog.sl");
        std::fs::write(&file, src).unwrap();
        let (code, json) = check_llm(&file);
        assert_eq!(code, 1, "{name}: {json}");
        assert_eq!(json.matches("\"code\":").count(), 1, "{name}: {json}");
        assert!(
            json.contains("\"code\":\"E_SEMA_DUPLICATE_NAME\""),
            "{name}: {json}"
        );
        assert_eq!(json_string_field(&json, "name"), "N", "{name}: {json}");
        assert_eq!(
            json_string_field(&json, "first_line"),
            first_line,
            "{name}: {json}"
        );
        assert_eq!(
            json_string_field(&json, "first_column"),
            first_col,
            "{name}: {json}"
        );
        if namespace != "function_or_const_check" {
            assert_eq!(
                json_string_field(&json, "namespace"),
                namespace,
                "{name}: {json}"
            );
        }
    }
}

/// Значение `const` — только целочисленный литерал; `const` внутри тела
/// функции запрещён. Везде `E_PARSE_UNEXPECTED_TOKEN`, у нелитерала
/// `expected = int_literal`.
#[test]
fn const_non_literal_and_nested_are_parse_errors() {
    let cases = [
        (
            "expr",
            "(const N (+ 1 2))\n(fn _start () void (sys.exit N))\n",
            "int_literal",
            "lparen",
        ),
        (
            "float",
            "(const N 1.5)\n(fn _start () void (sys.exit 0))\n",
            "int_literal",
            "float",
        ),
        (
            "ident",
            "(const X 1)\n(const N X)\n(fn _start () void (sys.exit N))\n",
            "int_literal",
            "ident",
        ),
        (
            "missing",
            "(const N)\n(fn _start () void (sys.exit 0))\n",
            "int_literal",
            "rparen",
        ),
        (
            "extra",
            "(const N 1 2)\n(fn _start () void (sys.exit N))\n",
            "rparen",
            "int",
        ),
        (
            "nested",
            "(fn _start () void\n  (const N 1)\n  (sys.exit N))\n",
            "statement",
            "ident",
        ),
    ];
    for (name, src, expected, found_kind) in cases {
        let dir = workdir(&format!("e54_04_bad_{name}"));
        let file = dir.join("prog.sl");
        std::fs::write(&file, src).unwrap();
        let (code, json) = check_llm(&file);
        assert_eq!(code, 1, "{name}: {json}");
        assert_eq!(json.matches("\"code\":").count(), 1, "{name}: {json}");
        assert!(
            json.contains("\"code\":\"E_PARSE_UNEXPECTED_TOKEN\""),
            "{name}: {json}"
        );
        assert_eq!(
            json_string_field(&json, "expected"),
            expected,
            "{name}: {json}"
        );
        assert_eq!(
            json_string_field(&json, "found_kind"),
            found_kind,
            "{name}: {json}"
        );
        if name == "nested" {
            assert!(
                json.contains("ожидалось определение `(fn ...)`"),
                "{name}: {json}"
            );
        }
    }
}

/// `--dump-spec` содержит форму `const`, правило `const_literal_only` и
/// `const` в зарезервированных словах; номер версии схемы не изменился.
#[test]
fn dump_spec_lists_const_form_and_rule() {
    let out = Command::new(BIN).arg("--dump-spec").output().unwrap();
    assert!(out.status.success());
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(json.contains("\"spec_version\":4"), "{json}");
    assert!(json.contains("\"name\":\"const\""), "нет формы const");
    assert!(
        json.contains("(const <имя> <int-литерал>)"),
        "нет синтаксиса const"
    );
    assert!(
        json.contains("\"id\":\"const_literal_only\""),
        "нет правила"
    );
    assert!(
        json.contains("\"diagnostics\":[\"E_PARSE_UNEXPECTED_TOKEN\",\"E_SEMA_DUPLICATE_NAME\"]"),
        "нет диагностик правила const_literal_only"
    );
    assert!(
        json.contains("\"reserved\":[\"fn\",\"inline\",\"const\","),
        "const отсутствует в reserved"
    );
}

/// Программа с `const` проходит все front-end команды: локальный `--context`
/// (status ok), `--opt-report` и `--explain` (константы подставлены до sema).
#[test]
fn const_program_is_accepted_by_ai_frontends() {
    let dir = workdir("e54_04_frontends");
    let file = dir.join("prog.sl");
    std::fs::write(&file, CONST_PROGRAM).unwrap();
    let ctx = Command::new(BIN)
        .args(["--llm", "--context", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        ctx.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ctx.stdout)
    );
    let ctx_json = String::from_utf8_lossy(&ctx.stdout);
    assert!(ctx_json.contains("\"status\":\"ok\""), "{ctx_json}");
    assert!(ctx_json.contains("\"name\":\"_start\""), "{ctx_json}");
    assert!(ctx_json.contains("\"used_operations\""), "{ctx_json}");
    for args in [vec!["--llm", "--opt-report"], vec!["--llm", "--explain"]] {
        let out = Command::new(BIN).arg(&file).args(&args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let json = String::from_utf8_lossy(&out.stdout);
        assert!(json.contains("\"status\":\"ok\""), "{args:?}: {json}");
    }
}

// ---------- E54-05: импорт файлов `import` ----------

fn fixtures_import(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/import")
        .join(name)
}

fn run_bin(args: &[&str]) -> (i32, String) {
    let out = Command::new(BIN).args(args).output().expect("sandyc");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

/// `main.sl` импортирует `lib.sl` (функция + const): натив == `slref` в
/// default и `--bounds-check`, `--strip` и `--check` работают как обычно.
#[test]
fn import_main_program_compiles_and_matches_model() {
    let file = fixtures_import("main.sl");
    let dir = workdir("e54_05_main");
    for (label, extra) in [
        ("plain", Vec::<&str>::new()),
        ("bc", vec!["--bounds-check"]),
        ("strip", vec!["--strip"]),
    ] {
        let exe = dir.join(format!("main_{label}"));
        let out = Command::new(BIN)
            .arg(&file)
            .args(&extra)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("компилятор");
        assert!(
            out.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let (code, stdout, stderr) = run(&exe, &[]);
        assert_eq!(code, 0, "{label}: stderr={stderr:?}");
        assert_eq!(stdout, "15\n", "{label}");
        assert!(stderr.is_empty(), "{label}: {stderr:?}");
        let (mcode, mout) = run_model(&file);
        assert_eq!((mcode, mout.as_str()), (0, "15\n"), "{label}: slref");
    }
    let (code, json) = run_bin(&[file.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(code, 0, "{json}");
    assert!(json.contains("\"status\":\"ok\""), "{json}");
    // --verify: модель и нативная сборка видят импортированный модуль.
    let out = Command::new(BIN)
        .arg(&file)
        .args(["--llm", "--verify", "--allow-exec"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let verify_json = String::from_utf8_lossy(&out.stdout);
    assert!(
        verify_json.contains("\"status\":\"verified\""),
        "{verify_json}"
    );
}

/// Транзитивный импорт (`sub/a.sl`, `sub/b.sl` → `../lib.sl`) и двойной
/// импорт одного канонического пути: включение однократное, дубликатов нет.
#[test]
fn import_transitive_and_double_import_link_once() {
    let file = fixtures_import("chain_main.sl");
    let dir = workdir("e54_05_chain");
    let exe = dir.join("chain");
    let out = Command::new(BIN)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let (code, stdout, stderr) = run(&exe, &[]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stdout, "12\n14\n");
    let (mcode, mout) = run_model(&file);
    assert_eq!((mcode, mout.as_str()), (0, "12\n14\n"), "slref");
    let (code_bc, out_bc, err_bc) = {
        let exe_bc = dir.join("chain_bc");
        let out = Command::new(BIN)
            .arg(&file)
            .arg("--bounds-check")
            .arg("-o")
            .arg(&exe_bc)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        run(&exe_bc, &[])
    };
    assert_eq!(code_bc, 0, "stderr={err_bc:?}");
    assert_eq!(out_bc, "12\n14\n");
}

/// Ошибки импорта: цикл (`reason=cycle`, `path`, `chain`, `origin_file`),
/// отсутствующий файл (`not_found`), абсолютный путь (`absolute_path`) и
/// NUL в пути; все — `E_IO`, `stage: io`, `operation: import`, код 1.
#[test]
fn import_cycle_missing_absolute_and_nul_report_io_errors() {
    let (code, json) = run_bin(&[
        fixtures_import("cycle_a.sl").to_str().unwrap(),
        "--llm",
        "--check",
    ]);
    assert_eq!(code, 1, "{json}");
    assert_eq!(json.matches("\"code\":").count(), 1, "{json}");
    assert!(json.contains("\"code\":\"E_IO\""), "{json}");
    assert!(json.contains("\"stage\":\"io\""), "{json}");
    assert_eq!(json_string_field(&json, "operation"), "import");
    assert_eq!(json_string_field(&json, "reason"), "cycle");
    assert_eq!(json_string_field(&json, "path"), "cycle_a.sl");
    assert_eq!(json_string_field(&json, "origin_file"), "cycle_b.sl");
    let chain = json_string_field(&json, "chain");
    assert!(
        chain.contains("cycle_b.sl") && chain.contains("cycle_a.sl"),
        "chain: {chain}"
    );

    let (code, json) = run_bin(&[
        fixtures_import("missing.sl").to_str().unwrap(),
        "--llm",
        "--check",
    ]);
    assert_eq!(code, 1, "{json}");
    assert!(json.contains("\"code\":\"E_IO\""), "{json}");
    assert_eq!(json_string_field(&json, "operation"), "import");
    assert_eq!(json_string_field(&json, "reason"), "not_found");
    assert_eq!(json_string_field(&json, "path"), "no_such_file.sl");
    assert!(!json.contains("origin_file"), "{json}");

    let (code, json) = run_bin(&[
        fixtures_import("absolute.sl").to_str().unwrap(),
        "--llm",
        "--check",
    ]);
    assert_eq!(code, 1, "{json}");
    assert!(json.contains("\"code\":\"E_IO\""), "{json}");
    assert_eq!(json_string_field(&json, "operation"), "import");
    assert_eq!(json_string_field(&json, "reason"), "absolute_path");
    assert_eq!(json_string_field(&json, "path"), "/etc/hosts");

    let dir = workdir("e54_05_nul");
    let file = dir.join("main.sl");
    let mut bytes = b"(import \"a".to_vec();
    bytes.push(0);
    bytes.extend_from_slice(b"b.sl\")\n(fn _start () void (sys.exit 0))\n");
    std::fs::write(&file, bytes).unwrap();
    let (code, json) = run_bin(&[file.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(code, 1, "{json}");
    assert!(json.contains("\"code\":\"E_IO\""), "{json}");
    assert_eq!(json_string_field(&json, "operation"), "import");
    assert_eq!(json_string_field(&json, "reason"), "nul_in_path");
}

/// Ошибки в импортируемом файле: `span` — строка/колонка этого файла,
/// `details.origin_file` — путь импорта как в директиве; `file` отчёта
/// остаётся путём входа. Парс, тип, дубликат функции и дубликат константы.
#[test]
fn import_errors_keep_origin_file_and_position() {
    let cases = [
        (
            "bad_parse.sl",
            "E_PARSE_UNEXPECTED_TOKEN",
            "bad_parse_lib.sl",
            "3",
            "1",
        ),
        (
            "bad_type.sl",
            "E_SEMA_TYPE_MISMATCH",
            "bad_type_lib.sl",
            "2",
            "19",
        ),
        (
            "dup_func.sl",
            "E_SEMA_DUPLICATE_NAME",
            "dup_func_lib.sl",
            "1",
            "1",
        ),
        (
            "dup_const.sl",
            "E_SEMA_DUPLICATE_NAME",
            "dup_const_lib.sl",
            "1",
            "1",
        ),
    ];
    for (fixture, expected_code, origin, line, col) in cases {
        let file = fixtures_import(fixture);
        let file_text = file.to_string_lossy().to_string();
        let (code, json) = run_bin(&[&file_text, "--llm", "--check"]);
        assert_eq!(code, 1, "{fixture}: {json}");
        assert_eq!(json.matches("\"code\":").count(), 1, "{fixture}: {json}");
        assert!(
            json.contains(&format!("\"code\":\"{expected_code}\"")),
            "{fixture}: {json}"
        );
        assert_eq!(
            json_string_field(&json, "origin_file"),
            origin,
            "{fixture}: {json}"
        );
        assert_eq!(json_number_field(&json, "line"), line, "{fixture}: {json}");
        assert_eq!(json_number_field(&json, "column"), col, "{fixture}: {json}");
        assert!(
            json.contains(&format!("\"file\":\"{file_text}\"")),
            "{fixture}: поле file отчёта должно остаться путём входа: {json}"
        );
        if fixture.starts_with("dup_") {
            assert_eq!(
                json_string_field(&json, "first_line"),
                "2",
                "{fixture}: {json}"
            );
            assert_eq!(
                json_string_field(&json, "first_column"),
                "1",
                "{fixture}: {json}"
            );
        }
    }
    // `import` в теле функции — синтаксическая ошибка верхнего уровня.
    let dir = workdir("e54_05_nested");
    let file = dir.join("nested.sl");
    std::fs::write(
        &file,
        "(fn _start () void\n  (import \"lib.sl\")\n  (sys.exit 0))\n",
    )
    .unwrap();
    let (code, json) = run_bin(&[file.to_str().unwrap(), "--llm", "--check"]);
    assert_eq!(code, 1, "{json}");
    assert!(
        json.contains("\"code\":\"E_PARSE_UNEXPECTED_TOKEN\""),
        "{json}"
    );
    assert!(json.contains("ожидалось определение `(fn ...)`"), "{json}");
}

/// Локальный `--context` на файле с импортом: импорты допускаются (sema
/// видит общий модуль, `status: ok`), но `source` описывает только файл
/// входа — без рекурсивного включения импортированных функций/переменных.
#[test]
fn import_context_analyzes_entry_only() {
    let file = fixtures_import("main.sl");
    let (code, json) = run_bin(&["--llm", "--context", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{json}");
    assert!(json.contains("\"status\":\"ok\""), "{json}");
    assert!(
        json.contains("\"functions\":[{\"name\":\"_start\""),
        "в source не должно быть функций импорта: {json}"
    );
    assert!(
        !json.contains("addN\","),
        "функция импорта попала в functions: {json}"
    );
    assert!(json.contains("\"called_functions\":[\"addN\"]"), "{json}");
    assert!(
        json.contains("\"used_operations\":[\"print.i64\",\"sys.exit\"]"),
        "{json}"
    );
    // Ошибка в импорте в контексте: status error, origin_file на месте.
    let bad = fixtures_import("bad_type.sl");
    let (code, json) = run_bin(&["--llm", "--context", bad.to_str().unwrap()]);
    assert_eq!(code, 1, "{json}");
    assert!(json.contains("\"status\":\"error\""), "{json}");
    assert!(json.contains("\"code\":\"E_SEMA_TYPE_MISMATCH\""), "{json}");
    assert_eq!(json_string_field(&json, "origin_file"), "bad_type_lib.sl");
}

/// `--dump-spec` содержит форму `import` и `import` в зарезервированных
/// словах; `program` упоминает директивы импорта.
#[test]
fn dump_spec_lists_import_form() {
    let out = Command::new(BIN).arg("--dump-spec").output().unwrap();
    assert!(out.status.success());
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(json.contains("\"name\":\"import\""), "нет формы import");
    assert!(
        json.contains("(import \\\"<относительный путь>\\\")"),
        "нет синтаксиса import"
    );
    assert!(
        json.contains("\"reserved\":[\"fn\",\"inline\",\"const\",\"import\","),
        "import отсутствует в reserved"
    );
    assert!(
        json.contains("директивы импорта"),
        "grammar.program не упоминает импорт"
    );
}

// ---------- E54-06: стандартная библиотека lib/std.sl ----------

const STDLIB_STDOUT: &str = "\
const=ok
mem=ok
str=ok
0|-42|123456789|-9223372036854775808
-987
0.000000|1.500000|-2.250000|0.125000
io=ok
rng=ok
futex=ok
std ok
";

/// lib/std.sl: тестовая программа tests/fixtures/std_use.sl импортирует его,
/// проверяет каждый хелпер и границы; натив в default/--bounds-check/--strip
/// даёт один и тот же stdout, код 0, --bounds-check без PANIC; --strip не
/// меняет результат; --llm --check — status ok.
#[test]
fn std_library_helpers_work_in_all_modes() {
    let dir = workdir("e54_06_std");
    let tree = dir.join("tree");
    std::fs::create_dir_all(tree.join("tests/fixtures")).unwrap();
    std::fs::create_dir_all(tree.join("lib")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("lib/std.sl"),
        tree.join("lib/std.sl"),
    )
    .unwrap();
    let entry = tree.join("tests/fixtures/std_use.sl");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/std_use.sl"),
        &entry,
    )
    .unwrap();

    let out = Command::new(BIN)
        .arg(&entry)
        .args(["--llm", "--check"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let check = String::from_utf8_lossy(&out.stdout);
    assert!(check.contains("\"status\":\"ok\""), "{check}");

    for (label, extra) in [
        ("default", Vec::<&str>::new()),
        ("bounds", vec!["--bounds-check"]),
        ("strip", vec!["--strip"]),
    ] {
        let exe = dir.join(format!("std_use_{label}"));
        let out = Command::new(BIN)
            .arg(&entry)
            .args(&extra)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("компилятор");
        assert!(
            out.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let run_out = Command::new(&exe).current_dir(&dir).output().expect("ELF");
        let code = run_out.status.code().expect("сигнал");
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        let stderr = String::from_utf8_lossy(&run_out.stderr);
        assert_eq!(code, 0, "{label}: stderr={stderr:?} stdout={stdout:?}");
        assert_eq!(stdout, STDLIB_STDOUT, "{label}");
        assert!(stderr.is_empty(), "{label}: stderr={stderr:?}");
        let written = std::fs::read_to_string(dir.join("std_use.tmp")).unwrap();
        assert_eq!(written, "hello world", "{label}");
        std::fs::remove_file(dir.join("std_use.tmp")).unwrap();
    }
}

// ---------- E54-07: f32-литералы ----------

const F32_BITS_SRC: &str = r#"
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.f32 b 0 0.1f32)
  (print.hex64 (load.u32 b 0))
  (store.f32 b 0 1.0f32)
  (print.hex64 (load.u32 b 0))
  (store.f32 b 0 3.14159265f32)
  (print.hex64 (load.u32 b 0))
  (store.f32 b 0 -0.25f32)
  (print.hex64 (load.u32 b 0))
  (store.f32 b 0 1e-3f32)
  (print.hex64 (load.u32 b 0))
  (let (x f32) 0.5f32)
  (let (y f32) (f32.add x 0.25f32))
  (print.i64 (f32.lt x y))
  (let (z f32) (f32.mul y 2.0f32))
  (store.f32 b 0 z)
  (print.hex64 (load.u32 b 0))
  (sys.exit 0))
"#;

const F32_BITS_OUT: &str = "\
0x000000003dcccccd
0x000000003f800000
0x0000000040490fdb
0x00000000be800000
0x000000003a83126f
1
0x000000003fc00000
";

/// Точные биты f32-литералов (0.1f32, 1.0f32, 3.14159265f32, -0.25f32,
/// 1e-3f32), арифметика f32 и slref-дифференциал; default и --bounds-check.
#[test]
fn f32_literals_store_exact_bits_and_match_model() {
    let (dir, file) = compile("e54_07_bits", F32_BITS_SRC, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stdout, F32_BITS_OUT);
    assert!(stderr.is_empty(), "stderr={stderr:?}");
    let (mcode, mout) = run_model(&file);
    assert_eq!((mcode, mout.as_str()), (0, F32_BITS_OUT), "slref");
    let (bdir, _) = compile("e54_07_bits_bc", F32_BITS_SRC, &["--bounds-check"]);
    let (bcode, bout, berr) = run(&bdir.join("prog"), &[]);
    assert_eq!(bcode, 0, "stderr={berr:?}");
    assert_eq!(bout, F32_BITS_OUT);
    assert!(berr.is_empty(), "stderr={berr:?}");
    // Модель и натив совпали побитово.
    let out = Command::new(BIN)
        .arg(&file)
        .args(["--llm", "--verify", "--allow-exec"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(json.contains("\"status\":\"verified\""), "{json}");
}

/// f32-литералы в параметрах/возвратах/вызовах/inline-функции, сравнениях
/// и как аргумент, ожидающий f32 (vec.splat с контекстом vec4f).
#[test]
fn f32_literals_work_in_functions_inline_and_vectors() {
    let src = r#"
(inline fn twice ((x f32)) f32
  (ret (f32.add x x)))

(fn half ((x f32)) f32
  (ret (f32.mul x 0.5f32)))

(fn _start () void
  (let (r f32) (call half 3.0f32))
  (print.i64 (f32.eq r 1.5f32))
  (print.i64 (f32.eq (call twice 1.25f32) 2.5f32))
  (let (n f32) -0.25f32)
  (if (f32.lt n 0.0f32) (print.str "neg\n"))
  (let (b ptr) (alloc_aligned 64 64))
  (let (v vec4f) (vec.splat 0.5f32))
  (vec.store b 0 v)
  (print.hex64 (load.u32 b 0))
  (sys.exit 0))
"#;
    let (dir, file) = compile("e54_07_ctx", src, &[]);
    let (code, stdout, stderr) = run(&dir.join("prog"), &[]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(stdout, "1\n1\nneg\n0x000000003f000000\n");
    let (mcode, mout) = run_model(&file);
    assert_eq!(
        (mcode, mout.as_str()),
        (0, "1\n1\nneg\n0x000000003f000000\n"),
        "slref"
    );
    let (bdir, _) = compile("e54_07_ctx_bc", src, &["--bounds-check"]);
    let (bcode, bout, berr) = run(&bdir.join("prog"), &[]);
    assert_eq!(bcode, 0, "stderr={berr:?}");
    assert_eq!(bout, "1\n1\nneg\n0x000000003f000000\n");
}

/// Диагностика: смешение f32/f64 (включая суффикс f32) — E_SEMA_TYPE_MISMATCH
/// с actual/expected; `0.5f16` — E_LEX_INVALID_CHAR; `0.5 f32` — парсер.
#[test]
fn f32_literal_errors_are_reported_precisely() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "(fn _start () void (let (x f64) 0.5f32) (sys.exit 0))",
            "E_SEMA_TYPE_MISMATCH",
            "инициализатор имеет тип `f32`",
        ),
        (
            "(fn _start () void (let (x f32) 0.5) (sys.exit 0))",
            "E_SEMA_TYPE_MISMATCH",
            "инициализатор имеет тип `f64`",
        ),
        (
            "(fn _start () void (let (x f32) (f32.add 0.5f32 0.5)) (sys.exit 0))",
            "E_SEMA_TYPE_MISMATCH",
            "ожидался тип `f32`, получен `f64`",
        ),
        (
            "(fn _start () void (let (x f64) (f64.add 0.5f32 1.0)) (sys.exit 0))",
            "E_SEMA_TYPE_MISMATCH",
            "ожидался тип `f64`, получен `f32`",
        ),
        (
            "(fn _start () void (let (x f32) 0.5f16) (sys.exit 0))",
            "E_LEX_INVALID_CHAR",
            "недопустимый символ `f`",
        ),
        (
            "(fn _start () void (let (x f32) 0.5 f32) (sys.exit 0))",
            "E_PARSE_UNEXPECTED_TOKEN",
            "ожидалась `)`",
        ),
    ];
    for (index, (src, code_expected, message_part)) in cases.iter().enumerate() {
        let dir = workdir(&format!("e54_07_err_{index}"));
        let file = dir.join("prog.sl");
        std::fs::write(&file, src).unwrap();
        let (code, json) = run_bin(&[file.to_str().unwrap(), "--llm", "--check"]);
        assert_eq!(code, 1, "{src}: {json}");
        assert!(
            json.contains(&format!("\"code\":\"{code_expected}\"")),
            "{src}: {json}"
        );
        assert!(json.contains(message_part), "{src}: {json}");
        if *code_expected == "E_SEMA_TYPE_MISMATCH" {
            assert!(
                json.contains("\"actual\":\"f32\"") || json.contains("\"actual\":\"f64\""),
                "{src}: {json}"
            );
        }
        if *code_expected == "E_LEX_INVALID_CHAR" {
            assert!(json.contains("\"character\":\"f\""), "{src}: {json}");
        }
    }
}

/// --dump-spec: float_literals описывает суффикс f32, expressions не
/// расширены; --context/--opt-report/--explain принимают f32-литерал.
#[test]
fn f32_literals_in_dump_spec_and_tools() {
    let out = Command::new(BIN).arg("--dump-spec").output().unwrap();
    assert!(out.status.success());
    let spec = String::from_utf8_lossy(&out.stdout);
    assert!(
        spec.contains("суффикс `f32` даёт литерал f32"),
        "grammar.float_literals: {spec}"
    );
    assert!(
        spec.contains("\"expressions\":[\"int\",\"float\",\"str\",\"ident\",\"call\",\"op_call\"]"),
        "grammar.expressions изменён"
    );
    let dir = workdir("e54_07_tools");
    let file = dir.join("prog.sl");
    std::fs::write(
        &file,
        "(fn _start () void\n  (let (x f32) 0.5f32)\n  (print.i64 (f32.lt x 1.0f32))\n  (sys.exit 0))\n",
    )
    .unwrap();
    let (code, json) = run_bin(&["--llm", "--context", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{json}");
    assert!(json.contains("\"status\":\"ok\""), "{json}");
    let (code, json) = run_bin(&[file.to_str().unwrap(), "--llm", "--opt-report"]);
    assert_eq!(code, 0, "{json}");
    assert!(json.contains("\"status\":\"ok\""), "{json}");
    let (code, json) = run_bin(&[file.to_str().unwrap(), "--llm", "--explain"]);
    assert_eq!(code, 0, "{json}");
    assert!(json.contains("\"status\":\"ok\""), "{json}");
}

// ---------- E54-08: документация ловушек ----------

/// SPEC.md (§4/§7), AGENTS.md (§4) и docs/ai/generation-guide.md содержат
/// явные предупреждения про `(if c a b)` и `alloc_aligned` в воркере со
/// ссылками друг на друга и на futex-барьер `lib/std.sl`.
#[test]
fn trap_docs_warn_about_if_and_worker_alloc_aligned() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let spec = std::fs::read_to_string(root.join("SPEC.md")).unwrap();
    assert!(
        spec.contains("Ловушка `(if c a b)`"),
        "SPEC §4: нет ловушки if"
    );
    assert!(
        spec.contains("Альтернатива пишется только как `(if c a (else b))`"),
        "SPEC §4: нет правильной формы (else ...)"
    );
    assert!(
        spec.contains("пустая ветка `then` — `(if c (else ...))`"),
        "SPEC §4: нет пустой ветки"
    );
    assert!(
        spec.contains("Ловушка: `alloc_aligned` в воркере — один буфер на все потоки."),
        "SPEC §7: нет предупреждения alloc_aligned в воркере"
    );
    assert!(
        spec.contains("**тот же адрес**") && spec.contains("ws = base + tid * stride"),
        "SPEC §7: нет паттерна base + tid*stride"
    );
    assert!(
        spec.contains("стек") && spec.contains("64 КБ") && spec.contains("`lib/std.sl` (§14)"),
        "SPEC §7: нет стека/ссылки на lib/std.sl"
    );

    let agents = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(
        agents.contains("Ловушка `(if c a b)`"),
        "AGENTS: нет ловушки if"
    );
    assert!(
        agents.contains("`(if c a (else b))`") && agents.contains("`(if c (else ...))`"),
        "AGENTS: нет правильных форм if"
    );
    assert!(
        agents.contains("Потоки и `alloc_aligned`") && agents.contains("ws = base + tid * stride"),
        "AGENTS: нет предупреждения про воркер и alloc_aligned"
    );
    assert!(
        agents.contains("`lib/std.sl`") && agents.contains("`SPEC.md` §7, §14"),
        "AGENTS: нет ссылки на SPEC §7/§14 и stdlib"
    );

    let guide = std::fs::read_to_string(root.join("docs/ai/generation-guide.md")).unwrap();
    assert!(
        guide.contains("Ловушка:** `(if c a b)`") && guide.contains("`SPEC.md` §4, `AGENTS.md` §4"),
        "docs/ai: гайд не ссылается на предупреждение про if"
    );
    assert!(
        guide.contains("`SPEC.md` §7, §14, `AGENTS.md` §4")
            && guide.contains("ws = base + tid * stride"),
        "docs/ai: гайд не ссылается на предупреждение про alloc_aligned/потоки"
    );
}
