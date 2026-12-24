# TODO: SBCのRust移行と負荷制御

> 運用契約: このファイルを再作成しない。in-place 更新のみ。再開時は、まず本ファイル全文と計画書の「Hard Gate」「Out of scope」および現在 Step の本文を再読し、現在位置を1行で宣言してから作業する。

- 計画書: `docs/plans/rust-migration/rust-migration-plan.html`
- 表示の正（UIモック）: `なし`
- goal prompt: `なし`
- 計画検証日時: 2026-12-25 02:06 JST（base: main@fa9bf28。鮮度チェックを実施したら更新する）
- アクティブタスク: このPCへのRust版切替を実行開始。旧版 fa9bf28 は切り戻し用に保持。
- ステータス凡例: `[ ]` 未着手 / `[x]` 完了 / `[!]` blocked（理由必須） / `[-]` cancelled（理由必須）
- 完了条件: 全行が `[x]` または `[-]` に消し込まれていること。未消し込みのままの完了報告は禁止。
- cancelled の扱い: `[-]` にはユーザー指示または計画改訂に紐づく理由が必要。`[-]` が1件でもあれば完了報告は「完了（一部取消あり）」とし、取消一覧を明記する。
- 非冪等タスク（migration、データ更新、外部 API 書き込み）は、実行直前にタスク行へ「実行開始」を追記してから実行する。再開時、先頭の未完了タスクが非冪等なら副作用の有無を確認してから再実行する。
- 計画に無い問題や設計変更が必要な発見があったら、実装範囲を黙って広げない。該当タスクを `[!]` にし、計画書を改訂してから再開する。

## Hard Gate 一覧

| Step | Command | Expect | 結果 |
| --- | --- | --- | --- |
| 1 | `bash tests/release.sh && bash scripts/baseline.sh --check` | 終了0。壊した候補版の採用0件、旧版復帰後のCLI差分0件 | PASS |
| 2 | `cargo test --locked --test dispatch && bash scripts/bench.sh --check` | 終了0。同じ実ツール・同じ出力で30組の追加時間の中央値10ms以下、p95が25ms以下を目標に判定 | PASS |
| 3 | `cargo test --locked --test supervision --test admission --test burst` | 終了0。二重入場0、順序違反0、残留票0、32待機の定常時に周期走査0、満員75、Ctrl-C 130 | PASS |
| 4 | `cargo test --locked --test mixed && cargo test --locked --test scope -- --ignored` | 終了0。一時50%で合計0.35〜0.65 CPU、別セッション化した子も内部、サーバー残存時も枠解放、bus拒否時に再実行0 | PASS |
| 5 | `cargo test --locked --test stats --test overhead && bash scripts/bench.sh --queue` | 終了0。定常待機32件10秒の合計CPU時間100ms以下、PSS合計128MiB以下、解放から次の許可までp95が50ms以下を初期予算とする | PASS |
| 6 | `cargo test --locked --test pressure --test adaptive` | 終了0。通常→混雑→危険→回復で上限2→1→0→1→2。古い保留は破棄、他の待機者による定期計測0 | PASS |
| 7 | `cargo test --locked --test cleanup --test install && bash scripts/verify-release.sh` | 終了0。削除候補の差0、対象外の変更0、Pythonを置かない一時環境で導入・起動・復旧成功 | PASS |

FAILのまま次に進まない。

## Unclear Points 要約

着手ブロッカーなし。正式名称は保留。負荷閾値、各端末のbusとサーバー負荷の帰属は§6参照。

## タスク

- [x] 基準SHAと作業ツリーを確認し `python3 -B -m unittest -q` を実行

### Step 1　稼働版を先に固定する

- [x] `scripts/release.sh、tests/release.sh` 版別の配置と復旧を一時HOMEで試す（G1）
- [x] `scripts/baseline.sh、scripts/bench.sh、tests/dispatch.rs` 現行CLIの主要キー、引数、終了値、起動時間を検査（G1）
- [x] G1　`bash tests/release.sh && bash scripts/baseline.sh --check`

### Step 2　Rustの入口を作り、軽いコマンドを短縮する

- [x] `Cargo.toml、Cargo.lock、src/main.rs、src/config.rs` RustのCLIと互換設定読込を追加（G2）
- [x] `src/resolve.rs、tests/dispatch.rs、scripts/bench.sh` mise・rustup・PATH・終了値を照合（G2）
- [x] G2　`cargo test --locked --test dispatch && bash scripts/bench.sh --check`

### Step 3　監視役を維持し、待機を終了通知へ変える

- [x] `src/runner.rs、src/guardian.rs、tests/supervision.rs` 子の状態変化をSIGCHLDとwaitidで処理し、監視役はパイプで待つ（G3）
- [x] `src/queue.rs、tests/admission.rs、tests/burst.rs` 専用FIFOと上限付き受付を実装（G3）
- [x] G3　`cargo test --locked --test supervision --test admission --test burst`

### Step 4　未知の処理を保護し、キャッシュの例外を分離する

- [x] `src/policy.rs、src/scope.rs` 照会・単発・未分類を分け、枠と独立してscopeへ登録（G4）
- [x] `tests/scope.rs、tests/mixed.rs` 別セッション、入れ子、BYPASS全組合せを確認。既存sccacheの範囲外警告は実機doctorで確認（G4）
- [x] G4　`cargo test --locked --test mixed && cargo test --locked --test scope -- --ignored`

### Step 5　調査に必要な時だけ記録・集計する

- [x] `src/events.rs、src/cli.rs、tests/stats.rs` jobs、stats、doctorと保持期限を追加（G5）
- [x] `tests/overhead.rs、scripts/bench.sh` FD・PSS・CPU・待機解除時間を測定（G5）
- [x] G5　`cargo test --locked --test stats --test overhead && bash scripts/bench.sh --queue`

### Step 6　負荷に応じた受付を記録し、固定設定と比較する

- [x] `src/pressure.rs、tests/pressure.rs` 負荷判定を入力と時刻から決める（G6）
- [x] `tests/adaptive.rs、tests/fixtures/pressure/` 負荷判定の回復、欠測、期限を再生。満員はburstで別途検証（G6）
- [x] G6　`cargo test --locked --test pressure --test adaptive`

### Step 7　キャッシュ管理とインストールを移し、Python依存を外す

- [x] `src/cache.rs、src/clean.rs、tests/cleanup.rs` 走査、隔離、再検証、掃除処理を移植（G7）
- [x] `src/install.rs、src/bootstrap.rs、tests/install.rs` バックアップ、設定反映、世代リンクの手動復旧を一時HOMEで検証（G7）
- [x] `README.md、scripts/preview.sh、scripts/verify-release.sh` 操作手順と比較結果を固定する（G7）
- [x] G7　`cargo test --locked --test cleanup --test install && bash scripts/verify-release.sh`

### 段階導入と確認

- [x] 一時HOMEで開発版と稼働版の分離と復旧を確認
- [ ] 隔離した試験用PATHでBYPASSの旧動作と新動作を比較し、手順と管理ブロックを更新
- [ ] 各端末のdoctorとjobsで権限と所属を確認
- [x] 待機中のCPU・PSS・FD・待機解除時間を測る
- [ ] 先頭取消・SIGKILL・SIGSTOP・通知直前の終了・FD不足を再現
- [x] 単発64件、未分類の流入とwatch再開、満員への100・500・1000件を分けて測定（満員への追加は8並列）
- [ ] 旧版へ切替用ロックを先行配布して本番での二重受付を防止
- [ ] 旧票ゼロと世代照合を確認し、移行・切り戻しを両方向で試す
- [x] 混雑から回復までの入力を再生し、固定2枠と受付連動を5回ずつ比較する（判定ロジックのみ）
- [ ] CPUWeightの既定値と50を同一階層で比較し、未達なら既定値を維持
- [ ] 自動掃除を最後に切替。Pythonなしの起動・復旧を確認して旧実装を撤去
- [x] README.mdに測定結果、旧BYPASSとの違い、失敗時の対処を反映

### 検証版の記録

- `scripts/preview.sh prepare` 後、同じ入口で `-- cargo check --locked` と `doctor` を確認。通常のCLIはPython版 fa9bf28。試験用キューと混在させない。
- `cargo test --locked -- --include-ignored --test-threads=1 --nocapture` 27件成功。32待機の10秒間でCPU増分0 tick、PSS合計11512KiB、FD合計225、解放指示から後続終了までp95 7801µs。独立した50% scopeで0.512 CPU。既存sccacheは範囲外。
- `python3 -B tests/terminal.py` でCtrl-Z、bg、fg、Ctrl-Cを確認。Python既存試験は79件中78成功、1スキップ。
- 初回G7の候補比較は一時Goキャッシュに限定。下記の回帰試験で追加検証。

### CRV3 fa9bf28 作業ツリーの再確認

- [x] F-01 保護対象のリンク先と既存の親ディレクトリを検査。F-02、F-03 値付きオプションを判別。F-04 miseの引用符付き通知に対応。4件の再確認手順が成功。
- [x] 試験用の負荷値と実際のFIFOで受付枠2→1→0→1→2、待ち順と枠解放を確認。
- [x] ラッパーが作ったscopeで別セッションの子12件を1.5秒実行。親sliceは800000/100000、実測8.13コア、制限14周期。専用の無負荷時試験は tests/scope.rs の wrapper_cpu_quota。
- [x] PythonとRustでtree、children（深さ2）、uvの削除候補を比較し、Rust適用後に隣接ファイルの保持を確認。uvは代役の実行ファイルを使用。
- [x] 一時HOMEで無負荷時のPython→Rust→Pythonの手動切替と設定の一致を確認。Rust版同士では不正TOMLによる更新拒否、切戻しと再切替も確認。
- [x] Rust全33件、Clippy、fmt、端末試験、バージョン起動時間の予算を確認。本番切替、稼働中の世代間排他、設定一括復元、実負荷での閾値評価は引き続き保留。

### Rust版の新規導入と中断時の復旧

- [x] Go 1.27.3で一時HOMEに新規導入後、依存なしの小規模パッケージをビルド。GOTMPDIRを削除した後も再作成して成功。
- [x] 設定の変更を検知したsystemdユニットは上書きせず中止。Codexの書き込み許可は導入時に追加したものだけを追跡。
- [x] 世代リンク変更後のSIGKILLと再復旧、手動変更との競合、設定読込前のinstall --recoverを検証。停止中の電源断や稼働世代をまたぐ切替は対象外。
- [x] pidfdのENOSYS・EPERMを模擬して子終了まで待機することを確認。端末試験、Clippy、fmtとRustテスト41件成功。旧版比較2件と別途実行する6件は除外。

### 稼働版の切替

- 実行開始。2026-12-25、既存の設定・キャッシュ・ラッパー名・タイマー頻度を維持し、Rustリリース版と負荷連動を有効化。旧版の削除は行わない。
