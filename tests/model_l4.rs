//! Этап 39, уровень L4: SIMD-модель (`sandyc::simd` + `interp`) сверяется с
//! нативным исполнением на Sandy Bridge: vec8f/vec4f/vec4d/vec4i, сравнения
//! и маски, blendv, hadd/reduce, полу-извлечения, AES-раунды, CRC32C.
//! `avx.rsqrt_ps` в модели — `Unsupported` (приближённая инструкция).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sandyc::interp::{Options as ModelOptions, Outcome, run_program};
use sandyc::{lexer, parser, sema};

const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("model_l4_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn native(name: &str, src: &str) -> Output {
    let dir = workdir(&format!("{name}_nat"));
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).unwrap();
    let exe = dir.join("prog");
    let out = Command::new(SANDYC)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}\n---\n{src}",
        String::from_utf8_lossy(&out.stderr)
    );
    Command::new(&exe).output().unwrap()
}

fn model(src: &str) -> sandyc::interp::RunResult {
    let tokens = lexer::tokenize(src).unwrap_or_else(|e| panic!("лексер: {e:?}"));
    let prog = parser::parse(&tokens).unwrap_or_else(|e| panic!("парсер: {e:?}"));
    assert!(
        sema::check(&prog).is_ok(),
        "sema отвергла программу:\n{src}"
    );
    run_program(&prog, ModelOptions::new(1_000_000))
}

fn compare(name: &str, src: &str) {
    let nat = native(name, src);
    let ref_res = model(src);
    assert!(
        matches!(ref_res.outcome, Outcome::Exit(0)),
        "{name}: исход модели {:?}",
        ref_res.outcome
    );
    assert_eq!(
        nat.status.code(),
        Some(0),
        "{name}: натив упал: {}",
        String::from_utf8_lossy(&nat.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&nat.stdout),
        String::from_utf8_lossy(&ref_res.stdout),
        "{name}: вывод натива и модели L4 отличается"
    );
}

/// Печатает 32-байтный вектор из p по частям (hex-биты).
fn dump32(p: &str) -> String {
    format!(
        "  (print.hex64 (load.i64 {p} 0))\n  (print.hex64 (load.i64 {p} 8))\n  (print.hex64 (load.i64 {p} 16))\n  (print.hex64 (load.i64 {p} 24))\n"
    )
}

fn dump16(p: &str) -> String {
    format!("  (print.hex64 (load.i64 {p} 0))\n  (print.hex64 (load.i64 {p} 8))\n")
}

fn build_program() -> String {
    let mut src = String::new();
    src.push_str(
        r#"
(fn vec8 ((p ptr)) void
  (let (a vec8f) (avx.broadcast_ss (f64.to_f32 1.5)))
  (let (b vec8f) (avx.broadcast_ss (f64.to_f32 2.5)))
"#,
    );
    for (label, expr) in [
        ("add", "(avx.add_ps a b)"),
        ("sub", "(avx.sub_ps a b)"),
        ("mul", "(avx.mul_ps a b)"),
        ("div", "(avx.div_ps b a)"),
        ("sqrt", "(avx.sqrt_ps (avx.add_ps a b))"),
        ("min", "(avx.min_ps a b)"),
        ("max", "(avx.max_ps a b)"),
        ("and", "(avx.and_ps a b)"),
        ("or", "(avx.or_ps a b)"),
        ("xor", "(avx.xor_ps a b)"),
        ("hadd", "(avx.hadd_ps a b)"),
        ("blendv_t", "(avx.blendv_ps a b (avx.all_ones_ps))"),
        ("blendv_f", "(avx.blendv_ps a b (avx.cmp_lt_ps b a))"),
    ] {
        src.push_str(&format!("  ; {label}\n"));
        src.push_str(&format!("  (avx.store_ps p 0 {expr})\n"));
        src.push_str(&dump32("p"));
    }
    // Сравнения → маски → movemask и blendv по маске сравнения.
    for op in [
        "avx.cmp_eq_ps",
        "avx.cmp_ne_ps",
        "avx.cmp_lt_ps",
        "avx.cmp_le_ps",
        "avx.cmp_gt_ps",
        "avx.cmp_ge_ps",
    ] {
        src.push_str(&format!(
            "  (print.hex64 (avx.movemask_ps (avx.cmp_lt_ps a b)))\n  (print.hex64 (avx.movemask_ps ({op} a b)))\n"
        ));
    }
    // Полу-извлечения и редукции.
    src.push_str(
        r#"  (sse.store_ps p 0 (avx.cast_f128_lo (avx.add_ps a b)))
"#,
    );
    src.push_str(&dump16("p"));
    src.push_str(
        r#"  (sse.store_ps p 0 (avx.extract_f128_hi (avx.add_ps a b)))
"#,
    );
    src.push_str(&dump16("p"));
    src.push_str(
        r#"  (store.f32 p 0 (avx.reduce_add_ps (avx.add_ps a b)))
  (print.hex64 (load.u32 p 0))
)
"#,
    );

    // vec4f / sse
    src.push_str(
        r#"
(fn vec4 ((p ptr)) void
  (let (a vec4f) (sse.broadcast_ss (f64.to_f32 -1.25)))
  (let (b vec4f) (sse.broadcast_ss (f64.to_f32 3.5)))
"#,
    );
    for expr in [
        "(sse.add_ps a b)",
        "(sse.sub_ps a b)",
        "(sse.mul_ps a b)",
        "(sse.div_ps b a)",
        "(sse.hadd_ps a b)",
    ] {
        src.push_str(&format!("  (sse.store_ps p 0 {expr})\n"));
        src.push_str(&dump16("p"));
    }
    src.push_str(
        r#"  (store.f32 p 0 (sse.extract_f32_0 (sse.add_ps a b)))
  (print.hex64 (load.u32 p 0))
)
"#,
    );

    // vec4d
    src.push_str(
        r#"
(fn vecd ((p ptr)) void
  (let (a vec4d) (avx.broadcast_sd 1.25))
  (let (b vec4d) (avx.broadcast_sd -2.5))
"#,
    );
    for expr in [
        "(avx.add_pd a b)",
        "(avx.sub_pd a b)",
        "(avx.mul_pd a b)",
        "(avx.div_pd b a)",
        "(avx.sqrt_pd (avx.mul_pd (avx.mul_pd a a) (avx.mul_pd a a)))",
        "(avx.min_pd a b)",
        "(avx.max_pd a b)",
        "(avx.and_pd a b)",
        "(avx.or_pd a b)",
        "(avx.xor_pd a b)",
        "(avx.hadd_pd a b)",
        "(avx.blendv_pd a b (avx.cmp_lt_pd a b))",
        "(avx.blendv_pd a b (avx.all_ones_pd))",
    ] {
        src.push_str(&format!("  (avx.store_pd p 0 {expr})\n"));
        src.push_str(&dump32("p"));
    }
    for op in [
        "avx.cmp_eq_pd",
        "avx.cmp_ne_pd",
        "avx.cmp_lt_pd",
        "avx.cmp_le_pd",
        "avx.cmp_gt_pd",
        "avx.cmp_ge_pd",
    ] {
        src.push_str(&format!("  (print.hex64 (avx.movemask_pd ({op} a b)))\n"));
    }
    src.push_str(
        r#"  (print.f64 (avx.reduce_add_pd (avx.mul_pd a b)))
)
"#,
    );

    // vec4i / sse integer
    src.push_str(
        r#"
(fn epi ((p ptr)) void
  (let (x vec4i) (sse.broadcast_epi32 7))
  (let (y vec4i) (sse.broadcast_epi32 -3))
"#,
    );
    for expr in [
        "(sse.add_epi32 x y)",
        "(sse.sub_epi32 x y)",
        "(sse.mul_epi32 x y)",
        "(sse.and_epi32 x y)",
        "(sse.xor_si128 x y)",
        "(sse.cmpeq_epi8 (sse.broadcast_u8 65) (sse.broadcast_u8 65))",
        "(sse.cmpeq_epi8 (sse.broadcast_u8 65) (sse.broadcast_u8 66))",
    ] {
        src.push_str(&format!("  (sse.store_epi32 p 0 {expr})\n"));
        src.push_str(&dump16("p"));
    }
    src.push_str(
        r#"  (print.hex64 (sse.movemask_epi8 (sse.broadcast_u8 128)))
  (print.hex64 (sse.movemask_epi8 (sse.cmpeq_epi8 (sse.broadcast_u8 65) (sse.broadcast_u8 65))))
  (print.hex64 (sse.movemask_epi8 (sse.cmpeq_epi8 (sse.broadcast_u8 65) (sse.broadcast_u8 66))))
  (sse.store_epi32 p 0 (sse.load_epi32 p 0))
  (print.hex64 (load.i64 p 0))
  (print.hex64 (load.i64 p 8))
)
"#,
    );

    // AES + CRC32C
    src.push_str(
        r#"
(fn crypto ((p ptr)) void
  (store.i64 p 0 72623859790382856)
  (store.i64 p 8 1234605616436508552)
  (let (v vec4i) (sse.load_epi32 p 0))
  (store.i64 p 16 1084713210929793400)
  (store.i64 p 24 707432279107116721)
  (let (k vec4i) (sse.load_epi32 p 16))
"#,
    );
    for expr in [
        "(aes.enc v k)",
        "(aes.enc_last v k)",
        "(aes.dec v k)",
        "(aes.dec_last v k)",
        "(aes.imc v)",
    ] {
        src.push_str(&format!("  (sse.store_epi32 p 32 {expr})\n"));
        src.push_str("  (print.hex64 (load.i64 p 32))\n  (print.hex64 (load.i64 p 40))\n");
    }
    src.push_str(
        r#"  (print.hex64 (sse4.crc32_u64 4294967295 1234567890123456))
  (print.hex64 (sse4.crc32_u64 (sse4.crc32_u64 0 72623859790382856) -1))
)
"#,
    );

    src.push_str(
        r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (call vec8 p)
  (call vec4 p)
  (call vecd p)
  (call epi p)
  (call crypto p)
  (sys.exit 0))
"#,
    );
    src
}

#[test]
fn l4_simd_ops_match_native() {
    let src = build_program();
    compare("simd", &src);
}

#[test]
fn l4_rsqrt_is_unsupported() {
    let src = "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (avx.store_ps p 0 (avx.rsqrt_ps (avx.broadcast_ss (i64.to_f32 4))))\n  (print.hex64 (load.i64 p 0))\n  (sys.exit 0))\n";
    let res = model(src);
    match res.outcome {
        Outcome::Unsupported(m) => assert!(
            m.contains("rsqrt_ps"),
            "сообщение должно упоминать rsqrt_ps: {m}"
        ),
        other => panic!("ожидался Unsupported для rsqrt_ps, получено {other:?}"),
    }
}
