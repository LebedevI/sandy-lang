Используя `SPEC.md`, создай в каталоге **`projects/http_server/`** нативный многопоточный **HTTP/1.1 сервер** на **SandyLang** (`http_server.sl`) на чистых системных вызовах сокетов Linux x86-64 (без `libc`), обслуживающий запросы на всех **4 ядрах Intel Xeon E3-1270**.

### 1. Расширение компилятора (системные вызовы сети и файлового I/O Linux x86-64)
Добавь в `sema.rs`, `codegen.rs` и `SPEC.md` следующие системные вызовы ядра Linux (все возвращают `i64` — дескриптор, длину или отрицательный `-errno`, сохраняя живые регистры пула перед `syscall`):
1. `(sys.read fd buf len)` — `(i64, ptr, i64) -> i64` → `syscall 0` (`rdi=fd, rsi=buf, rdx=len`).
2. `(sys.close fd)` — `(i64) -> i64` → `syscall 3` (`rdi=fd`).
3. `(sys.socket domain type protocol)` — `(i64, i64, i64) -> i64` → `syscall 41` (для IPv4 TCP: `AF_INET=2`, `SOCK_STREAM=1`, `protocol=0`).
4. `(sys.setsockopt fd level optname optval optlen)` — `(i64, i64, i64, ptr, i64) -> i64` → `syscall 54` (`r10=optval, r8=optlen`; нужно для `SOL_SOCKET=1`, `SO_REUSEADDR=2`, чтобы мгновенно перезапускать сервер без `TIME_WAIT`).
5. `(sys.bind fd addr addrlen)` — `(i64, ptr, i64) -> i64` → `syscall 49` (`addrlen=16` для `sockaddr_in`).
6. `(sys.listen fd backlog)` — `(i64, i64) -> i64` → `syscall 50` (`backlog=128`).
7. `(sys.accept fd addr addrlen_ptr)` — `(i64, ptr, ptr) -> i64` → `syscall 43` (можно передавать нулевые указатели через `(ptr.add base off)` или буферы `addr`/`addrlen`, возвращает `client_fd`).
8. *(Опционально)* `(store.u16 ptr off val)` и `(store.u32 ptr off val)` — упростят заполнение 16-байтной структуры `sockaddr_in` в памяти.
9. Добавь интеграционный тест в `tests/e2e_stage18.rs` (проверка создания сокета, `setsockopt`, `bind` на порт `0` с автовыбором порта ядром, `listen` и `close`) и убедись, что все 87+ тестов проходят.

### 2. Архитектура HTTP/1.1 сервера (`projects/http_server/http_server.sl`)
* **Сетевой слой и 4 рабочих потока:**
  * Сервер открывает TCP-сокет IPv4, включает `SO_REUSEADDR`, биндится на `0.0.0.0:8080` (`sin_family = 2`, `sin_port = 0x901F` (Big-Endian `8080`), `sin_addr = 0`, размер `16` байт) и вызывает `sys.listen(listen_fd, 128)`.
  * Печатает в `stdout`: `"SandyLang HTTP/1.1 server listening on http://0.0.0 (4 workers)\n"`.
  * Запускает **4 рабочих потока** (`thread.spawn`), у каждого свой 64-байтно выровненный буфер запроса/ответа (`64 КБ` на поток — *false sharing* исключён). Каждый воркер в бесконечном цикле принимает соединения через `sys.accept`, читает HTTP-запрос (`sys.read`), парсит метод и путь, формирует HTTP-ответ, отправляет его целиком через `sys.write` и закрывает соединение (`sys.close`).
* **Маршрутизация (3 осмысленных эндпоинта с реальными вычислениями на AVX/AES-NI/CRC32!):**
  * **`GET /`** — отдаёт `200 OK` (`Content-Type: text/html; charset=utf-8`) с красивой минималистичной HTML-страницей статуса сервера на Intel Xeon E3-1270 (с живым счётчиком обработанных запросов через `atomic.add_i64` и ссылками на API-эндпоинты).
  * **`GET /api/stats`** — отдаёт `200 OK` (`Content-Type: application/json`) с динамически сформированным в буфере JSON, содержащим:
    * общее число обслуженных HTTP-запросов (атомарный счётчик);
    * аппаратный хеш `SSE4.2 CRC32C` от строки запроса;
    * контрольное значение свежевычисленного векторного скалярного произведения `AVX dot(64)` (`192`).
  * **`GET /image.ppm`** — генерирует на лету средствами **AVX `vec8f`** градиентно-фрактальную картинку `512 × 512` (`786 432` байта RGB) прямо в буфер потока и отдаёт её с заголовком `200 OK` и `Content-Type: image/x-portable-pixmap`!
  * **Любой другой путь** — отдаёт `404 Not Found`.

### 3. Проверка и нагрузочный тест на Xeon E3-1270
1. Скомпилируй `projects/http_server/http_server.sl` в бинарник `http_server`.
2. Запусти сервер в фоне, проверь все маршруты через `curl -i http://127.0.0`, `curl -s http://127.0.0` и сохранение картинки `curl -s http://127.0.0 -o test_http.ppm`.
3. Прогони нагрузочный бенчмарк (через `wrk`, `ab`, `hey` или многопоточный скрипт на Python/curl с 10 000 HTTP-запросов в 16 потоков), замерь **RPS (requests per second)** вашего HTTP-сервера на SandyLang и останови тестовый сервер после замера.
