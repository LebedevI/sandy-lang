; Репро дефекта этапа 39 (пункт 4): автоинлайнинг функции с alloc_aligned
; размножал статический буфер. Минимальная программа:
;   на коммите 1de57cd: default печатает 42, 0; --no-inline печатает 42, 42.
;   после исправления: все режимы и эталонная модель печатают 42, 42.
(fn touch ((mode i64)) i64
  (let (p ptr) (alloc_aligned 64 64))
  (if (i64.eq mode 0)
    (store.i64 p 0 42)
    (else (store.i64 p 0 (load.i64 p 0))))
  (ret (load.i64 p 0)))

(fn _start () void
  (print.i64 (call touch 0))
  (print.i64 (call touch 1))
  (sys.exit 0))
