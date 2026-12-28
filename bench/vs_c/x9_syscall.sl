;; x9_syscall.sl — накладные расходы syscall на детерминированном файле.
;; Вход x9_in.bin: 16 байт. 50000 итераций: open ("x9_in.bin", O_RDONLY),
;; read 16 байт в буфер, close. Контрольная сумма: acc ^= word0;
;; acc += word1; acc += got (число прочитанных байт).
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 50000)
    (let (fd i64) (sys.open "x9_in.bin" 0 0))
    (let (got i64) (sys.read fd buf 16))
    (let (closed i64) (sys.close fd))
    (set acc (i64.xor acc (load.i64 buf 0)))
    (set acc (i64.add acc (load.i64 buf 8)))
    (set acc (i64.add acc got))
    (set i (i64.add i 1)))
  (print.hex64 acc)
  (sys.exit 0))
