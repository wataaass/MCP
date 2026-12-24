@DECISIONS.md

# 作業のしかた

- 設計は `docs/DESIGN.md`。変えるときは、先に本人へ確認する
- 確認は `./check.sh`（整形、clippy、テスト、ベンチマーク）。CI も同じものを3つの OS で回す
- 要約や `read_result` を変えたら `cargo run --release --example bench > docs/BENCHMARK.md` で表を作り直し、増えた行がないか見る
- `src/proxy/filter.rs` は入出力をしない。書き換える必要のないメッセージは、元のバイト列のまま流す
- AI と利用者に見せる文（ツールの説明、CLI、エラー）は英語、開発用の文書は日本語
- ベンチマークのデータに、実在の人やサービスの応答を入れない
