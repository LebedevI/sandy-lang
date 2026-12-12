;; b3_collatz.sl — суммарная длина траекторий Коллатца для всех стартов 1..1e6.
;; Ветвистый целочисленный код: сдвиг/умножение на 3 плюс непредсказуемое условие.
(fn steps ((n0 i64)) i64
  (let (n i64) n0)
  (let (c i64) 0)
  (while (i64.gt n 1)
    (if (i64.eq (i64.and n 1) 0)
        (set n (i64.shr n 1))
        (else (set n (i64.add (i64.mul n 3) 1))))
    (set c (i64.add c 1)))
  (ret c))

(fn _start () void
  (let (total i64) 0)
  (let (n i64) 1)
  (while (i64.lt n 1000001)
    (set total (i64.add total (call steps n)))
    (set n (i64.add n 1)))
  (print.i64 total)
  (sys.exit 0))
