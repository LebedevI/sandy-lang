;; fastgrep.sl — сверхбыстрый поиск подстроки в файле: mmap + SSE2 (16 байт за
;; такт-pакет) + 4 рабочих потока на Xeon E3-1270.
;;
;;   ./fastgrep <pattern> <file>
;;
;; Алгоритм:
;;   1. sys.open + sys.fstat (st_size по смещению 48) + sys.mmap(PROT_READ,
;;      MAP_PRIVATE) — файл не копируется в память, страницы подтягивает ядро.
;;   2. Файл делится на 4 чанка, каждый поток сканирует свой. Внутри потока
;;      загрузка 16 байт (`vpcmpeqb` по первому и по последнему байту искомой
;;      строки, `vpand`, `vpmovmskb`) даёт битовую маску кандидатов; реальные
;;      кандидаты перебираются через `bsf` (i64.ctz) и проверяются побайтово.
;;      Сравнение 256-битным `vpcmpeqb` было бы AVX2 — на Sandy Bridge нельзя.
;;   3. Чанк i покрывает [i*size/4, (i+1)*size/4); совпадение, начавшееся в
;;      чанке, считается этим чанком, даже если уходит за его конец — стык
;;      обрабатывается без потерь и без двойного счёта.
;;
;; Раскладка общей памяти (base):
;;   0     буфер stat (256)
;;   256   counts[4] (32)
;;   288   DONE (8), 296 — зарезерв
;;   304   DESC[4] по 64 байта (tid в +0) -> 560
;;   560   pat (ptr), 568 plen, 576 mptr (ptr), 584 size
;;   1024  области потоков: 4 * 4096, вершина стека = tp + 4096
;;   всего 17408

;; ---------- C-строка / печать без перевода строки ----------
(fn strlen0 ((p ptr)) i64
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (ret n))

(fn puts0 ((p ptr)) void
  (sys.write 1 p (call strlen0 p))
  (ret))

(fn pnum ((p ptr) (v i64)) void
  (let (i i64) 32)
  (let (x i64) v)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (store.u8 p i (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10)))
  (let (z i64) (i64.eq v 0))
  (if (i64.eq z 1) (set i 31) (else (set i i)))
  (if (i64.eq z 1) (store.u8 p 31 48) (else (set i i)))
  (sys.write 1 (ptr.add p i) (i64.sub 32 i))
  (ret))

;; ---------- проверка совпадения на позиции pos ----------
(fn verify ((m ptr) (pat ptr) (pos i64) (n i64)) i64
  (let (ok i64) 1)
  (let (j i64) 0)
  (while (i64.lt j n)
    (let (a i64) (load.u8 m (i64.add pos j)))
    (let (b i64) (load.u8 pat j))
    (if (i64.ne a b) (set ok 0) (else (set ok ok)))
    (set j (i64.add j 1)))
  (ret ok))

;; ---------- скан одного чанка: [start, end) ----------
(fn scan ((m ptr) (pat ptr) (plen i64) (size i64) (start i64) (end i64)) i64
  (let (cnt i64) 0)
  (let (fv vec4i) (sse.broadcast_u8 (load.u8 pat 0)))
  (let (last i64) (i64.sub plen 1))
  (let (lv vec4i) (sse.broadcast_u8 (load.u8 pat last)))
  ;; p + (plen-1) + 16 <= size  ->  p <= size - plen - 15
  (let (limit i64) (i64.sub (i64.sub size plen) 15))
  (let (p i64) start)
  (while (i64.eq (i64.mul (i64.lt p end) (i64.le p limit)) 1)
    (let (a vec4i) (sse.load_epi32 m p))
    (let (b vec4i) (sse.load_epi32 m (i64.add p last)))
    (let (m1 vec4i) (sse.cmpeq_epi8 a fv))
    (let (m2 vec4i) (sse.cmpeq_epi8 b lv))
    (let (mask i64) (sse.movemask_epi8 (sse.and_epi32 m1 m2)))
    (while (i64.ne mask 0)
      (let (k i64) (i64.ctz mask))
      ;; снять младший единичный бит: mask = mask / 2^(k+1)
      (let (pw i64) 1)
      (let (j i64) 0)
      (while (i64.le j k)
        (set pw (i64.mul pw 2))
        (set j (i64.add j 1)))
      (set mask (i64.div mask pw))
      ;; блок накрывает 16 байт и может залезть в следующий чанк: считаем
      ;; только совпадения, начинающиеся ВНУТРИ своего чанка
      (let (pos i64) (i64.add p k))
      (if (i64.lt pos end)
          (set cnt (i64.add cnt (call verify m pat pos plen)))
          (else (set cnt cnt))))
    (set p (i64.add p 16)))
  ;; хвост: дальше 16-байтные блоки не гарантированы
  (while (i64.eq (i64.mul (i64.lt p end) (i64.le (i64.add p plen) size)) 1)
    (set cnt (i64.add cnt (call verify m pat p plen)))
    (set p (i64.add p 1)))
  (ret cnt))

;; ---------- поток ----------
(fn worker ((dp ptr)) void
  (let (tid i64) (load.i64 dp 0))
  (let (back i64) (i64.sub 0 (i64.add 304 (i64.mul tid 64))))
  (let (base ptr) (ptr.add dp back))
  (let (size i64) (load.i64 base 584))
  (let (chunk i64) (i64.div size 4))
  (let (start i64) (i64.mul tid chunk))
  (let (end i64) (i64.mul (i64.add tid 1) chunk))
  (if (i64.eq tid 3) (set end size) (else (set end end)))
  (let (m ptr) (load.ptr base 576))
  (let (pat ptr) (load.ptr base 560))
  (let (c i64) (call scan m pat (load.i64 base 568) size start end))
  (store.i64 base (i64.add 256 (i64.mul tid 8)) c)
  (let (old i64) (atomic.add_i64 base 288 1))
  (sys.futex_wake (ptr.add base 288) 1)
  (ret))

(fn usage () void
  (print.str "usage: fastgrep <pattern> <file>\n")
  (sys.exit 2))

(fn err_open ((path ptr)) void
  (print.str "fastgrep: cannot open ")
  (call puts0 path)
  (print.str "\n")
  (sys.exit 1))

;; открыть файл и отобразить его в память (size и m кладутся в base)
(fn map_file ((base ptr) (fd i64)) void
  (let (rc i64) (sys.fstat fd base))
  (let (size i64) (load.i64 base 48))
  (store.i64 base 584 size)
  (store.ptr base 576 (sys.mmap 0 size 1 2 fd 0))
  (ret))

(fn setup ((base ptr)) void
  (let (pat ptr) (sys.argv 1))
  (store.ptr base 560 pat)
  (store.i64 base 568 (call strlen0 pat))
  (let (fd i64) (sys.open (sys.argv 2) 0 0))
  (if (i64.lt fd 0)
      (call err_open (sys.argv 2))
      (else (call map_file base fd)))
  (ret))

(fn banner ((base ptr)) void
  (print.str "fastgrep: pattern ")
  (call puts0 (load.ptr base 560))
  (print.str " (")
  (call pnum (ptr.add base 1024) (load.i64 base 568))
  (print.str " bytes), file ")
  (call puts0 (sys.argv 2))
  (print.str "\nscanned bytes: ")
  (print.i64 (load.i64 base 584))
  (ret))

(fn run_threads ((base ptr)) void
  (let (t i64) 0)
  (while (i64.lt t 4)
    (store.i64 base (i64.add 304 (i64.mul t 64)) t)
    (let (tp ptr) (ptr.add base (i64.add 1024 (i64.mul t 4096))))
    (let (stop ptr) (ptr.add tp 4096))
    (let (dp ptr) (ptr.add base (i64.add 304 (i64.mul t 64))))
    (thread.spawn worker stop dp)
    (set t (i64.add t 1)))
  (let (go i64) 1)
  (while (i64.eq go 1)
    (let (d i64) (atomic.load_i64 base 288))
    (if (i64.ge d 4)
        (set go 0)
        (else (sys.futex_wait (ptr.add base 288) d))))
  (ret))

(fn report ((base ptr)) void
  (let (total i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (set total (i64.add total (load.i64 base (i64.add 256 (i64.mul i 8)))))
    (set i (i64.add i 1)))
  (print.str "Matches: ")
  (print.i64 total)
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 17408 64))
  (if (i64.lt (sys.argc) 3)
      (call usage)
      (else (call setup base)))
  (call banner base)
  (call run_threads base)
  (call report base)
  (sys.exit 0))
