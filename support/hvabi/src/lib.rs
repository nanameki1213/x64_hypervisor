//! Hypercall の ABI の定義（docs/hypercall.md）
//!
//! HV と、今後のユーザ空間のツールで共有する。C の kernel module は同じ値をヘッダに持つ。
//! 値を変えるときは docs/hypercall.md も更新すること（ドキュメントを正とする）。

#![no_std]

/// ABI のバージョン（`HV_GET_VERSION` の戻り値は `major << 16 | minor`）
pub const ABI_VERSION_MAJOR: u16 = 0;
pub const ABI_VERSION_MINOR: u16 = 1;
pub const ABI_VERSION: u64 = (ABI_VERSION_MAJOR as u64) << 16 | ABI_VERSION_MINOR as u64;

/// hypercall 番号（RAX）
pub mod nr {
    /// ABI のバージョンを返す。番号と意味は今後も変えない
    pub const GET_VERSION: u64 = 0x0000;
    /// 使える機能のビットマップ（`features`）を返す。番号と意味は今後も変えない
    pub const GET_FEATURES: u64 = 0x0001;
}

/// `HV_GET_FEATURES` のビット（今はなし）
pub mod features {}

/// エラーコード（戻り値が負のとき）
pub mod error {
    /// 知らない hypercall 番号
    pub const ENOSYS: i64 = -1;
    /// 呼び出し元の VM には許されていない
    pub const EPERM: i64 = -2;
    /// 引数が不正
    pub const EINVAL: i64 = -3;
    /// 渡されたバッファにアクセスできない
    pub const EFAULT: i64 = -4;
}
