;; Системные вызовы: sys.write в stdout и sys.exit.
(fn _start () void
  (sys.write 1 "sandy\n" 6)
  (sys.exit 0))
