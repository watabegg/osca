# TODO: ビルドの負荷制御

> 運用契約: このファイルを再作成しない。in-place 更新のみ。再開時は、まず本ファイル全文と計画書の「Hard Gate」「Out of scope」および現在 Step の本文を再読し、現在位置を1行で宣言してから作業する。

- 計画書: `docs/plans/build-limits-plan.html`
- 表示の正（UIモック）: `なし`
- goal prompt: `なし`
- 計画検証日時: 2026-12-25 00:33 JST（base: main@21ce4d2。鮮度チェックを実施したら更新する）
- アクティブタスク: 実装・実機検証完了。2026-12-25 01:01 JST
- ステータス凡例: `[ ]` 未着手 / `[x]` 完了 / `[!]` blocked（理由必須） / `[-]` cancelled（理由必須）
- 完了条件: 全行が `[x]` または `[-]` に消し込まれていること。未消し込みのままの完了報告は禁止。
- cancelled の扱い: `[-]` にはユーザー指示または計画改訂に紐づく理由が必要。`[-]` が1件でもあれば完了報告は「完了（一部取消あり）」とし、取消一覧を明記する。
- 非冪等タスク（migration、データ更新、外部 API 書き込み）は、実行直前にタスク行へ「実行開始」を追記してから実行する。再開時、先頭の未完了タスクが非冪等なら副作用の有無を確認してから再実行する。
- 計画に無い問題や設計変更が必要な発見があったら、実装範囲を黙って広げない。該当タスクを `[!]` にし、計画書を改訂してから再開する。

## Hard Gate 一覧

| Step | Command | Expect | 結果 |
| --- | --- | --- | --- |
| 1 | `python3 -B -m unittest -q test_build_policy` | 終了0 | PASS |
| 2 | `python3 -B -m unittest -q test_build_queue test_process_runner` | 終了0 | PASS |
| 3 | `python3 -B -m unittest -q test_build_scope test_process_runner` | 終了0 | PASS |
| 4 | `python3 -B -m unittest -q test_sccache_scope` | 終了0 | PASS |
| 5 | `python3 -B -m unittest -q && SBC_LIVE=1 python3 -B -m unittest -q test_build_live` | 終了0 | PASS |

FAIL時は次へ進まず、未解決点と結果を更新する。

## Unclear Points 要約

2枠・8CPUで有効化。別の隔離環境でのuser bus可否と、任意のnpmスクリプト内部の常駐動作は環境依存。

## タスク

- [x] Step 1　`manager.py、config.example.json` build_limitsの型・範囲と既定値を検証（G1）
- [x] Step 1　`build_policy.py、test_build_policy.py` コマンドを分類し子の環境を作る（G1）
- [x] G1　`python3 -B -m unittest -q test_build_policy`
- [x] Step 2　`build_queue.py、test_build_queue.py` 受付順と空き枠をflockで管理（G2）
- [x] Step 2　`launcher.py、process_runner.py` 共有ロック前に入場しguardianに枠FDも渡す（G2）
- [x] G2　`python3 -B -m unittest -q test_build_queue test_process_runner`
- [x] Step 3　`install.py、build_scope.py` ユーザー用sbcbuild.sliceを生成し反映（G3）
- [x] Step 3　`process_runner.py、test_build_scope.py` 実行許可前に子PIDをscopeに登録（G3）
- [x] G3　`python3 -B -m unittest -q test_build_scope test_process_runner`
- [x] Step 4　`build_scope.py、launcher.py` Rustの共有ロック下でサーバー所属を検査（G4）
- [x] Step 4　`manager.py、test_sccache_scope.py` 掃除の停止処理と再起動を検証（G4）
- [x] G4　`python3 -B -m unittest -q test_sccache_scope`
- [x] Step 5　`manager.py、test_build_jobs.py` jobsとJSONを追加（G5）
- [x] Step 5　`README.md、test_build_live.py` 運用手順と実機試験を整備（G5）
- [x] G5　`python3 -B -m unittest -q && SBC_LIVE=1 python3 -B -m unittest -q test_build_live`
- [x] 実機　observeで3言語の対象判定を別起動のランチャーで照合。既存の別セッションは読み取りのみ。
- [x] 実機　専用unitとsccacheの所属を確認
- [x] 実機　enforceで3言語混在時の待機順とCtrl-Cを確認
- [x] 実機　同条件3回の応答時間、メモリ、CPU、Swapを比較
- [x] 実機　既存処理を止めずにoffへ戻す手順を検証


## 実機記録（2026-12-25）

- `SBC_LIVE=1 SBC_TEST_INSTALLED=1 python3 -B -W error::ResourceWarning -m unittest -q` で79件成功。50%の一時sliceで2処理の合計は0.508 CPU。親のSIGKILL後も残ったワーカーが終わるまで枠を保持した。
- 専用sliceのcpu.maxは800000 100000。sccacheとキャッシュミス時のrustcがともに内部。pnpm testの所属も確認。切り戻しは一時設定で確認した。
- 小規模なCargo・Go・npmテスト（各300ms待機）を温めてから3回ずつ交互に測定。完了時間の中央値はoff 0.66秒、enforce 1.15秒。3件目が待機した。軽いコマンドの起動時間の中央値は1.27ms / 1.20ms。ホスト全体のCPUアイドル中央値は55% / 55%、利用可能メモリの最小値は11043 / 11063 MiB。スワップイン合計は242 / 7356ページ、アウトはともに0。並行作業があり、重い実ビルドの性能差は判断できない。
- 別セッションのlzkfベンチマークは明示的なBUILD_CACHE_BYPASS=1を確認。専用scopeで動いており、新しい枠と上限の対象外。
