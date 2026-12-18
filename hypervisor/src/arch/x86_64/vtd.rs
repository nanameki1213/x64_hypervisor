//! VT-d（DMA リマッピング、#11）
//!
//! ACPI の DMAR からリマッピングユニット（DRHD）を列挙し、すべてのデバイスの DMA を
//! 管理 VM の EPT と同じ変換（HV のメモリを除いた恒等マップ）にする。
//!
//! - second-level のページテーブルは EPT をそのまま共有する（エントリの形式が互換）。
//!   EPT を変えれば DMA の変換も変わる
//! - root table と context table は全ユニットで 1 組を共有する。どのユニットでも、
//!   全バス・全デバイスの context entry を同じ内容（legacy モード、4 段、DID 1）にする。
//!   そのユニットの配下にないデバイスの entry は使われないだけなので、device scope は読まない
//! - レジスタの仕様は Intel VT-d の仕様書（Chapter 11）に従う

use acpi::{
    AcpiTableHeader, DRHD_INCLUDE_PCI_ALL, Dmar, DmarEntry, RootSystemDescriptionPointer, Xsdt,
    remove_root_table_entry,
};
use alloc::vec::Vec;
use console::println;
use core::ops::Range;

use super::vmx::alloc_zeroed_page;
use super::vmx::ept::Ept;
use crate::mm::PAGE_SIZE_4K;

/// リマッピングユニット（DRHD）
#[derive(Debug, Clone, Copy)]
pub struct RemappingUnit {
    /// レジスタ（MMIO）の物理アドレス
    pub register_base: u64,
    /// レジスタの大きさ（バイト）
    pub register_size: u64,
    pub segment: u16,
    /// 他の DRHD が受け持たないすべての PCI デバイスを受け持つ
    pub include_pci_all: bool,
}

impl RemappingUnit {
    /// レジスタの範囲（管理 VM から触れないよう、EPT でマップしない）
    pub fn register_range(&self) -> Range<u64> {
        self.register_base..self.register_base + self.register_size
    }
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
                size,
                segment,
                register_base,
            } => {
                let unit = RemappingUnit {
                    register_base,
                    register_size: PAGE_SIZE_4K << (size & 0xf),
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

/// レジスタのオフセット
mod reg {
    pub const CAP: usize = 0x08;
    pub const ECAP: usize = 0x10;
    pub const GCMD: usize = 0x18;
    pub const GSTS: usize = 0x1c;
    pub const RTADDR: usize = 0x20;
    pub const CCMD: usize = 0x28;
}

// CAP
const CAP_SAGAW_4LEVEL: u64 = 1 << 10; // SAGAW（bit 12:8）の bit 2: 48bit、4 段
const CAP_SLLPS_2M: u64 = 1 << 34;
const CAP_SLLPS_1G: u64 = 1 << 35;
// ECAP
const ECAP_COHERENT: u64 = 1 << 0;
// GCMD / GSTS
const GCMD_TE: u32 = 1 << 31;
const GCMD_SRTP: u32 = 1 << 30;
/// GSTS のうち、GCMD に書き戻してはいけない one-shot のコマンドのビット
const GSTS_ONE_SHOT: u32 = 0x96ff_ffff;
// CCMD
const CCMD_ICC: u64 = 1 << 63;
const CCMD_GLOBAL: u64 = 1 << 61;
// IOTLB レジスタ（ECAP.IRO が示す位置 + 8）
const IOTLB_IVT: u64 = 1 << 63;
const IOTLB_GLOBAL: u64 = 1 << 60;
const IOTLB_DRAIN: u64 = (1 << 49) | (1 << 48);

// context entry
const CONTEXT_PRESENT: u64 = 1 << 0;
/// 上位 64 ビット: AW = 2（48bit、4 段）
const CONTEXT_AW_4LEVEL: u64 = 2;
/// 上位 64 ビット: domain ID（全デバイスで同じドメイン = 管理 VM）
const CONTEXT_DOMAIN_ID: u64 = 1 << 8;

#[derive(Debug)]
#[allow(dead_code)] // フィールドは Debug でログに出す
pub enum VtdError {
    /// 4 段の second-level のページテーブルに対応していない
    No4LevelPaging,
    /// EPT が使う大きいページに対応していない（EPT を共有できない）
    LargePageMismatch,
    /// コマンドが完了しなかった
    Timeout(&'static str),
}

struct Registers(u64);

impl Registers {
    fn read32(&self, offset: usize) -> u32 {
        unsafe { ((self.0 as usize + offset) as *const u32).read_volatile() }
    }
    fn write32(&self, offset: usize, value: u32) {
        unsafe { ((self.0 as usize + offset) as *mut u32).write_volatile(value) }
    }
    fn read64(&self, offset: usize) -> u64 {
        unsafe { ((self.0 as usize + offset) as *const u64).read_volatile() }
    }
    fn write64(&self, offset: usize, value: u64) {
        unsafe { ((self.0 as usize + offset) as *mut u64).write_volatile(value) }
    }

    /// `done` が真になるまで待つ（実機では数マイクロ秒で終わる）
    fn wait(&self, what: &'static str, done: impl Fn(&Self) -> bool) -> Result<(), VtdError> {
        for _ in 0..10_000_000 {
            if done(self) {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(VtdError::Timeout(what))
    }

    /// GCMD にコマンドを 1 つ書く（他の有効なビットは保つ）
    fn global_command(&self, command: u32) {
        let status = self.read32(reg::GSTS) & GSTS_ONE_SHOT;
        self.write32(reg::GCMD, status | command);
    }
}

/// root table と、全バス分の context table を作る（全デバイスが `slptptr` で変換される）
fn build_tables(slptptr: u64) -> u64 {
    let root = alloc_zeroed_page();
    for bus in 0..256u64 {
        let context = alloc_zeroed_page();
        for devfn in 0..256u64 {
            let entry = (context + devfn * 16) as *mut u64;
            unsafe {
                // TT = 0: untranslated のリクエストを second-level で変換する
                entry.write(slptptr | CONTEXT_PRESENT);
                entry.add(1).write(CONTEXT_AW_4LEVEL | CONTEXT_DOMAIN_ID);
            }
        }
        unsafe { ((root + bus * 16) as *mut u64).write(context | 1) };
    }
    root
}

/// 全ユニットで DMA リマッピングを有効にする。second-level のページテーブルは `ept` を共有する
pub fn enable(units: &[RemappingUnit], ept: &Ept) -> Result<(), VtdError> {
    if units.is_empty() {
        return Ok(());
    }
    let (ept_2m, ept_1g) = ept.large_pages();
    for unit in units {
        let regs = Registers(unit.register_base);
        let cap = regs.read64(reg::CAP);
        if cap & CAP_SAGAW_4LEVEL == 0 {
            return Err(VtdError::No4LevelPaging);
        }
        if (ept_2m && cap & CAP_SLLPS_2M == 0) || (ept_1g && cap & CAP_SLLPS_1G == 0) {
            return Err(VtdError::LargePageMismatch);
        }
    }

    let root = build_tables(ept.pml4());
    for unit in units {
        let regs = Registers(unit.register_base);
        let ecap = regs.read64(reg::ECAP);
        if ecap & ECAP_COHERENT == 0 {
            // ページテーブルの読み出しが CPU のキャッシュと一貫しない。作った直後なので全体を書き戻す
            println!(
                "[vtd] warning: DRHD {:#x} is not coherent; EPT changes after boot may not be seen by DMA",
                unit.register_base
            );
            super::cpu::wbinvd();
        }

        // 変換を止めてから root table を差し替える（ファームウェアが有効にしていた場合）
        if regs.read32(reg::GSTS) & GCMD_TE != 0 {
            regs.write32(reg::GCMD, regs.read32(reg::GSTS) & GSTS_ONE_SHOT & !GCMD_TE);
            regs.wait("disable translation", |r| {
                r.read32(reg::GSTS) & GCMD_TE == 0
            })?;
        }
        regs.write64(reg::RTADDR, root);
        regs.global_command(GCMD_SRTP);
        regs.wait("set root table pointer", |r| {
            r.read32(reg::GSTS) & GCMD_SRTP != 0
        })?;

        regs.write64(reg::CCMD, CCMD_ICC | CCMD_GLOBAL);
        regs.wait("invalidate context cache", |r| {
            r.read64(reg::CCMD) & CCMD_ICC == 0
        })?;
        let iotlb = (((ecap >> 8) & 0x3ff) * 16 + 8) as usize;
        regs.write64(iotlb, IOTLB_IVT | IOTLB_GLOBAL | IOTLB_DRAIN);
        regs.wait("invalidate IOTLB", |r| r.read64(iotlb) & IOTLB_IVT == 0)?;

        regs.global_command(GCMD_TE);
        regs.wait("enable translation", |r| r.read32(reg::GSTS) & GCMD_TE != 0)?;
        println!(
            "[vtd] DRHD {:#x}: DMA remapping enabled (sharing the management VM's EPT)",
            unit.register_base
        );
    }
    place_dma_canary();
    Ok(())
}

/// DMA の保護を外から確かめるための値（起動テストの check_dma_blocked）
pub const DMA_CANARY_VALUE: u32 = 0x5afe_d00d;

/// HV のヒープに DMA_CANARY_VALUE で埋めたページを置き、アドレスをログに出す。
/// 管理 VM のデバイスがこのページを DMA で読めて値が一致したら、保護が効いていない
fn place_dma_canary() {
    let page = alloc_zeroed_page();
    let words = unsafe { core::slice::from_raw_parts_mut(page as *mut u32, 1024) };
    words.fill(DMA_CANARY_VALUE);
    println!(
        "[vtd] DMA canary at {:#x} (value {:#x})",
        page, DMA_CANARY_VALUE
    );
}

/// 管理 VM から DMAR を隠す。VT-d は HV が持つので、管理 VM の OS に IOMMU を設定させない。
/// XSDT と RSDT の両方から DMAR のエントリを取り除く（OS によってはどちらかしか見ない）
///
/// # Safety
/// `rsdp` と、それが指す XSDT / RSDT と DMAR が、書き込めるメモリ上にあること
pub unsafe fn hide_dmar(rsdp: &RootSystemDescriptionPointer, xsdt: &Xsdt) {
    let Some(dmar) = (unsafe { xsdt.find::<Dmar>() }) else {
        return;
    };
    let dmar = dmar as *const Dmar as u64;
    let xsdt_ptr = xsdt as *const Xsdt as *mut AcpiTableHeader;
    let in_xsdt = unsafe { remove_root_table_entry(xsdt_ptr, 8, dmar) };
    let rsdt = rsdp.rsdt_address as u64;
    let in_rsdt =
        rsdt != 0 && unsafe { remove_root_table_entry(rsdt as *mut AcpiTableHeader, 4, dmar) };
    println!(
        "[vtd] DMAR at {:#x} hidden from the management VM (removed from{}{})",
        dmar,
        if in_xsdt { " XSDT" } else { "" },
        if in_rsdt { " RSDT" } else { "" }
    );
}
