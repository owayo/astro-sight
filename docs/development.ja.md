# 開発

[README](../README.ja.md)

## 準備と検査

<!-- standard:dev:start -->
[mise](https://mise.jdx.dev/) が必要です。ツールの版は `mise.toml` で固定しています。

```bash
make setup   # ツールチェーン (mise) と依存を取得する
make ci      # CI と同じ検査 (書き換えない)
```

| コマンド | 説明 |
|---|---|
| `make setup` | ツールチェーン (mise) と依存を取得する |
| `make build` | デバッグ版をビルドする |
| `make release` | リリース版をビルドする |
| `make run` | デバッグ版を実行する (引数は ARGS="...") |
| `make test` | テストを実行する |
| `make lint` | clippy を警告ゼロで通す |
| `make fmt` | コードを整形する (書き換える) |
| `make fmt-check` | 整形済みかを確かめる (書き換えない) |
| `make check` | 整形と静的検査 (書き換えない) |
| `make ci` | CI と同じ検査 (書き換えない) |
| `make install` | リリース版を INSTALL_PATH (既定 /usr/local/bin) に入れる |
| `make uninstall` | INSTALL_PATH から取り除く |
| `make clean` | ビルド成果物を消す |

`make` でターゲットの一覧を表示します。リリースは GitHub Actions で行います (**Actions → Release → Run workflow**)。
<!-- standard:dev:end -->

`.cargo/config.toml` の `[patch]` でローカルの tree-sitter 系を差し込むと `Cargo.lock` が手元でだけ変わり、`--locked` で止まります。その変更を試すときは `make ci CARGO_FLAGS=` で外してください。

## 前提

[mise](https://mise.jdx.dev/) を前提にしている。Rust とテストランナー [cargo-nextest](https://nexte.st/) の版は `mise.toml` で固定し、Makefile の各ターゲットが `mise exec --` 経由でその版の `cargo` を呼ぶ。シェルで mise を有効にしていなくても版はそろう。配布物の URL と checksum は `mise.lock` に固定している。版を変えたら `mise lock --platform linux-x64,linux-arm64,macos-x64,macos-arm64,windows-x64` で作り直す（CI は `--locked` でツールを入れるので、lock が古いとそこで止まる）。mise のほかに C コンパイラ（tree-sitter の各パーサをビルドする。macOS なら Xcode Command Line Tools）と git（結合テストが一時リポジトリを作って `git` コマンドを呼ぶ）が要る。

mise を使わずに PATH 上の `cargo` で動かすなら `SYSTEM_TOOLS=1` を付ける。版が `mise.toml` とずれることがあり、`make test` には PATH 上の `cargo-nextest` も要る。

```bash
make ci SYSTEM_TOOLS=1
make install SYSTEM_TOOLS=1
```

## CI と同じ検査

Cargo 1.100 は `tree-sitter-kotlin` に `unused dependency` の警告を出す。Kotlin 文法の C パーサーはこのクレートがビルドし、`src/language.rs` の `ffi_kotlin` が静的にリンクする。`--all-features` ではヒーププロファイラが `dhat` のアロケータを選ぶため、`mimalloc` にも同じ警告が出る。

Linux と macOS の CI は `make setup` と、`make ci` を構成するターゲット（`make check` と `make test`）を呼ぶだけなので、手元の `make ci` がそのまま CI の検査になる。テストは配布物と同じ既定の feature で回す。clippy は既定の feature と `--all-features` の両方で、ヒーププロファイラ（`dhat-heap` feature）側のコードも検査する。

`make test` は単体テストと結合テストを cargo-nextest で 1 件ずつ別のプロセスとして走らせ（設定は `.config/nextest.toml`）、nextest が扱わない doctest を `cargo test --doc` で回す。一部のテストだけを走らせるときは `mise exec -- cargo nextest run <filter>` のように mise 経由で呼ぶ。

Rust の同名所有元の回帰は `impact_rust_private_helpers` にある。関数・非 leaf モジュールの定数・enum variant・標準 `format!` の引数を、実際の呼び出し元、再束縛、マクロの差し替え、`#[path]`、`include!` と対比する。変更元の関数の本体に標準でないマクロがある場合の、書式の暗黙キャプチャと crate 起点の import の回帰は `impact_rust_same_named_constants` にある。直接の staged 解析では追加証明を使わず、通常の解析だけで候補を除く。`impact_rust_private_include` は、ライブラリ・バイナリ・別の workspace メンバーの字面で決まる取り込みと、取り込みやマクロによって届く実際の呼び出しを確かめる。

`rust_private_inline_test` は、inline test の呼び出し引数の追従が、private module の配置の証拠を無効にしないことを確認する。この比較は inline module のヘッダーと閉じ境界、import、属性、マクロを保ち、通常の関数本文を除く。未追従の実際の子孫 caller は blocking に残し、無関係な同名メソッドの出現も `refs` には残す。

lint、テスト、6 ターゲットの配布用ビルドは独立して開始する。CI はテストを nextest の `--partition slice:<m>/<n>` で複数のランナーへ分ける。Linux と macOS は各 2 つ（`make test TEST_PARTITION=slice:<m>/2`）、Windows は 5 つで、Windows は `cargo nextest run` を直接呼ぶ。doctest は各 OS の 1 番目のランナーだけが回し、残りは `TEST_DOC=0` を渡す。macOS の 1 番目は `make ci` を呼び、macOS のランナーを増やさずに macOS の lint も兼ねる。ランナーの数は、どのランナーも配布用ビルド（約 7 分）と同じころに終わることを目安に決めている。macOS のランナーは速さのばらつきが大きく、lint も回す 1 番目は配布用ビルドより長くなることがある。

テストジョブの制限時間は macOS が40分、Windows が25分、Linux が20分。キャッシュがないと、準備とコンパイルで nextest の開始までに macOS では15〜17分、Windows では約11分かかることがある。テストの実行とキャッシュの保存にも時間を確保している。

テストの並列数は既定（CPU 数）のまま。テストの時間の大半は `git` と `astro-sight` のプロセスの起動で、CPU 数より増やすと 4 コアの Linux と Windows のランナーではかえって遅くなった。CPU 律速の Rust 影響解析・可視性パスのストレステスト（`deep_nesting::rust_impact_proofs_handle_deep_nesting` と `deep_nesting::rust_visibility_paths_handle_deep_nesting`。各コマンドに 300 秒の期限がある）は最初に始め、それぞれ2件分の枠を使う。 cfg と glob を含む公開経路の回帰2件も、複数の構成を通常・staged・hook で検証するため優先して開始し、各2件分の枠を使う。 型付き入力を既定値で埋める factory の回帰3件も、通常・staged・hook と複数の構成を検証するため、優先して開始し各2枠を使う。 型付き配列の回帰3件も同じ優先度と枠数で実行する。 判別 union の削除と値の流れを検証する回帰も同じ設定で実行する。Windows では一時ファイルを作業ツリーと同じドライブにある `runner.temp` に置く。既定の `TEMP`（C:）では同じテストが 1.6 倍かかった。テストのステップでは git の本体（`git --exec-path` が示すディレクトリの `git.exe`）も PATH の先頭に置く。PATH で見つかる `git.exe` は本体を別のプロセスとして起動するラッパーで、ラッパーを通さないと同じランナーでテストが 25% 前後縮んだ。

ビルドのキャッシュを保存するのは main への push だけで、PR は復元するだけにする。PR ごとに保存すると上限の 10GB を使い切り、main のキャッシュが追い出される。キャッシュの鍵はジョブの種類ごとに分け（`lint`、`test`、`build-<target>`）、テストのランナーは OS ごとに 1 つの鍵を共有して 1 番目だけが保存する。

CI の各ジョブは `.github/actions/setup-tools` で `mise.toml` のツールを入れる。Rust はランナーのイメージにある rustup を使わず、`runner.temp` の下に作るジョブ専用の `RUSTUP_HOME` と `CARGO_HOME` に、mise が rustup ごと入れる。rust-cache は入っている全ツールチェーンの `rustc -vV` をキャッシュの鍵に入れるので、イメージの stable が `mise.toml` の版と違うと、イメージの版ごとに鍵が変わり、main が保存したキャッシュを外していた（macOS では配布用ビルドが 3 分台から 9〜12 分に延びた）。専用の home には `mise.toml` の版しか入らないので鍵はイメージに左右されず、ほかのツールチェーンが見えたらこの action がジョブを止める。rustup の導入で増える時間はジョブあたり 1 秒前後。`cargo install` で入れるものは無いので、`CARGO_HOME/bin` はキャッシュしない（`cache-bin: false`）。mise-action は Windows で mise の zip を `unzip` で展開するが、`windows-latest` のイメージによっては `unzip` が無い（新しいイメージは Git for Windows にも同梱していない）。そのため、その前に `.github/actions/windows-unzip` が、Windows に同梱の `tar.exe` で展開する `unzip.cmd` をどのイメージでも `PATH` の先頭に置き、小さな zip で動くことを確かめる（`release.yml` の build も同じ）。

Cargo のコマンドには既定で `--locked` を付けている。`.cargo/config.toml` の `[patch]` でローカルの tree-sitter 系を差し込むと `Cargo.lock` が手元でだけ変わり、`--locked` で止まる。そのときは `make ci CARGO_FLAGS=` のように `CARGO_FLAGS` を空にする。

`make install` はバイナリを入れた後に、Claude Code と Codex のスキルも書き込む。書き込む先は `SKILL_TARGETS` で選べる（既定は `claude codex`）。

```bash
make install SKILL_TARGETS=          # スキルを入れない
make install SKILL_TARGETS=claude    # Claude Code のスキルだけ入れる
```

`make uninstall` はバイナリだけを消し、書き込んだスキルは残す。

インストール後は `command -v astro-sight` と `astro-sight --version` で実行先と版を確認する。mise の shim が選ばれる場合は `mise which astro-sight` で実体が分かる。既定の `/usr/local/bin` より別のコピーが優先されていたら、実体のあるディレクトリを `INSTALL_PATH` に指定する。たとえば `make install INSTALL_PATH="$HOME/.cargo/bin"` とする。shim 自体は置き換えない。

Bash・Swift・TypeScript の文法には独自修正がある。依存更新でその修正が外れないよう、依存の版を vendor 内のパッケージの版と完全一致させている。文法と回帰テストは一緒に更新する。Kotlin は新しい版が互換性のない tree-sitter を要求するため、0.3.5 を維持する。

## ヒーププロファイル

`dhat-heap` feature を付けて実行すると、ヒープの内訳を作業ディレクトリの `dhat-heap.json` に書き出す。巨大なリポジトリでメモリの内訳を測るときに使う。

```bash
mise exec -- cargo run --release --locked --features dhat-heap -- symbols --dir .
```

## 利用状況の集計ツール

`tools/usage-stats`（[利用状況の分析](integrations.ja.md#利用状況の分析)）はルートとは別の Cargo プロジェクトで、`make ci` の対象に入らない。コマンドとして入れるなら `make -C tools/usage-stats install` を実行する。

## リリース

GitHub Actions の **Actions > Release > Run workflow** から実行する。1 回の実行で次の順に進む。

1. `Cargo.toml` と `Cargo.lock` の版を書き換えてコミットし、`v<バージョン>` のタグを付けて push する
2. 6 つのターゲット（Linux x86_64 と ARM64 の各 GNU 版と musl 版、macOS Apple Silicon、Windows の x86_64）をビルドし、添付と `SHA256SUMS-<バージョン>.txt` を載せた GitHub Release を作る
3. Homebrew tap（`owayo/homebrew-astro-sight`）の formula を、この版の添付を直接指す形に書き直し、winget-pkgs に更新のマニフェストを提出する

版の形式は `yy.m.counter`（例: `26.9.103`）。年月は日本時間で決め、counter は年月が変わると 100 に戻り、同じ年月の中ではリリースのたびに 1 ずつ増える。同じ版のタグが既にあれば、何もせずに止まる。

`dry_run` を有効にすると、次の版を計算してログに出すだけで、コミット・タグ・ビルド・リリースは行わない。6 つのターゲットのビルドは、CI の build ジョブが main への push と PR のたびに同じ設定で確かめている。

tap と winget-pkgs への提出に使う設定がリポジトリに無いときは、そのジョブが警告を出して飛ばし、リリースそのものは止めない。結果は実行の Summary に出る。

## 参照走査の性能

Python 3.9 以降では、同じ Rust ツールチェーンと release profile で作った2つのバイナリを比較できます。

```powershell
python tools/bench-refs.py `
  --baseline C:/temp/astro-before.exe `
  --candidate C:/temp/astro-after.exe `
  --output-directory C:/temp/astro-refs-bench --mode session --repeats 9
```

`--mode session` はケースごとに常駐するプロセス内の要求時間を測り、`--mode cli` (既定) は起動時間も含めます。多言語の session ケースは3つの名前を別々の要求で送ります。スクリプトは再現可能な入力を保存し、毎回の stdout 一致を確認します。各版を1回ウォームアップしてから実行順を交互に反転します。Rust の深い `use` パス内の名前、同名セグメントの反復、末尾の名前、不在の名前、浅い通常関数、多言語 fixture を測定します。全測定の時間とピーク working set は `samples.csv`、中央値・範囲・実行ファイルのハッシュ・環境は `summary.json` に出します。Windows のピーク値はCLI の終了後または session の各要求後に GetProcessMemoryInfo で取得し、mmap のページも含みます。割当回数ではありません。session のピークは同じケースのウォームアップと先行要求も含みます。他の OS ではこの指標を null として記録します。

生成入力はリポジトリの外に置き、参照検索や API 分析の対象ソースへ混入させないでください。このリポジトリ自体を入力にすると、生成物も参照を数える `dead-code` では、vendor の生成物 `parser.c` (6〜24 MB) の構文解析が時間とメモリの大半を占めます (1ファイルで約5秒・600 MiB。同時に解析する数は `ASTRO_SIGHT_PARSE_BUDGET_MIB` で変わります)。比較の対象を `src` などに絞るか、その影響を結果に記録します。結果にはソース revision、依存の版、ツールチェーン、ビルドコマンド、同時負荷、ファイルキャッシュの条件を記録します。改善幅は全測定の範囲と比較し、小さな差をスケジューラ由来の変動と区別します。Rust の closure 束縛と参照役割には別の祖先走査が残るため、全 Rust 参照検索が線形時間になるという測定ではありません。

`--suite escapes` は、検索名を含まずに書式マクロの名前とエスケープ (`\x`・`\u{...}`) を持つ Rust ファイル240件の入力と、印だけを外した対照で、`refs --name` と `refs --names` を比べます。エスケープで綴った暗黙キャプチャのために事前フィルタが特別に扱うファイルの費用を測ります。[点検時の測定記録](benchmarks/2026-11-06-refs-escapes/README.md)に結果があります。

`--suite lines` は、JavaScript の同じ行に集中した参照と、出現ごとに改行した入力を比較します。不在名・2名検索と、このリポジトリのソース・フィクスチャも測定します。[測定結果と再現手順](benchmarks/2026-12-12-refs-line-context/README.md)

## シンボル抽出の性能

`tools/bench-refs.py --suite symbols` は、各1メソッドを持つ1,000・4,000・16,000クラスの入力を比較します。クラスなしの関数、実際の Rust ソース、多言語 fixture を対照に含め、全試行の出力一致と時間・ピーク working set を保存します。`--mode session` は単一ファイルの要求時間、`--mode cli` は起動を含む時間を測ります。fixture ディレクトリは CLI だけで測ります。CLI は `--no-cache` で永続結果キャッシュを無効にし、抽出が省略されない条件にします。session はこのキャッシュ層を通りません。

```powershell
python tools/bench-refs.py --suite symbols --mode session --repeats 9 `
  --baseline C:/temp/astro-before.exe --candidate C:/temp/astro-after.exe `
  --output-directory C:/temp/astro-symbols-bench
```

所属索引は従来の行数差による選択、同順位の抽出順、列境界、確定済みの Go receiver 等を維持します。コンテナ数 C・未確定の関数数 F に対し、大きい入力の所属判定は O((C+F) log(C+F))、追加領域は O(C+F) です。小さい入力は直接比較します。これは所属判定の計算量であり、パースや `symbols` 全体の計算量ではありません。[点検時の測定記録](benchmarks/2026-10-30-symbols/README.md)も参照してください。

`tools/bench-refs.py --suite comments` は、長いコメント列、短いコメント付きの関数群、入れ子のモジュール、実際の Rust ソースで比較します。CLI では `symbols --doc --no-cache` を使い、毎回の出力を変更前とバイト単位で照合します。[測定結果と再現手順](benchmarks/2026-12-19-symbol-comments/README.md)を参照してください。

## 省略した参照のサマリ集計の性能

`build_rollup` は種類別・パス別の件数を数え、パス別件数から言語別件数を求めます。パスの索引を二重に持たず、種類名・言語名の文字列を参照ごとに確保しません。出力順、トークン予算による選択、拡張子不明のパスの件数は維持します。

同じツールチェーン・release 設定で各版の `examples/bench-result-summary.rs` をビルドし、再ビルドする前に旧版の実行ファイルを保存します。

```powershell
mise exec -- cargo build --release --locked --example bench-result-summary
# 各版の実行ファイルを target/release/examples から保存する。
python tools/bench-result-summary.py --repeats 9 `
  --baseline C:/temp/rollup-before.exe --candidate C:/temp/rollup-after.exe `
  --output-directory C:/temp/astro-rollup-bench
```

集計だけを測るため、ソースのパース、ファイル探索、出力の描画は含みません。少量、同じパスの繰り返し、多数パス、全件異なるパス、空入力を比較します。旧新版をウォームアップして順序を交互に変え、全試行のサマリ全フィールドの一致を検証し、生データ・中央値・範囲・実行ファイルのハッシュを保存します。Windows のピーク working set は全ケースを実行するプロセス全体の値で、他の環境では null です。`refs` コマンド全体の高速化率を示す測定ではありません。

結果、空入力での差、生データは[点検時の測定記録](benchmarks/2026-11-12-result-summary/README.md)にあります。

出力上限の適用には別の計測例があります。`bench-refs-limits` は解析済みの参照を使い、1 名前と複数名前の件数配分・省略集計・JSON 描画にかかる時間を測ります。[測定条件と全試行の結果](benchmarks/2026-12-03-refs-limits/README.md)

## 依存グラフの性能

`metrics` の依存先数・依存元数を、astro-sight 自身のソースファイルの依存関係を含む6種類のグラフで測定しました。[実行時間・ピークメモリ・全試行の記録](benchmarks/2026-11-28-metrics-reachability/README.md)

## 関連資料

- [同時変更の根拠の読み方（英語）](cochange-evidence.md)
- [Rust の参照検索の計測](benchmarks/2026-10-29-refs/README.md)
- [設計判断の記録](adr/README.md)
