;; demo_report.sl — Этап 10: демонстрация вывода в терминал.
;; Считает CRC32C двух слов, выполняет один раунд AES-128 (NIST FIPS 197)
;; и скалярное произведение 64 чисел f32 через AVX, печатает отчёт.
;; Ожидаемый код возврата: 0.

(inline fn dot64 ((a ptr) (b ptr)) f32
  (let (acc0 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (acc1 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (off i64) 0)
  (while (i64.lt off 256)
    (set acc0 (avx.add_ps acc0 (avx.mul_ps (avx.load_ps a off) (avx.load_ps b off))))
    (set acc1
         (avx.add_ps acc1
                 (avx.mul_ps (avx.load_ps a (i64.add off 32))
                         (avx.load_ps b (i64.add off 32)))))
    (set off (i64.add off 64)))

  (let (sum8 vec8f) (avx.add_ps acc0 acc1))
  (let (sum4 vec4f) (sse.add_ps (avx.cast_f128_lo sum8) (avx.extract_f128_hi sum8)))
  (let (h1 vec4f) (sse.hadd_ps sum4 sum4))
  (let (h2 vec4f) (sse.hadd_ps h1 h1))
  (ret (sse.extract_f32_0 h2)))

(fn _start () void
  (print.str "SandyLang demo report\n")
  (print.str "====================\n")

  ;; ---- CRC32C по двум 64-битным словам (сырое значение, acc = 0) ----
  (let (buf ptr) (alloc_aligned 64 64))
  (store.i64 buf 0 72623859790382856)
  (store.i64 buf 8 1230066625199609624)
  (let (crc i64) 0)
  (set crc (sse4.crc32_u64 crc (load.i64 buf 0)))
  (set crc (sse4.crc32_u64 crc (load.i64 buf 8)))
  (print.str "CRC32C (2 words) = ")
  (print.hex64 crc)

  ;; ---- один раунд AES-128 на эталонном блоке NIST FIPS 197 ----
  (let (blk ptr) (alloc_aligned 64 64))
  (let (keys ptr) (alloc_aligned 64 64))
  (store.i64 blk 0 -8273012972482837710)
  (store.i64 blk 8 3749026652749312305)
  (store.i64 keys 0 -6425882231111844309)
  (store.i64 keys 8 4345919805280614315)
  (store.i64 keys 16 -5680072086526166368)
  (store.i64 keys 24 393620946046001955)
  (let (st vec4i) (aes.enc (sse.xor_si128 (sse.load_epi32 blk 0) (sse.load_epi32 keys 0))
                           (sse.load_epi32 keys 16)))
  (sse.store_epi32 blk 32 st)
  (print.str "AES-128 round 1  = ")
  (print.hex64 (load.i64 blk 32))

  ;; ---- AVX: dot product 64 x f32 ----
  (let (va ptr) (alloc_aligned 256 64))
  (let (vb ptr) (alloc_aligned 256 64))
  (let (two f32) (i64.to_f32 2))
  (let (one_half f32) (f32.div (i64.to_f32 3) (i64.to_f32 2)))
  (let (k i64) 0)
  (while (i64.lt k 256)
    (store.f32 va k two)
    (store.f32 vb k one_half)
    (set k (i64.add k 4)))
  (let (dot f32) (call dot64 va vb))
  (print.str "AVX dot(64)      = ")
  (print.i64 (f32.to_i64 dot))

  (print.str "all checks done\n")
  (sys.exit 0))
