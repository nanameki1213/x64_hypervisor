use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

mod bench;
mod linux;

type DynError = Box<dyn std::error::Error>;

fn main() {
    if let Err(e) = try_main() {
        eprintln!("{}", e);
        std::process::exit(-1);
    }
}

fn try_main() -> Result<(), DynError> {
    let task = env::args().nth(1);
    match task.as_deref() {
        Some("build") => build()?,
        Some("linux") => linux::build()?,
        Some("run") => run()?,
        Some("test") => test()?,
        Some("bench") => bench::run()?,
        Some("help") | Some("-h") | Some("--help") => print_help(),
        _ => {
            print_help();
            return Err("Unknown or missing command.".into());
        }
    }
    Ok(())
}

fn build() -> Result<(), DynError> {
    build_bootloader()?;
    build_hypervisor()?;
    Ok(())
}

fn build_bootloader() -> Result<(), DynError> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = Command::new(&cargo)
        .current_dir(project_root().join("bootloader"))
        .arg("build")
        .status()?;
    if !status.success() {
        return Err("bootloader build failed.".into());
    }

    let src = project_root().join("target/x86_64-unknown-uefi/debug/bootloader.efi");
    let dst = project_root().join("esp/EFI/BOOT/BOOTX64.EFI");
    fs::create_dir_all(dst.parent().unwrap())?;
    fs::copy(&src, &dst).map_err(|e| {
        format!(
            "Failed to copy bootloader from '{}' to '{}': {}",
            src.display(),
            dst.display(),
            e
        )
    })?;
    eprintln!("Copied {} -> {}", src.display(), dst.display());

    Ok(())
}

fn build_hypervisor() -> Result<(), DynError> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = Command::new(&cargo)
        .current_dir(project_root().join("hypervisor"))
        .arg("build")
        .status()?;
    if !status.success() {
        return Err("hypervisor build failed.".into());
    }

    let src = project_root().join("target/x86_64-unknown-none/debug/hypervisor");
    let dst = project_root().join("esp/hypervisor.elf");
    fs::copy(&src, &dst).map_err(|e| {
        format!(
            "Failed to copy hypervisor from '{}' to '{}': {}",
            src.display(),
            dst.display(),
            e
        )
    })?;
    eprintln!("Copied {} -> {}", src.display(), dst.display());

    // HV の設定（hypervisor/src/config.rs）
    fs::copy(
        project_root().join("hypervisor.cfg"),
        project_root().join("esp/hypervisor.cfg"),
    )?;
    eprintln!("Copied hypervisor.cfg -> esp/hypervisor.cfg");

    Ok(())
}

/// HV のログ（COM2）の出力先
const HV_LOG: &str = "hypervisor.log";
/// headless 実行時の管理 VM のコンソール（COM1）の出力先
const GUEST_LOG: &str = "guest.log";
/// headless 実行時の QEMU モニタ（UNIX ソケット）
const QEMU_MONITOR: &str = "qemu-monitor.sock";

/// 起動テストの成功判定に使う文字列（hypervisor/src/main.rs の BOOT_OK_MARKER と一致させる）
const BOOT_OK_MARKER: &str = "[hypervisor] boot ok";
/// CPU が VMX に対応していないときに HV が出す文字列（hypervisor/src/main.rs の VMX_UNAVAILABLE_MARKER と一致させる）
const VMX_UNAVAILABLE_MARKER: &str = "[hypervisor] VMX is not available on this CPU";
/// 起動テストを即座に失敗させる HV のログの文字列（GUEST_STOPPED_MARKER は hypervisor/src/main.rs と一致させる）
const FAILURE_MARKERS: [&str; 3] = [
    "[PANIC]",
    "[EXCEPTION]",
    "[hypervisor] management VM stopped",
];
/// 管理 VM の initramfs が起動したときに出す文字列（linux/init と一致させる）
const GUEST_OK_MARKER: &str = "[guest] initramfs ok";
/// 管理 VM の initramfs が出す、オンラインの CPU 数の行（linux/init と一致させる）
const GUEST_CPUS_PREFIX: &str = "[guest] online CPUs: ";
/// 管理 VM が AHCI のディスク（ESP）から読めたバイト数（linux/init が出す）
const GUEST_DISK_PREFIX: &str = "[guest] read from sda: ";
/// linux/init が sda から読むバイト数（4KiB × 256）
const GUEST_DISK_READ_BYTES: u64 = 1 << 20;
/// 管理 VM の eth0 から送り、eth1 が受け取ったフレームの数（linux/init が出す）
const GUEST_NETWORK_PREFIX: &str = "[guest] network: eth0 -> eth1 frames: ";
/// 管理 VM が x64hv（kernel module）経由で取得した HV の ABI のバージョン（linux/init が出す）
const GUEST_HV_VERSION_PREFIX: &str = "[guest] hv abi version: ";
/// 起動テストで使う HV の設定。kill（62）の syscall だけをログに出す
const TEST_HV_CONFIG: &str = "syscall_log = on\nsyscall_filter = 62\n";
/// linux/init が `kill -0` を送る PID（syscall のログの第 1 引数として確かめる）
const TEST_KILL_PID: u64 = 4242;
/// 起動テストを即座に失敗させる管理 VM のコンソールの文字列
const GUEST_FAILURE_MARKERS: [&str; 1] = ["Kernel panic"];
const DEFAULT_TEST_TIMEOUT_SECS: u64 = 60;
/// ゲストのメモリ。HV のヒープ（32MiB）と管理 VM の両方が収まるようにする
const QEMU_MEMORY: &str = "1G";

#[derive(Default)]
struct QemuOptions {
    debug: bool,
    trace: bool,
    vnc: bool,
    no_kvm: bool,
    smp: Option<u32>,
    iommu: bool,
}

impl QemuOptions {
    /// `run` / `test` 共通のオプションを解釈する。解釈できなかった引数は返す
    fn parse(args: &[String]) -> Result<(Self, Vec<String>), DynError> {
        let mut opts = QemuOptions::default();
        let mut rest = Vec::new();
        let mut iter = args.iter();
        while let Some(v) = iter.next() {
            match v.as_str() {
                "--debug" => opts.debug = true,
                "--trace" => opts.trace = true,
                "--novnc" => opts.vnc = true,
                "--no-kvm" => opts.no_kvm = true,
                "--iommu" => opts.iommu = true,
                "--smp" => {
                    let n = iter.next().ok_or("--smp requires a number.")?;
                    opts.smp = Some(
                        n.parse()
                            .map_err(|_| format!("Invalid --smp value: {}", n))?,
                    );
                }
                _ => rest.push(v.clone()),
            }
        }
        Ok((opts, rest))
    }

    /// KVM を使うかどうかを決める。使えない場合は理由を表示して TCG にする
    fn use_kvm(&self) -> bool {
        if self.no_kvm {
            return false;
        }
        if self.trace {
            eprintln!("note: --trace は TCG でしか動かないため、KVM を使わずに起動します");
            return false;
        }
        if !kvm_available() {
            eprintln!(
                "warning: /dev/kvm を開けないため TCG で起動します（ゲストから VMX は使えません）"
            );
            return false;
        }
        true
    }
}

fn kvm_available() -> bool {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .is_ok()
}

/// 環境変数で上書きできる OVMF のパス。未指定なら edk2 のビルド成果物を使う
fn ovmf_path(env_name: &str, file_name: &str) -> PathBuf {
    env::var_os(env_name).map(PathBuf::from).unwrap_or_else(|| {
        project_root()
            .join("edk2/Build/OvmfX64/DEBUG_GCC/FV")
            .join(file_name)
    })
}

/// OVMF_VARS.fd は QEMU が書き込む可能性があるため毎回新鮮なコピーを用意し、
/// 共通部分の引数を組み立てた QEMU コマンドを返す
fn qemu_command(opts: &QemuOptions) -> Result<Command, DynError> {
    let ovmf_code = ovmf_path("OVMF_CODE", "OVMF_CODE.fd");
    let ovmf_vars_src = ovmf_path("OVMF_VARS", "OVMF_VARS.fd");
    let ovmf_vars_dst = project_root().join("OVMF_VARS.fd");

    if !ovmf_code.exists() {
        return Err(format!(
            "OVMF_CODE.fd not found at '{}'. Build edk2 or set the OVMF_CODE environment variable.",
            ovmf_code.display()
        )
        .into());
    }
    fs::copy(&ovmf_vars_src, &ovmf_vars_dst).map_err(|e| {
        format!(
            "Failed to copy OVMF_VARS.fd from '{}' to '{}': {}",
            ovmf_vars_src.display(),
            ovmf_vars_dst.display(),
            e
        )
    })?;
    // 前回の実行のログが成功判定に混ざらないよう消しておく
    let _ = fs::remove_file(project_root().join(HV_LOG));
    let _ = fs::remove_file(project_root().join(GUEST_LOG));

    let mut qemu_command = Command::new("qemu-system-x86_64");
    qemu_command.current_dir(project_root());

    if opts.use_kvm() {
        qemu_command.args(["-enable-kvm", "-cpu", "host,+vmx"]);
    } else {
        qemu_command.args(["-cpu", "max"]);
    }
    // intel-iommu を使うため q35 にする
    qemu_command.args(["-machine", "q35", "-m", QEMU_MEMORY]);
    if let Some(n) = opts.smp {
        qemu_command.args(["-smp", &n.to_string()]);
    }
    if opts.iommu {
        // edu: DMA エンジンを持つ QEMU の教材用デバイス。HV のメモリへの DMA が VT-d で
        // 止まることの確認に使う（check_dma_blocked）。既定では DMA のアドレスが 28 ビットに切られる
        qemu_command.args([
            "-device",
            "intel-iommu",
            "-device",
            "edu,dma_mask=0xffffffffffffffff",
        ]);
    }

    qemu_command.args([
        "-drive",
        &format!(
            "if=pflash,format=raw,readonly=on,file={}",
            ovmf_code.display()
        ),
        "-drive",
        &format!("if=pflash,format=raw,file={}", ovmf_vars_dst.display()),
        "-drive",
        "format=raw,file=fat:rw:esp",
        // 管理 VM の NIC。QEMU 内蔵の hub に 2 枚つなぎ、管理 VM の中で互いに通信させる
        // （外部のネットワークや slirp に依存しない）。
        // romfile を空にして option ROM を外し、OVMF が PXE ブートを試さないようにする
        "-netdev",
        "hubport,id=net0,hubid=0",
        "-device",
        "e1000e,netdev=net0,romfile=",
        "-netdev",
        "hubport,id=net1,hubid=0",
        "-device",
        "e1000e,netdev=net1,romfile=",
        "-no-reboot",
        "-debugcon",
        "file:debug.log",
        "-global",
        "isa-debugcon.iobase=0x402",
    ]);

    if opts.trace {
        qemu_command.args(["-D", "trace.log", "-d", "in_asm,int"]);
    }
    if opts.debug {
        qemu_command.args(["-s", "-S"]);
    }

    Ok(qemu_command)
}

/// COM2 の出力先。COM1 より後に指定すること（-serial は指定順に COM1, COM2 に割り当てられる）
fn hv_serial_args() -> [String; 4] {
    [
        "-chardev".into(),
        format!("file,id=hvlog,path={}", HV_LOG),
        "-serial".into(),
        "chardev:hvlog".into(),
    ]
}

fn run() -> Result<(), DynError> {
    let args: Vec<String> = env::args().skip(2).collect();
    let (opts, _) = QemuOptions::parse(&args)?;

    let mut qemu_command = qemu_command(&opts)?;
    if opts.vnc {
        qemu_command.args(["-vnc", "localhost:0"]);
    }
    // COM1: 管理 VM のコンソール（QEMU モニタと多重化）、COM2: HV のログ
    qemu_command.args(["-nographic", "-serial", "mon:stdio"]);
    qemu_command.args(hv_serial_args());

    let mut child = qemu_command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;

    // HV のログを "[hv] " を付けて端末にも流す
    let done = Arc::new(AtomicBool::new(false));
    let follower = {
        let done = done.clone();
        thread::spawn(move || follow_hv_log(&done))
    };

    let status = child.wait()?;
    done.store(true, Ordering::Release);
    let _ = follower.join();

    if !status.success() {
        return Err("QEMU exited with non-zero status.".into());
    }

    Ok(())
}

fn follow_hv_log(done: &AtomicBool) {
    let path = project_root().join(HV_LOG);
    let mut offset = 0;
    let mut pending = Vec::new();
    loop {
        // done を先に読み、最後に 1 回読み切ってから抜ける
        let finished = done.load(Ordering::Acquire);
        if let Ok(data) = fs::read(&path)
            && data.len() > offset
        {
            pending.extend_from_slice(&data[offset..]);
            offset = data.len();
            let mut out = std::io::stdout().lock();
            while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&pending[..pos]);
                // -nographic の端末は raw モードなので CR も出す
                let _ = write!(out, "[hv] {}\r\n", line.trim_end_matches('\r'));
                pending.drain(..=pos);
            }
            let _ = out.flush();
        }
        if finished {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// QEMU を headless で起動する。HV のログは HV_LOG に、管理 VM のコンソール（COM1）の出力は
/// GUEST_LOG に書き、COM1 への入力は戻り値の stdin から送る
fn spawn_headless(opts: &QemuOptions) -> Result<Child, DynError> {
    let _ = fs::remove_file(project_root().join(QEMU_MONITOR));
    let mut qemu_command = qemu_command(opts)?;
    qemu_command.args([
        "-display",
        "none",
        // 起動が止まったときに CPU の状態を取れるよう、QEMU モニタを UNIX ソケットで開けておく
        "-monitor",
        &format!("unix:{},server=on,wait=off", QEMU_MONITOR),
        "-chardev",
        &format!("stdio,id=guest,signal=off,logfile={}", GUEST_LOG),
        "-serial",
        "chardev:guest",
    ]);
    qemu_command.args(hv_serial_args());
    Ok(qemu_command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?)
}

/// headless で起動し、HV のログに BOOT_OK_MARKER が出れば成功とする。
/// ESP に管理 VM のカーネルがあれば、さらに管理 VM のコンソールに GUEST_OK_MARKER が出るまで待つ
fn test() -> Result<(), DynError> {
    let args: Vec<String> = env::args().skip(2).collect();
    let (opts, rest) = QemuOptions::parse(&args)?;

    let mut timeout = Duration::from_secs(DEFAULT_TEST_TIMEOUT_SECS);
    let mut allow_no_vmx = false;
    let mut iter = rest.iter();
    while let Some(v) = iter.next() {
        match v.as_str() {
            "--allow-no-vmx" => allow_no_vmx = true,
            "--timeout" => {
                let secs = iter.next().ok_or("--timeout requires seconds.")?;
                timeout = Duration::from_secs(
                    secs.parse()
                        .map_err(|_| format!("Invalid --timeout value: {}", secs))?,
                );
            }
            _ => return Err(format!("Unknown option: {}", v).into()),
        }
    }

    // テストの間だけ ESP の hypervisor.cfg を差し替える（終わったらリポジトリの設定に戻す）
    let _hv_config = EspHvConfig::install(TEST_HV_CONFIG)?;
    let mut child = spawn_headless(&opts)?;

    let expect_guest = project_root().join("esp").join(linux::ESP_KERNEL).exists();
    if expect_guest {
        eprintln!(
            "esp/{} があるので、管理 VM のシェルの起動まで確認します",
            linux::ESP_KERNEL
        );
    }

    let hv_log = project_root().join(HV_LOG);
    let guest_log = project_root().join(GUEST_LOG);
    let start = Instant::now();
    let result = loop {
        let log = fs::read_to_string(&hv_log).unwrap_or_default();
        let guest = String::from_utf8_lossy(&fs::read(&guest_log).unwrap_or_default()).into_owned();
        // Ok の値は、管理 VM の起動まで確認したかどうか
        if log.contains(BOOT_OK_MARKER) && (!expect_guest || guest.contains(GUEST_OK_MARKER)) {
            break Ok(expect_guest);
        }
        // HV はこの文字列を出した直後に panic するので、失敗判定より先に見る
        if allow_no_vmx && log.contains(VMX_UNAVAILABLE_MARKER) {
            eprintln!(
                "warning: VMX が使えないため、VMX を有効にする手前までを確認して成功とします"
            );
            break Ok(false);
        }
        if let Some(marker) = FAILURE_MARKERS.iter().find(|m| log.contains(*m)) {
            break Err(format!("HV reported {}", marker));
        }
        if let Some(marker) = GUEST_FAILURE_MARKERS.iter().find(|m| guest.contains(*m)) {
            break Err(format!("management VM reported {}", marker));
        }
        if let Some(status) = child.try_wait()? {
            break Err(format!("QEMU exited before boot completed ({})", status));
        }
        if start.elapsed() > timeout {
            dump_qemu_state();
            dump_qemu_threads(child.id());
            break Err(format!(
                "timed out after {}s ({})",
                timeout.as_secs(),
                boot_stage(&log)
            ));
        }
        thread::sleep(Duration::from_millis(100));
    };

    // 管理 VM のシェルが起動したら、VT-d が HV のメモリへの DMA を止めること（--iommu のとき）と、
    // poweroff で QEMU が正常に終了することを確かめる
    let result = match result {
        Ok(true) if opts.iommu => check_dmar_hidden()
            .and_then(|()| check_dma_blocked(&mut child))
            .and_then(|()| check_poweroff(&mut child))
            .map(|()| true),
        Ok(true) => check_poweroff(&mut child).map(|()| true),
        other => other,
    };

    let _ = child.kill();
    let _ = child.wait();

    eprintln!("---- {} ----", HV_LOG);
    eprint!("{}", fs::read_to_string(&hv_log).unwrap_or_default());
    if expect_guest {
        eprintln!("---- {} ----", GUEST_LOG);
        eprint!(
            "{}",
            String::from_utf8_lossy(&fs::read(&guest_log).unwrap_or_default())
        );
    }
    eprintln!("------------------------");

    let result = result.and_then(|guest_booted| {
        if !guest_booted {
            return Ok(());
        }
        let log = fs::read_to_string(&hv_log).unwrap_or_default();
        let guest = String::from_utf8_lossy(&fs::read(&guest_log).unwrap_or_default()).into_owned();
        check_hv_memory_hidden(&log, &guest)?;
        check_all_cpus_in_guest(&log, &guest)?;
        check_hv_serial_hidden(&guest)?;
        check_disk_read(&guest)?;
        check_network(&guest)?;
        check_syscall_log(&log)?;
        check_hv_version(&guest)
    });

    match result {
        Ok(()) => {
            eprintln!("boot test passed ({:.1}s)", start.elapsed().as_secs_f64());
            Ok(())
        }
        Err(e) => Err(format!("boot test failed: {}", e).into()),
    }
}

/// 管理 VM から見た e820 の usable な範囲が、HV のメモリ（HV のログの `[mm]` 行）と重ならないことを確かめる
fn check_hv_memory_hidden(hv_log: &str, guest_log: &str) -> Result<(), String> {
    let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    // [mm] image 0x...-0x..., heap 0x...-0x..., memory map top 0x...
    let mm = hv_log
        .lines()
        .find_map(|l| l.strip_prefix("[mm] "))
        .ok_or("HV log has no [mm] line")?;
    let mut hidden = Vec::new();
    for part in mm.split(", ") {
        if let Some((name, range)) = part.split_once(' ')
            && (name == "image" || name == "heap")
            && let Some((start, end)) = range.split_once('-')
        {
            hidden.push((
                name,
                hex(start).ok_or("bad [mm] line")?,
                hex(end).ok_or("bad [mm] line")?,
            ));
        }
    }
    if hidden.len() != 2 {
        return Err(format!("unexpected [mm] line: {}", mm));
    }

    // [    0.000000] BIOS-e820: [mem 0x...-0x...] usable（終端を含む）
    let mut usable = 0;
    for line in guest_log.lines() {
        let Some(rest) = line.split("BIOS-e820: [mem ").nth(1) else {
            continue;
        };
        let Some((range, kind)) = rest.split_once("] ") else {
            continue;
        };
        if kind.trim() != "usable" {
            continue;
        }
        let (start, last) = range.split_once('-').ok_or("bad e820 line")?;
        let (start, end) = (
            hex(start).ok_or("bad e820 line")?,
            hex(last).ok_or("bad e820 line")? + 1,
        );
        usable += 1;
        for (name, hs, he) in &hidden {
            if start < *he && *hs < end {
                return Err(format!(
                    "the management VM sees HV {} {:#x}-{:#x} as usable memory ({:#x}-{:#x})",
                    name, hs, he, start, end
                ));
            }
        }
    }
    if usable == 0 {
        return Err("no usable e820 entry in the management VM's log".into());
    }
    eprintln!(
        "HV のメモリ（image / heap）が管理 VM の e820 で usable になっていないことを確認しました"
    );
    Ok(())
}

/// HV が起動した CPU（HV のログの `[smp] N CPUs` 行）がすべて管理 VM で動いていることを確かめる。
/// 管理 VM から見えるオンラインの CPU 数が一致し、AP ごとに HV が SIPI の VM exit を処理していること
/// （= AP が VMX non-root で動いていること）
fn check_all_cpus_in_guest(hv_log: &str, guest_log: &str) -> Result<(), String> {
    let cpus: usize = hv_log
        .lines()
        .find_map(|l| {
            l.strip_prefix("[smp] ")?
                .split_once(" CPUs")?
                .0
                .parse()
                .ok()
        })
        .ok_or("HV log has no [smp] line")?;
    let guest_cpus: usize = guest_log
        .lines()
        .find_map(|l| l.strip_prefix(GUEST_CPUS_PREFIX)?.trim().parse().ok())
        .ok_or("the management VM did not report its CPU count")?;
    if guest_cpus != cpus {
        return Err(format!(
            "the management VM sees {} CPUs, but the HV started {}",
            guest_cpus, cpus
        ));
    }
    let sipis = hv_log
        .lines()
        .filter(|l| l.starts_with("[vmx] SIPI "))
        .count();
    if sipis != cpus - 1 {
        return Err(format!(
            "expected a SIPI exit on each of the {} APs, got {}",
            cpus - 1,
            sipis
        ));
    }
    eprintln!(
        "管理 VM が {} CPU すべてで動いていることを確認しました（AP の SIPI exit: {}）",
        cpus, sipis
    );
    Ok(())
}

/// タイムアウトしたときに、どこまで起動していたか（HV のログ = COM2 には OVMF の出力も出る）
fn boot_stage(hv_log: &str) -> &'static str {
    if hv_log.contains("hello world from hypervisor") {
        "the HV started"
    } else if hv_log.contains("BdsDxe: starting") {
        "the firmware started the bootloader, but the HV did not start"
    } else {
        "the firmware did not start the bootloader"
    }
}

/// QEMU モニタで CPU の状態を出す（起動が止まった原因を調べるため）
fn dump_qemu_state() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    let path = project_root().join(QEMU_MONITOR);
    let Ok(mut stream) = UnixStream::connect(&path) else {
        eprintln!(
            "(could not connect to the QEMU monitor at {})",
            path.display()
        );
        return;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(b"info status\ninfo cpus\ninfo registers -a\n");
    let mut output = Vec::new();
    let mut buf = [0u8; 4096];
    // 応答の終わりが分からないので、読み取りがタイムアウトするまで読む
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        output.extend_from_slice(&buf[..n]);
    }
    eprintln!("---- QEMU state ----");
    // モニタは入力を 1 文字ずつ端末制御付きでエコーするので、プロンプトの行は省く
    for line in String::from_utf8_lossy(&output)
        .lines()
        .filter(|l| !l.contains("(qemu)"))
    {
        eprintln!("{}", line);
    }
}

/// QEMU の各スレッドが何を待っているかを出す（QEMU 自体が止まっていて、モニタが応答しない場合のため）。
/// `wchan` はカーネル内で待っている関数、`syscall` は実行中のシステムコール（番号と引数）
fn dump_qemu_threads(pid: u32) {
    eprintln!("---- QEMU threads (pid {}) ----", pid);
    let Ok(tasks) = fs::read_dir(format!("/proc/{}/task", pid)) else {
        eprintln!("(QEMU has exited)");
        return;
    };
    for task in tasks.flatten() {
        let path = task.path();
        let read = |name: &str| {
            fs::read_to_string(path.join(name))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|e| format!("({})", e))
        };
        // stat の 3 番目の欄（コマンド名の括弧の後）が状態（R / S / D など）
        let stat = read("stat");
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .unwrap_or("?")
            .to_string();
        eprintln!(
            "  tid {} {:<16} state={} wchan={} syscall={}",
            task.file_name().to_string_lossy(),
            read("comm"),
            state,
            read("wchan"),
            read("syscall")
        );
    }
}

/// 管理 VM の Linux が DMAR を見つけていないこと（HV が XSDT / RSDT から取り除く）を確かめる。
/// Linux は起動時に ACPI のテーブルを `ACPI: <シグネチャ> ...` として一覧に出す
fn check_dmar_hidden() -> Result<(), String> {
    let guest =
        String::from_utf8_lossy(&fs::read(project_root().join(GUEST_LOG)).unwrap_or_default())
            .into_owned();
    if let Some(line) = guest.lines().find(|l| l.contains("ACPI: DMAR")) {
        return Err(format!(
            "the management VM found the DMAR table: {}",
            line.trim()
        ));
    }
    eprintln!("管理 VM から DMAR が見えていないことを確認しました");
    Ok(())
}

/// 管理 VM のシェルで edu-dma-test（linux/edu-dma-test）を実行し、edu デバイスの DMA で
/// 管理 VM のメモリは読めて、HV のメモリ（HV がログに出す DMA canary のページ）は読めないことを確かめる
fn check_dma_blocked(child: &mut Child) -> Result<(), String> {
    const RESULT_PREFIX: &str = "[guest] edu dma from ";
    /// 管理 VM が自分のメモリ（物理アドレス 0）に書いておく値（DMA が動いていることの確認用）
    const GUEST_VALUE: &str = "0x600DCAFE";
    let hv_log = fs::read_to_string(project_root().join(HV_LOG)).unwrap_or_default();
    // [vtd] DMA canary at 0x... (value 0x...)
    let (canary, canary_value) = hv_log
        .lines()
        .find_map(|l| {
            let rest = l.strip_prefix("[vtd] DMA canary at ")?;
            let (addr, value) = rest.split_once(" (value ")?;
            Some((addr.to_string(), value.trim_end_matches(')').to_string()))
        })
        .ok_or("the HV did not report a DMA canary (VT-d is not enabled?)")?;

    let stdin = child.stdin.as_mut().ok_or("QEMU has no stdin")?;
    stdin
        // 物理アドレス 0 のページ（Linux が使わない）の先頭を転送元、0x800 を作業用にする
        .write_all(
            format!(
                "devmem 0x0 32 {}; edu-dma-test 0x800 0x0 {}\n",
                GUEST_VALUE, canary
            )
            .as_bytes(),
        )
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("failed to run edu-dma-test: {}", e))?;

    let start = Instant::now();
    let results = loop {
        let guest =
            String::from_utf8_lossy(&fs::read(project_root().join(GUEST_LOG)).unwrap_or_default())
                .into_owned();
        let results: Vec<(String, String)> = guest
            .lines()
            .filter_map(|l| l.strip_prefix(RESULT_PREFIX)?.split_once(": "))
            .map(|(a, v)| (a.to_string(), v.trim().to_string()))
            .collect();
        if results.len() >= 2 {
            break results;
        }
        if guest.contains("[guest] edu dma: no edu device") {
            return Err("the management VM has no edu device".into());
        }
        if start.elapsed() > Duration::from_secs(20) {
            return Err("edu-dma-test did not finish".into());
        }
        thread::sleep(Duration::from_millis(100));
    };
    let value = |addr: &str| {
        results
            .iter()
            .find(|(a, _)| a == addr)
            .map(|(_, v)| v.to_ascii_lowercase())
            .unwrap_or_default()
    };
    if value("0x0") != GUEST_VALUE.to_ascii_lowercase() {
        return Err(format!(
            "edu DMA from the management VM's memory read {}, expected {} (DMA is not working)",
            value("0x0"),
            GUEST_VALUE
        ));
    }
    if value(&canary) == canary_value.to_ascii_lowercase() {
        return Err(format!(
            "edu DMA read the HV's memory at {} ({}): DMA to HV memory is not blocked",
            canary, canary_value
        ));
    }
    eprintln!(
        "VT-d で HV のメモリへの DMA が止まることを確認しました（edu の DMA: 管理 VM のメモリ {}、HV のメモリ {} → {}）",
        GUEST_VALUE,
        canary,
        value(&canary)
    );
    Ok(())
}

/// 管理 VM のシェルに `poweroff -f` を送り、QEMU が正常に終了するのを待つ。
/// ACPI の S5（PM1a_CNT への書き込み）が HV を素通しして QEMU に届いていることの確認になる
fn check_poweroff(child: &mut Child) -> Result<(), String> {
    const POWEROFF_TIMEOUT: Duration = Duration::from_secs(10);
    let stdin = child.stdin.as_mut().ok_or("QEMU has no stdin")?;
    stdin
        .write_all(b"poweroff -f\n")
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("failed to send poweroff to the management VM: {}", e))?;

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(format!("QEMU exited with {} after poweroff", status)),
            Ok(None) if start.elapsed() > POWEROFF_TIMEOUT => {
                return Err(format!(
                    "QEMU did not exit within {}s after poweroff",
                    POWEROFF_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("failed to wait for QEMU: {}", e)),
        }
    }
    let guest =
        String::from_utf8_lossy(&fs::read(project_root().join(GUEST_LOG)).unwrap_or_default())
            .into_owned();
    if !guest.contains("reboot: Power down") {
        return Err("QEMU exited, but the management VM did not report power down".into());
    }
    eprintln!("管理 VM の poweroff で QEMU が終了することを確認しました");
    Ok(())
}

/// 管理 VM がディスク（AHCI につながった ESP）から読めたか確かめる。
/// パススルーしたデバイスの DMA と割り込み（MSI）が管理 VM で動くことの確認になる
fn check_disk_read(guest_log: &str) -> Result<(), String> {
    let bytes: u64 = guest_log
        .lines()
        .find_map(|l| {
            l.strip_prefix(GUEST_DISK_PREFIX)?
                .strip_suffix(" bytes")?
                .trim()
                .parse()
                .ok()
        })
        .ok_or("the management VM did not report reading from the disk")?;
    if bytes != GUEST_DISK_READ_BYTES {
        return Err(format!(
            "the management VM read {} bytes from sda, expected {}",
            bytes, GUEST_DISK_READ_BYTES
        ));
    }
    eprintln!(
        "管理 VM がディスク（sda）から {} バイト読めることを確認しました",
        bytes
    );
    Ok(())
}

/// 管理 VM の 2 枚の NIC（QEMU の同じ hub につないだ e1000e）の間でフレームが届いたか確かめる。
/// 送信側と受信側の両方で、パススルーした NIC の DMA と割り込みが動くことの確認になる
fn check_network(guest_log: &str) -> Result<(), String> {
    let frames: u64 = guest_log
        .lines()
        .find_map(|l| l.strip_prefix(GUEST_NETWORK_PREFIX)?.trim().parse().ok())
        .ok_or("the management VM did not report the NIC test")?;
    if frames == 0 {
        return Err("no frames from eth0 reached eth1 in the management VM".into());
    }
    eprintln!(
        "管理 VM の NIC 間でフレームが届くことを確認しました（eth0 -> eth1: {}）",
        frames
    );
    Ok(())
}

/// ESP の hypervisor.cfg を一時的に差し替える。drop でリポジトリの hypervisor.cfg に戻す
struct EspHvConfig;

impl EspHvConfig {
    fn install(text: &str) -> Result<Self, DynError> {
        fs::write(project_root().join("esp/hypervisor.cfg"), text)?;
        Ok(EspHvConfig)
    }
}

impl Drop for EspHvConfig {
    fn drop(&mut self) {
        let _ = fs::copy(
            project_root().join("hypervisor.cfg"),
            project_root().join("esp/hypervisor.cfg"),
        );
    }
}

/// linux/init の `kill -0 4242` が、HV の syscall のログに出ているか確かめる
fn check_syscall_log(hv_log: &str) -> Result<(), String> {
    let expected = format!("nr=62 args=[{:#x}, 0x0,", TEST_KILL_PID);
    let line = hv_log
        .lines()
        .find(|l| l.starts_with("[syscall] ") && l.contains(&expected))
        .ok_or_else(|| {
            format!(
                "the HV did not log kill({}, 0) from the management VM",
                TEST_KILL_PID
            )
        })?;
    eprintln!(
        "HV が管理 VM の syscall を記録できることを確認しました: {}",
        line
    );
    Ok(())
}

/// 管理 VM の kernel module（linux/x64hv）が hypercall で HV の ABI のバージョンを取得できたか確かめる
fn check_hv_version(guest_log: &str) -> Result<(), String> {
    let expected = format!("{}.{}", hvabi::ABI_VERSION_MAJOR, hvabi::ABI_VERSION_MINOR);
    let version = guest_log
        .lines()
        .find_map(|l| l.strip_prefix(GUEST_HV_VERSION_PREFIX))
        .map(str::trim)
        .ok_or("the management VM did not report the HV's ABI version (x64hv)")?;
    if version != expected {
        return Err(format!(
            "the management VM got ABI version {}, expected {}",
            version, expected
        ));
    }
    eprintln!(
        "管理 VM から hypercall で HV の ABI のバージョン（{}）を取得できることを確認しました",
        version
    );
    Ok(())
}

/// HV のログ用シリアル（COM2）が管理 VM から見えていないか確かめる。
/// 見えていると、Linux が ttyS として初期化して HV のログと衝突する
fn check_hv_serial_hidden(guest_log: &str) -> Result<(), String> {
    if let Some(line) = guest_log.lines().find(|l| l.contains("at I/O 0x2f8")) {
        return Err(format!(
            "the management VM found the HV's serial port (COM2): {}",
            line.trim()
        ));
    }
    eprintln!("HV のログ用シリアル（COM2）が管理 VM から見えていないことを確認しました");
    Ok(())
}

fn project_root() -> PathBuf {
    Path::new(&env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(1)
        .unwrap()
        .to_path_buf()
}

fn print_help() {
    eprintln!(
        "Usage: cargo xtask <command>

Commands:
  build              ブートローダーと HV をビルドして esp/ に配置する
  linux              管理 VM の Linux カーネルと initramfs をビルドして esp/ に配置する
                     （初回はソースの取得とビルドに数分かかる。linux/ の設定を使う）
  run [OPTION]       QEMU でブートローダーを起動する
                     COM1（管理 VM）は端末に、COM2（HV）は {hv_log} に出力し、端末にも [hv] 付きで表示する
  test [OPTION]      QEMU を headless で起動し、HV の起動完了を確認する（CI 用）
                     esp/bzImage があれば、管理 VM の initramfs のシェルが起動するまで確認する
  bench [OPTION]     syscall フックの有無で、管理 VM の syscall の速さを比べる（esp/bzImage が必要）
  help               このヘルプを表示する

Common Options (run / test / bench):
  --no-kvm           /dev/kvm があっても TCG で起動する
  --smp <N>          CPU 数を指定する
  --iommu            intel-iommu を有効にする
  --debug            GDB サーバーとして起動する（ポート 1234、起動直後に停止）
  --trace            実行命令ログを trace.log に出力する（TCG で起動する）

run Options:
  --novnc            VNC サーバーを localhost:0 で起動する

test Options:
  --timeout <SECS>   起動完了を待つ秒数（デフォルト {timeout}）
  --allow-no-vmx     VMX が使えない環境では、HV が VMX を有効にする手前まで起動すれば成功とする（CI 用）

bench Options:
  --count <N>        dd で read / write する回数（デフォルト {count}）

Environment:
  OVMF_CODE / OVMF_VARS  OVMF のパスを上書きする（デフォルトは edk2 のビルド成果物）
  XTASK_LINUX_DIR        linux のソースの展開先とビルドディレクトリ（デフォルトは build/linux）
  BUSYBOX                initramfs に入れる静的リンクの busybox（デフォルトは PATH から探す）",
        hv_log = HV_LOG,
        timeout = DEFAULT_TEST_TIMEOUT_SECS,
        count = bench::DEFAULT_COUNT,
    );
}
