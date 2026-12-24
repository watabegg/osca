# shared-build-cache

Rust製のCLIツールで、`cargo`・`go`・`npm` などをラップしてキャッシュ共有と同時実行制御を行う。

## 日常操作

`batch` は受付枠を使い、`watch` は枠外で実行する。受付枠は通常2枠・混雑時1枠で、深刻なメモリ不足時は新規受付を保留し、待機満員や待機時間切れなどは終了コード75で終了する。

```sh
build-cache jobs
build-cache stats --since 24h
build-cache doctor --json
build-cache status
build-cache run --kind batch -- npm run build
build-cache run --kind watch -- npm run dev
```

`BUILD_CACHE_BYPASS=1` を指定するとラッパーのキャッシュ上書きを無効にし、`BUILD_CACHE_LIMITS=off` を指定すると制限を無効にする。

## OS別の違いと制限

| 項目 | Linux | Windows（実験対応） | macOS（実験対応） |
| --- | --- | --- | --- |
| 動作確認 | 通常対応 | Wineでキュー等を確認（実機未確認） | クロスチェックのみ |
| 基準パス | `~/.config/build-cache/config.json`、`~/.cache/build-cache` | `%LOCALAPPDATA%\shared-build-cache` | `~/Library/Application Support/shared-build-cache` |
| `build_limits.mode` 既定値 | `off`（制限時は `enforce`） | `enforce`（`adaptive=true`） | `enforce`（`adaptive=true`） |
| 負荷・CPU制御 | cgroup v2で共通slice合計800%、PSIで負荷連動 | Job Objectで合算CPU上限を試行 | ロードアベレージとメモリ圧、`nice` と並列数（CPU強制上限なし） |
| `clean`・自動削除・`install --recover` | 対応 | 非対応 | 非対応 |

LinuxではPSIで負荷を判定し、`~/.local/state/build-cache/pressure-mode` の `admission` 行で負荷連動を切り替え、PSI不明時は通常枠で動く。独立した `sccache` 等は800%上限の対象外で、scope作成に失敗しても起動し、状態は `doctor --json` の `capabilities` と `degraded` で確認できる。

WindowsではCPU時間差分と空き物理メモリで負荷を判定し、Job Objectは同じ保存先・同一セッション内で上限を共有する（Wineでは設定に失敗し、失敗時は警告を出して枠制御とツール並列数で続行する）。

macOSではロードアベレージとメモリ圧で負荷を判定する。

WindowsとmacOSでは `status` で保存先を表示し、`doctor --json` の `capabilities.hard_cap_supported` は機能の確認であって各ジョブへの適用保証ではなく、枠制御はラッパーの寿命までで強制終了で残った孫プロセスは追跡しない。

## 導入手順

全OS共通で、Rust/Cargoとラップ対象のツールが `PATH` 上に必要になる。リポジトリルートでビルドし、確認後に適用する。

```sh
cargo build --release --locked
target/release/build-cache install
target/release/build-cache install --apply
```

Windows PowerShellでは `.\target\release\build-cache.exe install` と `.\target\release\build-cache.exe install --apply` を使う。

Linuxでは `/proc` とFIFO・`flock` 対応のローカルファイルシステム、さらに `uv`・`sccache`・`timeout -k` を前提とする。CPU上限機能を使う場合は `systemd` ユーザーセッションおよび `busctl`・cgroup v2 CPUコントローラも必要だが、`systemd` なしでも枠制御とキャッシュ共有は動く。`~/.local/bin` を `PATH` に追加し、Bash以外では `~/.local/share/build-cache/wrappers` を `PATH` 先頭へ置く（設定反映先は `.bashrc`・`.profile`、Go・Cargo、Codex、Claude、systemd）。

WindowsとmacOSでは、基準パス配下に `config.json`・`cache`・`bin` を作成し、導入時の `PATH` で見つかったツールだけを配置する。`install --apply` 後に表示された `bin` を `PATH` 先頭へ手動で追加する。設定後はいずれのOSでも新しいシェルで `build-cache doctor --json` を実行する。

## クリーンアップと復旧

Linuxのキャッシュ保存先 `~/.cache/build-cache` は7日・40GiBを目安に管理する。まずは確認のみを行う。

```sh
build-cache clean --summary --json
```

実際に削除するときは `build-cache clean --summary --json --apply` を実行する。`systemd --user` が使える環境では、任意で定期削除のタイマーを有効化できる。

```sh
systemctl --user daemon-reload
systemctl --user enable --now build-cache-clean.timer
```

Linuxで導入が中断した場合は、同じ `HOME` で `target/release/build-cache install --recover` を実行する。WindowsとmacOSで更新するときは、`bin.previous` が残っていれば別の場所へ移動してから再適用する。
