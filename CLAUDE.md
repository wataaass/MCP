@DECISIONS.md

# 作業のしかた

- 設計は `docs/DESIGN.md`。変えるときは、先に本人へ確認する
- 確認は `./check.sh`（整形、clippy、テスト、ベンチマーク、ライセンス表記）。CI も同じものを3つの OS で回す
- 要約や `read_result` を変えたら `cargo run --release --example bench > docs/BENCHMARK.md` で表を作り直し、増えた行がないか見る
- 実際の AI での計測（`examples/agent`）は利用枠を使うので、本人に確認してから回す。結果は `docs/AGENT.md`。難しい問題は末尾に `hard`、手順の記録は `AGENT_LOG=フォルダー`
- 依存を変えたら `cargo run --example licenses > THIRD-PARTY-LICENSES.txt` で表記を作り直す
- `src/proxy/filter.rs` は入出力をしない。書き換える必要のないメッセージは、元のバイト列のまま流す
- AI と利用者に見せる文（ツールの説明、CLI、エラー）は英語、README も英語、開発用の文書は日本語
- リリース（版のタグの push）は、本人の指示があるまでしない。配布の設定は `dist-workspace.toml` を直して `dist generate`
- ベンチマークのデータに、実在の人やサービスの応答を入れない
