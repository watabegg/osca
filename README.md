# Osca

Rust製のビルドキャッシュ共有および同時実行制御ツール。`cargo`、`go`、`npm` などのラッパーを `PATH` 経由で差し込み、キャッシュ共有と並列実行枠を制御する。

AIエージェントも、通常のシェルと同じく `PATH` 上のラッパーを通るビルドが制御対象になる。ツール本体の直接起動は対象外。未対応のビルドは `osca run --kind batch -- COMMAND` で実行する。

## 日常操作

```bash
osca jobs
osca stats --since 24h
osca explain -- cargo build --release
osca stats --prediction --since 24h
osca simulate --since 24h
osca doctor --json
osca status
osca run --kind batch -- npm run build
osca run --kind watch -- npm run dev
```

- `batch` は同時実行枠を消費し、`watch` は枠外で動作する。通常は2枠、混雑時は1枠、深刻なメモリ不足時は新規バッチ受付を保留する。待機満員または時間切れでは終了コード `75` を返す。
- `BUILD_CACHE_BYPASS=1` でラッパーのキャッシュ上書きを無効化し、`BUILD_CACHE_LIMITS=off` で制限を無効化する。

## 負荷予測

`explain` はコマンドを実行せず、直近7日以内の履歴から平均使用コア数のP75、ピークメモリのP90、実行時間の中央値を表示する。既定では予測を記録するだけで、受付順や枠数は変わらない。Linux では最大RSSと、取得できた場合のジョブ全体のcgroupピークを分けて表示する。Windows は Job Object のコミット量、macOS は子プロセスの最大RSSを使う。

`enforce` で受付枠を取得し、キャッシュを有効にして成功したバッチが記録対象。作業ディレクトリ、主要なビルドオプション、直下のロックファイルなどの更新時刻をハッシュ化して照合する。履歴が少ない場合は同じ作業ディレクトリの同種操作、次に他のディレクトリの同種操作も参照する。履歴がなければ `unknown` と表示する。記録が競合した回はスキップする。

`stats --prediction` で予測と実測の比較件数、CPUと時間の平均絶対誤差、メモリの過小評価率、履歴参照時間を確認できる。

### 予測を受付に使う

`config.json` の `build_limits` で `mode` を `enforce` にし、`"prediction": {"memory_mib": 8192, "max_jobs": 4}` を追加する。固定枠へ戻すには `prediction` を削除する。

- 同じ条件の成功履歴が5件以上あり、信頼度が中以上のバッチには CPU・メモリの実測最大値に25%を足して予約する。メモリは最低64MiB。未分類や履歴不足のジョブが混ざる場合は通常の枠数を超えない。
- 通常時の合計予算は `cpu_percent` と `memory_mib`。メモリ予約は受付の目安で、実行中の消費量を強制的に制限しない。予算を超える単体ジョブも単独で実行できる。混雑時とメモリ不足時は負荷連動の制限を優先する。
- 先頭が予算に収まらず待ち時間が5秒未満の場合だけ、直後のジョブが1回まで追い越せる。`jobs --json` の `reservation` と `passed` で確認できる。

`simulate` は計測済みの成功バッチを使い、固定枠と予測制御の待ち時間を比較する。到着時刻は推定値で、実行時間は固定し、混雑や待機期限は考慮しない。設定がない場合の比較対象は8GiB、通常枠の2倍（最大64件）。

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
target/release/osca install
target/release/osca install --apply
```

- Linux は `~/.local/bin` を `PATH` へ追加する（設定反映先は `.bashrc`・`.profile`、対象は Go・Cargo、Codex、Claude、systemd）。Bash 以外は `~/.local/share/build-cache/wrappers` を `PATH` 先頭へ置く。設定ファイルは `~/.config/build-cache/config.json`。
- macOS は `~/Library/Application Support/shared-build-cache` を基準に `config.json`、`cache`、`bin` を配置し、`install --apply` で表示された `bin` を手動で `PATH` 先頭へ追加する。

Windows (PowerShell) の手順は次の通り。

```powershell
cargo build --release --locked
.\target\release\osca.exe install
.\target\release\osca.exe install --apply
```

- Windows は `%LOCALAPPDATA%\shared-build-cache` を基準に `config.json`、`cache`、`bin` を配置し、`install --apply` で表示された `bin` を手動で `PATH` 先頭へ追加する。

Windows と macOS の導入は実行時に `PATH` で見つかったツールのみを対象とし、更新前の `bin.previous` が残る場合は別途移動する。`PATH` 設定後、新しいシェルで `osca doctor --json` を実行して確認する。

## 掃除と復旧

- 掃除の目安は全OS共通で7日・40GiB。`osca clean --summary --json` で対象を確認し、実際の削除は `osca clean --summary --json --apply` を実行する。
- Windows と macOS はラッパー実行中の削除を見送り、`cache` 配下の `go/build`、`rust/build`、`node/turbo`、`node/npm/_cacache`、`python/pip/http-v2`、`python/pip/wheels` の通常ファイルのみを対象とする。Goモジュール、`uv`、`sccache`、リンクは除外する。
- Linux の保存先は `~/.cache/build-cache`。`systemd --user` が使える場合は `systemctl --user daemon-reload` と `systemctl --user enable --now build-cache-clean.timer` で定期掃除を有効化する。
- Windows・macOS で旧名の定期掃除を登録済みの場合は更新前に旧版で `schedule --remove` を実行し、更新後に再登録する。Windows と macOS の定期掃除は導入とは別で、任意で3時間ごとに実行する（Windows タスクスケジューラはログオン時のみ、macOS は `launchd`）。`osca schedule` で確認し、`osca schedule --apply` で登録する。解除は `osca schedule --remove` を実行する。
- 全OS共通で導入が中断した場合は、同じユーザーでビルドしたバイナリから `install --recover` を実行する。Windows と macOS は中断した世代を退避し、ユーザーが編集した設定を保持する。
