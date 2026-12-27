use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use anyhow::Result;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Query, QueryCursor};

use crate::engine::query_cache::builtin_query;
use crate::engine::tree_walk::{Children, Walk, ancestors, walk_preorder};
use crate::language::LangId;
use crate::models::location::Range;
use crate::models::symbol::{Symbol, SymbolKind};

mod complexity;
mod containers;
mod cpp;
mod entrypoint;
mod exported;
pub(crate) mod file_scope;
mod framework;
mod go_test;
pub(crate) mod js_module_exports;
mod listed;
mod operator;
mod overrides;
mod python_decorator;
mod python_tests;
pub(crate) mod ruby_visibility;
mod rust_allow_dead;
mod scope;

pub use complexity::calculate_complexity;
pub use entrypoint::is_program_entrypoint;
pub use exported::{
    is_rust_declaration_restricted_pub, is_rust_declaration_unrestricted_pub, is_symbol_exported,
};
pub use framework::{
    is_java_flyway_migration_class, is_js_ts_angular_lifecycle_hook,
    is_js_ts_angular_provider_option_callback, is_js_ts_angular_runtime_entrypoint,
    is_js_ts_framework_dsl_callback, is_php_laravel_runtime_entrypoint, is_php_pseudo_enum_method,
    is_python_dynamic_protocol_method, php_declaration_has_runtime_attribute,
    php_doc_has_runtime_annotation, python_class_base_names,
};
pub(crate) use go_test::is_go_test_entrypoint;
pub(crate) use listed::cpp_special_name;

/// 特殊なメソッドの名前を calls と symbols でそろえる。
pub(crate) fn listed_method_name(path: &[Node<'_>], source: &[u8], lang: LangId) -> Option<String> {
    Some(listed::read(path, source, lang)?.name)
}

pub use operator::is_syntax_invoked_method;
pub use overrides::is_override_method;
pub(crate) use overrides::{JavaOverrideIndex, JavaOverrideProject, OverrideMethods};
pub use python_decorator::{PythonDecoratorImports, has_framework_entrypoint_decorator_python};
pub(crate) use python_tests::{
    ProjectModule, ProjectTests, PythonModuleFacts, PythonTestEntrypoints, is_io_protocol_name,
    is_runner_member_name, is_runner_name,
};
pub(crate) use rust_allow_dead::rust_has_allow_dead_marker;
pub use scope::is_local_scope_symbol;

pub(crate) use cpp::{
    collect_cpp_dead_liveness_aliases, is_cpp_forward_declaration, is_cpp_nested_function,
    is_trait_impl_method_rust,
};
pub(crate) use exported::{
    NamedExports, PythonModuleExportPolicy, collect_js_ts_named_export_surface_names,
    collect_rust_reexported_names, is_python_symbol_exported_with_policy,
    is_rust_trait_declared_method, is_symbol_exported_among, python_module_export_policy,
    rust_node_has_unrestricted_pub_visibility, visit_js_ts_export_clause_specifiers,
};

pub(crate) use containers::simple_type_name;
use containers::{DeclaredOwner, assign_enclosing_containers};
use cpp::{cpp_enclosing_function_definition, cpp_is_type_use, cpp_qualified_declarator_name};
use js_module_exports::{ExportedFunction, ModuleExports};

#[cfg(test)]
use exported::is_private_class_member_js_ts;
#[cfg(test)]
use overrides::contains_keyword;

/// `symbol_range` を tree-sitter の Point 範囲へ変換し、対応する最小の子孫ノードを返す。
/// symbols.rs 全域の symbol 判定 (スコープ/エクスポート/フレームワーク/言語別ヘルパー) が
/// 共通で使う汎用入口処理。
fn node_for_symbol_range<'a>(root: Node<'a>, symbol_range: &Range) -> Option<Node<'a>> {
    let start = tree_sitter::Point {
        row: symbol_range.start.line,
        column: symbol_range.start.column,
    };
    let end = tree_sitter::Point {
        row: symbol_range.end.line,
        column: symbol_range.end.column,
    };
    root.descendant_for_point_range(start, end)
}

pub(crate) fn is_java_type(kind: SymbolKind) -> bool {
    // interface.name は Trait として取り込まれる。
    matches!(
        kind,
        SymbolKind::Class | SymbolKind::Enum | SymbolKind::Trait | SymbolKind::Interface
    )
}

/// Java の型宣言は注釈と本体を除いて比べる。注釈の引数内の括弧や文字列は分割しない。
pub(crate) fn java_type_header(root: Node<'_>, source: &[u8], symbol: &Symbol) -> Option<String> {
    if !is_java_type(symbol.kind) {
        return None;
    }
    let decl = node_for_symbol_range(root, &symbol.range)?;
    let end = decl.child_by_field_name("body")?.start_byte();
    let offset = decl.start_byte();
    let header = std::str::from_utf8(source.get(offset..end)?).ok()?;
    let mut start = 0;
    let mut text = String::new();
    let _ = walk_preorder(decl, Children::Named, |node, _| {
        if node.start_byte() >= end {
            return ControlFlow::Break(());
        }
        if matches!(
            node.kind(),
            "annotation" | "marker_annotation" | "line_comment" | "block_comment"
        ) {
            text.push_str(&header[start..node.start_byte() - offset]);
            text.push(' ');
            start = node.end_byte() - offset;
            return ControlFlow::Continue(Walk::Skip);
        }
        ControlFlow::Continue(Walk::Descend)
    });
    text.push_str(&header[start..]);
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// `node` 自身から祖先方向へ走査し、`kinds` のいずれかの kind を持つ最初のノードを返す。
/// method_definition や class_declaration など「囲む特定種別ノード」を辿る用途。
fn enclosing_of_kind<'a>(node: Node<'a>, kinds: &[&str]) -> Option<Node<'a>> {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if kinds.contains(&n.kind()) {
            return Some(n);
        }
        cur = n.parent();
    }
    None
}

/// `method_definition` ノードの name フィールドを UTF-8 文字列として取り出す。
fn js_ts_method_name<'a>(method_node: Node, source: &'a [u8]) -> Option<&'a str> {
    method_node
        .child_by_field_name("name")?
        .utf8_text(source)
        .ok()
}

/// JS/TS: ノードが関数本体（親が関数系ノードの statement_block）かどうかを判定する。
fn is_js_function_body(node: Node) -> bool {
    if node.kind() != "statement_block" {
        return false;
    }
    node.parent().is_some_and(|p| {
        matches!(
            p.kind(),
            "function_declaration"
                | "function"
                | "function_expression"
                | "arrow_function"
                | "method_definition"
                | "generator_function_declaration"
                | "generator_function"
        )
    })
}

/// パース済み AST からシンボルを抽出する。
pub fn extract_symbols(root: Node<'_>, source: &[u8], lang_id: LangId) -> Result<Vec<Symbol>> {
    extract_builtin_symbols(root, source, lang_id, true)
}

/// `symbols` の一覧。死蔵の判定に使わない宣言も含める。
pub fn list_symbols(root: Node<'_>, source: &[u8], lang_id: LangId) -> Result<Vec<Symbol>> {
    let listed = listed::query(lang_id);
    let mut symbols = if listed.is_empty() {
        extract_symbols(root, source, lang_id)?
    } else {
        let query = builtin_query(lang_id, &format!("{}{listed}", symbol_query(lang_id)))?;
        let functions = exported_functions(root, source, lang_id);
        run_symbol_query(root, source, lang_id, &query, functions, true)
    };
    let bindings = file_scope::read(root, source, lang_id);
    if !bindings.is_empty() {
        // 既存の型別名や、匿名構造体に付いた typedef は既に一覧にある。
        let mut seen: std::collections::HashSet<_> = symbols
            .iter()
            .filter_map(|symbol| {
                let at = symbol.name_span?.start;
                Some((at.line, at.column))
            })
            .collect();
        for binding in bindings {
            let at = binding.name.start_position();
            if seen.insert((at.row, at.column)) {
                symbols.push(binding.symbol(source));
            }
        }
        symbols.sort_by_key(|symbol| (symbol.range.start.line, symbol.range.start.column));
    }
    Ok(symbols)
}

/// `extract_symbols` と同じシンボルを、循環的複雑度 (`complexity`) を計算せずに抽出する。
///
/// dead-code の候補抽出は名前・種別・シグネチャしか使わないのに、関数ごとの複雑度の計算
/// (本体全体の走査) が抽出時間の半分以上を占めていた。`complexity` 以外は同一。
pub(crate) fn extract_symbols_without_complexity(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
) -> Result<Vec<Symbol>> {
    extract_builtin_symbols(root, source, lang_id, false)
}

/// 宣言の名前を持つシンボル。[`extract_symbols_without_complexity`] から、公開の文に直に書いた関数
/// (`exports.f = function () {}`) を除く。
pub(crate) fn extract_declarations(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
) -> Result<Vec<Symbol>> {
    let query = symbol_query(lang_id);
    if query.is_empty() {
        return Ok(fallback_symbols(root, source));
    }
    let query = builtin_query(lang_id, query)?;
    Ok(run_symbol_query(
        root,
        source,
        lang_id,
        &query,
        Vec::new(),
        false,
    ))
}

fn exported_functions<'tree>(
    root: Node<'tree>,
    source: &[u8],
    lang_id: LangId,
) -> Vec<ExportedFunction<'tree>> {
    match lang_id {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            ModuleExports::collect(root, source).functions
        }
        _ => Vec::new(),
    }
}

fn extract_builtin_symbols(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
    with_complexity: bool,
) -> Result<Vec<Symbol>> {
    let query_src = symbol_query(lang_id);
    if query_src.is_empty() {
        return Ok(fallback_symbols(root, source));
    }
    let functions = exported_functions(root, source, lang_id);
    let query = builtin_query(lang_id, query_src)?;
    Ok(run_symbol_query(
        root,
        source,
        lang_id,
        &query,
        functions,
        with_complexity,
    ))
}

/// カスタム tree-sitter クエリでシンボルを抽出する (`symbols --query`)。
/// built-in クエリを置換する。capture 名は built-in と同じ語彙
/// (`function.name` / `class.name` 等 = `capture_name_to_kind` が解決できる名前) に
/// 限定し、不正なクエリ・未知 capture・有効 capture なしは `INVALID_REQUEST` を返す
/// (従来の silent no-op を廃止)。
pub fn extract_symbols_with_custom_query(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
    custom_query: &str,
) -> Result<Vec<Symbol>> {
    use crate::error::{AstroError, ErrorCode};

    let query = crate::engine::query_cache::cached_query(lang_id, custom_query).map_err(|e| {
        AstroError::new(
            ErrorCode::InvalidRequest,
            format!("invalid --query for {lang_id}: {e}"),
        )
    })?;
    let unknown: Vec<&str> = query
        .capture_names()
        .iter()
        .filter(|name| !is_supported_capture(lang_id, name))
        .copied()
        .collect();
    if !unknown.is_empty() {
        return Err(AstroError::new(
            ErrorCode::InvalidRequest,
            format!(
                "--query uses unsupported capture(s) {:?}; supported captures map to symbol kinds like function.name / class.name / method.name",
                unknown
            ),
        )
        .into());
    }
    if query.capture_names().is_empty() {
        return Err(AstroError::new(
            ErrorCode::InvalidRequest,
            "--query has no captures; add e.g. @function.name to select symbols",
        )
        .into());
    }
    Ok(run_symbol_query(
        root,
        source,
        lang_id,
        &query,
        Vec::new(),
        true,
    ))
}

/// symbol クエリ本体の実行 (built-in / custom 共通)。`functions` は、クエリのほかに足す関数で、位置の順に並ぶ。
/// `with_complexity` が false なら関数・メソッドの `complexity` を計算せず `None` にする。
fn run_symbol_query<'tree>(
    root: Node<'tree>,
    source: &[u8],
    lang_id: LangId,
    query: &Query,
    functions: Vec<ExportedFunction<'tree>>,
    with_complexity: bool,
) -> Vec<Symbol> {
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, root, source);
    let mut captures = Vec::new();
    let mut functions = functions.into_iter().peekable();
    while let Some(m) = matches.next() {
        for capture in m.captures() {
            let start = capture.node.start_byte();
            while let Some(function) = functions.next_if(|next| next.binding.start_byte() < start) {
                captures.push(Captured::from(function));
            }
            let name = query.capture_names()[capture.index as usize];
            if let Some(role) = CaptureRole::of(name) {
                captures.push(Captured {
                    node: capture.node,
                    role,
                });
            }
        }
    }

    captures.extend(functions.map(Captured::from));

    let declarations = read_declarations(root, source, lang_id, &captures);
    let mut symbols = Vec::new();
    let mut anonymous = Vec::new();
    let overloads = std::cell::OnceCell::new();
    for (Captured { node, role }, declaration) in captures.into_iter().zip(declarations) {
        let Some(declaration) = declaration else {
            continue;
        };
        if let Some(listed) = declaration.listed {
            let is_callable = listed.kind != SymbolKind::Module;
            symbols.push(Symbol {
                name: listed.name,
                kind: listed.kind,
                range: Range::from(declaration.range_node.range()),
                doc: declaration.doc,
                complexity: (with_complexity && is_callable)
                    .then(|| calculate_complexity(declaration.range_node, lang_id)),
                container: None,
                children: Vec::new(),
                name_range: None,
                name_span: Some(Range::from(listed.at.range())),
            });
            continue;
        }
        let mut owner = declaration.owner;
        let (node, kind) = match role {
            CaptureRole::Listed => continue,
            CaptureRole::Pattern => {
                push_destructured_binding_symbols(node, &declaration, source, &mut symbols);
                continue;
            }
            CaptureRole::CppQualified => match cpp_qualified_declarator_name(node) {
                Some((name, scope)) => {
                    if let Some(scope) = scope {
                        owner = DeclaredOwner::Named(scope);
                    }
                    (name, SymbolKind::Method)
                }
                None => continue,
            },
            CaptureRole::Name(kind) => (node, kind),
            CaptureRole::Exported(name, at) => {
                symbols.push(Symbol {
                    name,
                    kind: SymbolKind::Function,
                    range: Range::from(node.range()),
                    doc: declaration.doc,
                    complexity: with_complexity.then(|| calculate_complexity(node, lang_id)),
                    container: None,
                    children: Vec::new(),
                    name_range: None,
                    name_span: Some(Range::from(at.range())),
                });
                continue;
            }
        };
        let name = match (lang_id, kind) {
            (LangId::Javascript | LangId::Typescript | LangId::Tsx, SymbolKind::Method) => {
                js_member_name(node, source)
            }
            _ => node.utf8_text(source).unwrap_or(""),
        };
        // Rust の匿名定数は名前を導入しない。ほかの言語では `_` も識別子になり得る。
        if name.is_empty() || (lang_id == LangId::Rust && name == "_") {
            continue;
        }
        let range_node = declaration.range_node;
        let at = node.start_position();
        if range_node.kind() == "function_signature"
            && overloads
                .get_or_init(|| implemented_signatures(root, source, None))
                .contains(&(at.row, at.column))
        {
            continue;
        }
        let complexity = (with_complexity
            && matches!(kind, SymbolKind::Function | SymbolKind::Method))
        .then(|| calculate_complexity(range_node, lang_id));
        // Go のメソッドはトップレベルに並ぶので、範囲の包含関係ではなくレシーバから所属を決める。
        let container = if lang_id == LangId::Go && kind == SymbolKind::Method {
            go_receiver_type_name(range_node, source)
        } else if matches!(kind, SymbolKind::Function | SymbolKind::Method) {
            match owner {
                DeclaredOwner::Named(name) => simple_type_name(name, source),
                DeclaredOwner::Anonymous => {
                    anonymous.push(symbols.len());
                    None
                }
                DeclaredOwner::FromRange => None,
            }
        } else {
            None
        };
        symbols.push(Symbol {
            name: name.to_owned(),
            kind,
            range: Range::from(range_node.range()),
            doc: declaration.doc,
            complexity,
            container,
            children: Vec::new(),
            name_range: None,
            name_span: Some(Range::from(node.range())),
        });
    }

    assign_enclosing_containers(&mut symbols);
    // 無名クラスを越えて外側の型に所属させない。
    for index in anonymous {
        symbols[index].container = None;
    }
    symbols
}

/// メンバーを使うときの名前。`"quoted"() {}` と `["computed"]() {}` は、識別子として書ける名前なら引用符を除く。
fn js_member_name<'a>(name: Node<'_>, source: &'a [u8]) -> &'a str {
    let text = |node: Node<'_>| std::str::from_utf8(&source[node.byte_range()]).unwrap_or("");
    let written = match name.kind() {
        "computed_property_name" => name.named_child(0).unwrap_or(name),
        _ => name,
    };
    if written.kind() != "string" {
        return text(name);
    }
    let quoted = text(written);
    let content = quoted.get(1..quoted.len().saturating_sub(1)).unwrap_or("");
    let is_part = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    let is_name =
        content.chars().all(is_part) && !content.starts_with(|c: char| c.is_ascii_digit());
    if is_name && !content.is_empty() {
        return content;
    }
    text(name)
}

/// 同じブロックに実装が一つある TypeScript のオーバーロード宣言の名前の位置。
/// 同名でも別の名前空間や `declare module` にある宣言は残す。
pub(crate) fn implemented_signatures(
    root: Node<'_>,
    source: &[u8],
    only: Option<&str>,
) -> HashSet<(usize, usize)> {
    if root.has_error() {
        return HashSet::new();
    }
    let mut path = Vec::new();
    let mut bodies = HashMap::new();
    let mut signatures = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        path.truncate(depth);
        let parent = match path.last().map(Node::kind) {
            Some("export_statement") => depth.checked_sub(2),
            _ => depth.checked_sub(1),
        };
        path.push(node);
        if matches!(node.kind(), "function_signature" | "function_declaration")
            && let Some(scope) = parent.and_then(|index| path.get(index))
            && let Some(name) = node.child_by_field_name("name")
            && let Ok(text) = name.utf8_text(source)
            && only.is_none_or(|wanted| wanted == text)
        {
            let key = (scope.id(), text);
            if node.kind() == "function_signature" {
                let at = name.start_position();
                signatures.push((key, (at.row, at.column)));
            } else if node.child_by_field_name("body").is_some() {
                *bodies.entry(key).or_insert(0usize) += 1;
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    signatures
        .into_iter()
        .filter_map(|(key, at)| (bodies.get(&key) == Some(&1)).then_some(at))
        .collect()
}

/// 捕捉したノードの使い方。
enum CaptureRole<'tree> {
    Name(SymbolKind),
    /// 公開の文に直に書いた関数の、名前とその位置。捕捉したノードは、関数を入れる節。
    Exported(String, Node<'tree>),
    /// 分割代入のパターン全体。
    Pattern,
    /// C++ のクラス外定義の、修飾した名前全体。
    CppQualified,
    Listed,
}

impl CaptureRole<'_> {
    fn of(capture: &str) -> Option<Self> {
        match capture {
            DESTRUCTURING_PATTERN_CAPTURE => Some(Self::Pattern),
            CPP_QUALIFIED_DECLARATOR_CAPTURE => Some(Self::CppQualified),
            listed::CAPTURE => Some(Self::Listed),
            _ => capture_name_to_kind(capture).map(Self::Name),
        }
    }
}

struct Captured<'tree> {
    node: Node<'tree>,
    role: CaptureRole<'tree>,
}

impl<'tree> From<ExportedFunction<'tree>> for Captured<'tree> {
    fn from(function: ExportedFunction<'tree>) -> Self {
        Self {
            node: function.binding,
            role: CaptureRole::Exported(function.name, function.at),
        }
    }
}

/// 捕捉した名前の宣言。
struct SymbolDeclaration<'tree> {
    owner: DeclaredOwner<'tree>,
    range_node: Node<'tree>,
    /// 直前に続けて書いたコメント。
    doc: Option<String>,
    /// 捕捉したノードの綴りではない名前。
    listed: Option<listed::Listed<'tree>>,
}

/// 同じ親の子を前から順にたどるときの、いまの子の直前に続くコメント。
#[derive(Default)]
struct PrecedingComments<'tree> {
    comments: Vec<Node<'tree>>,
    /// 最後にたどった、名前付きの子。
    current: Option<Node<'tree>>,
}

impl<'tree> PrecedingComments<'tree> {
    fn advance(&mut self, node: Node<'tree>) {
        match self.current.replace(node) {
            Some(previous) if previous.kind().contains("comment") => self.comments.push(previous),
            _ => self.comments.clear(),
        }
    }

    fn text(&self, source: &[u8]) -> Option<String> {
        if self.comments.is_empty() {
            return None;
        }
        let lines = self.comments.iter().map(|line| line.utf8_text(source));
        Some(lines.collect::<Result<Vec<_>, _>>().ok()?.join("\n"))
    }
}

/// `captures` のそれぞれの宣言。
///
/// 親と直前の兄弟は、聞くたびに木を根から探し直す。捕捉したノードごとに聞くと、深い入れ子と長いコメントの列で
/// 時間が大きさの 2 乗に伸びるので、木を 1 回だけたどって集める。
fn read_declarations<'tree>(
    root: Node<'tree>,
    source: &[u8],
    lang: LangId,
    captures: &[Captured<'tree>],
) -> Vec<Option<SymbolDeclaration<'tree>>> {
    let mut found: Vec<_> = captures.iter().map(|_| None).collect();
    let mut wanted: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut starts = Vec::with_capacity(captures.len());
    for (index, capture) in captures.iter().enumerate() {
        wanted.entry(capture.node.id()).or_default().push(index);
        starts.push(capture.node.start_byte());
    }
    starts.sort_unstable();
    // 根からいまのノードまで。
    let mut path = ancestors(root);
    let outer = path.len();
    // `root` からの深さごとの、いまのノードの直前のコメント。
    let mut comments: Vec<PrecedingComments<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::All, |node, depth| {
        path.truncate(outer + depth);
        path.push(node);
        comments.truncate(depth + 1);
        comments.resize_with(depth + 1, PrecedingComments::default);
        if node.is_named() {
            comments[depth].advance(node);
        }
        for &index in wanted.get(&node.id()).into_iter().flatten() {
            let role = &captures[index].role;
            let (declaration, listed) = if matches!(role, CaptureRole::Listed) {
                let listed = listed::read(&path, source, lang);
                let at = listed.as_ref().map(|listed| listed.declaration);
                (at.map(|at| (path[at], at)), listed)
            } else {
                (declaration_of(&path, lang, role), None)
            };
            found[index] = declaration.map(|(range_node, anchor)| {
                let comments = anchor.checked_sub(outer).map(|depth| &comments[depth]);
                SymbolDeclaration {
                    owner: containers::declared_owner(&path[..anchor], lang),
                    range_node,
                    doc: comments.and_then(|comments| comments.text(source)),
                    listed,
                }
            });
        }
        let next = starts.partition_point(|&start| start < node.start_byte());
        let has_captures = starts
            .get(next)
            .is_some_and(|&start| start <= node.end_byte());
        ControlFlow::Continue(if has_captures {
            Walk::Descend
        } else {
            Walk::Skip
        })
    });
    found
}

/// 捕捉したノードを末尾に置いた、根からの列 `path` から、宣言の範囲と、直前のコメントを探すノードの位置を決める。
fn declaration_of<'tree>(
    path: &[Node<'tree>],
    lang: LangId,
    role: &CaptureRole<'_>,
) -> Option<(Node<'tree>, usize)> {
    let last = path.len() - 1;
    let kind = match role {
        CaptureRole::Name(kind) => *kind,
        // コメントは、代入の文の前に書く。
        CaptureRole::Exported(..) => {
            let outer = last.checked_sub(1);
            let is_statement = |at: &usize| path[*at].kind() == "expression_statement";
            return Some((path[last], outer.filter(is_statement).unwrap_or(last)));
        }
        CaptureRole::CppQualified => SymbolKind::Method,
        CaptureRole::Listed => return None,
        CaptureRole::Pattern => {
            let declarator = last.checked_sub(1)?;
            let is_declarator =
                matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx)
                    && path[declarator].kind() == "variable_declarator";
            return is_declarator.then_some((path[declarator], declarator));
        }
    };
    let function = matches!(kind, SymbolKind::Function | SymbolKind::Method);
    let mut anchor = if matches!(lang, LangId::C | LangId::Cpp) && function {
        // プロトタイプや関数ポインタには本体がない。戻り型の前のコメントも定義から拾う。
        cpp_enclosing_function_definition(&path[..last])?
    } else {
        last.saturating_sub(1)
    };
    let outer = |index: usize| index.checked_sub(1).map(|outer| path[outer]);
    if matches!(lang, LangId::C | LangId::Cpp)
        && !function
        && cpp_is_type_use(path[anchor], outer(anchor))
    {
        return None;
    }
    // Python で代入を関数とみなせるのは lambda を束縛した場合だけ。
    if lang == LangId::Python
        && kind == SymbolKind::Function
        && path[anchor].kind() == "assignment"
        && crate::engine::python_callable::lambda_binding_name(path[anchor]).is_none()
    {
        return None;
    }
    if lang == LangId::Go
        && kind == SymbolKind::Function
        && path[anchor].kind() == "var_spec"
        && crate::engine::callable_contract::bound_function(path[anchor], lang).is_none()
    {
        return None;
    }
    // Ruby の class A::B では名前の親が scope_resolution なので宣言まで上がる。
    if lang == LangId::Ruby
        && path[anchor].kind() == "scope_resolution"
        && outer(anchor).is_some_and(|decl| matches!(decl.kind(), "class" | "module"))
    {
        anchor -= 1;
    }
    // Rust の impl<T> Holder<T> はメソッドを含む範囲だけを impl 全体に広げる。
    let range_node = outer(anchor)
        .filter(|parent| {
            lang == LangId::Rust
                && path[anchor].kind() == "generic_type"
                && parent.kind() == "impl_item"
        })
        .unwrap_or(path[anchor]);
    Some((range_node, anchor))
}

/// 分割代入パターン全体を捕捉する capture 名。`capture_name_to_kind` の語彙とは別に、
/// 束縛名ごとのシンボルへ展開する内部 capture として扱う (JS/TS 専用)。
const DESTRUCTURING_PATTERN_CAPTURE: &str = "variable.pattern";

/// C++ のクラス外定義の宣言子 (`qualified_identifier`) を丸ごと捕捉する内部 capture 名。
/// 末尾の名前は `cpp_qualified_declarator_name` で求める (built-in クエリ専用)。
const CPP_QUALIFIED_DECLARATOR_CAPTURE: &str = "method.qualified";

/// `capture` がこの言語のシンボルクエリで使える capture 名か。
/// built-in クエリとカスタムクエリ (`--query`) で同じ語彙を受け付ける。
fn is_supported_capture(lang_id: LangId, capture: &str) -> bool {
    capture_name_to_kind(capture).is_some()
        || (capture == DESTRUCTURING_PATTERN_CAPTURE
            && matches!(
                lang_id,
                LangId::Javascript | LangId::Typescript | LangId::Tsx
            ))
}

/// 分割代入パターンの束縛名ごとにシンボルを作る (JS/TS 専用)。
///
/// `range` は declarator 全体を全束縛で共有する。初期化子だけの変更で全束縛が affected に
/// なるのは通常の `const x = init` と同じ扱いにするため。一方で range からは名前を
/// 区別できないので、束縛識別子の位置を `name_range` に持たせ、名前単位の判定
/// (export 判定・束縛ごとの signature・宣言行) はそちらを使う。
fn push_destructured_binding_symbols(
    pattern: Node<'_>,
    declarator: &SymbolDeclaration<'_>,
    source: &[u8],
    symbols: &mut Vec<Symbol>,
) {
    let _ = crate::engine::js_binding_pattern::visit_pattern_bindings(pattern, &mut |binding| {
        if let Ok(name) = binding.utf8_text(source)
            && !name.is_empty()
        {
            symbols.push(Symbol {
                name: name.to_string(),
                kind: SymbolKind::Variable,
                range: Range::from(declarator.range_node.range()),
                doc: declarator.doc.clone(),
                complexity: None,
                container: None,
                children: Vec::new(),
                name_range: Some(Range::from(binding.range())),
                name_span: None,
            });
        }
        ControlFlow::Continue(())
    });
}

/// Go の `method_declaration` からレシーバ型名を取り出す。
///
/// `func (b Box) Area() int` / `func (b *Box) Area() int` のどちらも `Box` を返す。
/// ジェネリクス (`func (s *Stack[T]) Push(...)`) は型名部分だけを返す。
/// レシーバを解決できない場合は `None` (container 未設定 = 従来挙動)。
fn go_receiver_type_name(method_node: tree_sitter::Node, source: &[u8]) -> Option<String> {
    let receiver = method_node.child_by_field_name("receiver")?;
    let mut cursor = receiver.walk();
    for param in receiver.named_children(&mut cursor) {
        if param.kind() != "parameter_declaration" {
            continue;
        }
        let ty = param.child_by_field_name("type")?;
        // `*Box` は pointer_type、`Box[T]` は generic_type。いずれも内側の
        // type_identifier まで降りて素の型名を取る。
        let mut node = ty;
        loop {
            match node.kind() {
                "type_identifier" => {
                    return node.utf8_text(source).ok().map(str::to_string);
                }
                "pointer_type" | "generic_type" | "parenthesized_type" => {
                    let mut inner = node.walk();
                    let next = node.named_children(&mut inner).next()?;
                    node = next;
                }
                _ => return None,
            }
        }
    }
    None
}

fn capture_name_to_kind(name: &str) -> Option<SymbolKind> {
    match name {
        "function.name" => Some(SymbolKind::Function),
        "method.name" => Some(SymbolKind::Method),
        "class.name" => Some(SymbolKind::Class),
        "struct.name" => Some(SymbolKind::Struct),
        "enum.name" => Some(SymbolKind::Enum),
        "union.name" => Some(SymbolKind::Union),
        "interface.name" | "trait.name" => Some(SymbolKind::Trait),
        "constant.name" => Some(SymbolKind::Constant),
        "variable.name" => Some(SymbolKind::Variable),
        "type.name" => Some(SymbolKind::Type),
        "module.name" => Some(SymbolKind::Module),
        "import.name" => Some(SymbolKind::Import),
        "field.name" => Some(SymbolKind::Field),
        _ => None,
    }
}

/// フォールバック: トップレベルの named ノードをシンボルとして抽出する。
fn fallback_symbols(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut cursor = root.walk();

    for child in root.children(&mut cursor) {
        if !child.is_named() {
            continue;
        }
        let kind = node_kind_to_symbol_kind(child.kind());
        let name = find_name_child(child, source).unwrap_or_else(|| child.kind().to_string());

        symbols.push(Symbol {
            name,
            kind,
            range: Range::from(child.range()),
            doc: None,
            complexity: None,
            container: None,
            children: Vec::new(),
            name_range: None,
            name_span: None,
        });
    }

    symbols
}

fn find_name_child(node: Node<'_>, source: &[u8]) -> Option<String> {
    if let Some(name_node) = node.child_by_field_name("name") {
        return name_node.utf8_text(source).ok().map(|s| s.to_string());
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "identifier"
            || child.kind() == "type_identifier"
            || child.kind() == "name"
        {
            return child.utf8_text(source).ok().map(|s| s.to_string());
        }
    }
    None
}

fn node_kind_to_symbol_kind(kind: &str) -> SymbolKind {
    match kind {
        "function_item" | "function_definition" | "function_declaration" | "method_declaration" => {
            SymbolKind::Function
        }
        "struct_item" | "struct_declaration" => SymbolKind::Struct,
        "enum_item" | "enum_declaration" => SymbolKind::Enum,
        "union_item" => SymbolKind::Union,
        "class_declaration" | "class_definition" => SymbolKind::Class,
        "trait_item" | "interface_declaration" => SymbolKind::Trait,
        "const_item" | "const_declaration" => SymbolKind::Constant,
        "type_alias" | "type_declaration" => SymbolKind::Type,
        "impl_item" | "impl_block" => SymbolKind::Type,
        "mod_item" | "module" => SymbolKind::Module,
        "use_declaration" | "import_statement" | "import_declaration" => SymbolKind::Import,
        _ => SymbolKind::Variable,
    }
}

fn symbol_query(lang_id: LangId) -> &'static str {
    match lang_id {
        LangId::Rust => {
            r#"
            (function_item name: (identifier) @function.name)
            (trait_item body: (declaration_list (function_signature_item name: (identifier) @function.name)))
            (foreign_mod_item body: (declaration_list (function_signature_item name: (identifier) @function.name)))
            (struct_item name: (type_identifier) @struct.name)
            (enum_item name: (type_identifier) @enum.name)
            (union_item name: (type_identifier) @union.name)
            (trait_item name: (type_identifier) @trait.name)
            (impl_item type: (type_identifier) @type.name)
            ; generic inherent impl (`impl<T> Holder<T>`) の型名。`generic_type` を
            ; 透過しないと配下メソッドの container が解決できず qualname が bare 名に
            ; 潰れる (同名メソッドの取り違えと、レシーバ型の可視性判定の失敗を招く)。
            (impl_item type: (generic_type type: (type_identifier) @type.name))
            (const_item name: (identifier) @constant.name)
            (static_item name: (identifier) @constant.name)
            (type_item name: (type_identifier) @type.name)
            (mod_item name: (identifier) @module.name)
            "#
        }
        LangId::C => {
            // function_declarator の名前を直接キャプチャし、本体を持つ
            // function_definition のみ採用する (extract_symbols の climb で判定)。
            // これにより `Type *foo()` のようなポインタ返り関数も拾える
            // (declarator が pointer_declarator に包まれ旧クエリではマッチしなかった)。
            // `struct stat sb;` のように型として書いた指定子は、`symbol_declaration` で外す。
            r#"
            (function_declarator declarator: (identifier) @function.name)
            (struct_specifier name: (type_identifier) @struct.name)
            (union_specifier name: (type_identifier) @union.name)
            (enum_specifier name: (type_identifier) @enum.name)
            "#
        }
        LangId::Cpp => {
            // C と同様、function_declarator の名前を直接キャプチャする。
            // identifier=自由関数、field_identifier=クラス内メソッド、
            // qualified_identifier=クラス外定義 (Foo::bar)。pointer/reference 返りも
            // climb で function_definition まで辿るため拾える。
            // 2 段以上の修飾 (`a::b::C::f`) は `name` に qualified_identifier が入れ子になり、
            // クエリでは段数を決められないので、宣言子ごと捕捉して末尾の名前まで降りる。
            // `struct stat sb;` のように型として書いた指定子は、`symbol_declaration` で外す。
            r#"
            (function_declarator declarator: (identifier) @function.name)
            (function_declarator declarator: (field_identifier) @method.name)
            (function_declarator declarator: (qualified_identifier) @method.qualified)
            (class_specifier name: (type_identifier) @class.name)
            (struct_specifier name: (type_identifier) @struct.name)
            (union_specifier name: (type_identifier) @union.name)
            (enum_specifier name: (type_identifier) @enum.name)
            (namespace_definition name: (namespace_identifier) @module.name)
            "#
        }
        LangId::Python => {
            r#"
            (function_definition name: (identifier) @function.name)
            (assignment left: (identifier) @function.name right: (lambda))
            (class_definition name: (identifier) @class.name)
            "#
        }
        // `var` (variable_declaration) も let/const と同じく拾う。分割代入
        // (`const { a, b } = obj` / `const [x, y] = arr`) はパターン全体を
        // `@variable.pattern` で捕捉し、束縛名ごとのシンボルへ展開する
        // (`run_symbol_query` 参照)。どちらも拾わないと `export const { auth } = NextAuth()` や
        // `export var legacy` の削除が api.rm に出ない。
        LangId::Javascript => {
            r#"
            (function_declaration name: (identifier) @function.name)
            (generator_function_declaration name: (identifier) @function.name)
            (class_declaration name: (identifier) @class.name)
            (method_definition name: [(property_identifier) (private_property_identifier) (string) (number) (computed_property_name)] @method.name)
            ; クラスのフィールドに入れた関数 (`onTick = (step) => step`) は、メソッドとして呼ぶ。
            (field_definition property: [(property_identifier) (private_property_identifier)] @method.name value: [(arrow_function) (function_expression) (generator_function)])
            (lexical_declaration (variable_declarator name: (identifier) @variable.name))
            (variable_declaration (variable_declarator name: (identifier) @variable.name))
            (lexical_declaration (variable_declarator name: [(object_pattern) (array_pattern)] @variable.pattern))
            (variable_declaration (variable_declarator name: [(object_pattern) (array_pattern)] @variable.pattern))
            "#
        }
        LangId::Typescript | LangId::Tsx => {
            r#"
            (function_declaration name: (identifier) @function.name)
            (generator_function_declaration name: (identifier) @function.name)
            (class_declaration name: (type_identifier) @class.name)
            (abstract_class_declaration name: (type_identifier) @class.name)
            (method_definition name: [(property_identifier) (private_property_identifier) (string) (number) (computed_property_name)] @method.name)
            ; クラスのフィールドに入れた関数 (`onTick = (step: number) => step`) は、メソッドとして呼ぶ。
            (public_field_definition name: [(property_identifier) (private_property_identifier)] @method.name value: [(arrow_function) (function_expression) (generator_function)])
            ; 本体の無い宣言 (`declare function`)。実装のあるオーバーロードの宣言は、実装にまとめる。
            (function_signature name: (identifier) @function.name)
            (interface_declaration name: (type_identifier) @interface.name)
            (type_alias_declaration name: (type_identifier) @type.name)
            (enum_declaration name: (identifier) @enum.name)
            (lexical_declaration (variable_declarator name: (identifier) @variable.name))
            (variable_declaration (variable_declarator name: (identifier) @variable.name))
            (lexical_declaration (variable_declarator name: [(object_pattern) (array_pattern)] @variable.pattern))
            (variable_declaration (variable_declarator name: [(object_pattern) (array_pattern)] @variable.pattern))
            "#
        }
        LangId::Go => {
            r#"
            (package_clause (package_identifier) @module.name)
            (function_declaration name: (identifier) @function.name)
            ; パッケージの直下の変数に入れた関数。
            (source_file (var_declaration (var_spec name: (identifier) @function.name value: (expression_list (func_literal)))))
            (source_file (var_declaration (var_spec_list (var_spec name: (identifier) @function.name value: (expression_list (func_literal))))))
            (method_declaration name: (field_identifier) @method.name)
            (type_declaration (type_spec name: (type_identifier) @type.name))
            (type_declaration (type_alias name: (type_identifier) @type.name))
            "#
        }
        LangId::Php => {
            r#"
            (function_definition name: (name) @function.name)
            (class_declaration name: (name) @class.name)
            (method_declaration name: (name) @method.name)
            (interface_declaration name: (name) @interface.name)
            (enum_declaration name: (name) @enum.name)
            (trait_declaration name: (name) @trait.name)
            "#
        }
        // record (Java 16+ / C# 9+) はクラスとして扱う。拾わないと record 自体が
        // symbols / API 差分 / dead-code から消え、配下メソッドの container も付かない。
        LangId::Java => {
            r#"
            (method_declaration name: (identifier) @function.name)
            (constructor_declaration name: (identifier) @method.name)
            (class_declaration name: (identifier) @class.name)
            (record_declaration name: (identifier) @class.name)
            (interface_declaration name: (identifier) @interface.name)
            (enum_declaration name: (identifier) @enum.name)
            "#
        }
        LangId::Kotlin => {
            r#"
            (function_declaration (simple_identifier) @function.name)
            (class_declaration (type_identifier) @class.name)
            (object_declaration (type_identifier) @class.name)
            "#
        }
        LangId::Swift => {
            // tree-sitter-swift は struct/class/enum に class_declaration を使用
            r#"
            (function_declaration name: (simple_identifier) @function.name)
            (protocol_function_declaration name: (simple_identifier) @function.name)
            (class_declaration name: (type_identifier) @class.name)
            (protocol_declaration name: (type_identifier) @interface.name)
            "#
        }
        LangId::CSharp => {
            r#"
            (namespace_declaration name: (_) @module.name)
            (method_declaration name: (identifier) @function.name)
            (class_declaration name: (identifier) @class.name)
            (record_declaration name: (identifier) @class.name)
            (struct_declaration name: (identifier) @struct.name)
            (interface_declaration name: (identifier) @interface.name)
            (enum_declaration name: (identifier) @enum.name)
            "#
        }
        LangId::Bash => {
            r#"
            (function_definition name: (word) @function.name)
            "#
        }
        LangId::Ruby => {
            r#"
            (method name: (_) @function.name)
            (singleton_method name: (_) @function.name)
            (class name: (constant) @class.name)
            (class name: (scope_resolution name: (_) @class.name))
            (module name: (constant) @module.name)
            (module name: (scope_resolution name: (_) @module.name))
            "#
        }
        LangId::Zig => {
            // Zig: 型は const X = struct/enum/union {} で定義されるため variable_declaration 経由。
            //
            // `const` / `var` キーワードを先頭アンカーで必須にする。tree-sitter-zig は
            // 代入式 `scratch += total;` も `variable_declaration` として parse するため、
            // キーワードを要求しないと (a) 代入先が宣言として二重に出る (b) 直下の
            // identifier を全て拾うので右辺の `total` まで宣言扱いになる、の 2 つが起きる。
            // 宣言は必ず `const` / `var` で始まり、代入は始まらないので識別できる。
            r#"
            (function_declaration name: (identifier) @function.name)
            (variable_declaration . ["const" "var"] . (identifier) @variable.name)
            (test_declaration (identifier) @function.name)
            (test_declaration (string) @function.name)
            "#
        }
        LangId::Xojo => {
            r#"
            (class_declaration name: (identifier) @class.name)
            (module_declaration name: (identifier) @module.name)
            (interface_declaration name: (identifier) @interface.name)
            (structure_declaration name: (identifier) @struct.name)
            (enum_declaration name: (identifier) @enum.name)
            (sub_declaration name: (identifier) @method.name)
            (function_declaration name: (identifier) @method.name)
            (event_declaration name: (identifier) @method.name)
            (delegate_declaration name: (identifier) @method.name)
            (simple_property_declaration name: (identifier) @field.name)
            (computed_property_declaration name: (identifier) @field.name)
            (const_declaration name: (identifier) @constant.name)
            "#
        }
    }
}

#[cfg(test)]
mod tests;
