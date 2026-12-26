(import "../lib.sl")
(fn use_b ((x i64)) i64
  (ret (i64.add x (call addN x))))
