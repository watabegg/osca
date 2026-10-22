# 共有ビルドキャッシュ運用ガイド

利用者 watabegg の個人 PC において、人とエージェントによるビルド重複とディスク浪費を防ぐための共有ビルドキャッシュ運用ガイドです。保存先は `~/.cache/build-cache/`、設定は `~/.config/build-cache/config.json`、実装は `~/.local/share/build-cache/`、操作コマンドには `build-cache` を使用します。

## リポジトリ管理と再導入手順

本構成は全 OS 向けの汎用インストーラーではなく、Ubuntu x86_64、Bash、user systemd、Python 3.11+、既存の Codex（`~/.codex/config.toml`）や Claude（`~/.claude/settings.json`）、uv を前提とした当 PC 向けの設定です。

実装コードは GitHub のプライベートリポジトリ `watabegg/shared-build-cache`（ローカル配置: `~/shared-build-cache`）で管理し、従来の `~/.local/share/build-cache` はこのチェックアウト先へのシンボリックリンクとして既存の実行パスを維持します。リポジトリでは `README`、`manager.py`、`launcher.py`、`test_cache_manager.py`、`install.py`、`bootstrap.py`、`config.example.json`、`.gitignore` を追跡し、`bin/`、`wrappers/`、キャッシュ本体、認証情報、実設定バックアップ、作業用原稿は Git 対象外とします。

- **新規取得とセットアップ**:
  `gh repo clone watabegg/shared-build-cache ~/shared-build-cache; cd ~/shared-build-cache; python3 bootstrap.py`
  `bootstrap.py` は既存の `config.json` を保持し、未作成の場合のみ `config.example.json` から生成します。sccache 未導入時のみ公式 0.18.0 バイナリを SHA256 照合して取得します。ローカルの実設定変更時は `install.py` で再反映します。
- **テスト方法**:
  リポジトリ内で `python3 -B -m unittest -q test_cache_manager` を実行します（現在 12 件のテスト通過を確認済み）。

## 対象範囲と除外対象

- **Go**: `GOCACHE`、`GOTMPDIR`、`GOLANGCI_LINT_CACHE` を共通化します。`GOMODCACHE` は従来の `~/go/pkg/mod` に固定保持し、40GiB 掃除の対象外とします。
- **Rust**: `CARGO_BUILD_BUILD_DIR` を共通 root 配下の `rust/build/{workspace-path-hash}` に集約します。同一ワークスペースは人とエージェントで共用し、別ワークスペースの中間生成物は隔離します。完成品 `target/` は従来位置を維持します（Cargo 1.96.1 で別置きと最終 lib 維持を実証）。`CARGO_INCREMENTAL=0` を前提に sccache 0.18.0（単独 8GiB）でコンパイル結果を共用します。
- **Node / Python**: `npm_config_cache`、`TURBO_CACHE_DIR`、`PIP_CACHE_DIR`、`UV_CACHE_DIR` を設定して共通化します。
- **対象外**: pnpm コマンドはロック対象ですが、パッケージストアは従来の共有保存先で保持し 40GiB 掃除の対象外です。Cargo registry/git、Go モジュールソース、`node_modules`、`venv`、Next.js の `.next` など共有に適さない各プロジェクト成果物、Docker、会話履歴は対象外です。すべての言語やフレームワークへの自動対応を断言するものではありません。

## 環境設定とランチャー

Bash（`.bashrc` / `.profile` / `BASH_ENV`）、Codex（`shell_environment_policy.set`）、Claude（`env`）、systemd ユーザー環境に同一値を設定し、Go/Cargo にはネイティブ設定も追加します。設定変更時は `python3 ~/.local/share/build-cache/install.py` で再反映します。

`PATH` 先頭の `~/.local/share/build-cache/wrappers` には、拡張可能な対応候補のうち現在 `PATH` 上に存在する実ツールのランチャーのみを配置します（現環境では go、cargo、npm、npx、pnpm、uv、uvx、golangci-lint が有効。未導入の pip、pip3、turbo はランチャー未配置ですが、環境変数は設定済みです）。従来の `PATH` から実ツールを解決し、作業ディレクトリ（cwd）、引数、終了コードを保持して mise や rustup の選択を維持します。実行中は言語ごとの共有ロックを保持し（`pnpm exec` などの子コマンドも親 pnpm のロック対象）、排他ロックを用いる掃除と競合した場合は掃除を次回へ繰り越します。絶対パス直接起動や外部環境の独自設定は保護・共通化の保証外（通常は `PATH` 上のコマンドを利用）で、起動済みのエージェントやターミナルには遡及しません。

## 自動掃除と容量管理

systemd user timer `build-cache-clean.timer` により毎日（最大 30 分のずれ）実行されます（PC 停止分は次回ログイン時等に実行）。削除は対象 root 内のみ行われます。
- **削除基準**: 7 日未使用のものを削除後、40GiB 目標まで古い順に削除します。直近 24 時間以内および使用中は保護され、目標を一時超過し得ます。
- **判定単位**: Go はエントリ単位 mtime（Go 自体が利用時に更新）、Rust はワークスペースごと、他（npm, pip, uv, Turbo, sccache）はキャッシュ全体単位です。判定はファイル atime/mtime とランチャーマーカーを用い、内容スキャンや厳密な全アクセス追跡（OS 精度は日単位程度）はしません。
- **ツール連携**: uv は公式 `uv cache clean` を利用します。sccache は Rust 非使用時にサーバーを停止して掃除します。ツール側の自動掃除で全体 TTL より早く消える場合もあります。

## 運用コマンドと例外

- `build-cache status`: 容量確認（`--json` で JSON 出力）
- `build-cache clean`: 削除予定 dry-run（`--apply` で実行）
- `systemctl --user list-timers build-cache-clean.timer`: タイマー予定確認
- `journalctl --user -u build-cache-clean.service -n 30`: ログ確認
- `systemctl --user disable --now build-cache-clean.timer`: 自動掃除停止

既存ターミナルは `source ~/.config/build-cache/shell.sh`、エージェントは再起動で反映します（通常手作業での環境変数指定は不要）。
一時例外は `BUILD_CACHE_BYPASS=1` と必要な環境変数を明示し、設定強制とロックのみを迂回します（シェルやネイティブ設定は解除されず、独自キャッシュ作成時は要後始末）。
変更前設定バックアップは `~/.local/state/build-cache/backups/<時刻>/manifest.json` に保存されますが、秘密情報を含み得るため非公開です。なお、各言語ツールのロックや期限・容量掃除、シグナル伝達、環境設定の反映、systemd タイマー動作、Rust での sccache 共有と成果物維持といった基本機能の単体テスト（12 項目）および動作確認は完了しています（すべての実案件やフレームワークでの動作を保証するものではありません）。

## 根拠リンク
- https://doc.rust-lang.org/cargo/reference/build-cache.html
- https://github.com/mozilla/sccache/blob/main/docs/Rust.md
- https://docs.astral.sh/uv/concepts/cache/
