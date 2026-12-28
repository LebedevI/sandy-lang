//! Этап 64 (E64-01): расширенный набор бенчмарков `bench/vs_c --suite extended`.
//!
//! Проверяется:
//! * контракт `spec.py`: `BENCHES` — ровно b1–b7, `EXTENDED_BENCHES` — x1–x9,
//!   `EXTENDED_VARIANTS` — 5 вариантов; baseline.json не расширен;
//! * отсутствие абсолютных путей в скриптах и исходниках, `--help` всех
//!   скриптов показывает `--suite`; AES/CRC используют настоящие AES-NI и
//!   CRC32C-операции, ABI-функция объявляет 6 целых и 8 векторных аргументов;
//! * сквозной прогон на копии стенда: генерация обоих наборов входов
//!   (extended не меняет байты b*), ядро по умолчанию пишет results.json /
//!   REPORT.md, extended собирает все 9 × 5 вариантов, пишет отдельные
//!   extended_results.json / extended_REPORT.md, вывод всех вариантов точно
//!   совпадает с c_O2, baseline.json и core-артефакты не тронуты; все
//!   собранные sandy ELF проходят `scripts/check-elf.py`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

const X_BENCHES: &[&str] = &[
    "x1_branch",
    "x2_mem_stream",
    "x3_ptr_chase",
    "x4_sort",
    "x5_fnv1a",
    "x6_aes",
    "x7_crc32",
    "x8_abi",
    "x9_syscall",
];

const X_VARIANTS: &[&str] = &["sandy", "sandy_novec", "c_O2", "c_O2_sb", "c_O3"];

const BENCH_FILES: &[&str] = &[
    "spec.py",
    "build.py",
    "build.sh",
    "gen_inputs.py",
    "run_bench.py",
    "check.py",
    "run_all.py",
    "baseline.json",
    "b1_int.sl",
    "b1_int.c",
    "x1_branch.sl",
    "x1_branch.c",
    "x2_mem_stream.sl",
    "x2_mem_stream.c",
    "x3_ptr_chase.sl",
    "x3_ptr_chase.c",
    "x4_sort.sl",
    "x4_sort.c",
    "x5_fnv1a.sl",
    "x5_fnv1a.c",
    "x6_aes.sl",
    "x6_aes.c",
    "x7_crc32.sl",
    "x7_crc32.c",
    "x8_abi.sl",
    "x8_abi.c",
    "x9_syscall.sl",
    "x9_syscall.c",
];

fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_stage64_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn copy_bench(work: &Path) -> PathBuf {
    let dst = work.join("bench/vs_c");
    std::fs::create_dir_all(&dst).unwrap();
    for name in BENCH_FILES {
        let src = root().join("bench/vs_c").join(name);
        std::fs::copy(&src, dst.join(name))
            .unwrap_or_else(|e| panic!("не скопирован {}: {e}", src.display()));
    }
    dst
}

fn run_py(dir: &Path, args: &[&str]) -> Output {
    Command::new("python3")
        .args(args)
        .current_dir(dir)
        .env("SANDYC", SANDYC)
        .output()
        .expect("python3 не запустился")
}

fn out_text(out: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn suite_contracts_and_sources() {
    let bench = root().join("bench/vs_c");
    let out = run_py(
        &bench,
        &[
            "-c",
            "import spec, json; \
             print('CORE', len(spec.BENCHES), ','.join(spec.BENCHES)); \
             print('EXT', len(spec.EXTENDED_BENCHES), ','.join(spec.EXTENDED_BENCHES)); \
             print('VAR', ','.join(spec.VARIANTS)); \
             print('XVAR', ','.join(spec.EXTENDED_VARIANTS)); \
             print('X6', ' '.join(spec.compile_cmd('x6_aes', 'c_O2'))); \
             print('X7', ' '.join(spec.compile_cmd('x7_crc32', 'c_O2_sb'))); \
             print('B1', ' '.join(spec.compile_cmd('b1_int', 'c_O2_sb'))); \
             b = json.load(open('baseline.json')); \
             print('BASE', len(b), ','.join(sorted(b)))",
        ],
    );
    assert!(out.status.success(), "{}", out_text(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8, "{text}");
    assert_eq!(
        lines[0],
        "CORE 7 b1_int,b2_dot,b3_collatz,b4_axpy_f64,b5_scale_f32,b6_dot_f64,b7_mask_f32"
    );
    assert_eq!(
        lines[1],
        "EXT 9 x1_branch,x2_mem_stream,x3_ptr_chase,x4_sort,x5_fnv1a,x6_aes,x7_crc32,x8_abi,x9_syscall"
    );
    assert_eq!(lines[2], "VAR sandy,sandy_novec,c_O2,c_O2_sb,c_O3,c_novec");
    assert_eq!(lines[3], "XVAR sandy,sandy_novec,c_O2,c_O2_sb,c_O3");
    assert!(
        lines[4].contains("gcc -O2 -maes") && lines[4].contains("x6_aes.c"),
        "x6 c_O2: {}",
        lines[4]
    );
    assert!(
        lines[5].contains("gcc -O2 -march=sandybridge")
            && lines[5].contains("-msse4.2")
            && lines[5].contains("x7_crc32.c"),
        "x7 c_O2_sb: {}",
        lines[5]
    );
    assert_eq!(
        lines[6], "B1 gcc -O2 -march=sandybridge -o b1_int_c_O2_sb b1_int.c",
        "ядро c_O2_sb не изменилось"
    );
    assert_eq!(
        lines[7],
        "BASE 7 b1_int,b2_dot,b3_collatz,b4_axpy_f64,b5_scale_f32,b6_dot_f64,b7_mask_f32"
    );

    for (script, needle) in [
        ("build.py", "{core,extended}"),
        ("run_bench.py", "{core,extended}"),
        ("run_all.py", "{core,extended}"),
        ("check.py", "{core,extended}"),
    ] {
        let help = run_py(&bench, &[script, "--help"]);
        assert!(
            help.status.success(),
            "{script} --help: {}",
            out_text(&help)
        );
        let help_text = String::from_utf8_lossy(&help.stdout);
        assert!(
            help_text.contains("--suite") && help_text.contains(needle),
            "{script} --help без --suite {needle}: {help_text}"
        );
    }

    for name in [
        "spec.py",
        "build.py",
        "build.sh",
        "gen_inputs.py",
        "run_bench.py",
        "check.py",
        "run_all.py",
        "x1_branch.sl",
        "x1_branch.c",
        "x2_mem_stream.sl",
        "x2_mem_stream.c",
        "x3_ptr_chase.sl",
        "x3_ptr_chase.c",
        "x4_sort.sl",
        "x4_sort.c",
        "x5_fnv1a.sl",
        "x5_fnv1a.c",
        "x6_aes.sl",
        "x6_aes.c",
        "x7_crc32.sl",
        "x7_crc32.c",
        "x8_abi.sl",
        "x8_abi.c",
        "x9_syscall.sl",
        "x9_syscall.c",
    ] {
        let text = std::fs::read_to_string(bench.join(name)).unwrap();
        assert!(
            !text.contains("/home/") && !text.contains("/Users/"),
            "{name} содержит абсолютный путь"
        );
    }

    let x6_sl = std::fs::read_to_string(bench.join("x6_aes.sl")).unwrap();
    let x6_c = std::fs::read_to_string(bench.join("x6_aes.c")).unwrap();
    assert!(x6_sl.contains("aes.enc ") && x6_sl.contains("aes.enc_last "));
    assert!(x6_c.contains("_mm_aesenc_si128") && x6_c.contains("_mm_aesenclast_si128"));
    assert!(x6_sl.contains("aes_kat=ok") && x6_c.contains("aes_kat=ok"));
    let x7_sl = std::fs::read_to_string(bench.join("x7_crc32.sl")).unwrap();
    let x7_c = std::fs::read_to_string(bench.join("x7_crc32.c")).unwrap();
    assert!(x7_sl.contains("sse4.crc32_u64") && x7_c.contains("_mm_crc32_u64"));
    assert!(x7_sl.contains("crc_kat=ok") && x7_c.contains("crc_kat=ok"));
    let x8_sl = std::fs::read_to_string(bench.join("x8_abi.sl")).unwrap();
    for sig in [
        "(a i64)",
        "(b i64)",
        "(c i64)",
        "(d i64)",
        "(e i64)",
        "(f i64)",
        "(v0 vec4i)",
        "(v1 vec4i)",
        "(v2 vec4i)",
        "(v3 vec4i)",
        "(v4 vec4i)",
        "(v5 vec4i)",
        "(v6 vec4i)",
        "(v7 vec4i)",
    ] {
        assert!(x8_sl.contains(sig), "x8_abi.sl без параметра {sig}");
    }
}

#[test]
fn extended_suite_builds_and_matches_exactly() {
    let work = workdir("extended");
    let bench = copy_bench(&work);

    // Генератор по умолчанию создаёт оба набора входов.
    let gen_all = run_py(&bench, &["gen_inputs.py"]);
    assert!(
        gen_all.status.success(),
        "gen_inputs: {}",
        out_text(&gen_all)
    );
    let mut core_inputs = Vec::new();
    for name in [
        "b1_in.bin",
        "b2_in.bin",
        "b4_in.bin",
        "b5_in.bin",
        "b6_in.bin",
        "b7_in.bin",
    ] {
        let p = bench.join(name);
        assert!(p.exists(), "нет {name}");
        core_inputs.push((name.to_string(), std::fs::read(&p).unwrap()));
    }
    let mut x_inputs = Vec::new();
    for idx in 1..=9 {
        let name = format!("x{idx}_in.bin");
        let p = bench.join(&name);
        assert!(p.exists(), "нет {name}");
        x_inputs.push((name, std::fs::read(&p).unwrap()));
    }

    // Повторная генерация extended не меняет байты b* и детерминирована для x*.
    let gen_ext = run_py(&bench, &["gen_inputs.py", "--suite", "extended"]);
    assert!(
        gen_ext.status.success(),
        "gen_inputs extended: {}",
        out_text(&gen_ext)
    );
    for (name, old) in &core_inputs {
        assert_eq!(
            &std::fs::read(bench.join(name)).unwrap(),
            old,
            "генерация extended изменила {name}"
        );
    }
    for (name, old) in &x_inputs {
        assert_eq!(
            &std::fs::read(bench.join(name)).unwrap(),
            old,
            "генерация extended недетерминирована: {name}"
        );
    }

    // Core по умолчанию: старые имена артефактов и независимость от baseline.
    let baseline_before = std::fs::read(bench.join("baseline.json")).unwrap();
    let build_core = run_py(&bench, &["build.py", "b1_int", "--variants", "sandy"]);
    assert!(
        build_core.status.success(),
        "build core: {}",
        out_text(&build_core)
    );
    let run_core = run_py(
        &bench,
        &[
            "run_bench.py",
            "--bench",
            "b1_int",
            "--variants",
            "sandy",
            "--repeat",
            "1",
            "--compile-repeat",
            "1",
            "--no-perf",
        ],
    );
    assert!(
        run_core.status.success(),
        "run_bench core: {}",
        out_text(&run_core)
    );
    assert!(bench.join("results.json").exists());
    assert!(bench.join("REPORT.md").exists());
    assert!(!bench.join("extended_results.json").exists());
    let core_results = std::fs::read(bench.join("results.json")).unwrap();
    let core_report = std::fs::read(bench.join("REPORT.md")).unwrap();

    // Сборка всех 9 × 5 вариантов extended.
    let build = Command::new(bench.join("build.sh"))
        .arg("--suite")
        .arg("extended")
        .current_dir(&bench)
        .env("SANDYC", SANDYC)
        .output()
        .expect("build.sh не запустился");
    assert!(
        build.status.success(),
        "build.sh extended: {}",
        out_text(&build)
    );
    let mut sandy_elfs: Vec<String> = Vec::new();
    for b in X_BENCHES {
        for v in X_VARIANTS {
            let exe = format!("{b}_{v}");
            assert!(bench.join(&exe).exists(), "не собран {exe}");
            if v.starts_with("sandy") {
                sandy_elfs.push(bench.join(&exe).to_string_lossy().into_owned());
            }
        }
    }
    let elf_check = Command::new("python3")
        .arg(root().join("scripts/check-elf.py"))
        .args(&sandy_elfs)
        .output()
        .expect("check-elf.py не запустился");
    assert!(
        elf_check.status.success(),
        "check-elf.py для extended sandy ELF: {}",
        out_text(&elf_check)
    );

    // --no-perf smoke с малой серией повторов, все 9 × 5 вариантов.
    let run = run_py(
        &bench,
        &[
            "run_bench.py",
            "--suite",
            "extended",
            "--no-perf",
            "--repeat",
            "1",
            "--compile-repeat",
            "1",
        ],
    );
    assert!(
        run.status.success(),
        "run_bench extended: {}",
        out_text(&run)
    );

    // Изоляция: core-артефакты и baseline не изменились, extended — отдельные.
    assert_eq!(
        std::fs::read(bench.join("baseline.json")).unwrap(),
        baseline_before,
        "baseline.json изменился"
    );
    assert_eq!(
        std::fs::read(bench.join("results.json")).unwrap(),
        core_results,
        "extended перезаписал results.json"
    );
    assert_eq!(
        std::fs::read(bench.join("REPORT.md")).unwrap(),
        core_report,
        "extended перезаписал REPORT.md"
    );
    assert!(bench.join("extended_results.json").exists());
    assert!(bench.join("extended_REPORT.md").exists());
    assert!(
        !bench.join("extended_baseline.json").exists(),
        "extended_baseline.json не должен создаваться автоматически"
    );

    let script = r#"
import json, os
d = json.load(open('extended_results.json'))
m = d['meta']
assert m['suite'] == 'extended'
assert m['perf_available'] is False
assert m['repeat'] == 1 and m['compile_repeat'] == 1
assert d['checks']['output_ok'] is True
assert d['checks']['reference_variant'] == 'c_O2'
expected = ['x1_branch', 'x2_mem_stream', 'x3_ptr_chase', 'x4_sort',
            'x5_fnv1a', 'x6_aes', 'x7_crc32', 'x8_abi', 'x9_syscall']
assert list(d['benchmarks']) == expected, list(d['benchmarks'])
for b in expected:
    variants = d['benchmarks'][b]
    assert list(variants) == ['sandy', 'sandy_novec', 'c_O2', 'c_O2_sb', 'c_O3'], (b, list(variants))
    ref = variants['c_O2']['output']
    for name, v in variants.items():
        assert v['rc'] == 0, (b, name, v['rc'])
        assert v['elf_bytes'] > 0, (b, name)
        assert v['output_ok'] is True and v['output_mode'] == 'exact', (b, name, v['output_mode'])
        assert v['output'] == ref, (b, name, v['output'], ref)
        assert v['instr'] is None and v['cycles'] is None and v['ipc'] is None, (b, name)
        assert v['wall_ms']['median'] > 0 and len(v['wall_ms']['samples']) == 1, (b, name)
        assert v['compile']['ms']['median'] >= 0, (b, name)
    assert ref.strip(), b
assert 'aes_kat=ok' in d['benchmarks']['x6_aes']['c_O2']['output']
assert 'crc_kat=ok' in d['benchmarks']['x7_crc32']['c_O2']['output']
aes_out = d['benchmarks']['x6_aes']['c_O2']['output']
assert '0x0000000000000000\n0x0000000000000000' not in aes_out
r = open('extended_REPORT.md').read()
assert 'расширенный отчёт' in r and 'этап 64' in r
assert 'побайтово, без float-допусков' in r
assert 'gcc -O2 -march=sandybridge' in r and '-maes' in r and '-msse4.2' in r
assert 'c_O2_sb' in r and 'c_O3' in r
for b in expected:
    assert b in r, b
assert '/home/' not in r
assert not os.path.exists('extended_baseline.json')
print('EXT OK')
"#;
    let check = run_py(&bench, &["-c", script]);
    assert!(
        check.status.success(),
        "проверка extended результатов: {}",
        out_text(&check)
    );
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("EXT OK"),
        "{}",
        out_text(&check)
    );
}
