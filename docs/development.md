# Development

[README](../README.md)

## Setup and checks

<!-- standard:dev:start -->
Requires [mise](https://mise.jdx.dev/). Tool versions are pinned in `mise.toml`.

```bash
make setup   # Install the toolchain (mise) and dependencies
make ci      # Run the same checks as CI (no changes)
```

| Command | Description |
|---|---|
| `make setup` | Install the toolchain (mise) and dependencies |
| `make build` | Build a debug binary |
| `make release` | Build a release binary |
| `make run` | Run the debug binary (arguments via ARGS="...") |
| `make test` | Run the tests |
| `make lint` | Run clippy with warnings as errors |
| `make fmt` | Format the code (rewrites files) |
| `make fmt-check` | Check the formatting (no changes) |
| `make check` | Run fmt-check and lint (no changes) |
| `make ci` | Run the same checks as CI (no changes) |
| `make install` | Install the release binary to INSTALL_PATH (default /usr/local/bin) |
| `make uninstall` | Remove the binary from INSTALL_PATH |
| `make clean` | Remove build artifacts |

Run `make` to list every target. Releases are published from GitHub Actions (**Actions → Release → Run workflow**).
<!-- standard:dev:end -->

When a `[patch]` in `.cargo/config.toml` swaps in local tree-sitter crates, `Cargo.lock` changes only on your machine and `--locked` stops the build. Run `make ci CARGO_FLAGS=` to test that local change.

## Prerequisites

Development assumes [mise](https://mise.jdx.dev/). The versions of Rust and of the test runner [cargo-nextest](https://nexte.st/) are pinned in `mise.toml`, and every Makefile target calls `cargo` of that version through `mise exec --`, so the versions are the same even when mise is not activated in the shell. `mise.lock` pins the download URLs and checksums; after changing a version, regenerate it with `mise lock --platform linux-x64,linux-arm64,macos-x64,macos-arm64,windows-x64` (CI installs the tools with `--locked`, so a stale lock stops it). Besides mise, you need a C compiler (to build the tree-sitter parsers; Xcode Command Line Tools on macOS) and git (the integration tests create temporary repositories and run `git`).

To use `cargo` on `PATH` without mise, add `SYSTEM_TOOLS=1`. The versions may then differ from `mise.toml`, and `make test` also needs `cargo-nextest` on `PATH`.

```bash
make ci SYSTEM_TOOLS=1
make install SYSTEM_TOOLS=1
```

## Same Checks as CI

Cargo 1.100 reports an `unused dependency` warning for `tree-sitter-kotlin`. This crate builds the Kotlin C parser that `ffi_kotlin` in `src/language.rs` links statically. With `--all-features`, Cargo also reports `mimalloc` because the heap profiler selects the `dhat` allocator.

Rust owner regressions in `impact_rust_private_helpers` compare functions, constants in non-leaf modules, enum variants, and standard `format!` arguments against real callers, rebinding, macro replacement, `#[path]`, and `include!`. Regressions for implicit format captures and crate-anchored imports next to non-standard macros in function bodies of the changed file are in `impact_rust_same_named_constants`. Direct staged analysis keeps its conservative behavior; the additional owner proofs apply to ordinary analysis. The `impact_rust_private_include` tests cover literal includes in library and binary targets, includes in other workspace members, and callers introduced by includes and macros.

`rust_private_inline_test` checks that updating an inline test's call arguments does not invalidate private-module placement evidence. This comparison preserves inline module headers and closing boundaries, imports, attributes and macros; it excludes ordinary function bodies. Unchanged real descendant callers stay blocking, and `refs` retains unrelated same-name method occurrences.

On Linux and macOS, CI only runs `make setup` and the targets that make up `make ci` (`make check` and `make test`), so a local `make ci` runs the same checks. Tests run with the default features, the same as the released binary. Clippy runs with both the default features and `--all-features`, to check the heap profiler code (the `dhat-heap` feature) as well.

`make test` runs the unit and integration tests with cargo-nextest, each test in its own process (settings in `.config/nextest.toml`), and then the doctests with `cargo test --doc`, which nextest does not run. To run only some tests, call nextest through mise, as in `mise exec -- cargo nextest run <filter>`.

The lint job, the test jobs, and the six release-target builds start independently. CI splits the tests across runners with nextest's `--partition slice:<m>/<n>`: two runners each on Linux and macOS (`make test TEST_PARTITION=slice:<m>/2`) and five on Windows, which calls `cargo nextest run` directly. Only the first runner of each OS runs the doctests; the others pass `TEST_DOC=0`. The first macOS runner runs `make ci`, so it also covers the lint for macOS without taking another macOS runner. The number of runners aims to have every one finish around the time the release builds do (about 7 minutes). macOS runners vary a lot in speed, so the first macOS runner, which also runs the lint, can take longer than the builds.

Test jobs have a 40-minute limit on macOS, 25 minutes on Windows, and 20 minutes on Linux. With a cold cache, setup and compilation before nextest can take 15–17 minutes on macOS and about 11 minutes on Windows. The limits also allow time to run the tests and save the cache.

Tests keep the default concurrency (the number of CPUs). Most of their time goes to starting `git` and `astro-sight` processes, and more concurrency than CPUs made them slower on the 4-core Linux and Windows runners. The CPU-bound Rust impact and visibility stress tests (`deep_nesting::rust_impact_proofs_handle_deep_nesting` and `deep_nesting::rust_visibility_paths_handle_deep_nesting`, with a 300-second deadline per command) start first and each count as two tests. The two cfg/glob public-surface regressions also start early and each use two slots because they check several configurations in normal, staged, and hook output. The three typed-input factory regressions also start early and each use two slots to check multiple configurations in normal, staged, and hook output. The three typed-array regressions use the same priority and slot count. The discriminated-union removal flow regression uses the same settings. On Windows, the tests put temporary files in `runner.temp`, on the same drive as the workspace; with the default `TEMP` on `C:` the same tests took 1.6 times as long. The test step also puts Git's own `git.exe` (in the directory that `git --exec-path` prints) first on `PATH`. The `git.exe` found on `PATH` is a wrapper that starts it as another process, and skipping the wrapper made the tests about 25% faster on the same runner.

Only pushes to main save the build caches; pull requests restore them without saving, so they do not fill the 10 GB cache limit and evict the caches of main. Each kind of job has its own cache key (`lint`, `test`, `build-<target>`), and the test runners of an OS share one key that the first runner saves.

Each CI job installs the tools in `mise.toml` through `.github/actions/setup-tools`. Rust does not use the rustup that comes with the runner image: mise installs rustup and the toolchain into job-local `RUSTUP_HOME` and `CARGO_HOME` directories under `runner.temp`. rust-cache puts the `rustc -vV` of every installed toolchain into the cache key, so when the image's own stable toolchain differed from the version in `mise.toml`, the key changed with the image version and jobs missed the caches that main had saved (on macOS, the release builds went from about 3 minutes to 9–12). The job-local homes hold only the `mise.toml` toolchain, so the key no longer depends on the image, and the action stops the job if rustup sees any other toolchain. Installing rustup adds about a second per job. Nothing is installed with `cargo install`, so `CARGO_HOME/bin` is not cached (`cache-bin: false`). On Windows, mise-action extracts the mise zip with `unzip`, which some `windows-latest` images lack (newer images do not ship it with Git for Windows either), so `.github/actions/windows-unzip` first puts an `unzip.cmd` that extracts with the `tar.exe` bundled with Windows at the front of `PATH` on every image and checks it on a small zip (the build in `release.yml` does the same).

Cargo commands get `--locked` by default. When a `[patch]` in `.cargo/config.toml` swaps in local tree-sitter crates, `Cargo.lock` changes only on your machine and `--locked` stops the build. Empty `CARGO_FLAGS` in that case, as in `make ci CARGO_FLAGS=`.

After installing the binary, `make install` also writes the skills for Claude Code and Codex. `SKILL_TARGETS` selects which ones (default `claude codex`).

```bash
make install SKILL_TARGETS=          # no skills
make install SKILL_TARGETS=claude    # the Claude Code skill only
```

`make uninstall` removes only the binary and keeps the skills it wrote.

After an install, check `command -v astro-sight` and `astro-sight --version`. If a mise shim is selected, `mise which astro-sight` shows the actual executable. A different copy can take precedence over the default `/usr/local/bin` installation. Set `INSTALL_PATH` to the directory containing the selected executable, for example `make install INSTALL_PATH="$HOME/.cargo/bin"`; do not replace the shim itself.

The Bash, Swift, and TypeScript grammars have local patches. Their dependency versions match the vendored package versions exactly so a dependency update cannot silently bypass the patches. Update each grammar and its regression tests together. Kotlin 0.3.5 remains pinned because newer releases require an incompatible tree-sitter runtime.

## Heap Profiling

With the `dhat-heap` feature, a run writes a breakdown of the heap to `dhat-heap.json` in the working directory. Use it to measure where memory goes on a large repository.

```bash
mise exec -- cargo run --release --locked --features dhat-heap -- symbols --dir .
```

## Usage Statistics Tool

`tools/usage-stats` ([Usage Statistics](integrations.md#usage-statistics)) is a Cargo project separate from the root, and `make ci` does not cover it. To install it as a command, run `make -C tools/usage-stats install`.

## Releases

Run **Actions > Release > Run workflow** on GitHub Actions. One run goes through the following steps in order.

1. Rewrite the version in `Cargo.toml` and `Cargo.lock`, commit it, tag it `v<version>`, and push
2. Build 6 targets (Linux x86_64 and ARM64 with both GNU and musl, macOS Apple Silicon, Windows x86_64) and create a GitHub Release with the archives and `SHA256SUMS-<version>.txt`
3. Rewrite the formula in the Homebrew tap (`owayo/homebrew-astro-sight`) to point directly at this version's archives, and submit an update manifest to winget-pkgs

The version format is `yy.m.counter` (for example `26.9.103`). The year and month follow Japan Standard Time; the counter goes back to 100 when the month changes and increases by 1 with every release within the same month. If a tag for the same version already exists, the run stops without doing anything.

With `dry_run` enabled, the run only computes the next version and prints it to the log, without a commit, a tag, a build, or a release. The CI build job builds the 6 targets with the same settings on every push to main and every PR.

When the repository lacks the settings for the tap or for winget-pkgs, that job prints a warning and is skipped, and the release itself does not stop. The results appear in the run's Summary.

## Reference Scan Performance

With Python 3.9 or later, compare two release binaries using the same Rust toolchain and release profile:

```powershell
python tools/bench-refs.py `
  --baseline C:/temp/astro-before.exe `
  --candidate C:/temp/astro-after.exe `
  --output-directory C:/temp/astro-refs-bench --mode session --repeats 9
```

Use `--mode session` for request times inside one persistent process per case, or `--mode cli` (the default) to include process startup. The mixed-language session case sends the three names as separate requests. The script saves deterministic inputs, checks identical stdout for every run, warms up each binary once, and alternates their order. Cases cover a name deep inside Rust `use` paths, repeated path segments, a leaf name, an absent name, ordinary shallow functions, and the mixed-language fixtures. It writes every elapsed-time and peak-working-set measurement to `samples.csv`, with medians, ranges, executable hashes, and environment metadata in `summary.json`. On Windows, the peak comes from GetProcessMemoryInfo after each CLI process exits, or after each request in session mode and includes mapped pages; it is not an allocation count. Session peaks include the warmup and earlier requests within that case. Other platforms record null for this metric.

Keep generated inputs outside the repository so they do not become extra sources for reference and API analyses. When this repository itself is the input, parsing the generated vendor `parser.c` files (6-24 MB) dominates the time and memory of `dead-code`, whose reference counting parses generated files too (about 5 s and 600 MiB for one file; how many are parsed at once depends on `ASTRO_SIGHT_PARSE_BUDGET_MIB`). Narrow comparisons to directories such as `src`, or record that effect with the results. Record the source revision, dependency versions, toolchain, build command, machine load, and whether the file cache was warm with the results. Compare large improvements against the full range of samples; small differences can be scheduler noise. Rust closure binding and usage-role checks still have separate ancestor walks, so these measurements do not establish linear time for every Rust reference query.

`--suite escapes` compares `refs --name` and `refs --names` on 240 Rust files that contain a format macro name and escapes (`\x`, `\u{...}`) but not the searched name, against a control without those markers. It measures the files the prefilter treats specially because implicit format captures can be spelled with escapes. Results are in [the measurement record](benchmarks/2026-11-06-refs-escapes/README.md).

Use `--suite lines` to compare repeated references on one long JavaScript line with the same references split across lines. The suite also checks an absent name, a two-name search, and this repository’s source and fixtures. [Measurements and reproduction steps](benchmarks/2026-12-12-refs-line-context/README.md)

## Symbol Extraction Performance

Use the same harness with `--suite symbols` to compare enclosing-type assignment on files with 1,000, 4,000, and 16,000 classes, each with one method. Controls cover functions without classes, a real Rust source file, and mixed-language fixtures. The fixture directory runs only in CLI mode; session mode measures single-file requests. CLI requests use `--no-cache` so the persistent result cache cannot bypass extraction. Session requests bypass that cache layer. Both modes verify identical stdout on every run and save time and peak-working-set samples.

```powershell
python tools/bench-refs.py --suite symbols --mode session --repeats 9 `
  --baseline C:/temp/astro-before.exe --candidate C:/temp/astro-after.exe `
  --output-directory C:/temp/astro-symbols-bench
```

The ownership index preserves the existing smallest-line-span rule, including extraction-order ties, exact column boundaries, and known Go receivers. Large inputs use O((C+F) log(C+F)) time and O(C+F) auxiliary space for C containers and F unassigned functions. Small inputs use direct comparison. This bound describes ownership assignment, not parsing or the entire `symbols` command. Results and limits from the maintenance run are in [the measurement record](benchmarks/2026-10-30-symbols/README.md).

`tools/bench-refs.py --suite comments` compares long comment blocks, short comments on many functions, nested modules, and a Rust source file. In CLI mode it uses `symbols --doc --no-cache` and checks every output byte against the baseline. See the [measurements and reproduction steps](benchmarks/2026-12-19-symbol-comments/README.md).

## Omitted Reference Summary Performance

`build_rollup` counts records by kind and path, then derives language totals from the path counts. This avoids a second path index and allocating kind/language strings for every omitted reference. Ordering, token-budget selection, and counts for unknown extensions are preserved.

Build `examples/bench-result-summary.rs` at each revision with the same toolchain and release settings, saving the first executable before rebuilding the second:

```powershell
mise exec -- cargo build --release --locked --example bench-result-summary
# Save the executable from target/release/examples at each revision.
python tools/bench-result-summary.py --repeats 9 `
  --baseline C:/temp/rollup-before.exe --candidate C:/temp/rollup-after.exe `
  --output-directory C:/temp/astro-rollup-bench
```

The benchmark measures summary aggregation only; it excludes source parsing, filesystem traversal, and output rendering. Cases cover small inputs, repeated paths, many paths, unique paths, and empty input. The harness warms up both executables, alternates execution order, verifies all summary fields on every run, and saves raw timings, medians, ranges, and executable hashes. On Windows, peak working set covers the entire benchmark process across all cases; other platforms record null. These timings do not establish a speedup for an entire `refs` command.

Results, the empty-input tradeoff, and raw samples are in [the measurement record](benchmarks/2026-11-12-result-summary/README.md).

`bench-refs-limits` measures how long it takes to apply output limits to existing reference results, including allocation of result slots, omitted-reference counts, and JSON rendering for single and batched queries. [Benchmark setup and raw samples](benchmarks/2026-12-03-refs-limits/README.md)

## Dependency Graph Performance

The `metrics` benchmark measures reachability in both directions on six graphs, including the dependencies between this project's source files. [Timings, peak memory and raw samples](benchmarks/2026-11-28-metrics-reachability/README.md).

## Further reading

- [How to interpret cochange evidence](cochange-evidence.md)
- [Rust reference search benchmarks (Japanese)](benchmarks/2026-10-29-refs/README.md)
