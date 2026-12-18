//! `cargo xtask bench`: syscall フックの有無で、管理 VM の syscall の速さを比べる
//!
//! `syscall_hook = off` と `on` で 1 回ずつ起動し、管理 VM のシェルで
//! `dd if=/dev/zero of=/dev/null bs=1 count=N`（read と write を N 回ずつ）の実行時間を測る。

use std::{
    env, fs,
    io::Write,
    process::Child,
    thread,
    time::{Duration, Instant},
};

use crate::{
    DynError, EspHvConfig, FAILURE_MARKERS, GUEST_LOG, GUEST_OK_MARKER, HV_LOG, QemuOptions, linux,
    project_root, spawn_headless,
};

pub const DEFAULT_COUNT: u64 = 100_000;
const BOOT_TIMEOUT: Duration = Duration::from_secs(60);
const BENCH_TIMEOUT: Duration = Duration::from_secs(300);
/// 計測の終わりに出す行。シェルは入力をエコーするので、コマンドの文字列とは一致しないように分けて書く
const DONE_MARKER: &str = "[bench] done";
const DONE_COMMAND: &str = "echo '[bench] do''ne'";

pub fn run() -> Result<(), DynError> {
    let args: Vec<String> = env::args().skip(2).collect();
    let (opts, rest) = QemuOptions::parse(&args)?;
    let mut count = DEFAULT_COUNT;
    let mut iter = rest.iter();
    while let Some(v) = iter.next() {
        match v.as_str() {
            "--count" => {
                let n = iter.next().ok_or("--count requires a number.")?;
                count = n
                    .parse()
                    .map_err(|_| format!("Invalid --count value: {}", n))?;
            }
            _ => return Err(format!("Unknown option: {}", v).into()),
        }
    }
    if !project_root().join("esp").join(linux::ESP_KERNEL).exists() {
        return Err("esp/bzImage がありません。先に cargo xtask linux を実行してください".into());
    }

    let mut results = Vec::new();
    for hook in ["off", "on"] {
        let _config = EspHvConfig::install(&format!("syscall_hook = {}\n", hook))?;
        eprintln!(
            "syscall_hook = {}: dd で read / write を {} 回ずつ実行します",
            hook, count
        );
        let secs = measure(&opts, count)?;
        results.push((hook, secs));
    }

    let syscalls = (count * 2) as f64;
    println!("syscall_hook  dd の実行時間  syscall 1 回あたり");
    for (hook, secs) in &results {
        println!(
            "{:<12}  {:>10.2} s  {:>14.2} µs",
            hook,
            secs,
            secs / syscalls * 1e6
        );
    }
    let overhead = (results[1].1 - results[0].1) / syscalls * 1e6;
    println!("フックによる増加: syscall 1 回あたり {:.2} µs", overhead);
    Ok(())
}

/// 管理 VM を起動して dd の実行時間（秒）を測り、poweroff する
fn measure(opts: &QemuOptions, count: u64) -> Result<f64, DynError> {
    let mut child = spawn_headless(opts)?;
    let result = measure_in_guest(&mut child, count);
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(b"poweroff -f\n");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait()?.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn measure_in_guest(child: &mut Child, count: u64) -> Result<f64, DynError> {
    wait_for_guest(GUEST_OK_MARKER, BOOT_TIMEOUT)?;
    let stdin = child.stdin.as_mut().ok_or("QEMU has no stdin")?;
    let command = format!(
        "time dd if=/dev/zero of=/dev/null bs=1 count={}; {}\n",
        count, DONE_COMMAND
    );
    stdin.write_all(command.as_bytes())?;
    stdin.flush()?;
    let log = wait_for_guest(DONE_MARKER, BENCH_TIMEOUT)?;

    // busybox の time は `real\t0m 1.23s` の形式で出す
    let real = log
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("real"))
        .ok_or("the management VM did not print the time")?;
    let mut fields = real.split_whitespace();
    let minutes: f64 = fields
        .next()
        .and_then(|m| m.strip_suffix('m')?.parse().ok())
        .ok_or_else(|| format!("unexpected time output: real{}", real))?;
    let seconds: f64 = fields
        .next()
        .and_then(|s| s.strip_suffix('s')?.parse().ok())
        .ok_or_else(|| format!("unexpected time output: real{}", real))?;
    Ok(minutes * 60.0 + seconds)
}

/// 管理 VM のコンソールに `marker` が出るまで待ち、そのときのログを返す
fn wait_for_guest(marker: &str, timeout: Duration) -> Result<String, DynError> {
    let start = Instant::now();
    loop {
        let guest =
            String::from_utf8_lossy(&fs::read(project_root().join(GUEST_LOG)).unwrap_or_default())
                .into_owned();
        if guest.lines().any(|l| l.trim_end() == marker) {
            return Ok(guest);
        }
        let hv = fs::read_to_string(project_root().join(HV_LOG)).unwrap_or_default();
        if let Some(m) = FAILURE_MARKERS.iter().find(|m| hv.contains(*m)) {
            return Err(format!("HV reported {}", m).into());
        }
        if start.elapsed() > timeout {
            return Err(format!("timed out waiting for {:?}", marker).into());
        }
        thread::sleep(Duration::from_millis(100));
    }
}
