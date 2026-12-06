//! Этап 26: векторный аудиосинтезатор — 16 секунд стерео в WAV 48 кГц / 16 бит.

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

/// Собирает synth.sl (копию, чтобы .asm не затирался параллельными тестами).
fn build_synth(name: &str, extra: &[&str]) -> (PathBuf, PathBuf) {
    let dir = workdir(name);
    let src = dir.join("synth.sl");
    std::fs::copy(Path::new(PROJ).join("projects/synth/synth.sl"), &src)
        .expect("нет projects/synth/synth.sl");
    let exe = dir.join("synth");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "сборка синтезатора не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, exe)
}

fn synth_to(dir: &Path, exe: &Path, wav: &str) -> Vec<u8> {
    let out = Command::new(exe)
        .current_dir(dir)
        .arg(wav)
        .output()
        .expect("синтезатор не запустился");
    assert!(
        out.status.success(),
        "синтезатор упал: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        stdout.contains("realtime_factor:"),
        "нет отчёта о времени:\n{stdout}"
    );
    std::fs::read(dir.join(wav)).expect("WAV не создан")
}

fn i16_at(data: &[u8], idx: usize) -> f64 {
    let v = i16::from_le_bytes([data[idx], data[idx + 1]]);
    v as f64 / 32768.0
}

/// Заголовок RIFF/WAVE и точный размер файла.
#[test]
fn wav_header_is_valid() {
    let (dir, exe) = build_synth("s26_header", &[]);
    let data = synth_to(&dir, &exe, "track.wav");
    assert_eq!(data.len(), 3_072_044, "размер файла");
    assert_eq!(&data[0..4], b"RIFF");
    assert_eq!(&data[8..12], b"WAVE");
    assert_eq!(&data[12..16], b"fmt ");
    assert_eq!(&data[36..40], b"data");
    let riff_size = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let fmt_size = u32::from_le_bytes(data[16..20].try_into().unwrap());
    let format = u16::from_le_bytes(data[20..22].try_into().unwrap());
    let channels = u16::from_le_bytes(data[22..24].try_into().unwrap());
    let rate = u32::from_le_bytes(data[24..28].try_into().unwrap());
    let byte_rate = u32::from_le_bytes(data[28..32].try_into().unwrap());
    let block = u16::from_le_bytes(data[32..34].try_into().unwrap());
    let bits = u16::from_le_bytes(data[34..36].try_into().unwrap());
    let dsize = u32::from_le_bytes(data[40..44].try_into().unwrap());
    assert_eq!(riff_size, 3_072_036);
    assert_eq!(fmt_size, 16);
    assert_eq!(format, 1, "PCM");
    assert_eq!(channels, 2);
    assert_eq!(rate, 48_000);
    assert_eq!(byte_rate, 192_000);
    assert_eq!(block, 4);
    assert_eq!(bits, 16);
    assert_eq!(dsize, 3_072_000);
}

/// Сигнал живой: нет тишины, нет клиппинга, разумный уровень.
#[test]
fn audio_is_not_silent_and_not_clipped() {
    let (dir, exe) = build_synth("s26_level", &[]);
    let data = synth_to(&dir, &exe, "track.wav");
    let pcm = &data[44..];
    let frames = pcm.len() / 4;
    assert_eq!(frames, 768_000);

    let mut peak: f64 = 0.0;
    let mut sum_sq = 0.0;
    for n in 0..frames {
        for ch in 0..2 {
            let v = i16_at(pcm, n * 4 + ch * 2);
            sum_sq += v * v;
            peak = peak.max(v.abs());
        }
    }
    let rms = (sum_sq / (frames * 2) as f64).sqrt();
    assert!(peak > 0.5, "слишком тихо: пик {peak}");
    assert!(peak <= 0.96, "клиппинг: пик {peak}");
    assert!(rms > 0.10 && rms < 0.40, "непривычный RMS: {rms}");

    // в каждой секунде есть звук
    for s in 0..16 {
        let mut acc = 0.0;
        for n in s * 48_000..(s + 1) * 48_000 {
            let v = i16_at(pcm, n * 4);
            acc += v * v;
        }
        let sec_rms = (acc / 48_000.0).sqrt();
        assert!(sec_rms > 0.05, "тишина в секунде {s}: rms {sec_rms}");
    }

    // каналы различаются (стерео-хорус), но не разъезжаются
    let mut l = 0.0;
    let mut r = 0.0;
    for n in 0..frames {
        l += i16_at(pcm, n * 4).abs();
        r += i16_at(pcm, n * 4 + 2).abs();
    }
    let ratio = l / r;
    assert!(
        ratio > 0.9 && ratio < 1.1,
        "каналы несбалансированы: {ratio}"
    );
    assert!((l - r).abs() > 1.0, "каналы идентичны — нет стерео");
}

/// Гармония: амплитуда ожидаемой басовой ноты резко выше «чужих».
fn mag_mono(pcm: &[u8], start: usize, len: usize, f: f64) -> f64 {
    let mut re = 0.0;
    let mut im = 0.0;
    for n in 0..len {
        let v = (i16_at(pcm, (start + n) * 4) + i16_at(pcm, (start + n) * 4 + 2)) * 0.5;
        let ph = 2.0 * std::f64::consts::PI * f * (n as f64) / 48_000.0;
        re += v * ph.cos();
        im += v * ph.sin();
    }
    (re * re + im * im).sqrt() / len as f64
}

#[test]
fn bass_follows_chord_progression() {
    let (dir, exe) = build_synth("s26_chords", &[]);
    let data = synth_to(&dir, &exe, "track.wav");
    let pcm = &data[44..];
    // такт = 2 с; Am (55 Гц) — такты 0 и 4, G (49 Гц) — 3 и 7
    let bar = 96_000usize;
    let mut am_own = 0.0;
    let mut am_other = 0.0;
    let mut g_own = 0.0;
    let mut g_other = 0.0;
    for b in 0..8 {
        let e55 = mag_mono(pcm, b * bar, bar, 55.0);
        let e49 = mag_mono(pcm, b * bar, bar, 49.0);
        if b % 4 == 0 {
            am_own += e55;
            am_other += e49;
        } else if b % 4 == 3 {
            g_own += e49;
            g_other += e55;
        }
    }
    assert!(
        am_own > am_other * 5.0,
        "ля-минор не звучит: 55 Гц {am_own} против 49 Гц {am_other}"
    );
    assert!(
        g_own > g_other * 5.0,
        "соль не звучит: 49 Гц {g_own} против 55 Гц {g_other}"
    );
}

/// Детерминизм: одинаковый вход — побайтно одинаковый WAV.
#[test]
fn synthesis_is_deterministic() {
    let (dir, exe) = build_synth("s26_det", &[]);
    let a = synth_to(&dir, &exe, "a.wav");
    let b = synth_to(&dir, &exe, "b.wav");
    assert_eq!(a.len(), b.len());
    assert!(a == b, "два прогона дали разные файлы");
}

/// Под --bounds-check получается ровно тот же звук (проверки не меняют
/// арифметику и не ловят ложных выходов за границы).
#[test]
fn bounds_check_gives_identical_audio() {
    let (dir, exe) = build_synth("s26_bc", &["--bounds-check"]);
    let bc = synth_to(&dir, &exe, "bc.wav");

    let (dir2, exe2) = build_synth("s26_plain", &[]);
    let plain = synth_to(&dir2, &exe2, "plain.wav");

    assert_eq!(bc.len(), plain.len());
    assert_eq!(bc.len(), 3_072_044);
    assert!(bc == plain, "аудио под --bounds-check отличается");
}

/// Полиномиальный синус: сверка с эталонными значениями math.sin.
#[test]
fn polynomial_sine_accuracy() {
    let src = r#"
(fn poly_sin ((x vec8f)) vec8f
  (let (x2 vec8f) (avx.mul_ps x x))
  (let (c vec8f) (avx.broadcast_ss (f64.to_f32 0.000000000160590439)))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 -0.000000025052108))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 0.000002755731922))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 -0.000198412698413))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 0.008333333333333))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 -0.166666666666667))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (i64.to_f32 1))))
  (ret (avx.mul_ps x c)))
(fn _start () void
  (let (s ptr) (alloc_aligned 256 64))
  (store.f32 s 0 (f64.to_f32 0.523598775598))
  (store.f32 s 4 (f64.to_f32 0.785398163397))
  (store.f32 s 8 (f64.to_f32 1.570796326795))
  (store.f32 s 12 (f64.to_f32 3.141592653590))
  (store.f32 s 16 (f64.to_f32 -2.094395102393))
  (avx.store_ps s 32 (call poly_sin (avx.load_ps s 0)))
  (let (v i64) (f32.to_i64 (f32.mul (load.f32 s 32) (f64.to_f32 1000000.0))))
  (print.i64 v)
  (let (v2 i64) (f32.to_i64 (f32.mul (load.f32 s 36) (f64.to_f32 1000000.0))))
  (print.i64 v2)
  (let (v3 i64) (f32.to_i64 (f32.mul (load.f32 s 40) (f64.to_f32 1000000.0))))
  (print.i64 v3)
  (let (v4 i64) (f32.to_i64 (f32.mul (load.f32 s 44) (f64.to_f32 1000000.0))))
  (print.i64 v4)
  (let (v5 i64) (f32.to_i64 (f32.mul (load.f32 s 48) (f64.to_f32 1000000.0))))
  (print.i64 v5)
  (sys.exit 0))
"#;
    let d = compile("s26_sin", src, &[]);
    let out = Command::new(d.join("prog"))
        .current_dir(&d)
        .output()
        .expect("ELF не запустился");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let got: Vec<i64> = stdout
        .lines()
        .map(|l| l.trim().parse().expect("не число"))
        .collect();
    let want: [f64; 5] = [0.5, 0.707106781186, 1.0, 0.0, -0.866025403784];
    assert_eq!(got.len(), 5);
    for (i, w) in want.iter().enumerate() {
        let expect = (*w * 1_000_000.0).round() as i64;
        assert!(
            (got[i] - expect).abs() <= 60,
            "sin[{i}]: получено {}, ожидалось ~{}",
            got[i],
            expect
        );
    }
}
