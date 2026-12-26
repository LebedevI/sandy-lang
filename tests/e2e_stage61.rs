//! Этап 61, E61-02: регистровые пулы, ABI-ограничения и списки клобберов.
//!
//! Проверяет: `runtime.rs` не трогает callee-saved GPR (`rbx`, `r12`–`r15`);
//! фиксированные ограничения ABI согласованы с профилем цели и консервативной
//! моделью клобберов; `--dump-spec` (`spec_version` 5) экспортирует `registers`
//! из `TargetDescription::Registers` (`gpr_pool` 14, `vec_pool` 16, списки).

use std::path::PathBuf;
use std::process::Command;

use sandyc::backend::x86_64::abi;
use sandyc::spec;
use sandyc::target::{self, PhysReg, Registers};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|_| panic!("не прочитан {rel}"))
}

fn names(regs: &[PhysReg]) -> Vec<&'static str> {
    regs.iter().map(|reg| reg.name64).collect()
}

fn is_caller_saved(registers: Registers, name: &str) -> bool {
    registers.caller_saved.iter().any(|reg| reg.name64 == name)
}

#[test]
fn runtime_helpers_do_not_touch_callee_saved_registers() {
    let text = read("src/backend/x86_64/runtime.rs");
    // Запрещены callee-saved GPR во всех формах имени 64/32/16/8.
    const FORBIDDEN: &[&str] = &[
        "rbx", "ebx", "bx", "bl", "r12", "r12d", "r12w", "r12b", "r13", "r13d", "r13w", "r13b",
        "r14", "r14d", "r14w", "r14b", "r15", "r15d", "r15w", "r15b",
    ];
    let mut violations = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let lowered = line.to_lowercase();
        for token in lowered
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|token| !token.is_empty())
        {
            if FORBIDDEN.contains(&token) {
                violations.push(format!("runtime.rs:{}: `{token}`", number + 1));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "рантайм-хелпер задевает callee-saved регистр: {violations:#?}"
    );
    // Страж действительно читает asm-шаблоны хелперов.
    assert!(text.contains("__rt_check_bounds:"));
    assert!(text.contains("rdi"));
    assert!(text.contains("call __rt_"));
}

#[test]
fn abi_fixed_constraints_match_target_profile() {
    let registers = target::active().registers;
    let caller = names(registers.caller_saved);
    let callee = names(registers.callee_saved);
    let scratch = names(registers.scratch);

    // Call: integer args rdi,rsi,rdx,rcx,r8,r9; vector args xmm0–xmm7;
    // return rax/xmm0. Все они входят в caller-saved цели.
    assert_eq!(abi::ARG_REGS, ["rdi", "rsi", "rdx", "rcx", "r8", "r9"]);
    for arg in abi::ARG_REGS {
        assert!(caller.contains(&arg), "аргумент `{arg}` не caller-saved");
    }
    assert_eq!(
        abi::XMM_REGS,
        [
            "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7"
        ]
    );
    for arg in abi::XMM_REGS {
        assert!(
            target::VEC_CALLER_SAVED.contains(&arg),
            "`{arg}` не в пуле XMM"
        );
        assert!(!target::VEC_SCRATCH.contains(&arg));
    }
    assert_eq!(abi::INT_RETURN, "rax");
    assert_eq!(abi::VEC_RETURN, "xmm0");
    assert!(is_caller_saved(registers, abi::INT_RETURN));
    assert!(!scratch.contains(&abi::INT_RETURN));
    assert!(!target::VEC_SCRATCH.contains(&abi::VEC_RETURN));

    // idiv/div — пара rdx:rax; переменный сдвиг — cl (форма rcx).
    assert_eq!(abi::DIV_LOW, "rax");
    assert_eq!(abi::DIV_HIGH, "rdx");
    assert!(caller.contains(&abi::DIV_LOW) && caller.contains(&abi::DIV_HIGH));
    let rcx = registers
        .scratch
        .iter()
        .find(|reg| reg.name64 == "rcx")
        .expect("rcx в скретч-резерве");
    assert_eq!(abi::SHIFT_COUNT, rcx.name8);
    assert_eq!(abi::SHIFT_COUNT, "cl");

    // Атомики — без фиксированных регистров.
    assert!(abi::ATOMIC_FIXED_REGS.is_empty());

    // syscall: rdi,rsi,rdx,r10,r8,r9; возврат rax; клоббер rcx/r11.
    assert_eq!(
        abi::SYSCALL_ARG_REGS,
        ["rdi", "rsi", "rdx", "r10", "r8", "r9"]
    );
    for arg in abi::SYSCALL_ARG_REGS {
        assert!(
            caller.contains(&arg),
            "syscall-аргумент `{arg}` не caller-saved"
        );
    }
    assert_eq!(abi::SYSCALL_RETURN, "rax");
    assert_eq!(abi::SYSCALL_CLOBBERS, ["rcx", "r11"]);
    for clobber in abi::SYSCALL_CLOBBERS {
        assert!(
            scratch.contains(&clobber),
            "syscall clobber `{clobber}` не скретч"
        );
    }

    // thread.spawn (clone): rdi,rsi,rdx,r10,r8,rax; клоббер rcx/r11.
    assert_eq!(abi::SPAWN_REGS, ["rdi", "rsi", "rdx", "r10", "r8", "rax"]);
    for reg in abi::SPAWN_REGS {
        assert!(
            caller.contains(&reg),
            "clone-регистр `{reg}` не caller-saved"
        );
    }
    assert_eq!(abi::SPAWN_CLOBBERS, ["rcx", "r11"]);
    for clobber in abi::SPAWN_CLOBBERS {
        assert!(scratch.contains(&clobber));
    }

    // Консервативная модель: вызов/хелпер/guard/print.* затирает все
    // caller-saved GPR и все XMM/YMM; callee-saved не пересекается.
    assert_eq!(names(abi::CALL_GPR_CLOBBERS), caller);
    assert_eq!(abi::CALL_VEC_CLOBBERS, target::VEC_CALLER_SAVED);
    assert_eq!(abi::CALL_GPR_CLOBBERS.len(), 9);
    assert_eq!(abi::CALL_VEC_CLOBBERS.len(), 16);
    for reg in scratch {
        assert!(names(abi::CALL_GPR_CLOBBERS).contains(&reg));
    }
    for reg in callee {
        assert!(
            !names(abi::CALL_GPR_CLOBBERS).contains(&reg),
            "callee-saved `{reg}` не клобберится вызовом"
        );
    }
    // Скретч XMM тоже caller-saved и входит в консервативный клоббер вызова.
    assert!(abi::CALL_VEC_CLOBBERS.contains(&"xmm14"));
    assert!(abi::CALL_VEC_CLOBBERS.contains(&"xmm15"));
}

#[test]
fn dump_spec_registers_match_target_profile() {
    let out = Command::new(BIN)
        .current_dir(repo())
        .arg("--dump-spec")
        .output()
        .expect("sandyc не запустился");
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).expect("--dump-spec не UTF-8");
    assert!(
        text.starts_with("{\"spec_version\":5,\"report_schema_version\":3,"),
        "{}",
        &text[..80.min(text.len())]
    );
    // CLI-вывод = библиотечный dump() + завершающий перевод строки.
    let library = spec::dump();
    assert_eq!(text.trim_end(), library);

    let registers = target::active().registers;
    assert_eq!(registers.gpr_pool, 14);
    assert_eq!(registers.vec_pool, 16);
    assert_eq!(registers.allocatable_gpr(), 12);
    assert_eq!(registers.allocatable_vec(), 14);
    assert_eq!(names(registers.caller_saved).len(), 9);
    assert_eq!(names(registers.callee_saved).len(), 5);
    assert_eq!(names(registers.scratch), ["rcx", "r11"]);
    assert_eq!(registers.vec_scratch, ["xmm14", "xmm15"]);

    let expected_registers = concat!(
        "{\"gpr_pool\":14,\"vec_pool\":16,\"allocatable_gpr\":12,\"allocatable_vec\":14,",
        "\"caller_saved\":[\"rax\",\"rcx\",\"rdx\",\"rsi\",\"rdi\",\"r8\",\"r9\",\"r10\",\"r11\"],",
        "\"callee_saved\":[\"rbx\",\"r12\",\"r13\",\"r14\",\"r15\"],",
        "\"scratch\":[\"rcx\",\"r11\"],",
        "\"vec_scratch\":[\"xmm14\",\"xmm15\"]}"
    );
    assert_eq!(spec::registers_json(), expected_registers);
    assert!(
        text.ends_with(&format!(",\"registers\":{expected_registers}}}\n")),
        "registers не в конце манифеста: {}",
        &text[text.len().saturating_sub(400)..]
    );
}
