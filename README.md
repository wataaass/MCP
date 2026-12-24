# resultlens

A local proxy for MCP servers. It condenses large tool results before they reach the model, and lets the model read back only the parts it needs. One binary, written in Rust. It sends nothing anywhere except to the MCP servers you set up.

> **Not released yet.** For now, build it from source.

## Install

```bash
cargo install --git https://github.com/wataaass/resultlens resultlens
```

This needs Rust 1.88 or later and a C compiler.

## Use it with the servers you already have

Quit your AI client, then look at what would change:

```bash
resultlens import
```

```bash
resultlens import --apply
```

`import` finds the servers of Claude Code, Claude Desktop and Grok Build (formerly Cursor), and puts the proxy in front of each. Name servers to pick only those, or add `--client claude-code`. Use `--file` for any other JSON file with `mcpServers`, such as a project's `.mcp.json`. To take the proxy out again:

```bash
resultlens undo
```

- Server names and tool names stay the same, so permission rules such as `mcp__github__create_issue` keep working.
- `undo` only touches the entries that use the proxy, so later changes to your configuration survive.
- Remote servers are contacted once during `import`, to see whether they work without a browser login. Those that need one are skipped.
- Before the first change to a file, a copy is saved next to it as `*.resultlens-backup`. It can contain your tokens, like the file itself. `undo` removes it when it could restore everything.
- Files with comments are left alone.
- For Claude Code, changes go through the `claude mcp` command, so run this in a normal terminal and not from within a session.

## Set it up by hand

Local servers: put `resultlens wrap --name NAME --` in front of the command.

```json
{
  "mcpServers": {
    "files": {
      "command": "resultlens",
      "args": ["wrap", "--name", "files", "--", "npx", "-y", "some-mcp-server"]
    }
  }
}
```

Remote servers (Streamable HTTP): give the URL, and the **name** of an environment variable that holds the token.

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

- `--header-env "X-Api-Key=VAR"` sends another header, with its whole value from a variable. `--url-env VAR` is for URLs that contain a key.
- `--header "Name: value"` is for values that are not secret. Other programs on your computer can see command arguments.
- Browser login (OAuth) and the older HTTP+SSE transport are not supported yet.

## What it does

Results above about 4,000 tokens become a short digest. The proxy adds one tool, `read_result`, with which the model fetches the rows, fields or passages it still needs.

- Full results stay in memory only, for up to an hour and about 64 MB in total. Nothing is written to disk.
- Errors, images and small results are passed on as they are.

It pays off when the model needs part of a large result, and costs more when it needs all of it. In our [benchmark](docs/BENCHMARK.md), reading part of a list took 82–98% fewer tokens. Reading everything took 10–22% more tokens, and by our estimate more than twice the cost, because of the extra round trips. These are scripted scenarios with made-up data. Success rates with real models have not been measured yet.

To see what it saves you:

```bash
resultlens stats --days 7
```

Only the time, server name, tool name and token counts are recorded, on your computer. Turn it off with `--no-stats` or `stats = false`.

## Settings

Optional, in `~/.config/resultlens/config.toml` (Windows: `%APPDATA%\resultlens\config.toml`). They apply to all servers. A mistake in the file stops the proxy from starting.

```toml
threshold_tokens = 4000            # condense results above this

[policy]
read_only = true                   # only tools that are marked as read-only
allow = ["github.create_issue"]    # exceptions to read_only
deny  = ["github.delete_*"]        # always blocked, even if allowed above

[tools."github.get_file_contents"]
compress = false                   # never condense this tool
```

Rules have the form `server.tool`, and `*` matches anything. For a single server, `wrap --read-only` does the same as `read_only`.

Blocked tools are hidden from the model and cannot be called. This protects against accidents, not against a malicious server: servers themselves say which tools are read-only. Prompts and resources are not covered.

## Development

```bash
./check.sh
```

Design notes and decisions are in Japanese: [docs/DESIGN.md](docs/DESIGN.md), [DECISIONS.md](DECISIONS.md).

Made with Claude Code since December 2026. The owner decides direction and specification; the AI does research, design proposals, code and tests.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. The programs also contain [third-party software](THIRD-PARTY-LICENSES.txt).
