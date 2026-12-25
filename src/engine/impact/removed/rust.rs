//! Rust: 消した宣言を、残った経路が指すか。
//!
//! 残った経路を変更後の版で解決し、名前が無いと分かったものだけを、変更前の版で解決し直す。変更前に消した
//! 宣言へ着けば、直し忘れとする。別のモジュールやクレートの同じ名前・ローカル変数・付け替えた再公開は、
//! 変更後の版で解決できるので残らない。
//!
//! メソッドは、受け手の型が書かれた宣言・構造体のリテラル・`T::new()` から分かるときに、その型を解決する。

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::sync::Arc;

use tree_sitter::{Node, Point};

use super::{Declaration, Read, Removal, Removals, SeenNames, Side, Site, SourceFile, Tracked};
use super::{Versions, children, compact, directory, has_word};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

mod scope;

pub(super) use scope::Resolver;
use scope::{Doubt, FileNames, Found, Names, Path, Place, Scope, Space, Target, identifier};
use scope::{segments, type_path};

/// 引数を式として読む標準のマクロ。
const EXPRESSION_MACROS: &[&str] = &[
    "anyhow",
    "assert",
    "assert_eq",
    "assert_ne",
    "bail",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "ensure",
    "eprint",
    "eprintln",
    "format",
    "format_args",
    "matches",
    "panic",
    "print",
    "println",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// derive や標準のトレイトの実装が、型に足しうるメソッド。
const TRAIT_METHODS: &[&str] = &[
    "as_mut",
    "as_ref",
    "borrow",
    "borrow_mut",
    "clamp",
    "clone",
    "clone_from",
    "cmp",
    "default",
    "deref",
    "deref_mut",
    "drop",
    "eq",
    "fmt",
    "from",
    "from_str",
    "ge",
    "gt",
    "hash",
    "into",
    "into_iter",
    "le",
    "lt",
    "max",
    "min",
    "ne",
    "partial_cmp",
    "to_owned",
    "to_string",
    "try_from",
    "try_into",
    "type_id",
];

/// 標準の型にもあるメソッド。受け手の型が分からなければ、どちらを呼ぶか決められない。
const COMMON_METHODS: &[&str] = &[
    "abs",
    "accept",
    "add",
    "all",
    "and",
    "and_then",
    "any",
    "append",
    "args",
    "as_bytes",
    "as_deref",
    "as_ptr",
    "as_slice",
    "as_str",
    "bind",
    "bytes",
    "capacity",
    "chain",
    "chars",
    "chunks",
    "clear",
    "collect",
    "connect",
    "contains",
    "contains_key",
    "copied",
    "count",
    "create",
    "cycle",
    "dedup",
    "display",
    "div",
    "drain",
    "elapsed",
    "end",
    "ends_with",
    "entry",
    "enumerate",
    "err",
    "exists",
    "expect",
    "extend",
    "extension",
    "file_name",
    "file_stem",
    "fill",
    "filter",
    "filter_map",
    "find",
    "finish",
    "first",
    "flat_map",
    "flatten",
    "flush",
    "fold",
    "for_each",
    "get",
    "get_mut",
    "get_or_init",
    "id",
    "index",
    "init",
    "insert",
    "inspect",
    "intersection",
    "is_dir",
    "is_empty",
    "is_err",
    "is_file",
    "is_none",
    "is_ok",
    "is_some",
    "iter",
    "iter_mut",
    "join",
    "keys",
    "kill",
    "kind",
    "last",
    "len",
    "lines",
    "load",
    "lock",
    "map",
    "map_err",
    "metadata",
    "name",
    "new",
    "next",
    "not",
    "nth",
    "ok",
    "open",
    "or",
    "or_default",
    "or_else",
    "or_insert",
    "output",
    "parent",
    "parse",
    "partition",
    "path",
    "peek",
    "pop",
    "position",
    "pow",
    "product",
    "push",
    "push_str",
    "read",
    "read_exact",
    "read_line",
    "read_to_end",
    "read_to_string",
    "recv",
    "remove",
    "repeat",
    "replace",
    "reserve",
    "reset",
    "resize",
    "retain",
    "rev",
    "round",
    "rows",
    "run",
    "scan",
    "seek",
    "send",
    "set",
    "shutdown",
    "size",
    "skip",
    "sleep",
    "sort",
    "sort_by",
    "spawn",
    "splice",
    "split",
    "splitn",
    "start",
    "starts_with",
    "status",
    "step_by",
    "stop",
    "store",
    "strip_prefix",
    "sub",
    "sum",
    "swap",
    "take",
    "then",
    "trim",
    "truncate",
    "union",
    "unwrap",
    "unwrap_or",
    "update",
    "value",
    "values",
    "wait",
    "windows",
    "with",
    "write",
    "write_all",
    "zip",
];

/// 宣言の位置と、見える範囲。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Position {
    /// 囲む inline の `mod`。
    modules: Path,
    /// 公開範囲を書いていない宣言。宣言したモジュールとその子からだけ見える。
    is_private: bool,
    /// impl の対象の型か、トレイトの経路。
    owner: Path,
    is_trait: bool,
}

impl Position {
    pub(super) fn modules(&self) -> &[String] {
        &self.modules
    }

    /// ファイル `declared` に書いた宣言を、`path` のファイルから指せるか。中身を読まずに決める。
    pub(super) fn may_reach(&self, declared: &str, path: &str) -> bool {
        if declared == path {
            return true;
        }
        let folder = directory(declared);
        let base = if self.is_private {
            // 子のモジュールは、同じ名前のフォルダの下に置く。
            let file = declared.rsplit('/').next().unwrap_or(declared);
            match file.strip_suffix(".rs").unwrap_or(file) {
                "mod" | "lib" | "main" => folder.to_owned(),
                _ if scope::is_target_folder(folder) => folder.to_owned(),
                stem => scope::join(folder, stem),
            }
        } else {
            match folder.split('/').position(|part| part == "src") {
                Some(index) => folder.split('/').take(index).collect::<Vec<_>>().join("/"),
                None => directory(folder).to_owned(),
            }
        };
        base.is_empty()
            || path
                .strip_prefix(&base)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// `pub` などを付けていないか、`pub(self)` を付けた宣言か。
fn is_private(node: Node<'_>, source: &[u8]) -> bool {
    children(node)
        .into_iter()
        .find(|child| child.kind() == "visibility_modifier")
        .and_then(|modifier| modifier.utf8_text(source).ok())
        .is_none_or(|modifier| modifier.replace(' ', "") == "pub(self)")
}

/// モジュールの直下の宣言と、impl・トレイトのメンバー。トレイトを実装するメンバーは、トレイトの側で追う。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    let mut found = Vec::new();
    let mut open = vec![(root, Path::new())];
    while let Some((scope, modules)) = open.pop() {
        for item in children(scope) {
            let mut add = |node: Node<'_>, kind, owner: Option<(&Path, bool)>, is_private| {
                let name = node.child_by_field_name("name")?;
                let owner_name = owner.and_then(|(owner, _)| owner.last().cloned());
                let mut declaration =
                    Declaration::new(name, source, LangId::Rust, kind)?.owned_by(owner_name);
                declaration.rust = Position {
                    modules: modules.clone(),
                    is_private,
                    owner: owner.map(|(owner, _)| owner.clone()).unwrap_or_default(),
                    is_trait: owner.is_some_and(|(_, is_trait)| is_trait),
                };
                if matches!(node.kind(), "function_item" | "function_signature_item") {
                    let contract = call_contract(node, source);
                    declaration = declaration.with_contract(node, source, LangId::Rust, contract);
                }
                found.push(declaration);
                Some(())
            };
            let is_hidden = is_private(item, source);
            match item.kind() {
                "impl_item" | "trait_item" => {
                    let is_trait = item.kind() == "trait_item";
                    if is_trait {
                        add(item, "trait", None, is_hidden);
                    } else if item.child_by_field_name("trait").is_some() {
                        continue;
                    }
                    let field = if is_trait { "name" } else { "type" };
                    let owner = item.child_by_field_name(field);
                    let Some(owner) = owner.and_then(|owner| type_path(owner, source)) else {
                        continue;
                    };
                    let members = item.child_by_field_name("body").map(children);
                    for member in members.unwrap_or_default() {
                        let kind = match member.kind() {
                            "function_item" | "function_signature_item" => "function",
                            "const_item" => "constant",
                            _ => continue,
                        };
                        let is_hidden = if is_trait {
                            is_hidden
                        } else {
                            is_private(member, source)
                        };
                        add(member, kind, Some((&owner, is_trait)), is_hidden);
                    }
                }
                "foreign_mod_item" => {
                    let members = item.child_by_field_name("body").map(children);
                    for member in members.unwrap_or_default() {
                        let kind = match member.kind() {
                            "function_signature_item" => "function",
                            "static_item" => "constant",
                            _ => continue,
                        };
                        add(member, kind, None, is_private(member, source));
                    }
                }
                kind => {
                    let kind = match kind {
                        "function_item" => "function",
                        "struct_item" => "struct",
                        "enum_item" => "enum",
                        "union_item" => "union",
                        "type_item" => "type",
                        "const_item" | "static_item" => "constant",
                        "mod_item" => "module",
                        _ => continue,
                    };
                    add(item, kind, None, is_hidden);
                    if let (Some(body), Some(name)) = (
                        item.child_by_field_name("body")
                            .filter(|_| kind == "module"),
                        item.child_by_field_name("name"),
                    ) {
                        let mut inner = modules.clone();
                        inner.push(identifier(name, source));
                        open.push((body, inner));
                    }
                }
            }
        }
    }
    found
}

/// 引数の名前・公開範囲・`const` を除いた、関数の見出し。
fn call_contract(function: Node<'_>, source: &[u8]) -> Vec<String> {
    let text = |node: Node<'_>| compact(node, source);
    let mut tokens = Vec::new();
    for child in children(function) {
        match child.kind() {
            "function_modifiers" => {
                let modifiers = text(child);
                tokens.extend(
                    modifiers
                        .split(' ')
                        .filter(|modifier| *modifier != "const")
                        .map(str::to_owned),
                );
            }
            "parameters" => {
                for parameter in children(child) {
                    tokens.push(text(
                        parameter.child_by_field_name("type").unwrap_or(parameter),
                    ));
                }
                tokens.push(")".to_owned());
            }
            "identifier" | "visibility_modifier" | "block" => {}
            _ => tokens.push(text(child)),
        }
    }
    tokens
}

/// 構文解析する前に、`x.name(…)` か `x.name::<T>(…)` がありそうかを見る。標準の型にもあるメソッドは、所有型の
/// 名前の無いファイルでは追わない。
pub(super) fn may_call_method(source: &[u8], name: &str) -> bool {
    if COMMON_METHODS.contains(&name) || TRAIT_METHODS.contains(&name) {
        return false;
    }
    let call = format!(".{name}");
    memchr::memmem::find_iter(source, call.as_bytes()).any(|start| {
        let after = source[start + call.len()..].trim_ascii_start();
        after.starts_with(b"(") || after.starts_with(b"::")
    })
}

/// 構文解析する前に、関数 `name` を宣言していそうかを見る。
pub(super) fn may_declare(source: &[u8], name: &str) -> bool {
    has_word(source, &format!("fn {name}"))
}

/// 参照のあるファイル。
pub(super) struct File {
    names: FileNames,
    members: Vec<Member>,
    uses: Vec<Use>,
}

/// 消したメソッドと同じ名前の、impl かトレイトのメンバー。
struct Member {
    name: String,
    owner: Path,
    modules: Path,
    is_trait: bool,
}

struct Use {
    name: String,
    site: Site,
    /// 囲む inline の `mod`。
    modules: Path,
    /// 囲むブロックの名前。内側から並べる。
    blocks: Vec<Arc<Names>>,
    target: Name,
    /// 式か型として書いた名前か。マクロが読み替えうるなら `false`。
    is_certain: bool,
}

/// 名前の書き方。
#[derive(Clone, Debug)]
enum Name {
    /// 経路。最後の部分が、探す名前。
    Path(Path, Space),
    /// `x.name(…)` と、`x` の型。
    Method(Receiver),
    /// `impl Shape for Rates { fn name … }` の、トレイトの経路。
    Implementation(Path),
}

/// 受け手の型。
#[derive(Clone, Debug, PartialEq)]
enum Receiver {
    Type(Path),
    /// `rates.table` の `rates` の型と、フィールドの名前。
    Field(Box<Receiver>, String),
    Unknown,
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

pub(super) fn read(
    file: &SourceFile<'_, '_>,
    is_wanted: &dyn Fn(&str) -> bool,
    seen: &SeenNames,
) -> File {
    let &SourceFile { root, source, .. } = file;
    let mut reader = Reader {
        source,
        ancestors: Vec::new(),
        blocks: HashMap::new(),
        functions: HashMap::new(),
    };
    let mut found = File {
        names: FileNames::read(root, source),
        members: Vec::new(),
        uses: Vec::new(),
    };
    let mut in_text = seen.in_text.clone();
    in_text.sort_by_key(|(_, at)| *at);
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        if matches!(node.kind(), "impl_item" | "trait_item") {
            found.members.extend(reader.members(node, is_wanted));
        }
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "field_identifier"
        ) {
            let name = identifier(node, source);
            if is_wanted(&name)
                && !seen.bound.contains(&node.start_position())
                && let Some((target, is_certain)) = reader.name_at(node, &name)
            {
                let one = reader.used(name, Site::of(node), target, is_certain);
                found.uses.push(one);
            }
        } else if node.kind() == "string_literal" {
            // 属性に書いた経路と、書式の文字列の中の名前。
            let (start, end) = (node.start_position(), node.end_position());
            let first = in_text.partition_point(|(_, at)| *at < start);
            for (name, at) in &in_text[first..] {
                if *at >= end {
                    break;
                }
                if is_wanted(name)
                    && let Some((target, is_certain)) = reader.name_in_text(node, name, *at)
                {
                    let one = reader.used(name.clone(), Site::at(*at), target, is_certain);
                    found.uses.push(one);
                }
            }
        }
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

struct Reader<'a, 'tree> {
    source: &'a [u8],
    ancestors: Vec<Node<'tree>>,
    blocks: HashMap<usize, Option<Arc<Names>>>,
    /// 関数の節の番号から、その中の束縛へ。
    functions: HashMap<usize, Locals>,
}

impl<'tree> Reader<'_, 'tree> {
    fn members(&self, item: Node<'tree>, is_wanted: &dyn Fn(&str) -> bool) -> Vec<Member> {
        let is_trait = item.kind() == "trait_item";
        let owner = item.child_by_field_name(if is_trait { "name" } else { "type" });
        let Some(owner) = owner.and_then(|owner| type_path(owner, self.source)) else {
            return Vec::new();
        };
        let modules = self.modules();
        let members = item.child_by_field_name("body").map(children);
        members
            .unwrap_or_default()
            .into_iter()
            .filter_map(|member| member.child_by_field_name("name"))
            .map(|name| identifier(name, self.source))
            .filter(|name| is_wanted(name))
            .map(|name| Member {
                name,
                owner: owner.clone(),
                modules: modules.clone(),
                is_trait,
            })
            .collect()
    }

    fn modules(&self) -> Path {
        self.ancestors
            .iter()
            .filter(|node| node.kind() == "mod_item")
            .filter_map(|node| node.child_by_field_name("name"))
            .map(|name| identifier(name, self.source))
            .collect()
    }

    fn used(&mut self, name: String, site: Site, target: Name, is_certain: bool) -> Use {
        let source = self.source;
        let blocks = self
            .ancestors
            .iter()
            .rev()
            .filter(|node| node.kind() == "block")
            .filter_map(|block| {
                self.blocks
                    .entry(block.id())
                    .or_insert_with(|| {
                        let names = Names::read_block(*block, source);
                        (!names.is_empty()).then(|| Arc::new(names))
                    })
                    .clone()
            })
            .collect();
        Use {
            name,
            site,
            modules: self.modules(),
            blocks,
            target,
            is_certain,
        }
    }

    /// 識別子 `node` の書き方と、式か型として書いたか。宣言の名前・ローカルの束縛・フィールドは `None`。
    fn name_at(&mut self, node: Node<'tree>, name: &str) -> Option<(Name, bool)> {
        let parent = *self.ancestors.last()?;
        if self
            .ancestors
            .iter()
            .any(|node| matches!(node.kind(), "token_tree" | "token_repetition"))
        {
            return self.name_in_tokens(node, name);
        }
        let is_field = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            "field_expression" if is_field("field") => {
                let call = self.ancestors.iter().rev().nth(1)?;
                let call = if call.kind() == "generic_function" {
                    self.ancestors.iter().rev().nth(2)?
                } else {
                    call
                };
                if call.kind() != "call_expression" {
                    return None;
                }
                let receiver = self.receiver(parent.child_by_field_name("value")?);
                return Some((Name::Method(receiver), true));
            }
            "function_item" if is_field("name") => {
                let implementation = self.ancestors.iter().rev().nth(2)?;
                let path = implementation
                    .child_by_field_name("trait")
                    .filter(|_| implementation.kind() == "impl_item")?;
                return Some((Name::Implementation(segments(path, self.source)?), true));
            }
            // 宣言の名前。
            "function_signature_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "type_item"
            | "trait_item"
            | "const_item"
            | "static_item"
            | "mod_item"
            | "macro_definition"
            | "enum_variant"
            | "type_parameter"
            | "const_parameter"
            | "associated_type"
            | "type_binding"
                if is_field("name") =>
            {
                return None;
            }
            "use_as_clause" if is_field("alias") => return None,
            "macro_invocation" if is_field("macro") => return None,
            "attribute" | "lifetime" | "label" | "extern_crate_declaration" => return None,
            _ if node.kind() == "field_identifier" => return None,
            _ => {}
        }
        let (path, space) = self.path_of(node, name)?;
        let is_bare = path.len() == 1;
        if is_bare && space == Space::Value {
            if self.is_bound(name, node.start_byte()) {
                return None;
            }
            // 小文字のパターンは、新しい変数。大文字なら定数を比べる。
            if self.is_pattern(node) && !name.starts_with(char::is_uppercase) {
                return None;
            }
        }
        let path = self.anchored(path)?;
        Some((Name::Path(path, space), true))
    }

    /// `node` を含む経路の、`node` までの部分。
    fn path_of(&self, node: Node<'tree>, name: &str) -> Option<(Path, Space)> {
        let mut prefix = Path::new();
        let mut is_last = true;
        let mut child = node;
        let mut depth = self.ancestors.len();
        while depth > 0 {
            let outer = self.ancestors[depth - 1];
            let is_field = |field: &str| outer.child_by_field_name(field) == Some(child);
            match outer.kind() {
                "scoped_identifier" | "scoped_type_identifier" if is_field("path") => {
                    is_last = false;
                }
                "scoped_identifier" | "scoped_type_identifier" if child == node => {
                    prefix = match outer.child_by_field_name("path") {
                        Some(path) => segments(path, self.source)?,
                        None => vec![String::new()],
                    };
                }
                "generic_type" | "generic_type_with_turbofish" if is_field("type") => {}
                _ => break,
            }
            child = outer;
            depth -= 1;
        }
        let outer = &self.ancestors[..depth];
        let is_use = outer.iter().any(|node| node.kind() == "use_declaration");
        if is_use {
            let mut lists = Path::new();
            for (index, list) in outer.iter().enumerate() {
                if list.kind() != "scoped_use_list" {
                    continue;
                }
                let inner = outer.get(index + 1).copied().unwrap_or(child);
                if list.child_by_field_name("list") != Some(inner) {
                    // `a::{…}` の `a` を書いた部分。
                    is_last = false;
                    break;
                }
                match list.child_by_field_name("path") {
                    Some(path) => lists.extend(segments(path, self.source)?),
                    None => lists.push(String::new()),
                }
            }
            is_last &= outer
                .last()
                .is_none_or(|node| node.kind() != "use_wildcard");
            lists.append(&mut prefix);
            prefix = lists;
        }
        let parent = outer.last()?;
        let space = if !is_last || parent.kind() == "visibility_modifier" {
            Space::Type
        } else if is_use || parent.kind() == "tuple_struct_pattern" && !self.is_pattern(node) {
            Space::Any
        } else if node.kind() == "type_identifier" {
            Space::Type
        } else {
            Space::Value
        };
        prefix.push(name.to_owned());
        Some((prefix, space))
    }

    /// `Self` を囲む impl の型に置き換える。先頭が型引数なら `None`。
    fn anchored(&self, mut path: Path) -> Option<Path> {
        let first = path.first()?.clone();
        if first == "Self" {
            let owner = self.enclosing_owner()?;
            path.splice(..1, owner);
            return Some(path);
        }
        let is_parameter = self.ancestors.iter().any(|node| {
            let parameters = node.child_by_field_name("type_parameters").map(children);
            parameters.unwrap_or_default().into_iter().any(|parameter| {
                parameter
                    .child_by_field_name("name")
                    .is_some_and(|name| identifier(name, self.source) == first)
            })
        });
        (!is_parameter).then_some(path)
    }

    /// 囲む impl の対象の型か、トレイトの経路。
    fn enclosing_owner(&self) -> Option<Path> {
        let item = self
            .ancestors
            .iter()
            .rev()
            .find(|node| matches!(node.kind(), "impl_item" | "trait_item"))?;
        let field = if item.kind() == "impl_item" {
            "type"
        } else {
            "name"
        };
        type_path(item.child_by_field_name(field)?, self.source)
    }

    /// 識別子が、パターンで名前だけを書いたものか。
    fn is_pattern(&self, node: Node<'tree>) -> bool {
        let Some(parent) = self.ancestors.last() else {
            return false;
        };
        let is_field = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            "match_pattern" => !is_field("condition"),
            "tuple_struct_pattern" => !is_field("type"),
            "tuple_pattern" | "slice_pattern" | "or_pattern" | "captured_pattern"
            | "ref_pattern" | "mut_pattern" | "reference_pattern" | "closure_parameters" => true,
            "field_pattern" | "let_declaration" | "parameter" | "for_expression"
            | "let_condition" => is_field("pattern"),
            _ => false,
        }
    }

    fn locals(&mut self) -> Option<&Locals> {
        let function = *self
            .ancestors
            .iter()
            .rfind(|node| node.kind() == "function_item")?;
        let owner = self.enclosing_owner();
        let source = self.source;
        Some(
            self.functions
                .entry(function.id())
                .or_insert_with(|| Locals::read(function, source, owner)),
        )
    }

    /// `at` の `name` が、関数の中の束縛を指すか。
    fn is_bound(&mut self, name: &str, at: usize) -> bool {
        self.locals()
            .is_some_and(|locals| locals.get(name, at).is_some())
    }

    fn receiver(&mut self, value: Node<'tree>) -> Receiver {
        let owner = self.enclosing_owner();
        let source = self.source;
        let found = match self.locals() {
            Some(locals) => locals.type_of(value, source),
            None => Locals {
                owner,
                bindings: HashMap::new(),
            }
            .type_of(value, source),
        };
        self.without_parameters(found)
    }

    /// 型引数の型は決められない。
    fn without_parameters(&self, receiver: Receiver) -> Receiver {
        match receiver {
            Receiver::Type(path) => self
                .anchored(path)
                .map_or(Receiver::Unknown, Receiver::Type),
            Receiver::Field(base, field) => match self.without_parameters(*base) {
                Receiver::Unknown => Receiver::Unknown,
                base => Receiver::Field(Box::new(base), field),
            },
            Receiver::Unknown => Receiver::Unknown,
        }
    }

    /// マクロの引数の中の識別子。字句の並びから、経路と受け手を読む。
    fn name_in_tokens(&mut self, node: Node<'tree>, name: &str) -> Option<(Name, bool)> {
        let source = self.source;
        if !matches!(node.kind(), "identifier" | "type_identifier") {
            return None;
        }
        let parent = self.ancestors.last()?;
        if matches!(parent.kind(), "lifetime" | "label") {
            return None;
        }
        let context = self.ancestors.iter().rev().find(|node| {
            matches!(
                node.kind(),
                "macro_invocation" | "macro_definition" | "attribute_item" | "inner_attribute_item"
            )
        })?;
        let after = source[node.end_byte()..].trim_ascii_start();
        let is_call = after.starts_with(b"(");
        let is_continued =
            after.starts_with(b"::") && !after[2..].trim_ascii_start().starts_with(b"<");
        // 別のマクロの名前、フィールドの名前、名前付きの引数。
        if after.starts_with(b"!") && !after.starts_with(b"!=")
            || after.starts_with(b":") && !after.starts_with(b"::")
            || after.starts_with(b"=") && !after.starts_with(b"==") && !after.starts_with(b"=>")
        {
            return None;
        }
        let (prefix, start) = path_before(source, node.start_byte())?;
        let before = source[..start].trim_ascii_end();
        let is_qualified = !prefix.is_empty();
        let is_known = match context.kind() {
            "macro_definition" => {
                // 裸の名前は、マクロを呼ぶ所で解決される。
                if prefix.first().is_none_or(|first| first != "crate") {
                    return None;
                }
                true
            }
            "macro_invocation" => {
                let called = context
                    .child_by_field_name("macro")
                    .and_then(|called| segments(called, source)?.pop());
                let called = called.unwrap_or_default();
                if called.starts_with("quote") || called.starts_with("parse_quote") {
                    false
                } else {
                    is_qualified || EXPRESSION_MACROS.contains(&called.as_str())
                }
            }
            _ => {
                let attribute = context.utf8_text(source).unwrap_or_default();
                let attribute = attribute.trim_start_matches(['#', '!', '[', ' ']);
                if attribute.starts_with("cfg(") {
                    return None;
                }
                is_qualified
            }
        };
        if !is_qualified && before.ends_with(b".") && !before.ends_with(b"..") {
            let is_method = is_call || after.starts_with(b"::");
            return is_method.then(|| {
                let receiver = self.receiver_before(&before[..before.len() - 1]);
                (Name::Method(receiver), is_known)
            });
        }
        if !is_qualified {
            const DECLARING: &[&[u8]] = &[
                b"fn", b"let", b"mut", b"ref", b"struct", b"enum", b"mod", b"trait", b"type",
                b"const", b"static", b"for", b"$",
            ];
            let word = last_word(before);
            if before.ends_with(b"$") || DECLARING.contains(&word) {
                return None;
            }
            if self.is_bound(name, node.start_byte()) {
                return None;
            }
        }
        let mut path = prefix;
        path.push(name.to_owned());
        let is_expression = is_qualified || is_call || name.starts_with(char::is_uppercase);
        let space = if is_continued {
            Space::Type
        } else {
            Space::Any
        };
        Some((
            Name::Path(self.anchored(path)?, space),
            is_known && is_expression,
        ))
    }

    /// 字句の並び `before` の最後の値の型。
    fn receiver_before(&mut self, before: &[u8]) -> Receiver {
        let before = before.trim_ascii_end();
        let word = last_word(before);
        let rest = before[..before.len() - word.len()].trim_ascii_end();
        let Ok(name) = std::str::from_utf8(word) else {
            return Receiver::Unknown;
        };
        if name.is_empty() || rest.ends_with(b".") || rest.ends_with(b"::") {
            return Receiver::Unknown;
        }
        let at = before.len();
        let found = match self.locals() {
            Some(locals) if name == "self" => locals
                .owner
                .clone()
                .map_or(Receiver::Unknown, Receiver::Type),
            Some(locals) => locals.get(name, at).cloned().unwrap_or(Receiver::Unknown),
            None => Receiver::Unknown,
        };
        self.without_parameters(found)
    }

    /// 文字列 `literal` の中の `at` にある名前。属性の経路か、書式に書いた変数。
    fn name_in_text(
        &mut self,
        literal: Node<'tree>,
        name: &str,
        at: Point,
    ) -> Option<(Name, bool)> {
        let start = byte_of(self.source, literal, at)?;
        let is_attribute = self
            .ancestors
            .iter()
            .any(|node| node.kind() == "attribute_item");
        if !is_attribute {
            // 関数の値は書式に書けない。
            let is_variable = self.is_bound(name, start) || !name.starts_with(char::is_uppercase);
            return (!is_variable).then(|| (Name::Path(vec![name.to_owned()], Space::Value), true));
        }
        let (mut path, _) = path_before(self.source, start)?;
        path.push(name.to_owned());
        Some((Name::Path(self.anchored(path)?, Space::Any), true))
    }
}

/// 節 `node` の中の位置 `at` のバイト位置。
fn byte_of(source: &[u8], node: Node<'_>, at: Point) -> Option<usize> {
    let mut row = node.start_position().row;
    let mut line = node.start_byte() - node.start_position().column;
    while row < at.row {
        line += memchr::memchr(b'\n', source.get(line..)?)? + 1;
        row += 1;
    }
    Some(line + at.column)
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn last_word(text: &[u8]) -> &[u8] {
    let start = text.iter().rposition(|&byte| !is_word(byte));
    &text[start.map_or(0, |start| start + 1)..]
}

/// `start` の前に書いた `a::b::` の部分と、その始まり。型引数を挟む経路は `None`。
fn path_before(source: &[u8], start: usize) -> Option<(Path, usize)> {
    let mut parts = Path::new();
    let mut end = start;
    // `r#convert` の始まり。
    if source[..end].ends_with(b"r#") {
        end -= 2;
    }
    loop {
        let before = source[..end].trim_ascii_end();
        let Some(before) = before.strip_suffix(b"::") else {
            break;
        };
        let before = before.trim_ascii_end();
        let word = last_word(before);
        if word.is_empty() {
            if before.ends_with(b">") {
                return None;
            }
            parts.push(String::new());
            end = before.len();
            break;
        }
        end = before.len() - word.len();
        let word = std::str::from_utf8(word).ok()?;
        parts.push(word.to_owned());
        if source[..end].ends_with(b"$") || source[..end].ends_with(b"r#") {
            end -= if source[..end].ends_with(b"$") { 1 } else { 2 };
        }
    }
    parts.reverse();
    Some((parts, end))
}

/// 関数の中の束縛。
struct Locals {
    /// 囲む impl の型。`self` の型になる。
    owner: Option<Path>,
    bindings: HashMap<String, Vec<Binding>>,
}

/// 束縛の効く範囲と、分かれば型。
struct Binding {
    start: usize,
    end: usize,
    ty: Receiver,
}

impl Locals {
    fn read(function: Node<'_>, source: &[u8], owner: Option<Path>) -> Self {
        let mut locals = Self {
            owner,
            bindings: HashMap::new(),
        };
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(function, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            let end_of = |kinds: &[&str]| {
                let outer = ancestors
                    .iter()
                    .rev()
                    .find(|node| kinds.contains(&node.kind()));
                outer.map_or(function.end_byte(), |outer| outer.end_byte())
            };
            let pattern = node.child_by_field_name("pattern");
            let ty = |locals: &Self| {
                let written = node.child_by_field_name("type");
                match written.map(|ty| type_path(ty, source)) {
                    Some(path) => path.map_or(Receiver::Unknown, Receiver::Type),
                    None => node
                        .child_by_field_name("value")
                        .filter(|_| node.kind() == "let_declaration")
                        .map_or(Receiver::Unknown, |value| locals.type_of(value, source)),
                }
            };
            match node.kind() {
                "function_item" if depth > 0 => {
                    // 入れ子の関数の束縛は、その中だけで効く。
                    ancestors.push(node);
                    return ControlFlow::Continue(Walk::Skip);
                }
                "parameter" => {
                    let end = end_of(&["closure_expression", "function_item"]);
                    let ty = ty(&locals);
                    locals.bind(pattern, source, (node.start_byte(), end), ty);
                }
                "closure_parameters" => {
                    let end = end_of(&["closure_expression"]);
                    for child in children(node) {
                        if child.kind() != "parameter" {
                            let range = (node.start_byte(), end);
                            locals.bind(Some(child), source, range, Receiver::Unknown);
                        }
                    }
                }
                "let_declaration" => {
                    let ty = ty(&locals);
                    let range = (node.end_byte(), end_of(&["block"]));
                    locals.bind(pattern, source, range, ty);
                }
                "let_condition" => {
                    let end = end_of(&["if_expression", "while_expression", "match_arm"]);
                    locals.bind(pattern, source, (node.end_byte(), end), Receiver::Unknown);
                }
                "for_expression" => {
                    let start = node
                        .child_by_field_name("body")
                        .map(|body| body.start_byte());
                    let range = (start.unwrap_or(node.start_byte()), node.end_byte());
                    locals.bind(pattern, source, range, Receiver::Unknown);
                }
                "match_arm" => {
                    let range = (node.start_byte(), node.end_byte());
                    locals.bind(pattern, source, range, Receiver::Unknown);
                }
                _ => {}
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
        locals
    }

    /// パターンの束縛する名前を加える。大文字で始まる名前は、定数か型とみなす。
    fn bind(
        &mut self,
        pattern: Option<Node<'_>>,
        source: &[u8],
        (start, end): (usize, usize),
        ty: Receiver,
    ) {
        let Some(pattern) = pattern else {
            return;
        };
        let is_plain = pattern.kind() == "identifier";
        let mut open = vec![pattern];
        while let Some(node) = open.pop() {
            match node.kind() {
                "identifier" | "shorthand_field_identifier" => {
                    let name = identifier(node, source);
                    if !name.starts_with(char::is_uppercase) {
                        let binding = Binding {
                            start,
                            end,
                            ty: if is_plain {
                                ty.clone()
                            } else {
                                Receiver::Unknown
                            },
                        };
                        self.bindings.entry(name).or_default().push(binding);
                    }
                }
                "scoped_identifier" | "scoped_type_identifier" | "token_tree" => {}
                _ => {
                    let condition = node.child_by_field_name("condition");
                    let ty = node.child_by_field_name("type");
                    open.extend(
                        children(node)
                            .into_iter()
                            .filter(|child| Some(*child) != condition && Some(*child) != ty),
                    );
                }
            }
        }
    }

    /// `at` で `name` を束縛する、いちばん内側の束縛の型。
    fn get(&self, name: &str, at: usize) -> Option<&Receiver> {
        self.bindings
            .get(name)?
            .iter()
            .filter(|binding| binding.start <= at && at < binding.end)
            .max_by_key(|binding| binding.start)
            .map(|binding| &binding.ty)
    }

    /// 式 `value` の型。
    fn type_of(&self, value: Node<'_>, source: &[u8]) -> Receiver {
        let mut fields = Vec::new();
        let mut value = value;
        let base = loop {
            let inner = match value.kind() {
                "parenthesized_expression"
                | "try_expression"
                | "await_expression"
                | "unary_expression" => children(value).first().copied(),
                "reference_expression" => value.child_by_field_name("value"),
                "self" => {
                    break self.owner.clone().map_or(Receiver::Unknown, Receiver::Type);
                }
                "identifier" => {
                    let name = identifier(value, source);
                    break match self.get(&name, value.start_byte()) {
                        Some(ty) => ty.clone(),
                        // フィールドの無い構造体の値。
                        None if name.starts_with(char::is_uppercase) => Receiver::Type(vec![name]),
                        None => Receiver::Unknown,
                    };
                }
                "field_expression" => {
                    if let Some(field) = value.child_by_field_name("field") {
                        fields.push(identifier(field, source));
                    }
                    value.child_by_field_name("value")
                }
                "struct_expression" => {
                    let name = value.child_by_field_name("name");
                    break name
                        .and_then(|name| segments(name, source))
                        .map_or(Receiver::Unknown, Receiver::Type);
                }
                "call_expression" => match constructed(value, source) {
                    Constructed::Type(path) => break Receiver::Type(path),
                    Constructed::Inner(inner) => Some(inner),
                    Constructed::Unknown => break Receiver::Unknown,
                },
                _ => break Receiver::Unknown,
            };
            let Some(inner) = inner else {
                break Receiver::Unknown;
            };
            value = inner;
        };
        fields.into_iter().rev().fold(base, |base, field| {
            if base == Receiver::Unknown {
                base
            } else {
                Receiver::Field(Box::new(base), field)
            }
        })
    }
}

/// 呼び出しの値の型。
enum Constructed<'tree> {
    Type(Path),
    /// 値を包むか複製する呼び出しの、元の値。
    Inner(Node<'tree>),
    Unknown,
}

fn constructed<'tree>(call: Node<'tree>, source: &[u8]) -> Constructed<'tree> {
    let Some(function) = call.child_by_field_name("function") else {
        return Constructed::Unknown;
    };
    let is_constructor = |name: &str| {
        matches!(name, "new" | "default" | "from")
            || ["new_", "with_", "from_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
    };
    match function.kind() {
        "scoped_identifier" => {
            let Some(mut path) = segments(function, source) else {
                return Constructed::Unknown;
            };
            let name = path.pop().unwrap_or_default();
            let is_wrapper = path
                .last()
                .is_some_and(|ty| matches!(ty.as_str(), "Arc" | "Box" | "Rc"));
            if is_wrapper && name == "new" {
                let argument = call.child_by_field_name("arguments").map(children);
                return match argument.unwrap_or_default()[..] {
                    [value] => Constructed::Inner(value),
                    _ => Constructed::Unknown,
                };
            }
            let is_type = path
                .last()
                .is_some_and(|ty| ty.starts_with(char::is_uppercase));
            if is_type && !is_wrapper && is_constructor(&name) {
                return Constructed::Type(path);
            }
            if name.starts_with(char::is_uppercase) && !is_type {
                path.push(name);
                return Constructed::Type(path);
            }
            Constructed::Unknown
        }
        "identifier" => {
            let name = identifier(function, source);
            let is_type = name.starts_with(char::is_uppercase)
                && !matches!(name.as_str(), "Err" | "Ok" | "Some");
            if is_type {
                Constructed::Type(vec![name])
            } else {
                Constructed::Unknown
            }
        }
        "field_expression" => {
            let method = function
                .child_by_field_name("field")
                .map(|field| identifier(field, source));
            let value = function.child_by_field_name("value");
            match (method.as_deref(), value) {
                (Some("clone"), Some(value)) => Constructed::Inner(value),
                // `Rates::new().unwrap()` の値。変数なら、包んでいる型を見ていない。
                (Some("unwrap" | "expect" | "unwrap_or_default"), Some(value))
                    if value.kind() == "call_expression" =>
                {
                    Constructed::Inner(value)
                }
                _ => Constructed::Unknown,
            }
        }
        _ => Constructed::Unknown,
    }
}

impl Resolver<'_> {
    /// 移した関数 `added` を、元のモジュールの `removed` の経路で指せるか。
    pub(super) fn is_reexported(
        &self,
        (old_path, removed): (&str, &Declaration),
        (new_path, added): (&str, &Declaration),
    ) -> bool {
        if removed.owner.is_some() || removed.contract.is_none() {
            return false;
        }
        let modules = self.module_of(Side::New, old_path, &removed.rust.modules);
        modules.iter().any(|module| {
            let scope = Scope {
                module,
                names: None,
                blocks: &[],
            };
            let found = self.resolve(
                Side::New,
                scope,
                std::slice::from_ref(&removed.name),
                Space::Value,
            );
            matches!(found, Found::Item(target) if target.place.file == new_path
                && target.place.modules == added.rust.modules)
        })
    }
}

/// 型の経路の行き先。
enum Owner {
    Known(Target),
    /// 標準の型か、外部のクレートの型。
    Elsewhere,
    Unknown,
}

/// 消したメンバーの持ち主と、変更後に残った同じ名前のメンバー。
struct MemberState {
    old: Vec<Target>,
    new: Vec<Target>,
    /// 持ち主に、同じ名前のメンバーが残っている。
    is_kept: bool,
    /// 別の型にも、同じ名前のメンバーがある。
    has_rival: bool,
    /// derive・属性マクロ・`Deref`・トレイトの既定の実装が、同じ名前を足しうる。
    may_be_provided: bool,
}

struct Judge<'a> {
    resolver: &'a Resolver<'a>,
    removals: &'a Removals,
    members: Vec<(&'a str, &'a Member)>,
    declared_elsewhere: &'a BTreeSet<String>,
    versions: &'a Versions<'a>,
    states: HashMap<usize, MemberState>,
}

pub(super) fn judge(
    removals: &Removals,
    files: &[Read<File>],
    declared_elsewhere: &BTreeSet<String>,
    versions: &Versions<'_>,
    found: &mut super::Found<'_>,
) {
    let resolver = Resolver::new(versions);
    let members = files
        .iter()
        .flat_map(|file| {
            let members = file.content.members.iter();
            members.map(|member| (file.path.as_str(), member))
        })
        .collect();
    let mut judge = Judge {
        resolver: &resolver,
        removals,
        members,
        declared_elsewhere,
        versions,
        states: HashMap::new(),
    };
    for file in files {
        for one in &file.content.uses {
            for (removal, is_certain) in judge.removals_at(&file.path, &file.content, one) {
                let is_broken = file.content.names.is_broken();
                let is_certain = is_certain && one.is_certain && !is_broken;
                found.add(removal, &file.path, &one.site, is_certain);
            }
        }
    }
}

impl Judge<'_> {
    /// `one` の指す消した宣言と、そう言い切れるか。
    fn removals_at(&mut self, path: &str, file: &File, one: &Use) -> Vec<(usize, bool)> {
        if one.site.is_test {
            return Vec::new();
        }
        let modules = self.resolver.module_of(Side::New, path, &one.modules);
        let place = Place {
            file: path.to_owned(),
            modules: one.modules.clone(),
        };
        let mut found = Vec::new();
        for module in &modules {
            let scope = Scope {
                module,
                names: file.names.names(&one.modules).map(|names| (names, &place)),
                blocks: &one.blocks,
            };
            found.extend(self.item_at(scope, one));
            found.extend(self.members_at(scope, one));
        }
        found
    }

    /// モジュールの直下の、消した項目。
    fn item_at(&self, scope: Scope<'_>, one: &Use) -> Option<(usize, bool)> {
        let Name::Path(path, space) = &one.target else {
            return None;
        };
        let is_wanted = |(_, removal): &(usize, &Removal)| removal.declaration.owner.is_none();
        if !self
            .removals
            .named(Tracked::Rust, &one.name)
            .any(|one| is_wanted(&one))
        {
            return None;
        }
        let is_certain = match self.resolver.resolve(Side::New, scope, path, *space) {
            Found::Missing(name) => {
                if name != one.name {
                    // 経路の前の部分が無い。その部分を、別の利用として扱う。
                    return None;
                }
                true
            }
            // 同じ glob とマクロのまま、消した宣言だけが無くなった。
            Found::Unknown(Doubt::Own) => scope
                .names
                .is_some_and(|(names, place)| self.resolver.has_same_providers(place, names)),
            Found::Unknown(Doubt::Elsewhere | Doubt::Unread) => false,
            Found::Item(_) | Found::Module(_) | Found::Member | Found::Elsewhere => return None,
        };
        // 取り込みは、変更後のファイルに書いたものと、変更前に書いてあったものの両方を試す。
        let old_file = Scope {
            names: None,
            ..scope
        };
        let before =
            [scope, old_file].map(|scope| self.resolver.resolve(Side::Old, scope, path, *space));
        let declared = before.iter().find_map(|found| {
            let Found::Item(target) = found else {
                return None;
            };
            self.removals
                .named(Tracked::Rust, &target.name)
                .filter(is_wanted)
                .find(|(_, removal)| {
                    removal.old_path == target.place.file
                        && removal.declaration.rust.modules == target.place.modules
                })
                .map(|(index, _)| (index, is_certain))
        });
        declared.or_else(|| {
            // 変更前の版を読み切れなければ、同じ名前の消した宣言を指していたかもしれない。
            let is_unread = |found: &Found| matches!(found, Found::Unknown(Doubt::Unread));
            let mut same_name = self.removals.named(Tracked::Rust, &one.name);
            before
                .iter()
                .any(is_unread)
                .then(|| same_name.find(is_wanted))?
                .map(|(index, _)| (index, false))
        })
    }

    /// 型かトレイトの、消したメンバー。
    fn members_at(&mut self, scope: Scope<'_>, one: &Use) -> Vec<(usize, bool)> {
        let removed: Vec<usize> = self
            .removals
            .named(Tracked::Rust, &one.name)
            .filter(|(_, removal)| removal.declaration.owner.is_some())
            .map(|(index, _)| index)
            .collect();
        if removed.is_empty() {
            return Vec::new();
        }
        let owner = match &one.target {
            Name::Path(path, _) => {
                let [owner @ .., _] = path.as_slice() else {
                    return Vec::new();
                };
                if owner.is_empty() {
                    return Vec::new();
                }
                match self.owner(scope, owner) {
                    Owner::Known(target) => Owner::Known(target),
                    // 経路の前の部分が、型を指すと分からない。
                    _ => return Vec::new(),
                }
            }
            Name::Implementation(path) => self.owner(scope, path),
            Name::Method(receiver) => self.receiver(scope, receiver),
        };
        let mut found = Vec::new();
        for index in removed {
            let removal = &self.removals.items[index];
            let name = removal.declaration.name.as_str();
            let is_trait = removal.declaration.rust.is_trait;
            let state = match self.states.remove(&index) {
                Some(state) => state,
                None => self.state(removal),
            };
            if !state.is_kept {
                let is_owner = |target: &Target| {
                    let known = state.new.iter().chain(&state.old);
                    known.into_iter().any(|owner| owner.is_same(target))
                };
                let certainty = match (&owner, &one.target) {
                    (Owner::Known(target), Name::Implementation(_)) => {
                        (is_trait && is_owner(target)).then_some(true)
                    }
                    (_, Name::Implementation(_)) => None,
                    (Owner::Known(target), _) => is_owner(target).then(|| {
                        !state.may_be_provided && (is_trait || !TRAIT_METHODS.contains(&name))
                    }),
                    (Owner::Elsewhere, _) => None,
                    (Owner::Unknown, _) => Some(
                        !state.has_rival
                            && !state.may_be_provided
                            && !COMMON_METHODS.contains(&name)
                            && !TRAIT_METHODS.contains(&name),
                    ),
                };
                found.extend(certainty.map(|is_certain| (index, is_certain)));
            }
            self.states.insert(index, state);
        }
        found
    }

    fn owner(&self, scope: Scope<'_>, path: &[String]) -> Owner {
        match self.resolver.type_target(Side::New, scope, path) {
            Found::Item(target) => Owner::Known(target),
            Found::Elsewhere => Owner::Elsewhere,
            // 取り込んでいない先頭の名前は、外部のクレート。
            Found::Missing(name) if path.len() > 1 && path.first() == Some(&name) => {
                Owner::Elsewhere
            }
            _ => Owner::Unknown,
        }
    }

    fn receiver(&self, scope: Scope<'_>, receiver: &Receiver) -> Owner {
        match receiver {
            Receiver::Type(path) => self.owner(scope, path),
            Receiver::Field(base, field) => {
                let Owner::Known(target) = self.receiver(scope, base) else {
                    return Owner::Unknown;
                };
                let Some(path) = target.field(field) else {
                    return Owner::Unknown;
                };
                let scope = Scope {
                    module: &target.module,
                    names: None,
                    blocks: &[],
                };
                self.owner(scope, path)
            }
            Receiver::Unknown => Owner::Unknown,
        }
    }

    /// `path` のファイルの `modules` に書いた、型の経路の行き先。
    fn declared_owner(
        &self,
        side: Side,
        path: &str,
        modules: &[String],
        owner: &[String],
    ) -> Vec<Target> {
        let found = self.resolver.module_of(side, path, modules);
        found
            .iter()
            .filter_map(|module| {
                let scope = Scope {
                    module,
                    names: None,
                    blocks: &[],
                };
                match self.resolver.type_target(side, scope, owner) {
                    Found::Item(target) => Some(target),
                    _ => None,
                }
            })
            .collect()
    }

    fn state(&self, removal: &Removal) -> MemberState {
        let name = &removal.declaration.name;
        let position = &removal.declaration.rust;
        let owners =
            |side| self.declared_owner(side, &removal.old_path, &position.modules, &position.owner);
        let (old, new) = (owners(Side::Old), owners(Side::New));
        let mut state = MemberState {
            is_kept: false,
            has_rival: self.declared_elsewhere.contains(name),
            may_be_provided: false,
            old,
            new,
        };
        for (path, member) in &self.members {
            if &member.name != name {
                continue;
            }
            let is_same_name = member.owner.last() == position.owner.last();
            let targets = if is_same_name {
                self.declared_owner(Side::New, path, &member.modules, &member.owner)
            } else {
                Vec::new()
            };
            let is_same = targets.iter().any(|target| {
                let known = state.new.iter().chain(&state.old);
                known.into_iter().any(|owner| owner.is_same(target))
            });
            // 持ち主を決められなければ、消した宣言の代わりかもしれない。
            let is_unresolved = is_same_name
                && (targets.is_empty() || state.new.is_empty() && state.old.is_empty());
            if is_same {
                state.is_kept = true;
            } else if member.is_trait || is_unresolved {
                state.may_be_provided = true;
            } else {
                state.has_rival = true;
            }
        }
        let owner_name = position.owner.last().map_or("", String::as_str);
        let is_generated = state
            .new
            .iter()
            .any(|new| !state.old.iter().any(|old| old.attributes == new.attributes));
        let derefs = format!("Deref for {owner_name}");
        let has_deref = [&removal.old_path]
            .into_iter()
            .chain(state.new.iter().map(|target| &target.place.file))
            .filter_map(|path| self.versions.read(Side::New, path))
            .any(|source| memchr::memmem::find(&source, derefs.as_bytes()).is_some());
        state.may_be_provided |= is_generated || has_deref;
        state
    }
}
