//! VT-d（DMA リマッピング、#11）
//!
//! ACPI の DMAR からリマッピングユニット（DRHD）を列挙する。
//! 有効化（HV のメモリを除いた恒等マップを全デバイスに設定する）は今後の変更で行う。

use acpi::{DRHD_INCLUDE_PCI_ALL, Dmar, DmarEntry, Xsdt};
use alloc::vec::Vec;
use console::println;

/// リマッピングユニット（DRHD）
#[derive(Debug, Clone, Copy)]
pub struct RemappingUnit {
    /// レジスタ（MMIO）の物理アドレス
    pub register_base: u64,
    pub segment: u16,
    /// 他の DRHD が受け持たないすべての PCI デバイスを受け持つ
    pub include_pci_all: bool,
}

/// DMAR からリマッピングユニットを列挙し、ログに出す。DMAR がなければ空
///
/// # Safety
/// XSDT のエントリが、読めるメモリ上の ACPI テーブルを指していること
pub unsafe fn discover(xsdt: &Xsdt) -> Vec<RemappingUnit> {
    let Some(dmar) = (unsafe { xsdt.find::<Dmar>() }) else {
        println!("[vtd] no DMAR table (VT-d is not available)");
        return Vec::new();
    };
    println!(
        "[vtd] DMAR: host address width {} bits",
        dmar.host_address_width as u32 + 1
    );
    let mut units = Vec::new();
    for entry in dmar.entries() {
        match entry {
            DmarEntry::Drhd {
                flags,
                segment,
                register_base,
            } => {
                let unit = RemappingUnit {
                    register_base,
                    segment,
                    include_pci_all: flags & DRHD_INCLUDE_PCI_ALL != 0,
                };
                println!(
                    "[vtd] DRHD: registers {:#x}, segment {}{}",
                    unit.register_base,
                    unit.segment,
                    if unit.include_pci_all {
                        ", all PCI devices"
                    } else {
                        ""
                    }
                );
                units.push(unit);
            }
            DmarEntry::Rmrr {
                segment,
                base,
                limit,
            } => {
                println!("[vtd] RMRR: {:#x}-{:#x}, segment {}", base, limit, segment);
            }
            DmarEntry::Other { .. } => {}
        }
    }
    units
}
