;; x7_crc32.sl — CRC32C (Castagnoli) через sse4.crc32_u64.
;; Вход x7_in.bin: 16 Б заголовка ("123456789" + 01..07) и 65536 Б данных.
;; Known-answer: стандартный CRC32C заголовка = 0x2BBF52D9 (при этом
;; Castagnoli("123456789") = 0xE3069283 проверен генератором входов).
;; Замер: 8000 проходов по 65536 Б данных, единая цепочка crc32_u64.
(fn _start () void
  (let (buf ptr) (alloc_aligned 65552 64))
  (let (fd i64) (sys.open "x7_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 65552))

  ;; ---- known-answer: стандартный CRC-32C над первыми 16 байтами ----
  (let (acc i64) 4294967295)
  (set acc (sse4.crc32_u64 acc (load.i64 buf 0)))
  (set acc (sse4.crc32_u64 acc (load.i64 buf 8)))
  (let (kat i64) (i64.xor acc 4294967295))
  (if (i64.eq kat 733958873)
    (print.str "crc_kat=ok\n")
    (else
      (print.str "crc_kat=FAIL\n")))

  ;; ---- основной поток: 8000 проходов по данным (offset 16..65552) ----
  (let (h i64) 4294967295)
  (let (pass i64) 0)
  (while (i64.lt pass 8000)
    (let (off i64) 16)
    (while (i64.lt off 65552)
      (set h (sse4.crc32_u64 h (load.i64 buf off)))
      (set off (i64.add off 8)))
    (set pass (i64.add pass 1)))
  (let (res i64) (i64.xor h 4294967295))
  (print.hex64 res)
  (sys.exit 0))
