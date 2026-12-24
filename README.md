# shared-build-cache

Linux（`/proc` と FIFO・`flock` 対応のローカルファイルシステムが前提）で `cargo`、`go`、`npm` などのビルドを共有キャッシュと同時実行制御付きで動かすラッパー。`systemd` がなくてもキャッシュ共有と枠制御は使え、Windows・macOS は `cargo build --lib` のみ対応する。

## 日常操作

普段はいつもの `cargo`、`go`、`npm` などをそのまま実行する。`~/.local/share/build-cache/wrappers` のラッパーと `~/.local/bin/build-cache` は同じ実行ファイルを指す。

```bash
# キャッシュ使用量を確認する
build-cache status
# 実行中・待機中の枠を確認する
build-cache jobs
# 統計(1h〜168h)を確認する
build-cache stats --since 24h
# 経路と制限の状態を診断する
build-cache doctor

# 削除せず掃除対象のみ確認する
build-cache clean --summary --json

# 枠の対象(batch)と長時間監視用の枠外(watch)を明示して実行する
build-cache run --kind batch -- npm run build:prod
build-cache run --kind watch -- COMMAND
```

## 設定と制限の目安

設定ファイルは `~/.config/build-cache/config.json`、共有キャッシュは `~/.cache/build-cache` に配置する。新規生成時は `config.example.json` から `build_limits.mode` が `off` で作られ、`~/.local/state/build-cache/pressure-mode` が無ければ `off` として動く。

自動掃除は7日・40GiBを目安に動く。

制限を有効にする一例として、`config.json` で `build_limits.mode` を `enforce` に変更し、`~/.local/state/build-cache/pressure-mode` へ `admission` と1行で書き込む。これにより通常2枠・混雑時1枠・深刻なメモリ不足時は受付保留となり、待ち満員などの場合は終了コード 75 を返す。

また、systemd ユーザーセッション・`busctl`・cgroup v2 の CPU コントローラが揃うと、子プロセスへ共通 slice 合計の CPUQuota 800% が付与される（独立して起動済みの `sccache` などは対象外）。PSI を読めない場合は通常枠で動き、scope の付与に失敗した場合は CPU 上限未保証のまま続行するため、機能有無と制限状態は `build-cache doctor --json` の `capabilities` と `degraded` で確認する。

## 初回導入と更新

Rust/Cargo、uv、sccache、`timeout`（`-k` 対応）、対象ツールを `PATH` に用意し、`~/.local/bin` を `PATH` へ追加したうえでプロジェクトルートからビルドと導入を実行する（Bash 以外のシェルは `~/.local/share/build-cache/wrappers` を `PATH` の先頭へ追加する）。

```bash
cargo build --release --locked
target/release/build-cache install
target/release/build-cache install --apply
```

`systemd --user` が使える環境では自動掃除タイマーも有効化する（使えない環境では手動で掃除する）。

```bash
systemctl --user daemon-reload
systemctl --user enable --now build-cache-clean.timer
```

反映対象はシェル、Go、Cargo、Codex、Claude、systemd になる。適用後はシェルを再起動し、`build-cache doctor` で経路を確認する。

## 復旧と手動削除

導入が中断した場合は同じ `HOME` で `target/release/build-cache install --recover`（導入済みなら `build-cache install --recover`）を実行して直前の状態へ戻す。手動でキャッシュを削除する場合は `build-cache clean --apply --summary --json` を実行する。
