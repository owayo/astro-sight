# 対応言語

| 言語 | 拡張子 | クレート | 版 |
|---|---|---|---|
| <img src="https://img.shields.io/badge/-000000?logo=rust&amp;logoColor=white" height="16" alt="Rust のロゴ" aria-hidden="true"> Rust | `.rs` | `tree-sitter-rust` | 0.24 |
| <img src="https://img.shields.io/badge/-A8B9CC?logo=c&amp;logoColor=white" height="16" alt="C のロゴ" aria-hidden="true"> C | `.c`, `.h`（既定） | `tree-sitter-c` | 0.24 |
| <img src="https://img.shields.io/badge/-00599C?logo=cplusplus&amp;logoColor=white" height="16" alt="C++ のロゴ" aria-hidden="true"> C++ | `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.h`（C++ 構文検出時） | `tree-sitter-cpp` | 0.23 |
| <img src="https://img.shields.io/badge/-3776AB?logo=python&amp;logoColor=white" height="16" alt="Python のロゴ" aria-hidden="true"> Python | `.py`, `.pyi`, `.pyw` | `tree-sitter-python` | 0.25 |
| <img src="https://img.shields.io/badge/-F7DF1E?logo=javascript&amp;logoColor=black" height="16" alt="JavaScript のロゴ" aria-hidden="true"> JavaScript | `.js`, `.mjs`, `.cjs`, `.jsx` | `tree-sitter-javascript` | 0.25 |
| <img src="https://img.shields.io/badge/-3178C6?logo=typescript&amp;logoColor=white" height="16" alt="TypeScript のロゴ" aria-hidden="true"> TypeScript | `.ts`, `.mts`, `.cts` | `tree-sitter-typescript` | 0.23 |
| <img src="https://img.shields.io/badge/-61DAFB?logo=react&amp;logoColor=black" height="16" alt="React のロゴ" aria-hidden="true"> TSX | `.tsx` | `tree-sitter-typescript` | 0.23 |
| <img src="https://img.shields.io/badge/-00ADD8?logo=go&amp;logoColor=white" height="16" alt="Go のロゴ" aria-hidden="true"> Go | `.go` | `tree-sitter-go` | 0.25 |
| <img src="https://img.shields.io/badge/-777BB4?logo=php&amp;logoColor=white" height="16" alt="PHP のロゴ" aria-hidden="true"> PHP | `.php`, `.phtml` | `tree-sitter-php` | 0.25 |
| <img src="https://img.shields.io/badge/-ED8B00?logo=openjdk&amp;logoColor=white" height="16" alt="OpenJDK のロゴ" aria-hidden="true"> Java | `.java` | `tree-sitter-java` | 0.23 |
| <img src="https://img.shields.io/badge/-7F52FF?logo=kotlin&amp;logoColor=white" height="16" alt="Kotlin のロゴ" aria-hidden="true"> Kotlin | `.kt`, `.kts` | `tree-sitter-kotlin` | 0.3.5 * |
| <img src="https://img.shields.io/badge/-F05138?logo=swift&amp;logoColor=white" height="16" alt="Swift のロゴ" aria-hidden="true"> Swift | `.swift` | `tree-sitter-swift` | 0.7 |
| <img src="https://img.shields.io/badge/-512BD4?logo=dotnet&amp;logoColor=white" height="16" alt=".NET のロゴ" aria-hidden="true"> C# | `.cs` | `tree-sitter-c-sharp` | 0.23 |
| <img src="https://img.shields.io/badge/-4EAA25?logo=gnubash&amp;logoColor=white" height="16" alt="Bash のロゴ" aria-hidden="true"> Bash | `.sh`, `.bash`, `.zsh` | `tree-sitter-bash` | 0.25 |
| <img src="https://img.shields.io/badge/-CC342D?logo=ruby&amp;logoColor=white" height="16" alt="Ruby のロゴ" aria-hidden="true"> Ruby | `.rb`, `.rake`, `.gemspec` | `tree-sitter-ruby` | [v26.10.107](https://github.com/owayo/tree-sitter-ruby/releases/tag/v26.10.107) |
| <img src="https://img.shields.io/badge/-F7A41D?logo=zig&amp;logoColor=white" height="16" alt="Zig のロゴ" aria-hidden="true"> Zig | `.zig`, `.zon` | `tree-sitter-zig` | 1.1 |

上記 16 言語は tree-sitter クエリによる精密なシンボル抽出に対応。Ruby は Unicode 識別子に対応し、simple case folding の対象となる `ſ` / `K` などを含むメソッド名も欠落なく抽出する。空白を挟む添字代入、括弧なし lambda 仮引数直後の `{}`、空正規表現、括弧なし呼び出し直後の block、空識別子 heredoc も構文エラーなく解析できる。

`.h` は既定では C ヘッダとして扱う。C++ 専用構文のマーカーがあり、C++ parser の方が明確に parse error が少ない場合だけ C++ として解析する。C ヘッダを不用意に C++ 扱いせずに、`class Foo { public: ... }` や `struct X : Base<X> {}` のような C++ ヘッダでの `symbols` / `review` / `dead-code` の取りこぼしを抑える。

C/C++ 共用ヘッダの条件付き `extern "C" {` / `}` で C 解析が失敗した場合、開始と終了の `__cplusplus` 条件と、それらを囲む前処理の分岐が対応すれば、C++ 用の包装を外して解析する。`#ifdef __cplusplus`、`#if defined(__cplusplus)`、コメント、CRLF に対応する。条件の識別子・宣言・コメントと元の行・バイト位置は維持し、対応を確定できない包装や本物の構文エラーは診断に残す。一般のマクロ展開は行わない。C/C++ の `symbols` は引き続き本体を持つ関数定義を列挙し、本体なしプロトタイプは `ast` と `refs` で確認できる。C++ の純粋仮想関数 (`= 0`) は、本体が無くてもメソッドとして列挙する。クラス外の定義は、`app::core::Engine::start` のように何段で修飾しても末尾の名前で列挙する。`struct` / `class` / `enum` は、本体のある定義と前方宣言を列挙する。`struct stat sb;` のように変数・引数・戻り値の型として書いただけのものは列挙しない (`refs` では参照として確認できる)。

> **\* Kotlin バージョンについて:** `tree-sitter-kotlin` 0.3.8 以降は `tree-sitter` の `>=0.21, <0.23` に依存する。この範囲の `tree-sitter` は、本体が使う 0.27 と同じく `links = "tree-sitter"` を宣言している。Cargo は同じ `links` を持つパッケージを依存グラフに 1 つしか置けないため、依存解決の段階で失敗する。0.3.5 が依存する `tree-sitter` 0.20 は `links` を宣言していないので 0.27 と共存でき、現在は 0.3.5 に固定している。
>
> ```text
> error: failed to select a version for `tree-sitter`.
>     ... required by package `tree-sitter-kotlin v0.3.8`
> versions that meet the requirements `>=0.21, <0.23` are: 0.22.6, 0.22.5, 0.22.4, 0.22.3, 0.22.2, 0.22.1, 0.21.0
>
> package `tree-sitter` links to the native library `tree-sitter`, but it conflicts with a previous package which links to `tree-sitter` as well:
> package `tree-sitter v0.27.0`
> ```

`.zsh` と zsh shebang のスクリプトは Bash 文法で代替解析する。解析エラーがある場合は `symbols` / `ast` の診断に代替解析であることを表示する。`ERROR` 内の宣言は `symbols` から欠けることがあり、トップレベルの宣言ヘッダを識別できた出現は `refs` で `kind: "unknown"` として返す。

TypeScript / TSX の型引数付きタグ付きテンプレート (`tag<T>` に続く template literal) は、型引数とテンプレートを持つ呼び出しとして解析する。本体にこの構文があっても、末尾の省略可能な引数を追加する変更は通常どおり互換判定する。
