//! ゲストのメモリを読む
//!
//! ゲストの線形アドレスを、ゲストのページテーブルでゲスト物理アドレスに変換し、
//! さらに EPT でホスト物理アドレスに変換してから、HV の直接マップ経由で読む。
//! ページテーブルのエントリを読むときも EPT を通すので、ゲストが HV のメモリを指す
//! ページテーブルを作っても、HV のメモリは読まない（EPT でマップされていないため）。
//!
//! exit パスから呼ぶので、メモリ確保はしない。

use super::ept::Ept;
use super::vmcs::{self, field};
use crate::mm::DIRECT_MAP_END;

const PAGE_SIZE: u64 = 0x1000;
/// ページテーブルのエントリのうち物理アドレスのビット（51:12）
const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
const PRESENT: u64 = 1 << 0;
const LARGE_PAGE: u64 = 1 << 7;

const CR0_PG: u64 = 1 << 31;
const CR4_PAE: u64 = 1 << 5;
const CR4_LA57: u64 = 1 << 12;
const EFER_LMA: u64 = 1 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestMemError {
    /// 対応していないページングモード（32bit ページング、PAE、5 レベルページング）
    UnsupportedPagingMode,
    /// ゲストのページテーブルでマップされていない
    NotPresent { linear: u64 },
    /// EPT でマップされていない（HV のメモリなど）か、HV の直接マップの外
    Unmapped { gpa: u64 },
}

/// VM exit 時点のゲストのアドレス空間
pub struct GuestMemory<'a> {
    ept: &'a Ept,
    cr0: u64,
    cr3: u64,
    cr4: u64,
    efer: u64,
}

impl<'a> GuestMemory<'a> {
    /// 現在の VMCS のゲスト状態（CR0 / CR3 / CR4 / EFER）から作る
    pub fn current(ept: &'a Ept) -> Self {
        GuestMemory {
            ept,
            cr0: vmcs::read(field::GUEST_CR0),
            cr3: vmcs::read(field::GUEST_CR3),
            cr4: vmcs::read(field::GUEST_CR4),
            efer: vmcs::read(field::GUEST_IA32_EFER),
        }
    }

    /// 線形アドレスをゲスト物理アドレスに変換する
    pub fn translate(&self, linear: u64) -> Result<u64, GuestMemError> {
        if self.cr0 & CR0_PG == 0 {
            return Ok(linear);
        }
        if self.efer & EFER_LMA == 0 || self.cr4 & CR4_PAE == 0 || self.cr4 & CR4_LA57 != 0 {
            return Err(GuestMemError::UnsupportedPagingMode);
        }

        // 4 レベルページング: PML4（bit 47:39）→ PDPT（38:30）→ PD（29:21）→ PT（20:12）
        let mut table = self.cr3 & ADDR_MASK;
        for level in (1..=4u32).rev() {
            let shift = 12 + 9 * (level - 1);
            let index = (linear >> shift) & 0x1ff;
            let entry = self.read_u64_phys(table + index * 8)?;
            if entry & PRESENT == 0 {
                return Err(GuestMemError::NotPresent { linear });
            }
            // PDPT（1GiB）と PD（2MiB）では PS ビットで大きいページになる
            if level == 1 || (level <= 3 && entry & LARGE_PAGE != 0) {
                let page_mask = (1u64 << shift) - 1;
                return Ok((entry & ADDR_MASK & !page_mask) | (linear & page_mask));
            }
            table = entry & ADDR_MASK;
        }
        unreachable!()
    }

    /// 線形アドレス `linear` から `buf.len()` バイト読む（ページをまたいでもよい）
    pub fn read(&self, linear: u64, buf: &mut [u8]) -> Result<(), GuestMemError> {
        let mut done = 0;
        while done < buf.len() {
            let addr = linear.wrapping_add(done as u64);
            let in_page = (PAGE_SIZE - (addr % PAGE_SIZE)) as usize;
            let len = in_page.min(buf.len() - done);
            let host = self.host_address(self.translate(addr)?, len as u64)?;
            let src = host as *const u8;
            for (i, byte) in buf[done..done + len].iter_mut().enumerate() {
                *byte = unsafe { src.add(i).read_volatile() };
            }
            done += len;
        }
        Ok(())
    }

    /// ゲスト物理アドレスから 8 バイト読む（ページテーブルのエントリ用。8 バイト境界にあること）
    fn read_u64_phys(&self, gpa: u64) -> Result<u64, GuestMemError> {
        let host = self.host_address(gpa, 8)?;
        Ok(unsafe { (host as *const u64).read_volatile() })
    }

    /// ゲスト物理アドレスの `[gpa, gpa + len)`（同じページ内）を、HV から読めるアドレスに変換する
    fn host_address(&self, gpa: u64, len: u64) -> Result<u64, GuestMemError> {
        let host = self
            .ept
            .translate(gpa)
            .ok_or(GuestMemError::Unmapped { gpa })?;
        if host + len > DIRECT_MAP_END {
            return Err(GuestMemError::Unmapped { gpa });
        }
        Ok(host)
    }
}

/// ゲストの RIP の線形アドレス（CS のベース + RIP。64bit モードではベースは 0 として扱われる）
pub fn rip_linear() -> u64 {
    let rip = vmcs::read(field::GUEST_RIP);
    const AR_L: u64 = 1 << 13;
    if vmcs::read(field::GUEST_CS_AR_BYTES) & AR_L != 0 {
        rip
    } else {
        vmcs::read(field::GUEST_CS_BASE).wrapping_add(rip) & 0xffff_ffff
    }
}
