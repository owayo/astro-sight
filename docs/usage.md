# Usage

How to use each subcommand, with output examples. The commands that take a diff (`context` / `impact` / `review` / `dead-code` / `cochange`) are in [Diff Analysis](diff-analysis.md), output formats in [Output Format](output-format.md), and the configuration file in [Configuration](configuration.md).

Rust references include implicit names in literal format strings passed to `format!`, `format_args!`, `print!`, `println!`, `eprint!`, `eprintln!`, `write!`, and `writeln!`, including named width/precision. Explicit named arguments override implicit captures. Names spelled with escapes (`\x`, `\u{...}`) or split by a string line continuation (`\` and a newline) are counted too, even in files where the name never appears verbatim. Original byte positions are preserved for raw/cooked strings, Unicode escapes, and CRLF. Ordinary text, escaped braces, generated format strings, macro definitions, and unknown enclosing macros add no captures. Macro aliases and general macro/name resolution are outside this syntactic scan. See the [Rust formatting rules](https://doc.rust-lang.org/std/fmt/#named-parameters).

For JavaScript, TypeScript, and TSX identifiers, `refs` decodes Unicode escapes before matching names. A search for `foo` also finds `\u0066oo()` and `f\u{6F}o()`. Locations refer to the original source.

The Rust weak keywords `default`, `gen`, and `union` always count as names in the arguments of macros and attributes. Besides `assert_eq!(union(1, 2), 3)`, `refs` also lists the item name in an attribute such as `#[serde(default)]`.

## Global Options

```bash
# Compact JSON by default (one line, for AI agents)
astro-sight symbols --path src/main.rs

# Indented output for humans (JSON only)
astro-sight symbols --pretty --path src/main.rs

# TOON output (the same content in fewer tokens)
astro-sight symbols --path src/main.rs --format toon

# Pick whichever of json / toon is estimated to use fewer tokens
astro-sight symbols --path src/main.rs --format auto
```

`--format json|toon|auto` selects the output format. The default is `json`, and `format` in `config.toml` changes the default too (precedence: **CLI `--format` > `config.toml` > `json`**). Details are in [Output Format](output-format.md).

## Review Flow for Agents

```bash
# 1. Start the review of a whole diff with review
astro-sight review --dir . --git

# 2. Pair context and impact around an edit
astro-sight context --dir . --git
astro-sight impact --dir . --git

# 3. Read structure with symbols, and look up identifiers with refs
astro-sight symbols --path src/main.rs
astro-sight refs --name "AppService" --dir src/

# 4. Use ast only to pin down an exact syntax node
astro-sight ast --path src/main.rs --line 10 --col 0

# 5. Use lint for recurring structural checks
astro-sight lint --path src/main.rs --rules rules.yaml
# Show all calls in source order to trace chains of three or more functions within a file
astro-sight sequence --path src/main.rs
# Show only calls made directly by main
astro-sight sequence --path src/main.rs --function main

# 6. Batch two or more different queries into one session
printf '%s\n' \
  '{"command":"symbols","path":"src/main.rs"}' \
  '{"command":"refs","name":"AppService","dir":"src"}' \
  | astro-sight session
```

When a free function is removed, `review` distinguishes an independent Python
module's plain, unique function definition and its bare reads from references to
the removed function. It also recognizes Rust values bound by ordinary `let`
statements and function parameters within their scope. These occurrences remain
visible in `refs`, but do not keep an otherwise unreferenced removal blocking.
Imports, qualified calls, ambiguous definitions, conditional bindings, and
unresolved cases retain the conservative classification. Python reflection and
Rust macro expansion prevent these new binding proofs; Python stub/package
variants of the removed module are treated as the same module.

Shortening a Rust return type from `crate::model::Card` to `Card` with an explicit
`use crate::model::Card` is reported as `rust_explicit_import_path` compatibility
when both versions resolve to the same nominal definition and unconditional
module placement. Related references in `review --hook` are informational.
The initial proof requires a single changed file and no other token changes.
Changed definitions or module wiring, type aliases, globs, `as`, attributes,
macros, generics, and existing bare references to the imported name keep blocking.
The target file must declare no child modules, inline or external: a new private
import can change names used by a child's `use super::*`.
Includes, their aliases, and opaque macros or attributes also keep blocking when
source placement cannot be established throughout the project.

## ast: Extract AST Fragments

```bash
# The AST node at a position
astro-sight ast --path src/main.rs --line 10 --col 0

# A range
astro-sight ast --path src/main.rs --line 10 --col 0 --end-line 20 --end-col 0

# The top-level AST of the whole file
astro-sight ast --path src/main.rs

# Set the depth and the number of context lines
astro-sight ast --path src/main.rs --line 10 --col 0 --depth 5 --context 5
```

`text` and `snippet` are truncated at 256 characters, so the response size stays under control even on the huge lines of minified or generated code.

`--depth` (`depth` in session and MCP) is capped at 256 levels. A larger value expands 256 levels and adds a warning to `diagnostics` saying the expansion was cut off.

For JavaScript and TypeScript, including JSX and TSX, `ast` and `symbols` report a syntax error in `diagnostics` when a single- or double-quoted string contains an unescaped line break (LF, CR, or CRLF). Backslash line continuations, template literal text and quoted JSX attribute values can span lines.

## symbols: Extract Symbols

```bash
# List the functions, structs, classes, and so on in a file (compact output)
astro-sight symbols --path src/main.rs

# Compact output with docstrings
astro-sight symbols --path src/main.rs --doc

# The full output (includes hash, range, and doc)
astro-sight symbols --path src/main.rs --full

# Symbols of every source file in a directory, as NDJSON
astro-sight symbols --dir src/

# Filter with a glob
astro-sight symbols --dir src/ --glob "**/*.rs"
```

Compact output:
```json
{
  "path": "src/service.rs",
  "lang": "rust",
  "symbols": [
    { "name": "AppService", "kind": "struct", "ln": 23 },
    { "name": "default", "kind": "fn", "ln": 40, "cx": 1, "cn": "AppService" }
  ]
}
```

| Field | Meaning |
|---|---|
| `name` | Symbol name |
| `kind` | Short form of the kind (`fn` / `method` / `class` / `struct` / `enum` / `union` / `iface` / `trait` / `var` / `const` / `mod` / `import` / `type` / `field` / `param`) |
| `ln` | Line of the name (0-indexed). It matches the definition in `refs` even when annotations, attributes, or the return type are on earlier lines |
| `cx` | Cyclomatic complexity, for functions and methods only (1 + the number of branch nodes). The counting rules are below the table |
| `cn` | Name of the container that encloses the symbol. For a method inside `impl Default for AppService`, it is `AppService`. Use it to tell methods with the same name apart |
| `doc` | Docstring (only with `--doc`) |

`cx` follows McCabe's counting rules, so the same logic gets the same value across languages. Whether a catch-all arm such as `default:` or `_ =>` counts depends on the grammar, though, and the value can be off by ±1.

- Branches inside nested functions / closures, local functions, and `async` blocks are not counted
- For switch/match, only the arms count, not the statement itself
- A lone `else` (other than `else if`) is not counted
- The ternary operator counts; the null-coalescing operator does not
- Expression forms of branching (C# switch expressions, PHP `match`) and Ruby's modifier-form guard clauses (`return 0 if x`) get the same value as the statement forms

### Extracted Declarations

Besides declarations of functions, methods, classes, structs, enums, types, and so on, the following forms are each extracted as a symbol. Extracted symbols are also covered by the public API diff (api.add / api.rm / api.mod in `review`) and by dead-code (exceptions are noted per item).

- At file scope, the list includes Python assignments, Ruby and PHP constants, Go `const` and `var`, Swift `let` and `var`, Kotlin properties, C and C++ `extern` variables, and C++ constants. It also includes Swift and Kotlin `typealias`, C and C++ `typedef`, C++ type aliases declared with `using`, C# delegates, and Java annotation types and elements. C and C++ `#define` and Rust `macro_rules!` have kind `macro`. These declarations are excluded from dead-code detection. See [changes to file-scope declarations](diff-analysis.md#changes-to-file-scope-declarations).
- JavaScript / TypeScript destructuring (`export const { auth, signOut } = NextAuth()` / `const [first, second] = pair()`) yields one symbol per bound name. Property keys (`key` in `{ key: renamed }`) are not included, and `ln` is the line of each name. Local destructuring inside a function is extracted just like a normal `const`
- `var` declarations, generator functions (`function*`), and `abstract class`
- JavaScript / TypeScript functions written directly in an export (`exports.convert = function (value) {…}`, `module.exports = { convert: (value) => value }`, `export default (value) => value`). The name is the export name. Without one, it is the function's own name, or `module.exports` / `default`. They are not covered by the public API diff or dead-code
- Java / C# `record` (treated as `class`) and Go type aliases (`type A = B`)
- JavaScript and TypeScript class fields initialized directly with an arrow or function expression have kind `method`. The list also includes private, quoted and computed method names. TypeScript `declare function`, a Go package-level `var` binding a single function literal and a Python `lambda` assigned to a single name have kind `function`. See [changes to functions stored in fields and variables](diff-analysis.md#changes-to-functions-stored-in-fields-and-variables).
- Rust trait methods (including required methods without a body). They inherit the trait's visibility, so removing a method of a `pub trait` or changing its signature shows up as api.rm / api.mod. They are not covered by dead-code

The following declarations appear only in the `symbols` list and in `metrics`. Impact analysis, the public API diff, and dead-code do not use them: they are invoked by syntax, so their uses cannot be found by name, or the declarations inside them are listed on their own.

| Declaration | Name | `kind` |
|---|---|---|
| Constructors: C#, Kotlin `constructor(…)`, and the compact form in Java records | The class name | `method` |
| Swift `init`, `deinit`, and `subscript` | As written | `method` |
| Destructors: C# and C++ | `~Order` | `method` |
| Operators: C#, C++, and Swift `static func ==` | `operator+`, `operator bool`; `==` in Swift | `method` (`fn` outside a type) |
| C# indexers | `this[]` | `method` |
| C# local functions | As written | `fn` |
| Namespaces: C# `namespace Shop.Orders;`, C++ `namespace a::b { … }`, TypeScript `namespace Geometry { … }` and `declare module 'x' { … }` | As written (without the quotes for `declare module`) | `mod` |
| C / C++ `typedef struct { … } point_t;` (also `union` and `enum`) | `point_t` | `struct` / `union` / `enum` |
| `type Out;` in a Rust trait | `Out` | `type` |

TypeScript interface / abstract methods and Go interface methods are not extracted at the moment.

### Excluding and Reporting Generated Files

`refs --dir` and `symbols --dir` leave generated files out of the scan by default. Whether a file is generated is decided in this order:

- `linguist-generated` in `.gitattributes` decides first, as GitHub Linguist reads it: the attribute set (`linguist-generated`) or any value other than `false` (`=true`, `=0`, ...) marks the file generated, and unset (`-linguist-generated`) or `false` keeps it without looking at its name or header. `!linguist-generated` returns to unspecified. Attributes follow Git's rules: `.gitattributes` in a subdirectory overrides its parents, a later line wins, `$GIT_DIR/info/attributes` has the highest precedence, the user's `core.attributesFile` (or `~/.config/git/attributes`) the lowest, and a `.gitattributes` missing from the work tree is read from the index. The system-wide attribute file and the system / Git installation configuration are not read. Outside a Git work tree, only the `.gitattributes` files inside the scanned directory are read
- Without the attribute, the file name is that of a minified file, a bundle, or an IDE helper
- Or a generated-file declaration comment (`@generated`, `Code generated by ...`, `DO NOT EDIT THIS FILE`, and so on) appears within the first 4KiB and 40 lines of the file. This includes forms that use `@generated` as the verb, such as the current tree-sitter header `Automatically @generated by tree-sitter` and `This file is automatically @generated by Cargo.`

Only the declaration form at the start of a comment line counts as a marker, so string literals and ordinary comments that merely mention "automatically generated comments" do not trigger it. In the `@generated` forms, only the end of the comment, `by` / `from` / `using`, or sentence punctuation may follow, so descriptions such as `@generated code is validated here` or `@generated-compatible` do not count either.

When the attributes cannot be resolved (an attribute file or the index cannot be read, or the repository cannot be opened), the affected files are not excluded at all, not even by name or header, because an unset attribute might have kept them. They are scanned as ordinary sources and reported in `truncations` with `reason: "generated_detection_unavailable"`, one entry per cause with the number of files and a few example paths (`path` is the directory of an unreadable `.gitattributes`). dead-code candidates, the API diff, and cochange use the same decision and report such files in their own output (`truncations`, or `GeneratedAttrLookupFailed` for cochange). The TS literal union proof uses it too, and does not hold when the attributes cannot be resolved.

When at least one file is excluded, a machine-readable `skipped` always appears on stdout; no `skipped` means nothing was excluded. `paths` holds the first 50 paths in a deterministic sort order. The total is always in `generated`, and `truncated` tells whether paths were left out. In `refs`, `paths` is also shortened when the results would not fit in the output limit together with it, and `paths_limited_by: "token_budget"` then marks the cut (see [Output Limits](#output-limits-and-result_summary)).

```json
{"symbol":"foo","refs":[],"skipped":{"generated":2,"paths":["gen/a.rs","gen/b.rs"]}}
```

`symbols --dir` prints NDJSON, so it adds one control record with the same `skipped` object at the end (with `truncations` too when the generated-file decision could not be applied). `refs --names` with several names keeps its "one record per symbol" form and adds the shared `skipped` once, to the first record. Batch responses of session / MCP keep their root array.

To scan without the exclusion, pass the global option `--include-generated`.

```bash
astro-sight --include-generated refs --name foo --dir .
astro-sight --include-generated symbols --dir src
```

`skip_generated = false` in the configuration file does the same, and so does the environment variable `ASTRO_SIGHT_NO_GENERATED_EXCLUSION=1`, kept for backward compatibility. When the last segment of a glob names a concrete file, as in `**/parser.c`, the explicit request is honored and that file is scanned. An ordinary filtered scan such as `**/*.c` keeps the default exclusion.

## calls: Extract the Call Graph

```bash
# Every call relation in a file
astro-sight calls --path src/main.rs

# Only the callees of one function
astro-sight calls --path src/main.rs --function cmd_ast
```

Compact output (grouped by caller):
```json
{
  "lang": "rust",
  "calls": [
    {
      "caller": "cmd_ast",
      "range": [63, 0, 120, 1],
      "callees": [
        { "name": "read_file", "ln": 65, "col": 24 },
        { "name": "CacheStore::hash", "ln": 66, "col": 16 }
      ]
    }
  ]
}
```

With `--pretty`, the output switches to the complete form, where callers and callees are objects and call sites are included.

`--function <name>` narrows the output to the **calls going out of** `<name>` (its callees). To find who calls `<name>` (its callers), use `refs --name <name>` instead of `calls` (it includes calls from other files, and `ctx` holds the calling line).

## imports: Extract Import Dependencies

```bash
# The modules a file refers to
astro-sight imports --path src/main.ts

# Several files, processed in input order
astro-sight imports --paths src/main.ts,src/worker.ts
```

The import / use / include / require statements of all 16 languages are extracted from the tree-sitter AST, with `src`, `ln`, `kind`, and `ctx`. `kind` is `import`, `use`, `include`, `require`, or `reexport`. `reexport` marks `export … from` in JavaScript / TypeScript / TSX.

For JavaScript / TypeScript / TSX, besides ordinary import statements and `require()`, `import("./module")`, `` import(`./module`) `` without substitutions, and TypeScript's `import x = require("./module")` are recognized too. For call forms, only the first argument is treated as the dependency.

A target that is only known at run time is left out. That covers template literals containing `${expr}`, Ruby strings containing `#{expr}`, and PHP such as `require __DIR__ . '/x.php'` or `require "$dir/x.php"`. Python's `from __future__ import annotations` is left out as well, because it is an instruction to the compiler rather than a dependency.

## refs: Search References Across Files

```bash
# Search the workspace by symbol name
astro-sight refs --name "extract_symbols" --dir src/

# Narrow the files with a glob pattern
astro-sight refs --name "AstgenResponse" --dir src/ --glob "**/*.rs"

# Search several symbols at once (NDJSON, one line per symbol)
astro-sight refs --names "AppService,AstgenResponse" --dir src/

# Change the output limits (default 100 results / 3,000 tokens)
astro-sight refs --name "new" --dir . --max-results 500
astro-sight refs --name "new" --dir . --max-results unlimited --token-budget unlimited
```

Output (`astro-sight refs --name extract_symbols --dir .`):
```json
{
  "symbol": "extract_symbols",
  "refs": [
    { "path": "src/engine/symbols/mod.rs", "ln": 107, "col": 7, "ctx": "pub fn extract_symbols(...)", "kind": "def" },
    { "path": "src/commands/api_changes/exported.rs", "ln": 45, "col": 39, "ctx": "let syms = crate::engine::symbols::extract_symbols(root, source, lang_id).ok()?;", "kind": "ref" }
  ]
}
```

`path` is relative to `--dir`. `--name` does not accept an empty string, and `--names` with only empty elements (for example `",,,"`) returns `INVALID_REQUEST`. `--dir` accepts only a directory; a file path also returns `INVALID_REQUEST`.

### Files astro-sight Cannot Parse

`refs` searches only the [languages astro-sight parses](languages.md). Unparsed source files that may contain a requested name are not dropped silently: they are listed in `truncations` with `reason: "unanalyzable_source"`, one entry per extension (the same report format as `dead-code`). References inside them were not searched, so a zero result does not mean the name is unused there.

```json
{"symbol":"greetUser","refs":[],"truncations":[{"reason":"unanalyzable_source","message":"1 \".applescript\" file(s) were not analyzed (no parser for this language); references inside them are not counted (e.g. sample.applescript)","detail":{"extension":"applescript","count":1,"examples":["sample.applescript"]}}]}
```

- Only extensions that are certainly program or template languages are reported (`.vue` / `.svelte` / `.applescript` / `.scala` / `.lua` / Objective-C `.m` / Objective-C++ `.mm`, and so on). Images, documents, and data are not, so that the report does not bury the sources that matter
- The report includes unparsed sources whose contents may match a requested name (substring matching, ignoring ASCII case). Unreadable files, files above 100MB, and uncertain encodings remain reported because absence cannot be checked. Hits in parsed sources do not affect this report. `refs --names` attaches it once, to the first record, like `skipped`; it covers any requested name, without repeating the report for each name
- Each extension reports its full count and up to three example paths; matching extension groups are not silently dropped. API closure proofs and dead-code retain all unparsed source files without filtering by name
- The search scope is what `--dir` and `--glob` select. `--glob "**/*.rs"` leaves `.vue` files out of the scope, so they are not reported

When the scope contains files but **none of them can be searched**, `refs` fails with `UNSUPPORTED_LANGUAGE` (exit code 1) instead of returning an empty list, as `symbols --path` does for a single file. This counts every matched file, including documents and images, and the message lists the extensions and up to three paths. The same applies to `refs --names`, `session`, and MCP.

```bash
astro-sight refs --name greetUser --dir . --glob "*.applescript"
```

```json
{"error":{"code":"UNSUPPORTED_LANGUAGE","message":"No file in a language astro-sight can parse is in the search scope: 1 file(s) matched (.applescript: 1; e.g. sample.applescript), so references cannot be searched"}}
```

The error is not raised when the scope matches no file at all (an empty directory, or a glob that matches nothing), when it contains generated files excluded by default (reported in `skipped`), when an extensionless file could not be read to look for a shebang, or when it contains Angular templates linked from a component. In those cases the search runs as usual, and the result is an empty list only when nothing is found.

### Bash Variables

Bash searches include variable assignments, `$NAME` / `${NAME}` expansions, and names in `local`, `export`, `declare`, `typeset`, and `readonly`. Single and batch searches return the same occurrences. Comments and single-quoted strings are excluded. Assignments and expansions do not count as uses of a same-named shell function in `dead-code` or API change analysis. Names passed to declaration commands remain conservative function references there, because these commands and even `builtin` / `command` can be overridden by functions. In public search output, a recognized declaration name is a definition unless the command is overridden in the same file or the file has parse errors. Function options such as `export -f` and dynamic declaration options are references. Commands such as `read NAME` and `printf -v NAME` retain their existing word-based classification.

### Output Limits and `result_summary`

A frequent identifier returns thousands of results in one call, and the token cost balloons however well the representation is optimized (measured when the limits were introduced: `refs --name new --dir .` on this repository returned 1,846 results ≈ 68,000 tokens). An agent has no way of knowing before the call that an identifier is frequent, so a default limit of **100 results / an estimated 3,000 tokens** applies (the same query then fits in about 2,600 tokens).

- **The analysis does not stop.** Everything is analyzed so that `total` is exact, and only the output is cut. Stopping the scan at a count would lose both the exact total and the breakdown of what was omitted
- `result_summary` appears only when at least one result was omitted. A normal query that stays within the limits gets no `result_summary`, and its output is byte for byte the same as with the limits removed (`unlimited`). When only the sample paths in the reports had to be shortened, there is still no `result_summary`; the shortened lists carry `paths_limited_by` / `examples_limited_by` instead (see below)
- The limits apply only to the output. `dead-code`, the API diff, and the hook decisions use the full internal results
- Both `--max-results` and `--token-budget` accept `unlimited`. The minimum of `--token-budget` is 256 (below that, the summary itself does not fit)
- `refs --names` shares one budget across the whole call, handed out round-robin. A limit per name would make the total grow with the number of names, and filling from the front would let one frequent name eat the whole budget and leave 0 results for the rest
- The same limits apply to `max_results` / `token_budget` in `session` (a number or `"unlimited"`) and to `refs_search` / `refs_batch_search` in MCP
- **Paths in the reports give way to the results.** `skipped.paths` and `truncations[].detail.examples` are samples for diagnosing what was left out of the scan. When they do not fit in the budget together with the results up to `--max-results`, the samples are cut first: every list keeps the same number of paths from its head, and the counts (`skipped.generated`, `detail.count`) stay. A list that was cut carries `paths_limited_by` / `examples_limited_by: "token_budget"`, and the `message` of an `unanalyzable_source` entry lists only the paths that remain. Results are cut only when they still do not fit with every list at zero paths. This keeps a long list of generated-file paths from pushing every result out of the output
- **A budget that cannot be met is reported.** The summary has a fixed cost, so with many names and a small budget, the budget is exceeded even with 0 results shown. `result_summary.budget_exceeded: true` then signals that you need a larger budget, fewer names, or a narrower `--glob`. In `refs --names`, the per-name breakdown of omissions (the rollup) is kept within "the budget of the whole call ÷ the number of names", so adding names does not multiply the summary. A name with no results at all gets no `result_summary`, so this flag does not appear when the reports alone exceed the budget

```json
{
  "symbol": "new",
  "refs": [ /* results within the limits */ ],
  "result_summary": {
    "shown": 64, "total": 1846, "omitted": 1782,
    "limited_by": ["max_results", "token_budget"],
    "limits": { "max_results": 100, "token_budget": 3000 },
    "complete_input": true,
    "by_kind": { "ref": 1782 },
    "by_lang": { "rust": 1776, "php": 5, "ruby": 1 },
    "files": [ { "path": "src/commands/tests/review_hook.rs", "count": 326 } ],
    "other_files": { "files": 128, "count": 1231 },
    "rollup_truncated": { "shown": 5, "available": 133 }
  }
}
```

`by_kind` / `by_lang` / `files` describe **only the omitted results** (a distribution that included the shown results would not let you recover the omitted part by subtraction). `by_lang` helps in repositories that mix several languages (polyglot). Bare-name matches pour in across languages (measured: in one polyglot repository, 2,521 of the 2,522 references to the name `search` were in other languages), and seeing the language mix tells you whether to narrow the search again with `--glob`. `files` has its own limit; the excess is folded into `other_files` and reported in `rollup_truncated` (so that the summary does not become a second output explosion).

`complete_input` tells whether `total` counts every input in the search scope. It is false when files were excluded from the scan as generated, failed to read or parse, or are sources in a language astro-sight cannot parse (`truncations`), which means `total` is not the true total for the whole repository. Files with an extension that is not recognized as a source (see above) are not counted against it.

If any files fail to load or parse, the result includes a top-level `failed_files` count and `complete_input: false`, even when no references were omitted. For `--names`, only the first result carries the shared count and flag. Each `result_summary` emitted because of an output limit also reports `complete_input: false`.

Both single and multi-symbol searches merge results directly with a fold/reduce per worker, without keeping an intermediate `Vec` per file for all files. For a symbol with a very large number of references the output itself is large, so narrow the languages with `--glob`, or lower the number of parallel workers with `ASTRO_SIGHT_BATCH_WORKERS` when needed (the default is the number of available CPUs).

A multi-symbol search (`refs --names`) runs the directory walk, the Aho-Corasick (AC) scan, and parsing once per file, regardless of the number of names. The patterns normally go into a single AC automaton (its size is nearly linear in the number of patterns; measured: 50,000 patterns ≈ 8MB). Only large inputs above `ASTRO_SIGHT_REFS_BATCH_CHUNK` (default 100,000) split the AC, and even then the file walk and parsing happen once and the results are the same regardless of the chunk size.

The auxiliary reference scans for Angular templates and Android XML are limited to 2MB and 1MB per file respectively. If a file grows after its metadata was checked, reading stops at the limit + 1 byte and the file is skipped.

For C/C++ `struct` / `class` / `union` / `enum` tag names, only definitions with a body count as Definitions, and `struct X` in `struct X *p`, `sizeof(struct X)`, casts, parameter types, and member declarations counts as a Reference. Standalone forward declarations count as neither a ref nor a def, so dead-code is unlikely to report a type tag in use as dead.

## lint: Check Rules

`lint` applies rules written in YAML to one file and returns the places they match. `--rules` reads one file, and `--rules-dir` reads every YAML file in a directory.

```yaml
- id: no-danger
  language: typescript
  severity: warning          # error / warning / info
  message: do not use danger
  pattern: danger            # text contained in an identifier
- id: no-eval
  language: javascript
  severity: error
  message: do not use eval
  query: '(call_expression function: (identifier) @f (#eq? @f "eval"))'   # a tree-sitter query
```

- Write the name that appears as `lang` in the output (the same as the `doctor` list) in `language`. Rules for `typescript` apply to both `.ts` and `.tsx`, and rules for `tsx` only to `.tsx`. Rules for other languages are skipped silently, so you can keep the rules of several languages in one place
- When `language` is not the name of any language, such as `ts` or `TypeScript`, the skipped rule is reported in `warnings`
- `pattern` matches part of an identifier and does not look inside strings and comments. Shorthand properties (`{ danger }`) and `#danger` in JavaScript and TypeScript, Ruby constants, and Bash variables count as identifiers
- Write either `query` or `pattern`. With both, `query` is used and `warnings` says so. Rules with neither and queries that do not compile are skipped and reported in `warnings`

## doctor: Check Language Support

```bash
astro-sight doctor
```

`doctor` checks which languages are available, and reports the ABI version of each tree-sitter language.

## session: NDJSON Streaming

```bash
echo '{"command":"symbols","path":"src/main.rs"}' | astro-sight session
```

`session` reads NDJSON requests from stdin and writes NDJSON responses to stdout, handling any number of requests in a row. It supports `ast`, `symbols`, `doctor`, `calls`, `refs`, `context`, `imports`, `lint`, `sequence`, `cochange`, `metrics`, `scan_symbols`, and `split_identifier`. Each request can contain up to 100 MiB (104,857,600 bytes), excluding the LF or CRLF line ending. When `ASTRO_SIGHT_WORKSPACE` is set, only paths under that directory are handled, and relative `path` / `dir` values in requests are resolved from the workspace root. An invalid workspace value (an empty string, non-UTF-8, a path that does not exist, and so on) ends the session with `INVALID_REQUEST`.

```bash
# calls
echo '{"command":"calls","path":"src/main.rs","function":"main"}' | astro-sight session

# refs
echo '{"command":"refs","name":"AstgenResponse","dir":"src/"}' | astro-sight session

# context (pass the diff directly; zsh's echo expands \n and breaks the JSON, so use printf)
printf '%s\n' '{"command":"context","dir":".","diff":"--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@\n+use new_mod;"}' | astro-sight session
```

`refs` in a session also requires `name` or `names` (not an empty string).

`split_identifier` accepts `name` or an array of `names`. For example, `{"command":"split_identifier","name":"HTTPServer2"}` returns `{"parts":[["HTTP","Server","2"]]}`. Requests accept up to 10,000 identifiers, each up to 1,024 UTF-8 bytes.

`scan_symbols` collects symbols for a project dictionary (`{"command":"scan_symbols","dir":"."}`). With `source_files` (paths relative to `dir`), it reads only those paths again. Full and incremental scans apply the same selection: `.gitignore`, `.ignore`, `.git/info/exclude`, and global excludes, hidden files, language detection, the 1 MiB limit, and the generated-file decision.

- In an incremental result (`full_scan: false`), each requested path lands in either `files` or `removed`. Both stand for the path and everything below it (paths starting with `path + "/"`): drop the dictionary entries of a `removed` path, and replace the entries of a `files` path with its content. Deleted files and directories, and paths a full scan would no longer return (excluded by ignore rules, hidden, symlinks, unsupported, generated, too large, or unparsable), go to `removed`
- On a case-insensitive file system, a path given with a different spelling is read under its actual spelling, and the given spelling goes to `removed`
- Paths that could not be judged because of a limit or a walk failure go to neither list; the result reports `complete: false` and `not judged: <path>` in `diagnostics`
- An existing directory, the project root (`.`), `.gitignore`, `.ignore`, `.gitattributes`, `.git/info/exclude`, or more than 10,000 paths switch to a full scan (`full_scan: true` with `full_scan_reason`). Replace the whole dictionary with a full result only when `complete` is `true`. When rules outside `dir` change (global excludes, a parent `.gitignore`), the caller requests a full scan

## metrics: Complexity and Dependency Metrics

```bash
astro-sight metrics --dir .
astro-sight metrics --dir src --component directory --component-depth 2
astro-sight metrics --dir . --glob '**/*.ts' --format toon
astro-sight metrics --dir . --component directory --component-depth 2 --base HEAD
```

`metrics` reports function cyclomatic complexity using the same branch-count convention as `symbols`, plus file and project counts, totals, averages and maxima. Anonymous functions not exposed by `symbols` are outside this inventory. Lines are zero-based.

Choose dependency components with `--component file|directory` (default `file`). Directory mode groups files by up to `--component-depth` parent segments relative to `--dir` (positive, default 1). At depth 2, `src/core/a.ts` and `src/core/b.ts` belong to `src/core`; root files belong to `.`. Internal edges are removed, duplicate edges are merged, and coupling and cycles are recalculated after grouping. `files` and `file_edges` retain file-level detail.

An edge `from → to` means from imports to. Each component reports direct `fan_in` / `fan_out`, `instability = fan_out / (fan_in + fan_out)` (0 for isolated components), and transitive `depends_on` / `used_by` (including self). `cycles` lists strongly connected components with at least two members, rather than enumerating every cycle. Self-imports add no file-to-file edge.

| Field | Definition (N = selected components) |
| --- | --- |
| `ccd` | Sum of unique reachable component counts, including self |
| `acd` | CCD / N |
| `propagation_cost` | CCD / N², between 0 and 1 |
| `propagation_cost_percent` | 100 × propagation cost |

All are 0 for an empty scope. Three isolated components have CCD=3, ACD=1 and PC=1/3. A chain A→B→C has CCD=6, ACD=2 and PC=2/3; a three-component cycle has CCD=9 and PC=1. Definitions include the diagonal; see [component dependency metrics](https://blog.hello2morrow.com/2014/12/assess-and-control-component-coupling-with-sonargraph-explorer/) and the [propagation-cost visibility matrix](https://www.hbs.edu/ris/Publication%20Files/05-016.pdf).

### Dependency Resolution and Coverage

The graph uses **static local imports**. Configuration is read only inside `--dir`; this is not full compiler or package-manager resolution.

| Language | Resolved scope |
| --- | --- |
| Rust | Declared modules, anchored `crate` / `self` / `super` and grouped `use`, verifiable bare imports, and literal/raw-string `#[path]`. Conventional roots, explicit and automatic Cargo targets, library names, and editions inform resolution |
| JS / TS / TSX | Relative imports and re-exports; JSONC `tsconfig.json` / `jsconfig.json` with `baseUrl`, `paths`, and single relative-file `extends` chains. Exact patterns take priority, then longest wildcard prefix, with ordered fallback targets |
| Python / C・C++ / Ruby / Zig | Root/`src` and relative modules / quoted includes / `require_relative` / file imports |

Unverified Rust alias/glob bindings, block-local imports, extern-crate bindings, files shared by several modules, conditional paths, and unknown editions remain conservative. Package or multiple `extends`, `rootDirs`, and `moduleSuffixes` produce diagnostics. Invalid configs, out-of-scope configs, and symlinked configs fail explicitly. Go, Java, Kotlin, Swift, C#, and PHP report `dependency_resolution_unsupported` while still measuring complexity. Runtime paths such as Bash `source`, qualified names without imports, and active cfg conditions are not evaluated. Conditional declarations are syntactic candidates. C/C++ sources and headers remain separate in file mode.

Verifiable nonlocal Cargo / package.json dependencies and standard-library specifiers appear separately in `external_dependencies`. Path/workspace dependencies and local overrides are not assumed external. `resolution_summary` counts observed static targets resolved locally, external, unresolved, or ambiguous, plus dynamic imports and unsupported/failed files. Counts include expanded Rust grouped imports, so they can differ from the number of graph edges and evidence records. Ambiguous imports are a subset of unresolved imports. `all_static_imports_resolved` means no unresolved targets or coverage diagnostics in the selected scope, not proof of runtime completeness.

For example, `use std::fs::{File, OpenOptions};` contributes two to `resolution_summary.external_imports`. `external_dependencies` records the shared declaration once. Separate `use` declarations retain their own records.

JavaScript and TypeScript relative imports can omit the extension even when the file name contains dots. For example, `./user.model` can resolve to `user.model.ts`, and `./task.content` can resolve to `task.content.tsx`. If both `user.model.ts` and `user.model.tsx` match at the same priority, `metrics` reports `ambiguous` and leaves the dependency unresolved.

Read `unresolved_dependencies`, `diagnostics`, `truncations`, `skipped` and `limitations` before interpreting the values. Ambiguous targets are reported rather than guessed. Failed sources remain in the inventory with diagnostics; their unobserved complexity and edges are absent. Ignore rules are respected. Generated files are excluded and reported unless `--include-generated` is set. `--glob` narrows the component inventory, leaving other targets unresolved. Empty `cycles` do not prove the full project acyclic. Processing retains neither all ASTs nor an N×N matrix: reachability traverses the condensed graph from each strongly connected component with linear working memory.

### Edge and Representative Cycle Evidence

`edges` / `file_edges` include `evidence`: declaration `path`, zero-based `line`, import specifier `source`, resolved file `target`, declaration `kind`, and `resolution` rule. Several declarations can support one edge.

`cycle_evidence` provides one representative closed path per strongly connected component (`cycle_evidence_mode: one_representative_per_scc`). `components` lists the entire SCC; `steps` contains real edges returning to the starting component, with their source evidence. A path need not visit every SCC member, and does not enumerate all simple cycles. Directory grouping retains the underlying file evidence; different steps can originate in different files.

### Baseline Commit Comparisons

`--base <rev>` resolves a commit SHA and remeasures its sources with the same engine, scope, glob, generated-file policy, and component granularity. The current side is the working tree, including selected untracked files. `comparison` contains `base_commit`, the full `baseline` with diagnostics, current-minus-baseline `delta`, and added/removed/changed components, edges, and SCC groups. Edge identity uses from/to, so moving a declaration alone is not an added dependency. `function_changes` pairs unique file/container/name functions by complexity; overloads and other ambiguous groups retain all candidates with `pairing: ambiguous_name_and_container`. Renames appear as additions/removals.

`normalization_changed` reports changes to N; read ACD/PC deltas alongside their denominators. `coverage_changed` reports changes in unresolved targets and other coverage evidence. Either side having unresolved targets or diagnostics yields `assessment: partial_observed_graphs`; a numerical decrease alone does not prove improvement. `added_cycle_groups` / `removed_cycle_groups` compare SCC member sets, not every possible cycle path.

Raw baseline blobs are written to a safe temporary Git snapshot without changing the original index, HEAD, or working tree. Materialization has repository-wide limits of 50,000 regular files and 512 MiB; exceeding them or encountering unsafe paths fails explicitly. Baseline source/config symlinks and submodules are not expanded; omissions in the selected scope are diagnosed.

Session request: `{"command":"metrics","dir":"src","component":"directory","component_depth":2,"base":"HEAD"}`. `base` is optional. MCP exposes `metrics_analyze` with the same options. Session output remains JSON; CLI and MCP content support JSON/TOON/auto.

## Batch Processing (ast, symbols, calls, imports, lint, sequence)

These commands process several files at once and print NDJSON (one line per file). A dedicated rayon pool processes the files in parallel while keeping the input order. By default the number of workers is the smaller of the available CPUs and 4, so that peak RSS does not grow with the number of CPUs even when tree-sitter parsers keep working memory for huge files in thread-local storage. A positive integer in `ASTRO_SIGHT_BATCH_WORKERS` changes the parallelism, up to the number of available CPUs. Results not yet printed are kept within a window of 8 times the number of workers, so peak RSS does not grow with the number of inputs. When stdout is closed, processing stops at the current window and the remaining files are not analyzed.

```bash
# Several files, comma-separated
astro-sight symbols --paths src/lib.rs,src/cli.rs,src/main.rs

# Read the list from a file
find src -name '*.rs' > /tmp/files.txt
astro-sight symbols --paths-file /tmp/files.txt

# Batch ast / calls / imports / lint / sequence work the same way
astro-sight ast --paths src/lib.rs,src/main.rs --depth 2
astro-sight calls --paths src/lib.rs,src/main.rs
astro-sight imports --paths src/lib.rs,src/main.rs
# In each file, show only calls made directly by main
astro-sight sequence --paths src/lib.rs,src/main.rs --function main
```

`--paths` / `--paths-file` need at least one valid path; an empty list returns `INVALID_REQUEST`. `--paths-file` is read with a 100MB limit.

For `ast`, `--line` and `--col` select the same position in every file. Add `--end-line` and `--end-col` to select a range. Each result matches a separate `--path` invocation. Errors for unreadable files keep their place in the input order.

An error for an individual file is printed as a JSON error on its line (the process still succeeds):
```jsonl
{"path":"src/lib.rs","lang":"rust","symbols":[...]}
{"error":{"code":"FILE_NOT_FOUND","message":"File not found: nonexistent.rs"}}
```

## mcp: MCP Server Mode

`mcp` runs a JSON-RPC 2.0 (Model Context Protocol) server over stdio, for clients such as Claude Desktop and Cursor. The current directory at startup is the workspace, and files outside it are rejected with `PATH_OUT_OF_BOUNDS`. Relative paths are resolved from there too, so start it with the repository you want to analyze as the current directory.

```bash
astro-sight mcp
```

Tools (12):

- `metrics_analyze` - measure complexity, dependencies, cycles, ACD and propagation cost
- `ast_extract` - extract AST fragments
- `symbols_extract` - extract symbols
- `calls_extract` - extract the call graph
- `refs_search` - search references across files (one symbol)
- `refs_batch_search` - search references of several symbols at once
- `context_analyze` - analyze the impact of a diff
- `imports_extract` - extract import/export relations
- `lint` - AST pattern matching with YAML rules
- `sequence_diagram` - generate a Mermaid sequence diagram
- `cochange_analyze` - detect co-change patterns
- `doctor` - check language support

MCP client configuration:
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

## Error Output

Errors are printed to stdout as JSON, and the process normally exits with code 1:

```bash
astro-sight ast --path nonexistent.rs
```

```json
{"error":{"code":"FILE_NOT_FOUND","message":"File not found: nonexistent.rs"}}
```

`review --git` retries input changes and Git indexing short reads up to three attempts. If the input still does not stabilize, normal review and `--hook` return one `REVIEW_INPUT_CHANGED` JSON error with exit 2. The hook also prints a rerun instruction to stderr. Blocking hook findings and other errors keep exit 1. Explicit diff and stdin inputs are not retried; see [diff analysis](diff-analysis.md#skipping-directories-outside-git).

When a downstream command ends first and closes the stdout pipe, as in `astro-sight symbols --dir src | head`, astro-sight exits 0 without printing a panic. This keeps ordinary paging and sampling on the command line working; other analysis errors return a JSON error and exit code 1.
