# Supported Languages

| Language | Extension | Crate | Version |
|---|---|---|---|
| <img src="https://img.shields.io/badge/-000000?logo=rust&amp;logoColor=white" height="16" alt="Rust logo" aria-hidden="true"> Rust | `.rs` | `tree-sitter-rust` | 0.24 |
| <img src="https://img.shields.io/badge/-A8B9CC?logo=c&amp;logoColor=white" height="16" alt="C logo" aria-hidden="true"> C | `.c`, `.h` (default) | `tree-sitter-c` | 0.24 |
| <img src="https://img.shields.io/badge/-00599C?logo=cplusplus&amp;logoColor=white" height="16" alt="C++ logo" aria-hidden="true"> C++ | `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.h` (when C++ syntax is detected) | `tree-sitter-cpp` | 0.23 |
| <img src="https://img.shields.io/badge/-3776AB?logo=python&amp;logoColor=white" height="16" alt="Python logo" aria-hidden="true"> Python | `.py`, `.pyi`, `.pyw` | `tree-sitter-python` | 0.25 |
| <img src="https://img.shields.io/badge/-F7DF1E?logo=javascript&amp;logoColor=black" height="16" alt="JavaScript logo" aria-hidden="true"> JavaScript | `.js`, `.mjs`, `.cjs`, `.jsx` | `tree-sitter-javascript` | 0.25 |
| <img src="https://img.shields.io/badge/-3178C6?logo=typescript&amp;logoColor=white" height="16" alt="TypeScript logo" aria-hidden="true"> TypeScript | `.ts`, `.mts`, `.cts` | `tree-sitter-typescript` | 0.23 |
| <img src="https://img.shields.io/badge/-61DAFB?logo=react&amp;logoColor=black" height="16" alt="React logo" aria-hidden="true"> TSX | `.tsx` | `tree-sitter-typescript` | 0.23 |
| <img src="https://img.shields.io/badge/-00ADD8?logo=go&amp;logoColor=white" height="16" alt="Go logo" aria-hidden="true"> Go | `.go` | `tree-sitter-go` | 0.25 |
| <img src="https://img.shields.io/badge/-777BB4?logo=php&amp;logoColor=white" height="16" alt="PHP logo" aria-hidden="true"> PHP | `.php`, `.phtml` | `tree-sitter-php` | 0.25 |
| <img src="https://img.shields.io/badge/-ED8B00?logo=openjdk&amp;logoColor=white" height="16" alt="OpenJDK logo" aria-hidden="true"> Java | `.java` | `tree-sitter-java` | 0.23 |
| <img src="https://img.shields.io/badge/-7F52FF?logo=kotlin&amp;logoColor=white" height="16" alt="Kotlin logo" aria-hidden="true"> Kotlin | `.kt`, `.kts` | `tree-sitter-kotlin` | 0.3.5 * |
| <img src="https://img.shields.io/badge/-F05138?logo=swift&amp;logoColor=white" height="16" alt="Swift logo" aria-hidden="true"> Swift | `.swift` | `tree-sitter-swift` | 0.7 |
| <img src="https://img.shields.io/badge/-512BD4?logo=dotnet&amp;logoColor=white" height="16" alt=".NET logo" aria-hidden="true"> C# | `.cs` | `tree-sitter-c-sharp` | 0.23 |
| <img src="https://img.shields.io/badge/-4EAA25?logo=gnubash&amp;logoColor=white" height="16" alt="Bash logo" aria-hidden="true"> Bash | `.sh`, `.bash`, `.zsh` | `tree-sitter-bash` | 0.25 |
| <img src="https://img.shields.io/badge/-CC342D?logo=ruby&amp;logoColor=white" height="16" alt="Ruby logo" aria-hidden="true"> Ruby | `.rb`, `.rake`, `.gemspec` | `tree-sitter-ruby` | [v26.10.107](https://github.com/owayo/tree-sitter-ruby/releases/tag/v26.10.107) |
| <img src="https://img.shields.io/badge/-F7A41D?logo=zig&amp;logoColor=white" height="16" alt="Zig logo" aria-hidden="true"> Zig | `.zig`, `.zon` | `tree-sitter-zig` | 1.1 |

All 16 languages get precise symbol extraction through tree-sitter queries. Ruby supports Unicode identifiers, and method names containing characters subject to simple case folding, such as `ſ` and `K`, are extracted without gaps. Index assignments with spaces, `{}` right after unparenthesized lambda parameters, empty regular expressions, a block right after an unparenthesized call, and heredocs with an empty identifier also parse without syntax errors.

`.h` is treated as a C header by default. It is parsed as C++ only when it contains markers of C++-only syntax and the C++ parser gives clearly fewer parse errors. This keeps C headers from being treated as C++ by accident, while `symbols` / `review` / `dead-code` do not miss definitions in C++ headers such as `class Foo { public: ... }` or `struct X : Base<X> {}`.

When C parsing fails on a shared header's conditional `extern "C" {` / `}` wrapper, matching `__cplusplus` guards can be parsed with those C++ tokens excluded. The opening and closing wrappers must share the same surrounding preprocessor branch. `#ifdef __cplusplus`, `#if defined(__cplusplus)`, comments, and CRLF are supported. Guard identifiers, declarations, comments, and their original byte/line positions remain available; unmatched or unproven wrappers retain diagnostics. This is a C parsing fallback, not general macro expansion. C/C++ `symbols` continues to list function definitions with bodies; bodyless prototypes remain available through `ast` and `refs`. C++ pure virtual functions (`= 0`) are listed as methods even though they have no body. Out-of-class definitions are listed by their last name however many qualifiers they carry, as in `app::core::Engine::start`. `struct` / `class` / `enum` are listed for definitions with a body and for forward declarations. One that is only written as the type of a variable, parameter, or return value, as in `struct stat sb;`, is not listed (it remains available as a reference through `refs`).

> **\* About the Kotlin version:** `tree-sitter-kotlin` 0.3.8 and later depend on `tree-sitter` `>=0.21, <0.23`. `tree-sitter` in that range declares `links = "tree-sitter"`, just like the 0.27 that astro-sight itself uses. Cargo allows only one package with the same `links` value in a dependency graph, so dependency resolution fails. `tree-sitter` 0.20, which 0.3.5 depends on, does not declare `links` and can coexist with 0.27, so the dependency is pinned to 0.3.5.
>
> ```text
> error: failed to select a version for `tree-sitter`.
>     ... required by package `tree-sitter-kotlin v0.3.8`
> versions that meet the requirements `>=0.21, <0.23` are: 0.22.6, 0.22.5, 0.22.4, 0.22.3, 0.22.2, 0.22.1, 0.21.0
>
> package `tree-sitter` links to the native library `tree-sitter`, but it conflicts with a previous package which links to `tree-sitter` as well:
> package `tree-sitter v0.27.0`
> ```

`.zsh` files and zsh shebang scripts use the Bash grammar, not a native zsh parser. When parsing fails, `symbols` and `ast` identify this fallback in a diagnostic. Declarations inside `ERROR` regions may be absent from `symbols`; recognizable top-level declaration headers appear as `kind: "unknown"` in `refs`.

TypeScript / TSX generic tagged templates (`tag<T>` followed by a template literal) are parsed as calls with type arguments and template arguments. This syntax in a function body also preserves the usual compatibility check for trailing optional parameter additions.
