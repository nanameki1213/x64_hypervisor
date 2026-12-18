//! I/O ポートの捕捉
//!
//! I/O ポートは基本的に管理 VM に素通しにする。HV のログに使うシリアル（COM2）だけは
//! I/O ビットマップで捕捉し、ゲストには「デバイスがない」ように見せる
//! （読むと全ビット 1、書き込みは捨てる）。

use core::ops::RangeInclusive;

use console::println;
use spin::Once;

use super::alloc_zeroed_page;
use super::vcpu::GuestRegs;
use super::vmcs::{self, field};

/// ゲストから隠すポート（HV のログ用の 16550 のレジスタ 8 個）
const HIDDEN_PORTS: RangeInclusive<u16> = crate::HV_LOG_PORT..=crate::HV_LOG_PORT + 7;

/// I/O ビットマップ A（ポート 0x0000〜0x7fff）と B（0x8000〜0xffff）の物理アドレス。
/// 中身は全 vCPU で同じなので 1 組だけ作って共有する
pub fn bitmaps() -> (u64, u64) {
    static BITMAPS: Once<(u64, u64)> = Once::new();
    *BITMAPS.call_once(|| {
        let a = alloc_zeroed_page();
        let b = alloc_zeroed_page();
        for port in HIDDEN_PORTS {
            let (page, index) = if port < 0x8000 {
                (a, port)
            } else {
                (b, port - 0x8000)
            };
            unsafe { *((page + (index / 8) as u64) as *mut u8) |= 1 << (index % 8) };
        }
        (a, b)
    })
}

/// I/O 命令の exit。ビットマップで捕捉するのは隠したポートだけなので、すべて「デバイスなし」として扱う。
/// 処理できたら true を返す
pub fn handle(regs: &mut GuestRegs) -> bool {
    let qualification = vmcs::read(field::EXIT_QUALIFICATION);
    let size = (qualification & 0x7) + 1;
    let is_in = qualification & (1 << 3) != 0;
    let is_string = qualification & (1 << 4) != 0;
    let port = (qualification >> 16) as u16;

    if is_string {
        // 16550 のドライバは INS / OUTS を使わない。必要になったら対応する
        println!(
            "[vmx] string I/O to hidden port {:#x} is not supported",
            port
        );
        return false;
    }
    if is_in {
        // IN は AL / AX を書き換え、EAX のときは上位 32 ビットを 0 にする
        regs.rax = match size {
            1 => regs.rax | 0xff,
            2 => regs.rax | 0xffff,
            _ => 0xffff_ffff,
        };
    }
    true
}
