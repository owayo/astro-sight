# 使い方

サブコマンドごとの使い方と出力の例をまとめる。diff を受け取るコマンド (`context` / `impact` / `review` / `dead-code` / `cochange`) は [diff の解析](diff-analysis.ja.md)、出力の形式は [出力形式](output-format.ja.md)、設定ファイルは [設定](configuration.ja.md) にある。

Rust の `format!`・`format_args!`・`print!`・`println!`・`eprint!`・`eprintln!`・`write!`・`writeln!` のリテラル内で暗黙に参照する名前を、幅・精度の指定も含めて数えます。明示した名前付き引数を優先し、raw/cooked 文字列・Unicode エスケープ・CRLF の元の byte 位置を保ちます。エスケープ (`\x`・`\u{...}`) で綴った名前や、文字列の行継続 (`\` と改行) で分けた名前も、名前がそのままの形で現れないファイルを含めて数えます。通常の文章・二重波括弧・生成した書式・マクロ定義・未知の外側マクロからはキャプチャを追加しません。マクロの別名や一般のマクロ展開・名前解決は行いません。[Rust の書式規則](https://doc.rust-lang.org/std/fmt/#named-parameters)を参照してください。

JavaScript、TypeScript、TSX の識別子では、Unicode エスケープを展開して参照を照合する。たとえば `foo` を検索すると `\u0066oo()` と `f\u{6F}o()` も見つかる。位置は元のソース上の行と列で返す。

Rust の弱いキーワード `default`・`gen`・`union` は、マクロと属性の引数の中ではどれも名前として数えます。`assert_eq!(union(1, 2), 3)` のほか、`#[serde(default)]` のような属性の項目の名前も `refs` に出ます。

## グローバルオプション

```bash
# 既定は compact JSON（1 行出力、AI エージェント向け）
astro-sight symbols --path src/main.rs

# 人間向け整形出力（JSON のみ）
astro-sight symbols --pretty --path src/main.rs

# TOON 出力（同じ内容をより少ないトークンで）
astro-sight symbols --path src/main.rs --format toon

# json / toon のうち推定トークン数が少ない方を自動選択
astro-sight symbols --path src/main.rs --format auto
```

`--format json|toon|auto` で出力形式を切り替える。既定は `json` で、`config.toml` の `format` でも既定値を変えられる（優先順位は **CLI `--format` > `config.toml` > `json`**）。詳細は [出力形式](output-format.ja.md)。

## エージェント向けレビュー手順

```bash
# 1. diff 全体は review から入る
astro-sight review --dir . --git

# 2. 編集前後は context / impact を対にする
astro-sight context --dir . --git
astro-sight impact --dir . --git

# 3. 構造把握は symbols、識別子参照は refs
astro-sight symbols --path src/main.rs
astro-sight refs --name "AppService" --dir src/

# 4. 構文ノードを正確に特定したいときだけ ast を使う
astro-sight ast --path src/main.rs --line 10 --col 0

# 5. 繰り返し確認する構造ルールは lint にまとめる
astro-sight lint --path src/main.rs --rules rules.yaml
# ファイル内のすべての呼び出しを記述順に表示し、3 段以上の連鎖を追う
astro-sight sequence --path src/main.rs
# main からの直接呼び出しだけを表示する
astro-sight sequence --path src/main.rs --function main

# 6. 種類の違う問い合わせが 2 個以上続くなら session にまとめる
printf '%s\n' \
  '{"command":"symbols","path":"src/main.rs"}' \
  '{"command":"refs","name":"AppService","dir":"src"}' \
  | astro-sight session
```

自由関数を削除したとき、`review` は別の Python モジュールにある通常の一意な関数定義と
その名前の読み取りを、削除関数への参照と区別します。Rust の通常の `let` と関数引数に
よる値束縛も、有効なスコープ内で区別します。これらの出現は `refs` に残りますが、
他に参照が無ければ削除を blocking にしません。import・修飾呼び出し・曖昧な定義・
条件付き束縛・解決できないケースは保守的な分類を維持します。Python の反射や
Rust のマクロ展開がある場合は、この新しい束縛の証明を諦めます。削除モジュールと
同じ名前の stub / package 配置も、同一モジュールとして慎重に扱います。

Rust の戻り値を `crate::model::Card` から明示的な `use crate::model::Card` と `Card` に
短縮しただけなら、同じ型の実定義と無条件の module 配置を旧新で証明できたときに
`rust_explicit_import_path` の互換変更として報告します。`review --hook` の関連参照も
非 blocking です。初期の対応範囲は、変更がそのファイル一つに閉じ、関数本体などの
ほかのトークンが不変な場合に限ります。型定義・module 配置の変更、型別名、glob、
`as`、属性・マクロ、ジェネリクス、既存の同名の短い参照などは blocking を維持します。
対象ファイルは inline・外部の子 module を宣言しない場合に限ります。親に追加した
private import が、子の `use super::*` などを通じて別の参照先を変える場合があるためです。
別ファイルへの `include!` や、その別名・未展開のマクロ・属性などで、ソースの配置を
プロジェクト全体で確定できない場合も blocking を維持します。

## ast - AST 断片抽出

```bash
# 指定位置の AST ノードを取得
astro-sight ast --path src/main.rs --line 10 --col 0

# 範囲指定
astro-sight ast --path src/main.rs --line 10 --col 0 --end-line 20 --end-col 0

# ファイル全体のトップレベル AST
astro-sight ast --path src/main.rs

# 深さとコンテキスト行数を指定
astro-sight ast --path src/main.rs --line 10 --col 0 --depth 5 --context 5
```

`text` と `snippet` は 256 文字上限で切り詰められるため、minified/生成コードの巨大行でも応答サイズが暴れにくい。

`--depth` (session・MCP の `depth`) は 256 段で打ち切る。それより大きい値を指定すると 256 段まで展開し、打ち切ったことを `diagnostics` に警告として出す。

JavaScript・TypeScript（JSX・TSX を含む）の通常の引用符付き文字列に、エスケープされていない LF・CR・CRLF があると、`ast` と `symbols` は `diagnostics` に構文エラーを出す。バックスラッシュによる行継続、テンプレートリテラルの本文、引用符で囲んだ JSX の属性値は複数行に書ける。

## symbols - シンボル抽出

```bash
# ファイル内の関数・構造体・クラス等を一覧（compact 出力）
astro-sight symbols --path src/main.rs

# docstring 付き compact 出力
astro-sight symbols --path src/main.rs --doc

# 完全な形式の出力（hash, range, doc をすべて含む）
astro-sight symbols --path src/main.rs --full

# ディレクトリ内の全ソースファイルのシンボルを NDJSON で出力
astro-sight symbols --dir src/

# glob でフィルタ
astro-sight symbols --dir src/ --glob "**/*.rs"
```

compact 出力例:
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

| フィールド | 意味 |
|---|---|
| `name` | シンボル名 |
| `kind` | 種別の短縮形（`fn` / `method` / `class` / `struct` / `enum` / `union` / `iface` / `trait` / `var` / `const` / `mod` / `import` / `type` / `field` / `param`） |
| `ln` | 名前を書いた行（0-indexed）。注釈・属性や戻り値の型が前の行にあっても、`refs` の定義と同じ行になる |
| `cx` | 循環的複雑度。関数/メソッドのみ付与（ベース 1 + 分岐ノード数）。計上規約は表の下を参照 |
| `cn` | そのシンボルを囲む container の名前。`impl Default for AppService` の中のメソッドなら `AppService`。同名メソッドの見分けに使う |
| `doc` | docstring（`--doc` 指定時のみ） |

`cx` の計上規約は McCabe に揃えてあり、同じロジックなら言語をまたいで同じ値になる。ただし `default:` や `_ =>` のような catch-all の arm を数えるかどうかは文法によって違い、±1 ずれることがある。

- ネスト関数/クロージャ・ローカル関数・`async` ブロックの中の分岐は数えない
- switch/match は arm だけを数え、構文本体は数えない
- 単独の `else`（`else if` を除く）は数えない
- 三項演算子は数え、null 合体演算子は数えない
- 式形の分岐（C# の switch 式、PHP の `match`）や Ruby の修飾子形ガード節（`return 0 if x`）も、文形と同じ値になる

### 抽出する宣言

関数・メソッド・クラス・構造体・列挙・型などの宣言に加え、次の形も 1 シンボルとして抽出する。抽出したシンボルは公開 API 差分（`review` の api.add / api.rm / api.mod）と dead-code の対象にもなる（例外は各項目に記す）。

- JavaScript / TypeScript の分割代入（`export const { auth, signOut } = NextAuth()` / `const [first, second] = pair()`）は束縛名ごとに 1 シンボル。プロパティキー（`{ key: renamed }` の `key`）は含めず、`ln` は各名前の行を返す。関数内のローカルな分割代入も通常の `const` と同じく抽出する
- `var` 宣言、generator 関数（`function*`）、`abstract class`
- JavaScript / TypeScript の、公開の文に直に書いた関数（`exports.convert = function (value) {…}`、`module.exports = { convert: (value) => value }`、`export default (value) => value`）。名前は公開名で、無ければ関数自身の名前か、`module.exports`・`default`。公開 API 差分と dead-code の対象にはしない
- Java / C# の `record`（`class` として扱う）、Go の型エイリアス（`type A = B`）
- JavaScript・TypeScript で矢印関数や関数式を直接代入したクラスのフィールドは `method`。非公開の `#reset` や、文字列・計算式で名前を書いたメソッドも出す。TypeScript の `declare function`、Go のパッケージ直下で関数リテラルを単独で代入した `var`、Python の単一名に代入した `lambda` は `function`。[引数の変更](diff-analysis.ja.md#フィールドや変数に入れた関数の変更)も参照
- ファイル直下の Python の代入、Ruby・PHP の定数、Go の `const`・`var`、Swift の `let`・`var`、Kotlin のプロパティ、C・C++ の `extern` 変数と C++ の定数。Swift・Kotlin の `typealias`、C・C++ の `typedef`、C++ の `using` による型別名、C# の `delegate`、Java の注釈型と要素も出す。C・C++ の `#define` と Rust の `macro_rules!` の種別は `macro`。これらは dead-code の候補に加えない。[宣言を変えた後の利用](diff-analysis.ja.md#ファイル直下の宣言の変更)も参照
- Rust の trait メソッド（本体のない必須メソッドを含む）。trait の可視性を継承し、`pub trait` のメソッドの削除・シグネチャ変更は api.rm / api.mod になる。dead-code の対象にはしない

次の宣言は `symbols` の一覧と `metrics` にだけ出す。影響の分析・公開 API 差分・dead-code には使わない。構文から呼ばれて名前では利用を探せないか、中の宣言が別に出るため。

| 宣言 | 名前 | `kind` |
|---|---|---|
| コンストラクター: C#、Kotlin の `constructor(…)`、Java のレコードの短い形 | クラスの名前 | `method` |
| Swift の `init`・`deinit`・`subscript` | そのまま | `method` |
| デストラクター: C#・C++ | `~Order` | `method` |
| 演算子: C#・C++、Swift の `static func ==` | `operator+`・`operator bool`、Swift は `==` | `method`（型の外は `fn`） |
| C# のインデクサー | `this[]` | `method` |
| C# の関数の中の関数 | そのまま | `fn` |
| 名前空間: C# の `namespace Shop.Orders;`、C++ の `namespace a::b { … }`、TypeScript の `namespace Geometry { … }`・`declare module 'x' { … }` | 書いてある名前（`declare module` は引用符を除く） | `mod` |
| C・C++ の `typedef struct { … } point_t;`（`union`・`enum` も） | `point_t` | `struct` / `union` / `enum` |
| Rust の trait の `type Out;` | `Out` | `type` |

TypeScript の interface / abstract メソッドと Go の interface メソッドは現状抽出しない。

### 生成ファイルの除外と申告

`refs --dir` と `symbols --dir` は、生成ファイルを既定で走査から除外する。生成ファイルかは次の順に判定する。

- `.gitattributes` の `linguist-generated` を最優先し、GitHub Linguist と同じに解釈する。属性の指定 (`linguist-generated`) と `false` 以外の値 (`=true`、`=0` など) は生成ファイル、解除 (`-linguist-generated`) と `false` は、ファイル名やヘッダーを見ずに走査に残す。`!linguist-generated` は未指定に戻す。属性は Git と同じ規則で解決する (子ディレクトリの `.gitattributes` が親より優先、同じファイルの中は後勝ち、`$GIT_DIR/info/attributes` が最優先、利用者の `core.attributesFile` (無ければ `~/.config/git/attributes`) が最も弱い、作業ツリーに無い `.gitattributes` は index から読む)。システム全体の属性ファイルと、システム・Git のインストール先の設定は読まない。Git の作業ツリーの外では、走査するディレクトリの中の `.gitattributes` だけを読む
- 属性の指定が無ければ、ファイル名が minified / bundle / IDE helper のもの
- またはファイル先頭 4KiB・40 行以内に生成宣言コメント（`@generated`、`Code generated by ...`、`DO NOT EDIT THIS FILE` など）があるもの。現在の tree-sitter のヘッダー `Automatically @generated by tree-sitter` や `This file is automatically @generated by Cargo.` のように `@generated` を述語に使う形も含む

マーカーはコメント行頭の宣言形だけを認識するため、文字列リテラルや「automatically generated comments」のような通常コメント中の説明では発火しない。`@generated` を使う形は、後ろがコメントの終わり・`by` / `from` / `using`・文末の句読点のときだけ宣言とみなし、`@generated code is validated here` や `@generated-compatible` のような説明も対象にしない。

属性を解決できないとき (属性ファイルや index を読めない、リポジトリを開けない) は、該当するファイルを名前やヘッダーでも除外しない (属性の解除で残すと宣言しているかを確かめられないため)。通常のソースとして走査し、`truncations` の `reason: "generated_detection_unavailable"` で申告する (原因ごとに 1 件で、ファイル数と代表パスを付ける。読めない `.gitattributes` があれば、そのディレクトリを `path` に入れる)。dead-code の候補、API 差分、cochange も同じ判定を使い、それぞれの出力で申告する（`truncations`、cochange は `GeneratedAttrLookupFailed`）。TS の literal union の証明も同じ判定を使い、属性を解決できないときは証明を成立させない。

除外が 1 件以上あれば、stdout に必ず機械可読な `skipped` を出す。`skipped` がなければ除外は 0 件である。`paths` には決定的にソートした先頭 50 件が入る。全件数は常に `generated` に入り、省略の有無は `truncated` で確認できる。`refs` では、参照と `paths` が出力の上限に一緒に収まらないときも `paths` を縮め、`paths_limited_by: "token_budget"` を付ける（[出力件数の上限](#出力件数の上限と-result_summary)）。

```json
{"symbol":"foo","refs":[],"skipped":{"generated":2,"paths":["gen/a.rs","gen/b.rs"]}}
```

`symbols --dir` は NDJSON なので、同じ `skipped` object を持つ制御用のレコード（control record）を末尾に 1 行追加する（生成ファイルの判定をできなかったときは `truncations` も載せる）。複数名の `refs --names` は「1 シンボル 1 レコード」の形のまま、共有の `skipped` を先頭レコードへ 1 回だけ追加する。session / MCP の batch 応答は、ルート配列の形のまま返す。

除外せず走査する場合はグローバルオプション `--include-generated` を指定する。

```bash
astro-sight --include-generated refs --name foo --dir .
astro-sight --include-generated symbols --dir src
```

設定ファイルでは `skip_generated = false` で同じ動作になる。後方互換のため、環境変数 `ASTRO_SIGHT_NO_GENERATED_EXCLUSION=1` でも同じ動作になる。`**/parser.c` のように glob の最終セグメントで具体的なファイル名を指定した場合は、明示指定を尊重してそのファイルを走査する。`**/*.c` のような通常の絞り込み走査では、既定の除外を維持する。

## calls - コールグラフ抽出

```bash
# ファイル内の全呼び出し関係を抽出
astro-sight calls --path src/main.rs

# 特定関数の呼び出し先のみ
astro-sight calls --path src/main.rs --function cmd_ast
```

compact 出力例（caller でグルーピング）:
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

`--pretty` を付けると、caller と callee をオブジェクトで持ち call_site も含む完全な形式で出力する。

`--function <name>` は `<name>` の**中から出ていく呼び出し**（callee）に絞る。「誰が `<name>` を呼んでいるか」（caller）は `calls` ではなく `refs --name <name>` で調べる（他ファイルからの呼び出しも含み、`ctx` に呼び出し行が入る）。

## imports - import 依存抽出

```bash
# ファイルが参照するモジュールを抽出
astro-sight imports --path src/main.ts

# 複数ファイルを入力順に処理
astro-sight imports --paths src/main.ts,src/worker.ts
```

16 言語の import / use / include / require を tree-sitter AST から抽出し、`src`、`ln`、`kind`、`ctx` を返す。`kind` は `import`・`use`・`include`・`require`・`reexport` のどれかになる。`reexport` は、JavaScript / TypeScript / TSX の `export … from` に付く。

JavaScript / TypeScript / TSX は通常の import 文と `require()` に加えて、`import("./module")`、置換を含まない `` import(`./module`) ``、TypeScript の `import x = require("./module")` も認識する。呼び出し形式では、第 1 引数だけを依存先として扱う。

実行するまで決まらない依存先は出さない。`${expr}` を含むテンプレートリテラル、`#{expr}` を含む Ruby の文字列、PHP の `require __DIR__ . '/x.php'` や `require "$dir/x.php"` が当たる。Python の `from __future__ import annotations` は、依存ではなくコンパイラーへの指示なので出さない。

## refs - クロスファイル参照検索

```bash
# シンボル名でワークスペース内を検索
astro-sight refs --name "extract_symbols" --dir src/

# glob パターンでファイルを絞り込み
astro-sight refs --name "AstgenResponse" --dir src/ --glob "**/*.rs"

# 複数シンボルを一括検索（NDJSON 出力、1 シンボル 1 行）
astro-sight refs --names "AppService,AstgenResponse" --dir src/

# 出力件数の上限を変える（既定は 100 件 / 3,000 トークン）
astro-sight refs --name "new" --dir . --max-results 500
astro-sight refs --name "new" --dir . --max-results unlimited --token-budget unlimited
```

出力例（`astro-sight refs --name extract_symbols --dir .`）:
```json
{
  "symbol": "extract_symbols",
  "refs": [
    { "path": "src/engine/symbols/mod.rs", "ln": 107, "col": 7, "ctx": "pub fn extract_symbols(...)", "kind": "def" },
    { "path": "src/commands/api_changes/exported.rs", "ln": 45, "col": 39, "ctx": "let syms = crate::engine::symbols::extract_symbols(root, source, lang_id).ok()?;", "kind": "ref" }
  ]
}
```

`path` は `--dir` からの相対パスで返す。`--name` は空文字を受け付けない。`--names` も空要素のみ（例: `",,,"`）の場合は `INVALID_REQUEST` を返す。`--dir` にはディレクトリのみ指定でき、ファイルパスを渡した場合も `INVALID_REQUEST` を返す。

### 解析できない言語のファイル

`refs` が検索するのは [astro-sight が解析できる言語](languages.ja.md) のファイルだけである。検索範囲にある、検索名を含み得る未対応ソースは黙って落とさず、`truncations` に `reason: "unanalyzable_source"` として拡張子ごとに 1 件ずつ出す（`dead-code` と同じ形式の申告）。そのファイルの中の参照は検索していないため、0 件でも、そこで使われている可能性は残る。

```json
{"symbol":"greetUser","refs":[],"truncations":[{"reason":"unanalyzable_source","message":"1 \".applescript\" file(s) were not analyzed (no parser for this language); references inside them are not counted (e.g. sample.applescript)","detail":{"extension":"applescript","count":1,"examples":["sample.applescript"]}}]}
```

- 申告するのは、プログラム言語かテンプレート言語だと確実に言える拡張子だけである（`.vue` / `.svelte` / `.applescript` / `.scala` / `.lua` / Objective-C の `.m` / Objective-C++ の `.mm` など）。画像・文書・データまで並べると、本当に見落としているソースが埋もれるため
- 未対応ソースの内容に検索名の候補（部分一致・ASCII の大小文字を区別しない）がある場合に付ける。読み取り不能・100MB 超過・不明な文字コードでは不在を確かめられないので申告に残す。対応ソース側のヒット有無には依存しない。`refs --names` では `skipped` と同じく先頭のレコードにだけ付ける。要求された名前のいずれかを含み得るファイルをまとめ、名前ごとに繰り返して出力予算を使い切らないため
- 拡張子ごとの全件数と代表パスを3件まで載せ、該当する拡張子の種類は切り捨てない。API の閉包証明と dead-code は、検索名で絞らず未対応ソースをすべて保持する
- 検索範囲は `--dir` と `--glob` で選んだファイルである。`--glob "**/*.rs"` を付ければ `.vue` は範囲に入らないので申告しない

検索範囲にファイルはあるのに**どれも検索できない**ときは、空の結果ではなく `UNSUPPORTED_LANGUAGE` のエラーを返す（終了コード 1）。単一ファイルに対する `symbols --path` と同じ扱いである。この判定には文書や画像も含めて、範囲に入ったすべてのファイルを数える。メッセージには拡張子ごとの件数と、パスを 3 件まで載せる。`refs --names`・`session`・MCP も同じである。

```bash
astro-sight refs --name greetUser --dir . --glob "*.applescript"
```

```json
{"error":{"code":"UNSUPPORTED_LANGUAGE","message":"No file in a language astro-sight can parse is in the search scope: 1 file(s) matched (.applescript: 1; e.g. sample.applescript), so references cannot be searched"}}
```

次の場合はエラーにせず、通常どおり検索する（見つからなければ空の結果になる）。

- 範囲に 1 件もファイルが無い（空のディレクトリや、何にも当たらない glob）
- 既定で除外した生成物がある（`skipped` で申告する）
- 拡張子の無いファイルの先頭を読めず、shebang を確かめられなかった
- component に紐付いた Angular テンプレートがある

### Bash の変数

Bash では変数代入、`$NAME` / `${NAME}` 展開、`local` / `export` / `declare` / `typeset` / `readonly` の名前も検索する。単一検索と一括検索で同じ出現を返し、コメントと単一引用符内の文字列は除く。代入と展開は、`dead-code` や API 差分で同名シェル関数の使用とは数えない。宣言コマンドに渡された名前は、コマンド自身や `builtin` / `command` も関数に上書きできるため、意味解析では保守的に関数参照として残す。公開検索では通常の宣言名を定義として返すが、同じファイルにコマンドの上書きがある場合や構文エラーがある場合は参照として残す。関数オプションや動的な宣言オプションも参照とする。`read NAME` / `printf -v NAME` などは従来の単語単位の分類を維持する。

### 出力件数の上限と `result_summary`

高頻度な識別子は 1 回の呼び出しで数千件返り、表現をいくら最適化してもトークン消費が膨れ上がる（導入時点の実測: 自リポジトリの `refs --name new --dir .` が 1,846 件 ≈ 68,000 トークン）。エージェントは呼ぶ前にその識別子が高頻度だと知りようがないため、既定で **100 件 / 推定 3,000 トークン**の上限を課す（同条件で約 2,600 トークンに収まる）。

- **解析は止めない。** 全件解析して `total` を正確に出し、出力だけを絞る。件数で走査を打ち切ると、正確な総数も省略分の内訳も取れなくなる
- 省略が 1 件でも起きたときだけ `result_summary` を出す。上限に当たらない通常の問い合わせでは `result_summary` は付かず、出力は上限を外したとき（`unlimited`）とバイト単位で同じ。申告の代表パスだけを縮めた場合も `result_summary` は付かず、縮めたリストに `paths_limited_by` / `examples_limited_by` が付く（後述）
- 上限が効くのは出力だけ。`dead-code` / API 差分 / hook の判定は、全件を見た内部結果で行う
- `--max-results` / `--token-budget` はいずれも `unlimited` を受ける。`--token-budget` の下限は 256（それ未満だとサマリ自体が収まらない）
- `refs --names` では、呼び出し全体で 1 つの予算を round-robin で配分する。名前ごとに上限を課すと全体が名前数に比例して膨らみ、先頭から詰めると高頻度な 1 名が予算を食い尽くして後続が 0 件になる
- 同じ上限は `session` の `max_results` / `token_budget`（数値または `"unlimited"`）と MCP の `refs_search` / `refs_batch_search` にも適用される
- **申告の代表パスは参照に譲る。** `skipped.paths` と `truncations[].detail.examples` は、走査から外れたものを調べるための標本である。`--max-results` までの参照と一緒に予算へ収まらなければ、参照より先に標本を縮める。どのリストも先頭から同じ件数だけ残し、件数（`skipped.generated` / `detail.count`）はそのまま出す。縮めたリストには `paths_limited_by` / `examples_limited_by: "token_budget"` を付け、`unanalyzable_source` の `message` も残したパスだけを挙げる。参照を削るのは、どのリストも 0 件にしてなお収まらないときだけ。生成物の長いパスの一覧に押し出されて、参照が 1 件も出なくなることはない
- **守れなかった予算は申告する。** サマリ自体に固定コストがあるため、名前数が多く予算が小さいと、表示件数を 0 にしても予算を超える。その場合は `result_summary.budget_exceeded: true` を出す（予算を上げる / 名前を減らす / `--glob` で絞る、のいずれかが要ることを示す）。`refs --names` では、名前ごとの省略分の内訳（rollup）を「呼び出し全体の予算 ÷ 名前数」に収めるので、名前を増やしてもサマリが多重に膨らむことはない。参照が 1 件も無い名前には `result_summary` が付かないので、申告だけで予算を超えてもこのフラグは出ない

```json
{
  "symbol": "new",
  "refs": [ /* 上限内の件数 */ ],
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

`by_kind` / `by_lang` / `files` は **省略された分だけ**の分布（本体込みの総分布にすると省略分を引き算で復元できない）。`by_lang` は、複数の言語が混在する（polyglot）リポジトリで効く。名前だけの一致（bare name）は言語をまたいで大量に出る（実測: ある polyglot リポジトリで、名前 `search` の参照 2,522 件のうち 2,521 件が別言語）。言語構成が見えれば、`--glob` で絞り直すかどうかを判断できる。`files` 自体も上限を持ち、超過分は `other_files` へ畳んで `rollup_truncated` で申告する（サマリが第二の出力爆発を起こさないため）。

`complete_input` は、検索範囲の入力を `total` がすべて数えているかどうかを表す。生成物として走査から外したファイル、読み込み・parse に失敗したファイル、解析できない言語のソース（`truncations`）があれば false になり、`total` がリポジトリ全体の真の総数ではないことを示す。ソースだと判定しない拡張子のファイル（前述）は数えない。

ファイルの読み込みや構文解析に失敗した場合は、参照を 1 件も省略していなくても、結果の最上位に失敗件数 `failed_files` と `complete_input: false` が付く。`--names` では全体の件数を先頭の結果だけに載せる。上限を超えて `result_summary` が付く場合、その中の `complete_input` も各名前について `false` になる。

単一検索と複数シンボル検索はいずれも、ワーカーごとの fold/reduce で結果を直接統合し、ファイルごとの中間 `Vec` を全ファイル分保持しない。非常に多くの参照が返るシンボルでは出力自体が大きくなるため、`--glob` で対象言語を絞るか、必要に応じて `ASTRO_SIGHT_BATCH_WORKERS` で並列ワーカー数を下げる（既定は利用可能 CPU 数）。

複数シンボル検索（`refs --names`）は、ディレクトリ走査・Aho-Corasick（AC）走査・parse のすべてを、名前数に依らずファイルごとに 1 回へ集約する。パターンは原則 1 個の AC オートマトンに載せる（オートマトンのサイズはパターン数にほぼ線形で、実測 5 万パターン ≈ 8MB）。`ASTRO_SIGHT_REFS_BATCH_CHUNK`（既定 100,000）を超える大規模入力だけは AC を分割するが、その場合もファイル走査と parse は 1 回のままで、分割サイズに依らず結果は一致する。

Angular テンプレートと Android XML の補助参照スキャンは、各ファイルをそれぞれ 2MB / 1MB に制限する。metadata 確認後にファイルが拡大した場合も、上限 + 1 byte で読み込みを止めてスキップする。

C/C++ の `struct` / `class` / `union` / `enum` tag 名は、本体付き定義だけを Definition とし、`struct X *p`、`sizeof(struct X)`、cast、引数型・メンバ宣言内の `struct X` は Reference として数える。単独の前方宣言（forward declaration）は ref / def のどちらにも含めないため、dead-code でも使用中の型 tag を誤って dead にしにくい。

## lint - ルールの検査

YAML に書いたルールを 1 つのファイルに当て、当たった場所を返す。`--rules` は 1 つのファイル、`--rules-dir` はフォルダーの中の YAML をすべて読む。

```yaml
- id: no-danger
  language: typescript
  severity: warning          # error / warning / info
  message: danger は使わない
  pattern: danger            # 識別子に含まれる文字列
- id: no-eval
  language: javascript
  severity: error
  message: eval は使わない
  query: '(call_expression function: (identifier) @f (#eq? @f "eval"))'   # tree-sitter のクエリ
```

- `language` には、出力の `lang` に出る名前（`doctor` の一覧と同じ）を書く。`typescript` のルールは `.ts` と `.tsx` の両方に当て、`tsx` のルールは `.tsx` だけに当てる。別の言語のルールは黙って飛ばすので、複数の言語のルールを 1 か所に置ける
- `ts` や `TypeScript` のように、どの言語の名前でもない `language` は、飛ばしたことを `warnings` に出す
- `pattern` は識別子の部分一致で、文字列とコメントの中は見ない。JavaScript・TypeScript の省略形のプロパティ（`{ danger }`）と `#danger`、Ruby の定数、Bash の変数も識別子に含む
- `query` と `pattern` はどちらか 1 つを書く。両方書くと `query` を使い、そのことを `warnings` に出す。どちらも無いルールとコンパイルできないクエリは、飛ばして `warnings` に出す

## doctor - 対応言語チェック

```bash
astro-sight doctor
```

`doctor` は対応言語の可用性を確認し、tree-sitter 言語には ABI バージョンも返す。

## session - NDJSON ストリーミング

```bash
echo '{"command":"symbols","path":"src/main.rs"}' | astro-sight session
```

stdin から NDJSON リクエストを受け取り、stdout に NDJSON レスポンスを返す。複数リクエストの連続処理に対応。`ast`, `symbols`, `doctor`, `calls`, `refs`, `context`, `imports`, `lint`, `sequence`, `cochange`, `metrics`, `scan_symbols`, `split_identifier` をサポートする。1 リクエストの上限は 100 MiB（104,857,600 バイト）で、行末の LF または CRLF は数えない。`ASTRO_SIGHT_WORKSPACE` を指定した場合はそのディレクトリ配下だけを扱い、リクエスト内の相対 `path` / `dir` はワークスペースルート基準で解決する。空文字・非 UTF-8・存在しないパスなどの不正なワークスペース値は `INVALID_REQUEST` で終了する。

```bash
# calls コマンド
echo '{"command":"calls","path":"src/main.rs","function":"main"}' | astro-sight session

# refs コマンド
echo '{"command":"refs","name":"AstgenResponse","dir":"src/"}' | astro-sight session

# context コマンド（diff を直接渡す。zsh の echo は \n を展開して JSON が割れるので printf を使う）
printf '%s\n' '{"command":"context","dir":".","diff":"--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@\n+use new_mod;"}' | astro-sight session
```

`refs` を session で使う場合も `name` または `names` の指定が必須（空文字不可）。

`split_identifier` は `name` または `names` の配列を受け取る。例えば `{"command":"split_identifier","name":"HTTPServer2"}` の結果は `{"parts":[["HTTP","Server","2"]]}`。1 リクエストにつき最大 10,000 件、各識別子は UTF-8 で 1,024 バイトまで指定できる。

`scan_symbols` は、プロジェクト辞書のためにシンボルを集める（`{"command":"scan_symbols","dir":"."}`）。`source_files`（`dir` からの相対パス）を渡すと、そのパスだけを読み直す。全体と差分のどちらも同じ選別（`.gitignore`・`.ignore`・`.git/info/exclude`・global の除外、隠しファイル、言語、1MiB の上限、生成物の判定）を当てる。

- 差分の結果（`full_scan: false`）では、要求した各パスが `files` か `removed` のどちらかに入る。どちらも、そのパスと、その下のパス（`パス + "/"` で始まるもの）の項目を表す。`removed` のパスは辞書から消し、`files` のパスはその内容で置き換える。消えたファイルとディレクトリ、全体の走査で返らなくなったパス（ignore の規則で除外・隠し・symlink・未対応・生成物・大きすぎる・解析できない）が `removed` に入る
- 大文字小文字を区別しないファイルシステムで綴りの違うパスを渡すと、実際の綴りで読み、渡した綴りを `removed` に入れる
- 上限や走査の失敗で判定できなかったパスはどちらにも入らず、`complete: false` と `diagnostics` の `not judged: パス` で申告する
- 既存のディレクトリ、プロジェクトの根（`.`）、`.gitignore`・`.ignore`・`.gitattributes`・`.git/info/exclude`、1 万件を超えるパスを渡すと、全体の走査に切り替える（`full_scan: true` と `full_scan_reason`）。全体の結果は、`complete: true` のときだけ辞書全体をこの結果で置き換える。`dir` の外にある規則（global の除外、親の `.gitignore`）を変えたときは、呼び出し側が全体の走査を要求する

## metrics - 複雑度と依存構造の測定

```bash
astro-sight metrics --dir .
astro-sight metrics --dir src --component directory --component-depth 2
astro-sight metrics --dir . --glob '**/*.ts' --format toon
astro-sight metrics --dir . --component directory --component-depth 2 --base HEAD
```

循環的複雑度は `symbols` と同じ分岐の計上規約を使い、関数ごとの値とファイル別・全体の件数・合計・平均・最大値を返す。`symbols` が抽出しない無名関数は集計外。行番号は 0 始まり。

依存構造を測るコンポーネントの粒度は `--component file|directory` で選ぶ（既定 `file`）。`directory` の場合、`--dir` からの親ディレクトリの先頭 `--component-depth` 階層までで集約する（正の整数、既定 1）。例えば depth=2 では `src/core/a.ts` と `src/core/b.ts` が `src/core` にまとまり、ルート直下のファイルは `.` に属する。コンポーネント内の辺を除き、コンポーネント間の重複辺をまとめてから、循環・結合度を再計算する。ファイル単位の値と辺は `files` / `file_edges` に残す。

辺 `from → to` は from が to を import することを表す。各コンポーネントに直接の `fan_in` / `fan_out`、`instability = fan_out / (fan_in + fan_out)`（孤立時 0）、推移的な `depends_on` / `used_by`（いずれも自己を含む）を返す。`cycles` は2個以上のメンバーからなる強連結成分。全経路を列挙せず、自己 import はファイル間依存に数えない。

| フィールド | 定義（N は選択したコンポーネント数） |
| --- | --- |
| `ccd` | 自己を含む到達可能コンポーネント数 `depends_on` の総和 |
| `acd` | CCD / N（平均コンポーネント依存値） |
| `propagation_cost` | CCD / N²（伝搬コスト、0〜1） |
| `propagation_cost_percent` | 伝搬コスト × 100 |

空スコープではいずれも 0。孤立した3個なら CCD=3、ACD=1、PC=1/3、鎖 A→B→C なら CCD=6、ACD=2、PC=2/3、3個の循環なら CCD=9、PC=1。自己依存を含む定義は [Lakos 系のコンポーネント依存指標](https://blog.hello2morrow.com/2014/12/assess-and-control-component-coupling-with-sonargraph-explorer/) と [伝搬コストの可視性行列](https://www.hbs.edu/ris/Publication%20Files/05-016.pdf) を参照。

### 依存解決と解析範囲

依存グラフは**静的なローカル import** に基づく。設定ファイルも `--dir` の内側だけを参照する。コンパイラやパッケージマネージャーの完全な名前解決は行わない。

| 言語 | 解決する範囲 |
| --- | --- |
| Rust | 宣言されたモジュールの `crate` / `self` / `super` と `use` ツリー、確認できる bare import、文字列・raw 文字列の `#[path]`。慣例的なルート、Cargo の明示ターゲットと自動ターゲット、ライブラリ名・edition を参照する |
| JS / TS / TSX | 相対 import・再 export、JSONC の `tsconfig.json` / `jsconfig.json` にある `baseUrl`・`paths`、単一の相対ファイルによる `extends`。完全一致を優先し、ワイルドカードは最長の接頭辞と配列順のフォールバックを使う |
| Python / C・C++ / Ruby / Zig | ルート・`src` と相対モジュール／引用符付き include／`require_relative`／ファイル import |

Rust の別名・glob による未確認の束縛、ブロック内の import、extern crate の束縛、複数のモジュールから共有されるファイル、条件付き `path`、不明な edition は保守的に未解決へ残す。JS/TS のパッケージ指定や複数指定の `extends`、`rootDirs`・`moduleSuffixes` は診断を返す。不正な設定やスコープ外・symlink の設定ファイルはエラーにする。Go・Java・Kotlin・Swift・C#・PHP は複雑度を測定し、依存解決は `dependency_resolution_unsupported` として申告する。Bash の `source` などの実行時パス、import を伴わない完全修飾名、ビルドの有効な cfg は評価しない。条件付き宣言は構文上の候補を含む。C/C++ のヘッダーと実装は file モードでは別コンポーネント。

確認できる非ローカルの Cargo / package.json 依存と標準ライブラリ指定は `external_dependencies` に分ける。path・workspace 依存やローカルの上書きは外部と断定しない。`resolution_summary` は観測した静的 import のローカル解決・外部・未解決・曖昧の件数、動的 import、未対応・失敗ファイル数を返す。Rust のグループ展開後の指定を数えるため、グラフの辺数や根拠の件数と異なることがある。`ambiguous_imports` は `unresolved_imports` の内数。`all_static_imports_resolved` は選択範囲で未解決や診断がなかったことを表し、実行時を含む完全性の保証ではない。

例えば `use std::fs::{File, OpenOptions};` は `resolution_summary.external_imports` で 2 件と数える。`external_dependencies` には同じ宣言の根拠を 1 件にまとめ、別の `use` 宣言の根拠は個別に残す。

JavaScript と TypeScript の相対 import では、ファイル名にドットがあっても拡張子を省略できる。たとえば `./user.model` は `user.model.ts`、`./task.content` は `task.content.tsx` に解決できる。`user.model.ts` と `user.model.tsx` が同じ順位で見つかった場合は、依存先を一つに決めず `ambiguous` と報告する。

`unresolved_dependencies` / `diagnostics` / `truncations` / `skipped` / `limitations` を読んで値を解釈する。曖昧な指定は推測で辺にしない。読取・解析失敗のファイルも一覧に残すが、そのファイルで観測できなかった複雑度や依存は値に入らない。生成物は除外して申告し、`--include-generated` で含められる。ignore 規則を尊重し、`--glob` で選択範囲を狭めた場合は範囲外の依存先が未解決となる。循環 0 件はプロジェクト全体が非循環である証明ではない。全 AST や N×N 行列を保持せず、強連結成分に縮約したグラフの到達探索を線形の作業メモリで行う。

### 依存辺と代表循環経路の根拠

`edges` / `file_edges` の `evidence` に、宣言元 `path`、0始まりの `line`、import 指定 `source`、解決先ファイル `target`、宣言の `kind`、解決規則 `resolution` を返す。同じ辺の複数の根拠を保持する。

`cycle_evidence` は各強連結成分につき代表経路を1本返す（`cycle_evidence_mode: one_representative_per_scc`）。`components` は成分の全メンバー、`steps` は始点へ戻る実在の辺とその根拠で、すべてのメンバーを通るとは限らない。全単純循環の列挙ではない。ディレクトリ集約後の経路も元ファイルの根拠を保持し、各辺の宣言ファイルが異なる場合がある。

### 基準コミットとの比較

`--base <rev>` は解決済み SHA のソースを同じエンジン・スコープ・glob・生成物設定・コンポーネント粒度で再測定し、現在の作業ツリーと比較する。現在側は選択された未追跡ファイルも含む。`comparison` に `base_commit`、診断を含む `baseline` 全体、現在−基準の `delta`、コンポーネント・辺・強連結成分の増減を返す。辺の同一性は from/to で比較し、行の移動だけでは追加と扱わない。`function_changes` はファイル・コンテナ・名前が一意な関数の複雑度を比較し、オーバーロードなどは `pairing: ambiguous_name_and_container` として候補をまとめる。リネームは追加・削除として扱う。

`normalization_changed` は N の変化を示す。ACD・PC の差は分母も合わせて読む。`coverage_changed` は未解決や診断などの観測範囲の変化を示す。どちらかに未解決や診断があれば `assessment: partial_observed_graphs` とし、数値差だけで改善と断定しない。`added_cycle_groups` / `removed_cycle_groups` は強連結成分のメンバー集合の差であり、全循環経路の増減ではない。

基準の raw blob は安全な一時 Git スナップショットに書き出し、元の index・HEAD・作業ツリーを変更しない。リポジトリ全体で通常ファイル50,000件・512 MiBまでを展開し、超過や危険なパスは明示的に失敗する。基準側のソース・設定の symlink と submodule は展開せず、選択範囲の省略を診断に残す。

session は `{"command":"metrics","dir":"src","component":"directory","component_depth":2,"base":"HEAD"}`、MCP は同じオプションの `metrics_analyze` で利用できる。`base` は省略可能。session は常に JSON、CLI と MCP の本文は JSON/TOON/auto に対応する。

## バッチ処理（ast, symbols, calls, imports, lint, sequence）

複数ファイルを一度に処理し、NDJSON（1 ファイル 1 行）で出力。専用の rayon pool で並列処理しつつ入力順を維持する。ワーカー数は既定で、利用可能 CPU 数と 4 の小さい方に制限する。tree-sitter の Parser が巨大ファイルの作業領域を thread-local に保持しても、ピーク RSS が CPU 数に比例して増えないようにするため。`ASTRO_SIGHT_BATCH_WORKERS` に正の整数を指定すれば、利用可能 CPU 数を上限に並列度を変更できる。まだ出力していない結果はワーカー数の 8 倍までの窓に収めるので、入力件数に比例してピーク RSS が増えることはない。stdout が閉じた場合は現在の窓で停止し、残りのファイルを解析しない。

```bash
# カンマ区切りで複数ファイルを指定
astro-sight symbols --paths src/lib.rs,src/cli.rs,src/main.rs

# ファイルリストから読み込み
find src -name '*.rs' > /tmp/files.txt
astro-sight symbols --paths-file /tmp/files.txt

# バッチ ast / calls / imports / lint / sequence も同様
astro-sight ast --paths src/lib.rs,src/main.rs --depth 2
astro-sight calls --paths src/lib.rs,src/main.rs
astro-sight imports --paths src/lib.rs,src/main.rs
# 各ファイルで main からの直接呼び出しだけを表示する
astro-sight sequence --paths src/lib.rs,src/main.rs --function main
```

`--paths` / `--paths-file` は 1 件以上の有効なパスが必要。空リストは `INVALID_REQUEST` を返す。`--paths-file` は 100MB 上限付きで読み込まれる。

`ast` では `--line` と `--col` で指定した位置を各ファイルに適用する。`--end-line` と `--end-col` を加えると、各ファイルから同じ範囲を抽出する。ファイルごとの結果は `--path` で個別に実行した場合と同じで、読み込めないファイルのエラーも入力順に並ぶ。

個別ファイルのエラーは行内 JSON エラーとして出力される（プロセスは成功終了）:
```jsonl
{"path":"src/lib.rs","lang":"rust","symbols":[...]}
{"error":{"code":"FILE_NOT_FOUND","message":"File not found: nonexistent.rs"}}
```

## mcp - MCP サーバーモード

stdio 上で JSON-RPC 2.0（Model Context Protocol）サーバーとして動作。Claude Desktop や Cursor などから利用可能。起動したときのカレントディレクトリをワークスペースとして扱い、その外のファイルは `PATH_OUT_OF_BOUNDS` で拒否する。相対パスもそこを基準に解決するので、解析したいリポジトリをカレントディレクトリにして起動する。

```bash
astro-sight mcp
```

公開ツール（12 種）:

- `metrics_analyze` - 複雑度・依存関係・循環・ACD・伝搬コストの測定
- `ast_extract` - AST 断片抽出
- `symbols_extract` - シンボル抽出
- `calls_extract` - コールグラフ抽出
- `refs_search` - クロスファイル参照検索（単一シンボル）
- `refs_batch_search` - 複数シンボル一括参照検索
- `context_analyze` - diff 影響分析
- `imports_extract` - import/export 関係抽出
- `lint` - YAML ルールによる AST パターンマッチ
- `sequence_diagram` - Mermaid シーケンス図生成
- `cochange_analyze` - 共変更パターン検出
- `doctor` - 対応言語チェック

MCP クライアント設定例:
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

## エラー出力

エラーは JSON 形式で stdout に出力し、通常は exit code 1 で終了:

```bash
astro-sight ast --path nonexistent.rs
```

```json
{"error":{"code":"FILE_NOT_FOUND","message":"File not found: nonexistent.rs"}}
```

`review --git` は入力の変化と Git の取り込み中の short read を検出すると、最大 3 回まで試行する。入力が定まらなければ、通常の review と `--hook` は `REVIEW_INPUT_CHANGED` の JSON エラーを 1 件出力し、exit 2 で終了する。hook は stderr に再実行の案内も出す。blocking 指摘と他のエラーは exit 1 を維持する。明示した diff と stdin の入力は再試行しない。詳しくは [差分解析](diff-analysis.ja.md#git-管理外ディレクトリでのスキップ) を参照。

`astro-sight symbols --dir src | head` のように、下流コマンドが先に終了して stdout pipe が閉じた場合は panic を表示せず exit 0 で終了する。これは CLI 利用時の通常のページング・サンプリングを壊さないための挙動で、他の解析エラーは JSON エラーと exit code 1 で返す。
