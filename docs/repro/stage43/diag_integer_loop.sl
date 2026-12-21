(fn _start () void
  (let (a ptr) (alloc_aligned 256 64))
  (let (b ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.i64 b (i64.mul i 8)
      (i64.add (load.i64 a (i64.mul i 8)) 1))
    (set i (i64.add i 1)))
  (sys.exit 0))
