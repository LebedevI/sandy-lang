;; Явные конверсии: f64 -> f32 -> i64 -> f64 -> i64 (неявных приведений нет).
(fn _start () void
  (let (a f64) 3.75)
  (let (b f32) (f64.to_f32 a))
  (let (c i64) (f32.to_i64 b))
  (let (d f64) (i64.to_f64 c))
  (let (e i64) (f64.to_i64 d))
  (sys.exit (i64.add c e)))
