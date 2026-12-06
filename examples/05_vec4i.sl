; SPEC 11.5: vec4i, element0 = 1+1 = 2
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 1)
  (let (v vec4i) (sse.load_epi32 p 0))
  (let (w vec4i) (sse.add_epi32 v v))
  (sse.store_epi32 p 0 w)
  (sys.exit (load.i64 p 0)))
