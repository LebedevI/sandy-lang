;; b2_dot.sl — скалярное произведение 64K x f32 (два массива по 256 КБ
;; лежат в одном буфере: a по смещению 0, b по смещению 262144), 8000 проходов.
;; Данные читаются из b2_in.bin, поэтому gcc не может вынести работу из цикла.
;; Считается 524 млн умножений с накоплением (1.05 Гфлоп).
;; Обе стороны: 8 умножений на блок 64 f32, два аккумулятора vec8f, результат
;; блока добавляется в f64-сумму — порядок операций одинаковый, поэтому
;; значение обязано совпасть бит-в-бит.
(fn _start () void
  (let (buf ptr) (alloc_aligned 524288 64))
  (let (fd i64) (sys.open "b2_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 524288))
  (let (total f64) 0.0)
  (let (pass i64) 0)
  (while (i64.lt pass 8000)
    (let (p ptr) buf)
    (let (j i64) 0)
    (while (i64.lt j 262144)
      (let (acc0 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
      (let (acc1 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
      (set acc0 (avx.add_ps acc0 (avx.mul_ps (avx.load_ps p 0) (avx.load_ps p 262144))))
      (set acc0 (avx.add_ps acc0 (avx.mul_ps (avx.load_ps p 32) (avx.load_ps p 262176))))
      (set acc0 (avx.add_ps acc0 (avx.mul_ps (avx.load_ps p 64) (avx.load_ps p 262208))))
      (set acc0 (avx.add_ps acc0 (avx.mul_ps (avx.load_ps p 96) (avx.load_ps p 262240))))
      (set acc1 (avx.add_ps acc1 (avx.mul_ps (avx.load_ps p 128) (avx.load_ps p 262272))))
      (set acc1 (avx.add_ps acc1 (avx.mul_ps (avx.load_ps p 160) (avx.load_ps p 262304))))
      (set acc1 (avx.add_ps acc1 (avx.mul_ps (avx.load_ps p 192) (avx.load_ps p 262336))))
      (set acc1 (avx.add_ps acc1 (avx.mul_ps (avx.load_ps p 224) (avx.load_ps p 262368))))
      (let (s8 vec8f) (avx.add_ps acc0 acc1))
      (let (lo vec4f) (avx.cast_f128_lo s8))
      (let (hi vec4f) (avx.extract_f128_hi s8))
      (let (s4 vec4f) (sse.add_ps lo hi))
      (let (h4 vec4f) (sse.hadd_ps s4 s4))
      (set total (f64.add total (f32.to_f64 (sse.extract_f32_0 h4))))
      (set p (ptr.add p 256))
      (set j (i64.add j 256)))
    (set pass (i64.add pass 1)))
  (print.f64 total)
  (sys.exit 0))
