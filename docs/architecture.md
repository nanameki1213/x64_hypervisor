# 全体アーキテクチャと信頼モデル

x64 で動く、syscall フックを備えた thin ハイパーバイザ（HV）。ハードウェアは管理用の Linux VM（管理 VM）に任せ、HV は CPU とメモリの仮想化と、自分自身の保護だけを持つ（#5）。

## フェーズ

| フェーズ | 構成 | 状態 |
|---|---|---|
| 1 | 管理 VM 1 台。全デバイスと全 CPU を管理 VM に渡す | 実装済み |
| 2 | 管理 VM + ユーザ VM。CPU とデバイスを分け、ユーザ VM の syscall を管理 VM で受け取る | 未着手 |

## 起動の流れ

HV が先に起動し、その上で Linux を起動する（UEFI → ブートローダ → HV → Linux）。

1. **UEFI ブートローダ**（`bootloader/`）: ESP から HV（`hypervisor.elf`）、Linux（`bzImage`、`initrd.img`、`cmdline.txt`）、HV の設定（`hypervisor.cfg`）を読み込み、`ExitBootServices` の後に HV に `BootInfo` を渡す
2. **HV**（`hypervisor/`）: メモリ管理の初期化 → 全 AP の起動 → VT-d の初期化 → VMX の有効化とセルフテスト → 管理 VM の起動
3. **管理 VM**: Linux の 64bit boot protocol で起動する。AP は管理 VM の vCPU として SIPI を待っていて、Linux が起こすとそのまま動き出す

詳細: [linux-boot.md](linux-boot.md)、[memory.md](memory.md)、[smp.md](smp.md)

### Linux を先に起動する方式（Jailhouse 型）を採らない理由

- HV が最初から全メモリと全 CPU を握れるので、HV のメモリを Linux から一度も見せずに済む（後から載せる方式では、Linux がすでに使っているメモリから HV の領域を切り出す必要がある）
- syscall フックを Linux の起動直後から効かせられる
- Linux 側に HV を載せるためのドライバが要らない

## HV が持つもの / 持たないもの

「薄さ」の基準。HV に新しい機能を足すときは、この表に照らして判断する。

| 持つ | 内容 |
|---|---|
| VMX / EPT | vCPU（VMCS）、VM exit の処理、管理 VM の EPT（HV のメモリを除いた恒等マップ） |
| vCPU と物理 CPU の 1:1 の対応 | スケジューラは持たない。HV はタイマ割り込みを使わず、HV に制御が来るのは VM exit のときだけ |
| VT-d（DMA リマッピング） | 管理 VM のデバイスの DMA から HV のメモリを守る（[vtd.md](vtd.md)） |
| Hypercall | [hypercall.md](hypercall.md) |
| syscall フック | [syscall-hook.md](syscall-hook.md) |
| デバッグ出力 | COM2（16550）。管理 VM からは隠す |
| 最小限の ACPI の解析 | MADT（CPU の一覧）、FADT（PM タイマ）、DMAR（VT-d）。AML は解釈しない |

| 持たない | 代わりに |
|---|---|
| デバイスドライバ全般 | 管理 VM にパススルーする（PCI、MMIO、I/O ポート、割り込み） |
| スケジューラ、タイマ | 1:1 の対応なので不要 |
| ACPI のインタプリタ（AML） | 管理 VM の Linux が解釈する |
| 電源管理 | 管理 VM に任せる（S5 / reboot は素通し。S3 は管理 VM のカーネルで無効） |
| ファイルシステム、ネットワーク | 管理 VM が持つ。HV が読むファイルはブートローダが読み込んでおく |

## 信頼モデル

### フェーズ 1（実装済み）

**TCB**（信頼しなければならないもの）: ファームウェア（SMM を含む）、ブートローダ、HV。

**管理 VM は TCB に含めない**。管理 VM のカーネルを含めて、HV を壊したり HV の出力を止めたりできないようにしている。

| 管理 VM ができそうなこと | 防いでいる方法 |
|---|---|
| CPU から HV のメモリを読み書きする | EPT で HV のメモリをマップしない（アクセスすると管理 VM を止める） |
| デバイスの DMA で HV のメモリを読み書きする | VT-d。second-level のページテーブルは EPT を共有するので、EPT と同じ範囲しか DMA できない |
| VT-d を設定し直して保護を外す | VT-d のレジスタ（MMIO）を EPT でマップしない。DMAR を ACPI から隠す |
| HV のログ（syscall の記録）を書き換える・止める | COM2 を I/O ビットマップで捕捉し、管理 VM には「デバイスなし」に見せる |
| VMX を使って HV の下に潜る | CPUID で VMX を隠し、VMX 命令は #UD、VMX MSR は #GP にする |
| hypercall で HV を壊す | CPL 0 だけから受け付ける。バッファは EPT で範囲を確かめ、コピーしてから使う（ABI の方針） |

残っている前提・制限:

- **syscall フックは、フックされる側（管理 VM のカーネル）が協力的であることを前提にしている**。カーネルは `syscall` 以外の入口（`int 0x80` など）でシステムコールを提供したり、`EFER.SCE` のシャドウに気づいたりできる。フェーズ 1 は機能検証が目的なので、フックの回避への耐性は求めない（#5 のコメント）
- 管理 VM はすべてのデバイスと割り込みを持つので、**可用性**（HV が動き続けること）は管理 VM に依存する。たとえば管理 VM が全 CPU を止めれば、HV も何もできない
- 割り込みリマッピングは使っていない。管理 VM のデバイスは任意の MSI を送れる（HV は割り込みを使わないので、今は HV への影響はない）
- ファームウェアの SMM は HV より強い権限を持つ

### フェーズ 2（未決定）

フェーズ 2 で決めること（案）:

- ユーザ VM から見た管理 VM の信頼: 管理 VM はユーザ VM のメモリにアクセスできないようにする（EPT と VT-d のドメインを VM ごとに分ける）のが自然。そのうえで、管理 VM が受け取るのは syscall の記録だけにする
- ユーザ VM に渡す CPU とデバイスを、管理 VM の MADT やデバイスの一覧から隠す（[smp.md](smp.md)）
- ユーザ VM の syscall の記録を、管理 VM に届ける経路（共有メモリのリングバッファと割り込みの注入。[hypercall.md](hypercall.md)）

## 関連ドキュメント

| ドキュメント | 内容 |
|---|---|
| [memory.md](memory.md) | 物理メモリの分割、HV の仮想アドレス空間、EPT |
| [smp.md](smp.md) | AP の起動、vCPU と物理 CPU の対応 |
| [linux-boot.md](linux-boot.md) | 管理 VM の起動、カーネルと initramfs |
| [vtd.md](vtd.md) | VT-d による DMA の保護 |
| [syscall-hook.md](syscall-hook.md) | syscall フック |
| [hypercall.md](hypercall.md) | Hypercall の ABI |
| [debugging.md](debugging.md) | ビルド、起動テスト、デバッグ |
