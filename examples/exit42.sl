;; Пример из технического задания: точка входа возвращает 42 через sys_exit.
(fn _start () void
  (let (x i64) 40)
  (let (y i64) (i64.add x 2))
  (sys.exit y))
