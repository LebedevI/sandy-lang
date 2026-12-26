;; Ошибка типа: i64.add с f64-литералом (неявных приведений нет).
(fn _start () void
  (let (x i64) (i64.add 1 1.5))
  (sys.exit x))
