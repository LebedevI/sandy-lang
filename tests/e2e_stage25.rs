//! Этап 25: векторная аккумуляция на месте — `(set acc (op ... acc ...))`
//! считается прямо в регистр `acc`, без копии через темп (`vmovaps`).

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const PROJ: &str = env!("CARGO_MANIFEST_DIR");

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
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(dir.join("prog"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// В горячем цикле с восемью аккумуляторами не должно остаться ни одного
/// `vmovaps`/`vmovapd`: аккумуляция идёт прямо в регистр переменной.
#[test]
fn accumulator_loop_has_no_vector_moves() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 256 64))
  (let (va vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (vb vec8f) (avx.broadcast_ss (f64.to_f32 0.25)))
  (let (a0 vec8f) (avx.load_ps p 0))
  (let (a1 vec8f) (avx.load_ps p 32))
  (let (a2 vec8f) (avx.load_ps p 64))
  (let (a3 vec8f) (avx.load_ps p 96))
  (let (a4 vec8f) (avx.load_ps p 128))
  (let (a5 vec8f) (avx.load_ps p 160))
  (let (a6 vec8f) (avx.load_ps p 192))
  (let (a7 vec8f) (avx.load_ps p 224))
  (let (i i64) 0)
  (while (i64.lt i 100)
    (set a0 (avx.add_ps (avx.mul_ps a0 va) vb))
    (set a1 (avx.add_ps (avx.mul_ps a1 va) vb))
    (set a2 (avx.add_ps (avx.mul_ps a2 va) vb))
    (set a3 (avx.add_ps (avx.mul_ps a3 va) vb))
    (set a4 (avx.add_ps (avx.mul_ps a4 va) vb))
    (set a5 (avx.add_ps (avx.mul_ps a5 va) vb))
    (set a6 (avx.add_ps (avx.mul_ps a6 va) vb))
    (set a7 (avx.add_ps (avx.mul_ps a7 va) vb))
    (set i (i64.add i 1)))
  (avx.store_ps p 0 a0)
  (avx.store_ps p 32 a1)
  (avx.store_ps p 64 a2)
  (avx.store_ps p 96 a3)
  (avx.store_ps p 128 a4)
  (avx.store_ps p 160 a5)
  (avx.store_ps p 192 a6)
  (avx.store_ps p 224 a7)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  (print.i64 (f32.to_i64 (load.f32 p 224)))
  (sys.exit 0))
"#;
    let d = compile("s25_inplace", src, &[]);
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(
        !asm.contains("vmovaps") && !asm.contains("vmovapd"),
        "в ассемблере остались копии векторов:\n{}",
        asm.lines()
            .filter(|l| l.contains("vmovap"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    // 100 итераций: 0 + 100*0.25 = 25
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "25\n25\n");
}

/// Коммутативная операция с переменной во ВТОРОМ операнде: результат тот же,
/// но считается без копии.
#[test]
fn commutative_second_operand() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 2))
  (let (v f32) (load.f32 p 0))
  (let (vv vec8f) (avx.broadcast_ss v))
  (let (w vec8f) (avx.broadcast_ss (i64.to_f32 3)))
  ;; (set vv (avx.add_ps w vv)) — переменная справа, сложение коммутативно
  (set vv (avx.add_ps w vv))
  (avx.store_ps p 0 vv)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  (set vv (avx.mul_ps w vv))
  (avx.store_ps p 0 vv)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  (sys.exit 0))
"#;
    let d = compile("s25_comm", src, &[]);
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(
        !asm.contains("vmovaps"),
        "коммутативный вариант всё ещё копирует вектор"
    );
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    // 3 + 2 = 5; затем 3 * 5 = 15
    assert_eq!(out, "5\n15\n");
}

/// НЕкоммутативная операция с переменной справа: `(set v (sub w v))` обязан
/// считать `w - v_old`, поэтому здесь копия через темп остаётся (регрессия
/// Этапа 15: нельзя затирать v раньше времени).
#[test]
fn non_commutative_keeps_order() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 256 64))
  (store.f32 p 0 (i64.to_f32 2))
  (store.f32 p 32 (i64.to_f32 10))
  (let (v vec8f) (avx.load_ps p 0))
  (let (w vec8f) (avx.load_ps p 32))
  (set v (avx.sub_ps w v))
  (avx.store_ps p 0 v)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  ;; деление тоже некоммутативно: 10 / 8 = 1
  (store.f32 p 0 (i64.to_f32 8))
  (let (v2 vec8f) (avx.load_ps p 0))
  (set v2 (avx.div_ps w v2))
  (avx.store_ps p 0 v2)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  (sys.exit 0))
"#;
    let d = compile("s25_noncomm", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    // 10 - 2 = 8; 10 / 8 = 1.25 -> 1
    assert_eq!(out, "8\n1\n");
}

/// Цепочка `(set acc (add acc (mul a b)))` и правый операнд прямо из памяти:
/// `vaddps acc, acc, [rax]` без промежуточных копий.
#[test]
fn chain_and_memory_operand() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 256 64))
  (store.f32 p 0 (i64.to_f32 2))
  (store.f32 p 32 (i64.to_f32 3))
  (store.f32 p 64 (i64.to_f32 4))
  (let (a vec8f) (avx.load_ps p 0))
  (let (b vec8f) (avx.load_ps p 32))
  (let (acc vec8f) (avx.load_ps p 64))
  ;; acc = acc + a*b = 4 + 6 = 10
  (set acc (avx.add_ps acc (avx.mul_ps a b)))
  (avx.store_ps p 0 acc)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  ;; acc = acc + [p+64] = 10 + 4 = 14 (правый операнд — память)
  (set acc (avx.add_ps acc (avx.load_ps p 64)))
  (avx.store_ps p 0 acc)
  (print.i64 (f32.to_i64 (load.f32 p 0)))
  (sys.exit 0))
"#;
    let d = compile("s25_chain", src, &[]);
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("vaddps"), "нет векторного сложения");
    assert!(
        !asm.contains("vmovaps"),
        "цепочка всё ещё копирует вектор через темп"
    );
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "10\n14\n");
}

/// self_bench без изменений исходника: было 26.5 GFLOPS / 96 мс, после
/// in-place аккумуляции должно быть заметно быстрее.
#[test]
fn self_bench_speeds_up() {
    let dir = workdir("s25_selfbench");
    let src = Path::new(PROJ).join("projects/self_bench/self_bench.sl");
    let local = dir.join("self_bench.sl");
    std::fs::copy(&src, &local).expect("нет projects/self_bench/self_bench.sl");
    let exe = dir.join("self_bench");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&local)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "сборка self_bench не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let asm = std::fs::read_to_string(dir.join("self_bench.asm")).unwrap();
    // тело горячего цикла — блок IR, содержащий векторные умножения
    let lines: Vec<&str> = asm.lines().collect();
    let mul = lines
        .iter()
        .position(|l| l.contains("vmulps"))
        .expect("нет векторного умножения");
    let start = (0..=mul)
        .rev()
        .find(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .expect("нет метки блока");
    let end = (start + 1..lines.len())
        .find(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .unwrap_or(lines.len());
    let body = lines[start..end].join("\n");
    assert!(
        !body.contains("vmovap"),
        "в теле горячего цикла остались копии:\n{body}"
    );

    let run_out = Command::new(&exe).current_dir(&dir).output().unwrap();
    assert_eq!(run_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&run_out.stdout).to_string();
    let gflops: f64 = stdout
        .lines()
        .find(|l| l.starts_with("GFLOPS:"))
        .expect("нет строки GFLOPS")
        .trim_start_matches("GFLOPS:")
        .trim()
        .parse()
        .expect("GFLOPS не число");
    // Скоростной порог зависит от CPU и загрузки машины, поэтому в штатном
    // `cargo test` проверяется только структура и корректность бенча; порог
    // запускается локально `scripts/check-perf-local.sh` (SANDYC_PERF_ASSERT=1).
    if std::env::var("SANDYC_PERF_ASSERT").ok().as_deref() == Some("1") {
        assert!(
            gflops > 35.0,
            "in-place аккумуляция не дала ускорения: {gflops} GFLOPS (было 26.5)"
        );
    }
}
