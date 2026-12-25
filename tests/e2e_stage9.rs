//! Этап 9: AES-NI (AES-128 по FIPS 197) и SSE4.2 CRC32C.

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

/// NIST FIPS 197 Appendix B: AES-128, ключ 2b7e15..., блок 3243f6...
/// Шифруем (xor + 9 × aes.enc + aesenclast), сверяем с 3925841d...,
/// затем расшифровываем (aesimc + aes.dec/aesdeclast) обратно до бита.
#[test]
fn aes128_nist_vector_encrypt_decrypt() {
    let src = r#"
(fn _start () void
  (let (pt ptr) (alloc_aligned 64 64))
  (let (ct ptr) (alloc_aligned 64 64))
  (let (out ptr) (alloc_aligned 64 64))
  (let (keys ptr) (alloc_aligned 192 64))
  (store.i64 pt 0 -8273012972482837710)
  (store.i64 pt 8 3749026652749312305)
  (store.i64 keys 0 -6425882231111844309)
  (store.i64 keys 8 4345919805280614315)
  (store.i64 keys 16 -5680072086526166368)
  (store.i64 keys 24 393620946046001955)
  (store.i64 keys 32 4880097126032720626)
  (store.i64 keys 40 9220655639599002969)
  (store.i64 keys 48 4539089970736365629)
  (store.i64 keys 56 4289813254789538590)
  (store.i64 keys 64 9177019548306851055)
  (store.i64 keys 72 48708207188996534)
  (store.i64 keys 80 -8674632734472744492)
  (store.i64 keys 88 -4893731565492178230)
  (store.i64 keys 96 -198709163857835923)
  (store.i64 keys 104 -174795091854558757)
  (store.i64 keys 112 -880067390296599474)
  (store.i64 keys 120 5754657280801875588)
  (store.i64 keys 128 -3262139170986667286)
  (store.i64 keys 136 3398402972054793009)
  (store.i64 keys 144 2440100087492671404)
  (store.i64 keys 152 7926436873997242664)
  (store.i64 keys 160 -8564176566484396848)
  (store.i64 keys 168 -6481696127001542687)

  ;; шифрование: AddRoundKey + 9 раундов aes.enc + aesenclast
  (let (s vec4i) (sse.xor_si128 (sse.load_epi32 pt 0) (sse.load_epi32 keys 0)))
  (set s (aes.enc s (sse.load_epi32 keys 16)))
  (set s (aes.enc s (sse.load_epi32 keys 32)))
  (set s (aes.enc s (sse.load_epi32 keys 48)))
  (set s (aes.enc s (sse.load_epi32 keys 64)))
  (set s (aes.enc s (sse.load_epi32 keys 80)))
  (set s (aes.enc s (sse.load_epi32 keys 96)))
  (set s (aes.enc s (sse.load_epi32 keys 112)))
  (set s (aes.enc s (sse.load_epi32 keys 128)))
  (set s (aes.enc s (sse.load_epi32 keys 144)))
  (set s (aes.enc_last s (sse.load_epi32 keys 160)))
  (sse.store_epi32 ct 0 s)

  ;; расшифровка: эквивалентный обратный шифр с aesimc
  (let (d vec4i) (sse.xor_si128 (sse.load_epi32 ct 0) (sse.load_epi32 keys 160)))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 144))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 128))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 112))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 96))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 80))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 64))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 48))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 32))))
  (set d (aes.dec d (aes.imc (sse.load_epi32 keys 16))))
  (set d (aes.dec_last d (sse.load_epi32 keys 0)))
  (sse.store_epi32 out 0 d)

  (let (ok i64) (i64.add (i64.eq (load.i64 ct 0) -357512793755998919)
                        (i64.eq (load.i64 ct 8) 3606092584789021148)))
  (set ok (i64.add ok (i64.eq (load.i64 out 0) -8273012972482837710)))
  (set ok (i64.add ok (i64.eq (load.i64 out 8) 3749026652749312305)))
  (sys.exit ok))
"#;
    let d = compile_ok("aes_nist", src);
    assert_eq!(exit_code(&d), 4, "шифр и расшифровка должны сойтись с NIST");

    let asm = asm_of(&d);
    for m in [
        "aesenc",
        "aesenclast",
        "aesdec",
        "aesdeclast",
        "aesimc",
        "vpxor",
    ] {
        assert!(asm.contains(m), "нет инструкции {m}:\n{asm}");
    }
    // На Sandy Bridge нет VAES (AVX-512): VEX-формы дали бы SIGILL.
    assert!(!asm.contains("vaes"), "VAES на Sandy Bridge недопустим");
}

/// CRC32C (Castagnoli) по цепочке 64-битных слов, данные берутся из памяти.
/// raw-значения посчитаны независимой реализацией (полином 0x82F63B78).
#[test]
fn crc32c_u64_chain_matches_reference() {
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 72623859790382856)
  (store.i64 buf 8 1230066625199609624)
  (let (acc i64) 0)
  (set acc (sse4.crc32_u64 acc (load.i64 buf 0)))
  (let (ok1 i64) (i64.eq acc 2865868950))
  (set acc (sse4.crc32_u64 acc (load.i64 buf 8)))
  (sys.exit (i64.add ok1 (i64.eq acc 3784080372))))
"#;
    let d = compile_ok("crc32c", src);
    assert_eq!(exit_code(&d), 2);
    assert!(asm_of(&d).contains("crc32 "));
}

/// 64-битные константы в сравнениях: `cmp r64, imm64` не кодируется,
/// большие литералы обязаны материализоваться в регистр.
#[test]
fn large_immediates_are_compared_correctly() {
    let src = r#"
(fn _start () void
  (let (x i64) 5000000000)
  (let (ok i64) (i64.eq x 5000000000))
  (set ok (i64.add ok (i64.eq x 4000000000)))
  (sys.exit ok))
"#;
    let d = compile_ok("imm64", src);
    assert_eq!(exit_code(&d), 1, "5000000000 != 4000000000");
}

/// bench_crypto: полный 10-раундовый AES по 8 независимым блокам,
/// без обращений к кадру в горячем цикле.
#[test]
fn bench_crypto_compiles_and_runs() {
    let src = include_str!("../bench/micro/bench_crypto.sl");
    let d = compile_ok("bench_crypto", src);
    assert_eq!(exit_code(&d), 0);

    let asm = asm_of(&d);
    assert_eq!(
        asm.matches("aesenc ").count(),
        72,
        "8 блоков × 9 раундов aes.enc"
    );
    assert_eq!(asm.matches("aesenclast ").count(), 8);
    let start = asm.find("\n_start:\n").expect("нет _start");
    let body = &asm[start..];
    let lines: Vec<&str> = body.lines().collect();
    let cond = lines
        .iter()
        .position(|l| l.contains("; (условие)"))
        .expect("нет внутреннего цикла");
    let labels: Vec<usize> = (0..=cond)
        .filter(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .collect();
    let begin = labels[labels.len().saturating_sub(3)];
    let mut end = cond;
    while end < lines.len() {
        let t = lines[end].trim();
        if t.starts_with('j') && !t.starts_with("jmp") {
            break;
        }
        end += 1;
    }
    let hot = lines[begin..=end].join("\n");
    assert!(
        !hot.contains("[rbp") && !hot.contains("[rsp"),
        "AES-цикл обращается к кадру:\n{hot}"
    );
}
