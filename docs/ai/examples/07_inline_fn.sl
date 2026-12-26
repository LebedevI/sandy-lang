;; inline fn: тело встраивается в место вызова.
(inline fn double ((x i64)) i64
  (ret (i64.add x x)))

(fn _start () void
  (let (v i64) (call double 21))
  (sys.exit v))
