; Сгенерировано компилятором SandyLang
; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)
; Синтаксис: NASM, System V AMD64 ABI

default rel
global _start

section .text

; ---- функция _start ----
_start:
    ; пролог: кадр стека
    push rbp
    mov rbp, rsp
    sub rsp, 16
    ; (let x ...)
    mov rax, 40
    mov [rbp-8], rax
    ; (let y ...)
    ; (i64.add ...)
    mov rax, [rbp-8]
    push rax
    mov rax, 2
    pop rcx
    add rcx, rax
    mov rax, rcx
    mov [rbp-16], rax
    ; (sys.exit code) -> syscall 60
    mov rax, [rbp-16]
    mov rdi, rax
    mov eax, 60
    syscall

section .note.GNU-stack noalloc noexec nowrite progbits
