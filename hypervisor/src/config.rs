//! HV の設定（ESP の `hypervisor.cfg`）
//!
//! 1 行に 1 つ `key = value` を書く。`#` から行末まではコメント。
//! 知らないキーや不正な値は警告を出して無視する（設定の誤りで起動を止めない）。
//!
//! | キー | 値 | 既定 |
//! |---|---|---|
//! | `syscall_log` | `on` / `off`: 管理 VM の syscall を HV のログに出すか | `off` |
//! | `syscall_filter` | syscall 番号のカンマ区切り。空なら全部 | 空 |

use core::fmt;

use console::println;
use spin::Once;

/// `syscall_filter` に書ける syscall 番号の上限（x86_64 の Linux では 500 未満）
pub const SYSCALL_NR_LIMIT: usize = 512;

#[derive(Clone)]
pub struct Config {
    pub syscall_log: bool,
    /// 出す syscall 番号のビットマップ。None なら全部
    pub syscall_filter: Option<[u64; SYSCALL_NR_LIMIT / 64]>,
}

impl Config {
    const DEFAULT: Config = Config {
        syscall_log: false,
        syscall_filter: None,
    };

    pub fn parse(text: &str) -> Config {
        let mut config = Config::DEFAULT;
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                println!("[config] line {}: expected `key = value`: {}", i + 1, line);
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            let ok = match key {
                "syscall_log" => match value {
                    "on" => {
                        config.syscall_log = true;
                        true
                    }
                    "off" => {
                        config.syscall_log = false;
                        true
                    }
                    _ => false,
                },
                "syscall_filter" => match parse_syscall_filter(value) {
                    Some(filter) => {
                        config.syscall_filter = filter;
                        true
                    }
                    None => false,
                },
                _ => {
                    println!("[config] line {}: unknown key `{}` (ignored)", i + 1, key);
                    continue;
                }
            };
            if !ok {
                println!(
                    "[config] line {}: invalid value for `{}`: {} (ignored)",
                    i + 1,
                    key,
                    value
                );
            }
        }
        config
    }

    /// syscall 番号 `nr` が `syscall_filter` に含まれるか
    pub fn syscall_selected(&self, nr: u64) -> bool {
        match &self.syscall_filter {
            None => true,
            Some(bits) => {
                (nr as usize) < SYSCALL_NR_LIMIT && bits[nr as usize / 64] & (1 << (nr % 64)) != 0
            }
        }
    }
}

/// 空なら Some(None)（全部）。不正な値があれば None
fn parse_syscall_filter(value: &str) -> Option<Option<[u64; SYSCALL_NR_LIMIT / 64]>> {
    if value.is_empty() {
        return Some(None);
    }
    let mut bits = [0u64; SYSCALL_NR_LIMIT / 64];
    for item in value.split(',') {
        let nr: usize = item.trim().parse().ok()?;
        if nr >= SYSCALL_NR_LIMIT {
            return None;
        }
        bits[nr / 64] |= 1 << (nr % 64);
    }
    Some(Some(bits))
}

impl fmt::Display for Config {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "syscall_log={}, syscall_filter=",
            if self.syscall_log { "on" } else { "off" }
        )?;
        if self.syscall_filter.is_none() {
            return write!(f, "all");
        }
        let mut first = true;
        for nr in (0..SYSCALL_NR_LIMIT as u64).filter(|&nr| self.syscall_selected(nr)) {
            write!(f, "{}{}", if first { "" } else { "," }, nr)?;
            first = false;
        }
        Ok(())
    }
}

static CONFIG: Once<Config> = Once::new();

/// 起動時に一度だけ呼ぶ。`text` は `hypervisor.cfg` の中身（なければ空）
pub fn init(text: &[u8]) {
    let config = match core::str::from_utf8(text) {
        Ok(text) => Config::parse(text),
        Err(_) => {
            println!("[config] hypervisor.cfg is not valid UTF-8 (ignored)");
            Config::DEFAULT
        }
    };
    println!("[config] {}", config);
    CONFIG.call_once(|| config);
}

/// 設定。`init` の前に呼ぶと既定値を返す
#[allow(dead_code)] // syscall の記録（#13）で使う
pub fn get() -> &'static Config {
    CONFIG.get().unwrap_or(&Config::DEFAULT)
}
