# shared-build-cache

Rust製のビルドキャッシュ共有および同時実行制御ツール。`cargo`、`go`、`npm` などのラッパーを `PATH` 経由で差し込み、キャッシュ共有と並列実行枠を制御する。

## 日常操作

```bash
build-cache jobs
build-cache stats --since 24h
build-cache doctor --json
build-cache status
build-cache run --kind batch -- npm run build
build-cache run --kind watch -- npm run dev
```

- `batch` は同時実行枠を消費し、`watch` は枠外で動作する。通常は2枠、混雑時は1枠、深刻なメモリ不足時は新規バッチ受付を保留する。待機満員または時間切れでは終了コード `75` を返す。
- `BUILD_CACHE_BYPASS=1` でラッパーのキャッシュ上書きを無効化し、`BUILD_CACHE_LIMITS=off` で制限を無効化する。

## OS別対応表と限界

| OS | `build_limits.mode` 既定 | 負荷指標 | CPU上限 |
| --- | --- | --- | --- |
| Linux | `off`（`enforce` で枠制御） | `~/.local/state/build-cache/pressure-mode` の `admission` 一行（PSI不明時は通常枠） | `systemd` ユーザーセッション・`busctl`・cgroup v2 CPUコントローラで共通slice合計 `800%`（独立 `sccache` 等は対象外） |
| Windows | `enforce`（`adaptive=true`） | CPU時間差とメモリ | Job Object で同一保存先・セッション内の合算上限を設定（失敗時は警告して続行） |
| macOS | `enforce`（`adaptive=true`） | ロードアベレージとメモリ圧 | なし（`nice` とツール別並列数で制御） |

- Linux: x64 glibc / musl でテスト済み。前提は `/proc`、FIFO、`flock` 対応ローカルFS、`uv`、`sccache`、`timeout -k`。scope失敗時も起動し `doctor --json` の `capabilities` と `degraded` に反映され、`systemd` なしでも枠とキャッシュは動作する。
- Windows: 実験対応。Windows 11 VM でラッパー強制終了後の子・孫プロセスの枠保持、掃除、定期タスク、復旧を確認済み。単一スレッドに 1 コアの 25% の上限を設定し、2 秒間の平均 CPU 使用率は 1 コアの 25.1% だった。
- macOS: 実験対応。クロスコンパイルチェックのみ実施。

Windows と macOS では別プロセスが枠を保持し、ラッパー強制終了時は Windows の Job Object または macOS 非対話時の同じプロセスグループを追跡する（失敗時や macOS 対話時は直接の子のみ）。`jobs` の `supervision` と `cpu_control` が実際の状態、`doctor --json` の `capabilities.hard_cap_supported` が設定の可否、`status` が保存先を示す。

## 導入

全OS共通で Rust/Cargo と対象ツールを `PATH` 上に用意し、プロジェクトルートでビルドして確認後に適用する。

Linux / macOS の手順は次の通り。

```bash
cargo build --release --locked
target/release/build-cache install
target/release/build-cache install --apply
```

- Linux は `~/.local/bin` を `PATH` へ追加する（設定反映先は `.bashrc`・`.profile`、対象は Go・Cargo、Codex、Claude、systemd）。Bash 以外は `~/.local/share/build-cache/wrappers` を `PATH` 先頭へ置く。設定ファイルは `~/.config/build-cache/config.json`。
- macOS は `~/Library/Application Support/shared-build-cache` を基準に `config.json`、`cache`、`bin` を配置し、`install --apply` で表示された `bin` を手動で `PATH` 先頭へ追加する。

Windows (PowerShell) の手順は次の通り。

```powershell
cargo build --release --locked
.\target\release\build-cache.exe install
.\target\release\build-cache.exe install --apply
```

- Windows は `%LOCALAPPDATA%\shared-build-cache` を基準に `config.json`、`cache`、`bin` を配置し、`install --apply` で表示された `bin` を手動で `PATH` 先頭へ追加する。

Windows と macOS の導入は実行時に `PATH` で見つかったツールのみを対象とし、更新前の `bin.previous` が残る場合は別途移動する。`PATH` 設定後、新しいシェルで `build-cache doctor --json` を実行して確認する。

## 掃除と復旧

- 掃除の目安は全OS共通で7日・40GiB。`build-cache clean --summary --json` で対象を確認し、実際の削除は `build-cache clean --summary --json --apply` を実行する。
- Windows と macOS はラッパー実行中の削除を見送り、`cache` 配下の `go/build`、`rust/build`、`node/turbo`、`node/npm/_cacache`、`python/pip/http-v2`、`python/pip/wheels` の通常ファイルのみを対象とする。Goモジュール、`uv`、`sccache`、リンクは除外する。
- Linux の保存先は `~/.cache/build-cache`。`systemd --user` が使える場合は `systemctl --user daemon-reload` と `systemctl --user enable --now build-cache-clean.timer` で定期掃除を有効化する。
- Windows と macOS の定期掃除は導入とは別で、任意で3時間ごとに実行する（Windows タスクスケジューラはログオン時のみ、macOS は `launchd`）。`build-cache schedule` で確認し、`build-cache schedule --apply` で登録する。解除は `build-cache schedule --remove` を実行する。
- 全OS共通で導入が中断した場合は、同じユーザーでビルドしたバイナリから `install --recover` を実行する。Windows と macOS は中断した世代を退避し、ユーザーが編集した設定を保持する。
