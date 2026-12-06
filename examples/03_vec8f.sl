; SPEC 11.3: vec8f через функцию и broadcast
(fn add_vecs ((a vec8f) (b vec8f)) vec8f
  (let (res vec8f) (avx.add_ps a b))
  (ret res))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.f32 p 0 (i64.to_f32 1))
  (let (v vec8f) (avx.load_ps p 0))
  (let (w vec8f) (call add_vecs v v))
  (avx.store_ps p 0 w)
  (let (k vec8f) (avx.broadcast_ss (i64.to_f32 3)))
  (let (z vec8f) (avx.mul_ps w k))
  (avx.store_ps p 0 z)
  (sys.exit 0))
