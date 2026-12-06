//! Этап 18: сетевые системные вызовы (`sys.socket`, `sys.setsockopt`,
//! `sys.bind`, `sys.listen`, `sys.accept`, `sys.read`, `sys.close`) и
//! `store.u16`/`store.u32` — основа HTTP/1.1 сервера.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile_ok(name: &str, src: &str) -> PathBuf {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run_prog(dir: &Path) -> (i32, String) {
    let exe = dir.join("prog");
    let out = Command::new(&exe).output().expect("ELF не запустился");
    (
        out.status.code().expect("процесс убит сигналом"),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

/// Сокет IPv4/TCP создаётся, дескриптор > 2 (0,1,2 заняты stdio), close — 0.
#[test]
fn socket_and_close() {
    let src = r#"
(fn _start () void
  (let (fd i64) (sys.socket 2 1 0))
  (print.i64 (i64.gt fd 2))
  (print.i64 (sys.close fd))
  (sys.exit 0))
"#;
    let d = compile_ok("net_socket", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "1\n0\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("mov eax, 41"), "нет syscall 41 (socket)");
    assert!(asm.contains("mov eax, 3"), "нет syscall 3 (close)");
}

/// SO_REUSEADDR + bind на порт 0 (ядро выберет свободный) + listen + close.
#[test]
fn setsockopt_bind_listen_port_zero() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 4096 64))
  (let (fd i64) (sys.socket 2 1 0))
  (store.u32 p 0 1)
  (print.i64 (sys.setsockopt fd 1 2 p 4))
  (store.u16 p 16 2)
  (store.u16 p 18 0)
  (store.u32 p 20 0)
  (print.i64 (sys.bind fd (ptr.add p 16) 16))
  (print.i64 (sys.listen fd 128))
  (print.i64 (sys.close fd))
  (sys.exit 0))
"#;
    let d = compile_ok("net_bind", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "0\n0\n0\n0\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    for nr in ["54", "49", "50"] {
        assert!(
            asm.contains(&format!("mov eax, {nr}")),
            "нет syscall {nr}"
        );
    }
}

/// Ошибочные дескрипторы возвращают -EBADF = -9, а не роняют процесс.
#[test]
fn bad_fd_returns_minus_ebadf() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 4096 64))
  (print.i64 (sys.close 999))
  (print.i64 (sys.read 999 p 16))
  (print.i64 (sys.listen 999 8))
  (sys.exit 0))
"#;
    let d = compile_ok("net_ebadf", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "-9\n-9\n-9\n");
}

/// accept на неслушающем сокете → -EINVAL = -22; указатели addr/addrlen
/// можно передавать нулевыми.
#[test]
fn accept_without_listen_fails() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 4096 64))
  (let (fd i64) (sys.socket 2 1 0))
  (print.i64 (sys.accept fd p (ptr.add p 256)))
  (sys.close fd)
  (sys.exit 0))
"#;
    let d = compile_ok("net_accept", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    assert_eq!(out, "-22\n");
    let asm = std::fs::read_to_string(d.join("prog.asm")).unwrap();
    assert!(asm.contains("mov eax, 43"), "нет syscall 43 (accept)");
}

/// store.u16/store.u32/load.u16/load.u32 и байтовый порядок sockaddr_in.
#[test]
fn u16_u32_memory() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 4096 64))
  (store.u16 p 0 0xBEEF)
  (store.u32 p 4 0x12345678)
  (print.i64 (load.u16 p 0))
  (print.i64 (load.u32 p 4))
  (print.i64 (load.u8 p 0))
  (print.i64 (load.u8 p 1))
  (sys.exit 0))
"#;
    let d = compile_ok("net_u16_u32", src);
    let (code, out) = run_prog(&d);
    assert_eq!(code, 0);
    // 0xBEEF = 48879; 0x12345678 = 305419896; little-endian: младший байт 0xEF = 239, затем 0xBE = 190
    assert_eq!(out, "48879\n305419896\n239\n190\n");
}
