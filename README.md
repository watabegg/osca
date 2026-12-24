# 共有ビルドキャッシュ運用ガイド

利用者 watabegg の個人 PC（Ubuntu x86_64）において、人とエージェントによるビルドの重複とディスク容量の浪費を防ぐための共有ビルドキャッシュ運用ガイドです。キャッシュの保存先は既定で `~/.cache/build-cache/`、設定は `~/.config/build-cache/config.json`、実装は `~/.local/share/build-cache/`、日常の操作コマンドには `build-cache` を使用します。

## このPCの稼働版

Rustのリリースビルドを `~/.local/share/sbc-releases/rust-<commit>` に固定し、`~/.local/share/build-cache` から参照します。作業ツリーの変更は稼働版に反映されません。CLI、PATH上のラッパー、自動掃除が同じ版を使います。

- `build-cache doctor` で実行ファイル、CPU上限、sccacheの所属と直近の負荷判定を確認できます。`build-cache jobs` は受付状況、`build-cache stats --since 24h` は実行記録の集計です。
- このPCの `~/.local/state/build-cache/pressure-mode` は `admission` です。通常2枠、混雑時1枠、深刻なメモリ不足時は新規受付を保留します。処理中のジョブは継続します。CPU上限は合計800%です。
- `build-cache clean --summary --json` で削除予定を確認できます。定期掃除は既存のユーザータイマーを使います。

## 開発中のRust版を1コマンドだけ試す

検証用スクリプトは呼び出したコマンドとその子だけに開発版のPATHを渡します。初回とソース更新後に `prepare` を実行してください。

```bash
preview=~/shared-build-cache/scripts/preview.sh
"$preview" prepare
"$preview" doctor
"$preview" -- cargo check --locked
"$preview" run --kind batch -- npm run build:prod
"$preview" jobs
"$preview" stats --since 24h
```

Rustの稼働版と開発版は設定、待ち行列、キャッシュ、CPU制限用のsliceを共有します。満員・期限切れなどで75が返ったら `build-cache jobs` を確認してください。

- `build_limits.mode=enforce` のとき、検証用スクリプトでは負荷を既定で観測だけにしています。`SBC_PREVIEW_PRESSURE=admission "$preview" -- cargo check` で負荷に応じた新規受付の縮小・保留を試せます。実行中の処理は止めません。
- Python版で制限も外れる `BUILD_CACHE_BYPASS=1` は、Rust版ではキャッシュ環境変数の上書きだけを止めます。負荷制限の解除は `BUILD_CACHE_LIMITS=off` です。
- `sccache-outside` は既存サーバーがCPU制限の外にいるという警告です。プレビューはサーバーを再起動しません。

このPCで `bash scripts/bench.sh --queue` を実行したところ、32件を10秒待たせた間のCPU時間の増加は計測分解能未満、合計PSSは約11.2MiB、FDは合計225本でした。先行処理に終了を指示してから次の短い処理が完了するまでのp95は7.8msでした。

### Rust版の導入試験と復旧

一時HOMEでの導入試験には、リポジトリ直下の `target/debug/build-cache` を使います。`install` は事前確認、`install --apply` は設定の反映です。Goの一時ディレクトリは導入時に作成し、消えていればGoの実行時に再作成します。

- 途中で強制終了した場合は、同じHOMEで `target/debug/build-cache install --recover` を実行します。設定とリンクを導入前に戻します。中断後に編集されたファイルは保持され、競合が残る間は再導入を止めます。
- `~/.config/build-cache/pending-install.json` には復旧に必要な設定内容が含まれます。共有や手動削除は避けてください。復旧後もバックアップと作成済みの世代ディレクトリは残ります。
- 既存のsystemdユニットが生成内容と異なる場合は導入を中止します。保存先変更時には、SBCが追加した記録がある書き込み先だけをCodexの許可リストから外します。

---

## 旧Python版の運用資料（切り戻し時のみ）

以下は旧版の仕様です。Rust稼働中は旧版の導入手順を実行しないでください。

## リポジトリ管理と再導入手順

本構成は全 OS 向けの汎用インストーラーではなく、Ubuntu x86_64、Bash、user systemd、Python 3.11+、既存の Codex（`~/.codex/config.toml`）や Claude（`~/.claude/settings.json`）、uv を前提とした当 PC 向けの設定です。

実装コードは GitHub のプライベートリポジトリ `watabegg/shared-build-cache`（ローカル配置: `~/shared-build-cache`）で管理し、検証中は `~/.local/share/build-cache` を `~/.local/share/sbc-releases/<commit>` 内のPython版に固定します。リポジトリでは `README`、`manager.py`、`launcher.py`、`process_runner.py`、`tool_resolution.py`、テストファイル（`test_*.py`）、`install.py`、`bootstrap.py`、`config.example.json`、`.gitignore` を追跡します。`bin/`、`wrappers/`、キャッシュ本体、認証情報、実設定バックアップ、作業用原稿、および `.env` や `.env.*` ファイルは Git 対象外として除外しています（インストーラーによるラッパー生成や設定バックアップの書き込みなど、実行時の必要な配置は行われます）。なお、`.env` および `.env.*` ファイルは読み書き・編集の対象としません。

作業用の `~/shared-build-cache` を編集しても、固定した稼働版には反映されません。

- **新規取得とセットアップ**:
  `gh repo clone watabegg/shared-build-cache ~/shared-build-cache; cd ~/shared-build-cache; python3 bootstrap.py`
  `bootstrap.py` および `install.py` は、インポート時に副作用を持ちません。`bootstrap.py` は既存の `config.json` を保持し、未作成の場合のみ `config.example.json` から生成します。sccache 未導入時のみ公式 0.18.0 バイナリを SHA256 照合して取得します。
  設定の反映や更新には `python3 ~/.local/share/build-cache/install.py` を実行します。変更処理の実行前に事前検証（preflight check）を行いますが、完全なトランザクション（不可分性）を保証するものではありません。変更前設定バックアップは `state_dir/backups/install-<random>/manifest.json` に非公開パーミッションで固有に保存されます。
- **テスト方法**:
  リポジトリ内のすべてのテスト（`test_*.py`）を検出・実行するため、`python3 -B -m unittest -q` の実行を推奨します。ResourceWarning をエラーとして扱う場合は、`python3 -B -W error::ResourceWarning -m unittest -q` を実行します。

## 対象範囲と除外対象

- **Go**: `GOCACHE`、`GOTMPDIR`、`GOLANGCI_LINT_CACHE` を共通化します。`GOMODCACHE` は従来の `~/go/pkg/mod` に固定保持し、40GiB 掃除の対象外とします。
- **Rust**: `CARGO_BUILD_BUILD_DIR` を共通 root 配下の `rust/build/{workspace-path-hash}` に集約します。同一ワークスペースは人とエージェントで共用し、別ワークスペースの中間生成物は隔離します。完成品 `target/` は従来位置を維持します（Cargo 1.96.1 で別置きと最終 lib 維持を実証）。`CARGO_INCREMENTAL=0` を前提に sccache 0.18.0（単独 8GiB）でコンパイル結果を共用します。
- **Node / Python**: `npm_config_cache`、`TURBO_CACHE_DIR`、`PIP_CACHE_DIR`、`UV_CACHE_DIR` を設定して共通化します。
- **対象外**: pnpm コマンドはロック対象ですが、パッケージストアは従来の共有保存先で保持し 40GiB 掃除の対象外です。Cargo registry/git、Go モジュールソース、`node_modules`、`venv`、Next.js の `.next` など各プロジェクト固有の成果物、Docker、会話履歴、`.env` および `.env.*` ファイルは対象外です。すべての言語やフレームワークへの自動対応を保証するものではありません。

## 環境設定とランチャー

Bash（`.bashrc` / `.profile` / `BASH_ENV`）、Codex（`shell_environment_policy.set`）、Claude（`env`）、systemd ユーザーマネージャー環境に同一値を設定し、Go/Cargo にはネイティブ設定も追加します。設定変更時は `python3 ~/.local/share/build-cache/install.py` で再反映します。

- **環境変数の累積管理と削除反映**:
  インストーラーは過去から現在までに管理した環境変数キーを `managed-environment.json` に累積記録します。設定変更前に保留中の所有キーを永続保存し、systemctl の反映成功まで `managed-environment.json` の記録上で直近の正常な環境を維持します。再試行時は、途中で失敗した前回のインストールで残ったキーも削除します。設定から除外された古い管理対象キーは、Codex、Claude、systemd マネージャー、生成されたシェルスクリプトや `environment.d`、Go/Cargo のネイティブ設定から自動的に削除されます。管理外の無関係な環境変数キーには手を加えません。
  各設定ファイルは同階層の一時ファイルへの書き込みと fsync を経て `os.replace` によりアトミックに置き換えられ、元のパーミッションを保持します。各書き込みの前には非公開のバックアップとマニフェストが保存されます。TOML 設定では文全体の構文を解析し、複数行の配列や文字列、引用符付きのテーブルやキーに対応します。ただし、アトミック性はファイル単位であり、全設定を横断するトランザクションを保証するものではありません。
  既存の稼働中プロセスに対して遡及的な変更は行われませんが、ランチャーラッパーが次回起動された際に、削除済みの管理対象キャッシュ環境変数を環境から自動で除去します。`BUILD_CACHE_BYPASS=1` による個別の環境変数オーバーライドはそのまま保持されます。
- **ツールの直接解決（`tool_resolution`）とランチャー配置**:
  `PATH` 先頭の `~/.local/share/build-cache/wrappers` には、拡張可能な対応候補のうち現在 `PATH` 上に存在する実ツールのランチャーのみを配置します（現環境では go、cargo、npm、npx、pnpm、uv、uvx、golangci-lint が有効。未導入の pip、pip3、turbo はランチャー未配置ですが、環境変数は設定済みです）。
  ランチャー、セットアップ、`bootstrap.py` では共通の `tool_resolution` 機構を使用します。mise のシンボリックリンクやカスタム shim ディレクトリエイリアスを自動検出し、実行ファイルの実体を直接解決します。明示的に非アクティブであり、かつ mise のシステムフォールバックが許可されている場合のみフォールバックを行い、その他のエラーやタイムアウトが発生した場合は意図しない別ツールのバージョンを実行することを防ぐためエラー終了します。循環防止のための再帰呼び出し制限（`BUILD_CACHE_LAUNCH_DEPTH` 16 段）は、`BUILD_CACHE_BYPASS=1` による迂回時を含めて維持されます。
- **プロセス管理（`process_runner`）とロック**:
  ツールの実行は共有の `process_runner` が管理し、同一プロセスグループ内の子孫プロセスを監視してシグナルを転送します。Ctrl-Z や `fg` によるシェルのジョブ制御は停止・再開の引き継ぎにより維持されます。親プロセスの終了前に残存プロセスを停止させ、元の終了コードを維持して復帰します。
  `pass_fds` を伴う実行では、ツールの起動前に別セッションでリース監視役（guardian）を開始します。guardian が元のプロセスグループ ID と開始時刻を登録した後にツールが実行されます。スーパーバイザーの稼働中はパイプ待機し、パイプ切断（EOF）を検知すると同一プロセスグループを走査して所属メンバーがいなくなるまでロックのリースを保持するため、`close_fds=True` で起動された孫プロセスも保護されます。ただし、guardian 自体が同時に強制終了された場合は保証外です。また、`setsid` などによりプロセスグループ外へ切り離されたデーモンプロセスは独自にライフサイクル管理を行う必要があります（sccache は後述の `stop-server` により制御）。なお、任意の子孫プロセスの完全な追跡や、あらゆる OOM（メモリ不足）の防止を保証するものではありません。
  実行中は対象ファミリー（言語・ツール群）のみの共有ロックを取得し（`pnpm exec` などの子コマンドも親 pnpm のロック対象）、排他ロックを用いる掃除と競合した場合は掃除を次回へ繰り越します。絶対パス直接起動や外部環境の独自設定は保護・共通化の対象外（通常は `PATH` 上のコマンドを利用）です。

## 自動掃除と容量管理

ユーザータイマー `build-cache-clean.timer` が 0 時から 3 時間ごとに、最大 5 分ずらして実行します。PC の停止中に予定時刻を過ぎた場合は、次のログイン時などに実行します。削除範囲は設定の `root` 内に限ります。

- 定期掃除は Go の終了を最長 30 分待ってから走査します。待機中はロックを保持しません。走査後も使用中のツール群は次回に繰り越します。
- 7 日間未使用のキャッシュを削除し、合計が 40 GiB を超えていれば古い順に削除します。通常は直近 24 時間分を保護します。
- 走査時に管理対象が 40 GiB を超え、かつ同じファイルシステムの空きが 40 GiB 未満なら、目標に収まるまで `GOCACHE` に限り保護期間を 6 時間に短縮します。この条件で追加される削除候補は `pressure` と表示します。`low_space_threshold_bytes` が 0 または未設定なら短縮しません。
- Go の実行ファイルを含む `<64桁のハッシュ>-d` ディレクトリは、中身も含めて使用時刻を判定します。
- `npx -y @modelcontextprotocol/server-postgres`（`--yes` やバージョン指定も可）は、設定に `npx-mcp` がある場合、専用のキャッシュとロックを使います。既に動いているサーバーは終了まで元の Node ロックを保持します。
- **判定単位とエラー処理**: Go はエントリ単位 mtime（Go 自体が利用時に更新）、Rust はワークスペースごと、他（npm, pip, uv, Turbo, sccache）はキャッシュ全体単位です。判定にはファイル atime/mtime とランチャーマーカーを用い、内容スキャンや厳密な全アクセス追跡（OS 精度は日単位程度）は行いません。マーカー読み取りにおいてファイル不在以外のエラーが発生した場合は、安全側に倒してエラーとして処理し、当該単位の掃除をスキップします。
- **ファミリーロックとタイムアウト**: 掃除実行時は、現在掃除を行っているファミリーのロックのみを取得します。ネイティブコマンドの実行は 60 秒でタイムアウトし、ロックを解放する前にプロセスグループを確実に停止します。ただし、終了できないカーネル I/O 待ちが発生している場合は、プロセスの終了が遅延する可能性があります。
- **安全な隔離・削除手順**:
  削除対象に選定されたファイルやディレクトリツリーは、同一親階層の専用一時ディレクトリ `.build-cache-clean-<UUID>` へアトミックなリネームによって隔離されます。隔離後に inode やフィンガープリントを再検証し、捕捉に成功したオブジェクトのみを削除します。これにより、公開パスが再作成されても掃除処理が誤って新しいパスへ向けられることはありません。
  uv のキャッシュ掃除では、`/proc/self/fd/N` を通じてディレクトリのファイルディスクリプタを固定（ピン留め）した状態で、公式のネイティブコマンド `uv cache clean` を実行します。
  掃除処理が失敗した場合は、新しく作成されたデータを上書きすることなく、隔離先に残ったディレクトリを元のパスへ戻します。公開パスと競合した場合はデータを保持したまま復旧先の位置を報告します（ネイティブコマンドやツリー削除によって既に削除されたデータは復元できません）。なお、同一ユーザー権限による悪意のある任意の攻撃が不可能であるとは主張しません。
- **ツール連携**: sccache は Rust 非使用時にサーバーを停止（`stop-server`）して掃除します。ツール側の自動掃除により、全体の TTL より早くデータが消滅する場合もあります。

## 運用コマンドと例外

- `build-cache status`: 容量確認（`--json` で JSON 出力）
- `build-cache clean`: 削除予定の dry-run。削除予定バイト数（planned bytes）のサマリーを表示
- `build-cache clean --summary --json` で個別の操作一覧を省き、件数と容量を確認できます。
- `build-cache clean --apply`: 実際の削除を実行。削除成功（removed）、スキップ（skipped）、エラー（errors）を区別して報告
- `systemctl --user list-timers build-cache-clean.timer`: タイマー予定確認
- `journalctl --user -u build-cache-clean.service -n 30`: ログ確認
- `systemctl --user disable --now build-cache-clean.timer`: 自動掃除停止

既存ターミナルは `source ~/.config/build-cache/shell.sh`、エージェントは再起動で反映します（通常手作業での環境変数指定は不要）。
一時例外は `BUILD_CACHE_BYPASS=1` と必要な環境変数を明示し、設定強制とロックのみを迂回します（シェルやネイティブ設定は解除されず、独自キャッシュ作成時は要後始末）。通常利用で `BUILD_CACHE_LAUNCH_DEPTH` を手動設定する必要はありません。

## 根拠リンク

- https://doc.rust-lang.org/cargo/reference/build-cache.html
- https://github.com/mozilla/sccache/blob/main/docs/Rust.md
- https://docs.astral.sh/uv/concepts/cache/

## ビルドの負荷制御

`build-cache jobs` で実行中・待機中のビルド、CPU上限、sccacheの所属を確認できます。`build-cache jobs --json` も利用できます。PIDはランチャーのものです。コマンドの引数や作業場所は保存しません。

`~/.config/build-cache/config.json` の `build_limits` は省略時に無効です。既存の設定に追加する例を示します。

```json
"build_limits": {
  "mode": "observe", "slots": 2, "wait_seconds": 300,
  "cargo_jobs": 4, "test_threads": 4, "go_procs": 2, "cpu_percent": 800
}
```

1. `observe` では対象コマンドだけを標準エラーに出力します。通常使う端末で、対象のコマンドと常駐スクリプトを確認します。
2. `python3 -B install.py --slice-only` でユーザー用の `sbcbuild.slice` を反映します。既存の同名ファイルが管理外なら停止します。CPU上限の変更時にも実行します。
3. ビルドが終了してから `enforce` に変更します。次回起動から有効です。既に動いている処理はそのまま続きます。sccacheが `outside` の場合は既存サーバーの利用終了を待ちます。サーバー終了後、管理下のCargoが最初に起動すると同じsliceを継承します。通常の掃除の際にもRust利用中の排他制御を維持します。
4. 切り戻しは `off` に変更します。個別に外す場合は `BUILD_CACHE_LIMITS=off` で実行します。既に所属するsliceの制限と通常のキャッシュ保護は残ります。専用unitを削除する場合は待機・実行中の処理とsccacheの終了後にバックアップから復元し、`systemctl --user daemon-reload` を実行します。旧コードへ戻す前に設定キーも削除します。

| PATH上のコマンド | 枠を使用する操作 |
| --- | --- |
| cargo | build、test、check（b、t、cも可）、clippy、bench、install |
| go / golangci-lint | build、test、install、vet / run |
| npm / pnpm | ci、install、i、test、t、runまたはrun-script経由のbuild、test、lint、typecheck、pnpmの同名短縮形 |

枠は全言語で共有します。待ち時間を超えると終了75、待機中のCtrl-Cは130です。親が枠を持つ間、子のラッパーは同じ枠を使います。CargoとGoの並列度は明示した環境変数を優先します。Goの既存の `agent-go-build` のロック待ちは別に発生します。Nodeのworker数はスクリプト次第です。

未知のコマンド、明示的なwatch、dev、start、npxは枠を取りません。ただし `npm test` の中で自動的にwatchが始まる場合は枠を使用し続けます。管理外からの絶対パス起動や外部のデーモンは制御できません。ユーザーのsystemdに接続できない場合は警告を出し、キューと並列度の設定だけで続行します。CPUQuotaは全員のCPU時間に対する上限であり、メモリや瞬間的なCPU使用率を制限しません。

`SBC_LIVE=1 python3 -B -m unittest -q test_build_live` は一時sliceのCPU使用量を測ります。専用unit反映後は `SBC_TEST_INSTALLED=1 python3 -B -m unittest -q test_build_integration` でダミーの3言語ツールを動かし、実際の所属とキューを検証できます。
