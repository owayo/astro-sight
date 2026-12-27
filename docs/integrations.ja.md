# AI エージェントとの連携

Claude Code や Codex のような AI エージェントに astro-sight を使わせる方法をまとめる。スキルとして登録する、`AGENTS.md` に規則を書く、Stop hook で未解決の影響を止める、MCP サーバーとして登録する、の 4 通りがあり、組み合わせて使える。

## スキルインストール

`skill-install` サブコマンドで [Claude Code](https://docs.anthropic.com/en/docs/claude-code/skills) / [Codex](https://developers.openai.com/codex/skills/) のスキルとして登録できる。

```bash
# Claude Code 用（~/.claude/skills/astro-sight/SKILL.md）
astro-sight skill-install claude

# Codex 用（~/.codex/skills/astro-sight/SKILL.md）
astro-sight skill-install codex
```

登録後は、「コールグラフを調べて」「この関数の呼び出し元は？」「diff の影響範囲は？」などの質問でスキルが起動する。ただし必ず起動するとは限らないので、確実に使わせたい場合は後述の「AGENTS.md に追記して確実に使わせる」を参照。使い分けの目安は次のとおり。

- PR や patch 全体をまとめて見たい場合は、`astro-sight review --dir . --git` まで含めて指示すると一括レビューに入りやすい
- `grep` / `rg` を呼ぶ直前に、検索パターン自体が関数名・型名・定数名などの識別子を 1 つでも含むかを確かめる。含むなら `astro-sight refs --name <symbol> --dir .` か `refs --names` に置き換え、コメントや文字列への偶然の一致を避ける。判断はファイル種別や周辺のタスクではなく、パターンそのもので行う
- `symbols` で構造を読んだあとに import・呼び出し先・呼び出しの流れを確かめるなら、最初から `symbols` と `imports` / `calls` / `sequence` を `session` にまとめる。プロセスの起動を減らしつつ、手順の漏れを防げる
- 3 段以上の連鎖を追うときは `sequence --path <file>` でファイル内のすべての呼び出しを記述順に表示する。`--function <name>` を付けると、`<name>` からの直接呼び出しだけを表示する
- 同じレビュー観点を繰り返し使うなら、`lint` で AST / text のルールにする。関連ファイルの変更漏れは、`review` の `missing_cochanges` または `cochange --paths <file>` で先に確認する

## AGENTS.md に追記して確実に使わせる

スキルだけでは、Claude Code / Codex が Grep / Read にフォールバックすることがある。プロジェクトの `AGENTS.md`、またはグローバルの `~/.claude/CLAUDE.md` に以下を追記すると、構造分析では astro-sight を優先して使うようになる:

````markdown
# Code Structure Analysis — astro-sight MANDATORY Rules

## STOP-AND-CHECK Rule (CRITICAL: Check BEFORE every Grep/grep/rg call)

**Immediately before every Grep, `grep`, or `rg` call, ask yourself**: "Does my search target contain code identifiers (function/class/variable/type/constant/method names)?" Classify the search pattern itself; do not infer from the file type or the surrounding task.
- **YES → Use `astro-sight refs`** (Grep, `grep`, `rg` ALL FORBIDDEN)
- **NO → Grep OK** (error messages, config values, TODOs, file paths, etc.)

This applies to EVERY supported language — including Zig, Swift, C#, Ruby. Never assume a language is unsupported and fall back to Grep.

This rule also applies inside shell commands: wrapping `grep` / `rg` in Bash is not an exception.

⚠️ **Pipe-separated patterns**: `Grep "FOO|Bar|baz"` with code identifiers is also FORBIDDEN. Use `refs --names` instead.

This is a MANDATORY rule. astro-sight uses tree-sitter AST parsing — matches only identifier nodes, zero false positives from comments/strings.

## Decision Table

| Search Pattern | Correct Tool | Reason |
|---|---|---|
| `Grep "functionName"` | ❌ → `astro-sight refs --name functionName --dir .` | Code identifier |
| `Grep "ClassName"` | ❌ → `astro-sight refs --name ClassName --dir .` | Code identifier |
| `Grep "MY_CONST\|OtherVar"` | ❌ → `astro-sight refs --names MY_CONST,OtherVar --dir .` | Pipe-separated identifiers |
| `Grep "fn foo"`, `Grep "struct Foo\|impl Foo"` (definition lookup) | ❌ → `astro-sight refs --name foo --dir .` (the `"kind":"def"` hit is the definition) | A keyword prefix (`fn` / `struct` / `impl` / `class` / `def`) does not make it a text search |
| `Grep "import.*module"` | ❌ → `astro-sight imports --path file` | Import analysis |
| `grep/rg "identifier"` | ❌ → `astro-sight refs` | CLI grep/rg is also forbidden for identifiers |
| `grep "name" one/file.ts` (single file) | ❌ → `astro-sight refs --name name --dir . --glob one/file.ts` | Single-file identifier search is still identifier search |
| `grep -rn "Foo" src/`, `grep -rn "Foo" --include=*.tsx .` | ❌ → `astro-sight refs --name Foo --dir . --glob 'src/**'` | Recursive identifier search |
| `grep -n "Foo" -A 20 file.ts` (wants surrounding lines) | ❌ → `refs`, then use `ln + 1` as the Read offset for the hit | `ln` is zero-based |
| `cargo test 2>&1 \| grep "^error"` | ✅ grep OK | **Piped output filter — not searching files.** astro-sight cannot replace this |
| `Grep "TODO"` | ✅ Grep OK | Non-code search |
| `Grep "error message text"` | ✅ Grep OK | String literal search |
| `Grep "config_key"` | ✅ Grep OK | Config value search |

## Workflow Rules (MANDATORY for code changes)
- **Reviewing a diff / PR (START HERE)**: Run `astro-sight review --dir . --git` for impact + cochange + API diff + dead symbols before any piecemeal analysis
- **Before changing a function/type**: Run `astro-sight refs --name <symbol> --dir .` to list every call site first (`context` / `impact --git` only see an existing diff — on a clean tree they return nothing)
- **Mid-edit, before touching more files**: Run `astro-sight context --dir . --git` to see what the diff so far breaks
- **After editing code**: Run `astro-sight impact --dir . --git` to detect unresolved impacts
- **Understanding a file**: Run `astro-sight symbols --path <file>` to see structure
- **Understanding a directory**: Run `astro-sight symbols --dir <dir>` to see all symbols
- **Exact AST node / parse debug**: Run `astro-sight ast --path <file> --line <n> --col <n>`
- **Finding symbol usage**: Run `astro-sight refs` (Grep FORBIDDEN)
- **Finding multiple symbols**: Run `astro-sight refs --names sym1,sym2 --dir .`
- **Who calls this function?**: Run `astro-sight refs --name <name> --dir .` (`ctx` shows each call site, across files). `calls --function <name>` answers the opposite question — what `<name>` itself calls
- **What does this file import?**: Run `astro-sight imports --path <file>`
- **Files that change together**: Run `astro-sight cochange --dir . --paths <file>` (or `--git --base <rev>` to derive from a diff)
- **Visualize call flow**: Run `astro-sight sequence --path <file>` to trace chains of three or more functions in a file. Add `--function <name>` to show only calls made directly by `<name>`
- **Find dead code**: Run `astro-sight dead-code --dir .` or `--git` for diff-scoped
- **Enforce repeated structural rules**: Run `astro-sight lint --path <file> --rules rules.yaml`
- **Multiple mixed queries in one run**: If `symbols` will be followed by `imports` / `calls` / `sequence`, start with NDJSON `astro-sight session`

## Command Quick Reference

```
astro-sight refs --name <symbol> --dir .           # Symbol reference search (REPLACES Grep for identifiers)
astro-sight refs --name <symbol> --dir . --max-results unlimited  # opt out of the default 100-ref cap
astro-sight refs --names sym1,sym2 --dir .         # Batch symbol search (REPLACES Grep "FOO|Bar")
astro-sight symbols --path <file>                  # File structure overview
astro-sight symbols --dir <dir>                    # Directory structure overview (NDJSON)
astro-sight ast --path <file> --line <n> --col <n> # Exact AST node at cursor (parse debug)
astro-sight calls --path <file> --function <name>  # What a function calls (callees; for callers use refs)
astro-sight context --dir . --git                  # Impact of the current diff (needs uncommitted changes)
astro-sight impact --dir . --git                   # Detect unresolved impacts (run AFTER editing code)
astro-sight review --dir . --git                   # Structured diff review (impact + cochange + API + dead)
astro-sight dead-code --dir . --git                # Find dead/unreferenced exported symbols
astro-sight imports --path <file>                  # Import relationships
astro-sight sequence --path <file>                 # Call flow visualization
astro-sight cochange --dir . --paths <file>        # Files that usually change together (or --git)
astro-sight lint --path <file> --rules rules.yaml  # Enforce repeated structural rules
astro-sight session                                # NDJSON multi-query batch (stdin→stdout)
```

## Efficiency Rules
- **`refs` results include `ctx` (source line)** → No need for additional Read/Grep
- **Batch multiple symbol searches with `refs --names`** (simpler than session)
- **For very common symbols, combine `--glob` with `ASTRO_SIGHT_BATCH_WORKERS`** to keep output size and peak RSS bounded
- **Need surrounding lines?** Run `refs` first. Both `refs` and `symbols` report zero-based `ln`. Use `ln + 1` for a Read offset or a `file:line` citation (e.g. `ln: 1` means line 2).
- **Do not repeat a zero-result identifier search with Grep/rg**; a zero-result AST query is still an analysis result
````

## Stop hook で未解決の影響を止める

`astro-sight impact --dir . --git` は、直していない呼び出し元が残っていれば exit 1 を返す。diff の外の呼び出し元と、変更したファイルに残った[古い呼び出し](diff-analysis.ja.md#差分のファイルに残った古い呼び出し)が当たる。AI エージェントの Stop hook に登録すると、影響先を直すまで作業を終えさせない。claw-hooks での設定例と、Claude Code の hooks に直接登録したときの扱いは、[diff の解析](diff-analysis.ja.md) で `impact` を説明した節に書いた。

## MCP サーバーとして登録

Claude Desktop や Cursor などの MCP クライアントから利用する場合:

```json
{
  "mcpServers": {
    "astro-sight": {
      "command": "astro-sight",
      "args": ["mcp"]
    }
  }
}
```

## 利用状況の分析

`tools/usage-stats` は、Claude Code / Codex の利用ログから astro-sight の採用率とサブコマンドの分布を集計する補助ツールである。

`astro-sight` がシェル上の実行コマンドとして現れ、既知のサブコマンドを抽出できた場合だけを採用として数える。`/skills/astro-sight/SKILL.md` のようなパス文字列、プロンプト内での言及、`astro-sight --version` / `astro-sight --help` のようなサブコマンドなしの確認起動は数えない。`--pretty` / `--debug` / `--config <path>` などのグローバルフラグや、`/usr/bin/time -o <file> astro-sight ...` のようなラッパーを挟んでも、実際に実行されたサブコマンドを抽出する。Codex のログは従来形式（`function_call` / `exec_command`）と現行形式（`custom_tool_call` / `exec` 内の `tools.exec_command`）の両方を解析し、JavaScript の文字列・コメントに埋め込まれたコマンド例は実行として数えない。自動継続に使われる `wait` はコード分析や編集の選択ではないため、採用率の分母とツール分布から除外する。

```bash
cargo run --manifest-path tools/usage-stats/Cargo.toml -- --json --days 1
```
