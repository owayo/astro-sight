---
name: astro-sight
description: >-
  Use the astro-sight AST CLI to find definitions and callers, trace calls and
  imports, inspect syntax, measure complexity, ACD and propagation cost, find
  dependency cycles, or review a diff or PR for affected callers, API changes,
  dead exports and related files.
  Use refs instead of grep/rg for code identifiers, context during edits and
  impact after edits.
allowed-tools: Bash(astro-sight:*)
---

# astro-sight

Run from the project root. Substitute your own paths, identifiers and PR target
branch in the examples. Verify findings against the source and tests before
changing code. Static analysis can miss dynamic uses and external consumers.

## Start with the question

- **Review a diff or PR.** Start with `astro-sight review --dir . --git` for
  local edits. For committed changes, [choose the base](#choose-the-diff)
  first. A clean PR checkout can give an empty report without `--base`.
- **Edit a function or type.** Find its uses with `refs` and check
  [coverage and limits](#before-concluding-there-are-no-uses) before editing.
  Run `astro-sight context --dir . --git` before moving to another file.
  Finish with `astro-sight impact --dir . --git` and the relevant tests.
- **Explore structure.** For two or more different structural queries, start
  a [session](#batch-and-session-queries).

Before using Grep, grep or rg, check the pattern itself. If it contains a code
identifier, use `refs`, even for a definition like `fn main`, a single file or a
request for surrounding lines. Use text search for prose, error messages, TODOs,
configuration values and file paths.

| Question | Command |
|---|---|
| Where is this defined or used? Who might call it? | `astro-sight refs --name main --dir .` |
| Where do several names occur? | `astro-sight refs --names AppService,main --dir .` |
| Where does it occur in one file? | `astro-sight refs --name main --dir . --glob 'src/main.rs'` |
| What does this function call directly? | `astro-sight calls --path src/main.rs --function main` |
| Which calls appear in source order? | `astro-sight sequence --path src/main.rs` |
| What does this file import or re-export? | `astro-sight imports --path src/main.rs` |
| What is defined here? How complex is it? | `astro-sight symbols --path src/main.rs` |
| What is defined across a directory? | `astro-sight symbols --dir src --glob '**/*.rs'` |
| Which syntax node covers this position? | `astro-sight ast --path src/main.rs --line 0 --col 0` |
| Which structural rules match? | `astro-sight lint --path src/main.rs --rules rules.yaml` |
| Which files have changed together? | `astro-sight cochange --dir . --paths src/main.rs` |
| Which exports may be unused across the project? | `astro-sight dead-code --dir .` |
| Which exports in changed files may be unused? | `astro-sight dead-code --dir . --git` |
| Where are dependency cycles or high complexity? | `astro-sight metrics --dir .` |

Use `sequence` for chains of three or more functions in a file. Its Mermaid
diagram follows source order. Adding `--function main` restricts it to direct
callees of `main`. For callers across files, inspect the `refs` hits.

## Read references and locations

1. Inspect `kind` and `ctx` (the source line). A `def` marks a definition.
   A `ref` may be a call, import, type use or value. An `unknown` can be a Bash
   or zsh declaration inside a parse error. Check the owner and binding before
   counting callers. Two classes can each define and call their own `draw`.
   `refs` lists both sets of occurrences even when impact analysis can rule
   out one class.
2. Resolve each `refs` path relative to `--dir`. For example, with `--dir src` a hit
   at `service.rs`, `ln=39`, `col=11` means `src/service.rs:40` in a citation.
   Use `ln + 1` for one-based Read offsets in both `refs` and compact `symbols`.
   In `symbols`, `cn` identifies the enclosing container and `cx` is cyclomatic
   complexity.
3. For syntax boundaries or parse errors, pass the original zero-based line and
   UTF-8 byte column to `astro-sight ast --path src/service.rs --line 39 --col 11`.
   Check `diagnostics` and read the file for surrounding code. Human-readable
   `impact` locations on stderr already use one-based lines.

### Before concluding there are no uses

**Check output limits first.** The defaults are 100 occurrences and an estimated
3,000 tokens per invocation. `--names` shares both limits across names, so even
`refs: []` can have a positive `result_summary.total`. Check each record's
`shown`, `total`, `omitted` and `limited_by`. The `by_kind`, `by_lang` and `files`
breakdowns describe omitted hits only. Narrow with `--glob`, split the names or
remove both limits when you need every occurrence in scope.

```bash
astro-sight refs --name AppService --dir . --max-results unlimited --token-budget unlimited
```

`budget_exceeded` means even the minimized output exceeded the estimate. Raise
the budget or reduce the query. If only sample paths were shortened, look for
`paths_limited_by` or `examples_limited_by`. An absent `result_summary` means
all observed hits were displayed.

**Then check what was scanned.** For CLI `--names`, read the first record for
shared coverage warnings even if you need only the last name.

- Inspect `failed_files`, `complete_input: false`, `skipped` and `truncations`.
  Totals cover analyzed input. Ignore rules, `--dir` and `--glob` limit scope.
- `refs` and `symbols --dir` skip generated files by default. Use
  `--include-generated` to scan them. A glob naming a concrete file such as
  `**/parser.c` can include it directly. The `linguist-generated` attribute
  takes precedence over filename and header heuristics.
- `unanalyzable_source` flags recognized unsupported sources that may contain
  a requested name, including files whose contents could not be checked.
  Unknown extensions can go unreported. A scope of only unsupported files can
  return `UNSUPPORTED_LANGUAGE`, while a glob matching nothing can succeed.
  Check `astro-sight doctor`, inspect relevant files directly and report gaps.
  Do not retry a zero-hit identifier search with grep or rg.

## Choose the diff

| Intended review | Command |
|---|---|
| Current changes since HEAD | `astro-sight review --dir . --git` |
| Index only | `astro-sight review --dir . --git --staged` |
| Changes since a known commit | `astro-sight review --dir . --git --base HEAD~3` |
| A supplied patch | `astro-sight review --dir . --diff-file changes.patch` |

For a committed PR, use a clean checkout of the PR head and the merge base
with its actual target. For a PR targeting `origin/main`, run the following
in Bash with an up-to-date target ref.

```bash
base=$(git merge-base origin/main HEAD) &&
  astro-sight review --dir . --git --base "$base"
```

- `--git` compares the base (default `HEAD`) with the working tree. This includes
  staged and unstaged edits **and eligible untracked source files**. Check
  `truncations` for oversized files and other omissions. Changing `--base` still
  includes local edits.
- For an index-only review, prefer `review --git --staged`, which normally
  uses an index snapshot for impact, API and dead-code analysis. If you see
  `staged_snapshot_unavailable`, read the fallback details before relying on
  the result, especially when the working tree differs from the index.
- `review` and `context` also accept `--diff`, `--diff-file` or stdin. Match
  the checkout, `--dir` and base to the patch. `impact` takes `--git` or stdin.
- With `review`, `context` or `impact`, use `--rust-type-evidence <file>` only
  for a matching `--git` working-tree diff and Cargo build. Regenerate evidence
  if the base, working tree or build inputs change.
- Outside a Git worktree or before the first commit, a Git analysis can skip
  with exit 0. Check normal `review` for `skipped.reason` if a hook is silent.

## Triage the results

Read `impact.changes` in `review` or `changes` in `context`. Connect
`affected_symbols` and `signature_changes` to `impacted_callers`. Inspect
`low_confidence_callers` and `informational_callers` separately. Check the
actual arguments even in changed files, where stale calls can remain.
Cross-file scans exclude vendor and build trees by default but count callers
in generated files within scope. `--exclude-dir` and `--exclude-glob` further
narrow evidence and also affect dead-code detection in `review`. Report
relevant exclusions.

- **Public API.** Read `api_changes`, including `reason`, `unverified`,
  `contract_change` and `compatibility` when present. Check aliases, re-exports
  and external consumers before declaring compatibility. `rename_candidates`
  are possible matches. In `added_reference_summary`, `in_diff` and
  `outside_diff` group name matches by **file**, even for unchanged lines.
- **Dead exports.** For each candidate in `dead_symbols`, check
  `reference_evidence`, `test_only_symbols`, `unverified_symbols`,
  `external_entry_symbols` and coverage before deleting anything. Generated
  code counts as a consumer even when its declarations are skipped as
  candidates. `--include-generated` includes those candidates too.
  `--framework` affects dead detection only. Verify host registrations in
  manifests or `.astro-sight/entrypoints.json` separately from API compatibility.
- **Related files.** Treat `missing_cochanges` and `expected_with` as historical
  associations. Check `interpretation` and current dependencies before editing.
  For empty results, read `cochange_diagnostics` (`review`) or `diagnostics`
  (`cochange`) for missing history, failed scans or filtering. Minimum shared
  samples default to 3 in review and 2 in standalone cochange. `confidence` is
  a frequency ratio. The smoothed score ranks candidates.

### Status and output streams

| Command | How to interpret success and failure |
|---|---|
| `review` | Read stdout even on exit 0. The report can contain blocking findings. |
| `review --hook` | Read compact JSON on stderr when present. `blocking_categories` lists reasons for exit 1. An empty list means informational output. |
| `impact` | Unresolved callers or an incomplete caller scan produce text on stderr and exit 1. A clean run is normally silent. `--hook` adds a triage hint. |

Check stdout for `{"error":{...}}` as well. Errors can also exit 1.
An `impact_scan_incomplete` notice means some callers could not be checked.
It blocks `review --hook` under `impacts.incomplete`.
`REVIEW_INPUT_CHANGED` exits 2 when Git inputs keep changing during review.
Wait for the index and working tree to stabilize and rerun.

In `review --hook`, dead-code detection defaults to `touched-symbols` and omits
new exports. `--include-wip-dead` restores those warnings. Normal review
defaults to `all` within changed files.

In hooks, `--strict-public-const-values` makes value-only and
callback-body categories blocking. `--strict-public-type-annotations`
independently blocks unverified annotation-only changes.

## Read dependency metrics

`metrics` uses file components by default. This example groups files by up to
two parent directories and compares the working tree with a commit.

```bash
astro-sight metrics --dir . --component directory --component-depth 2 --base HEAD
```

Edges follow static local imports from importer to dependency. Grouping
removes internal edges and recomputes cycles. `files` and `file_edges` keep
the original detail. `cycle_evidence` shows one path per strongly connected
group.

An empty `cycles` list can reflect gaps in dependency resolution. Check
`resolution_summary`, `unresolved_dependencies`, `external_dependencies`,
`diagnostics`, `truncations`, `skipped` and `limitations`. Resolution counts
static import targets. A grouped Rust import can contribute several targets
to one evidence record.

CCD sums reachable component counts including self. For N components,
ACD = CCD/N and propagation cost = CCD/N² (all zero for empty input).
Changing the scope can lower these ratios by changing N. Check
`comparison.baseline`, `delta`, `coverage_changed`, `normalization_changed`
and `assessment` before claiming improvement. `--glob` changes the graph
and `--dir` limits metadata discovery.

## Batch and session queries

For one operation on multiple paths, use `--paths a.rs,b.rs` or
`--paths-file files.txt` with `ast`, `symbols`, `calls`, `imports`, `lint` or
`sequence`. For mixed requests, send one JSON object per line to `session`.

```bash
printf '%s\n' \
  '{"command":"symbols","path":"src/main.rs"}' \
  '{"command":"calls","path":"src/main.rs","function":"main"}' \
  | astro-sight session
```

```powershell
@(
  '{"command":"symbols","path":"src/main.rs"}'
  '{"command":"calls","path":"src/main.rs","function":"main"}'
) | astro-sight session
```

Inspect every response for `error`, even on process exit 0. Session responses
are NDJSON. A multi-name `refs` request returns one array on one line.

- Use a file `path` for `symbols`, `column` and `context_lines` for `ast`, and
  arrays for `names` and `source_files`. Session `context` needs the actual
  patch in `diff`. The session ignores `"git":true`, so omitting `diff`
  can yield empty changes. `cochange` requires nonempty `source_files` even
  with `base`.
- Session also supports `imports`, `sequence`, `lint`, `doctor`, `metrics`,
  `scan_symbols` and `split_identifier`. Use the CLI for `review`, `impact`
  and `dead-code`.
- `ASTRO_SIGHT_WORKSPACE` confines session paths to that root and resolves
  relative paths from it. An invalid root prevents startup. MCP uses its
  launch directory. Respect `PATH_OUT_OF_BOUNDS`.

## Output and troubleshooting

For scripts, request `--format json` and check every batch record for errors.
Compact JSON is the default unless configured otherwise. File batches and
`refs --names` emit NDJSON in compact JSON mode. `--pretty` indents JSON and
also changes the schema for `calls`. Use `--full` for the full `ast` or
`symbols` schema and `symbols --doc` for docstrings.

`--format toon` emits a single root array for batches. `--format auto`
estimates token cost. Session, review hooks and error records use JSON.
Omit explicit TOON for JSON-only protocols and `impact`.

- On large scans, reduce `ASTRO_SIGHT_BATCH_WORKERS` or use
  `ASTRO_SIGHT_PARSE_BUDGET_MIB` to limit concurrent large parses.
  Narrowing the workspace can hide callers. `review` has no `--glob`.
- If behavior differs from this guide, check `astro-sight <command> --help`,
  `astro-sight --version` and `command -v astro-sight` (PowerShell
  `Get-Command astro-sight`). For a mise shim, check `mise which astro-sight`
  and, if inactive, inspect other PATH entries with `type -a astro-sight` in Bash.
