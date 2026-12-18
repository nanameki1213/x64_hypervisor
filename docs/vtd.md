# VT-d（DMA の保護）

管理 VM にパススルーしたデバイスの DMA で、HV のメモリが読み書きされないようにする（#11）。
EPT が守るのは CPU からのアクセスだけなので、DMA は VT-d（IOMMU）で守る。

`hypervisor/src/arch/x86_64/vtd.rs`

## 流れ

1. ACPI の DMAR からリマッピングユニット（DRHD）を列挙する（`vtd::discover`）
2. 管理 VM から DMAR を隠す（`vtd::hide_dmar`）。XSDT と RSDT から DMAR のエントリを取り除き、長さとチェックサムを直す。VT-d は HV が持つので、管理 VM の OS に IOMMU を設定させない
3. 管理 VM の EPT を作る。このとき **VT-d のレジスタ（MMIO）も EPT でマップしない**（holes に加える）。管理 VM が VT-d を設定し直して保護を外せないようにするため。アクセスすると HV のメモリと同じく管理 VM を止める
4. 全ユニットで DMA リマッピングを有効にする（`vtd::enable`）
5. 管理 VM を起動する

DMAR がなければ（QEMU で `--iommu` なし）、何もしない。VT-d を有効にできなかったときは警告を出して起動を続ける（その場合、DMA は保護されない）。

## 変換テーブル

- **second-level のページテーブルは管理 VM の EPT を共有する**。EPT と VT-d の second-level のエントリは形式が互換（R/W/X と大きいページのビットの位置が同じで、EPT のメモリタイプのビットは VT-d の legacy モードでは無視される）。そのため、DMA の変換は EPT と同じ「HV のメモリを除いた恒等マップ」になり、EPT を変えれば DMA の変換も変わる
  - 共有の条件: ユニットが 4 段（48bit）に対応していること（CAP.SAGAW）と、EPT が使う大きいページ（2MiB / 1GiB）に対応していること（CAP.SLLPS）。満たさなければ有効にしない
- **root table と context table** は全ユニットで 1 組を共有する。全バス・全デバイスの context entry を同じ内容にする
  - legacy モード（scalable mode は使わない）、TT = 0（untranslated のリクエストだけを変換）、AW = 4 段、domain ID 1（全デバイスが管理 VM のドメイン）
  - そのユニットの配下にないデバイスの entry は使われないだけなので、DMAR の device scope は読まない（QEMU の DRHD は INCLUDE_PCI_ALL を立てず、device scope にデバイスを並べている）
  - 256 バス分の context table を確保するので、HV のヒープを約 1MiB 使う

## 確認（起動テスト）

`cargo xtask test --iommu` で、管理 VM のデバイスの DMA が HV のメモリに届かないことを確かめる（`check_dma_blocked`）。

- QEMU に `edu` デバイス（DMA エンジンを持つ教材用のデバイス）を足す（`--iommu` のときだけ）
- HV は VT-d を有効にした後、ヒープに `0x5afed00d` で埋めたページ（DMA canary）を置き、アドレスをログに出す
- 管理 VM で `linux/edu-dma-test` を実行する。edu の DMA で、指定した物理アドレスから 4 バイトを edu のバッファに読み、もう一度 DMA で作業用のアドレスに書き出して `devmem` で読む（edu のバッファは MMIO から読めないため）
  - 管理 VM のメモリ（物理アドレス 0 に書いた `0x600DCAFE`）は読める → DMA が動いていることの確認
  - DMA canary は読めない（QEMU では、止められた DMA は 0 などのエラーの値になる）→ 値が canary と一致したら失敗
- VT-d の変換を有効にしない（TE を立てない）と、この確認が失敗することを確かめてある
- 管理 VM の Linux の起動ログ（ACPI のテーブルの一覧）に `ACPI: DMAR` がないことも確かめる（`check_dmar_hidden`）

## 今のところの制限

- **coherency**: ユニットがページテーブルを CPU のキャッシュと一貫して読まない場合（ECAP.C = 0。QEMU の intel-iommu はこれ）、有効にする前に WBINVD で書き戻すだけで、その後の EPT の変更（高位の MMIO の遅延マップ）は DMA から見えないことがある
- **IOTLB の無効化**: EPT の変更（存在しないエントリの追加だけ）では VT-d の無効化をしていない。CAP.CM（caching mode）のユニットでは必要になる
- **割り込みリマッピング** は使わない。MSI は今までどおり素通し
- **フォールトの記録** は読んでいない（ブロックされた DMA はデバイスにエラーとして返るだけ）
