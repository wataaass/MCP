# resultlens

MCP サーバーの大きな応答を手元で圧縮し、AI が必要な部分だけ取り直せるようにするローカルプロキシ。Rust の単一バイナリで、設定した MCP サーバー以外には何も送らない。

> 開発中（v0.1 前）。いま使えるのは、サーバーを1つずつ包む `wrap` だけ。

## 使い方

```bash
cargo install --git https://github.com/wataaass/MCP resultlens
```

MCP の設定で、元のコマンドの前に `resultlens wrap --name 名前 --` を付ける。

```json
{
  "mcpServers": {
    "github": {
      "command": "resultlens",
      "args": ["wrap", "--name", "github", "--", "npx", "-y", "some-mcp-server"]
    }
  }
}
```

ツール名は変わらないので、`mcp__github__...` の許可・拒否ルールはそのまま効く。約 4,000 トークンを超えた応答だけが要約に変わり、AI は追加された `read_result` で続きを読む。`--name` には設定と同じサーバー名を書く。

- 元の結果はメモリにだけ、最大1時間・合計約 64 MB まで置く。ディスクには書かない
- エラー、画像、小さな応答には手を加えない

### リモートのサーバー

HTTP で提供されるサーバーは、コマンドの代わりに `--url` を渡す。トークンは環境変数に置き、その**名前**を `--bearer-env` に書く。

```json
{
  "mcpServers": {
    "github": {
      "command": "resultlens",
      "args": ["wrap", "--name", "github", "--url", "https://api.githubcopilot.com/mcp/", "--bearer-env", "GITHUB_TOKEN"],
      "env": { "GITHUB_TOKEN": "..." }
    }
  }
}
```

- `Authorization: Bearer` 以外のヘッダーで渡す秘密の値は、`--header-env "X-Api-Key=変数名"` にする。変数には値の全体を入れる
- 秘密でないヘッダーは `--header "名前: 値"` で足せる。コマンドの引数は他のプログラムからも見えるので、秘密の値は書かない
- 対応するのは Streamable HTTP。ブラウザでのログイン（OAuth）と、古い HTTP+SSE には未対応

### 設定（任意）

`~/.config/resultlens/config.toml`（Windows は `%APPDATA%\resultlens\config.toml`）に書く。全サーバー共通で、書き間違いがあれば起動しない。

```toml
threshold_tokens = 4000            # これを超えた応答を要約する

[policy]
read_only = true                   # 読み取り専用と宣言されたツールだけを使わせる
allow = ["github.create_issue"]    # read_only の例外
deny  = ["github.delete_*"]        # 常に禁止。allow より優先

[tools."github.get_file_contents"]
compress = false                   # このツールは要約しない
```

ルールは `サーバー名.ツール名` で書き、`*` が使える。1つのサーバーだけなら、`wrap` に `--read-only` を付けてもよい。

禁止したツールは AI から見えず、呼んでも実行されない。ただし、これは誤操作を防ぐもので、悪意あるサーバーからは守れない。読み取り専用かどうかはサーバーの自己申告で、プロンプトやリソースは対象外。

### 削減量を見る

```bash
resultlens stats --days 7
```

記録するのは、時刻、サーバー名、ツール名、トークン数だけ。引数や結果は残さない。`wrap` に `--no-stats` を付けるか、設定に `stats = false` と書けば止まる。

## 効果

[docs/BENCHMARK.md](docs/BENCHMARK.md) に、不利な場面も含めた表がある。一覧から一部を読む場面では、トークンが 8〜9 割減る。逆に、全文や全項目が必要な場面では 1〜2 割増え、往復が増える分、費用の試算は 2 倍を超える。AI を動かした成功率の計測はこれから。

## 開発

```bash
./check.sh
```

## 制作情報

- 制作期間: 2026-12-24 〜（制作中）
- 使った AI ツール: Claude Code
- AI の役割と自分の役割:（自分: 方針と仕様の決定 / AI: 調査、設計案、実装、テスト）

## 設計上の判断

- レスポンス圧縮を主役にした。ツール定義の遅延読み込みは、主要なクライアントが自前で備えているため
- サーバーを1つずつ包む形にした。まとめると名前が変わり、既存の権限ルールが外れるため
- stdio は SDK を通さず、行をそのまま流す。未知の項目を落とさず、仕様が変わっても壊れにくいため

理由の詳細は [DECISIONS.md](DECISIONS.md) と [docs/DESIGN.md](docs/DESIGN.md) にある。
