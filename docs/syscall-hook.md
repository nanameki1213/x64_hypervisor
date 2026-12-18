# syscall フック

管理 VM の Linux が発行する `syscall` を HV で捕捉する（#13）。フェーズ 1 の方針は #5 のとおり。

- **対象**: 管理 VM 自身（BSP と全 AP の vCPU）
- **受け取り手**: HV のログ（COM2）。管理 VM 側は関与しない。機能検証が目的なので、改ざん耐性は求めない

## 方式: EFER.SCE を隠して #UD を捕捉する

`hypervisor/src/arch/x86_64/vmx/syscall.rs`

1. 実際の EFER.SCE を常に 0 にする。すると `syscall` と `sysret` は #UD になる
   - ゲストの EFER の読み書きは MSR ビットマップで捕捉し、ゲストが書いた SCE の値はシャドウ（`Vcpu::guest_efer_sce`）に持つ。読むとシャドウの値が見える
2. exception bitmap で #UD を捕捉し、RIP の命令バイトを読む（`vmx/guest_mem.rs`。例外の exit では命令長が得られないため）
   - `0f 05`（`syscall`）: エミュレートする。RCX = 次の命令、R11 = RFLAGS、RIP = IA32_LSTAR、RFLAGS からは IA32_FMASK のビットを落とし、CS / SS は IA32_STAR から作る
   - `[REX] 0f 07`（`sysret`）: エミュレートする。REX.W があれば 64bit のユーザに、なければ 32bit のユーザに戻る。CPL が 0 でなければ、または戻り先が非正規アドレスなら #GP
   - それ以外（Linux の BUG / WARN の `ud2` など）: ゲストに #UD を戻す
   - ゲストが SCE を 0 にしている、または 64bit モードでないときは、実機どおり #UD を戻す
3. IA32_STAR / LSTAR / FMASK は MSR ビットマップで捕捉していないので、実際の MSR にゲストの値が入っている。HV はそれを読む

## 出力

ESP の `hypervisor.cfg`（`hypervisor/src/config.rs`）で切り替える。リポジトリの `hypervisor.cfg` は出さない設定（`cargo xtask build` が ESP にコピーする）。

```
syscall_hook = on         # フックするか（既定 on）。off なら syscall で VM exit しない（性能の比較用）
syscall_log = on          # 出すか（既定 off）
syscall_filter = 59,231   # 出す syscall 番号（カンマ区切り）。空なら全部
```

syscall のエミュレート時に、1 回につき 1 行を HV のログに出す。引数は Linux の x86_64 の ABI の順（RDI, RSI, RDX, R10, R8, R9）。

```
[syscall] cpu=0 cr3=0x3dbb0003 nr=62 args=[0x1092, 0x0, 0x6c, 0x5af4c0, 0x1999999999999999, 0x0]
```

- `cpu`: APIC ID、`cr3`: ゲストの CR3（PCID を含む。プロセスの識別に使える）
- 起動テストは `syscall_filter = 62` の設定で起動し、`linux/init` の `kill -0 4242` が出ることを確かめる
- 全部出すと、起動テストの間に約 1800 行出て、テストは約 1 秒遅くなる（QEMU のファイル出力の場合。実機のシリアルではもっと遅い）

## 性能

syscall と sysret のたびに VM exit が起きるので遅い。

`cargo xtask bench` で、`syscall_hook = off` と `on` で 1 回ずつ起動し、管理 VM で `dd if=/dev/zero of=/dev/null bs=1 count=N`（read と write を N 回ずつ）の実行時間を比べられる（`--count` で N を変える。`--smp` などは test と同じ）。

nested KVM 上での測定例（N = 100000、`--smp 4`）:

| syscall_hook | dd の実行時間 | syscall 1 回あたり |
|---|---|---|
| off | 0.01 s | 0.05 µs |
| on | 6.11 s | 30.55 µs |

- nested なので、VM exit のたびに L0 の KVM も経由する。実機ではもっと小さくなるはず
- off の値は busybox の `time` の分解能（0.01 秒）に近いので目安性能を測ったうえで、他の方式（EPT の実行フック、LSTAR の差し替え）を検討する（#13）。

## 今のところの制限

- 戻り値は記録しない（sysret と syscall の対応付けには、スレッドごとの追跡が要る）
- ログはその場でシリアルに出す。HV 内のバッファに溜めて Hypercall（#12）で読む経路はまだない
- 32bit 互換の `int 0x80` / `sysenter` は捕捉しない（管理 VM のカーネルは `IA32_EMULATION` なしでビルドしている）
- `syscall` の直前に RFLAGS.TF が立っていた場合の single-step の #DB は再現しない
- #UD の exit のたびに EPT のロック（VM で共有）を取って命令バイトを読むので、CPU が多いと競合する
