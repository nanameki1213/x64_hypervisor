//! Hypercall（docs/hypercall.md）
//!
//! 呼び出し元の CPL の確認と RIP を進めるのは exit::handle_vmcall が行う。

use hvabi::{error, nr};

use super::vcpu::GuestRegs;

/// RAX の hypercall 番号に応じて処理し、戻り値を RAX に入れる
pub fn dispatch(regs: &mut GuestRegs) {
    let result: i64 = match regs.rax {
        nr::GET_VERSION => hvabi::ABI_VERSION as i64,
        // 今は使える機能がない
        nr::GET_FEATURES => 0,
        _ => error::ENOSYS,
    };
    regs.rax = result as u64;
}
