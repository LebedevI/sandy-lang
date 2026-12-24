//! Рантайм-хелперы x86-64 backend'а (этап 56): asm-шаблоны, которые
//! вставляются в `.asm` только если ими пользуется программа.

/// Рантайм: печать знакового i64 с переводом строки (значение в rdi).
/// Только caller-saved регистры, поэтому хелперу нечего сохранять.
/// Рантайм проверки границ (`--bounds-check`): `__rt_check_bounds` получает
/// эффективный адрес в `rdi` и размер доступа в `rsi` и ищет диапазон
/// `[addr, addr+bytes)` в двух таблицах: статической `__rt_bufs` (пары
/// «адрес, размер» из `alloc_aligned`, строковых литералов и двух слотов argv:
/// таблицы указателей и диапазона строк) и динамической `__rt_mmap_tbl`,
/// которую заполняет `sys.mmap` и чистит `sys.munmap`. Разделение
/// принципиально: слот «на вызов в исходнике» терял первое отображение при
/// повторном `mmap` в цикле (ложный PANIC) и продолжал считать снятое
/// отображение валидным (пропущенный use-after-unmap).
/// Нарушение — `[sandyc] PANIC: memory out-of-bounds access` в stderr и exit 101.
///
/// Хелпер сохраняет ВСЕ регистры, которые трогает (rdi/rsi — аргументы, rax,
/// rcx, rdx, r8–r11 — рабочие), поэтому вызывающая функция продолжает работать
/// с тем же состоянием пула. Векторные регистры хелпер не трогает вообще —
/// сохранять xmm/ymm не нужно, вычисления вызывающей функции не страдают.
pub(super) const RT_CHECK_BOUNDS_HEAD: &str = r#"
; ---- рантайм: проверка границ доступа к памяти ----
; rdi = адрес, rsi = размер доступа в байтах
__rt_check_bounds:
    push rdi
    push rsi
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    mov r8, rdi
    add r8, rsi                 ; конец диапазона
    jc .oob                     ; переполнение при сложении
    cmp r8, rdi
    jb .oob                     ; заворот адреса
    lea r9, [rel __rt_bufs]
    xor ecx, ecx                ; байтовое смещение в таблице (масштаб 16 не кодируется)
.next:
    cmp rcx, __rt_nbufs * 16
    jae .dyn
    mov rax, [r9 + rcx]         ; base
    mov rdx, [r9 + rcx + 8]     ; size
    cmp rdi, rax
    jb .advance
    add rax, rdx
    cmp r8, rax
    jbe .ok
.advance:
    add rcx, 16
    jmp .next
.dyn:
    mov r11, [rel __rt_mmap_seq]
.dretry:
    test r11, 1
    jz .dstart
    pause                       ; писатель обновляет таблицу — ждём чётный seq
    mov r11, [rel __rt_mmap_seq]
    jmp .dretry
.dstart:
    mov rdx, [rel __rt_nmmap]   ; сколько отображений зарегистрировано
    test rdx, rdx
    jz .dmiss
    lea r9, [rel __rt_mmap_tbl]
    xor ecx, ecx
.dnext:
    cmp rcx, rdx
    jae .dmiss
    mov rax, rcx
    shl rax, 4
    lea r10, [r9 + rax]
    mov rax, [r10]              ; base
    mov r10, [r10 + 8]          ; size
    cmp rdi, rax
    jb .dadvance
    add rax, r10
    cmp r8, rax
    jbe .dfound
.dadvance:
    inc rcx
    jmp .dnext
.dfound:
    cmp r11, [rel __rt_mmap_seq] ; совпадение валидно, только если seq не менялся
    jne .dreload
    test r11, 1
    jnz .dreload
    jmp .ok
.dmiss:
    cmp r11, [rel __rt_mmap_seq]
    jne .dreload
    jmp .oob
.dreload:
    mov r11, [rel __rt_mmap_seq]
    jmp .dretry
.oob:
    ; rsp+72 — адрес возврата (сайт guard), rsp+64 — адрес, rsp+56 — размер
    mov r8, [rsp + 72]
    mov rdi, [rsp + 64]
    mov rsi, [rsp + 56]
    jmp __rt_oob_report
.ok:
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rsi
    pop rdi
    ret

; rdi = адрес, rsi = размер, r8 = адрес возврата (0 — неизвестен).
; Печатает префикс и поля addr/size/site/tid, завершает процесс кодом 101.
; Вызывается только из ветки PANIC: сохранять регистры вызывающего не нужно.
__rt_oob_report:
    push r8
    push rsi
    push rdi
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_msg]
    mov edx, __rt_oob_msg_len
    syscall
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_addr_pre]
    mov edx, 8
    syscall
    mov rdi, [rsp]
    call __rt_oob_hex
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_size_pre]
    mov edx, 8
    syscall
    mov rdi, [rsp + 8]
    call __rt_oob_hex
    ; " site="
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_site_pre]
    mov edx, 6
    syscall
    ; поиск сайта по младшим 32 битам адреса возврата (запись 8 байт)
    mov eax, [rsp + 16]
    lea r9, [rel __rt_bc_sites]
    mov rcx, __rt_nbc_sites
.oob_scan:
    test rcx, rcx
    jz .oob_unknown
    cmp eax, [r9]
    je .oob_found
    add r9, 8
    dec rcx
    jmp .oob_scan
.oob_found:
    ; файл, ":", строка, ":", колонка (u16, десятичные)
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_bc_file]
    mov edx, __rt_bc_file_len
    syscall
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_colon]
    mov edx, 1
    syscall
    movzx edi, word [r9 + 4]
    call __rt_oob_dec
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_colon]
    mov edx, 1
    syscall
    movzx edi, word [r9 + 6]
    call __rt_oob_dec
    jmp .oob_tid
.oob_unknown:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_site_unk]
    mov edx, __rt_oob_site_unk_len
    syscall
.oob_tid:
    ; " tid=0x"
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_tid_pre]
    mov edx, 7
    syscall
    mov eax, 186
    syscall
    mov rdi, rax
    call __rt_oob_hex
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_nl]
    mov edx, 1
    syscall
    mov eax, 231
    mov edi, 101
    syscall

; rdi = значение; печатает 16 hex-цифр в stderr (r8/r9/r10 не трогает)
__rt_oob_hex:
    sub rsp, 16
    mov rax, rdi
    mov rcx, 16
.hloop:
    mov edx, eax
    and edx, 15
    cmp edx, 10
    jb .hdig
    add edx, 87
    jmp .hput
.hdig:
    add edx, 48
.hput:
    mov [rsp + rcx - 1], dl
    shr rax, 4
    dec rcx
    jnz .hloop
    mov eax, 1
    mov edi, 2
    mov rsi, rsp
    mov edx, 16
    syscall
    add rsp, 16
    ret

; rdi = значение; печатает десятичную запись без ведущих нулей (r9 не трогает)
__rt_oob_dec:
    sub rsp, 16
    mov rax, rdi
    mov r10, 10
    mov rcx, 16
.dloop:
    xor edx, edx
    div r10
    add dl, 48
    mov [rsp + rcx - 1], dl
    dec rcx
    test rax, rax
    jnz .dloop
    lea rsi, [rsp + rcx]
    mov edx, 16
    sub edx, ecx
    mov eax, 1
    mov edi, 2
    syscall
    add rsp, 16
    ret

; ---- рантайм: точная регистрация argv (--bounds-check) ----
; rdi = исходный rsp ядра: [rdi] = argc, [rdi+8] = argv[0], ...
; Заполняет два слота в __rt_bufs:
;   __rt_argv_slot      — таблица указателей [rsp0, rsp0 + 8*(argc+1));
;   __rt_argv_str_slot  — объединённый диапазон строк argv
;                         [min(argv[i]), max(argv[i] + strlen(argv[i]) + 1)).
; Фиксированного окна 128 КБ больше нет (A36-05): большие аргументы — законны,
; а чтение за концом последней строки — нарушение границ.
__rt_argv_register:
    mov rax, [rdi]              ; argc
    lea rcx, [rax + 1]
    shl rcx, 3
    mov [rel __rt_argv_slot], rdi
    mov [rel __rt_argv_slot + 8], rcx
    test rax, rax
    jz .arg_done                 ; argc == 0: строковый слот остаётся 0/0
    mov r8, -1                   ; минимум начала строк
    xor r9d, r9d                 ; максимум конца строк (с завершающим \0)
    lea r10, [rdi + 8]           ; &argv[0]
    mov rdx, rax                 ; счётчик аргументов
.arg_next:
    mov rsi, [r10]               ; argv[i]
    cmp rsi, r8
    jae .arg_min_ok
    mov r8, rsi
.arg_min_ok:
    mov rcx, rsi
.arg_strlen:
    cmp byte [rcx], 0
    je .arg_end_str
    inc rcx
    jmp .arg_strlen
.arg_end_str:
    inc rcx                      ; конец включает завершающий \0
    cmp rcx, r9
    jbe .arg_max_ok
    mov r9, rcx
.arg_max_ok:
    add r10, 8
    dec rdx
    jnz .arg_next
    mov rax, r9
    sub rax, r8                  ; размер = max_end - min_start
    mov [rel __rt_argv_str_slot], r8
    mov [rel __rt_argv_str_slot + 8], rax
.arg_done:
    ret
"#;

/// Рантайм таблицы отображений: регистрация успешного `sys.mmap` и снятие
/// записей при успешном `sys.munmap`. Записи плотные (0..__rt_nmmap-1), чтобы
/// проверка границ сканировала только живые; удаление — обмен с последней.
/// Переполнение (64 живых отображения без единого `munmap`) — честный PANIC,
/// а не тихая потеря регистрации.
pub(super) const RT_MMAP_TABLE: &str = r#"
; ---- рантайм: таблица отображений (sys.mmap / sys.munmap) ----
; Записи плотные (0..__rt_nmmap-1), удаление — обмен с последней.
; Каждому успешному sys.mmap выдаётся уникальный id (__rt_mmap_next_id),
; хранимый в параллельной таблице __rt_mmap_ids: sys.munmap запоминает id
; перед syscall (__rt_unmap_prepare) и после успеха удаляет именно свою
; запись (__rt_unmap_commit). Это закрывает ABA, когда ядро успевает выдать
; освобождённый адрес другому потоку до того, как первый уберёт запись.
; Писатели сериализованы спинлоком; seqlock-счётчик __rt_mmap_seq нечётный
; во время изменения и чётный в покое; читатель (__rt_check_bounds) сверяет
; seq до и после скана.
__rt_mmap_lock_acquire:
    mov rax, 1
.lk_spin:
    xchg [rel __rt_mmap_lock], rax
    test rax, rax
    jz .lk_got
    pause
    jmp .lk_spin
.lk_got:
    ret

__rt_mmap_lock_release:
    mov qword [rel __rt_mmap_lock], 0
    ret

; rdi = base, rsi = длина только что созданного отображения
__rt_mmap_track:
    push rdi
    push rsi
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    call __rt_mmap_lock_acquire
    inc qword [rel __rt_mmap_seq]
    mov rax, [rel __rt_nmmap]
    cmp rax, __rt_mmap_cap
    jae .full
    mov rcx, rax                ; индекс живой записи
    shl rax, 4
    lea r9, [rel __rt_mmap_tbl]
    add r9, rax
    lea r10, [rel __rt_mmap_ids]
    lea r10, [r10 + rcx*8]
    inc qword [rel __rt_mmap_next_id]
    mov rax, [rel __rt_mmap_next_id]
    mov [r9], rdi
    mov [r9 + 8], rsi
    mov [r10], rax
    inc qword [rel __rt_nmmap]
    inc qword [rel __rt_mmap_seq]
    call __rt_mmap_lock_release
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rsi
    pop rdi
    ret
.full:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_mmap_full_msg]
    mov edx, __rt_mmap_full_msg_len
    syscall
    mov eax, 231
    mov edi, 101
    syscall

; rdi = адрес, rsi = длина -> rax = id живой записи.
; Под --bounds-check снимать можно только диапазон, целиком лежащий в
; одном живом отображении; иначе PANIC 101. Сохраняет rdi/rsi и остальные
; регистры (кроме rax — возвращаемого id), чтобы аргументы syscall остались
; на месте.
__rt_unmap_prepare:
    push rdi
    push rsi
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    call __rt_mmap_lock_acquire
    mov r8, rdi
    add r8, rsi
    jc .full_oob
    cmp r8, rdi
    jb .full_oob
    xor ecx, ecx
.scan:
    mov rdx, [rel __rt_nmmap]
    cmp rcx, rdx
    jae .full_oob
    mov rax, rcx
    shl rax, 4
    lea r9, [rel __rt_mmap_tbl]
    add r9, rax
    mov r10, [r9]               ; base
    mov r11, [r9 + 8]           ; size
    cmp rdi, r10
    jb .next
    lea r11, [r10 + r11]
    cmp r8, r11
    jbe .found
.next:
    inc rcx
    jmp .scan
.found:
    mov rax, rcx
    shl rax, 3
    lea r9, [rel __rt_mmap_ids]
    add r9, rax
    mov rax, [r9]
    call __rt_mmap_lock_release
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rsi
    pop rdi
    ret
.full_oob:
    ; процесс завершается, блокировку снимать не нужно
    ; rsp+64 — адрес возврата, rsp+56 — адрес, rsp+48 — размер
    mov r8, [rsp + 64]
    mov rdi, [rsp + 56]
    mov rsi, [rsp + 48]
    jmp __rt_oob_report

; rdi = id записи, снятой успешным sys.munmap
__rt_unmap_commit:
    push rdi
    push rsi
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    call __rt_mmap_lock_acquire
    inc qword [rel __rt_mmap_seq]
    xor ecx, ecx
.scan:
    mov rdx, [rel __rt_nmmap]
    cmp rcx, rdx
    jae .done_locked
    mov rax, rcx
    shl rax, 3
    lea r9, [rel __rt_mmap_ids]
    add r9, rax
    cmp [r9], rdi
    je .found
    inc rcx
    jmp .scan
.found:
    dec rdx
    mov [rel __rt_nmmap], rdx
    ; база/размер: последняя запись на место найденной
    mov r8, rdx
    shl r8, 4
    lea r9, [rel __rt_mmap_tbl]
    add r9, r8
    mov rax, [r9]
    mov r10, [r9 + 8]
    mov r8, rcx
    shl r8, 4
    lea r11, [rel __rt_mmap_tbl]
    add r11, r8
    mov [r11], rax
    mov [r11 + 8], r10
    ; id: последняя на место найденной
    mov r8, rdx
    shl r8, 3
    lea r9, [rel __rt_mmap_ids]
    add r9, r8
    mov rax, [r9]
    mov r8, rcx
    shl r8, 3
    lea r11, [rel __rt_mmap_ids]
    add r11, r8
    mov [r11], rax
.done_locked:
    inc qword [rel __rt_mmap_seq]
    call __rt_mmap_lock_release
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rsi
    pop rdi
    ret
"#;

/// Рантайм: невыровненный атомарный доступ. 8-байтный `mov` атомарен на
/// x86-64 только при кратности 8 (иначе доступ может пересечь кэш-линию и
/// стать неатомарным, а `lock`-операция попадает в split-lock).
pub(super) const RT_ALIGN_FAIL: &str = r#"
; ---- рантайм: невыровненный атомарный доступ ----
__rt_align_fail:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_align_msg]
    mov edx, __rt_align_msg_len
    syscall
    mov eax, 231
    mov edi, 101
    syscall
"#;

/// Рантайм: индекс `sys.argv` вне `[0, argc)`.
pub(super) const RT_ARGV_FAIL: &str = r#"
; ---- рантайм: индекс argv за пределами argc ----
__rt_argv_fail:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_argv_msg]
    mov edx, __rt_argv_msg_len
    syscall
    mov eax, 231
    mov edi, 101
    syscall
"#;

/// Емкость динамической таблицы отображений (`sys.mmap` без `munmap`).
pub const MMAP_CAP: usize = 64;

pub(super) const RT_PRINT_I64: &str = r#"
; ---- рантайм: печать знакового i64 + '\n' (rdi = значение) ----
__rt_print_i64:
    sub rsp, 40
    mov rax, rdi
    lea rsi, [rsp+39]
    mov byte [rsi], 10
    xor r10d, r10d
    test rax, rax
    jns .digits
    mov r10d, 1
    neg rax
.digits:
    mov r9, 10
.loop:
    xor edx, edx
    div r9
    add dl, 48
    dec rsi
    mov [rsi], dl
    test rax, rax
    jnz .loop
    test r10d, r10d
    jz .write
    dec rsi
    mov byte [rsi], 45
.write:
    lea rdx, [rsp+40]
    sub rdx, rsi
    mov edi, 1
    mov eax, 1
    syscall
    add rsp, 40
    ret
"#;

/// Рантайм: печать 64-битного числа в hex с префиксом `0x` и '\n'.
pub(super) const RT_PRINT_HEX64: &str = r#"
; ---- рантайм: печать hex64 + '\n' (rdi = значение) ----
__rt_print_hex64:
    sub rsp, 24
    lea rsi, [rsp+23]
    mov byte [rsi], 10
    mov rax, rdi
    mov ecx, 16
.hexloop:
    mov rdx, rax
    and rdx, 15
    cmp dl, 10
    jb .dec
    add dl, 87
    jmp .store
.dec:
    add dl, 48
.store:
    dec rsi
    mov [rsi], dl
    shr rax, 4
    dec ecx
    jnz .hexloop
    dec rsi
    mov byte [rsi], 120
    dec rsi
    mov byte [rsi], 48
    lea rdx, [rsp+24]
    sub rdx, rsi
    mov edi, 1
    mov eax, 1
    syscall
    add rsp, 24
    ret
"#;

/// Рантайм: печать f64 с 15 знаками после запятой.
/// Алгоритм: знак по старшему биту, целая часть через cvttsd2si, дробная —
/// 15 раз (умножить на 10, взять цифру, вычесть её), затем один sys_write.
pub(super) const RT_PRINT_F64: &str = r#"
; ---- рантайм: печать f64 (15 знаков) + '\n' (xmm0 = значение) ----
__rt_print_f64:
    sub rsp, 64
    movq rax, xmm0
    mov r11, rax
    shr r11, 63
    btr rax, 63
    movq xmm0, rax
    cvttsd2si r9, xmm0
    cvtsi2sd xmm1, r9
    subsd xmm0, xmm1
    mov rax, 0x430C6BF526340000
    movq xmm3, rax
    mulsd xmm0, xmm3
    cvttsd2si r8, xmm0
    lea rsi, [rsp+63]
    mov byte [rsi], 10
    mov ecx, 15
.fracdigits:
    mov rax, r8
    xor edx, edx
    mov r10, 10
    div r10
    mov r8, rax
    add dl, 48
    dec rsi
    mov [rsi], dl
    dec ecx
    jnz .fracdigits
    dec rsi
    mov byte [rsi], 46
.intpart:
    mov rax, r9
    xor edx, edx
    mov r10, 10
    div r10
    mov r9, rax
    add dl, 48
    dec rsi
    mov [rsi], dl
    test r9, r9
    jnz .intpart
    test r11, r11
    jz .write
    dec rsi
    mov byte [rsi], 45
.write:
    lea rdx, [rsp+64]
    sub rdx, rsi
    mov edi, 1
    mov eax, 1
    syscall
    add rsp, 64
    ret
"#;
