//! 差分の変更が、Rust の通常の自由関数の変更だけで説明できるか (Issue #648)。
//!
//! テストのモジュールの `use super::*;` だけが証拠の参照を、関数のアイテムを指しえない位置なら
//! 低確信度にする規則 (`collector` の `rust_not_function_site`) は、「参照が、差分で追加・削除・
//! 変更された同名の宣言を指しえない」ことに頼る。位置で言えるのは関数のアイテムを指さないこと
//! だけなので、差分で変わった宣言が自由関数だけのとき (メソッド・型・フィールド・バリアント・
//! マクロや derive が生成する項目などが変わらないとき) に限って使う。
//!
//! 変更したファイルごとに、旧新の骨組み ([`skeleton`]) を比べる。次のどれかがあれば使わない
//! (`pass1::rust_free_function_diff`、[`SourceReaders`])。安定版の Rust で書けるものを扱い、解析する
//! ディレクトリの外のソースは扱わない。
//!
//! - 差分が完全でない (バイナリ・モードの変更・読めないヘッダなど)
//! - Rust 以外のファイル (`include!`・ビルドスクリプト・proc macro の入力になりうる)
//! - 旧新のパスが違う変更 (`include!` の基準のディレクトリが変わる)
//! - [`ordinary_target_source`] でないファイル (ビルドスクリプトとそのモジュール、proc macro の
//!   パッケージ、ビルドスクリプトがソースを取り込むパッケージなど)
//! - 旧側を作れない・読めない・大きすぎる・解析エラーのあるファイル
//! - 骨組みが旧新で違うファイル (追加・削除したファイルは片側を空とみなす)
//! - 変更したファイルを文字列リテラルのパスで指しうるソース ([`SourceReaders`]。マクロや
//!   ビルドスクリプトがそのパスで読みうる)。参照ファイルを指しうるソースがあれば、そのファイルの
//!   参照は下げない

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tree_sitter::Node;

/// パッケージの中で、通常の自由関数の変更を許すディレクトリ (Cargo の標準のターゲットの置き場所)。
const TARGET_DIRS: [&str; 4] = ["src", "tests", "examples", "benches"];

/// 依存のソースと Cargo の出力の置き場所。変更したファイルの読み手を探す走査に入れない。
const DEPENDENCY_DIRS: [&str; 3] = ["target", "vendor", "node_modules"];

/// `path` (解析するディレクトリからの相対パス、`/` 区切り) が、通常のパッケージの標準のターゲットの
/// 置き場所にある `.rs` か。`read` は解析するディレクトリからの相対パスのファイルを、差分の新側と
/// 同じ読み方で読む (作業ツリーか index)。
pub(super) fn ordinary_target_source(path: &str, read: &dyn Fn(&str) -> Option<Vec<u8>>) -> bool {
    if !path.ends_with(".rs") || path.contains('\\') {
        return false;
    }
    let components: Vec<&str> = path.split('/').collect();
    if components
        .iter()
        .any(|component| component.is_empty() || *component == "." || *component == "..")
    {
        return false;
    }
    // ファイルのあるディレクトリから上へ、最初に見つかった `Cargo.toml` がパッケージ。
    for depth in (0..components.len()).rev() {
        let package = &components[..depth];
        let Some(manifest) = read(&join(package, "Cargo.toml")) else {
            continue;
        };
        let Ok(manifest) = String::from_utf8(manifest) else {
            return false;
        };
        return TARGET_DIRS.contains(&components[depth]) && plain_package(package, &manifest, read);
    }
    false
}

fn join(directory: &[&str], name: &str) -> String {
    let mut path = directory.join("/");
    if !path.is_empty() {
        path.push('/');
    }
    path.push_str(name);
    path
}

/// `[package]` があり、proc macro でなく、ビルドスクリプトがターゲットのソースを取り込まないパッケージか。
/// マニフェストは TOML として読み (読めなければ偽。キーと文字列のエスケープも解く)、ビルドスクリプトは
/// `package.build` で決める (無いか `true` なら既定の `build.rs`、`false` なら無し、文字列・文字列の配列なら
/// そのパス)。`lib.proc-macro` (`proc_macro`) が `false` 以外のとき、`lib.crate-type` に `proc-macro` が
/// あるときは偽。ビルドスクリプトが標準のターゲットの置き場所やパッケージの外にあるとき、`#[path`・
/// `include!`・`src/` を含むとき (ターゲットのソースを取り込む・読むことがある) も偽。
fn plain_package(package: &[&str], manifest: &str, read: &dyn Fn(&str) -> Option<Vec<u8>>) -> bool {
    let Ok(manifest) = manifest.parse::<toml::Table>() else {
        return false;
    };
    let Some(settings) = manifest.get("package").and_then(toml::Value::as_table) else {
        return false;
    };
    if let Some(lib) = manifest.get("lib") {
        let Some(lib) = lib.as_table() else {
            return false;
        };
        let proc_macro = ["proc-macro", "proc_macro"].iter().any(|key| {
            lib.get(*key)
                .is_some_and(|value| value.as_bool() != Some(false))
        });
        let crate_types = ["crate-type", "crate_type"].iter().any(|key| {
            lib.get(*key).is_some_and(|types| {
                types.as_array().is_none_or(|types| {
                    types
                        .iter()
                        .any(|kind| kind.as_str().is_none_or(|kind| kind == "proc-macro"))
                })
            })
        });
        if proc_macro || crate_types {
            return false;
        }
    }
    let scripts: Vec<&str> = match settings.get("build") {
        None | Some(toml::Value::Boolean(true)) => vec!["build.rs"],
        Some(toml::Value::Boolean(false)) => Vec::new(),
        Some(toml::Value::String(path)) => vec![path.as_str()],
        Some(toml::Value::Array(paths)) => {
            let Some(paths) = paths.iter().map(toml::Value::as_str).collect() else {
                return false;
            };
            paths
        }
        Some(_) => return false,
    };
    scripts.iter().all(|script| {
        let script = script.replace('\\', "/");
        let components: Vec<&str> = script
            .split('/')
            .filter(|component| !component.is_empty() && *component != ".")
            .collect();
        if script.starts_with('/')
            || script.contains(':')
            || components.is_empty()
            || components.contains(&"..")
            || TARGET_DIRS.contains(&components[0])
        {
            return false;
        }
        read(&join(package, &components.join("/"))).is_none_or(|source| {
            !["#[path", "include!", "src/"]
                .iter()
                .any(|needle| memchr::memmem::find(&source, needle.as_bytes()).is_some())
        })
    })
}

/// ファイルの骨組み: 項目の字面 (付いている外側属性を含む) を出現順に並べたもの。ファイル・`mod` の
/// 直下の自由関数 (名前を変えない組み込みの属性だけが付いた `fn`) は除き、その中 (引数・戻り値の型・
/// `where`・本体) の項目とマクロの呼び出しがあれば、関数の属性と組にして入れる ([`nested`])。名前を
/// 変えない組み込みの属性だけが付いた `mod` は見出しと中身の骨組みにし、ほかの属性の付いた項目は、
/// 属性マクロが受け取る doc コメントも含めて字面ごと入れる。字面の改行は LF にそろえる。解析エラーの
/// ある木は `None`。入れ子の `mod` は明示のスタックでたどる。
///
/// `#[test]` は、`builtin_test` が真で、ファイルが `test` を差し替えうる `use` やモジュールの直下の
/// マクロの呼び出しを持たないとき ([`test_attribute_rebindable`]) だけ組み込みの属性とみなす。クレートの
/// 根の `#[macro_use] extern crate` も差し替えうるので、`builtin_test` で比べて初めて旧新が同じになる
/// 差分では、[`SourceReaders`] がそれを探す。内側属性を含む関数は字面ごと比べる。
///
/// 位置を返すもの (`line!`・`column!`・その別名の `use`・`Location::caller`) を使うファイルも `None`
/// (自由関数の変更で行がずれると、変えていない項目 (`[u8; line!() as usize]` を返すメソッドなど) の
/// 展開や値が変わる)。
pub(super) fn skeleton(
    root: Node<'_>,
    source: &[u8],
    builtin_test: bool,
    keep_bindings: bool,
) -> Option<Vec<String>> {
    if root.has_error() || calls_position_macro(root, source) {
        return None;
    }
    // `#[test]` は prelude の属性マクロで、同じ名前を `use` すれば差し替わる。
    let test_fixed = builtin_test && !test_attribute_rebindable(root, source);
    let inert = |attribute: Node<'_>| {
        super::rust_std_origin::safe_attribute(attribute, source).is_some_and(|names| {
            names.is_empty() || (test_fixed && names.iter().all(|name| name == "test"))
        })
    };
    /// 読んでいる項目の並び (ファイル・`mod` の本体)。
    struct Frame<'a> {
        cursor: tree_sitter::TreeCursor<'a>,
        started: bool,
        /// 直前の外側属性と外側 doc コメント (次の項目に付く)。
        attributes: Vec<Node<'a>>,
        names: Vec<String>,
        /// `mod` の本体なら、読み終えたときに終わりの印を足す。
        module: bool,
    }
    let mut out = Vec::new();
    let mut stack = vec![Frame {
        cursor: root.walk(),
        started: false,
        attributes: Vec::new(),
        names: Vec::new(),
        module: false,
    }];
    while let Some(frame) = stack.last_mut() {
        let moved = if std::mem::replace(&mut frame.started, true) {
            frame.cursor.goto_next_sibling()
        } else {
            frame.cursor.goto_first_child()
        };
        if !moved {
            frame.names.sort_unstable();
            out.append(&mut frame.names);
            // 項目の付かない属性 (末尾に残った外側属性) も字面に入れる。
            for attribute in std::mem::take(&mut frame.attributes) {
                if attribute.kind() == "attribute_item" {
                    out.push(text(source, attribute.start_byte(), attribute.end_byte()));
                }
            }
            if frame.module {
                out.push("end mod".to_owned());
            }
            stack.pop();
            continue;
        }
        let child = frame.cursor.node();
        if !child.is_named() {
            continue;
        }
        match child.kind() {
            "attribute_item" => {
                frame.attributes.push(child);
                continue;
            }
            // 外側 doc コメントは `#[doc]` 属性として属性マクロに渡る。ほかのコメントは捨てる。
            "line_comment" | "block_comment" => {
                if child.child_by_field_name("outer").is_some() {
                    frame.attributes.push(child);
                }
                continue;
            }
            _ => {}
        }
        let attached = std::mem::take(&mut frame.attributes);
        let attributes: Vec<Node<'_>> = attached
            .iter()
            .copied()
            .filter(|node| node.kind() == "attribute_item")
            .collect();
        // 内側属性 (`#![cfg(..)]`) の掛かる範囲は、関数の本体なら関数の全体、`match`・`while`・`for` の
        // 本体ならその式の全体 (被検査式・条件・反復の対象を含む) と構文で決め切れないので、内側属性を
        // 含む関数は字面ごと比べる。
        let plain = attributes.iter().all(|attribute| inert(*attribute))
            && !(child.kind() == "function_item" && contains_inner_attribute(child));
        // 属性マクロの付く項目は doc コメントからの字面、ほかは最初の属性からの字面。
        let start = if plain {
            attributes.first()
        } else {
            attached.first()
        }
        .unwrap_or(&child)
        .start_byte();
        match (child.kind(), child.child_by_field_name("body")) {
            ("function_item", _) if plain => {
                if keep_bindings {
                    let name = child.child_by_field_name("name")?.utf8_text(source).ok()?;
                    let mut binding = format!("fn binding {name}");
                    let mut cursor = child.walk();
                    for detail in
                        attributes
                            .iter()
                            .copied()
                            .chain(child.named_children(&mut cursor).filter(|node| {
                                matches!(node.kind(), "visibility_modifier" | "function_modifiers")
                            }))
                    {
                        binding.push('\n');
                        binding.push_str(detail.utf8_text(source).ok()?);
                    }
                    frame.names.push(binding);
                }
                let mut inner = Vec::new();
                let mut cursor = child.walk();
                for part in child.named_children(&mut cursor) {
                    nested(part, source, &mut inner);
                }
                if !inner.is_empty() {
                    let mut entry = String::from("fn");
                    for attribute in &attributes {
                        entry.push('\n');
                        entry.push_str(&text(source, attribute.start_byte(), attribute.end_byte()));
                    }
                    for item in inner {
                        entry.push('\n');
                        entry.push_str(&item);
                    }
                    out.push(entry);
                }
            }
            ("mod_item", Some(body)) if plain => {
                out.push(format!("mod {}", text(source, start, body.start_byte())));
                stack.push(Frame {
                    cursor: body.walk(),
                    started: false,
                    attributes: Vec::new(),
                    names: Vec::new(),
                    module: true,
                });
            }
            _ => out.push(text(source, start, child.end_byte())),
        }
    }
    append_const_call_positions(root, source, &mut out);
    Some(out)
}

fn is_const_function(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).any(|part| {
        part.kind() == "function_modifiers" && {
            let mut cursor = part.walk();
            part.children(&mut cursor)
                .any(|token| token.kind() == "const")
        }
    })
}

/// 定数評価中の呼び出しでは、別ファイルの track_caller 関数が呼び出し位置を型に使える。
fn append_const_call_positions(root: Node<'_>, source: &[u8], out: &mut Vec<String>) {
    use crate::engine::tree_walk::{Children, any_node};
    // rustc は先頭の BOM を除く。旧新の片側だけにある場合は生の列を比較できない。
    if source.starts_with(b"\xef\xbb\xbf") {
        out.push("utf8 bom".to_owned());
    }
    let local_macros = any_node(root, Children::Named, |node| {
        node.kind() == "macro_definition"
    });
    // Rust の列は Unicode スカラー値、tree-sitter の列はバイトで数える。
    let continuation_bytes: Vec<_> = source
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| (b & 0xc0 == 0x80).then_some(i))
        .collect();
    let mut pending = vec![(root, true)];
    while let Some((node, mut compile_time)) = pending.pop() {
        let kind = node.kind();
        if is_item_or_macro(node) && kind != "macro_invocation"
            || matches!(
                kind,
                "const_block" | "type_arguments" | "array_type" | "array_expression"
            )
        {
            compile_time = true;
        }
        if (compile_time
            && matches!(
                kind,
                "call_expression" | "macro_invocation" | "macro_definition"
            ))
            || (local_macros && kind == "macro_invocation")
        {
            let point = node.start_position();
            let byte = node.start_byte();
            let start = continuation_bytes.partition_point(|&at| at < byte - point.column);
            let end = continuation_bytes.partition_point(|&at| at < byte);
            let column = point.column - (end - start);
            out.push(format!("pos {} {} {column}", point.row, point.column));
        }
        let runtime_body = if kind == "function_item" {
            let is_const = is_const_function(node);
            (!is_const)
                .then(|| node.child_by_field_name("body"))
                .flatten()
        } else {
            None
        };
        let mut cursor = node.walk();
        pending.extend(
            node.named_children(&mut cursor)
                .map(|child| (child, compile_time && Some(child) != runtime_body)),
        );
    }
}

/// ファイルが `#[test]` を別の属性マクロに差し替えうるか。`test` (`r#test`) を名前・別名に持つ
/// `use`、インラインの `mod` の `use super::*;` (親は同じファイルにあり、ここで調べる) 以外の glob、
/// `use` を生成しうるモジュールの直下のマクロの呼び出しを探す。
fn test_attribute_rebindable(root: Node<'_>, source: &[u8]) -> bool {
    // (ノード, その子がモジュールの直下の項目か)
    let mut pending = vec![(root, true)];
    while let Some((node, module)) = pending.pop() {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                // ファイルの直下の `m!();` は式の文として読まれる (モジュールの直下の式の文はマクロだけ)。
                "macro_invocation" | "expression_statement" if module => return true,
                "use_declaration" => {
                    if use_rebinds_test(child, node.kind() == "declaration_list", source) {
                        return true;
                    }
                    continue;
                }
                _ => {}
            }
            pending.push((
                child,
                node.kind() == "mod_item" && child.kind() == "declaration_list",
            ));
        }
    }
    false
}

/// `use` が `test` を束縛しうるか。インラインの `mod` の本体の `use super::*;` は、親を同じファイルで
/// 調べるので除く。
fn use_rebinds_test(node: Node<'_>, in_module_body: bool, source: &[u8]) -> bool {
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    use std::ops::ControlFlow;
    let parent_glob = in_module_body
        && node
            .child_by_field_name("argument")
            .is_some_and(|argument| {
                argument.kind() == "use_wildcard"
                    && argument.utf8_text(source).is_ok_and(|text| {
                        text.chars()
                            .filter(|c| !c.is_whitespace())
                            .eq("super::*".chars())
                    })
            });
    walk_preorder(node, Children::Named, |inner, _| {
        let found = match inner.kind() {
            "use_wildcard" => !parent_glob,
            "identifier" => inner
                .utf8_text(source)
                .is_ok_and(|text| text.strip_prefix("r#").unwrap_or(text) == "test"),
            _ => false,
        };
        if found {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(Walk::Descend)
        }
    })
    .is_break()
}

fn text(source: &[u8], start: usize, end: usize) -> String {
    String::from_utf8_lossy(&source[start..end]).replace("\r\n", "\n")
}

/// 位置を返すものを使うか: `line!`・`column!` の呼び出し (`r#line`・パスで書いたもの、マクロの引数や
/// 定義の token tree の中も。名前と `!` が兄弟に並ぶ所を探し、間のコメントは飛ばす)、`line`・`column`
/// を名指す `use` (別名で呼ぶ)、`::caller`。マクロに渡した位置の名前と、メタ変数を呼ぶ `$p!()` も含む。
fn calls_position_macro(root: Node<'_>, source: &[u8]) -> bool {
    if ["line", "column", "caller", "$"]
        .iter()
        .all(|word| memchr::memmem::find(source, word.as_bytes()).is_none())
    {
        return false;
    }
    let name_of = |node: Node<'_>| -> Option<&str> {
        let name = match node.kind() {
            "identifier" => node,
            "scoped_identifier" => node.child_by_field_name("name")?,
            _ => return None,
        };
        let text = name.utf8_text(source).ok()?;
        Some(text.strip_prefix("r#").unwrap_or(text))
    };
    // (ノード, `use` の中か)
    let mut pending = vec![(root, false)];
    while let Some((node, in_use)) = pending.pop() {
        let mut cursor = node.walk();
        let mut previous: Option<Node<'_>> = None;
        for child in node.children(&mut cursor) {
            let position = |node: Node<'_>| {
                name_of(node).is_some_and(|name| matches!(name, "line" | "column"))
            };
            if (child.kind() == "!"
                && previous.is_some_and(|node| position(node) || node.kind() == "metavariable"))
                || (node.kind() == "token_tree"
                    && name_of(child)
                        .is_some_and(|name| matches!(name, "line" | "column" | "caller")))
                || (in_use && child.kind() == "identifier" && position(child))
                || (name_of(child) == Some("caller")
                    && child.kind() == "identifier"
                    && previous.is_some_and(|previous| previous.kind() == "::"))
            {
                return true;
            }
            if !child.is_extra() {
                previous = Some(child);
            }
            if child.child_count() > 0 {
                pending.push((child, in_use || child.kind() == "use_declaration"));
            }
        }
    }
    false
}

/// `node` の中に内側属性 (`#![..]`) があるか。
fn contains_inner_attribute(node: Node<'_>) -> bool {
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        if node.kind() == "inner_attribute_item" {
            return true;
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    false
}

/// 自由関数の中の項目・マクロの呼び出しを出現順に足す (その中には入らない)。項目には、掛かる外側属性
/// (外側 doc コメントを含む) の字面を前に付け、項目を含むブロックは境界の印 (`{`・`}`) も残す (`cfg` の
/// 掛かる範囲と、`macro_rules!` の字句のスコープを残す)。並び (ブロック・引数など) の中の外側属性は
/// 次の要素だけに、match の腕・フィールドの初期化子の中の外側属性は、その腕・初期化子の残りのすべてに
/// 掛ける。
fn nested(node: Node<'_>, source: &[u8], out: &mut Vec<String>) {
    use std::rc::Rc;
    enum Step<'a> {
        Visit(Node<'a>, Rc<String>),
        Close,
    }
    enum Piece {
        Open,
        Close,
        Item(String),
    }
    let mut pieces = Vec::new();
    let mut pending = vec![Step::Visit(node, Rc::new(String::new()))];
    while let Some(step) = pending.pop() {
        let (node, path) = match step {
            Step::Close => {
                pieces.push(Piece::Close);
                continue;
            }
            Step::Visit(node, path) => (node, path),
        };
        if is_item_or_macro(node) {
            pieces.push(Piece::Item(format!(
                "{path}{}",
                text(source, node.start_byte(), node.end_byte())
            )));
            continue;
        }
        if node.kind() == "block" {
            pieces.push(Piece::Open);
            pending.push(Step::Close);
        }
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        // 内側属性を含む関数は字面ごと比べる (`skeleton`) ので、ここには内側属性が無い。
        let base = path;
        // match の腕・フィールドの初期化子の外側属性は、腕・初期化子の全体に掛かる。
        let whole = node.kind() == "match_arm" || node.kind().ends_with("_initializer");
        let mut current = Rc::clone(&base);
        let mut next = Vec::with_capacity(children.len());
        for child in children {
            let attribute = child.kind() == "attribute_item"
                || (matches!(child.kind(), "line_comment" | "block_comment")
                    && child.child_by_field_name("outer").is_some());
            if attribute {
                current = Rc::new(format!(
                    "{current}{}\n",
                    text(source, child.start_byte(), child.end_byte())
                ));
                continue;
            }
            if matches!(
                child.kind(),
                "inner_attribute_item" | "line_comment" | "block_comment"
            ) {
                continue;
            }
            next.push(Step::Visit(child, Rc::clone(&current)));
            if !whole {
                current = Rc::clone(&base);
            }
        }
        pending.extend(next.into_iter().rev());
    }
    // 項目を含まないブロックの印は捨てる (内側から順に空の組を消す)。
    let mut kept: Vec<Piece> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        match piece {
            Piece::Close if matches!(kept.last(), Some(Piece::Open)) => {
                kept.pop();
            }
            piece => kept.push(piece),
        }
    }
    out.extend(kept.into_iter().map(|piece| match piece {
        Piece::Open => "{".to_owned(),
        Piece::Close => "}".to_owned(),
        Piece::Item(text) => text,
    }));
}

fn is_item_or_macro(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "function_item"
            | "function_signature_item"
            | "impl_item"
            | "trait_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "type_item"
            | "const_item"
            | "static_item"
            | "mod_item"
            | "use_declaration"
            | "extern_crate_declaration"
            | "foreign_mod_item"
            | "macro_definition"
            | "macro_invocation"
    )
}

/// 差分全体の判定のうち、解析するソースを読む部分。マクロやビルドスクリプトは、文字列リテラルで書いた
/// パスでファイルを読み、取り込んだり書き換えたりしうる (`include!`・`#[path]` も同じ。取り込んだ側で
/// proc macro の一部として使われうる)。変更したファイルを指すパスがあれば規則を使わず、参照ファイルを
/// 指すパスがあればそのファイルの参照を下げない。走査は重いので、位置で下げるかを最初に決めるときに
/// 1 回だけ行い ([`ReaderIndex`])、参照ファイルごとの照会に使う。
pub(super) struct SourceReaders {
    /// 変更したファイル (旧新のパス。解析するディレクトリからの相対、`/` 区切り)。
    changed: Vec<String>,
    changed_names: HashSet<String>,
    /// `#[test]` を組み込みの属性とみなして初めて骨組みが旧新で同じになった。
    builtin_test: bool,
    scan: OnceLock<Option<ReaderIndex>>,
}

impl SourceReaders {
    pub(super) fn new(changed: Vec<String>, builtin_test: bool, names: &[String]) -> Self {
        Self {
            changed,
            changed_names: names.iter().map(|n| n.to_ascii_lowercase()).collect(),
            builtin_test,
            scan: OnceLock::new(),
        }
    }

    /// `ref_path` (解析するディレクトリからの相対、`/` 区切り) の参照を、位置で下げてよいか。初めて
    /// 呼ばれたときに `root` (作業ツリーの解析するディレクトリか、`--staged` の index の写し) を走査する。
    /// 走査できない、変更したファイルを指すパスがある、変更したファイルがビルドスクリプトや proc macro の
    /// ライブラリのルートとして使われる、(`#[test]` を組み込みとみなしたとき) `#[macro_use]` の付いた
    /// `extern crate` があるとき、`ref_path` を指すパスがあるときは偽。
    pub(super) fn allows(&self, root: &Path, ref_path: &str) -> bool {
        self.index(root)
            .filter(|index| !index.test_methods_only)
            .is_some_and(|index| index.embedded_names.is_empty() && !index.names(root, ref_path))
    }

    /// 別 package の結合テストの、標準マクロ内でメソッドと確認できた位置にだけ使う。
    pub(super) fn allows_test_method(&self, root: &Path, ref_path: &str) -> bool {
        self.index(root)
            .is_some_and(|index| index.embedded_names.is_empty() && !index.names(root, ref_path))
    }

    /// コンパイラがこの参照の束縛を旧新で確かめた場合だけ、同じ名前のバイナリ内の部分一致を区別する。
    pub(super) fn allows_with_compiler_binding(
        &self,
        root: &Path,
        ref_path: &str,
        name: &str,
    ) -> bool {
        self.index(root)
            .filter(|index| !index.test_methods_only)
            .is_some_and(|index| {
                index
                    .embedded_names
                    .iter()
                    .all(|n| n.eq_ignore_ascii_case(name))
                    && !index.names(root, ref_path)
            })
    }

    fn index(&self, root: &Path) -> Option<&ReaderIndex> {
        self.scan
            .get_or_init(|| {
                ReaderIndex::scan_workspace(
                    root,
                    &self.changed,
                    self.builtin_test,
                    &self.changed_names,
                )
            })
            .as_ref()
    }
}

/// 解析するソースが読みうるファイルの索引。
struct ReaderIndex {
    /// ホストでの実行があるため、通常の参照を低確信度にする証明には使わない。
    test_methods_only: bool,
    /// 1 MiB 超の非 UTF-8 データの ASCII 識別子の一部としてだけ現れた変更名。
    embedded_names: HashSet<String>,
    /// 文字列リテラルのパス (エスケープを解き、小文字にそろえた要素を末尾から並べたもの)。末尾の
    /// 名前ごと。
    paths: HashMap<String, Vec<Vec<String>>>,
    /// 構文解析できない・大きすぎるソースが字面 (エスケープを解いた写しを含む) で含む名前。
    names: HashSet<String>,
    /// 走査で見つけたシンボリックリンク (解析するディレクトリからの相対の小文字の要素, 指す先の実体)。
    links: Vec<(Vec<String>, PathBuf)>,
}

/// 走査したファイル。
struct Walked {
    path: PathBuf,
    /// 解析するディレクトリからの相対パスの要素 (小文字)。
    components: Vec<String>,
    link: bool,
}

#[derive(Default)]
struct SourceTree {
    files: Vec<Walked>,
    short_names: HashSet<String>,
}

/// 走査するソースの役割。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    /// ほかのリテラルが指すファイル。Rust のソースとして構文解析できるときだけ、中のリテラルを数える
    /// (読んだ内容から組み立てるパスは扱わない)。
    Data,
    /// マクロから渡される入力。Rust の項目列・式・トークン列のどれとしても読めなければ文書として扱う。
    Fragment,
    /// Rust ファイル、Cargo ターゲット、モジュールのソース。構文エラーがあっても字面の名前を調べる。
    Code,
}

/// 1 つのソースから集めたもの。
#[derive(Default)]
struct Found {
    embedded_names: HashSet<String>,
    literals: Vec<(Vec<String>, Role)>,
    /// 字面で含む名前 (構文解析できない・大きすぎるソース)。
    names: Vec<String>,
    macro_use: bool,
    /// モジュールの位置を指定する属性 (マクロが作るトークン列内も含む)。
    module_path: bool,
    reads_binding: bool,
    external_directory_names: Vec<String>,
}

/// マニフェストから読み取ったもの (解析するディレクトリの中のパスだけ)。
#[derive(Default)]
struct Manifest {
    /// Cargo に選ばせるターゲットとビルドスクリプト (走査の起点)。
    targets: Vec<PathBuf>,
    /// ビルドスクリプトと proc macro のライブラリのルート (コンパイルのときに実行される)。
    executed: Vec<PathBuf>,
    /// Cargo がライブラリとして読み込めるソースのルート。
    library: Option<PathBuf>,
}

impl ReaderIndex {
    #[cfg(test)]
    fn scan(root: &Path, changed: &[String], builtin_test: bool) -> Option<Self> {
        Self::scan_workspace(root, changed, builtin_test, &HashSet::new())
    }

    fn scan_workspace(
        root: &Path,
        changed: &[String],
        builtin_test: bool,
        changed_names: &HashSet<String>,
    ) -> Option<Self> {
        use rayon::prelude::*;
        let absolute_root = std::path::absolute(root).ok()?;
        let root = absolute_root.as_path();
        let real_root = root.canonicalize().ok()?;
        let SourceTree {
            files: walked,
            short_names,
        } = walk(root)?;
        let mut index = ReaderIndex {
            test_methods_only: false,
            embedded_names: HashSet::new(),
            paths: HashMap::new(),
            names: HashSet::new(),
            links: Vec::new(),
        };
        // パスの末尾から、走査したファイルを引く。
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (at, file) in walked.iter().enumerate() {
            if let Some(name) = file.components.last() {
                by_name.entry(name.clone()).or_default().push(at);
            }
            if file.link {
                let target = file.path.canonicalize().ok()?;
                index.links.push((file.components.clone(), target));
            }
        }
        // 探す名前: 走査したファイル (別名を含む) と変更したファイル (消したものも) の名前。
        let mut known: Vec<String> = by_name.keys().cloned().collect();
        known.extend(short_names.iter().cloned());
        known.extend(changed_names.iter().cloned());
        known.extend(
            changed
                .iter()
                .filter_map(|path| path.rsplit('/').next())
                .map(str::to_ascii_lowercase),
        );
        known.sort_unstable();
        known.dedup();
        let finder = aho_corasick::AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(&known)
            .ok()?;
        let mut roles: HashMap<PathBuf, Role> = HashMap::new();
        let mut pending: Vec<(PathBuf, Role)> = Vec::new();
        let mut packages = HashMap::new();
        let mut library_roots = Vec::new();
        let mut has_host_target = false;
        let mut local_build_only = true;
        for file in &walked {
            let name = file.components.last().map_or("", String::as_str);
            if name.ends_with(".rs") {
                enqueue(&mut roles, &mut pending, file.path.clone(), Role::Code);
            } else if name == "cargo.toml" {
                let manifest = manifest(root, &file.path)?;
                let directory = file.path.parent()?;
                packages.insert(directory.to_owned(), manifest.library.is_some());
                library_roots.extend(manifest.library);
                has_host_target |= !manifest.executed.is_empty();
                for target in manifest.targets {
                    enqueue(&mut roles, &mut pending, target, Role::Code);
                }
                for path in manifest.executed {
                    local_build_only &= path == directory.join("build.rs")
                        && changed.first().is_some_and(|first| {
                            root.join(first).starts_with(directory.join("src"))
                                && changed.iter().all(|name| name == first)
                        });
                    // ホストのモジュールを通常の Rust ターゲットから切り離せない構成は証明しない。
                    let parent = path.canonicalize().ok()?.parent()?.to_path_buf();
                    if changed.iter().any(|name| {
                        real_root.join(name).starts_with(&parent)
                            || root.join(name).starts_with(directory)
                    }) {
                        let source = crate::engine::bounded_read::read_file_limited(
                            &path,
                            crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES as u64,
                        )?;
                        if !super::rust_cargo_reachability::standalone_host_source(&source) {
                            return None;
                        }
                    }
                    let components = lowercase_components(&real_root, &path.canonicalize().ok()?)?;
                    index
                        .paths
                        .entry(components.last()?.clone())
                        .or_default()
                        .push(components.into_iter().rev().collect());
                }
            }
        }
        // ホストで動くターゲットはビルド依存・手続きマクロの依存を経て普通のライブラリも実行する。
        if has_host_target
            && changed.iter().any(|name| {
                let path = root.join(name);
                let importable = path
                    .ancestors()
                    .find_map(|directory| packages.get(directory));
                importable != Some(&false)
                    || path.ends_with("src/lib.rs")
                    || library_roots
                        .iter()
                        .any(|lib| lib.parent().is_some_and(|dir| path.starts_with(dir)))
            })
        {
            // 変更元自身の独立した build.rs は、その package のライブラリに依存できない。
            // 別 package の結合テストが取り込まれていないかの照合だけは続ける。
            if !local_build_only {
                return None;
            }
            index.test_methods_only = true;
        }
        let reach = |path: &[String],
                     role: Role,
                     roles: &mut HashMap<PathBuf, Role>,
                     pending: &mut Vec<(PathBuf, Role)>| {
            for at in by_name.get(&path[0]).into_iter().flatten() {
                if trailing_match(path, &walked[*at].components) {
                    enqueue(roles, pending, walked[*at].path.clone(), role);
                }
            }
        };
        let mut link_targets: HashMap<&str, Vec<Vec<String>>> = HashMap::new();
        for (alias, real) in &index.links {
            let mut target = lowercase_components(&real_root, real)?;
            target.reverse();
            link_targets.entry(alias.last()?).or_default().push(target);
        }
        let expand = |path: Vec<String>| {
            let mut paths = Vec::new();
            for (at, component) in path.iter().enumerate() {
                for target in link_targets.get(component.as_str()).into_iter().flatten() {
                    let mut resolved = path[..at].to_vec();
                    resolved.extend_from_slice(target);
                    if !resolved.is_empty() {
                        paths.push(resolved);
                    }
                }
            }
            paths.push(path);
            paths
        };
        let ancestors: HashSet<_> = changed
            .iter()
            .flat_map(|path| Path::new(path).ancestors().skip(1))
            .filter_map(|path| path.file_name()?.to_str())
            .map(str::to_ascii_lowercase)
            .collect();
        let mut macro_use = false;
        while !pending.is_empty() {
            let batch = std::mem::take(&mut pending);
            // 大きいファイルは並列に読まず、1 つずつ字面だけを見る。
            let (large, small): (Vec<_>, Vec<_>) = batch.into_iter().partition(|(path, _)| {
                std::fs::metadata(path).is_ok_and(|metadata| {
                    metadata.len()
                        > crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES as u64
                })
            });
            let mut results: Vec<Option<Found>> = small
                .par_iter()
                .map(|(path, role)| scan_source(path, *role, &finder, &known, changed_names))
                .collect();
            results.extend(
                large
                    .iter()
                    .map(|(path, role)| scan_large(path, *role, &finder, &known, changed_names)),
            );
            for found in results {
                let found = found?;
                if found.reads_binding
                    || (has_host_target
                        && (found.module_path
                            || found
                                .external_directory_names
                                .iter()
                                .any(|name| name.is_empty() || ancestors.contains(name))))
                {
                    return None;
                }
                macro_use |= found.macro_use;
                for name in found.names {
                    if short_names.contains(&name) {
                        return None;
                    }
                    if changed_names.contains(&name) {
                        if !found.embedded_names.contains(&name) || by_name.contains_key(&name) {
                            return None;
                        }
                        index.embedded_names.insert(name.clone());
                    }
                    for at in by_name.get(&name).into_iter().flatten() {
                        enqueue(
                            &mut roles,
                            &mut pending,
                            walked[*at].path.clone(),
                            Role::Code,
                        );
                    }
                    index.names.insert(name);
                }
                for (literal, role) in found.literals {
                    if literal.iter().any(|part| short_names.contains(part)) {
                        return None;
                    }
                    for path in expand(literal) {
                        reach(&path, role, &mut roles, &mut pending);
                        index.paths.entry(path[0].clone()).or_default().push(path);
                    }
                }
            }
        }
        if (builtin_test && macro_use) || changed.iter().any(|path| index.names(root, path)) {
            return None;
        }
        if has_host_target {
            // 別ターゲットに取り込まれたソースの `mod child;` は、そのソースの場所から解決される。
            let changed: Vec<_> = changed.iter().map(|name| root.join(name)).collect();
            if !index.links.is_empty() {
                return None;
            }
            for file in &walked {
                let parent = file.path.parent()?;
                if !changed.iter().any(|path| path.starts_with(parent))
                    || !index.names(root, &file.components.join("/"))
                {
                    continue;
                }
                let source = crate::engine::bounded_read::read_file_limited(
                    &file.path,
                    crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES as u64,
                )?;
                let tree =
                    crate::engine::parser::parse_source(&source, crate::language::LangId::Rust)
                        .ok()?;
                if (!tree.root_node().has_error()
                    || file.path.extension().is_some_and(|v| v == "rs"))
                    && !super::rust_cargo_reachability::standalone_host_source(&source)
                {
                    return None;
                }
            }
        }
        Some(index)
    }

    /// 実体のパス `real` を、走査で見つけたシンボリックリンクを通って書いたときの要素 (小文字)。
    fn aliases(&self, real: &Path) -> Vec<Vec<String>> {
        self.links
            .iter()
            .filter_map(|(link, target)| {
                let rest = real.strip_prefix(target).ok()?;
                let mut alias = link.clone();
                alias.extend(
                    rest.components()
                        .filter_map(|component| component.as_os_str().to_str())
                        .map(str::to_ascii_lowercase),
                );
                Some(alias)
            })
            .collect()
    }

    /// `path` (解析するディレクトリからの相対、`/` 区切り) を指すパス・名前があるか。走査で見つけた
    /// シンボリックリンクが `path` かその祖先のディレクトリを指すなら、リンクを通るパスも調べる。
    fn names(&self, root: &Path, path: &str) -> bool {
        if !has_single_name(&root.join(path)) {
            return true;
        }
        let mut candidates: Vec<Vec<String>> =
            vec![path.split('/').map(str::to_ascii_lowercase).collect()];
        if !self.links.is_empty()
            && let Ok(real) = root.join(path).canonicalize()
        {
            candidates.extend(self.aliases(&real));
        }
        candidates.iter().any(|candidate| {
            candidate.last().is_some_and(|name| {
                self.names.contains(name)
                    || self.paths.get(name).is_some_and(|paths| {
                        paths.iter().any(|path| trailing_match(path, candidate))
                    })
            })
        })
    }
}

/// 未登録なら `role` で、`Data` で登録済みなら `Code` に上げて、走査の待ちに足す。
fn enqueue(
    roles: &mut HashMap<PathBuf, Role>,
    pending: &mut Vec<(PathBuf, Role)>,
    path: PathBuf,
    role: Role,
) {
    if roles.get(&path).is_none_or(|previous| role > *previous) {
        roles.insert(path.clone(), role);
        pending.push((path, role));
    }
}

/// `root` の下のファイルとシンボリックリンク。隠しファイルと、依存のソースと Cargo の出力の置き場所
/// (`target`・`vendor`・`node_modules`) は見ない。コンパイラは無視するファイルの設定 (`.gitignore`・
/// `.ignore` など) と関係なくソースを読むので、それは当てない。index の写しが書き出さなかった要素
/// (シンボリックリンク・サブモジュール) があるときや、写しの記録を読めないときは、中身や指す先を
/// 読めないので `None`。走査できなければ `None`。
fn walk(root: &Path) -> Option<SourceTree> {
    if !crate::git_support::tree_view(root)
        .omitted()
        .is_some_and(<[_]>::is_empty)
    {
        return None;
    }
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .parents(false)
        .filter_entry(|entry| {
            entry.depth() == 0
                || (entry.file_name() != ".git"
                    && !(entry.file_type().is_some_and(|kind| kind.is_dir())
                        && entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| DEPENDENCY_DIRS.contains(&name))))
        });
    let mut out = SourceTree::default();
    for entry in builder.build() {
        let entry = entry.ok()?;
        #[cfg(windows)]
        if entry.depth() > 0 {
            let short = windows_short_name(entry.path())?;
            if !short.eq_ignore_ascii_case(entry.file_name().to_str()?) {
                out.short_names.insert(short.to_ascii_lowercase());
            }
        }
        let link = entry.depth() > 0 && entry.path_is_symlink();
        if !(link || entry.file_type().is_some_and(|kind| kind.is_file())) {
            continue;
        }
        let relative = entry.path().strip_prefix(root).ok()?.to_path_buf();
        // ボリュームごとに Unicode の大文字小文字・正規化の規則が違う。
        if !relative.as_os_str().is_ascii()
            || relative
                .as_os_str()
                .as_encoded_bytes()
                .iter()
                .any(u8::is_ascii_control)
        {
            return None;
        }
        let components = relative
            .components()
            .map(|component| component.as_os_str().to_str().map(str::to_ascii_lowercase))
            .collect::<Option<Vec<String>>>()?;
        out.files.push(Walked {
            path: entry.into_path(),
            components,
            link,
        });
    }
    Some(out)
}

/// 8.3 の別名はボリュームが割り当てる。長い名前から短い名前を推測しない。
#[cfg(windows)]
fn windows_short_name(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buffer = vec![0; wide.len()];
    loop {
        let capacity = u32::try_from(buffer.len()).ok()?;
        // wide は NUL 終端、出力先は capacity 個の UTF-16 符号単位を書き込める。
        let used = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), capacity) };
        if used == 0 {
            return None;
        }
        if used < capacity {
            let name = String::from_utf16(&buffer[..used as usize]).ok()?;
            return Some(Path::new(&name).file_name()?.to_str()?.to_owned());
        }
        if used == capacity {
            return None;
        }
        buffer.resize(used as usize, 0);
    }
}

/// 別名のハードリンクを通した読み取りは、文字列リテラルとのパス比較で除けない。
fn has_single_name(path: &Path) -> bool {
    #[cfg(unix)]
    let links = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).map(|metadata| metadata.nlink() == 1)
    };
    #[cfg(windows)]
    let links = {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        std::fs::File::open(path).and_then(|file| {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // ファイルのハンドルと書き込み先は呼び出しが終わるまで有効。
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(info.nNumberOfLinks == 1)
        })
    };
    #[cfg(not(any(unix, windows)))]
    let links: std::io::Result<bool> = Ok(false);
    links.unwrap_or_else(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// `path` の `root` からの相対の要素 (小文字)。`root` の外なら `None`。
fn lowercase_components(root: &Path, path: &Path) -> Option<Vec<String>> {
    path.strip_prefix(root)
        .ok()?
        .components()
        .map(|component| component.as_os_str().to_str().map(str::to_ascii_lowercase))
        .collect()
}

/// マニフェスト `path` を読む。ターゲット (`lib.path`、`bin`・`test`・`example`・`bench` の `path`) と
/// ビルドスクリプト (`package.build`。無いか `true` なら `build.rs`) を走査の起点にし、ビルドスクリプトと
/// proc macro のライブラリのルート (`lib.path`、無ければ `src/lib.rs`) を実行されるファイルとして返す。
/// `root` の外は除く。読めなければ `None`。構文解析できないマニフェストは Cargo も読めないので、何も
/// 返さない。
fn manifest(root: &Path, path: &Path) -> Option<Manifest> {
    fn path_of(target: &toml::Value) -> Option<&str> {
        target.get("path").and_then(toml::Value::as_str)
    }
    let text = crate::engine::bounded_read::read_input_text_file(path)?;
    let Ok(table) = text.parse::<toml::Table>() else {
        return Some(Manifest::default());
    };
    let Some(package) = table.get("package").or_else(|| table.get("project")) else {
        return Some(Manifest::default());
    };
    let base = path.parent()?;
    let resolve = |relative: &str| -> Option<PathBuf> {
        let mut resolved = PathBuf::new();
        for component in base.join(relative).components() {
            match component {
                std::path::Component::ParentDir => {
                    resolved.pop();
                }
                std::path::Component::CurDir => {}
                other => resolved.push(other),
            }
        }
        resolved.starts_with(root).then_some(resolved)
    };
    let lib = table.get("lib");
    let mut targets: Vec<&str> = lib.and_then(path_of).into_iter().collect();
    for kind in ["bin", "test", "example", "bench"] {
        if let Some(entries) = table.get(kind).and_then(toml::Value::as_array) {
            targets.extend(entries.iter().filter_map(path_of));
        }
    }
    let build: Vec<&str> = match package.get("build") {
        None | Some(toml::Value::Boolean(true)) if base.join("build.rs").try_exists().ok()? => {
            vec!["build.rs"]
        }
        Some(toml::Value::String(script)) => vec![script.as_str()],
        Some(toml::Value::Array(scripts)) => {
            scripts.iter().filter_map(toml::Value::as_str).collect()
        }
        _ => Vec::new(),
    };
    let proc_macro = lib.is_some_and(|lib| {
        ["proc-macro", "proc_macro"].iter().any(|key| {
            lib.get(*key)
                .is_some_and(|value| value.as_bool() != Some(false))
        }) || ["crate-type", "crate_type"].iter().any(|key| {
            lib.get(*key).is_some_and(|types| {
                types.as_array().is_none_or(|types| {
                    types
                        .iter()
                        .any(|kind| kind.as_str().is_none_or(|kind| kind == "proc-macro"))
                })
            })
        })
    });
    let mut executed: Vec<&str> = build.clone();
    if proc_macro {
        executed.push(lib.and_then(path_of).unwrap_or("src/lib.rs"));
    }
    let library = if lib.is_some() || base.join("src/lib.rs").try_exists().ok()? {
        resolve(lib.and_then(path_of).unwrap_or("src/lib.rs"))
    } else {
        None
    };
    Some(Manifest {
        library,
        targets: targets
            .into_iter()
            .chain(build)
            .filter_map(&resolve)
            .collect(),
        executed: executed.into_iter().filter_map(&resolve).collect(),
    })
}

/// 1 MiB 以下のソースを読み、名前 (`known`) を含めば構文解析してリテラルと `#[macro_use]` の付いた
/// `extern crate` を集める。読めないファイルは `None`。
fn scan_source(
    path: &Path,
    role: Role,
    finder: &aho_corasick::AhoCorasick,
    known: &[String],
    changed_names: &HashSet<String>,
) -> Option<Found> {
    let source = crate::engine::bounded_read::read_file_limited(
        path,
        crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES as u64,
    )?;
    let decoded = memchr::memchr(b'\\', &source)
        .is_some()
        .then(|| crate::engine::refs::decode_rust_string_escapes(&source));
    let named = finder.is_match(&source) || decoded.as_ref().is_some_and(|d| finder.is_match(d));
    let words_present = memchr::memmem::find(&source, b"macro_use").is_some()
        || memchr::memmem::find(&source, b"path").is_some()
        || memchr::memchr3(b'/', b'\\', b':', &source).is_some()
        || memchr::memmem::find(&source, b"..").is_some();
    if !named
        && !words_present
        && source.is_ascii()
        && decoded.as_ref().is_none_or(|d| d.is_ascii())
    {
        return Some(Found::default());
    }
    let parse_literals = |bytes: &[u8]| {
        let tree =
            crate::engine::parser::parse_source(bytes, crate::language::LangId::Rust).ok()?;
        (!tree.root_node().has_error()).then(|| literals(tree.root_node(), bytes, changed_names))
    };
    if let Some(found) = parse_literals(&source) {
        return Some(found);
    }
    // include! の入力は項目列に限らない。例えば ui.rs は、式としてはフィールド参照である。
    let expression = [b"const _: () = (\n".as_slice(), &source, b"\n);"].concat();
    if let Some(found) = parse_literals(&expression) {
        return Some(found);
    }
    Some(match role {
        Role::Code => words(&source, finder, known, None),
        Role::Fragment => {
            let tokens = [b"tokens! {\n".as_slice(), &source, b"\n}"].concat();
            parse_literals(&tokens).unwrap_or_default()
        }
        Role::Data => Found::default(),
    })
}

/// マクロの引数は、展開でコードとして取り込まれうる。マクロ名だけで入力の用途を決めない。
fn literals(root: Node<'_>, source: &[u8], changed_names: &HashSet<String>) -> Found {
    use crate::engine::tree_walk::{Children, any_node};

    let mut found = Found::default();
    let mut pending = vec![(root, Role::Data, false)];
    while let Some((node, role, inherited_const)) = pending.pop() {
        // 定数式は関数ポインタの引数型を別名や型推論を経て観測できる。
        if !changed_names.is_empty()
            && node.kind() == "array_type"
            && node
                .child_by_field_name("length")
                .is_some_and(|n| n.kind() != "integer_literal")
        {
            found.reads_binding = true;
        }
        // 戻り値位置の impl Trait の具体型は、変更していない関数の本体からも変わる。
        if node.kind() == "function_item"
            && node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
                .is_some_and(|s| {
                    changed_names.contains(&s.trim_start_matches("r#").to_ascii_lowercase())
                })
            && node
                .child_by_field_name("return_type")
                .is_some_and(|ty| any_node(ty, Children::Named, |n| n.kind() == "abstract_type"))
        {
            found.reads_binding = true;
        }
        let const_child = match node.kind() {
            "const_item" | "static_item" | "const_parameter" | "enum_variant" => {
                node.child_by_field_name("value")
            }
            "array_type" | "array_expression" => node.child_by_field_name("length"),
            "function_item" if is_const_function(node) => node.child_by_field_name("body"),
            _ => None,
        };
        let path_attribute = node.kind() == "attribute"
            && node
                .named_child(0)
                .and_then(|name| name.utf8_text(source).ok())
                .is_some_and(|name| name.strip_prefix("r#").unwrap_or(name) == "path");
        found.module_path |= path_attribute;
        let mut cursor = node.walk();
        // 直前の外側属性に `macro_use` があるか (次の項目に掛かる)。
        let mut attributed = false;
        let mut previous_path = false;
        let mut previous_hash = false;
        for child in node.children(&mut cursor) {
            if !changed_names.is_empty()
                && node.kind() == "type_arguments"
                && child.kind() == "block"
            {
                found.reads_binding = true;
            }
            let in_const = inherited_const
                || node.kind() == "const_block"
                || const_child == Some(child)
                || (node.kind() == "type_arguments" && child.kind() == "block");
            if let Some(doc) = child.child_by_field_name("doc")
                && let Ok(value) = doc.utf8_text(source)
            {
                found.literals.extend(
                    path_components(&fold_literal(value.trim_end_matches(['\n', '\r'])))
                        .into_iter()
                        .map(|path| (path, Role::Fragment)),
                );
            }
            if in_const
                && child.kind() == "identifier"
                && let Ok(name) = child.utf8_text(source)
                && changed_names.contains(&name.trim_start_matches("r#").to_ascii_lowercase())
            {
                found.reads_binding = true;
            }
            if child.is_extra() {
                continue;
            }
            if node.kind() == "token_tree" {
                found.module_path |= previous_path && child.kind() == "=";
                if previous_hash && child.kind() == "token_tree" {
                    found.module_path |= child
                        .utf8_text(source)
                        .is_ok_and(|s| s.starts_with('[') && s.contains('$'));
                }
                previous_hash = child.kind() == "#";
                previous_path = child.kind() == "identifier"
                    && child
                        .utf8_text(source)
                        .is_ok_and(|s| matches!(s, "path" | "r#path"));
            }
            match child.kind() {
                "attribute_item" => {
                    attributed |= child
                        .utf8_text(source)
                        .is_ok_and(|text| text.contains("macro_use"));
                }
                "extern_crate_declaration" if attributed => found.macro_use = true,
                kind if child.is_named() && kind != "attribute_item" => attributed = false,
                _ => {}
            }
            if matches!(child.kind(), "string_literal" | "raw_string_literal") {
                let usage = if path_attribute { Role::Code } else { role };
                if let Ok(text) = child.utf8_text(source) {
                    let value = decoded_literal(text, child.kind() == "raw_string_literal");
                    let parts = || value.split(['/', '\\']);
                    if value.starts_with(['/', '\\'])
                        || value.as_bytes().get(1) == Some(&b':')
                        || parts().any(|part| part == "..")
                    {
                        let last = parts()
                            .rev()
                            .find(|p| !p.is_empty() && *p != ".")
                            .unwrap_or("");
                        if !last.is_empty() {
                            found.external_directory_names.push(if last == ".." {
                                String::new()
                            } else {
                                last.to_owned()
                            });
                        }
                    }
                    found.literals.extend(
                        path_components(&value)
                            .into_iter()
                            .map(|path| (path, usage)),
                    );
                }
            } else if child.child_count() > 0 {
                let child_role = if child.kind() == "token_tree" {
                    Role::Fragment
                } else {
                    role
                };
                pending.push((child, child_role, in_const));
            }
        }
    }
    found
}

/// 1 MiB を超えるソースを 1 つずつ読み、字面の名前を数える ([`words`])。入力の上限を超える・読め
/// なければ `None`。
fn scan_large(
    path: &Path,
    role: Role,
    finder: &aho_corasick::AhoCorasick,
    known: &[String],
    changed_names: &HashSet<String>,
) -> Option<Found> {
    let source = crate::engine::bounded_read::read_input_file(path)?;
    let binary_names = (matches!(role, Role::Data | Role::Fragment)
        && source.len() > crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES
        && std::str::from_utf8(&source).is_err())
    .then_some(changed_names);
    Some(words(&source, finder, known, binary_names))
}

fn ascii_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// エスケープの範囲内にある名前は、復号で別の文字に置き換わる。ASCII 識別子の並びごとに確認する。
fn outside_escape(source: &[u8], at: usize, cached: &mut (std::ops::Range<usize>, bool)) -> bool {
    if !cached.0.contains(&at) {
        let start = source[..at]
            .iter()
            .rposition(|&b| !ascii_identifier_byte(b))
            .map_or(0, |pos| pos + 1);
        let end = source[at..]
            .iter()
            .position(|&b| !ascii_identifier_byte(b))
            .map_or(source.len(), |pos| at + pos);
        let prefix = &source[..start];
        *cached = (
            start..end,
            !prefix.ends_with(br"\") && !prefix.ends_with(br"\u{"),
        );
    }
    cached.1
}

/// 構文解析できない・大きすぎるソースについて、名前・属性の候補をエスケープを解いた字面でも調べる。
fn words(
    source: &[u8],
    finder: &aho_corasick::AhoCorasick,
    known: &[String],
    binary_names: Option<&HashSet<String>>,
) -> Found {
    let decoded = memchr::memchr(b'\\', source)
        .is_some()
        .then(|| crate::engine::refs::decode_rust_string_escapes(source));
    let mut patterns = HashSet::new();
    // 原文の全出現がエスケープの外にあれば、それらは復号後にも必ず残る。
    // 出現数の増加は、復号によって別の位置に同名の出現が生じたことを示す。
    let mut counts: HashMap<usize, [usize; 2]> = HashMap::new();
    let mut strict = HashSet::new();
    let mut cached = (0..0, false);
    for (side, text) in std::iter::once(source)
        .chain(decoded.as_deref())
        .enumerate()
    {
        for hit in finder.find_overlapping_iter(text) {
            let id = hit.pattern().as_usize();
            patterns.insert(id);
            if !binary_names.is_some_and(|names| names.contains(&known[id])) {
                continue;
            }
            let neighbors = [
                hit.start().checked_sub(1).and_then(|pos| text.get(pos)),
                text.get(hit.end()),
            ];
            let embedded = known[id].bytes().all(ascii_identifier_byte)
                && neighbors.iter().flatten().all(|b| b.is_ascii())
                && neighbors
                    .iter()
                    .flatten()
                    .any(|&&b| ascii_identifier_byte(b));
            if !embedded
                || (side == 0
                    && decoded.is_some()
                    && !outside_escape(text, hit.start(), &mut cached))
            {
                strict.insert(id);
            }
            counts.entry(id).or_default()[side] += 1;
        }
        if !text.is_ascii() {
            if let Ok(text) = std::str::from_utf8(text) {
                let folded = fold_literal(text);
                for hit in finder.find_overlapping_iter(folded.as_bytes()) {
                    let id = hit.pattern().as_usize();
                    patterns.insert(id);
                    strict.insert(id);
                }
            } else if binary_names.is_some() {
                folded_binary_names(text, finder, |id| {
                    patterns.insert(id);
                    strict.insert(id);
                });
            }
        }
    }
    let contains = |word: &str| memchr::memmem::find(source, word.as_bytes()).is_some();
    let has_markers = |text: &[u8]| {
        memchr::memmem::find(text, b"macro_use").is_some()
            || (memchr::memmem::find(text, b"path").is_some()
                && memchr::memchr(b'#', text).is_some())
    };
    let embedded_names = if counts.is_empty()
        || has_markers(source)
        || decoded.as_deref().is_some_and(has_markers)
    {
        HashSet::new()
    } else {
        counts
            .into_iter()
            .filter(|(id, [raw, copy])| {
                !strict.contains(id) && *raw > 0 && (decoded.is_none() || raw == copy)
            })
            .map(|(id, _)| known[id].clone())
            .collect()
    };
    Found {
        embedded_names,
        literals: Vec::new(),
        names: patterns.into_iter().map(|at| known[at].clone()).collect(),
        macro_use: contains("macro_use"),
        module_path: contains("path") && contains("#"),
        reads_binding: false,
        external_directory_names: Vec::new(),
    }
}

/// 非 UTF-8 のバイト列でも、有効な区間にある Unicode の別表記から名前が生じ得る。
/// 名前の最長幅だけ前後の ASCII を含め、十分に離れた ASCII の列は正規化しない。
fn folded_binary_names(
    bytes: &[u8],
    finder: &aho_corasick::AhoCorasick,
    mut record: impl FnMut(usize),
) {
    let margin = finder.max_pattern_len().max(1);
    let mut check = |text: &str| {
        let folded = fold_literal(text);
        if !finder.is_match(folded.as_bytes()) {
            return;
        }
        // 両隣も ASCII の ASCII 一致は正規化後にも残る。その出現数を超えたものだけが疑わしい。
        let mut ordinary: HashMap<usize, usize> = HashMap::new();
        let bytes = text.as_bytes();
        for hit in finder.find_overlapping_iter(bytes) {
            let left = hit.start().checked_sub(1).and_then(|at| bytes.get(at));
            if left.is_none_or(u8::is_ascii)
                && bytes.get(hit.end()).is_none_or(u8::is_ascii)
                && bytes[hit.start()..hit.end()].is_ascii()
            {
                *ordinary.entry(hit.pattern().as_usize()).or_default() += 1;
            }
        }
        for hit in finder.find_overlapping_iter(folded.as_bytes()) {
            let id = hit.pattern().as_usize();
            if let Some(count) = ordinary.get_mut(&id)
                && *count > 0
            {
                *count -= 1;
            } else {
                record(id);
            }
        }
    };
    for chunk in bytes.utf8_chunks() {
        let text = chunk.valid();
        if text.is_ascii() {
            continue;
        }
        let mut window: Option<std::ops::Range<usize>> = None;
        for (pos, byte) in text.bytes().enumerate() {
            if byte.is_ascii() {
                continue;
            }
            let start = pos.saturating_sub(margin);
            let end = pos.saturating_add(margin + 1).min(text.len());
            if let Some(range) = &mut window {
                if start <= range.end {
                    range.end = end;
                    continue;
                }
                check(&text[range.clone()]);
            }
            window = Some(start..end);
        }
        if let Some(range) = window {
            check(&text[range]);
        }
    }
}

/// 実ファイル名は ASCII に限定しているが、リテラル側には Kelvin 記号などの別表記がありうる。
fn fold_literal(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfkc()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// 文字列リテラル (`raw` でなければエスケープを解いた値) のパスの、親を指しうる要素 (`..` など、`.`・
/// 空白だけの要素) より後ろの要素を、小文字にそろえて末尾から並べたもの。Windows の開き方にそろえ、
/// `\` も区切りとみなし、要素の末尾の `.`・空白は落とす (`ui.rs.` も `ui.rs` を開く)。`:` を含む
/// パスは、全体のほかに `:` の前後 (ドライブ `C:ui.rs`・代替データストリーム `ui.rs::$DATA`) も
/// それぞれパスとして返す。
fn decoded_literal(literal: &str, raw: bool) -> String {
    let body = literal_body(literal).replace("\r\n", "\n");
    let decoded_path = if raw {
        body
    } else {
        String::from_utf8_lossy(&crate::engine::refs::decode_rust_string_escapes(
            body.as_bytes(),
        ))
        .into_owned()
    };
    fold_literal(&decoded_path)
}

fn path_components(decoded_path: &str) -> Vec<Vec<String>> {
    let path = decoded_path.replace('\\', "/");
    let components = |piece: &str| {
        let mut components = Vec::new();
        for component in piece.rsplit('/') {
            if component.chars().all(|c| matches!(c, '.' | ' ')) {
                if matches!(component, "" | ".") {
                    continue;
                }
                break;
            }
            components.push(component.trim_end_matches(['.', ' ']).to_owned());
        }
        components
    };
    // Unix では末尾の点・空白・バックスラッシュもファイル名の一部になる。
    let mut native = Vec::new();
    for part in decoded_path.rsplit('/') {
        match part {
            "" | "." => continue,
            ".." => break,
            _ => native.push(part.to_owned()),
        }
    }
    let mut paths = vec![native, components(&path)];
    if path.contains(':') {
        paths.extend(path.split(':').map(components));
    }
    paths.retain(|path| !path.is_empty());
    paths.dedup();
    paths
}

/// 末尾から並べた要素 `reversed` が、`components` の末尾と一致するか (短い方の長さだけ比べる)。
fn trailing_match(reversed: &[String], components: &[String]) -> bool {
    reversed
        .iter()
        .zip(components.iter().rev())
        .all(|(left, right)| left == right)
}

/// 文字列リテラルの字面から、接頭辞 (`b`・`c`・`r`)・`#`・引用符を外した中身。
fn literal_body(literal: &str) -> &str {
    let literal = literal.trim_start_matches(['b', 'c', 'r']);
    let hashes = literal.len() - literal.trim_start_matches('#').len();
    let literal = &literal[hashes..];
    let literal = literal.strip_prefix('"').unwrap_or(literal);
    let literal = &literal[..literal.len().saturating_sub(hashes)];
    literal.strip_suffix('"').unwrap_or(literal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    fn literal_paths(text: &str, raw: bool) -> Vec<Vec<String>> {
        path_components(&decoded_literal(text, raw))
    }

    fn skeletons(old: &str, new: &str) -> (Option<Vec<String>>, Option<Vec<String>>) {
        skeletons_with(old, new, true)
    }

    fn skeletons_with(
        old: &str,
        new: &str,
        builtin_test: bool,
    ) -> (Option<Vec<String>>, Option<Vec<String>>) {
        let old_tree = parser::parse_source(old.as_bytes(), LangId::Rust).unwrap();
        let new_tree = parser::parse_source(new.as_bytes(), LangId::Rust).unwrap();
        (
            skeleton(old_tree.root_node(), old.as_bytes(), builtin_test, false),
            skeleton(new_tree.root_node(), new.as_bytes(), builtin_test, false),
        )
    }

    const OLD_FN: &str = "pub fn run(x: u32) -> u32 {\n    x\n}\n";
    const NEW_FN: &str =
        "pub fn run(x: u32, verbose: bool) -> u32 {\n    let _ = verbose;\n    x\n}\n";

    #[test]
    fn existing_module_keeps_its_free_function_bindings() {
        let bindings = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            skeleton(tree.root_node(), source.as_bytes(), true, true).unwrap()
        };
        let before = "mod spare { pub fn run() {} } fn other() {}";
        assert_eq!(
            bindings(before),
            bindings("fn other() {} mod spare { pub fn run(_: u8) {} }")
        );
        for after in [
            "mod spare {} pub fn run(_: u8) {} fn other() {}",
            "mod spare { fn run() {} } fn other() {}",
            "mod spare { #[cfg(test)] pub fn run() {} } fn other() {}",
        ] {
            assert_ne!(bindings(before), bindings(after), "{after}");
        }
    }

    #[test]
    fn a_change_to_the_leading_bom_can_change_rust_columns() {
        let tail = " pub const N: usize = crate::width();";
        let old = format!("\u{feff}pub fn run(_ignored: u8) {{ let _ = \"\"; }}{tail}");
        let new = format!("pub fn run(_: u8, _: u8) {{ let _ = \"雪\"; }}{tail}");
        let (before, after) = skeletons(&old, &new);
        assert!(before.is_some() && after.is_some() && before != after);
        let (before, after) = skeletons(
            "\u{feff}pub fn run(_: u8) {}\npub const N: usize = crate::width();",
            "\u{feff}pub fn run(_: u8, _: u8) {}\npub const N: usize = crate::width();",
        );
        assert!(before.is_some() && before == after);
    }

    /// 自由関数の引数・本体の通常の式と文の変更、自由関数の追加・削除・移動は、骨組みを変えない。
    /// 変わらない同名のメソッド・バリアント・定数・`use`・`mod`・関数の中のマクロがあっても同じ。
    /// 改行 (CRLF) の違いも同じ。
    #[test]
    fn free_function_changes_keep_the_skeleton() {
        for same in [
            "",
            "pub struct Cleanup;\nimpl Cleanup {\n    fn run(&self) {\n        let _ = 1;\n    }\n}\n",
            "pub enum Mode {\n    run(u32),\n}\n",
            "pub mod legacy {\n    pub const r#run: u32 = 7;\n}\n",
            "use other::run as other_run;\n",
            "#[derive(Debug)]\npub struct Row;\n",
            "#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn t() {\n        assert_eq!(run(1), 1);\n    }\n}\n",
            "fn helper() -> u32 {\n    println!(\"{}\",\n        1);\n    1\n}\n",
            "fn lines(line: u32, column: u32) -> bool {\n    line != column\n}\n",
        ] {
            let (old, new) = (format!("{OLD_FN}{same}"), format!("{NEW_FN}{same}"));
            for new in [new.clone(), new.replace('\n', "\r\n")] {
                let (old, new) = skeletons(&old, &new);
                assert!(old.is_some() && old == new, "{same}");
            }
        }
        for (old, new) in [
            // 自由関数の追加・削除・並べ替え、`mod` の中の自由関数、組み込みの属性の付いた関数
            (OLD_FN.to_owned(), format!("{NEW_FN}pub fn added() {{}}\n")),
            (
                format!("pub fn removed() {{}}\n{OLD_FN}"),
                NEW_FN.to_owned(),
            ),
            (
                format!("fn a() {{}}\n{OLD_FN}"),
                format!("{NEW_FN}fn a() {{}}\n"),
            ),
            (
                format!("pub mod inner {{\n    {OLD_FN}}}\n"),
                format!("pub mod inner {{\n    {NEW_FN}}}\n"),
            ),
            (
                format!("#[inline]\n{OLD_FN}"),
                format!("#[inline]\n{NEW_FN}"),
            ),
            // テストの関数 (`#[test]` を差し替える `use` が無い)、テストのモジュールの中のテスト
            (
                format!("{OLD_FN}#[test]\nfn check() {{\n    let _ = 1;\n}}\n"),
                format!("{NEW_FN}#[test]\nfn check() {{\n    let _ = 2;\n}}\n"),
            ),
            (
                format!(
                    "{OLD_FN}#[cfg(test)]\nmod tests {{\n    use super::*;\n\n    #[test]\n    fn check() {{\n        let _ = run(1);\n    }}\n}}\n"
                ),
                format!(
                    "{NEW_FN}#[cfg(test)]\nmod tests {{\n    use super::*;\n\n    #[test]\n    fn check() {{\n        let _ = run(1, true);\n    }}\n}}\n"
                ),
            ),
            // 属性マクロの付かない項目の doc コメント
            (
                format!("{OLD_FN}/// 古い説明\npub struct Row;\n"),
                format!("{NEW_FN}/// 新しい説明\npub struct Row;\n"),
            ),
            // 項目を含まないブロックの境界、関数の中のコメントと文の doc コメント、項目を含まない
            // match の腕の属性、項目を含むブロックの外の文
            (
                format!(
                    "{OLD_FN}fn scoped() {{\n    {{\n        let a = 1;\n    }}\n    let b = 2;\n}}\n"
                ),
                format!(
                    "{NEW_FN}fn scoped() {{\n    {{\n        let a = 1;\n        let b = 2;\n    }}\n}}\n"
                ),
            ),
            (
                format!(
                    "{OLD_FN}fn noted() {{\n    // 古いメモ\n    /// 古い説明\n    let _ = 1;\n}}\n"
                ),
                format!(
                    "{NEW_FN}fn noted() {{\n    // 新しいメモ\n    /// 新しい説明\n    let _ = 1;\n}}\n"
                ),
            ),
            (
                format!(
                    "{OLD_FN}fn arms(x: u8) -> u8 {{\n    match x {{\n        #[cfg(all())]\n        0 => 1,\n        _ => 2,\n    }}\n}}\n"
                ),
                format!(
                    "{NEW_FN}fn arms(x: u8) -> u8 {{\n    match x {{\n        #[cfg(any())]\n        0 => 1,\n        _ => 2,\n    }}\n}}\n"
                ),
            ),
            (
                format!(
                    "{OLD_FN}fn local() {{\n    {{\n        struct Inner;\n        let _ = Inner;\n    }}\n    let x = 1;\n}}\n"
                ),
                format!(
                    "{NEW_FN}fn local() {{\n    {{\n        struct Inner;\n        let _ = Inner;\n        let y = 2;\n    }}\n    let x = 3;\n}}\n"
                ),
            ),
        ] {
            let (old_skeleton, new_skeleton) = skeletons(&old, &new);
            assert!(
                old_skeleton.is_some() && old_skeleton == new_skeleton,
                "{old} -> {new}"
            );
        }
    }

    /// 自由関数でない宣言、自由関数の中 (引数の型・本体) の項目やマクロ、それを有効にする関数の属性、
    /// `use`・マクロ・属性と出現順を変えると、骨組みが変わる。
    #[test]
    fn other_changes_change_the_skeleton() {
        for (old_part, new_part) in [
            // メソッドの変更・削除・入れ替え、trait の既定のメソッド、`impl` の追加
            (
                "pub struct Task;\nimpl Task {\n    pub fn run(&self, x: u32) {}\n}\n",
                "pub struct Task;\nimpl Task {\n    pub fn run(&self, x: u32, y: bool) {}\n}\n",
            ),
            (
                "pub struct Task;\nimpl Task {\n    pub fn run(&self) {}\n}\n",
                "pub struct Task;\nimpl Task {}\n",
            ),
            (
                "pub struct A;\npub struct B;\nimpl A { pub fn run(&self, _: u32) {} }\nimpl B { pub fn run(&self, _: bool) {} }\n",
                "pub struct A;\npub struct B;\nimpl A { pub fn run(&self, _: bool) {} }\nimpl B { pub fn run(&self, _: u32) {} }\n",
            ),
            (
                "pub(crate) trait Job {\n    fn run(&self) {}\n}\n",
                "pub(crate) trait Job {\n    fn run(&self, _: u8) {}\n}\n",
            ),
            (
                "pub struct Task;\n",
                "pub struct Task;\nimpl Job for Task {}\n",
            ),
            // フィールドの型の入れ替え、バリアント、定数、型別名、derive
            (
                "pub struct A { pub run: u8 }\npub struct B { pub run: bool }\n",
                "pub struct A { pub run: bool }\npub struct B { pub run: u8 }\n",
            ),
            (
                "pub enum Mode {\n    run(u32),\n}\n",
                "pub enum Mode {\n    run(u32, u32),\n}\n",
            ),
            ("pub const r#run: u32 = 7;\n", "pub const r#run: u64 = 7;\n"),
            (
                "pub struct A;\npub struct B;\ntype Owner = A;\n",
                "pub struct A;\npub struct B;\ntype Owner = B;\n",
            ),
            ("#[derive(Clone)]\npub struct Task;\n", "pub struct Task;\n"),
            // `use`・glob・マクロの呼び出しと定義 (順序を含む)・`mod` の属性
            ("", "pub use other::run as legacy_run;\n"),
            ("use crate::a::*;\n", "use crate::b::*;\n"),
            ("make!(1);\n", "make!(2);\n"),
            (
                "macro_rules! install { () => {} }\ninstall!();\nmacro_rules! install { () => { struct X; } }\n",
                "macro_rules! install { () => {} }\nmacro_rules! install { () => { struct X; } }\ninstall!();\n",
            ),
            ("mod m {}\n", "#[cfg(test)]\nmod m {}\n"),
            (
                "mod m {\n    pub struct S;\n}\nmod n {}\n",
                "mod m {}\nmod n {\n    pub struct S;\n}\n",
            ),
            // 自由関数の中の項目・マクロ (標準のマクロも、引数に項目を書ける)
            (
                "fn check() {\n    assert!({\n        impl Task { pub fn run(&self, _: u8) {} }\n        true\n    });\n}\n",
                "fn check() {\n    assert!({\n        impl Task { pub fn run(&self, _: bool) {} }\n        true\n    });\n}\n",
            ),
            (
                "fn outer() {\n    install!(u32);\n}\n",
                "fn outer() {\n    install!(bool);\n}\n",
            ),
            ("fn outer() {}\n", "fn outer() {\n    fn run() {}\n}\n"),
            // 標準のマクロの引数の変更も保守側に数える (引数に項目を書け、名前の差し替えも確かめない)
            (
                "#[test]\nfn check() {\n    assert_eq!(1, 1);\n}\n",
                "#[test]\nfn check() {\n    assert_eq!(1, 2);\n}\n",
            ),
            // 関数の中の `cfg` の掛かる範囲 (ブロックの境界の移動、match の腕・フィールドの初期化子の
            // 属性は腕・初期化子の全体に掛かる)
            (
                "fn install() {\n    #[cfg(any())]\n    {\n    }\n    impl crate::Task { pub fn run(&self, _: u8) {} }\n}\n",
                "fn install() {\n    #[cfg(any())]\n    {\n        impl crate::Task { pub fn run(&self, _: u8) {} }\n    }\n}\n",
            ),
            (
                "fn install() {\n    match 0 {\n        #[cfg(all())]\n        0 => { impl crate::Task { pub fn run(&self, _: u8) {} } }\n        _ => {}\n    }\n}\n",
                "fn install() {\n    match 0 {\n        #[cfg(any())]\n        0 => { impl crate::Task { pub fn run(&self, _: u8) {} } }\n        _ => {}\n    }\n}\n",
            ),
            (
                "fn build() -> Spec {\n    Spec {\n        #[cfg(all())]\n        width: { impl crate::Task { pub fn run(&self, _: u8) {} } 0 },\n    }\n}\n",
                "fn build() -> Spec {\n    Spec {\n        #[cfg(any())]\n        width: { impl crate::Task { pub fn run(&self, _: u8) {} } 0 },\n    }\n}\n",
            ),
            // 項目を含むブロックの境界 (`macro_rules!` の字句のスコープ)
            (
                "macro_rules! methods {\n    () => { impl crate::Task { pub fn run(&self, _: u8) {} } }\n}\nfn install() {\n    {\n        macro_rules! methods {\n            () => { impl crate::Task { pub fn run(&self, _: bool) {} } }\n        }\n    }\n    methods!();\n}\n",
                "macro_rules! methods {\n    () => { impl crate::Task { pub fn run(&self, _: u8) {} } }\n}\nfn install() {\n    {\n        macro_rules! methods {\n            () => { impl crate::Task { pub fn run(&self, _: bool) {} } }\n        }\n        methods!();\n    }\n}\n",
            ),
            // 属性マクロが受け取る入力: `mod` の中の関数、doc コメント (関数の中の項目も)、差し替えた
            // `#[test]` (別名・`r#test`・glob・`use` を生成しうるモジュールの直下のマクロ)
            (
                "#[local_macros::methods]\nmod spec {\n    fn narrow() {}\n}\n",
                "#[local_macros::methods]\nmod spec {\n    fn wide() {}\n}\n",
            ),
            (
                "/// narrow\n#[local_macros::methods]\nstruct Spec;\n",
                "/// wide\n#[local_macros::methods]\nstruct Spec;\n",
            ),
            (
                "fn install() {\n    #[local_macros::methods]\n    /// narrow\n    struct Spec;\n}\n",
                "fn install() {\n    #[local_macros::methods]\n    /// wide\n    struct Spec;\n}\n",
            ),
            (
                "use local_macros::methods as test;\n#[test]\nfn narrow() {}\n",
                "use local_macros::methods as test;\n#[test]\nfn wide() {}\n",
            ),
            (
                "use local_macros::methods as r#test;\n#[test]\nfn narrow() {}\n",
                "use local_macros::methods as r#test;\n#[test]\nfn wide() {}\n",
            ),
            (
                "use local_macros::*;\n#[test]\nfn narrow() {}\n",
                "use local_macros::*;\n#[test]\nfn wide() {}\n",
            ),
            (
                "bring!();\n#[test]\nfn narrow() {}\n",
                "bring!();\n#[test]\nfn wide() {}\n",
            ),
            (
                "mod checks {\n    bring!();\n    #[test]\n    fn narrow() {}\n}\n",
                "mod checks {\n    bring!();\n    #[test]\n    fn wide() {}\n}\n",
            ),
            // 内側の `#![cfg]` を含む関数は字面ごと比べる (match の本体の腕に読まれるものは match の
            // 全体 (被検査式も) に、関数の本体のものは関数の全体 (引数の型の中の項目も) に、`while` の
            // 本体のものは条件も含む `while` の全体に掛かる)
            (
                "pub fn spin() {\n    while { impl Task { pub fn run(&self) {} } false } {\n        #![cfg(all())]\n    }\n}\n",
                "pub fn spin() {\n    while { impl Task { pub fn run(&self) {} } false } {\n        #![cfg(any())]\n    }\n}\n",
            ),
            (
                "pub fn pick() {\n    match 0 {\n        #![cfg(all())]\n        0 => (),\n        _ => { impl Task { pub fn run(&self) {} } }\n    }\n}\n",
                "pub fn pick() {\n    match 0 {\n        #![cfg(any())]\n        0 => (),\n        _ => { impl Task { pub fn run(&self) {} } }\n    }\n}\n",
            ),
            (
                "pub fn pick() {\n    match { impl Task { pub fn run(&self) {} } 0 } {\n        #![cfg(all())]\n        _ => (),\n    }\n}\n",
                "pub fn pick() {\n    match { impl Task { pub fn run(&self) {} } 0 } {\n        #![cfg(any())]\n        _ => (),\n    }\n}\n",
            ),
            (
                "pub fn setup(_: [(); { impl Task { pub fn run(&self) {} } 0 }]) {\n    #![cfg(all())]\n}\n",
                "pub fn setup(_: [(); { impl Task { pub fn run(&self) {} } 0 }]) {\n    #![cfg(any())]\n}\n",
            ),
            // 引数の型の定数式の中の項目、中の項目を有効にする関数の `cfg`
            (
                "pub fn setup(_: [(); { methods!(u32); 0 }]) {}\n",
                "pub fn setup(_: [(); { methods!(bool); 0 }]) {}\n",
            ),
            (
                "#[cfg(all())]\nfn install() {\n    methods!(u32);\n}\n",
                "#[cfg(any())]\nfn install() {\n    methods!(u32);\n}\n",
            ),
        ] {
            let (old, new) = skeletons(
                &format!("{OLD_FN}{old_part}"),
                &format!("{NEW_FN}{new_part}"),
            );
            assert!(old.is_some() && new.is_some(), "{old_part} -> {new_part}");
            assert_ne!(old, new, "{old_part} -> {new_part}");
        }
        // 組み込みでない属性の付いた関数は自由関数とみなさない (属性マクロが書き換えうる)。
        let (old, new) = skeletons(
            &format!("#[tracing::instrument]\n{OLD_FN}"),
            &format!("#[tracing::instrument]\n{NEW_FN}"),
        );
        assert!(old.is_some() && new.is_some());
        assert_ne!(old, new);
        // 解析エラーのある木は比べない。
        let (old, new) = skeletons(OLD_FN, &format!("{NEW_FN}fn broken( {{\n"));
        assert!(old.is_some() && new.is_none());
        // `line!`・`column!` を呼ぶファイルも比べない (自由関数の変更で行がずれると展開が変わる)。
        for source in [
            "pub struct Task;\nimpl Task {\n    pub fn run(&self) -> [u8; line!() as usize] {\n        [0; line!() as usize]\n    }\n}\n",
            "fn here() {\n    eprintln!(\"{}\", core::column!());\n}\n",
            "macro_rules! here {\n    () => { r#line!() };\n}\n",
            "fn here() -> u32 {\n    line /* 位置 */ !()\n}\n",
            "macro_rules! width { ($p:ident) => { $p!() as usize } }\npub type A = [u8; width!(line)];\n",
            "use core::line as here;\npub type A = [u8; here!() as usize];\n",
            "pub type B = [u8; core::panic::Location::caller().line() as usize];\n",
        ] {
            let (old, new) = skeletons(&format!("{OLD_FN}{source}"), &format!("{NEW_FN}{source}"));
            assert!(old.is_none() && new.is_none(), "{source}");
        }
    }

    /// `#[test]` の付いた関数の変更は、組み込みの属性とみなす比較でだけ骨組みを変えない。関数の中の
    /// マクロの呼び出しは、`#[test]` を差し替えうるモジュールの直下のマクロに数えない。
    #[test]
    fn builtin_test_is_compared_both_ways() {
        let old =
            format!("{OLD_FN}#[test]\nfn check() {{\n    bring!();\n    let _ = run(1);\n}}\n");
        let new = format!(
            "{NEW_FN}#[test]\nfn check() {{\n    bring!();\n    let _ = run(1, true);\n}}\n"
        );
        let (old_builtin, new_builtin) = skeletons_with(&old, &new, true);
        assert!(old_builtin.is_some() && old_builtin == new_builtin);
        let (old_opaque, new_opaque) = skeletons_with(&old, &new, false);
        assert!(old_opaque.is_some() && new_opaque.is_some());
        assert_ne!(old_opaque, new_opaque);
    }

    /// 入れ子の `mod` は明示のスタックでたどる (深い入れ子でも呼び出しのスタックを使わない)。
    #[test]
    fn deep_modules_are_walked_iteratively() {
        let depth = 2_000;
        let source = format!(
            "{}pub struct S;\n{}",
            "mod m {\n".repeat(depth),
            "}\n".repeat(depth)
        );
        let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        let skeleton = skeleton(tree.root_node(), source.as_bytes(), true, false).unwrap();
        assert_eq!(skeleton.len(), depth * 2 + 1);
    }

    #[test]
    fn ordinary_target_source_requires_a_plain_package_target() {
        let files = std::collections::HashMap::from([
            ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
            ("app/Cargo.toml", "[package]\nname = \"app\"\n"),
            (
                "tool/Cargo.toml",
                "[package]\nname = \"tool\"\nbuild = \"build.rs\"\n",
            ),
            (
                "tool/build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n}\n",
            ),
            ("share/Cargo.toml", "[package]\nname = \"share\"\n"),
            (
                "share/build.rs",
                "#[path = \"src/switch.rs\"]\nmod switch;\nfn main() {}\n",
            ),
            (
                "macros/Cargo.toml",
                "[package]\nname = \"macros\"\n\n[lib]\nproc-macro = true\n",
            ),
            (
                "quoted/Cargo.toml",
                "[package]\nname = \"quoted\"\n\n[lib]\n'proc-macro' = true\n",
            ),
            (
                "dotted/Cargo.toml",
                "lib.proc-macro = true\n\n[package]\nname = \"dotted\"\n",
            ),
            (
                "inline/Cargo.toml",
                "lib = { proc-macro = true }\n\n[package]\nname = \"inline\"\n",
            ),
            (
                "gen/Cargo.toml",
                "[package]\nname = \"gen\"\n'build' = \"src/generate.rs\"\n",
            ),
            (
                "multi/Cargo.toml",
                "[package]\nname = \"multi\"\nbuild = [\"gen.rs\", \"src/gen.rs\"]\n",
            ),
            // 別の表の `build = false` は、パッケージのビルドスクリプトを止めない。
            (
                "meta/Cargo.toml",
                "[package]\nname = \"meta\"\nbuild = \"build.rs\"\n\n[package.metadata.example]\nbuild = false\n",
            ),
            (
                "meta/build.rs",
                "fn main() {\n    if !include_str!(\"src/ui.rs\").contains(\"verbose\") {\n        println!(\"cargo:rustc-cfg=narrow\");\n    }\n}\n",
            ),
            (
                "custom/Cargo.toml",
                "[package]\nname = \"custom\"\nbuild = \"tools/gen.rs\"\n",
            ),
            (
                "custom/tools/gen.rs",
                "fn main() {\n    let _ = include!(\"../src/x.rs\");\n}\n",
            ),
            (
                "clean/Cargo.toml",
                "[package]\nname = \"clean\"\nbuild = './tools/gen.rs'\n\n[dependencies]\nrebuild = \"1\"\nproc-macro-hack = \"0.5\"\n",
            ),
            (
                "clean/tools/gen.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=tools/gen.rs\");\n}\n",
            ),
            (
                "syntax/Cargo.toml",
                "[package]\nname = \"syntax\"\n\n[dependencies]\nproc-macro2 = \"1\"\n",
            ),
            // TOML のエスケープを解いた値で読む (`src/gen.rs`・`proc-macro`)。
            (
                "escaped/Cargo.toml",
                "[package]\nname = \"escaped\"\nbuild = \"sr\\u0063/gen.rs\"\n",
            ),
            (
                "escaped_key/Cargo.toml",
                "[package]\nname = \"escaped_key\"\n\n[lib]\n\"proc\\u002dmacro\" = true\n",
            ),
            (
                "typed/Cargo.toml",
                "[package]\nname = \"typed\"\n\n[lib]\ncrate-type = [\"proc-macro\"]\n",
            ),
            // `build = false` なら `build.rs` は動かない。
            (
                "nobuild/Cargo.toml",
                "[package]\nname = \"nobuild\"\nbuild = false\n",
            ),
            (
                "nobuild/build.rs",
                "fn main() {\n    let _ = include!(\"src/x.rs\");\n}\n",
            ),
            ("broken/Cargo.toml", "[package\nname = \"broken\"\n"),
            ("legacy/Cargo.toml", "[project]\nname = \"legacy\"\n"),
        ]);
        let read = |path: &str| files.get(path).map(|text| text.as_bytes().to_vec());
        for (path, ordinary) in [
            ("app/src/ui.rs", true),
            ("app/src/bin/tool.rs", true),
            ("app/tests/flow.rs", true),
            ("app/examples/demo.rs", true),
            ("app/benches/speed.rs", true),
            ("tool/src/lib.rs", true),
            ("clean/src/lib.rs", true),
            ("syntax/src/lib.rs", true),
            ("nobuild/src/lib.rs", true),
            ("app/build.rs", false),
            ("app/build/helpers.rs", false),
            ("app/src/ui.inc", false),
            ("app/README.md", false),
            ("share/src/switch.rs", false),
            ("macros/src/lib.rs", false),
            ("quoted/src/lib.rs", false),
            ("dotted/src/lib.rs", false),
            ("inline/src/lib.rs", false),
            ("gen/src/lib.rs", false),
            ("multi/src/lib.rs", false),
            ("meta/src/ui.rs", false),
            ("custom/src/lib.rs", false),
            ("escaped/src/lib.rs", false),
            ("escaped_key/src/lib.rs", false),
            ("typed/src/lib.rs", false),
            ("broken/src/lib.rs", false),
            ("legacy/src/lib.rs", false),
            ("loose/main.rs", false),
            ("app/src/../build.rs", false),
            ("app\\src\\ui.rs", false),
        ] {
            assert_eq!(ordinary_target_source(path, &read), ordinary, "{path}");
        }
    }

    #[test]
    fn literal_paths_are_compared_by_trailing_components() {
        let target = ["app", "src", "ui.rs"].map(str::to_owned);
        for (literal, names) in [
            ("\"ui.rs\"", true),
            ("\"src/ui.rs\"", true),
            ("b\"./src//ui.rs\"", true),
            ("r#\"C:\\repo\\app\\src\\ui.rs\"#", true),
            ("\"src\\\\ui.rs\"", true),
            ("br##\"../x/../src/ui.rs\"##", true),
            ("c\"/repo/app/src/UI.rs\"", true),
            // エスケープを解いた値、Windows の開き方 (要素の末尾の `.`・空白、ドライブからの相対パス)
            ("\"src/\\x75i.rs\"", true),
            ("\"src/u\\\n    i.rs\"", true),
            ("\"src/ui.rs. \"", true),
            ("\"C:ui.rs\"", true),
            ("r\"src/\\x75i.rs\"", false),
            ("\"lib/ui.rs\"", false),
            ("\"src/ui.rs.bak\"", false),
            ("\"ui\"", false),
            ("\"..\"", false),
            ("\"\"", false),
        ] {
            let raw = literal.trim_start_matches(['b', 'c']).starts_with('r');
            assert_eq!(
                literal_paths(literal, raw)
                    .iter()
                    .any(|path| trailing_match(path, &target)),
                names,
                "{literal}"
            );
        }
    }

    /// `files` を置いた木を走査して、`app/src/ui.rs` を変えた差分の読み手の索引を作る。
    fn reader_index(
        files: &[(&str, &str)],
        builtin_test: bool,
    ) -> (tempfile::TempDir, Option<ReaderIndex>) {
        let root = tempfile::tempdir().unwrap();
        for (path, text) in [
            ("app/Cargo.toml", "[package]\nname = \"app\"\n"),
            ("app/src/ui.rs", "pub fn run() {}\n"),
            (
                "app/src/caller.rs",
                "pub fn invoke(task: &Task) {\n    task.run();\n}\n",
            ),
            (
                "app/src/lib.rs",
                "// src/ui.rs を読む\nmod caller;\nmod ui;\nconst OTHER: &str = \"other/ui.rs\";\n",
            ),
        ]
        .into_iter()
        .chain(files.iter().copied())
        {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let index = ReaderIndex::scan(root.path(), &["app/src/ui.rs".to_owned()], builtin_test);
        (root, index)
    }

    /// 解析するソースの文字列リテラル (マクロの引数・属性の値・`include!` と `#[path]` も・生の文字列・
    /// エスケープを解いた値) が変更したファイルのパスを書いていれば、規則を使わない。`include!` が読む
    /// `.inc`・Cargo のターゲットの `.inc`・Rust として読める、ほかのリテラルが指すファイル・構文解析
    /// できないソース・大きなソースの字面も見る。コメント・識別子・別のディレクトリのパス・Rust として
    /// 読めない文書・依存のソースと Cargo の出力は数えない。
    #[test]
    fn reader_index_rejects_sources_naming_changed_files() {
        let (_root, index) = reader_index(&[], false);
        assert!(index.is_some());
        let limit = crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES;
        for (fragment, safe) in [
            ("4usize", true),
            ("include_bytes!(\"../ui.rs\").len()", false),
        ] {
            let body = format!("pub const N: usize = {fragment};");
            assert_eq!(
                reader_index(
                    &[
                        (
                            "app/src/config.rs",
                            "#[path=\".spec\"] mod config { pub mod extent; }"
                        ),
                        ("app/src/.spec/extent.rs", &body),
                    ],
                    false
                )
                .1
                .is_some(),
                safe
            );
        }
        let reader = (
            "app/src/reader.rs",
            "const N: usize = include!(\".extent.inc\");",
        );
        for (fragment, safe) in [("4usize", true), ("include_bytes!(\"ui.rs\").len()", false)] {
            assert_eq!(
                reader_index(&[reader, ("app/src/.extent.inc", fragment)], false)
                    .1
                    .is_some(),
                safe
            );
        }
        let mut large = String::from("// src/\\x75i.rs");
        large.push_str(&" ".repeat(limit - large.len()));
        assert!(
            reader_index(&[("app/src/large.rs", &large)], false)
                .1
                .is_some()
        );
        large.push('\n');
        for files in [
            &[(
                "app/src/reader.rs",
                "local_macros::methods_from!(\"src/ui.rs\");\n",
            )][..],
            &[(
                "app/build.rs",
                "fn main() {\n    let _ = include_str!(r\"..\\app\\SRC\\UI.RS\");\n}\n",
            )],
            &[(
                "tool/src/main.rs",
                "#[path = \"../../app/src/ui.rs\"]\nmod ui;\nfn main() {}\n",
            )],
            &[(
                "app/src/escaped.rs",
                "const PATH: &str = \"src/\\x75i.rs\";\n",
            )],
            &[("app/src/broken.rs", "fn broken( { ui.rs\n")],
            &[
                ("app/src/methods.rs", "include!(\"methods.inc\");\n"),
                (
                    "app/src/methods.inc",
                    "impl Task {\n    pub fn size(&self) -> usize {\n        include_bytes!(\"ui.rs\").len()\n    }\n}\n",
                ),
            ],
            // `include!` が取り込む式の断片は単独では構文解析できないので、字面に含む名前を数える。
            &[
                (
                    "app/src/sized.rs",
                    "pub fn size() -> usize {\n    include!(\"size.inc\")\n}\n",
                ),
                ("app/src/size.inc", "include_bytes!(\"ui.rs\").len() + 0\n"),
            ],
            &[
                (
                    "drv/Cargo.toml",
                    "[package]\nname = \"drv\"\n\n[lib]\npath = \"driver.inc\"\n",
                ),
                (
                    "drv/driver.inc",
                    "rewriter::from_source!(\"../app/src/ui.rs\");\n",
                ),
            ],
            &[
                ("app/src/load.rs", "rewriter::load!(\"rules.txt\");\n"),
                (
                    "app/src/rules.txt",
                    "rewriter::from_source!(\"src/ui.rs\");\n",
                ),
            ],
            &[("app/src/large.rs", large.as_str())],
            &[
                (
                    "app/src/reader.rs",
                    "macro_rules! size { () => { include!(\"size.inc\") } }\n",
                ),
                ("app/src/size.inc", "include_bytes!(\"ui.rs\").len() + 0\n"),
            ],
            &[
                (
                    "app/src/reader.rs",
                    "macro_rules! size { ($p:literal) => { include!($p) } }\nconst N: usize = size!(\"size.inc\");\n",
                ),
                ("app/src/size.inc", "include_bytes!(\"ui.rs\").len() + 0\n"),
            ],
            &[(
                "driver/Cargo.toml",
                "[package]\nname = \"driver\"\nbuild = \"../app/src/ui.rs\"\n",
            )],
            &[(
                "driver/Cargo.toml",
                "[package]\nname = \"driver\"\n[lib]\nproc-macro = true\npath = \"../app/src/ui.rs\"\n",
            )],
        ] {
            let (_root, index) = reader_index(files, false);
            assert!(index.is_none(), "{files:?}");
        }
        for files in [
            // Rust として読めない文書は、リテラルが指しても中のパスを数えない。
            &[
                (
                    "app/src/docs.rs",
                    "const DOCUMENT: &str = \"../README.md\";\n",
                ),
                (
                    "app/README.md",
                    "# app\n\n`src/ui.rs` を \"ui.rs\" で読む。\n",
                ),
            ][..],
            &[(
                "vendor/dep/src/lib.rs",
                "include!(\"../../../app/src/ui.rs\");\n",
            )],
            &[(
                "target/debug/build/out/gen.rs",
                "include!(\"/repo/app/src/ui.rs\");\n",
            )],
        ] {
            let (_root, index) = reader_index(files, false);
            assert!(index.is_some(), "{files:?}");
        }
    }

    /// 参照ファイルを指すパスがあれば、そのファイルの参照だけを下げない。`#[macro_use]` の付いた
    /// `extern crate` は、`#[test]` を組み込みの属性とみなしたときだけ規則を止める。
    #[test]
    fn reader_index_answers_for_each_reference_file() {
        let (root, index) = reader_index(
            &[(
                "app/src/loader.rs",
                "rewriter::from_source!(\"src/caller.rs\");\n",
            )],
            false,
        );
        let index = index.unwrap();
        assert!(index.names(root.path(), "app/src/caller.rs"));
        assert!(!index.names(root.path(), "app/src/lib.rs"));
        let macro_use = [(
            "app/src/main.rs",
            "#[macro_use]\nextern crate local_macros;\nfn main() {}\n",
        )];
        assert!(reader_index(&macro_use, false).1.is_some());
        assert!(reader_index(&macro_use, true).1.is_none());
    }

    #[test]
    fn compiler_binding_only_accepts_embedded_names_in_large_binary_input() {
        let (root, _) = reader_index(
            &[("app/src/reader.rs", "const A: &[u8] = read!(\"asset\");")],
            false,
        );
        let root = root.path();
        let path = root.join("app/src/asset");
        let caller = "app/src/caller.rs";
        std::fs::write(root.join("app/src/known.rs"), "fn check() {}").unwrap();
        let readers = || {
            SourceReaders::new(
                vec!["app/src/ui.rs".into()],
                false,
                &["run".into(), "work".into()],
            )
        };
        let limit = crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES;
        let write = |prefix: &[u8], fill: u8| {
            let mut bytes = Vec::from(prefix);
            bytes.resize(limit + 1, fill);
            std::fs::write(&path, bytes).unwrap();
        };
        for (prefix, allowed) in [
            (&b"prUned\0"[..], true),
            (" pruned café ".as_bytes(), true),
            (" pruned rｕn ".as_bytes(), false),
            (" prunK ".as_bytes(), false),
            (&br"\x41 pruned "[..], true),
            (&b"run_\0"[..], true),
            (&b"preRUN\0"[..], true),
            (&b"RUN\0"[..], false),
            (&b"prun\xff\0"[..], false),
            (&b"\xffrunx\0"[..], false),
            (&b"pruned run\0"[..], false),
            (&br"pruned \x72un "[..], false),
            (&br"pruned p\u{72}uned "[..], false),
            (&br"\runway "[..], false),
            (&b"pruned prework \0"[..], false),
            (&br"pruned \x75i.rs "[..], false),
            (&br"pruned \x23 \x70ath "[..], false),
            (&br"pruned \x6dacro_use "[..], false),
        ] {
            write(prefix, 0xff);
            let index = readers();
            assert!(!index.allows(root, caller), "{prefix:?}");
            assert_eq!(
                index.allows_with_compiler_binding(root, caller, "run"),
                allowed,
                "{prefix:?}"
            );
            assert!(
                !index.allows_with_compiler_binding(root, caller, "work"),
                "{prefix:?}"
            );
        }

        for prefix in [" pruned Known.rs ".as_bytes(), br" pruned \u{212a}nown.rs "] {
            write(prefix, 0xff);
            let index = readers();
            assert!(!index.allows_with_compiler_binding(root, "app/src/known.rs", "run"));
            assert!(index.allows_with_compiler_binding(root, caller, "run"));
        }

        write(b"pruned ", b' ');
        assert!(!readers().allows_with_compiler_binding(root, caller, "run"));

        // 参照先が Code にもなる場合や、変更名がファイル名でもある場合は区別できない。
        write(b"pruned ", 0xff);
        std::fs::write(
            root.join("app/src/reader.rs"),
            "#[path=\"asset\"] mod asset;",
        )
        .unwrap();
        assert!(!readers().allows_with_compiler_binding(root, caller, "run"));
        std::fs::write(root.join("app/src/reader.rs"), "const A: &str = \"asset\";").unwrap();
        std::fs::write(root.join("app/src/run"), "").unwrap();
        assert!(!readers().allows_with_compiler_binding(root, caller, "run"));
    }

    #[test]
    fn compiler_binding_reuses_the_scan_and_checks_each_reader() {
        let (root, _) = reader_index(
            &[("app/src/reader.rs", "const A: &str = \"asset\";")],
            false,
        );
        let root = root.path();
        let mut bytes = vec![0xff; crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES + 1];
        let prefix = b" pruned caller.rs ";
        bytes[..prefix.len()].copy_from_slice(prefix);
        std::fs::write(root.join("app/src/asset"), bytes).unwrap();
        let readers = SourceReaders::new(vec!["app/src/ui.rs".into()], false, &["run".into()]);
        assert!(!readers.allows(root, "app/src/lib.rs"));
        // 旧新で位置を確かめた名前でも、参照ファイルを読める場合や別のハードリンク名があれば保守側。
        assert!(!readers.allows_with_compiler_binding(root, "app/src/caller.rs", "run"));
        std::fs::write(root.join("app/src/asset"), "ui.rs").unwrap();
        assert!(readers.allows_with_compiler_binding(root, "app/src/lib.rs", "run"));
        std::fs::hard_link(root.join("app/src/lib.rs"), root.join("linked")).unwrap();
        assert!(!readers.allows_with_compiler_binding(root, "app/src/lib.rs", "run"));
    }

    /// 読み手の判定は、最初の照会で走査した索引を使い回す。
    #[test]
    fn source_readers_scan_once() {
        let (root, _) = reader_index(&[], false);
        let readers = SourceReaders::new(vec!["app/src/ui.rs".to_owned()], false, &[]);
        assert!(readers.allows(root.path(), "app/src/caller.rs"));
        std::fs::write(
            root.path().join("app/src/loader.rs"),
            "rewriter::from_source!(\"src/caller.rs\");\n",
        )
        .unwrap();
        assert!(readers.allows(root.path(), "app/src/caller.rs"));
        let fresh = SourceReaders::new(vec!["app/src/ui.rs".to_owned()], false, &[]);
        assert!(!fresh.allows(root.path(), "app/src/caller.rs"));
        assert!(fresh.allows(root.path(), "app/src/lib.rs"));
    }

    #[test]
    fn const_call_location_can_change_an_unchanged_method_signature() {
        let method = "impl Task { fn run(&self) -> [u8; crate::width()] { loop {} } }\n";
        let (old, shifted) = skeletons(&format!("{OLD_FN}{method}"), &format!("{NEW_FN}{method}"));
        assert!(old.is_some() && shifted.is_some());
        assert_ne!(old, shifted);
        let (old, same_location) =
            skeletons(&format!("{method}{OLD_FN}"), &format!("{method}{NEW_FN}"));
        assert_eq!(old, same_location);
        let before = format!("fn f() {{ let _ = \"é\"; }} {method}");
        let after = before.replace('é', "aa");
        assert_eq!(before.len(), after.len());
        let (old, same_byte_column) = skeletons(&before, &after);
        assert_ne!(old, same_byte_column);
    }

    #[test]
    fn unverified_text_macro_can_include_an_expression() {
        let source = "macro_rules! items { ($i:item) => { $i }; }\nitems! { use core::include as include_str; }\nconst N: usize = include_str!(\"size.inc\");\n";
        for (target, allowed) in [("ui.rs", false), ("unused.rs", true)] {
            let fragment = format!("include_bytes!(\"{target}\").len() + 0\n");
            let (_, index) = reader_index(
                &[
                    ("app/src/reader.rs", source),
                    ("app/src/size.inc", &fragment),
                ],
                false,
            );
            assert_eq!(index.is_some(), allowed, "{target}");
        }
    }

    #[test]
    fn compile_time_uses_can_observe_a_rebound_function_item() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        let names = HashSet::from(["run".to_owned()]);
        for (value, allowed) in [("run", false), ("unrelated", true)] {
            let method = format!("const WIDTH: usize = size_of_val(&{value});");
            std::fs::write(src.join("method.rs"), method).unwrap();
            assert_eq!(
                ReaderIndex::scan_workspace(root.path(), &["app/src/ui.rs".into()], false, &names)
                    .is_some(),
                allowed
            );
        }
    }

    #[test]
    fn inferred_returns_and_computed_types_can_observe_a_changed_signature() {
        let names = HashSet::from(["run".to_owned()]);
        for (declaration, fixed) in [
            ("impl Task { fn run(&self) -> impl Copy { run(0) } }", false),
            ("impl Task { fn run(&self) -> u8 { run(0) } }", true),
            ("type Bytes = [u8; width(chosen)];", false),
            ("type Bytes = Store<{width(chosen)}>;", false),
            ("type Bytes = [u8; 4];", true),
        ] {
            let tree = parser::parse_source(declaration.as_bytes(), LangId::Rust).unwrap();
            assert_eq!(
                !literals(tree.root_node(), declaration.as_bytes(), &names).reads_binding,
                fixed,
                "{declaration}"
            );
        }
    }

    #[test]
    fn a_doc_comment_inside_a_macro_is_a_string_literal() {
        let (root, _) = reader_index(&[], false);
        let path = root.path().join("app/src/reader.rs");
        for (input, allowed) in [
            ("/**ui.rs*/", false),
            ("///ui.rs\n", false),
            ("/*ui.rs*/", true),
            ("/**other.rs*/", true),
        ] {
            std::fs::write(
                &path,
                format!("const N: usize = bytes!({input} struct Input;);"),
            )
            .unwrap();
            assert_eq!(
                ReaderIndex::scan(root.path(), &["app/src/ui.rs".into()], false).is_some(),
                allowed,
                "{input}"
            );
        }
        assert_eq!(
            literal_paths("r\"part\r\ntwo.inc\"", true),
            literal_paths("r\"part\ntwo.inc\"", true)
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn hard_link_to_a_changed_source_or_a_caller_prevents_downgrade() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        let changed = ["app/src/ui.rs".to_owned()];
        std::fs::write(src.join("caller.rs"), "fn caller() {}").unwrap();
        for file in ["caller.rs", "ui.rs"] {
            let alias = src.join("mirror.data");
            std::fs::copy(src.join(file), &alias).unwrap();
            let index = ReaderIndex::scan(root.path(), &changed, false).unwrap();
            assert!(!index.names(root.path(), "app/src/caller.rs"));
            std::fs::remove_file(&alias).unwrap();
            std::fs::hard_link(src.join(file), &alias).unwrap();
            let index = ReaderIndex::scan(root.path(), &changed, false);
            if file == "ui.rs" {
                assert!(index.is_none());
            } else {
                assert!(index.unwrap().names(root.path(), "app/src/caller.rs"));
            }
            std::fs::remove_file(&alias).unwrap();
        }
    }

    #[test]
    fn reader_cannot_rule_out_another_spelling_of_a_unicode_filename() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        let changed = ["app/src/ui.rs".into()];
        std::fs::write(
            src.join("reader.rs"),
            "const N: usize = include!(\"É.inc\");",
        )
        .unwrap();
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_some());
        std::fs::write(src.join("é.inc"), "include_bytes!(\"ui.rs\").len()").unwrap();
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_none());
        std::fs::remove_file(src.join("é.inc")).unwrap();
        std::fs::write(src.join("k.inc"), "include_bytes!(\"ui.rs\").len()").unwrap();
        std::fs::write(
            src.join("reader.rs"),
            "const N: usize = include!(\"K.inc\");",
        )
        .unwrap();
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn macro_input_named_by_a_volume_short_name_is_not_discarded() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        let fragment = src.join("very_long_input_fragment.inc");
        std::fs::write(&fragment, "include_bytes!(\"ui.rs\").len()").unwrap();
        let changed = ["app/src/ui.rs".into()];
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_some());
        let name = windows_short_name(&fragment).unwrap();
        std::fs::write(
            src.join("reader.rs"),
            format!("const N: usize = include!({name:?});"),
        )
        .unwrap();
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_none());
    }

    #[test]
    fn local_build_script_only_allows_test_method_evidence() {
        let caller = "other/tests/wire.rs";
        let (root, _) = reader_index(
            &[
                ("app/build.rs", "fn main() {}\n"),
                ("other/Cargo.toml", "[package]\nname='other'\n"),
                (caller, "fn send(x: Task) { x.run(); }\n"),
            ],
            false,
        );
        let root = root.path();
        let readers = || SourceReaders::new(vec!["app/src/ui.rs".into()], false, &["run".into()]);
        let proof = readers();
        assert!(proof.allows_test_method(root, caller));
        assert!(!proof.allows(root, caller));
        assert!(!proof.allows_with_compiler_binding(root, caller, "run"));
        std::fs::write(
            root.join("app/src/alias.rs"),
            "#[path=\"../../other/tests/wire.rs\"] mod wire;\n",
        )
        .unwrap();
        assert!(!readers().allows_test_method(root, caller));
    }

    #[test]
    fn build_time_targets_can_execute_another_packages_library() {
        let manifest = "[package]\nname='host'\n[build-dependencies]\napp={path='../app'}\n";
        let (root, _) = reader_index(&[("host/Cargo.toml", manifest)], false);
        let changed = ["app/src/ui.rs".to_owned()];
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_some());
        std::fs::write(
            root.path().join("host/build.rs"),
            "fn main() { app::wide(); }\n",
        )
        .unwrap();
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_none());
    }

    #[test]
    fn standalone_binary_source_can_be_a_build_script_module() {
        let (root, _) = reader_index(&[], false);
        let app = root.path().join("app/src");
        std::fs::remove_file(app.join("lib.rs")).unwrap();
        let driver = root.path().join("driver");
        std::fs::create_dir(&driver).unwrap();
        std::fs::write(
            driver.join("Cargo.toml"),
            "[package]\nname='driver'\nbuild='../app/src/entry.rs'\n",
        )
        .unwrap();
        for (source, allowed) in [
            ("fn main() {}\n", true),
            ("mod ui;\nfn main() { ui::run(); }\n", false),
        ] {
            std::fs::write(app.join("entry.rs"), source).unwrap();
            assert_eq!(
                ReaderIndex::scan(root.path(), &["app/src/ui.rs".to_owned()], false).is_some(),
                allowed
            );
        }
    }

    #[test]
    fn host_can_import_a_binary_module_through_an_intermediate_source() {
        let (root, _) = reader_index(&[], false);
        let app = root.path().join("app/src");
        std::fs::remove_file(app.join("lib.rs")).unwrap();
        std::fs::write(app.join("bridge.rs"), "mod ui;\n").unwrap();
        let host = root.path().join("host");
        std::fs::create_dir(&host).unwrap();
        std::fs::write(host.join("Cargo.toml"), "[package]\nname='host'\n").unwrap();
        for (build, allowed) in [
            ("fn main() {}\n", true),
            (
                "macro_rules! mount { ($a:ident, $d:literal) => { #[$a=$d] mod gate { pub mod ui; } } } mount!(path, \"../app/src\"); fn main() {}\n",
                false,
            ),
            (
                "#[path=\"../app/src/bridge.rs\"] mod bridge; fn main() {}\n",
                false,
            ),
            (
                "mod bridge { include!(\"../app/src/bridge.rs\"); } fn main() {}\n",
                false,
            ),
        ] {
            std::fs::write(host.join("build.rs"), build).unwrap();
            assert_eq!(
                ReaderIndex::scan(root.path(), &["app/src/ui.rs".into()], false).is_some(),
                allowed,
                "{build}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn crlf_in_a_raw_literal_can_select_a_filename_containing_lf() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        std::fs::write(
            src.join("reader.rs"),
            "const N: usize = include!(r\"part\r\ntwo.inc\");\r\n",
        )
        .unwrap();
        let changed = ["app/src/ui.rs".to_owned()];
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_some());
        std::fs::write(src.join("part\ntwo.inc"), "include_bytes!(\"ui.rs\").len()").unwrap();
        assert!(ReaderIndex::scan(root.path(), &changed, false).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn chained_links_and_native_filename_spellings_reach_readers() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        std::fs::create_dir(src.join("real")).unwrap();
        std::os::unix::fs::symlink("real", src.join("view")).unwrap();
        std::os::unix::fs::symlink("../ui.rs", src.join("real/alias.data")).unwrap();
        std::fs::write(
            src.join("size.inc."),
            "include_bytes!(\"ui.rs\").len() + 0\n",
        )
        .unwrap();
        for (literal, allowed) in [
            ("view/alias.data", false),
            ("size.inc.", false),
            ("size.inc", true),
        ] {
            std::fs::write(
                src.join("reader.rs"),
                format!("const N: usize = include!(\"{literal}\");\n"),
            )
            .unwrap();
            assert_eq!(
                ReaderIndex::scan(root.path(), &["app/src/ui.rs".to_owned()], false).is_some(),
                allowed,
                "{literal}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn intermediate_link_and_colon_filename_reach_included_expression() {
        let (root, _) = reader_index(&[], false);
        let src = root.path().join("app/src");
        std::fs::create_dir(src.join("fragments")).unwrap();
        std::fs::write(
            src.join("fragments/size:v1.inc"),
            "include_bytes!(\"ui.rs\").len() + 0\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("fragments", src.join("view")).unwrap();
        for (include, allowed) in [
            ("view/size:v1.inc", false),
            ("fragments/size:v1.inc", false),
            ("elsewhere/size:v1.inc", true),
        ] {
            std::fs::write(
                src.join("reader.rs"),
                format!("const N: usize = include!(\"{include}\");\n"),
            )
            .unwrap();
            let index = ReaderIndex::scan(root.path(), &["app/src/ui.rs".to_owned()], false);
            assert_eq!(index.is_some(), allowed, "{include}");
        }
    }

    /// シンボリックリンクが変更したファイル (またはその祖先のディレクトリ) を指せば、リンクを通るパスも
    /// 変更したファイルとして比べる。リンクを作れない環境 (権限の無い Windows など) では確かめない。
    #[test]
    fn links_to_changed_files_are_compared_as_aliases() {
        for (literal, rejected) in [
            ("alias.rs", true),
            ("view/ui.rs", true),
            ("other/ui.rs", false),
        ] {
            let (root, _) = reader_index(&[], false);
            let path = |relative: &str| root.path().join(relative);
            #[cfg(unix)]
            let linked = std::os::unix::fs::symlink("ui.rs", path("app/src/alias.rs"))
                .and_then(|()| std::os::unix::fs::symlink("src", path("app/view")));
            #[cfg(windows)]
            let linked = std::os::windows::fs::symlink_file("ui.rs", path("app/src/alias.rs"))
                .and_then(|()| std::os::windows::fs::symlink_dir("src", path("app/view")));
            if linked.is_err() {
                return;
            }
            std::fs::write(
                path("app/src/reader.rs"),
                format!("include!(\"{literal}\");\n"),
            )
            .unwrap();
            let index = ReaderIndex::scan(root.path(), &["app/src/ui.rs".to_owned()], false);
            assert_eq!(index.is_none(), rejected, "{literal}");
        }
    }
}
