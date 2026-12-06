//! Сквозные тесты Этапа 3: векторы, AVX 1.0, передача векторов по ABI.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandy-lang");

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

/// Есть ли в ассемблере инструкция `mnem` с операндом заданной ширины.
/// Проверяются мнемоника и ширина регистра, а не конкретные номера: их
/// выбирает регистровый аллокатор.
fn has_op(asm: &str, mnem: &str, width: &str) -> bool {
    asm.lines().any(|l| {
        let t = l.trim_start().split(';').next().unwrap_or("").trim();
        t.starts_with(mnem) && t.contains(width)
    })
}

/// Точный пример из ТЗ: функция над vec8f.
#[test]
fn spec_example_add_vecs_compiles() {
    let src = r#"
(fn add_vecs ((a vec8f) (b vec8f)) vec8f
  (let (res vec8f) (avx.add_ps a b))
  (ret res))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec8f) (avx.load_ps p 0))
  (let (w vec8f) (call add_vecs v v))
  (avx.store_ps p 0 w)
  (sys.exit 0))
"#;
    let d = compile_ok("spec_example", src);
    let asm = asm_of(&d);
    assert!(
        has_op(&asm, "vaddps", "ymm"),
        "нет vaddps ymm в ассемблере:\n{asm}"
    );
    assert_eq!(exit_code(&d), 0);
}

/// Векторы f64: load_pd -> add_pd -> store_pd, плюс скалярная f64-арифметика.
#[test]
fn vec4d_add_and_scalar_sum() {
    let src = r#"
(fn add4 ((a vec4d) (b vec4d)) vec4d
  (ret (avx.add_pd a b)))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (store.f64 p 0 (i64.to_f64 1))
  (store.f64 p 8 (i64.to_f64 2))
  (store.f64 p 16 (i64.to_f64 3))
  (store.f64 p 24 (i64.to_f64 4))
  (let (v vec4d) (avx.load_pd p 0))
  (let (w vec4d) (call add4 v v))
  (avx.store_pd q 0 w)
  (let (s1 f64) (f64.add (load.f64 q 0) (load.f64 q 8)))
  (let (s2 f64) (f64.add s1 (load.f64 q 16)))
  (let (s3 f64) (f64.add s2 (load.f64 q 24)))
  (sys.exit (f64.to_i64 s3)))
"#;
    let d = compile_ok("vec4d", src);
    // [1,2,3,4]*2 = [2,4,6,8]; сумма = 20
    assert_eq!(exit_code(&d), 20);
    let asm = asm_of(&d);
    assert!(has_op(&asm, "vaddpd", "ymm"));
}

/// 256-бит f32: умножение на broadcast-константу.
#[test]
fn vec8f_broadcast_mul() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (store.f32 p 4 (i64.to_f32 2))
  (store.f32 p 8 (i64.to_f32 3))
  (store.f32 p 12 (i64.to_f32 4))
  (store.f32 p 16 (i64.to_f32 5))
  (store.f32 p 20 (i64.to_f32 6))
  (store.f32 p 24 (i64.to_f32 7))
  (store.f32 p 28 (i64.to_f32 8))
  (let (v vec8f) (avx.load_ps p 0))
  (let (k vec8f) (avx.broadcast_ss (i64.to_f32 2)))
  (let (w vec8f) (avx.mul_ps v k))
  (avx.store_ps q 0 w)
  (let (a i64) (f32.to_i64 (load.f32 q 0)))
  (let (b i64) (f32.to_i64 (load.f32 q 28)))
  (sys.exit (i64.add a b)))
"#;
    let d = compile_ok("vec8f", src);
    // 1*2 + 8*2 = 18
    assert_eq!(exit_code(&d), 18);
    let asm = asm_of(&d);
    assert!(has_op(&asm, "vmulps", "ymm"), "нет vmulps ymm:\n{asm}");
    // Broadcast обязан использовать форму с источником в памяти:
    // регистровая форма на Sandy Bridge вызывает SIGILL. Номер регистра
    // выбирает аллокатор, поэтому проверяем форму, а не `ymm0`.
    let mem_form = asm.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("vbroadcastss ymm") && t.contains("dword [rsp]")
    });
    assert!(mem_form, "broadcast должен читать из памяти:\n{asm}");
    assert!(
        !asm.contains("vbroadcastss ymm0, xmm")
            && !asm.contains("vbroadcastss ymm1, xmm")
            && !asm.contains("vbroadcastss ymm2, xmm"),
        "регистровая форма vbroadcastss — это AVX2"
    );
}

/// 128-бит целые: vpaddd (SSE2/AVX-форма, только XMM).
#[test]
fn vec4i_add_epi32() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 1)
  (store.i64 p 8 0)
  (let (v vec4i) (sse.load_epi32 p 0))
  (let (w vec4i) (sse.add_epi32 v v))
  (sse.store_epi32 p 0 w)
  (sys.exit (load.i64 p 0)))
"#;
    let d = compile_ok("vec4i", src);
    assert_eq!(exit_code(&d), 2);
    let asm = asm_of(&d).to_lowercase();
    assert!(has_op(&asm, "vpaddd", "xmm"));
    assert!(
        !asm.contains("vpaddd ymm"),
        "256-битное целочисленное сложение запрещено на Sandy Bridge"
    );
}

/// Никаких 256-битных целочисленных операций во всём сгенерированном коде.
#[test]
fn no_256bit_integer_ops_in_any_output() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 7)
  (let (v vec4i) (sse.load_epi32 p 0))
  (let (w vec4i) (sse.mul_epi32 v v))
  (sse.store_epi32 p 0 w)
  (let (a vec4d) (avx.load_pd p 0))
  (let (b vec4d) (avx.mul_pd a a))
  (avx.store_pd p 0 b)
  (sys.exit 0))
"#;
    let d = compile_ok("isa_guard", src);
    let asm = asm_of(&d).to_lowercase();
    for bad in [
        "vpaddd ymm",
        "vpsubd ymm",
        "vpmulld ymm",
        "vpaddq ymm",
        "vpxor ymm",
        "vfmadd",
        "zmm",
        "pdep",
        "pext",
        "tzcnt",
    ] {
        assert!(
            !asm.contains(bad),
            "запрещённая конструкция `{bad}` в ассемблере"
        );
    }
}

/// Все варианты broadcast должны реально исполняться на Sandy Bridge.
#[test]
fn all_broadcast_forms_run() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (k8 vec8f) (avx.broadcast_ss (i64.to_f32 3)))
  (let (d4 vec4d) (avx.broadcast_sd (i64.to_f64 2)))
  (let (f4 vec4f) (sse.broadcast_ss (i64.to_f32 5)))
  (let (i4 vec4i) (sse.broadcast_epi32 7))
  (let (w vec4i) (sse.add_epi32 i4 i4))
  (sse.store_epi32 p 0 w)
  (sys.exit (load.i64 p 0)))
"#;
    let d = compile_ok("broadcasts", src);
    assert_eq!(exit_code(&d), 14);
}

/// Векторный тип в скалярной операции должен отвергаться.
#[test]
fn vector_type_mismatch_is_rejected() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec4d) (avx.load_pd p 0))
  (sys.exit (i64.add v 1)))
"#;
    let (_d, out) = run_compiler("vec_mismatch", src);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("vec4d"), "нет упоминания vec4d: {err}");
}

/// Передача вектора неверного типа в функцию.
#[test]
fn wrong_vector_arg_type_rejected() {
    let src = r#"
(fn takes8 ((a vec8f)) vec8f
  (ret a))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec4d) (avx.load_pd p 0))
  (let (w vec8f) (call takes8 v))
  (sys.exit 0))
"#;
    let (_d, out) = run_compiler("vec_arg_mismatch", src);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("vec8f"));
}

/// Этап 5: вложенные векторные выражения считаются в ymm-регистрах,
/// без промежуточных сохранений в стек.
#[test]
fn nested_vector_expr_stays_in_registers() {
    let src = r#"
(fn mix ((a ptr) (b ptr)) vec8f
  (let (x vec8f) (avx.mul_ps (avx.load_ps a 0) (avx.load_ps b 0)))
  (let (y vec8f) (avx.add_ps x (avx.mul_ps x x)))
  (ret y))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (q ptr) (alloc_aligned 64 64))
  (let (r vec8f) (call mix p q))
  (avx.store_ps p 0 r)
  (sys.exit 0))
"#;
    let d = compile_ok("regalloc", src);
    assert_eq!(exit_code(&d), 0);
    let asm = asm_of(&d);
    let body: String = asm
        .lines()
        .skip_while(|l| !l.starts_with("mix:"))
        .take_while(|l| !l.starts_with("_start:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        has_op(&body, "vmulps", "ymm"),
        "нет vmulps ymm в mix:\n{body}"
    );
    assert!(
        !body.contains("[rsp]"),
        "внутри mix остался стековый трафик:\n{body}"
    );
}
