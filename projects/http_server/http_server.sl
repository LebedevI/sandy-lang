;; SandyLang HTTP/1.1 сервер — 4 рабочих потока, чистые syscall, без libc.
;;   сокет AF_INET/SOCK_STREAM на 0.0.0.0:8080 (SO_REUSEADDR, backlog 128),
;;   4 воркера по sys.accept в цикле, у каждого свой буфер 1 МБ (строка 1 МБ —
;;   false sharing исключён), ответ собирается в памяти и уходит одним-двумя
;;   sys.write через send_all.
;;
;; Маршруты:  GET /            — HTML-страница со живым счётчиком (atomic.add_i64)
;;            GET /api/stats   — JSON: счётчик, CRC32C (SSE4.2), dot(64) (AVX vec8f)
;;            GET /image.ppm   — 512x512 PPM, фрактал на vec8f, генерируется на лету
;;            всё прочее       — 404
;;
;; Раскладка общей памяти (base):
;;   +0    счётчик запросов (i64, atomic)
;;   +8    listen_fd
;;   +16   sockaddr_in (family/port/addr)
;;   +32   optval для SO_REUSEADDR
;;   +48   a[64] f32 (по 1.0)      +304  b[64] f32 (по 3.0)   → dot(64) = 192
;;   +560  слово для futex главного потока
;; Буфер потока: base + 4096 + tid*1 МБ:
;;   +0      запрос (16 КБ)
;;   +16000  слоты разбора (off/len/n), +16032 векторный скретч
;;   +16384  заголовки ответа, +16896 скретч putdec
;;   +17408  тело ответа (8 КБ)
;;   +25600  картинка 512*512*3 = 786 432 → 812 032
;;   +812032 addr/addrlen для accept

(fn noop () i64
  (let (z i64) 0)
  (ret z))

(fn puts ((dst ptr) (off i64) (s ptr) (n i64)) i64
  (let (k i64) 0)
  (while (i64.lt k n)
    (store.u8 dst (i64.add off k) (load.u8 s k))
    (set k (i64.add k 1)))
  (ret (i64.add off n)))

;; копирует литерал и добавляет CRLF (в языке нет \r — ставим байтом 13)
(fn putline ((dst ptr) (off i64) (s ptr) (n i64)) i64
  (let (o i64) (call puts dst off s n))
  (store.u8 dst o 13)
  (store.u8 dst (i64.add o 1) 10)
  (ret (i64.add o 2)))

(fn putq ((dst ptr) (off i64)) i64
  (store.u8 dst off 34)
  (ret (i64.add off 1)))

;; десятичное число без знака
(fn putdec ((dst ptr) (off i64) (v i64) (sc ptr)) i64
  (let (i i64) 32)
  (let (x i64) v)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (store.u8 sc i (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10)))
  (let (z i64) (i64.eq v 0))
  (if (i64.eq z 1)
    (set i 31)
    (else (set i i)))
  (if (i64.eq z 1)
    (store.u8 sc 31 48)
    (else (set i i)))
  (let (n i64) (i64.sub 32 i))
  (let (k i64) 0)
  (while (i64.lt k n)
    (store.u8 dst (i64.add off k) (load.u8 sc (i64.add i k)))
    (set k (i64.add k 1)))
  (ret (i64.add off n)))

;; 8 hex-цифр (младшие 32 бита), старшая цифра первой
(fn puthex8 ((dst ptr) (off i64) (v i64)) i64
  (let (k i64) 0)
  (let (x i64) v)
  (while (i64.lt k 8)
    (let (d i64) (i64.rem x 16))
    (let (c i64) (i64.add d 48))
    (if (i64.gt d 9)
    (set c (i64.add d 87))
    (else (set c c)))
    (store.u8 dst (i64.add off (i64.sub 7 k)) c)
    (set x (i64.div x 16))
    (set k (i64.add k 1)))
  (ret (i64.add off 8)))

;; сравнение n байт буфера с литералом
(fn eqn ((buf ptr) (off i64) (s ptr) (n i64)) i64
  (let (k i64) 0)
  (let (ok i64) 1)
  (while (i64.lt k n)
    (let (a i64) (load.u8 buf (i64.add off k)))
    (let (b i64) (load.u8 s k))
    (if (i64.ne a b)
    (set ok 0)
    (else (set ok ok)))
    (set k (i64.add k 1)))
  (ret ok))

;; запись всего буфера с учётом частичных sys.write
(fn send_all ((fd i64) (p ptr) (len i64)) void
  (let (off i64) 0)
  (while (i64.lt off len)
    (let (w i64) (sys.write fd (ptr.add p off) (i64.sub len off)))
    (if (i64.lt w 0)
    (set off len)
    (else (set off (i64.add off w)))))
  (ret))

;; разбор строки запроса: out+0 = смещение пути, out+8 = длина пути
;; (без вложенных if: кодоген выносит присваивание в слот и путает ветки)
(fn parse_req ((buf ptr) (n i64) (out ptr)) void
  (let (i i64) 0)
  (let (sp i64) -1)
  (let (ep i64) -1)
  (while (i64.lt i n)
    (let (c i64) (load.u8 buf i))
    (let (oldsp i64) sp)
    (let (isspace i64) (i64.eq c 32))
    (let (first i64) (i64.mul isspace (i64.eq oldsp -1)))
    (let (second i64) (i64.mul isspace (i64.eq (i64.eq oldsp -1) 0)))
    (let (takeep i64) (i64.mul second (i64.eq ep -1)))
    (if (i64.eq first 1)
    (set sp i)
    (else (set sp sp)))
    (if (i64.eq takeep 1)
    (set ep i)
    (else (set ep ep)))
    (set i (i64.add i 1)))
  (if (i64.eq ep -1)
    (set ep n)
    (else (set ep ep)))
  (store.i64 out 0 (i64.add sp 1))
  (store.i64 out 8 (i64.sub ep (i64.add sp 1)))
  (ret))

;; AVX dot(64): a[i]=1, b[i]=3 → 192
(fn dot64 ((base ptr)) i64
  (let (ap ptr) (ptr.add base 48))
  (let (bp ptr) (ptr.add base 304))
  (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (o i64) (i64.mul i 32))
    (set acc (avx.add_ps acc (avx.mul_ps (avx.load_ps ap o) (avx.load_ps bp o))))
    (set i (i64.add i 1)))
  (ret (f32.to_i64 (avx.reduce_add_ps acc))))

;; CRC32C (SSE4.2) первых 32 байт запроса, 4 шага по 8 байт
(fn crc32c ((buf ptr) (n i64)) i64
  (let (acc i64) 0xFFFFFFFF)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (let (o i64) (i64.mul i 8))
    (if (i64.le (i64.add o 8) n)
    (set acc (sse4.crc32_u64 acc (load.i64 buf o)))
    (else (set acc acc)))
    (set i (i64.add i 1)))
  (ret acc))

;; один блок из 8 пикселей: escape-time Мандельброта, iters → tp+64
(fn mand_block ((crv vec8f) (civ vec8f) (maxit i64) (tp ptr)) void
  (let (zr vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (zi vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (iters vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (four vec8f) (avx.broadcast_ss (i64.to_f32 4)))
  (let (one vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (it i64) 0)
  (let (mm i64) 1)
  (while (i64.eq (i64.mul (i64.lt it maxit) (i64.gt mm 0)) 1)
    (let (zr2 vec8f) (avx.mul_ps zr zr))
    (let (zi2 vec8f) (avx.mul_ps zi zi))
    (let (mask vec8f) (avx.cmp_lt_ps (avx.add_ps zr2 zi2) four))
    (set mm (avx.movemask_ps mask))
    (set iters (avx.add_ps iters (avx.and_ps mask one)))
    (let (pr vec8f) (avx.mul_ps zr zi))
    (set zi (avx.add_ps (avx.add_ps pr pr) civ))
    (set zr (avx.add_ps (avx.sub_ps zr2 zi2) crv))
    (set it (i64.add it 1)))
  (avx.store_ps tp 64 iters)
  (ret))

;; 512x512 «градиентный фрактал» на AVX vec8f: по 8 пикселей в ряд за шаг.
;; Палитра: R=7it, G=5it, B=40+6it при it<32, внутри множества — тёмно-синий.
(fn draw_img ((img ptr) (tp ptr) (maxit i64)) void
  (let (dx f32) (f32.div (i64.to_f32 3) (i64.to_f32 512)))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 tp (i64.mul i 4) (i64.to_f32 i))
    (set i (i64.add i 1)))
  (let (dv vec8f) (avx.broadcast_ss dx))
  (let (offs vec8f) (avx.mul_ps (avx.load_ps tp 0) dv))
  (let (xmin vec8f) (avx.broadcast_ss (i64.to_f32 -2)))
  (let (step vec8f) (avx.broadcast_ss (f32.mul dx (i64.to_f32 8))))
  (let (row i64) 0)
  (while (i64.lt row 512)
    (let (ci f32) (f32.sub (f64.to_f32 1.5) (f32.mul (i64.to_f32 row) dx)))
    (let (civ vec8f) (avx.broadcast_ss ci))
    (let (crv vec8f) (avx.add_ps xmin offs))
    (let (col i64) 0)
    (while (i64.lt col 512)
      (call mand_block crv civ maxit tp)
      (let (ln i64) 0)
      (while (i64.lt ln 8)
        (let (v i64) (f32.to_i64 (load.f32 tp (i64.add 64 (i64.mul ln 4)))))
        (let (pos i64) (i64.mul (i64.add (i64.mul row 512) (i64.add col ln)) 3))
        (let (r i64) (i64.mul v 7))
        (let (g i64) (i64.mul v 5))
        (let (b i64) (i64.add 40 (i64.mul v 6)))
        (if (i64.ge v maxit)
    (set r 10)
    (else (set r r)))
        (if (i64.ge v maxit)
    (set g 14)
    (else (set g g)))
        (if (i64.ge v maxit)
    (set b 34)
    (else (set b b)))
        (store.u8 img pos r)
        (store.u8 img (i64.add pos 1) g)
        (store.u8 img (i64.add pos 2) b)
        (set ln (i64.add ln 1)))
      (set col (i64.add col 8))
      (set crv (avx.add_ps crv step)))
    (set row (i64.add row 1)))
  (ret))

;; GET / — HTML-страница статуса с живым счётчиком
(fn serve_root ((base ptr) (buf ptr) (cfd i64)) void
  (let (hdr ptr) (ptr.add buf 16384))
  (let (body ptr) (ptr.add buf 17408))
  (let (sc ptr) (ptr.add buf 16896))
  (let (o i64) (call puts body 0 "<!DOCTYPE html>\n<html lang='ru'><head><meta charset='utf-8'><title>SandyLang HTTP/1.1</title><style>body{background:#0d1117;color:#c9d1d9;font:15px/1.6 ui-monospace,Menlo,monospace;margin:0;padding:56px 24px}.box{max-width:720px;margin:0 auto;border:1px solid #30363d;border-radius:10px;padding:28px 32px}h1{margin:0 0 8px;font-size:26px;color:#58a6ff;letter-spacing:-.4px}code{color:#7ee787}.k{color:#ffa657}.m{color:#8b949e}a{color:#58a6ff;text-decoration:none}a:hover{text-decoration:underline}hr{border:0;border-top:1px solid #21262d;margin:18px 0}</style></head><body><div class='box'><h1>SandyLang HTTP/1.1 server</h1><p class='m'>Нативный сервер на SandyLang: 4 рабочих потока, чистые syscall, статический ELF без libc.</p><hr><p><span class='k'>CPU</span> Intel Xeon E3-1270 (Sandy Bridge, 4C/8T) &nbsp;<span class='k'>OS</span> Arch Linux x86-64 &nbsp;<span class='k'>Коллектор</span> <code>sandyc</code></p><p><span class='k'>Обработано запросов</span> <b>" 1042))
  (set o (call putdec body o (atomic.load_i64 base 0) sc))
  (set o (call puts body o "</b></p><hr><p>API: <a href='/api/stats'>/api/stats</a> &middot; <a href='/image.ppm'>/image.ppm</a> <span class='m'>(512x512, AVX vec8f)</span></p></div></body></html>\n" 169))
  (let (h i64) (call putline hdr 0 "HTTP/1.1 200 OK" 15))
  (set h (call putline hdr h "Content-Type: text/html; charset=utf-8" 38))
  (set h (call puts hdr h "Content-Length: " 16))
  (set h (call putdec hdr h o sc))
  (set h (call putline hdr h "" 0))
  (set h (call putline hdr h "Connection: close" 17))
  (set h (call putline hdr h "" 0))
  (call send_all cfd hdr h)
  (call send_all cfd body o)
  (ret))

;; GET /api/stats — JSON: счётчик, CRC32C запроса, AVX dot(64)
(fn serve_stats ((base ptr) (buf ptr) (cfd i64)) void
  (let (hdr ptr) (ptr.add buf 16384))
  (let (body ptr) (ptr.add buf 17408))
  (let (sc ptr) (ptr.add buf 16896))
  (let (n i64) (load.i64 buf 16016))
  (let (o i64) (call puts body 0 "{" 1))
  (set o (call putq body o))
  (set o (call puts body o "requests" 8))
  (set o (call putq body o))
  (set o (call puts body o ":" 1))
  (set o (call putdec body o (atomic.load_i64 base 0) sc))
  (set o (call puts body o "," 1))
  (set o (call putq body o))
  (set o (call puts body o "crc32c" 6))
  (set o (call putq body o))
  (set o (call puts body o ":" 1))
  (set o (call putq body o))
  (set o (call puts body o "0x" 2))
  (set o (call puthex8 body o (call crc32c buf n)))
  (set o (call putq body o))
  (set o (call puts body o "," 1))
  (set o (call putq body o))
  (set o (call puts body o "dot64" 5))
  (set o (call putq body o))
  (set o (call puts body o ":" 1))
  (set o (call putdec body o (call dot64 base) sc))
  (set o (call puts body o "," 1))
  (set o (call putq body o))
  (set o (call puts body o "workers" 7))
  (set o (call putq body o))
  (set o (call puts body o ":" 1))
  (set o (call puts body o "4" 1))
  (set o (call puts body o "}" 1))
  (set o (call puts body o "\n" 1))
  (let (h i64) (call putline hdr 0 "HTTP/1.1 200 OK" 15))
  (set h (call putline hdr h "Content-Type: application/json" 30))
  (set h (call puts hdr h "Content-Length: " 16))
  (set h (call putdec hdr h o sc))
  (set h (call putline hdr h "" 0))
  (set h (call putline hdr h "Connection: close" 17))
  (set h (call putline hdr h "" 0))
  (call send_all cfd hdr h)
  (call send_all cfd body o)
  (ret))

;; GET /image.ppm — 512x512 PPM, рисуется vec8f прямо в буфер потока
(fn serve_image ((base ptr) (buf ptr) (cfd i64)) void
  (let (hdr ptr) (ptr.add buf 16384))
  (let (body ptr) (ptr.add buf 17408))
  (let (img ptr) (ptr.add buf 25600))
  (let (tp ptr) (ptr.add buf 16032))
  (let (sc ptr) (ptr.add buf 16896))
  (call draw_img img tp 32)
  (let (ph i64) (call puts body 0 "P6\n512 512\n255\n" 15))
  (let (h i64) (call putline hdr 0 "HTTP/1.1 200 OK" 15))
  (set h (call putline hdr h "Content-Type: image/x-portable-pixmap" 37))
  (set h (call puts hdr h "Content-Length: " 16))
  (set h (call putdec hdr h (i64.add ph 786432) sc))
  (set h (call putline hdr h "" 0))
  (set h (call putline hdr h "Connection: close" 17))
  (set h (call putline hdr h "" 0))
  (call send_all cfd hdr h)
  (call send_all cfd body ph)
  (call send_all cfd img 786432)
  (ret))

;; всё остальное — 404
(fn serve_404 ((base ptr) (buf ptr) (cfd i64)) void
  (let (hdr ptr) (ptr.add buf 16384))
  (let (body ptr) (ptr.add buf 17408))
  (let (sc ptr) (ptr.add buf 16896))
  (let (o i64) (call puts body 0 "404 Not Found\n" 14))
  (let (h i64) (call putline hdr 0 "HTTP/1.1 404 Not Found" 22))
  (set h (call putline hdr h "Content-Type: text/plain; charset=utf-8" 39))
  (set h (call puts hdr h "Content-Length: " 16))
  (set h (call putdec hdr h o sc))
  (set h (call putline hdr h "" 0))
  (set h (call putline hdr h "Connection: close" 17))
  (set h (call putline hdr h "" 0))
  (call send_all cfd hdr h)
  (call send_all cfd body o)
  (ret))

;; маршрутизация по пути
(fn route ((base ptr) (buf ptr) (cfd i64)) void
  (let (poff i64) (load.i64 buf 16000))
  (let (plen i64) (load.i64 buf 16008))
  (let (m1 i64) (i64.mul (i64.eq plen 1) (call eqn buf poff "/" 1)))
  (if (i64.eq m1 1)
    (call serve_root base buf cfd)
    (else (call route2 base buf cfd poff plen)))
  (ret))

(fn route2 ((base ptr) (buf ptr) (cfd i64) (poff i64) (plen i64)) void
  (let (m2 i64) (i64.mul (i64.eq plen 10) (call eqn buf poff "/api/stats" 10)))
  (if (i64.eq m2 1)
    (call serve_stats base buf cfd)
    (else (call route3 base buf cfd poff plen)))
  (ret))

(fn route3 ((base ptr) (buf ptr) (cfd i64) (poff i64) (plen i64)) void
  (let (m3 i64) (i64.mul (i64.eq plen 10) (call eqn buf poff "/image.ppm" 10)))
  (if (i64.eq m3 1)
    (call serve_image base buf cfd)
    (else (call serve_404 base buf cfd)))
  (ret))

;; одно соединение: read → parse → route
(fn handle ((base ptr) (buf ptr) (cfd i64)) void
  (let (n i64) (sys.read cfd buf 16384))
  (store.i64 buf 16016 n)
  (if (i64.gt n 0)
    (call dispatch base buf cfd))
  (ret))

;; разбор строки запроса, атомарный счётчик, выбор маршрута
(fn dispatch ((base ptr) (buf ptr) (cfd i64)) void
  (let (n i64) (load.i64 buf 16016))
  (call parse_req buf n (ptr.add buf 16000))
  (let (plen i64) (load.i64 buf 16008))
  (let (old i64) (atomic.add_i64 base 0 1))
  (if (i64.gt plen 0)
    (call route base buf cfd)
    (else (call serve_404 base buf cfd)))
  (ret))

;; воркер: accept → handle → close, бесконечно
(fn worker ((dp ptr)) void
  (let (tid i64) (load.i64 dp 0))
  (let (back i64) (i64.sub 0 (i64.add 1024 (i64.mul tid 32))))
  (let (base ptr) (ptr.add dp back))
  (let (buf ptr) (ptr.add base (i64.add 4096 (i64.mul tid 1048576))))
  (let (fd i64) (atomic.load_i64 base 8))
  (let (al ptr) (ptr.add buf 812032))
  (let (ad ptr) (ptr.add buf 812064))
  (while 1
    (store.u32 al 0 16)
    (let (cfd i64) (sys.accept fd ad al))
    (if (i64.gt cfd 0)
    (call handle base buf cfd))
    (if (i64.gt cfd 0)
    (sys.close cfd))))

(fn _start () void
  (let (base ptr) (alloc_aligned 4198400 64))
  (sys.sig_ignore 13)
  (store.i64 base 0 0)
  (store.i64 base 560 0)
  (let (i i64) 0)
  (while (i64.lt i 64)
    (store.f32 base (i64.add 48 (i64.mul i 4)) (i64.to_f32 1))
    (store.f32 base (i64.add 304 (i64.mul i 4)) (i64.to_f32 3))
    (set i (i64.add i 1)))
  (let (fd i64) (sys.socket 2 1 0))
  (if (i64.lt fd 0)
    (print.str "socket: ошибка\n"))
  (store.u32 base 32 1)
  (sys.setsockopt fd 1 2 (ptr.add base 32) 4)
  (store.u16 base 16 2)
  (store.u16 base 18 0x901F)
  (store.u32 base 20 0)
  (let (rc i64) (sys.bind fd (ptr.add base 16) 16))
  (if (i64.ne rc 0)
    (print.str "bind: ошибка (порт 8080 занят?)\n"))
  (sys.listen fd 128)
  (store.i64 base 8 fd)
  (print.str "SandyLang HTTP/1.1 server listening on http://0.0.0.0:8080 (4 workers)\n")
  (let (t i64) 0)
  (while (i64.lt t 4)
    (store.i64 base (i64.add 1024 (i64.mul t 32)) t)
    (let (tbuf ptr) (ptr.add base (i64.add 4096 (i64.mul t 1048576))))
    (let (stop ptr) (ptr.add tbuf 983040))
    (let (dp ptr) (ptr.add base (i64.add 1024 (i64.mul t 32))))
    (thread.spawn worker stop dp)
    (set t (i64.add t 1)))
  (while 1
    (sys.futex_wait (ptr.add base 560) 0)))
