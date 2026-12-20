//! Многопоточные регрессии аудита и стресс-тесты этапа 38 (пункт 3):
//! атомарные счётчики, futex-барьер, публикация через atomic.store/load,
//! контракты futex/thread.spawn и запуск-завершение потоков. Каждый тест
//! исполняет настоящие ELF с потоками (`thread.spawn` + `clone`), поэтому
//! проверяется и ABI потоков, и модель памяти, и то, что гонки не «залипают».
//!
//! Правила для многопоточных тестов этапа 38:
//! * у каждого воркера СВОЙ стек (≥ 64 КБ, вершина внутри `alloc_aligned`);
//! * ожидание воркеров — счётчик + `cpu.pause` (или futex) без ABA;
//! * каждый прогон под внешним сторожем по времени (`run_guarded`): тест,
//!   не завершившийся за 20 секунд, убивается с диагностикой, иначе дедлок
//!   повесил бы весь `cargo test`;
//! * стресс-тесты и контракты повторяются 10 раз (прогон каждого повтора —
//!   отдельный процесс).

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
/// Сколько раз повторяется каждый стресс-тест/контракт.
const REPEATS: usize = 10;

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

fn wait_guarded(mut child: Child, secs: u64) -> i32 {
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

fn run_guarded(dir: &Path, secs: u64) -> i32 {
    let child = Command::new(dir.join("prog"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ELF не запустился");
    wait_guarded(child, secs)
}

/// `secs` секунд на КАЖДЫЙ из `times` запусков, код возврата обязан совпасть.
fn run_repeated(dir: &Path, secs: u64, times: usize, expected: i32, label: &str) {
    for run in 1..=times {
        let code = run_guarded(dir, secs);
        assert_eq!(code, expected, "{label}: прогон {run} из {times}");
    }
}

/// Запуск с `RLIMIT_NPROC = 0`: пользователь уже имеет процессы, поэтому
/// следующий `clone(CLONE_THREAD)` обязан отказать с `-EAGAIN`. Остальные
/// лимиты и адресное пространство не трогаются.
fn run_guarded_nproc_zero(dir: &Path, secs: u64) -> i32 {
    unsafe extern "C" {
        fn setrlimit(resource: i32, rlim: *const [u64; 2]) -> i32;
    }
    let mut cmd = Command::new(dir.join("prog"));
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    unsafe {
        cmd.pre_exec(|| {
            // RLIMIT_NPROC = 6 в Linux; 0 — «процессов сверх уже существующих
            // не разрешено», fork/clone для некорневого пользователя даёт EAGAIN.
            let lim = [0u64, 0u64];
            if setrlimit(6, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().expect("ELF не запустился");
    wait_guarded(child, secs)
}

/// Четыре потока по 1000 `atomic.add_i64` + счётчик завершения: сумма обязана
/// быть точной (проверяет и `lock xadd`, и то, что воркеры не «съедают»
/// регистры родителя при `thread.spawn`). 10 повторов.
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
    // 4000 mod 256 = 160
    run_repeated(&d, 20, REPEATS, 160, "счётчик потерял инкременты");
}

/// futex-барьер: воркеры спят до сигнала, потом все инкрементируют счётчик.
/// Проверяет ровно ту ловушку, что описана в SPEC: ожидание обязано быть
/// условным (`if flag == 0`), иначе поток засыпает навсегда. 10 повторов.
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
    run_repeated(&d, 20, REPEATS, 1, "не все воркеры дошли до счётчика");
}

/// Публикация через `atomic.store_i64` → `atomic.load_i64` (модель TSO):
/// главный видит данные только после флага, сумма детерминирована. 10 повторов.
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
    run_repeated(&d, 20, REPEATS, 210, "поток увидел флаг без данных");
}

/// Воркер получает ровно один ptr-аргумент: разные аргументы в разных потоках
/// не должны перепутываться (проверка раскладки стека нового потока).
/// 10 повторов.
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
    run_repeated(&d, 20, REPEATS, 56, "аргументы воркеров перепутались");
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
    run_repeated(&d, 20, REPEATS, 0, "ложный PANIC/ошибка таблицы mmap");
}

/// `atomic.add_i64` возвращает ПРЕЖНЕЕ значение: 4 потока по 1000 раз берут
/// `old = add(ctr, 1)` и суммируют old. Если `lock xadd` возвращает чужое
/// значение или теряет обновления, сумма перестаёт быть 0+1+…+3999 =
/// 7 998 000 (mod 256 = 48). 10 повторов.
#[test]
fn atomic_add_returns_distinct_previous_values() {
    let src = r#"
(fn worker ((arg ptr)) void
  (let (slot i64) (atomic.add_i64 arg 16 1))
  (let (i i64) 0)
  (let (sum i64) 0)
  (while (i64.lt i 1000)
    (let (old i64) (atomic.add_i64 arg 0 1))
    (set sum (i64.add sum old))
    (set i (i64.add i 1)))
  (let (out ptr) (ptr.add arg 32))
  (store.i64 out (i64.mul slot 8) sum)
  (atomic.add_i64 arg 24 1))

(fn _start () void
  (let (b ptr) (alloc_aligned 262208 64))
  (store.i64 b 0 0)
  (store.i64 b 16 0)
  (store.i64 b 24 0)
  (thread.spawn worker (ptr.add b 65600) b)
  (thread.spawn worker (ptr.add b 131136) b)
  (thread.spawn worker (ptr.add b 196672) b)
  (thread.spawn worker (ptr.add b 262208) b)
  (let (done i64) 0)
  (while (i64.lt done 4)
    (set done (atomic.load_i64 b 24))
    (cpu.pause))
  (let (total i64) 0)
  (set total (i64.add total (load.i64 b 32)))
  (set total (i64.add total (load.i64 b 40)))
  (set total (i64.add total (load.i64 b 48)))
  (set total (i64.add total (load.i64 b 56)))
  (sys.exit (i64.and total 255)))
"#;
    let d = compile("oldsum", src, &[]);
    // 4000*3999/2 = 7 998 000; mod 256 = 48
    run_repeated(&d, 20, REPEATS, 48, "atomic.add вернул не прежнее значение");
}

/// Смешанные `atomic.add_i64` (4 воркера по 1000) и `atomic.load_i64`
/// (наблюдатель): 64-битные выровненные загрузки атомарны и в TSO не видят
/// «промежуточных» значений — наблюдатель обязан видеть монотонно
/// неубывающую последовательность и финальные 4000. 10 повторов.
#[test]
fn mixed_atomic_add_and_load_is_monotonic() {
    let src = r#"
(fn worker ((arg ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 1000)
    (atomic.add_i64 arg 0 1)
    (set i (i64.add i 1)))
  (atomic.add_i64 arg 8 1))

(fn _start () void
  (let (b ptr) (alloc_aligned 262208 64))
  (store.i64 b 0 0)
  (store.i64 b 8 0)
  (thread.spawn worker (ptr.add b 65600) b)
  (thread.spawn worker (ptr.add b 131136) b)
  (thread.spawn worker (ptr.add b 196672) b)
  (thread.spawn worker (ptr.add b 262208) b)
  (let (done i64) 0)
  (let (prev i64) 0)
  (let (bad i64) 0)
  (while (i64.lt done 4)
    (set done (atomic.load_i64 b 8))
    (let (v i64) (atomic.load_i64 b 0))
    (if (i64.lt v prev)
      (set bad 1)
      (else (set prev v))))
  (let (fin i64) (atomic.load_i64 b 0))
  (if (i64.ne fin 4000)
    (set bad (i64.add bad 2))
    (else (set prev prev)))
  (if (i64.ne bad 0)
    (sys.exit (i64.add 100 bad))
    (else (sys.exit 0))))
"#;
    let d = compile("mixobs", src, &[]);
    run_repeated(
        &d,
        20,
        REPEATS,
        0,
        "atomic.load увидел немонотонность/потерю",
    );
}

/// Контракт futex с потоками: `sys.futex_wake` возвращает ЧИСЛО разбуженных,
/// а разбуженный `sys.futex_wait` возвращает 0. Воркеры сначала публикуют
/// счётчик `started`, затем спят на futex-слове; главный ждёт `started == 2`,
/// выдерживает паузу, ставит слово 1 и будит двоих.
/// Исход 0 — оба спали и разбужены; 10 — гонка старта (wake вернул 0/1, а
/// wait — -EAGAIN): допустимый контрактом исход, Rust-тест повторит запуск;
/// 20..23 — нарушение контракта. 10 повторов с повторами при гонке.
#[test]
fn futex_wake_returns_count_and_waiter_returns_zero() {
    let src = r#"
(fn waiter ((arg ptr)) void
  (let (slot i64) (atomic.add_i64 arg 8 1))
  (atomic.add_i64 arg 16 1)
  (let (r i64) (sys.futex_wait arg 0))
  (let (out ptr) (ptr.add arg 32))
  (store.i64 out (i64.mul slot 8) r)
  (atomic.add_i64 arg 24 1))

(fn _start () void
  (let (b ptr) (alloc_aligned 262208 64))
  (store.i64 b 0 0)
  (store.i64 b 8 0)
  (store.i64 b 16 0)
  (store.i64 b 24 0)
  (thread.spawn waiter (ptr.add b 65600) b)
  (thread.spawn waiter (ptr.add b 131136) b)
  (let (st i64) 0)
  (while (i64.lt st 2)
    (set st (atomic.load_i64 b 16))
    (cpu.pause))
  (let (spin i64) 0)
  (while (i64.lt spin 1000000)
    (set spin (i64.add spin 1))
    (cpu.pause))
  (atomic.store_i64 b 0 1)
  (let (w i64) (sys.futex_wake b 2))
  (let (done i64) 0)
  (while (i64.lt done 2)
    (set done (atomic.load_i64 b 24))
    (cpu.pause))
  (let (r0 i64) (load.i64 b 32))
  (let (r1 i64) (load.i64 b 40))
  (if (i64.eq w 2)
    (if (i64.and (i64.eq r0 0) (i64.eq r1 0))
      (sys.exit 0)
      (else (sys.exit 20)))
    (else
      (if (i64.eq w 0)
        (if (i64.and (i64.eq r0 -11) (i64.eq r1 -11))
          (sys.exit 10)
          (else (sys.exit 21)))
        (else
          (if (i64.eq w 1)
            (if (i64.or
                  (i64.and (i64.eq r0 0) (i64.eq r1 -11))
                  (i64.and (i64.eq r0 -11) (i64.eq r1 0)))
              (sys.exit 10)
              (else (sys.exit 22)))
            (else (sys.exit 23))))))))
"#;
    let d = compile("futex_wake2", src, &[]);
    for run in 1..=REPEATS {
        let mut done = false;
        for _attempt in 1..=10 {
            let code = run_guarded(&d, 20);
            if code == 0 {
                done = true;
                break;
            }
            assert_eq!(
                code, 10,
                "прогон {run}: нарушение контракта futex_wake/wait (код {code})"
            );
        }
        assert!(done, "прогон {run}: wake ни разу не разбудил обоих");
    }
}

/// Слово futex — 32-битное: значение сравнивается по младшим 32 битам
/// (`2^32 + 5` совпадает со словом 5, поэтому wait засыпает и просыпается с
/// 0, а не получает -EAGAIN). Слову достаточно выравнивания по 4 (смещение 4,
/// не кратное 8) — на нём futex работает, а `atomic.*` уже нет.
#[test]
fn futex_value_is_32bit_and_word_only_needs_4byte_alignment() {
    // (1) Усечение значения до 32 бит.
    let trunc = r#"
(fn waiter ((arg ptr)) void
  (atomic.add_i64 arg 16 1)
  (let (r i64) (sys.futex_wait arg 4294967301))
  (atomic.store_i64 arg 24 r)
  (atomic.add_i64 arg 8 1))

(fn _start () void
  (let (b ptr) (alloc_aligned 131136 64))
  (store.i64 b 0 5)
  (store.i64 b 8 0)
  (store.i64 b 16 0)
  (store.i64 b 24 999)
  (thread.spawn waiter (ptr.add b 65600) b)
  (let (st i64) 0)
  (while (i64.lt st 1) (set st (atomic.load_i64 b 16)) (cpu.pause))
  (let (spin i64) 0)
  (while (i64.lt spin 1000000) (set spin (i64.add spin 1)) (cpu.pause))
  (atomic.store_i64 b 0 6)
  (let (w i64) (sys.futex_wake b 1))
  (let (done i64) 0)
  (while (i64.lt done 1) (set done (atomic.load_i64 b 8)) (cpu.pause))
  (let (r i64) (load.i64 b 24))
  (if (i64.eq w 1)
    (if (i64.eq r 0) (sys.exit 0) (else (sys.exit 20)))
    (else (if (i64.eq r -11) (sys.exit 10) (else (sys.exit 21))))))
"#;
    // (2) Futex на смещении 4 (выравнивание по 4, а не по 8).
    let off4 = r#"
(fn waiter ((arg ptr)) void
  (let (w ptr) (ptr.add arg 4))
  (atomic.add_i64 arg 16 1)
  (let (r i64) (sys.futex_wait w 0))
  (atomic.store_i64 arg 24 r)
  (atomic.add_i64 arg 8 1))

(fn _start () void
  (let (b ptr) (alloc_aligned 131136 64))
  (store.u32 b 4 0)
  (store.i64 b 8 0)
  (store.i64 b 16 0)
  (store.i64 b 24 999)
  (thread.spawn waiter (ptr.add b 65600) b)
  (let (st i64) 0)
  (while (i64.lt st 1) (set st (atomic.load_i64 b 16)) (cpu.pause))
  (let (spin i64) 0)
  (while (i64.lt spin 1000000) (set spin (i64.add spin 1)) (cpu.pause))
  (store.u32 b 4 1)
  (let (w ptr) (ptr.add b 4))
  (let (n i64) (sys.futex_wake w 1))
  (let (done i64) 0)
  (while (i64.lt done 1) (set done (atomic.load_i64 b 8)) (cpu.pause))
  (let (r i64) (load.i64 b 24))
  (if (i64.eq n 1)
    (if (i64.eq r 0) (sys.exit 0) (else (sys.exit 20)))
    (else (if (i64.eq r -11) (sys.exit 10) (else (sys.exit 21))))))
"#;
    for (name, src) in [("futex_trunc", trunc), ("futex_off4", off4)] {
        let d = compile(name, src, &[]);
        for run in 1..=REPEATS {
            let mut done = false;
            for _attempt in 1..=10 {
                let code = run_guarded(&d, 20);
                if code == 0 {
                    done = true;
                    break;
                }
                assert_eq!(
                    code, 10,
                    "{name}: прогон {run}: нарушение контракта (код {code})"
                );
            }
            assert!(done, "{name}: прогон {run}: wait ни разу не проснулся");
        }
    }
}

/// Запуск и завершение потоков: 16 потоков с ОТДЕЛЬНЫМИ стеками (по 65 600
/// байт в одном буфере) стартуют, каждый инкрементирует общий счётчик и
/// завершается `exit(60)`; главный ждёт счётчик завершения. Проверяет и
/// повторный `clone`, и выход потока, и то, что стек вершины на конце буфера
/// (заголовок `[top-16, top)` внутри). 10 повторов.
#[test]
fn repeated_spawn_and_thread_exit_many_times() {
    let src = r#"
(fn worker ((arg ptr)) void
  (atomic.add_i64 arg 0 1)
  (atomic.add_i64 arg 8 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 1049600 64))
  (store.i64 b 0 0)
  (store.i64 b 8 0)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (let (top ptr) (ptr.add b (i64.mul (i64.add i 1) 65600)))
    (thread.spawn worker top b)
    (set i (i64.add i 1)))
  (let (done i64) 0)
  (while (i64.lt done 16)
    (set done (atomic.load_i64 b 8))
    (cpu.pause))
  (if (i64.eq (atomic.load_i64 b 0) 16) (sys.exit 0) (else (sys.exit 1))))
"#;
    let d = compile("many_threads", src, &[]);
    run_repeated(&d, 20, REPEATS, 0, "16 потоков не отработали");
    let d = compile("many_threads_bc", src, &["--bounds-check"]);
    run_repeated(&d, 20, 3, 0, "16 потоков под --bounds-check");
}

/// Ошибка `clone`: с `RLIMIT_NPROC = 0` `thread.spawn` возвращает отрицательный
/// `-errno` (-EAGAIN = -11), НЕ уходит в дочернюю ветку (воркер не работает,
/// счётчики нулевые), родитель продолжает исполнение и завершается штатно.
/// Программа кодирует результат: 100 + (|tid| & 15) + ran*32 — ожидается 111.
#[test]
fn spawn_failure_returns_negative_errno_without_running_worker() {
    let src = r#"
(fn worker ((arg ptr)) void
  (atomic.store_i64 arg 8 1)
  (atomic.add_i64 arg 16 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 131136 64))
  (store.i64 b 8 0)
  (store.i64 b 16 0)
  (let (tid i64) (thread.spawn worker (ptr.add b 65600) b))
  (let (ran i64) (atomic.load_i64 b 8))
  (let (done i64) (atomic.load_i64 b 16))
  (if (i64.lt tid 0)
    (sys.exit (i64.add 100 (i64.add (i64.and (i64.sub 0 tid) 15) (i64.mul ran 32))))
    (else (sys.exit (i64.add 200 ran)))))
"#;
    for (name, extra) in [
        ("spawn_fail", &[][..]),
        ("spawn_fail_bc", &["--bounds-check"][..]),
    ] {
        let d = compile(name, src, extra);
        for run in 1..=3 {
            let code = run_guarded_nproc_zero(&d, 20);
            assert_eq!(
                code, 111,
                "{name}: прогон {run}: ожидался -EAGAIN (-11) без запуска воркера"
            );
        }
    }
}

/// `sys.exit` в воркере — это `exit_group(231)`: завершает ВЕСЬ процесс с
/// наблюдаемым кодом возврата (42), хотя главный поток в этот момент крутит
/// бесконечный цикл и вызвал бы `sys.exit(7)`, если бы дожил. Сторож убил бы
/// процесс, если бы `exit_group` не сработал.
#[test]
fn worker_sys_exit_terminates_process_with_code() {
    let src = r#"
(fn worker ((arg ptr)) void
  (atomic.store_i64 arg 0 1)
  (sys.exit 42))

(fn _start () void
  (let (b ptr) (alloc_aligned 131136 64))
  (thread.spawn worker (ptr.add b 65600) b)
  (let (i i64) 0)
  (while (i64.lt i 2000000000)
    (set i (i64.add i 1))
    (cpu.pause))
  (sys.exit 7))
"#;
    for (name, extra) in [
        ("worker_exit", &[][..]),
        ("worker_exit_bc", &["--bounds-check"][..]),
    ] {
        let d = compile(name, src, extra);
        for run in 1..=3 {
            let code = run_guarded(&d, 20);
            assert_eq!(
                code, 42,
                "{name}: прогон {run}: код выхода воркера не наблюдается"
            );
        }
    }
}

/// Обратная сторона: `sys.exit` главного — тоже `exit_group`, он завершает
/// заблокированного на futex воркера и возвращает код главного (23). Если бы
/// `sys.exit` был `exit(60)` (только текущий поток), процесс остался бы жив
/// с ожидающим воркером и тест упал бы по сторожу времени.
#[test]
fn main_sys_exit_terminates_blocked_worker() {
    let src = r#"
(fn worker ((arg ptr)) void
  (let (r i64) (sys.futex_wait arg 0))
  (atomic.add_i64 arg 8 1)
  (ret))

(fn _start () void
  (let (b ptr) (alloc_aligned 131136 64))
  (store.i64 b 0 0)
  (store.i64 b 8 0)
  (thread.spawn worker (ptr.add b 65600) b)
  (let (spin i64) 0)
  (while (i64.lt spin 1000000)
    (set spin (i64.add spin 1))
    (cpu.pause))
  (sys.exit 23))
"#;
    for (name, extra) in [
        ("main_exit", &[][..]),
        ("main_exit_bc", &["--bounds-check"][..]),
    ] {
        let d = compile(name, src, extra);
        for run in 1..=3 {
            let code = run_guarded(&d, 20);
            assert_eq!(
                code, 23,
                "{name}: прогон {run}: главный не завершил процесс кодом 23"
            );
        }
    }
}
