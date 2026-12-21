(fn _start () void
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 4)
    (store.f64 y (i64.add (i64.mul i 8) (i64.mul 4294967296 4294967296)) 7.0)
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 0))
  (sys.exit 0))
