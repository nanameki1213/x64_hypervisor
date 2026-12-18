# コード構成と実装方針

HV の規模が大きくなっても読みやすく、間違いにくいように、置き場所と書き方の方針を決めておく（#15）。

## 構成

| パス | 内容 |
|---|---|
| `bootloader/` | UEFI ブートローダ（`x86_64-unknown-uefi`） |
| `hypervisor/` | HV 本体（`x86_64-unknown-none`） |
| `hypervisor/src/main.rs` | 起動の順序だけを書く。処理は各モジュールに置く |
| `hypervisor/src/mm.rs` | 物理メモリ（UEFI のメモリマップ、HV のイメージとヒープの配置） |
| `hypervisor/src/config.rs` | `hypervisor.cfg` の解釈 |
| `hypervisor/src/linux/` | 管理 VM（Linux）の起動の準備（boot_params、e820） |
| `hypervisor/src/arch/x86_64/` | ハードウェアに依存する部分。CPU（`cpu.rs`）、GDT / IDT、MTRR、SMP（AP の起動）、VT-d |
| `hypervisor/src/arch/x86_64/vmx/` | VT-x。VMCS（`vmcs.rs`）、vCPU（`vcpu.rs`）、VM exit（`exit.rs`）と、exit から呼ぶ機能（EPT、I/O、syscall フック、hypercall、ゲストのメモリの読み出し） |
| `support/` | HV とブートローダ / ツールで共有するクレート、またはホストでテストできる `no_std` のクレート（`acpi`、`allocator`、`boot_info`、`console`、`hvabi`、`serial`） |
| `linux/` | 管理 VM のカーネルの設定、initramfs の中身、kernel module（`x64hv`） |
| `xtask/` | ビルド、QEMU での実行、起動テスト、ベンチマーク |
| `docs/` | 設計と使い方。全体は [architecture.md](architecture.md) から辿る |

### 新しいコードの置き場所

- **ハードウェアに触る処理** は `arch/x86_64/` に置き、上位からは関数で呼ぶ
- **VM exit から呼ばれる機能** は `vmx/` の下に 1 機能 1 ファイルで置き、`exit.rs` には振り分けだけを書く（例: `vmx/syscall.rs`、`vmx/hypercall.rs`、`vmx/io.rs`）
- **ホストでテストできるロジック**（パーサ、データ構造）は、ハードウェアに依存しない形で書き、できれば `support/` のクレートに置く（下の「テスト」）。HV 本体にある既存のロジックを移すのは #47 で行う
- **他と共有する定義**（ABI など）は別のクレートにする（例: `support/hvabi`、`support/boot_info`）
- フェーズ 2 で VM が複数になったら、VM ごとの状態（EPT、vCPU の一覧）をまとめる `vm/` を作る（今は管理 VM の EPT を `smp::MANAGEMENT_VM_EPT` で共有している）

## unsafe の方針

- `unsafe` は、ハードウェアや生のメモリに触る **小さなラッパ** の中に閉じ込め、上位のコードは安全な関数を呼ぶ
  - 例: `cpu::rdmsr` / `wrmsr`、`vmcs::read` / `write`、VT-d のレジスタ（`vtd::Registers`）、ゲストのメモリ（`vmx::guest_mem::GuestMemory`）
- `unsafe fn` には `# Safety` に呼び出し側が守る条件を書く。`unsafe` ブロックには、成り立つ理由が自明でなければコメントを書く
- アドレスは今は `u64` で扱っている。物理アドレス / ゲスト物理アドレス / 線形アドレスを newtype で区別するのは #46 で行う
- 物理アドレスは HV の直接マップ（0〜512GiB の恒等マップ、[memory.md](memory.md)）でそのままポインタにできる。**ゲストが渡したアドレスは必ず EPT で確かめてから読む**（`GuestMemory` を使う）

## VM exit の処理の制約

exit の処理は、ゲストの 1 命令の代わりに動く。次を守る。

- **メモリを確保しない**（ヒープのロックの取り合いと、確保の失敗を避ける）。必要なものは vCPU の作成時に確保しておく
- **ロックは短く持つ**。他の CPU の exit と共有するロック（EPT など）を持ったまま、ログを出したりゲスト状態をダンプしたりしない
- **panic しない**。ゲストの操作で起きうる異常は、ゲストに例外を注入する（#UD、#GP）か、`ExitAction::Stop` でゲストを止めてダンプを出す。panic は HV のバグ（起こり得ないはずの状態）だけに使う

## 異常時の方針

- **起動中の失敗**（VMX が使えない、EPT が作れないなど）: 原因をログに出して panic する
- **ゲストを止める場合**: `[vmx]` で exit の理由とゲスト状態（RIP の命令バイトを含む）をダンプし、`[hypervisor] management VM stopped` を出す
- **panic**: `[PANIC]` とメッセージを出して、その CPU を止める。システム全体が止まる前提で、原因を調べるための情報を出すことを優先する
- 起動テストは `[PANIC]`、`[EXCEPTION]`、管理 VM の停止を失敗として扱う（[debugging.md](debugging.md)）
- **設定の誤り**（`hypervisor.cfg`）は警告を出して既定値で続ける。起動を止めない

## テスト

| 種類 | 対象 | 実行 |
|---|---|---|
| ホストのユニットテスト | `support/` のクレート（パーサ、データ構造） | `cargo test -p <クレート>`。CI でも実行する |
| セルフテスト | VMX、EPT、hypercall（HV の中で小さなゲストを動かす） | HV の起動時に毎回（`vmx/selftest.rs`） |
| 起動テスト | 管理 VM の起動、SMP、デバイス、syscall フック、hypercall、VT-d | `cargo xtask test`（[debugging.md](debugging.md)） |
| ベンチマーク | syscall フックの性能 | `cargo xtask bench` |

- **CI は VMX と管理 VM のカーネルを使えない** ので、起動テストは VMX を有効にする手前までしか確かめない。VMX 以降と管理 VM に関わる変更は、nested KVM の環境で `cargo xtask linux && cargo xtask test`（必要なら `--smp 4`、`--iommu`）を実行してから PR を出す
- 機能を足したら、できるだけ起動テストに確認を足す。**確認が効いていることを、機能を一時的に壊して確かめる**（例: VT-d の TE を立てないと DMA の確認が失敗する）

## 変更の進め方

- PR は小さく分け、develop に向けて出す。CI が通れば自動でマージされる
- ABI（`hvabi`、`docs/hypercall.md`、`linux/x64hv`）を変えるときは 3 つをそろえる
- ドキュメントは、実装と同じ PR で更新する
