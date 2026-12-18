#![no_std]

#[derive(Debug)]
#[repr(packed)]
#[repr(C)]
pub struct RootSystemDescriptionPointer {
    pub signature: [u8; 8],
    pub checksum: u8,
    pub oemid: [u8; 6],
    pub revision: u8,
    pub rsdt_address: u32,
    pub length: u32,
    pub xsdt_address: u64,
    pub extended_checksum: u8,
    pub reserved: [u8; 3],
}

/// # Safety
///
/// `rsdp_ptr` must point to a valid, readable RSDP structure.
pub unsafe fn root_system_description_pointer_verification(
    rsdp_ptr: *const RootSystemDescriptionPointer,
) -> bool {
    let rsdp = unsafe { &*rsdp_ptr };

    let is_correct_signature = rsdp.signature[0] == b'R'
        && rsdp.signature[1] == b'S'
        && rsdp.signature[2] == b'D'
        && rsdp.signature[3] == b' '
        && rsdp.signature[4] == b'P'
        && rsdp.signature[5] == b'T'
        && rsdp.signature[6] == b'R'
        && rsdp.signature[7] == b' ';
    if !is_correct_signature {
        return false;
    }

    let mut sum = 0;
    let mut byte = rsdp_ptr as *const u8;
    while byte < &raw const (rsdp.length) as *mut u8 {
        unsafe {
            sum += *byte as usize;
            byte = byte.add(1);
        }
    }

    if sum & 0xff != 0 {
        return false;
    }

    if rsdp.revision >= 2 {
        let rsdp_bytes =
            unsafe { core::slice::from_raw_parts(rsdp_ptr as *const u8, rsdp.length as usize) };
        let mut sum = 0;
        for byte in rsdp_bytes {
            sum += *byte as usize;
        }

        if sum & 0xff != 0 {
            return false;
        }
    }

    true
}

#[repr(packed)]
#[repr(C)]
pub struct AcpiTableHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub oem_table_id: [u8; 8],
    pub oem_revision: u32,
    pub asl_compiler_id: [u8; 4],
    pub asl_compiler_revision: u32,
}

pub trait AcpiTable {
    const SIGNATURE: &'static str;
    fn header(&self) -> &AcpiTableHeader;
}

#[repr(packed)]
#[repr(C)]
pub struct Xsdt {
    pub header: AcpiTableHeader,
    pub entry: *const u64,
}

impl AcpiTable for Xsdt {
    const SIGNATURE: &'static str = "XSDT";
    fn header(&self) -> &AcpiTableHeader {
        &self.header
    }
}

#[repr(packed)]
#[repr(C)]
pub struct Fadt {
    pub header: AcpiTableHeader,
    pub firmware_ctrl: u32,
    pub dsdt: u32,
    // ignore under this field
}

impl AcpiTable for Fadt {
    const SIGNATURE: &'static str = "FACP";
    fn header(&self) -> &AcpiTableHeader {
        &self.header
    }
}

impl Fadt {
    fn read_u32(&self, offset: usize) -> Option<u32> {
        if offset + 4 > self.header.length as usize {
            return None;
        }
        let base = self as *const Fadt as *const u8;
        Some(unsafe { core::ptr::read_unaligned(base.add(offset) as *const u32) })
    }

    /// ACPI PM タイマ（3.579545MHz）の I/O ポートと、カウンタが 32 ビットかどうか。なければ None
    pub fn pm_timer(&self) -> Option<(u16, bool)> {
        const PM_TMR_BLK: usize = 76;
        const FLAGS: usize = 112;
        const TMR_VAL_EXT: u32 = 1 << 8;
        let port = self
            .read_u32(PM_TMR_BLK)
            .filter(|&p| p != 0 && p <= 0xffff)?;
        let ext = self.read_u32(FLAGS).is_some_and(|f| f & TMR_VAL_EXT != 0);
        Some((port as u16, ext))
    }
}

#[repr(packed)]
#[repr(C)]
pub struct Dsdt {
    pub header: AcpiTableHeader,
}

impl AcpiTable for Dsdt {
    const SIGNATURE: &'static str = "DSDT";
    fn header(&self) -> &AcpiTableHeader {
        &self.header
    }
}

pub fn is_valid_signature<T: AcpiTable>(table: &T) -> bool {
    let header = table.header();

    let signature = T::SIGNATURE.as_bytes();
    if header.signature == signature {
        return true;
    }

    false
}

pub fn calclate_checksum<T: AcpiTable>(table: &T) -> bool {
    let header = table.header();

    let header_bytes = unsafe {
        core::slice::from_raw_parts(
            header as *const AcpiTableHeader as *const u8,
            header.length as usize,
        )
    };

    let mut sum: u8 = 0;
    for &byte in header_bytes {
        sum = sum.wrapping_add(byte);
    }

    if sum != 0 {
        return false;
    }

    true
}

impl Xsdt {
    /// XSDT が指すテーブルの物理アドレス（エントリは 8 バイトだが、8 バイト境界にあるとは限らない）
    pub fn entries(&self) -> impl Iterator<Item = u64> + '_ {
        let base = &self.header as *const AcpiTableHeader as *const u8;
        let header_size = core::mem::size_of::<AcpiTableHeader>();
        let count = (self.header.length as usize).saturating_sub(header_size) / 8;
        (0..count).map(move |i| unsafe {
            core::ptr::read_unaligned(base.add(header_size + i * 8) as *const u64)
        })
    }

    /// シグネチャが `T::SIGNATURE` で、チェックサムが正しい最初のテーブル
    ///
    /// # Safety
    /// XSDT のエントリが、読めるメモリ上の ACPI テーブルを指していること
    pub unsafe fn find<T: AcpiTable>(&self) -> Option<&T> {
        self.entries()
            .map(|addr| unsafe { &*(addr as *const T) })
            .find(|t| is_valid_signature(*t) && calclate_checksum(*t))
    }
}

/// MADT（Multiple APIC Description Table）。ヘッダの後ろに可変長のエントリが続く
#[repr(packed)]
#[repr(C)]
pub struct Madt {
    pub header: AcpiTableHeader,
    pub local_apic_address: u32,
    pub flags: u32,
}

impl AcpiTable for Madt {
    const SIGNATURE: &'static str = "APIC";
    fn header(&self) -> &AcpiTableHeader {
        &self.header
    }
}

/// MADT のエントリのうち、HV が使うもの
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MadtEntry {
    /// Processor Local APIC（type 0）
    LocalApic { uid: u8, apic_id: u8, flags: u32 },
    /// Processor Local x2APIC（type 9）
    LocalX2Apic {
        uid: u32,
        x2apic_id: u32,
        flags: u32,
    },
    /// それ以外（I/O APIC など）
    Other { entry_type: u8 },
}

/// Local APIC / x2APIC の flags
pub const MADT_LAPIC_ENABLED: u32 = 1 << 0;
pub const MADT_LAPIC_ONLINE_CAPABLE: u32 = 1 << 1;

impl Madt {
    pub fn entries(&self) -> impl Iterator<Item = MadtEntry> + '_ {
        let base = self as *const Madt as *const u8;
        let end = self.header.length as usize;
        let mut offset = core::mem::size_of::<Madt>();
        core::iter::from_fn(move || {
            if offset + 2 > end {
                return None;
            }
            let read = |o: usize| unsafe { *base.add(offset + o) };
            let read_u32 =
                |o: usize| unsafe { core::ptr::read_unaligned(base.add(offset + o) as *const u32) };
            let (entry_type, len) = (read(0), read(1) as usize);
            if len < 2 || offset + len > end {
                return None;
            }
            let entry = match (entry_type, len) {
                (0, 8) => MadtEntry::LocalApic {
                    uid: read(2),
                    apic_id: read(3),
                    flags: read_u32(4),
                },
                (9, 16) => MadtEntry::LocalX2Apic {
                    x2apic_id: read_u32(4),
                    flags: read_u32(8),
                    uid: read_u32(12),
                },
                _ => MadtEntry::Other { entry_type },
            };
            offset += len;
            Some(entry)
        })
    }

    /// 使える（有効か、online capable な）CPU の APIC ID
    pub fn apic_ids(&self) -> impl Iterator<Item = u32> + '_ {
        let usable = |flags: u32| flags & (MADT_LAPIC_ENABLED | MADT_LAPIC_ONLINE_CAPABLE) != 0;
        self.entries().filter_map(move |e| match e {
            MadtEntry::LocalApic { apic_id, flags, .. } if usable(flags) => Some(apic_id as u32),
            MadtEntry::LocalX2Apic {
                x2apic_id, flags, ..
            } if usable(flags) => Some(x2apic_id),
            _ => None,
        })
    }
}

/// DMAR（DMA Remapping Reporting Table、VT-d）。ヘッダの後ろに可変長の remapping structure が続く
#[repr(packed)]
#[repr(C)]
pub struct Dmar {
    pub header: AcpiTableHeader,
    /// DMA で使える物理アドレスの幅 - 1
    pub host_address_width: u8,
    pub flags: u8,
    pub reserved: [u8; 10],
}

impl AcpiTable for Dmar {
    const SIGNATURE: &'static str = "DMAR";
    fn header(&self) -> &AcpiTableHeader {
        &self.header
    }
}

/// DMAR の remapping structure のうち、HV が使うもの（device scope は今のところ読まない）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmarEntry {
    /// DMA Remapping Hardware Unit Definition（type 0）: リマッピングユニット 1 つ
    Drhd {
        flags: u8,
        /// レジスタの大きさ（bit 3:0 = N で 2^N ページ。古い DMAR では 0 = 1 ページ）
        size: u8,
        segment: u16,
        /// レジスタ（MMIO）の物理アドレス
        register_base: u64,
    },
    /// Reserved Memory Region Reporting（type 1）: BIOS が DMA に使う領域。`limit` は末尾を含む
    Rmrr { segment: u16, base: u64, limit: u64 },
    /// それ以外（ATSR、RHSA など）
    Other { entry_type: u16 },
}

/// DRHD の flags: セグメントのうち、他の DRHD の device scope にないすべての PCI デバイスを受け持つ
pub const DRHD_INCLUDE_PCI_ALL: u8 = 1 << 0;

impl Dmar {
    pub fn entries(&self) -> impl Iterator<Item = DmarEntry> + '_ {
        let base = self as *const Dmar as *const u8;
        let end = self.header.length as usize;
        let mut offset = core::mem::size_of::<Dmar>();
        core::iter::from_fn(move || {
            if offset + 4 > end {
                return None;
            }
            let read_u8 = |o: usize| unsafe { *base.add(offset + o) };
            let read_u16 =
                |o: usize| unsafe { core::ptr::read_unaligned(base.add(offset + o) as *const u16) };
            let read_u64 =
                |o: usize| unsafe { core::ptr::read_unaligned(base.add(offset + o) as *const u64) };
            let (entry_type, len) = (read_u16(0), read_u16(2) as usize);
            if len < 4 || offset + len > end {
                return None;
            }
            let entry = match entry_type {
                0 if len >= 16 => DmarEntry::Drhd {
                    flags: read_u8(4),
                    size: read_u8(5),
                    segment: read_u16(6),
                    register_base: read_u64(8),
                },
                1 if len >= 24 => DmarEntry::Rmrr {
                    segment: read_u16(6),
                    base: read_u64(8),
                    limit: read_u64(16),
                },
                _ => DmarEntry::Other { entry_type },
            };
            offset += len;
            Some(entry)
        })
    }
}

/// テーブルのチェックサムを、全バイトの和が 0 になるように設定し直す
///
/// # Safety
/// `header` が書き込めるメモリ上の ACPI テーブルを指していること
pub unsafe fn update_checksum(header: *mut AcpiTableHeader) {
    unsafe {
        (*header).checksum = 0;
        let bytes = core::slice::from_raw_parts(header as *const u8, (*header).length as usize);
        let sum = bytes.iter().fold(0u8, |sum, &b| sum.wrapping_add(b));
        (*header).checksum = 0u8.wrapping_sub(sum);
    }
}

/// RSDT（エントリ 4 バイト）か XSDT（8 バイト）から、`target` を指すエントリを取り除き、
/// 長さとチェックサムを直す。取り除いたら true
///
/// # Safety
/// `root` が書き込めるメモリ上の RSDT / XSDT を指していること
pub unsafe fn remove_root_table_entry(
    root: *mut AcpiTableHeader,
    entry_size: usize,
    target: u64,
) -> bool {
    unsafe {
        let base = root as *mut u8;
        let header_size = core::mem::size_of::<AcpiTableHeader>();
        let count = ((*root).length as usize).saturating_sub(header_size) / entry_size;
        let entry = |i: usize| {
            let p = base.add(header_size + i * entry_size);
            match entry_size {
                4 => core::ptr::read_unaligned(p as *const u32) as u64,
                _ => core::ptr::read_unaligned(p as *const u64),
            }
        };
        let Some(index) = (0..count).find(|&i| entry(i) == target) else {
            return false;
        };
        // 後ろのエントリを詰める
        let at = base.add(header_size + index * entry_size);
        core::ptr::copy(at.add(entry_size), at, (count - index - 1) * entry_size);
        (*root).length -= entry_size as u32;
        update_checksum(root);
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// ヘッダ（36 バイト）に `body` を続けたテーブルを作り、チェックサムを合わせる
    fn table(signature: &[u8; 4], body: &[u8]) -> Vec<u64> {
        let len = core::mem::size_of::<AcpiTableHeader>() + body.len();
        // テーブルの構造体へキャストするので 8 バイト境界に置く
        let mut buf = std::vec![0u64; len.div_ceil(8)];
        let bytes = unsafe { core::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, len) };
        bytes[0..4].copy_from_slice(signature);
        bytes[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        bytes[36..].copy_from_slice(body);
        unsafe { update_checksum(buf.as_mut_ptr() as *mut AcpiTableHeader) };
        buf
    }

    fn header(buf: &[u64]) -> &AcpiTableHeader {
        unsafe { &*(buf.as_ptr() as *const AcpiTableHeader) }
    }

    #[test]
    fn update_checksum_makes_the_sum_zero() {
        let buf = table(b"TEST", &[1, 2, 3, 250]);
        let h = header(&buf);
        let bytes =
            unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, h.length as usize) };
        assert_eq!(bytes.iter().fold(0u8, |s, &b| s.wrapping_add(b)), 0);
    }

    #[test]
    fn madt_entries_and_apic_ids() {
        let mut body = Vec::new();
        body.extend_from_slice(&0xfee0_0000u32.to_le_bytes()); // local APIC address
        body.extend_from_slice(&0u32.to_le_bytes()); // flags
        // Local APIC: uid 0, APIC ID 0, enabled
        body.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        // Local APIC: uid 1, APIC ID 2, disabled（online capable でもない）
        body.extend_from_slice(&[0, 8, 1, 2, 0, 0, 0, 0]);
        // I/O APIC（type 1、12 バイト）
        body.extend_from_slice(&[1, 12, 0, 0, 0, 0, 0xc0, 0xfe, 0, 0, 0, 0]);
        // Local x2APIC: x2APIC ID 300, enabled, uid 5
        body.extend_from_slice(&[9, 16, 0, 0]);
        body.extend_from_slice(&300u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&5u32.to_le_bytes());
        let buf = table(b"APIC", &body);
        let madt = unsafe { &*(buf.as_ptr() as *const Madt) };

        let entries: Vec<_> = madt.entries().collect();
        assert_eq!(entries.len(), 4);
        assert_eq!(
            entries[0],
            MadtEntry::LocalApic {
                uid: 0,
                apic_id: 0,
                flags: 1
            }
        );
        assert_eq!(entries[2], MadtEntry::Other { entry_type: 1 });
        assert_eq!(madt.apic_ids().collect::<Vec<_>>(), [0, 300]);
    }

    #[test]
    fn madt_entries_stop_at_a_truncated_entry() {
        let mut body = std::vec![0u8; 8];
        body.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        // 長さが末尾を越えるエントリ
        body.extend_from_slice(&[0, 8, 1, 1]);
        let buf = table(b"APIC", &body);
        let madt = unsafe { &*(buf.as_ptr() as *const Madt) };
        assert_eq!(madt.entries().count(), 1);
    }

    #[test]
    fn dmar_entries() {
        let mut body = std::vec![47u8, 0]; // host address width - 1, flags
        body.extend_from_slice(&[0; 10]);
        // DRHD: flags = INCLUDE_PCI_ALL, size 0, segment 0, registers 0xfed90000（device scope なし）
        body.extend_from_slice(&[0, 0, 16, 0, 1, 0, 0, 0]);
        body.extend_from_slice(&0xfed9_0000u64.to_le_bytes());
        // RMRR: segment 0, 0x1000-0x1fff
        body.extend_from_slice(&[1, 0, 24, 0, 0, 0, 0, 0]);
        body.extend_from_slice(&0x1000u64.to_le_bytes());
        body.extend_from_slice(&0x1fffu64.to_le_bytes());
        // ATSR（type 2）
        body.extend_from_slice(&[2, 0, 8, 0, 0, 0, 0, 0]);
        let buf = table(b"DMAR", &body);
        let dmar = unsafe { &*(buf.as_ptr() as *const Dmar) };

        assert_eq!(dmar.host_address_width, 47);
        let entries: Vec<_> = dmar.entries().collect();
        assert_eq!(
            entries,
            [
                DmarEntry::Drhd {
                    flags: DRHD_INCLUDE_PCI_ALL,
                    size: 0,
                    segment: 0,
                    register_base: 0xfed9_0000
                },
                DmarEntry::Rmrr {
                    segment: 0,
                    base: 0x1000,
                    limit: 0x1fff
                },
                DmarEntry::Other { entry_type: 2 },
            ]
        );
    }

    #[test]
    fn remove_root_table_entry_from_xsdt() {
        let mut body = Vec::new();
        for addr in [0x1000u64, 0x2000, 0x3000] {
            body.extend_from_slice(&addr.to_le_bytes());
        }
        let mut buf = table(b"XSDT", &body);
        let root = buf.as_mut_ptr() as *mut AcpiTableHeader;

        assert!(unsafe { remove_root_table_entry(root, 8, 0x2000) });
        let xsdt = unsafe { &*(buf.as_ptr() as *const Xsdt) };
        assert_eq!(xsdt.entries().collect::<Vec<_>>(), [0x1000, 0x3000]);
        assert!(calclate_checksum(xsdt));
        // ないエントリは取り除かない
        assert!(!unsafe { remove_root_table_entry(root, 8, 0x2000) });
    }

    #[test]
    fn remove_root_table_entry_from_rsdt() {
        let mut body = Vec::new();
        for addr in [0x1000u32, 0x2000, 0x3000] {
            body.extend_from_slice(&addr.to_le_bytes());
        }
        let mut buf = table(b"RSDT", &body);
        let root = buf.as_mut_ptr() as *mut AcpiTableHeader;

        assert!(unsafe { remove_root_table_entry(root, 4, 0x3000) });
        let h = header(&buf);
        assert_eq!(h.length as usize, 36 + 8);
        let bytes = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, 44) };
        assert_eq!(&bytes[36..44], &[0, 0x10, 0, 0, 0, 0x20, 0, 0]);
    }
}
