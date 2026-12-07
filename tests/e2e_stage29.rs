//! Этап 29: окно в X11 «сырым» протоколом (без libc и Xlib).
//!
//! Проверяется три новых примитива, на которых держится клиент:
//! `sys.connect` (syscall 42, AF_UNIX), `sys.getuid` (102) и
//! `sys.getdents64` (217), — плюс сборка самого проекта `x11_window`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const PROJ: &str = env!("CARGO_MANIFEST_DIR");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

/// Компилирует текст программы, возвращает путь к ELF.
fn build(name: &str, src: &str) -> PathBuf {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let exe = dir.join("prog");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&file)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}

const HELPERS: &str = r#"
(fn bzero ((p ptr) (n i64)) i64
  (let (i i64) 0)
  (while (i64.lt i n) (store.i64 p i 0) (set i (i64.add i 8)))
  (ret 0))

(fn cp ((d ptr) (off i64) (s ptr) (n i64)) i64
  (let (k i64) 0)
  (while (i64.lt k n)
    (store.u8 d (i64.add off k) (load.u8 s k))
    (set k (i64.add k 1)))
  (ret (i64.add off n)))

(fn eqp ((p ptr) (o i64) (s ptr) (m i64)) i64
  (let (k i64) 0)
  (let (ok i64) 1)
  (while (i64.and (i64.lt k m) (i64.eq ok 1))
    (if (i64.eq (load.u8 p (i64.add o k)) (load.u8 s k))
        (set k (i64.add k 1))
        (else (set ok 0))))
  (ret ok))
"#;

/// `sys.connect` к abstract-сокету (sun_path[0]=0) работает end-to-end:
/// bind+listen, затем connect и обмен «ping» -> 4 байта. Плюс проверка,
/// что подключение к незанятому имени даёт отрицательный -errno.
/// Коды возврата: 4 — всё хорошо, 11..16/21 — где именно сломалось.
#[test]
fn connect_abstract_unix_socket() {
    let src = format!(
        r#"{HELPERS}
(fn _start () void
  (let (b ptr) (alloc_aligned 256 64))
  (call bzero b 256)
  (store.u16 b 0 1)
  (store.u8 b 2 0)
  (call cp b 3 "sandy_conn_test" 14)
  (let (l i64) (sys.socket 1 1 0))
  (if (i64.lt l 0) (sys.exit 11) (else (set l l)))
  (if (i64.ne (sys.bind l b 17) 0) (sys.exit 12) (else (set l l)))
  (if (i64.ne (sys.listen l 4) 0) (sys.exit 13) (else (set l l)))
  (let (c i64) (sys.socket 1 1 0))
  (if (i64.ne (sys.connect c b 17) 0) (sys.exit 14) (else (set c c)))
  (let (a i64) (sys.accept l 0 0))
  (if (i64.lt a 0) (sys.exit 15) (else (set a a)))
  (if (i64.ne (sys.write c "ping" 4) 4) (sys.exit 16) (else (set a a)))
  (let (n i64) (sys.read a b 4))
  (if (i64.ne n 4) (sys.exit 17) (else (set n n)))
  ;; второе подключение к имени, которое никто не слушает
  (let (c2 i64) (sys.socket 1 1 0))
  (store.u8 b 3 122)
  (let (r i64) (sys.connect c2 b 17))
  (if (i64.ge r 0) (sys.exit 21) (else (sys.exit 4))))
"#
    );
    let exe = build("stage29_connect", &src);
    let st = Command::new(&exe).status().expect("ELF не запустился");
    assert_eq!(
        st.code(),
        Some(4),
        "connect/accept сломались: код {:?} (см. таблицу кодов в тесте)",
        st.code()
    );
}

/// `sys.getuid` и `sys.getdents64`: читаем корень и ищем в нём запись «etc».
/// 1 — нашли, 21 — getuid<0, 22 — open("/") не удался, 23 — getdents<=0,
/// 24 — запись не найдена (значит разбор linux_dirent64 сломан).
#[test]
fn getuid_and_getdents64_list_root() {
    let src = format!(
        r#"{HELPERS}
(fn _start () void
  (let (b ptr) (alloc_aligned 8192 64))
  (call bzero b 8192)
  (if (i64.lt (sys.getuid) 0) (sys.exit 21) (else (set b b)))
  (let (d i64) (sys.open "/" 0x10000 0))
  (if (i64.lt d 0) (sys.exit 22) (else (set d d)))
  (let (n i64) (sys.getdents64 d b 8192))
  (sys.close d)
  (if (i64.le n 0) (sys.exit 23) (else (set n n)))
  (let (off i64) 0)
  (let (found i64) 0)
  (while (i64.and (i64.lt off n) (i64.eq found 0))
    (if (i64.eq (call eqp b (i64.add off 19) "etc" 3) 1)
        (set found 1)
        (else (set off (i64.add off (load.u16 b (i64.add off 16)))))))
  (if (i64.eq found 1) (sys.exit 1) (else (sys.exit 24))))
"#
    );
    let exe = build("stage29_getdents", &src);
    let st = Command::new(&exe).status().expect("ELF не запустился");
    assert_eq!(st.code(), Some(1), "getuid/getdents64: код {:?}", st.code());
}

/// Проект `projects/x11_window` собирается и корректно сообщает об ошибке,
/// если X-сокета по указанному пути нет (код 1, `X11 error: -errno`).
#[test]
fn x11_window_reports_connect_error() {
    let dir = workdir("stage29_x11_err");
    let src = dir.join("x11_window.sl");
    std::fs::copy(
        Path::new(PROJ).join("projects/x11_window/x11_window.sl"),
        &src,
    )
    .expect("нет projects/x11_window/x11_window.sl");
    let exe = dir.join("x11_window");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "сборка клиента не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let run = Command::new(&exe)
        .arg("/tmp/sandy-no-such-x-socket")
        .output()
        .expect("клиент не запустился");
    // print.str пишет в stdout, поэтому смотрим оба потока
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(run.status.code(), Some(1), "ожидался код 1, вывод: {msg}");
    assert!(
        msg.contains("X11 error: -"),
        "ожидалось сообщение об ошибке connect, получено: {msg}"
    );
}

/// Живой X-сервер: клиент после рукопожатия не падает и висит в цикле
/// событий (если бы протокол был собран неверно, процесс уже завершился бы
/// с кодом 1 и сообщением `X11 error`).
#[test]
fn x11_window_stays_alive_with_real_server() {
    if !Path::new("/tmp/.X11-unix/X0").exists() {
        eprintln!("пропуск: X-сервер на /tmp/.X11-unix/X0 не найден");
        return;
    }
    let dir = workdir("stage29_x11_live");
    let src = dir.join("x11_window.sl");
    std::fs::copy(
        Path::new(PROJ).join("projects/x11_window/x11_window.sl"),
        &src,
    )
    .expect("нет projects/x11_window/x11_window.sl");
    let exe = dir.join("x11_window");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(out.status.success(), "сборка не удалась");

    let mut child = Command::new(&exe)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("клиент не запустился");
    std::thread::sleep(Duration::from_millis(800));
    let alive = child.try_wait().expect("try_wait").is_none();
    if !alive {
        let st = child.wait().expect("wait");
        panic!("клиент завершился раньше времени, код {:?}", st.code());
    }
    child.kill().expect("kill");
    let _ = child.wait();
}

/// Регрессия: завершающий `\0` строкового литерала входит в разрешённый
/// диапазон под `--bounds-check`. До исправления `strlen`-цикл по литералу
/// падал ложным `PANIC: memory out-of-bounds access` (код 101) на последнем
/// байте — на этом спотыкался путь к X-сокету в `x11_window`.
#[test]
fn literal_terminator_is_inside_bounds() {
    let src = r#"
(fn _start () void
  (let (n i64) 0)
  (while (i64.gt (load.u8 "/tmp" n) 0) (set n (i64.add n 1)))
  (sys.exit n))
"#;
    let dir = workdir("stage29_lit_nul");
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let exe = dir.join("prog");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&file)
        .arg("--bounds-check")
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(out.status.success(), "компиляция не удалась");
    let st = Command::new(&exe).status().expect("ELF не запустился");
    assert_eq!(
        st.code(),
        Some(4),
        "скан литерала длиной 4 не дошёл до \\0: код {:?} (101 = ложный PANIC)",
        st.code()
    );
}
