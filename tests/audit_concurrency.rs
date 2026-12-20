//! Многопоточные регрессии аудита: атомарные счётчики, futex-барьер,
//! публикация через atomic.store/load. Каждый тест исполняет настоящие ELF с
//! четырьмя потоками (`thread.spawn` + `clone`), поэтому проверяется и ABI
//! потоков, и модель памяти, и то, что гонки не «залипают».
//!
//! Любой тест, который не завершился за 20 секунд, считается зависшим:
//! `run_guarded` убивает процесс и падает с диагностикой (иначе неудачный
//! barrier повесил бы весь `cargo test`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("conc_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> PathBuf {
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
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run_guarded(dir: &Path, secs: u64) -> i32 {
    let mut child = Command::new(dir.join("prog"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ELF не запустился");
    let start = Instant::now();
    loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            return st.code().unwrap_or(-1);
        }
        if start.elapsed() > Duration::from_secs(secs) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("программа не завершилась за {secs} с — гонка или дедлок");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Четыре потока по 1000 `atomic.add_i64` + счётчик завершения: сумма обязана
/// быть точной (проверяет и `lock xadd`, и то, что воркеры не «съедают»
/// регистры родителя при `thread.spawn`).
#[test]
fn four_threads_atomic_counter_is_exact() {
    let src = r#"
;; base: 0 — счётчик, 8 — сколько воркеров закончило, 64 — стек каждого
(fn worker ((arg ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 1000)
    (atomic.add_i64 arg 0 1)
    (set i (i64.add i 1)))
  (atomic.add_i64 arg 8 1)
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 262208 64))
  (store.i64 base 0 0)
  (store.i64 base 8 0)
  (let (t0 i64) (thread.spawn worker (ptr.add base 65600) base))
  (let (t1 i64) (thread.spawn worker (ptr.add base 131136) base))
  (let (t2 i64) (thread.spawn worker (ptr.add base 196672) base))
  (let (t3 i64) (thread.spawn worker (ptr.add base 262208) base))
  (let (done i64) 0)
  (while (i64.lt done 4)
    (set done (atomic.load_i64 base 8))
    (cpu.pause))
  (sys.exit (i64.and (atomic.load_i64 base 0) 255)))
"#;
    let d = compile("counter4", src, &[]);
    let code = run_guarded(&d, 20);
    // 4000 mod 256 = 160
    assert_eq!(
        code, 160,
        "счётчик потерял инкременты (гонка или баг atomic.add)"
    );
}

/// futex-барьер: воркеры спят до сигнала, потом все инкрементируют счётчик.
/// Проверяет ровно ту ловушку, что описана в SPEC: ожидание обязано быть
/// условным (`if flag == 0`), иначе поток засыпает навсегда.
#[test]
fn futex_barrier_wakes_all_workers() {
    let src = r#"
;; base: 0 — флаг «начали», 8 — счётчик работы, 16 — сколько воркеров закончило
(fn worker ((arg ptr)) void
  (let (r i64) 0)
  (if (i64.eq (atomic.load_i64 arg 0) 0)
    (set r (sys.futex_wait arg 0))
    (else (set r 0)))
  (atomic.add_i64 arg 8 1)
  (atomic.add_i64 arg 16 1)
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 262208 64))
  (store.i64 base 0 0)
  (store.i64 base 8 0)
  (store.i64 base 16 0)
  (let (t0 i64) (thread.spawn worker (ptr.add base 65600) base))
  (let (t1 i64) (thread.spawn worker (ptr.add base 131136) base))
  (let (t2 i64) (thread.spawn worker (ptr.add base 196672) base))
  (let (t3 i64) (thread.spawn worker (ptr.add base 262208) base))
  (cpu.pause)
  (atomic.store_i64 base 0 1)
  (let (w i64) (sys.futex_wake base 4))
  (let (done i64) 0)
  (while (i64.lt done 4)
    (set done (atomic.load_i64 base 16))
    (cpu.pause))
  (let (work i64) (atomic.load_i64 base 8))
  (if (i64.eq work 4)
    (sys.exit 1)
    (else (sys.exit 0))))
"#;
    let d = compile("futex_barrier", src, &[]);
    assert_eq!(run_guarded(&d, 20), 1, "не все воркеры дошли до счётчика");
}

/// Публикация через `atomic.store_i64` → `atomic.load_i64` (модель TSO):
/// главный видит данные только после флага, сумма детерминирована.
#[test]
fn atomic_publish_visibility() {
    let src = r#"
;; base: 0 — данные, 8 — флаг «готово»
(fn worker ((arg ptr)) void
  (store.i64 arg 0 1234)
  (atomic.store_i64 arg 8 1)
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 131136 64))
  (store.i64 base 0 0)
  (store.i64 base 8 0)
  (let (t i64) (thread.spawn worker (ptr.add base 65600) base))
  (let (f i64) 0)
  (while (i64.eq f 0)
    (set f (atomic.load_i64 base 8))
    (cpu.pause))
  (let (v i64) (load.i64 base 0))
  (sys.exit (i64.and v 255)))
"#;
    let d = compile("publish", src, &[]);
    // 1234 mod 256 = 210
    assert_eq!(run_guarded(&d, 20), 210, "поток увидел флаг без данных");
}

/// Воркер получает ровно один ptr-аргумент: разные аргументы в разных потоках
/// не должны перепутываться (проверка раскладки стека нового потока).
#[test]
fn spawn_passes_distinct_args() {
    let src = r#"
;; base: 0 — битовая карта, 8 — счётчик завершения, 16 — слоты воркеров
;; слот: [значение, указатель на карту, указатель на счётчик], шаг 32
(fn worker ((arg ptr)) void
  (let (v i64) (load.i64 arg 0))
  (let (bm ptr) (load.ptr arg 8))
  (let (dn ptr) (load.ptr arg 16))
  (atomic.add_i64 bm 0 (i64.shl 1 v))
  (atomic.add_i64 dn 0 1)
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 262208 64))
  (store.i64 base 0 0)
  (store.i64 base 8 0)
  (store.i64 base 16 3)
  (store.ptr base 24 base)
  (store.ptr base 32 (ptr.add base 8))
  (store.i64 base 48 5)
  (store.ptr base 56 base)
  (store.ptr base 64 (ptr.add base 8))
  (store.i64 base 80 9)
  (store.ptr base 88 base)
  (store.ptr base 96 (ptr.add base 8))
  (store.i64 base 112 4)
  (store.ptr base 120 base)
  (store.ptr base 128 (ptr.add base 8))
  (let (t0 i64) (thread.spawn worker (ptr.add base 65600) (ptr.add base 16)))
  (let (t1 i64) (thread.spawn worker (ptr.add base 131136) (ptr.add base 48)))
  (let (t2 i64) (thread.spawn worker (ptr.add base 196672) (ptr.add base 80)))
  (let (t3 i64) (thread.spawn worker (ptr.add base 262208) (ptr.add base 112)))
  (let (dn i64) 0)
  (while (i64.lt dn 4)
    (set dn (atomic.load_i64 base 8))
    (cpu.pause))
  (sys.exit (i64.and (atomic.load_i64 base 0) 255)))
"#;
    let d = compile("spawn_args", src, &[]);
    // (1<<3) + (1<<5) + (1<<9) + (1<<4) = 8 + 32 + 512 + 16 = 568 -> 56
    assert_eq!(run_guarded(&d, 20), 56, "аргументы воркеров перепутались");
}

/// Гонка таблицы `__rt_mmap_tbl` под `--bounds-check`: 4 потока параллельно
/// делают mmap → запись/чтение → munmap. До этапа 38 таблица обновлялась без
/// синхронизации (и без id записей: ABA при переиспользовании адреса ядром),
/// и параллельный прогон падал с ложным PANIC 101 в 9 из 20 запусков.
/// Теперь писатели сериализованы спинлоком + seqlock, а munmap удаляет
/// запись по id, запомненному до syscall; 10 повторов обязаны пройти чисто.
#[test]
fn concurrent_mmap_store_munmap_under_bounds_check() {
    let src = r#"
(fn worker ((arg ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 200)
    (let (p ptr) (sys.mmap 0 4096 3 34 -1 0))
    (store.i64 p 0 i)
    (let (x i64) (load.i64 p 0))
    (let (r i64) (sys.munmap p 4096))
    (set i (i64.add i 1)))
  (atomic.add_i64 arg 0 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 262208 64))
  (store.i64 b 0 0)
  (thread.spawn worker (ptr.add b 65600) b)
  (thread.spawn worker (ptr.add b 131136) b)
  (thread.spawn worker (ptr.add b 196672) b)
  (thread.spawn worker (ptr.add b 262208) b)
  (let (done i64) 0)
  (while (i64.lt done 4)
    (set done (atomic.load_i64 b 0))
    (cpu.pause))
  (sys.exit 0))
"#;
    let d = compile("mmap_race", src, &["--bounds-check"]);
    for run in 1..=10 {
        let code = run_guarded(&d, 20);
        assert_eq!(
            code, 0,
            "прогон {run}: ложный PANIC/ошибка таблицы mmap при параллельных mmap/munmap"
        );
    }
}
