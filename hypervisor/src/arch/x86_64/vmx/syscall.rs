//! syscall フック（方式 (i)、#13）
//!
//! ゲストの EFER.SCE を実際のレジスタでは常に 0 にしておくと、`syscall` と `sysret` が #UD になる。
//! exception bitmap で #UD を捕捉し、RIP の命令が `syscall` / `sysret` ならエミュレートする。
//! ゲストには、自分が書いた EFER.SCE の値を見せる（EFER の読み書きは MSR ビットマップで捕捉する）。
//!
//! `syscall` / `sysret` の動作は SDM Vol. 2 の SYSCALL / SYSRET の Operation に従う。
//! Intel の CPU では、どちらも 64bit モード以外では #UD になる。

use super::exit::{ExitAction, inject_hw_exception, skip_instruction};
use super::guest_mem::{self, GuestMemory};
use super::vcpu::Vcpu;
use super::vmcs::{self, field};
use console::println;

use crate::arch::x86_64::{cpu, smp};
use crate::config;

pub const EFER_SCE: u64 = 1 << 0;
const EFER_LME: u64 = 1 << 8;
const EFER_LMA: u64 = 1 << 10;
const EFER_NXE: u64 = 1 << 11;
/// ゲストが書いてよい EFER のビット
const EFER_WRITABLE: u64 = EFER_SCE | EFER_LME | EFER_LMA | EFER_NXE;

const IA32_STAR: u32 = 0xc000_0081;
const IA32_LSTAR: u32 = 0xc000_0082;
const IA32_FMASK: u32 = 0xc000_0084;

const RFLAGS_RESERVED: u64 = 1 << 1;
const RFLAGS_RF: u64 = 1 << 16;
/// SYSRET が R11 から RFLAGS に戻すビット
const SYSRET_RFLAGS_MASK: u64 = 0x3c_7fd7;

// syscall / sysret 後のセグメントの access rights（VMCS の形式）
const AR_CODE64_DPL0: u64 = 0xa09b;
const AR_DATA_DPL0: u64 = 0xc093;
const AR_CODE64_DPL3: u64 = 0xa0fb;
const AR_CODE32_DPL3: u64 = 0xc0fb;
const AR_DATA_DPL3: u64 = 0xc0f3;
const AR_L: u64 = 1 << 13;

const VECTOR_UD: u8 = 6;
const VECTOR_GP: u8 = 13;

/// ゲストの EFER を設定する。SCE はシャドウに持ち、実際の EFER では 0 にする
pub fn set_guest_efer(vcpu: &mut Vcpu, value: u64) {
    vcpu.guest_efer_sce = value & EFER_SCE != 0;
    vmcs::write(field::GUEST_IA32_EFER, value & !EFER_SCE);
}

/// ゲストに見せる EFER
fn guest_efer(vcpu: &Vcpu) -> u64 {
    let efer = vmcs::read(field::GUEST_IA32_EFER);
    if vcpu.guest_efer_sce {
        efer | EFER_SCE
    } else {
        efer
    }
}

pub fn handle_rdmsr_efer(vcpu: &mut Vcpu) -> ExitAction {
    let value = guest_efer(vcpu);
    vcpu.regs.rax = value & 0xffff_ffff;
    vcpu.regs.rdx = value >> 32;
    skip_instruction();
    ExitAction::Resume
}

pub fn handle_wrmsr_efer(vcpu: &mut Vcpu) -> ExitAction {
    let value = (vcpu.regs.rdx << 32) | (vcpu.regs.rax & 0xffff_ffff);
    if value & !EFER_WRITABLE != 0 {
        inject_hw_exception(VECTOR_GP, Some(0));
        return ExitAction::Resume;
    }
    // LMA は CR0.PG に合わせて CPU が決めるビットなので、書き込みでは変えない
    let current = vmcs::read(field::GUEST_IA32_EFER);
    set_guest_efer(vcpu, (value & !EFER_LMA) | (current & EFER_LMA));
    skip_instruction();
    ExitAction::Resume
}

/// RIP の命令の種類
enum Instruction {
    Syscall,
    /// `sysret`（REX.W があれば 64bit のユーザに戻る）
    Sysret {
        rex_w: bool,
    },
    Other,
}

fn decode_at_rip(vcpu: &Vcpu) -> Instruction {
    let ept = vcpu.ept.lock();
    let memory = GuestMemory::current(&ept);
    let rip = guest_mem::rip_linear();
    // ページ末尾の 2 バイト命令で次のページを読みに行かないよう、必要な分だけ読む
    let mut head = [0u8; 2];
    if memory.read(rip, &mut head).is_err() {
        return Instruction::Other;
    }
    match head {
        [0x0f, 0x05] => Instruction::Syscall,
        [0x0f, 0x07] => Instruction::Sysret { rex_w: false },
        [rex @ 0x40..=0x4f, 0x0f] => {
            let mut third = [0u8; 1];
            match memory.read(rip.wrapping_add(2), &mut third) {
                Ok(()) if third[0] == 0x07 => Instruction::Sysret {
                    rex_w: rex & 0x08 != 0,
                },
                _ => Instruction::Other,
            }
        }
        _ => Instruction::Other,
    }
}

/// #UD の exit。`syscall` / `sysret` ならエミュレートし、それ以外はゲストに #UD を戻す
pub fn handle_ud(vcpu: &mut Vcpu) -> ExitAction {
    let in_64bit_mode = vmcs::read(field::GUEST_CS_AR_BYTES) & AR_L != 0;
    if !vcpu.guest_efer_sce || !in_64bit_mode {
        // 実機でも #UD になる場合
        inject_hw_exception(VECTOR_UD, None);
        return ExitAction::Resume;
    }
    match decode_at_rip(vcpu) {
        Instruction::Syscall => emulate_syscall(vcpu),
        Instruction::Sysret { rex_w } => emulate_sysret(vcpu, rex_w),
        // Linux の BUG / WARN の ud2 など
        Instruction::Other => inject_hw_exception(VECTOR_UD, None),
    }
    ExitAction::Resume
}

fn set_segment(selector_field: u64, selector: u64, access_rights: u64) {
    // CS と SS で、selector / base / limit / AR のフィールドは同じ間隔で並んでいる
    let offset = selector_field - field::GUEST_ES_SELECTOR;
    vmcs::write(selector_field, selector);
    vmcs::write(field::GUEST_ES_BASE + offset, 0);
    vmcs::write(field::GUEST_ES_LIMIT + offset, 0xffff_ffff);
    vmcs::write(field::GUEST_ES_AR_BYTES + offset, access_rights);
}

/// syscall を HV のログに出す（`hypervisor.cfg` の `syscall_log` / `syscall_filter`）。
/// 引数は Linux の x86_64 の syscall ABI の順（RDI, RSI, RDX, R10, R8, R9）
fn log_syscall(vcpu: &Vcpu) {
    let config = config::get();
    let regs = &vcpu.regs;
    if !config.syscall_log || !config.syscall_selected(regs.rax) {
        return;
    }
    println!(
        "[syscall] cpu={} cr3={:#x} nr={} args=[{:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x}]",
        smp::current_apic_id(),
        vmcs::read(field::GUEST_CR3),
        regs.rax,
        regs.rdi,
        regs.rsi,
        regs.rdx,
        regs.r10,
        regs.r8,
        regs.r9
    );
}

fn emulate_syscall(vcpu: &mut Vcpu) {
    const SYSCALL_LEN: u64 = 2;
    log_syscall(vcpu);
    let rip = vmcs::read(field::GUEST_RIP);
    let rflags = vmcs::read(field::GUEST_RFLAGS);
    let star = cpu::rdmsr(IA32_STAR);

    vcpu.regs.rcx = rip + SYSCALL_LEN;
    vcpu.regs.r11 = rflags & !RFLAGS_RF;
    vmcs::write(field::GUEST_RIP, cpu::rdmsr(IA32_LSTAR));
    vmcs::write(
        field::GUEST_RFLAGS,
        (rflags & !cpu::rdmsr(IA32_FMASK) & !RFLAGS_RF) | RFLAGS_RESERVED,
    );
    let kernel_cs = (star >> 32) & 0xffff;
    set_segment(field::GUEST_CS_SELECTOR, kernel_cs & 0xfffc, AR_CODE64_DPL0);
    set_segment(field::GUEST_SS_SELECTOR, kernel_cs + 8, AR_DATA_DPL0);
}

fn emulate_sysret(vcpu: &mut Vcpu, rex_w: bool) {
    let cpl = (vmcs::read(field::GUEST_SS_AR_BYTES) >> 5) & 3;
    let rcx = vcpu.regs.rcx;
    let canonical = ((rcx as i64) << 16 >> 16) as u64 == rcx;
    if cpl != 0 || (rex_w && !canonical) {
        inject_hw_exception(VECTOR_GP, Some(0));
        return;
    }
    let user_base = (cpu::rdmsr(IA32_STAR) >> 48) & 0xffff;
    if rex_w {
        vmcs::write(field::GUEST_RIP, rcx);
        set_segment(
            field::GUEST_CS_SELECTOR,
            (user_base + 16) | 3,
            AR_CODE64_DPL3,
        );
    } else {
        vmcs::write(field::GUEST_RIP, rcx & 0xffff_ffff);
        set_segment(field::GUEST_CS_SELECTOR, user_base | 3, AR_CODE32_DPL3);
    }
    set_segment(field::GUEST_SS_SELECTOR, (user_base + 8) | 3, AR_DATA_DPL3);
    vmcs::write(
        field::GUEST_RFLAGS,
        (vcpu.regs.r11 & SYSRET_RFLAGS_MASK) | RFLAGS_RESERVED,
    );
}
