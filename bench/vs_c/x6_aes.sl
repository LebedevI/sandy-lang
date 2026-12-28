;; x6_aes.sl — AES-128 через AES-NI (aes.enc / aes.enc_last).
;; Вход x6_in.bin: 16 Б known plaintext FIPS-197 (001122..eeff),
;; 11 раундовых ключей для ключа 000102..0f (176 Б) и 32768 блоков по 16 Б.
;; Known-answer: шифруем известный блок и сверяем с ciphertext FIPS-197
;; 69c4e0d86a7b0430d8cdb78070b4c55a (слова little-endian:
;; 0x30047b6ad8e0c469, 0x5ac5b47080b7cdd8).
;; Замер: 300 проходов по всем блокам, сумма всех шифртекстов (add_epi32).
(fn _start () void
  (let (buf ptr) (alloc_aligned 524480 64))
  (let (tmp ptr) (alloc_aligned 64 64))
  (let (fd i64) (sys.open "x6_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 524480))
  (let (keys ptr) (ptr.add buf 16))

  ;; ---- known-answer (FIPS-197 Appendix B/C) ----
  (let (kst vec4i) (sse.xor_si128 (sse.load_epi32 buf 0) (sse.load_epi32 keys 0)))
  (set kst (aes.enc kst (sse.load_epi32 keys 16)))
  (set kst (aes.enc kst (sse.load_epi32 keys 32)))
  (set kst (aes.enc kst (sse.load_epi32 keys 48)))
  (set kst (aes.enc kst (sse.load_epi32 keys 64)))
  (set kst (aes.enc kst (sse.load_epi32 keys 80)))
  (set kst (aes.enc kst (sse.load_epi32 keys 96)))
  (set kst (aes.enc kst (sse.load_epi32 keys 112)))
  (set kst (aes.enc kst (sse.load_epi32 keys 128)))
  (set kst (aes.enc kst (sse.load_epi32 keys 144)))
  (set kst (aes.enc_last kst (sse.load_epi32 keys 160)))
  (sse.store_epi32 tmp 0 kst)
  (let (kw0 i64) (load.i64 tmp 0))
  (let (kw1 i64) (load.i64 tmp 8))
  (if (i64.and (i64.eq kw0 3460026112562742377) (i64.eq kw1 6540832429114379736))
    (print.str "aes_kat=ok\n")
    (else
      (print.str "aes_kat=FAIL\n")))

  ;; ---- основной поток: 300 проходов по 32768 блокам ----
  (let (accv vec4i) (sse.broadcast_epi32 0))
  (let (pass i64) 0)
  (while (i64.lt pass 300)
    (let (off i64) 192)
    (while (i64.lt off 524480)
      (let (st vec4i) (sse.xor_si128 (sse.load_epi32 buf off) (sse.load_epi32 keys 0)))
      (set st (aes.enc st (sse.load_epi32 keys 16)))
      (set st (aes.enc st (sse.load_epi32 keys 32)))
      (set st (aes.enc st (sse.load_epi32 keys 48)))
      (set st (aes.enc st (sse.load_epi32 keys 64)))
      (set st (aes.enc st (sse.load_epi32 keys 80)))
      (set st (aes.enc st (sse.load_epi32 keys 96)))
      (set st (aes.enc st (sse.load_epi32 keys 112)))
      (set st (aes.enc st (sse.load_epi32 keys 128)))
      (set st (aes.enc st (sse.load_epi32 keys 144)))
      (set st (aes.enc_last st (sse.load_epi32 keys 160)))
      (set accv (sse.add_epi32 accv st))
      (set off (i64.add off 16)))
    (set pass (i64.add pass 1)))
  (sse.store_epi32 tmp 0 accv)
  (print.hex64 (load.i64 tmp 0))
  (print.hex64 (load.i64 tmp 8))
  (sys.exit 0))
