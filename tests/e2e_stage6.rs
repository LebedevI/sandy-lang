//! Этап 6: горизонтальные операции AVX/SSE 1.0 и чисто регистровая редукция.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn run_compiler(name: &str, src: &str) -> (PathBuf, Output) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .output()
        .expect("компилятор не запустился");
    (dir, out)
}

fn compile_ok(name: &str, src: &str) -> PathBuf {
    let (dir, out) = run_compiler(name, src);
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn exit_code(dir: &Path) -> i32 {
    let exe = dir.join("prog");
    assert!(exe.is_file(), "нет исполняемого файла {}", exe.display());
    let run = Command::new(&exe).output().expect("ELF не запустился");
    run.status.code().expect("процесс убит сигналом")
}

fn asm_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm")
}

/// Редукция vec8f -> f32 на НЕравномерных данных: 1+2+...+8 = 36.
/// sum4 = [1+5, 2+6, 3+7, 4+8] = [6,8,10,12]; два vhaddps дают 36.
#[test]
fn horizontal_reduction_of_vec8f() {
    let src = r#"
(fn reduce ((p ptr)) f32
  (let (v vec8f) (avx.load_ps p 0))
  (let (sum4 vec4f) (sse.add_ps (avx.cast_f128_lo v) (avx.extract_f128_hi v)))
  (let (h1 vec4f) (sse.hadd_ps sum4 sum4))
  (let (h2 vec4f) (sse.hadd_ps h1 h1))
  (ret (sse.extract_f32_0 h2)))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (store.f32 p 4 (i64.to_f32 2))
  (store.f32 p 8 (i64.to_f32 3))
  (store.f32 p 12 (i64.to_f32 4))
  (store.f32 p 16 (i64.to_f32 5))
  (store.f32 p 20 (i64.to_f32 6))
  (store.f32 p 24 (i64.to_f32 7))
  (store.f32 p 28 (i64.to_f32 8))
  (sys.exit (f32.to_i64 (call reduce p))))
"#;
    let d = compile_ok("hreduce", src);
    assert_eq!(exit_code(&d), 36);
    let asm = asm_of(&d);
    assert!(asm.contains("vhaddps"), "нет vhaddps:\n{asm}");
    assert!(asm.contains("vextractf128"), "нет vextractf128:\n{asm}");
}

/// vhaddps на vec8f складывает пары внутри каждой 128-битной половины.
#[test]
fn avx_hadd_ps_works_on_both_lanes() {
    let src = r#"
(fn reduce ((p ptr)) f32
  (let (v vec8f) (avx.load_ps p 0))
  (let (h vec8f) (avx.hadd_ps v v))
  (let (sum4 vec4f) (sse.add_ps (avx.cast_f128_lo h) (avx.extract_f128_hi h)))
  ;; hadd(v, v) уже сложил пары, поэтому достаточно одного vhaddps.
  (let (h1 vec4f) (sse.hadd_ps sum4 sum4))
  (ret (sse.extract_f32_0 h1)))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (store.f32 p 4 (i64.to_f32 2))
  (store.f32 p 8 (i64.to_f32 3))
  (store.f32 p 12 (i64.to_f32 4))
  (store.f32 p 16 (i64.to_f32 5))
  (store.f32 p 20 (i64.to_f32 6))
  (store.f32 p 24 (i64.to_f32 7))
  (store.f32 p 28 (i64.to_f32 8))
  (sys.exit (f32.to_i64 (call reduce p))))
"#;
    let d = compile_ok("avxhadd", src);
    assert_eq!(exit_code(&d), 36);
}

/// dot64_fast из bench_dot_v2: в цикле и в редукции нет обращений к стеку.
#[test]
fn dot64_fast_has_no_stack_traffic() {
    let src = include_str!("../bench/micro/bench_dot_v2.sl");
    let d = compile_ok("stackless", src);
    assert_eq!(exit_code(&d), 192);

    let asm = asm_of(&d);
    let lines: Vec<&str> = asm.lines().collect();
    let fi = lines
        .iter()
        .position(|l| l.starts_with("dot64_fast:"))
        .expect("нет dot64_fast");
    let leave = (fi..lines.len())
        .find(|&i| lines[i].trim() == "leave")
        .expect("нет leave в dot64_fast");
    let cond = (fi..leave)
        .find(|&i| lines[i].contains("; (условие)"))
        .expect("в dot64_fast нет цикла");
    let labels: Vec<usize> = (fi..=cond)
        .filter(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .collect();
    let start = labels[labels.len().saturating_sub(3)];
    let hot = lines[start..=leave].join("\n");

    assert!(
        !hot.contains("[rsp]") && !hot.contains("[rbp]"),
        "в цикле/редукции остались обращения к стеку:\n{hot}"
    );
    assert!(
        hot.matches("vaddps").count() >= 3,
        "редукция должна быть векторной:\n{hot}"
    );
}

/// Извлечение половин типизировано: vec8f нельзя отдать туда, где ждут vec4f.
#[test]
fn extract_rejects_wrong_vector_width() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec8f) (avx.load_ps p 0))
  (sys.exit (f32.to_i64 (sse.extract_f32_0 v))))
"#;
    let (_d, out) = run_compiler("bad_extract", src);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("vec4f"));
}
