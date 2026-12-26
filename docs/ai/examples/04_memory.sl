;; Память: alloc_aligned (64 байта, выравнивание 64), store.i64 / load.i64.
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 40)
  (store.i64 p 8 2)
  (let (x i64) (load.i64 p 0))
  (let (y i64) (load.i64 p 8))
  (sys.exit (i64.add x y)))
