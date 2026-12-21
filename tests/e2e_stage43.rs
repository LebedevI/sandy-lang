//! Этап 43, пункт 1: аудит dependency/alias analysis и доказательств
//! безопасности автовекторизации (`src/vectorize.rs`).
//!
//! Регрессии двух подтверждённых дефектов и проверки границ доказательства
//! независимости обращений: спекулятивные загрузки в условных ветвях
//! (`conditional_load`) и условная редукция с лишними операциями в ветви.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

/// Компилирует `prog.sl`; возвращает каталог и stdout компилятора.
fn compile_capture(name: &str, src: &str, extra: &[&str]) -> (PathBuf, String) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&file)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась ({name}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, String::from_utf8_lossy(&out.stdout).to_string())
}

fn compile(name: &str, src: &str, extra: &[&str]) -> PathBuf {
    compile_capture(name, src, extra).0
}

fn run(dir: &Path) -> (i32, String, String) {
    let out = Command::new(dir.join("prog"))
        .current_dir(dir)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn ins_lines(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("prog.asm"))
        .expect("нет .asm")
        .lines()
        .filter(|l| !l.trim_start().starts_with(';'))
        .map(|l| l.to_string())
        .collect()
}

fn assert_no_ymm(ins: &[String], name: &str) {
    assert!(
        !ins.iter().any(|l| l.contains("ymm")),
        "цикл обязан остаться скалярным ({name}):\n{}",
        ins.join("\n")
    );
}

/// Компилирует с JSON-диагностикой и проверяет причину отказа.
fn assert_rejected(name: &str, src: &str, extra: &[&str], reason: &str) -> PathBuf {
    let mut args = vec!["--diagnostics=json"];
    args.extend_from_slice(extra);
    let (dir, json) = compile_capture(name, src, &args);
    let needle = format!("\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"{reason}\"");
    assert!(
        json.contains(&needle),
        "ожидался отказ {reason} ({name}):\n{json}"
    );
    dir
}

/// Загрузка в then-ветви (включая инвариантную и в условии вложенного if)
/// не спекулируется: отказ `conditional_load`, вывод совпадает с `--no-vec`.
#[test]
fn conditional_load_is_rejected_as_unsafe_speculation() {
    let make = |branch: &str| {
        format!(
            r#"
(fn _start () void
  (let (a ptr) (alloc_aligned 256 64))
  (let (c ptr) (alloc_aligned 256 64))
  (let (b ptr) (alloc_aligned 64 64))
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.f64 a (i64.mul k 8) (i64.to_f64 (i64.sub 8 k)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 24)
    (let (flag f64) (load.f64 a (i64.mul i 8)))
    (let (y f64) 0.0)
    (if (f64.gt flag 0.0)
        {branch})
    (store.f64 c (i64.mul i 8) y)
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 24)
    (print.f64 (load.f64 c (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#
        )
    };
    let cases = [
        ("indexed", "(set y (load.f64 b (i64.mul i 8)))"),
        ("invariant", "(set y (load.f64 b 0))"),
        (
            "nested_cond",
            "(if (f64.gt (load.f64 b (i64.mul i 8)) 0.0) (set y 1.0))",
        ),
    ];
    for (case, branch) in cases {
        let src = make(branch);
        let name = format!("s43_condload_{case}");
        let dv = assert_rejected(&name, &src, &[], "conditional_load");
        let dn = compile(&format!("{name}_novec"), &src, &["--no-vec"]);
        let (cv, ov, ev) = run(&dv);
        let (cn, on, en) = run(&dn);
        assert_eq!(cv, 0, "{case}: vec stderr: {ev}");
        assert_eq!(cn, 0, "{case}: novec stderr: {en}");
        assert_eq!(ov, on, "{case}: расхождение vec/no-vec");
    }
}

/// Исходный сценарий падения: большие N, буфер `b` в конце `.bss`;
/// спекулятивная векторная загрузка читала за границей буфера (SIGSEGV).
/// После исправления — отказ `conditional_load`, код 0.
#[test]
fn masked_load_past_allocation_does_not_crash() {
    let src = r#"
(fn _start () void
  (let (a ptr) (alloc_aligned 800000 64))
  (let (c ptr) (alloc_aligned 800000 64))
  (let (b ptr) (alloc_aligned 64 64))
  (let (k i64) 0)
  (while (i64.lt k 100000)
    (store.f64 a (i64.mul k 8) 0.0)
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 100000)
    (let (flag f64) (load.f64 a (i64.mul i 8)))
    (let (y f64) 0.0)
    (if (f64.gt flag 0.0)
        (set y (load.f64 b (i64.mul i 8))))
    (store.f64 c (i64.mul i 8) y)
    (set i (i64.add i 1)))
  (print.i64 0)
  (sys.exit 0))
"#;
    let dir = assert_rejected("s43_maskload_crash", src, &[], "conditional_load");
    let (code, out, err) = run(&dir);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "0\n");
}

/// Условная редукция с дополнительной операцией в ветви (let перед set acc)
/// ранее молча теряла обновление аккумулятора. Теперь — отказ, скаляр 812.
#[test]
fn conditional_reduction_with_extra_ops_is_not_dropped() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (k i64) 0)
  (while (i64.lt k 32)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.sub k 3)))
    (set k (i64.add k 1)))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 32)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (if (f64.gt v 0.0)
        (let (t f64) (f64.mul v 2.0))
        (set acc (f64.add acc t)))
    (set i (i64.add i 1)))
  (print.f64 acc)
  (sys.exit 0))
"#;
    let dv = assert_rejected(
        "s43_condreduce",
        src,
        &["--vec-reduce"],
        "unsupported_expression",
    );
    let dn = compile("s43_condreduce_novec", src, &["--no-vec"]);
    let (cv, ov, ev) = run(&dv);
    let (cn, on, en) = run(&dn);
    assert_eq!(cv, 0, "vec stderr: {ev}");
    assert_eq!(cn, 0, "novec stderr: {en}");
    assert_eq!(ov, "812.000000000000000\n");
    assert_eq!(ov, on);
    assert_no_ymm(&ins_lines(&dv), "s43_condreduce");
}

/// Доказанная независимость одной аллокации по непересекающимся диапазонам
/// (p[0..16), q = p+256) разрешает векторизацию; вывод совпадает с `--no-vec`.
#[test]
fn disjoint_same_allocation_ranges_are_independent() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 512 64))
  (let (q ptr) (ptr.add p 256))
  (let (k i64) 0)
  (while (i64.lt k 16)
    (store.f64 p (i64.mul k 8) (i64.to_f64 k))
    (store.f64 q (i64.mul k 8) (i64.to_f64 (i64.add k 100)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 16)
    (store.f64 p (i64.mul i 8) (f64.add (load.f64 q (i64.mul i 8)) 1.0))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 16)
    (print.f64 (load.f64 p (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let (dir, json) = compile_capture("s43_disjoint", src, &["--diagnostics=json"]);
    assert!(
        json.contains("\"status\":\"applied\",\"reason\":\"applied_elementwise\""),
        "ожидалась векторизация независимых диапазонов:\n{json}"
    );
    let dv = dir;
    let dn = compile("s43_disjoint_novec", src, &["--no-vec"]);
    let (cv, ov, ev) = run(&dv);
    let (cn, on, en) = run(&dn);
    assert_eq!(cv, 0, "vec stderr: {ev}");
    assert_eq!(cn, 0, "novec stderr: {en}");
    assert_eq!(ov, on, "расхождение vec/no-vec");
    assert!(ins_lines(&dv).iter().any(|l| l.contains("ymm")));
}

/// Перекрывающиеся диапазоны и неконстантные границы одной аллокации
/// остаются скалярными (`possible_alias`).
#[test]
fn overlapping_or_unknown_same_allocation_ranges_stay_scalar() {
    let overlap = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 256 64))
  (let (q ptr) (ptr.add p 32))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 p (i64.mul i 8)
      (f64.add (load.f64 q (i64.mul i 8)) 1.0))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 8)
    (print.f64 (load.f64 p (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let dv = assert_rejected("s43_overlap", overlap, &[], "possible_alias");
    let dn = compile("s43_overlap_novec", overlap, &["--no-vec"]);
    let (cv, ov, ev) = run(&dv);
    let (cn, on, en) = run(&dn);
    assert_eq!(cv, 0, "vec stderr: {ev}");
    assert_eq!(cn, 0, "novec stderr: {en}");
    assert_eq!(ov, on);
    assert_no_ymm(&ins_lines(&dv), "s43_overlap");

    let dyn_bound = r#"
(fn kernel ((n i64)) void
  (let (p ptr) (alloc_aligned 512 64))
  (let (q ptr) (ptr.add p 256))
  (let (i i64) 0)
  (while (i64.lt i n)
    (store.f64 p (i64.mul i 8) (f64.add (load.f64 q (i64.mul i 8)) 1.0))
    (set i (i64.add i 1)))
  (ret))
(fn _start () void
  (call kernel 8)
  (sys.exit 0))
"#;
    let (_dir, json) = compile_capture("s43_dynbound", dyn_bound, &["--diagnostics=json", "-S"]);
    assert!(json.contains("\"function\":\"kernel\""), "{json}");
    assert!(
        json.contains(
            "\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"possible_alias\""
        ),
        "динамическая граница не должна доказывать независимость:\n{json}"
    );
}
