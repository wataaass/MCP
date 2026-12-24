# 設計書

MCP サーバーの巨大なレスポンスを手元で圧縮し、AI が必要な部分だけ取り直せるようにするローカルプロキシ。Rust の単一バイナリで、外部への送信はしない。

数値はすべて 2026-12-24 時点の調査と試作による。トークン数は `o200k_base` での推定で、Claude の実際の数とは異なる。

## 1. 狙う範囲

ツール定義の節約だけでは差が出ない。Claude Code はツール検索が標準で有効で、出力も 25,000 トークンか 50,000 文字を超えるとファイルに退避する（[公式ドキュメント](https://code.claude.com/docs/en/mcp)）。Cursor も似た仕組みを持つ（[公式ブログ](https://cursor.com/blog/dynamic-context-discovery)）。

効くのは次の2つ。

- 数千〜約 25,000 トークンの、クライアントが何もしない大きさの JSON
- 出力の退避機能やファイル読み取りを持たないクライアント

「キャッシュして要約し、部分取得させる」仕組みは競合にもある（mcpproxy-go、MCP-SIPHON、jmunch-mcp など）。差は次の4点で付ける。

1. `structuredContent` も正しく圧縮する。本文だけ縮めても、こちらを読むクライアントでは減らない
2. 先頭の抜粋ではなく、全行を主要な列だけで見せる
3. 元のツール名と権限ルールを保つ
4. タスク成功率とセッション全体のトークンまで含めて計測し、不利な結果も載せる

## 2. 全体構成

```text
wrap（標準）: サーバーごとに1つ。名前と権限ルールはそのまま
  クライアント ⇄ [resultlens wrap] ⇄ github サーバー
  クライアント ⇄ [resultlens wrap] ⇄ notion サーバー

bundle（任意）: 遅延読み込みのないクライアント向け。全サーバーを束ねる
  クライアント ⇄ [resultlens bundle] ⇄ github, notion, ...

共通の中核: 要約 / キャッシュ / read_result / ポリシー / 統計
```

`wrap` を標準にする理由は権限にある。Claude Code の許可・拒否ルールは `mcp__github__create_issue` のようにサーバー名を含む。全部を1つに束ねると名前が変わり、既存の**拒否ルールまで一致しなくなる**。`wrap` ならサーバー名もツール名も変わらない。

短所は、サーバーの数だけプロセスと `read_result` が増えること。遅延読み込みのないクライアントで多数のサーバーを使うなら `bundle` を選ぶ。

### rmcp を使うか、自前にするか

| 部分 | 方式 | 理由 |
|---|---|---|
| `wrap` の stdio | 自前。JSON-RPC の行をそのまま流し、必要な応答だけ書き換える | 下記 |
| `bundle` | `rmcp` 3.17 | 複数サーバーの集約と、新旧プロトコルの仲介が要る |
| 配下への HTTP 接続 | `rmcp` の HTTP クライアント | ヘッダー認証と SSE を自作しない |

`rmcp` の型を通すと、未知のフィールドが落ち、未知の content 型では呼び出しごと失敗した。進捗トークンの付け替えや、新旧クライアントの仲介も必要になる。

行をそのまま流す試作では、2025-06-18 / 2025-11-25 / 2026-07-28 の3つの版すべてで初期化の応答が直結時と一致した（自作サーバーと公式の server-everything で確認）。クライアントとサーバーが直接交渉するので、仕様が変わっても壊れにくい。

書き換えるのは次だけ。

- `tools/list` の応答: 最後のページに `read_result` を足す。圧縮対象のツールから `outputSchema` を外す。ポリシーで禁止したツールを消す
- `tools/call` の要求: `read_result` には自分で答える。禁止ツールは拒否する
- `tools/call` の応答: しきい値を超えたら要約に差し替える

`outputSchema` を外すのは、仕様上、宣言したサーバーはそれに合う結果を返す義務があるため。要約を返すと違反になる。

中核は「メッセージを受け取り、メッセージを返す」関数にして、入出力から切り離す。将来 Streamable HTTP の口を足すときは入出力だけを増やす。2026-07-28 版で推奨された「状態は明示的な ID で渡す」形とも、結果 ID の仕組みは合っている。

### 依存 crate

| 用途 | crate |
|---|---|
| 非同期・プロセス | `tokio`、`process-wrap`（子プロセスを木ごと終了）、`which`（Windows の `npx.cmd` 対策） |
| MCP・HTTP | `rmcp`（TLS は `rustls` + `ring`） |
| JSON | `serde_json`（`raw_value`）と自前の木構造（数値を元の文字列のまま持つ） |
| CLI・設定 | `clap`、`toml` |
| トークン推定 | `tiktoken-rs` |

検索（BM25）、JSON パス、`*` の照合は小さいので自前で書く。`tantivy` は用途に対して大きい。

M2 時点のリリース版は 6.0 MB（Linux x64、HTTP なし）。大半は `tiktoken-rs` の辞書。

## 3. AI に見せるツール

### wrap: 元のツール + `read_result`

| 引数 | 型 | 意味 |
|---|---|---|
| `id` | 文字列（必須） | 結果 ID。例 `github-3` |
| `path` | 文字列 | 例 `$.items`、`$.items[4].body`、`$.items[*].title` |
| `fields` | 文字列の配列 | 取り出す列。例 `["number","labels"]` |
| `search` | 文字列 | 含む行だけに絞る。大文字小文字は区別しない |
| `offset` / `limit` | 整数 | 行の範囲。省略時は上限まで |

- 引数はこの6つだけにする。式を書かせる条件検索は、誤用が増えるため入れない
- 1回の返答は約 2,000 トークンから。続けて読むほど、それまでに読んだ量と同じだけ増やす（最大 16,000）。固定だと、全文を読む場面で往復が増えて費用が膨らむため
- 続きがあれば、次に呼ぶ引数をそのまま書いて返す
- 存在しない `path` には、近い候補を返す
- ID が期限切れなら、その旨だけ返す。元のツールは**自動で再実行しない**（書き込みが二重に走るため）

### bundle: 窓口は4つ

| ツール | 役割 |
|---|---|
| `search_tools(query, server?, limit?)` | 上位の候補を**スキーマ込み**で返す。別途スキーマを取る往復をなくす |
| `call_read_tool(tool, arguments)` | サーバーが `readOnlyHint: true` と宣言したツールだけを実行する |
| `call_tool(tool, arguments)` | それ以外も実行する。読み取り専用とは名乗らない |
| `read_result(...)` | wrap と同じ |

実行の窓口を2つに分けるのは、`call_tool` を1回許可しただけで全サーバーの書き込みまで許してしまうのを防ぐため。

### 要約の形

GitHub の Issue 検索 30 件（37,700 トークン）を通した結果の抜粋。

```text
[resultlens] This result was condensed from ~37.7k tokens. Full copy: id "github-qkd3". ...
$: total_count=541093; incomplete_results=false; search_type="lexical"
$.items: 30 rows, 178 fields. Showing 10 fields.
Same in all rows: state=open, locked=false, ...
#|id|number|title|user.login|labels[*].name|...|updated_at
1|7235622271|12134|Add MCP server: LumiYing MCP (lumiying/mcp)|...
...
Other fields: url, user.*(17), body, milestone.*(35), ...
Rows 23-29 not shown. next: read_result({"id":"github-qkd3","path":"$.items","fields":[...],"offset":23})
```

## 4. アルゴリズム

### いつ圧縮するか

要約で減るのが `S` トークン、追加取得が必要になる確率が `p`、その時点の文脈が `C`、追加取得の量が `F`、残りターン数が `R` のとき、次の条件で得になる。

```text
S × (1.25 + 0.1R)  >  p × (0.1C + 5 × 150 + 1.25F)
```

係数は入力単価を1とした比で、キャッシュ書き込み 1.25、読み込み 0.1（[料金](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)）。出力は5倍、呼び出し1回の出力は 150 トークンと仮定した。

`C=60,000`、`F=800`、`R=2` なら、損益分岐は `p=1` で約 5,300、`p=0.5` で約 2,700 トークン。そこで**しきい値の初期値は 4,000 トークン**とし、ベンチマークで調整する。

次の場合は圧縮しない。

- `isError` の結果、画像・音声・リソース
- 要約が元の 60% を超えるとき
- 1つの長い文字列が全体の 60% 以上を占めるとき（ファイル本文など）。全文が必要な場合が多いので、しきい値を 10,000 に上げる
- 同じツールの結果を AI が2回続けてほぼ全部読み直したとき。そのセッションでは以後そのツールを圧縮しない

最後の規則は、「結局ぜんぶ読み直して、かえって増える」という失敗への対策。

### JSON の要約

1. `structuredContent` があればそれを、なければ本文を JSON として読む。両方あって同じ内容なら1つにまとめる
2. 最大の「オブジェクトの配列」を探す。`versions` のような、同じ形の値が並ぶ辞書も配列とみなす
3. 入れ子を `user.login` の形に平らにし、列ごとに点を付ける
   - 加点: `id`・`title`・`status`・`*_at` などの名前、埋まっている割合、値のばらつき
   - 除外: 全行同じ値（1行にまとめて表示）、URL だけの列、ハッシュ類、他の列と完全に同じ列
   - 減点: 長い値、深い入れ子
4. 上位 10 列を選び、約 1,500 トークンに収まるだけ行を並べる。長い値は 80 文字で切り、`…` を付ける
5. 載せなかった列の名前と、次に呼ぶ `read_result` の例を付ける

配列がなければ、キー・型・大きさの一覧を返す。大きな整数は桁を壊さないよう、元の文字列のまま扱う。

JSON 以外は、行数、先頭、末尾、`error` や `panic` を含む行を返す。

試作の結果（最小化した JSON との比較）:

| データ | 元 | 要約のみ | 要約 + 全行の主要列 + 1行の全体 | 削減 |
|---|---:|---:|---:|---:|
| GitHub Issue 30件 | 37,700 | 1,647 | 3,217 | 91% |
| GitHub リポジトリ 30件 | 46,358 | 1,723 | 4,256 | 91% |
| crates.io 検索 50件 | 15,336 | 1,563 | 4,268 | 72% |

これは**1回のレスポンス**の数字で、セッション全体の削減率ではない。情報を落とさない表形式への変換だけでは 15〜26% しか減らなかったため、部分取得を主にする。

### キャッシュ

メモリのみ。合計 64 MB、60 分で破棄し、古いものから消す。ディスクには書かない。

### ツール検索（bundle）

BM25 をツール名 3、説明 1、引数名 0.5 の重みで使う。`create_issue` や `createIssue` は単語に分ける。0件なら、サーバーごとのツール数を返して言い換えを促す。埋め込み検索はモデル同梱が必要になるため入れない。

## 5. 導入と安全

```bash
resultlens import --client claude-code          # 変更内容を表示するだけ
resultlens import --client claude-code --apply  # 適用（バックアップを取る）
resultlens undo
resultlens stats
```

`import` は、`npx -y server-x` を `resultlens wrap --name x -- npx -y server-x` に変えるだけにする。`env` はそのまま残し、秘密の値を自前の設定に写さない。HTTP のヘッダーはコマンド引数に書かず、環境変数で渡す（プロセス一覧から見えるため）。

- 最初の版の対応先: Claude Code、Claude Desktop、Cursor。次に VS Code と Codex
- `~/.claude.json` はアカウント情報なども含むので直接編集せず、`claude mcp` コマンドを使う
- OAuth が必要なサーバーは取り込まず、理由を表示する。`claude mcp remove` は保存済みの認証情報も消すため
- 適用後に設定が変わっていたら、`undo` は上書きせずに止まる

ポリシーは一覧と実行の両方で効かせる。

```toml
threshold_tokens = 4000

[policy]
read_only = true
deny  = ["github.delete_*"]
allow = ["github.create_issue"]   # read_only の例外

[tools."github.get_file_contents"]
compress = false
```

優先順位は `deny`、`allow`、`read_only` の順。`read_only` では、読み取り専用と宣言していないツールをすべて止める。ただし宣言はサーバーの自己申告なので、これは誤操作を防ぐもので、悪意あるサーバーから守るものではない。README にも明記する。

迷う場面では、すべて止める側に倒す。

- 設定に知らない項目や、`サーバー名.ツール名` の形でないルールがあれば起動しない
- `read_only` では、一覧でまだ見ていないツールも止める
- ポリシーがあるときは、JSON-RPC のバッチ、壊れたメッセージ、名前が重複した呼び出しを受け付けない（中身を取り違えて素通ししないため）
- どのツールにも一致しないルールは、標準エラーに警告を出す

## 6. 計測

`stats` は時刻、サーバー名、ツール名、前後のトークン数だけを手元に記録する。引数や中身は残さず、`--no-stats` で止められる。数えて書く処理は別スレッドで行い、応答を遅らせない。ファイルは 5 MB を超えたら1世代だけ残して作り直す。

ベンチマークは3段に分ける。

| 段 | 内容 | 分かること | 実行 |
|---|---|---|---|
| 1. 再生 | 固定データを圧縮し、要約と定義の大きさを測る | 1回あたりの削減 | CI で毎回 |
| 2. 台本 | 質問ごとに必要な情報を決め、`read_result` の往復も数える | 追加取得込みの削減、情報の欠け | CI で毎回 |
| 3. 実タスク | 実際の AI に 20 問以上を各5回解かせる | **成功率**、総トークン、ターン数 | 手動（API 料金がかかる） |

3段目では次の4条件を比べる。

- 直結（全スキーマ、退避なし）
- 直結（クライアント標準の遅延読み込みと退避あり）
- `wrap`
- `bundle`

README の先頭には、2番目の条件と比べた数字を載せる。1番目とだけ比べると、いまの利用者には実感のない大きな数字になる。固定データは架空の値で作り、実在の人のデータを入れない。

## 7. 作る順番

| 段階 | 内容 | 完了の条件 |
|---|---|---|
| M0 ✓ | 実クライアントが `structuredContent` と本文のどちらを読むか確かめる | Claude Code で結果を記録 |
| M1 ✓ | `wrap` の素通し（stdio）。CI は3つの OS | 3つの版で直結と一致。終了時に子プロセスが残らない |
| M2 ✓ | 要約、キャッシュ、`read_result` | 段1・2のベンチマークが CI で動く |
| M3 ✓ | ポリシー、`stats` | 禁止ツールが一覧にも実行にも出ない |
| M4 | HTTP 接続（ヘッダー認証） | GitHub のリモート版で動く |
| M5 | `import` / `undo`、バイナリ配布 | 3クライアントで往復して元に戻る。**v0.1 公開** |
| M6 | `bundle` と検索 | **v0.2 公開**。段3の結果を README に載せる |

`bundle` を v0.2 に回すのは、`wrap` だけで主役の機能を試せるため。

```text
src/
  main.rs          CLI の入口
  cli/             import, undo, stats
  clients/         claude_code.rs, claude_desktop.rs, cursor.rs
  proxy/
    filter.rs      メッセージの書き換え（入出力なし）
    wrap.rs        stdio の行をそのまま流す
    http.rs        M4
    bundle.rs      M6
  digest/          detect.rs, table.rs, outline.rs, text.rs
  store.rs         結果のキャッシュ
  read_result.rs   path, fields, search
  search.rs        BM25（M6）
  policy.rs / config.rs / tokens.rs / stats.rs / json.rs / path.rs / table.rs
tests/             試験用サーバー、3つの版との一致
bench/             fixtures/, scenarios/, agent/
```

## 8. 確かめたことと、まだのこと

確かめたこと:

- Claude Code 2.1.358 は、`structuredContent` があれば本文を無視する。`outputSchema` の有無は関係ない
- Claude Code（Haiku）が、要約を見て自分で `read_result` を呼び、2問とも正しく答えた。少数の動作確認で、成功率の計測ではない

まだのこと:

- Claude Code 以外のクライアントでの動作
- 実在のリモート MCP サーバーへの接続、SSE の応答
- 要約だけを見た AI が、欠けた情報に気づいて取り直せる割合。段3で測る

## 9. 承認待ちの項目

1. ライセンスを MIT と Apache-2.0 の両方にする（Rust の慣例）
