(import "sub/a.sl")
(import "sub/b.sl")
(fn _start () void
  (print.i64 (call use_a 1))
  (print.i64 (call use_b 2))
  (sys.exit 0))
