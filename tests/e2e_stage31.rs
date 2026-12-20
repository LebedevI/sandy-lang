//! Этап 31: автовекторизация элемент-wise циклов f64/f32 (`src/vectorize.rs`).
//!
//! Пропуск AST→AST переписывает независимые float-циклы на AVX-интринсики
//! (`vec4d` / `vec8f`) + скалярный хвост. Гарантия — побитовое совпадение
//! со скалярным прогоном (`--no-vec`), никаких AVX2/FMA и недетерминизма.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> PathBuf {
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
    dir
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

fn asm_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm")
}

/// Строки с инструкциями (без комментариев `;`) — для проверок по .asm.
fn ins_lines(dir: &Path) -> Vec<String> {
    asm_text(dir)
        .lines()
        .filter(|l| !l.trim_start().starts_with(';'))
        .map(|l| l.to_string())
        .collect()
}

fn assert_no_avx2(ins: &[String]) {
    for l in ins {
        let t = l.trim_start();
        for bad in ["vpmulld", "vpbroadcast", "vfmadd", "vfmsub", "padd", "pmul"] {
            assert!(!t.contains(bad), "запрещённая инструкция `{bad}`: {l}");
        }
    }
}

fn assert_has_ymm(ins: &[String], mnem_prefix: &str) {
    assert!(
        ins.iter()
            .any(|l| l.trim_start().starts_with(mnem_prefix) && l.contains("ymm")),
        "не найдена `{mnem_prefix} … ymm`:\n{}",
        ins.join("\n")
    );
}

fn assert_no_ymm(ins: &[String]) {
    assert!(
        !ins.iter().any(|l| l.contains("ymm")),
        "цикл не должен векторизоваться, но ymm появился:\n{}",
        ins.join("\n")
    );
}

/// Компилирует и запускает программу с векторизацией и с `--no-vec`;
/// вывод обязан совпасть побайтово, а код возврата быть 0.
fn assert_matches_no_vec(name: &str, src: &str) -> Vec<String> {
    let dv = compile(&format!("{name}_vec"), src, &[]);
    let dn = compile(&format!("{name}_novec"), src, &["--no-vec"]);
    let (cv, ov, ev) = run(&dv);
    let (cn, on, en) = run(&dn);
    assert_eq!(cv, 0, "vec stderr ({name}): {ev}");
    assert_eq!(cn, 0, "novec stderr ({name}): {en}");
    assert_eq!(ov, on, "расхождение vec/no-vec ({name})");
    let ins = ins_lines(&dv);
    assert_no_avx2(&ins);
    ins
}

/// Отрицательный кейс: цикл обязан остаться скалярным, но посчитать верно.
fn assert_not_vectorized(name: &str, src: &str, expected: &str) {
    let ins = assert_matches_no_vec(name, src);
    assert_no_ymm(&ins);
    let dir = compile(&format!("{name}_check"), src, &[]);
    let (code, out, err) = run(&dir);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, expected, "неверный результат ({name})");
}

/// y[i] = a * x[i] + y[i], N = 19 (4 векторные итерации + хвост 3).
#[test]
fn axpy_f64_matches_no_vec() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (k i64) 0)
  (while (i64.lt k 19)
    (store.f64 x (i64.mul k 8) (f64.div (i64.to_f64 k) 3.0))
    (store.f64 y (i64.mul k 8) (i64.to_f64 (i64.sub k 7)))
    (set k (i64.add k 1)))
  (let (a f64) 0.75)
  (let (i i64) 0)
  (while (i64.lt i 19)
    (store.f64 y (i64.mul i 8)
      (f64.add (f64.mul a (load.f64 x (i64.mul i 8))) (load.f64 y (i64.mul i 8))))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 19)
    (print.f64 (load.f64 y (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_axpy", src);
    assert_has_ymm(&ins, "vmulpd");
    assert_has_ymm(&ins, "vaddpd");
}

/// y[i] = a * x[i] + b (f32, 8 ланок), init = 5, N = 21 (2 итерации + хвост 0).
#[test]
fn scale_f32_nonzero_init_and_zero_tail() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.f32 x (i64.mul k 4) (i64.to_f32 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (a f32) (f64.to_f32 0.5))
  (let (b f32) (f64.to_f32 -1.25))
  (let (i i64) 5)
  (while (i64.lt i 21)
    (store.f32 y (i64.mul i 4)
      (f32.add (f32.mul a (load.f32 x (i64.mul i 4))) b))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 24)
    (print.f64 (f32.to_f64 (load.f32 y (i64.mul s 4))))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_scale_f32", src);
    assert_has_ymm(&ins, "vmulps");
    assert_has_ymm(&ins, "vaddps");
    let d = compile("s31_scale_f32_out", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 24);
    // Индексы 0..5 не тронуты (alloc_aligned зануляет память), 5..21: 0.5*(i+1)-1.25
    assert_eq!(lines[4], "0.000000000000000");
    assert_eq!(lines[5], "1.750000000000000");
    assert_eq!(lines[20], "9.250000000000000");
    assert_eq!(lines[21], "0.000000000000000");
}

/// Два входных массива, несколько store в разные базы, темпы let/set и
/// смещения вида `i*8 + 16`, `(i + 1)*8`, `i << 3`.
#[test]
fn multi_store_affine_offsets_and_temps() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (z1 ptr) (alloc_aligned 512 64))
  (let (z2 ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 16)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.add k 1)))
    (store.f64 y (i64.mul k 8) (f64.div 10.0 (i64.to_f64 (i64.add k 1))))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 14)
    (let (t f64) (f64.add (load.f64 x (i64.mul i 8)) (load.f64 y (i64.add (i64.mul i 8) 8))))
    (set t (f64.sub t 1.5))
    (store.f64 z1 (i64.shl i 3) t)
    (store.f64 z2 (i64.mul i 8)
      (f64.mul (load.f64 x (i64.mul (i64.add i 1) 8)) (load.f64 y (i64.mul i 8))))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 14)
    (print.f64 (load.f64 z1 (i64.mul s 8)))
    (print.f64 (load.f64 z2 (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_multi", src);
    assert_has_ymm(&ins, "vaddpd");
    assert_has_ymm(&ins, "vmulpd");
    let d = compile("s31_multi_out", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let vals: Vec<f64> = out.lines().map(|l| l.parse().unwrap()).collect();
    for i in 0..14 {
        let x = |j: usize| (j + 1) as f64;
        let y = |j: usize| 10.0 / (j + 1) as f64;
        let want1 = x(i) + y(i + 1) - 1.5;
        let want2 = x(i + 1) * y(i);
        assert!((vals[2 * i] - want1).abs() < 1e-12, "z1[{i}]");
        assert!((vals[2 * i + 1] - want2).abs() < 1e-12, "z2[{i}]");
    }
}

/// Инвариантная загрузка `load.f64 w 0` внутри векторного цикла обязана
/// транслироваться в broadcast одного элемента на все ланки, а не в чтение
/// четырёх разных элементов `w`.
#[test]
fn invariant_load_is_broadcast() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (w ptr) (alloc_aligned 64 64))
  (let (y ptr) (alloc_aligned 256 64))
  (store.f64 w 0 3.0)
  (store.f64 w 8 100.0)
  (store.f64 w 16 200.0)
  (store.f64 w 24 300.0)
  (let (k i64) 0)
  (while (i64.lt k 12)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 12)
    (store.f64 y (i64.mul i 8)
      (f64.mul (load.f64 x (i64.mul i 8)) (load.f64 w 0)))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 12)
    (print.f64 (load.f64 y (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_invload", src);
    assert_has_ymm(&ins, "vmulpd");
    let d = compile("s31_invload_out", src, &[]);
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let want: String = (1..=12)
        .map(|k| format!("{}.000000000000000\n", 3 * k))
        .collect();
    assert_eq!(out, want);
}

/// Хвосты 0..3 для f64 (LANES=4) и N < LANES, N = 0, отрицательный init.
#[test]
fn tails_and_edge_lengths() {
    let mut src = String::from(
        "(fn one ((n i64) (init i64)) void\n\
         \x20 (let (x ptr) (alloc_aligned 256 64))\n\
         \x20 (let (y ptr) (alloc_aligned 256 64))\n\
         \x20 (let (k i64) 0)\n\
         \x20 (while (i64.lt k 24)\n\
         \x20   (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.add k 1)))\n\
         \x20   (set k (i64.add k 1)))\n\
         \x20 (let (i i64) init)\n\
         \x20 (while (i64.lt i n)\n\
         \x20   (store.f64 y (i64.mul i 8) (f64.mul (load.f64 x (i64.mul i 8)) 2.0))\n\
         \x20   (set i (i64.add i 1)))\n\
         \x20 (print.i64 i)\n\
         \x20 (let (s i64) 0)\n\
         \x20 (while (i64.lt s 16)\n\
         \x20   (print.f64 (load.f64 y (i64.mul s 8)))\n\
         \x20   (set s (i64.add s 1)))\n\
         \x20 (ret))\n\
         (fn _start () void\n",
    );
    for (n, init) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, 0),
        (5, 0),
        (6, 0),
        (7, 0),
        (8, 0),
        (11, 3),
        (4, 5),
    ] {
        src.push_str(&format!("  (call one {n} {init})\n"));
    }
    src.push_str("  (sys.exit 0))\n");
    assert_matches_no_vec("s31_tails", &src);
}

/// Условие векторной части не должно переполняться на границах i64.
/// Для больших стартов адрес остаётся аффинным относительно начала диапазона.
#[test]
fn extreme_loop_bounds_match_no_vec() {
    let max = "9223372036854775807";
    let min = "(i64.sub -9223372036854775807 1)";
    for (name, init, n) in [
        ("min", "0", min),
        ("negative", "0", "-3"),
        ("zero", "0", "0"),
        ("short", "0", "3"),
        ("exact", "0", "4"),
        ("max_tail", "(i64.sub 9223372036854775807 2)", max),
        ("max_vector", "(i64.sub 9223372036854775807 6)", max),
    ] {
        let src = format!(
            r#"(fn _start () void
  (let (x ptr) (alloc_aligned 64 64))
  (let (i i64) {init})
  (while (i64.lt i {n})
    (store.f64 x (i64.mul (i64.sub i {init}) 8) 1.0)
    (set i (i64.add i 1)))
  (print.i64 i)
  (sys.exit 0))"#
        );
        let ins = assert_matches_no_vec(&format!("s31_bound_{name}"), &src);
        assert_has_ymm(&ins, "vmovups");
    }
}

/// Конверсии инвариантов всех разрешённых видов внутри тела цикла.
#[test]
fn invariant_conversions() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (n i64) 3)
  (let (f f32) (f64.to_f32 0.5))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (store.f64 x (i64.mul k 8) 1.0)
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8)
      (f64.add (load.f64 x (i64.mul i 8))
        (f64.add (i64.to_f64 n) (f32.to_f64 f))))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 8)
    (print.f64 (load.f64 y (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_conv", src);
    assert_has_ymm(&ins, "vaddpd");
    let d = compile("s31_conv_out", src, &[]);
    let (_, out, _) = run(&d);
    assert_eq!(out, "4.500000000000000\n".repeat(8));
}

/// Конверсии `i64.to_f32` и `f64.to_f32` инвариантов внутри f32-цикла.
#[test]
fn invariant_conversions_f32() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (n i64) 3)
  (let (d f64) 0.25)
  (let (k i64) 0)
  (while (i64.lt k 16)
    (store.f32 x (i64.mul k 4) (i64.to_f32 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 16)
    (store.f32 y (i64.mul i 4)
      (f32.add (load.f32 x (i64.mul i 4))
        (f32.add (i64.to_f32 n) (f64.to_f32 d))))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 16)
    (print.f64 (f32.to_f64 (load.f32 y (i64.mul s 4))))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_conv32", src);
    assert_has_ymm(&ins, "vaddps");
    let d = compile("s31_conv32_out", src, &[]);
    let (_, out, _) = run(&d);
    let want: String = (1..=16)
        .map(|k| format!("{}.250000000000000\n", k + 3))
        .collect();
    assert_eq!(out, want);
}

/// Префикс `__vec_` зарезервирован для темпов векторизатора.
#[test]
fn reserved_vec_prefix_rejected() {
    let src = "(fn _start () void (let (__vec_x i64) 0) (sys.exit 0))\n";
    let dir = workdir("s31_reserved");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(BIN).arg(&file).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("зарезервировано"));
}

/// С `--bounds-check` автовекторизация отключена, проверки границ сохранены.
#[test]
fn bounds_check_disables_vectorization() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 64 64))
  (let (y ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8) (f64.add (load.f64 x (i64.mul i 8)) 1.0))
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 56))
  (sys.exit 0))
"#;
    let d = compile("s31_bc", src, &["--bounds-check"]);
    assert_no_ymm(&ins_lines(&d));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "1.000000000000000\n");
}

// ---------- Отрицательные кейсы: векторизации быть не должно ----------

#[test]
fn reject_call_in_body() {
    let src = r#"
(fn twice ((v f64)) f64 (ret (f64.mul v 2.0)))
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8) (call twice (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 56))
  (sys.exit 0))
"#;
    assert_not_vectorized("s31_neg_call", src, "0.000000000000000\n");
}

#[test]
fn reject_nested_if() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (if (i64.eq (i64.and i 1) 0)
        (store.f64 y (i64.mul i 8) (load.f64 x (i64.mul i 8)))
        (else (store.f64 y (i64.mul i 8) 1.0)))
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 56))
  (sys.exit 0))
"#;
    assert_not_vectorized("s31_neg_if", src, "1.000000000000000\n");
}

/// Алиас load/store по одной базе со сдвигом: `x[i] = x[i-1] + 1`.
/// При векторизации читались бы старые значения x[i-4..i-1], а не только что
/// записанные — результат разошёлся бы со скалярным прогоном.
#[test]
fn reject_load_store_alias_same_base() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (store.f64 x 0 1.0)
  (let (i i64) 1)
  (while (i64.lt i 9)
    (store.f64 x (i64.mul i 8)
      (f64.add (load.f64 x (i64.mul (i64.sub i 1) 8)) 1.0))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 9)
    (print.f64 (load.f64 x (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    assert_not_vectorized(
        "s31_neg_alias",
        src,
        "1.000000000000000\n2.000000000000000\n3.000000000000000\n4.000000000000000\n5.000000000000000\n6.000000000000000\n7.000000000000000\n8.000000000000000\n9.000000000000000\n",
    );
}

/// Разные имена могут содержать один адрес: `a[i+1] = b[i]` при `a = b = x`
/// обязано остаться скалярным и совпасть с `--no-vec`.
#[test]
fn reject_load_store_alias_different_names() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 20)
    (store.f64 x (i64.mul i 8) (i64.to_f64 i))
    (set i (i64.add i 1)))
  (let (a ptr) x)
  (let (b ptr) x)
  (let (j i64) 0)
  (while (i64.lt j 19)
    (store.f64 a (i64.add (i64.mul j 8) 8) (load.f64 b (i64.mul j 8)))
    (set j (i64.add j 1)))
  (let (k i64) 0)
  (while (i64.lt k 20)
    (print.f64 (load.f64 x (i64.mul k 8)))
    (set k (i64.add k 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_neg_alias_names", src);
    assert_no_ymm(&ins);
}

#[test]
fn reject_store_store_alias_different_names() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (a ptr) x)
  (let (b ptr) x)
  (let (i i64) 1)
  (while (i64.lt i 9)
    (store.f64 a (i64.mul (i64.sub i 1) 8) 1.0)
    (store.f64 b (i64.mul i 8) 2.0)
    (set i (i64.add i 1)))
  (let (k i64) 0)
  (while (i64.lt k 10)
    (print.f64 (load.f64 x (i64.mul k 8)))
    (set k (i64.add k 1)))
  (sys.exit 0))
"#;
    let ins = assert_matches_no_vec("s31_neg_store_alias_names", src);
    assert_no_ymm(&ins);
}

/// Редукция: накопление в переменную, объявленную до цикла.
#[test]
fn reject_reduction() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 8)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (print.f64 acc)
  (sys.exit 0))
"#;
    assert_not_vectorized("s31_neg_red", src, "0.000000000000000\n");
}

/// Индукционная переменная используется как значение, а не только в адресе.
#[test]
fn reject_induction_var_as_value() {
    let src = r#"
(fn _start () void
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8) (i64.to_f64 i))
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 56))
  (sys.exit 0))
"#;
    assert_not_vectorized("s31_neg_indval", src, "7.000000000000000\n");
}

/// Некратный элементу шаг обращения к памяти (`i * 16` при f64).
#[test]
fn reject_non_unit_stride() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8) (f64.add (load.f64 x (i64.mul i 16)) 1.0))
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 56))
  (sys.exit 0))
"#;
    assert_not_vectorized("s31_neg_stride", src, "1.000000000000000\n");
}

/// Два store в одну и ту же базу (попарно базы store обязаны различаться).
#[test]
fn reject_two_stores_same_base() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (store.f64 x (i64.add (i64.mul i 8) 64) 2.0)
    (set i (i64.add i 1)))
  (print.f64 (load.f64 x 64))
  (sys.exit 0))
"#;
    assert_not_vectorized("s31_neg_2store", src, "2.000000000000000\n");
}

/// Детерминизм: два прогона компилятора дают байт-в-байт одинаковый `.asm`.
#[test]
fn deterministic_asm() {
    let src = r#"
(fn kernel ((x ptr) (y ptr) (z ptr) (a f64) (n i64)) void
  (let (i i64) 0)
  (while (i64.lt i n)
    (store.f64 z (i64.mul i 8)
      (f64.add (f64.mul a (load.f64 x (i64.mul i 8))) (load.f64 y (i64.mul i 8))))
    (set i (i64.add i 1)))
  (ret))
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (z ptr) (alloc_aligned 256 64))
  (call kernel x y z 0.5 17)
  (print.f64 (load.f64 z 128))
  (sys.exit 0))
"#;
    let d1 = compile("s31_det1", src, &["-S"]);
    let d2 = compile("s31_det2", src, &["-S"]);
    assert_eq!(
        asm_text(&d1),
        asm_text(&d2),
        ".asm различается между прогонами"
    );
}
