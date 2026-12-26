;; Цикл и условие: сумма 0..9 = 45.
(fn _start () void
  (let (i i64) 0)
  (let (sum i64) 0)
  (while (i64.lt i 10)
    (set sum (i64.add sum i))
    (set i (i64.add i 1)))
  (sys.exit sum))
