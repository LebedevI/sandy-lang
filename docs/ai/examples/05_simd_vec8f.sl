;; SIMD vec8f: broadcast, умножение, запись в память, чтение элемента.
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec8f) (avx.broadcast_ss (i64.to_f32 7)))
  (let (w vec8f) (avx.mul_ps v v))
  (avx.store_ps p 0 w)
  (let (r f32) (load.f32 p 0))
  (sys.exit (f32.to_i64 r)))
