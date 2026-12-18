# VT-d（DMA の保護）

管理 VM にパススルーしたデバイスの DMA で、HV のメモリが読み書きされないようにする（#11）。
EPT が守るのは CPU からのアクセスだけなので、DMA は VT-d（IOMMU）で守る。

`hypervisor/src/arch/x86_64/vtd.rs`

## 流れ

1. ACPI の DMAR からリマッピングユニット（DRHD）を列挙する（`vtd::discover`）
2. 管理 VM の EPT を作る。このとき **VT-d のレジスタ（MMIO）も EPT でマップしない**（holes に加える）。管理 VM が VT-d を設定し直して保護を外せないようにするため。アクセスすると HV のメモリと同じく管理 VM を止める
3. 全ユニットで DMA リマッピングを有効にする（`vtd::enable`）
4. 管理 VM を起動する

DMAR がなければ（QEMU で `--iommu` なし）、何もしない。VT-d を有効にできなかったときは警告を出して起動を続ける（その場合、DMA は保護されない）。

## 変換テーブル

- **second-level のページテーブルは管理 VM の EPT を共有する**。EPT と VT-d の second-level のエントリは形式が互換（R/W/X と大きいページのビットの位置が同じで、EPT のメモリタイプのビットは VT-d の legacy モードでは無視される）。そのため、DMA の変換は EPT と同じ「HV のメモリを除いた恒等マップ」になり、EPT を変えれば DMA の変換も変わる
  - 共有の条件: ユニットが 4 段（48bit）に対応していること（CAP.SAGAW）と、EPT が使う大きいページ（2MiB / 1GiB）に対応していること（CAP.SLLPS）。満たさなければ有効にしない
- **root table と context table** は全ユニットで 1 組を共有する。全バス・全デバイスの context entry を同じ内容にする
  - legacy モード（scalable mode は使わない）、TT = 0（untranslated のリクエストだけを変換）、AW = 4 段、domain ID 1（全デバイスが管理 VM のドメイン）
  - そのユニットの配下にないデバイスの entry は使われないだけなので、DMAR の device scope は読まない（QEMU の DRHD は INCLUDE_PCI_ALL を立てず、device scope にデバイスを並べている）
  - 256 バス分の context table を確保するので、HV のヒープを約 1MiB 使う

## 今のところの制限

- **coherency**: ユニットがページテーブルを CPU のキャッシュと一貫して読まない場合（ECAP.C = 0。QEMU の intel-iommu はこれ）、有効にする前に WBINVD で書き戻すだけで、その後の EPT の変更（高位の MMIO の遅延マップ）は DMA から見えないことがある
- **IOTLB の無効化**: EPT の変更（存在しないエントリの追加だけ）では VT-d の無効化をしていない。CAP.CM（caching mode）のユニットでは必要になる
- **割り込みリマッピング** は使わない。MSI は今までどおり素通し
- **フォールトの記録** は読んでいない（ブロックされた DMA はデバイスにエラーとして返るだけ）
- 管理 VM には DMAR が見えたまま（管理 VM のカーネルは `INTEL_IOMMU` なしでビルドしているので使わない）
