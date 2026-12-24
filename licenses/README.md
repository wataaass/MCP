# 手で集めたライセンス表記

`cargo run --example licenses > THIRD-PARTY-LICENSES.txt` が、ここの `*.txt` と、依存する crate に入っているライセンスを1つにまとめる。

| ファイル | 対象 | 出所 |
|---|---|---|
| `tiktoken-rs.txt` | crate の `tiktoken-rs` | crate に本文が入っていない。MIT の定型文に、`Cargo.toml` の作者名を入れた |
| `openai-tiktoken.txt` | `tiktoken-rs` が含む語彙データとコード | PyPI の `tiktoken` 0.14.0 |
| `musl.txt` | Linux 版に静的リンクする C ライブラリ | Debian の `musl` 1.2.4-2 |
| `rust-standard-library.html` | Rust の標準ライブラリ | Rust 1.97.0 の `share/doc/rust/COPYRIGHT-library.html`。配布物にはこのまま入れる |

リリースの前に、`rust-standard-library.html` を、ビルドに使う Rust のものと入れ替える。
