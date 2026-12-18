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

syscall と sysret のたびに VM exit が起きるので遅い。性能を測ったうえで、他の方式（EPT の実行フック、LSTAR の差し替え）を検討する（#13）。

## 今のところの制限

- syscall 番号や引数はまだ取得・出力していない
- 32bit 互換の `int 0x80` / `sysenter` は捕捉しない（管理 VM のカーネルは `IA32_EMULATION` なしでビルドしている）
- `syscall` の直前に RFLAGS.TF が立っていた場合の single-step の #DB は再現しない
- #UD の exit のたびに EPT のロック（VM で共有）を取って命令バイトを読むので、CPU が多いと競合する
