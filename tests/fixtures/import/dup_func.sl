(import "dup_func_lib.sl")
(fn dup ((x i64)) i64
  (ret x))
(fn _start () void (sys.exit 0))
