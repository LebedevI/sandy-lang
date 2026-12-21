(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8)
      (load.f64 x (i64.mul (i64.sub i 1) 8)))
    (set i (i64.add i 1)))
  (sys.exit 0))
