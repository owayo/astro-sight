//! Swift: `internal` の宣言は、同じモジュールのファイルから指せる (The Swift Programming Language の
//! Access Control)。
//!
//! 型の中の裸の名前は、その型と継承元のメンバーを先に探す。値のメンバーは、書かれた型・型の名前での生成・
//! 同じファイルのプロパティから受け手の型が分かるときだけ、消したメンバーを指すと言い切る。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::{Node, Point};

use super::constructors::{
    Arguments, Contract as Parameters, swift_call_arguments, swift_parameters,
};
use super::{
    Change, Declaration, Found, Inheritance, Kinship, LocalTypes, Read, Relation, Removal,
    Removals, Site, SourceFile, Targets, Tracked, Versions, children, ci_key, compact,
};
use crate::engine::swift_scope::non_function_names;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 標準ライブラリーの大域関数。自分の宣言を消すと、こちらを指すようになる。
const STANDARD_FUNCTIONS: &[&str] = &[
    "abs",
    "assert",
    "assertionFailure",
    "debugPrint",
    "dump",
    "exit",
    "fatalError",
    "max",
    "min",
    "numericCast",
    "pow",
    "precondition",
    "preconditionFailure",
    "print",
    "readLine",
    "repeatElement",
    "round",
    "sequence",
    "sqrt",
    "stride",
    "swap",
    "transcode",
    "type",
    "unsafeBitCast",
    "withUnsafeBytes",
    "withUnsafePointer",
    "zip",
];

/// 標準の型にもあるメソッド。受け手の型が分からなければ、どちらを呼ぶか決められない。
const COMMON_METHODS: &[&str] = &[
    "add",
    "addingPercentEncoding",
    "append",
    "apply",
    "async",
    "cancel",
    "close",
    "compactMap",
    "contains",
    "copy",
    "count",
    "decode",
    "delete",
    "distance",
    "dropFirst",
    "dropLast",
    "encode",
    "enumerated",
    "filter",
    "finish",
    "first",
    "flatMap",
    "flush",
    "forEach",
    "get",
    "handle",
    "index",
    "insert",
    "invalidate",
    "joined",
    "last",
    "load",
    "lock",
    "map",
    "open",
    "perform",
    "post",
    "prefix",
    "read",
    "reduce",
    "register",
    "reload",
    "remove",
    "removeAll",
    "removeLast",
    "replace",
    "reset",
    "resume",
    "reversed",
    "run",
    "save",
    "scale",
    "send",
    "set",
    "show",
    "shuffled",
    "signal",
    "sleep",
    "sort",
    "sorted",
    "split",
    "start",
    "stop",
    "store",
    "suffix",
    "suspend",
    "swapAt",
    "sync",
    "synchronize",
    "toggle",
    "trimmingCharacters",
    "union",
    "unlock",
    "update",
    "validate",
    "wait",
    "write",
];

/// 型の唯一の値を返す静的プロパティの、よくある名前。
const INSTANCES: &[&str] = &[
    "shared", "default", "standard", "current", "main", "instance",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    /// `private` と `fileprivate`。
    File,
    Module,
    /// 同じパッケージの別のモジュールからも見える `package`。
    Package,
    /// `public` と `open`。
    Public,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Function,
    Type(&'static str),
    /// 大域の変数と定数か、`static` のプロパティ。
    Value(&'static str),
    /// 値ごとのプロパティと、enum の case。
    Field,
}

struct Item<'tree> {
    node: Node<'tree>,
    name: Node<'tree>,
    kind: Kind,
    owner: Option<String>,
    access: Access,
}

fn modifiers<'s>(node: Node<'_>, source: &'s [u8], kind: &str) -> Vec<&'s str> {
    children(node)
        .into_iter()
        .filter(|child| child.kind() == "modifiers")
        .flat_map(children)
        .filter(|modifier| modifier.kind() == kind)
        .filter_map(|modifier| modifier.utf8_text(source).ok())
        .map(str::trim)
        .collect()
}

/// 書かれた公開範囲。`private(set)` は、書き込みだけを絞る。
fn access(node: Node<'_>, source: &[u8]) -> Option<Access> {
    modifiers(node, source, "visibility_modifier")
        .into_iter()
        .find_map(|modifier| match modifier {
            "private" | "fileprivate" => Some(Access::File),
            "internal" => Some(Access::Module),
            "package" => Some(Access::Package),
            "public" | "open" => Some(Access::Public),
            _ => None,
        })
}

fn keyword(declaration: Node<'_>) -> &'static str {
    let mut cursor = declaration.walk();
    declaration
        .children(&mut cursor)
        .find_map(|child| match child.kind() {
            "extension" => Some("extension"),
            "struct" | "class" | "enum" | "actor" => Some("class"),
            _ => None,
        })
        .unwrap_or("class")
}

/// 省略できる印・型引数・修飾を外した型の名前。名前の無い型は、綴りのまま返す。
fn type_name(ty: Node<'_>, source: &[u8]) -> Option<String> {
    let mut ty = ty;
    loop {
        ty = match ty.kind() {
            "optional_type" => ty.child_by_field_name("wrapped")?,
            "existential_type" | "opaque_type" | "type_annotation" => *children(ty).first()?,
            "user_type" => children(ty)
                .into_iter()
                .rfind(|part| part.kind() == "type_identifier")?,
            _ => {
                let text = ty.utf8_text(source).ok()?;
                return Some(text.trim_matches('`').to_owned());
            }
        };
    }
}

/// ファイルの直下と、型の本体に書いた宣言。
fn items<'tree>(root: Node<'tree>, source: &[u8]) -> Vec<Item<'tree>> {
    let file_only: HashSet<String> = children(root)
        .into_iter()
        .filter(|node| {
            matches!(node.kind(), "class_declaration" | "protocol_declaration")
                && keyword(*node) != "extension"
                && access(*node, source) == Some(Access::File)
        })
        .filter_map(|node| type_name(node.child_by_field_name("name")?, source))
        .collect();
    let mut found = Vec::new();
    // (宣言を並べた節, 型の名前, 何も書かない宣言の公開範囲, 囲む型の公開範囲)
    let mut open = vec![(root, None::<String>, Access::Module, Access::Public)];
    while let Some((body, owner, default, outer)) = open.pop() {
        for node in children(body) {
            let written = access(node, source);
            let own = match written.unwrap_or(default) {
                _ if outer == Access::File => Access::File,
                access => access,
            };
            let mut add = |name: Node<'tree>, kind| {
                found.push(Item {
                    node,
                    name,
                    kind,
                    owner: owner.clone(),
                    access: own,
                });
            };
            match node.kind() {
                "function_declaration" | "protocol_function_declaration" => {
                    if let Some(name) = node
                        .child_by_field_name("name")
                        .filter(|name| name.kind() == "simple_identifier")
                    {
                        add(name, Kind::Function);
                    }
                }
                "typealias_declaration" | "associatedtype_declaration" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        add(name, Kind::Type("type"));
                    }
                }
                "property_declaration" | "protocol_property_declaration" => {
                    let is_static = modifiers(node, source, "property_modifier")
                        .iter()
                        .any(|modifier| matches!(*modifier, "static" | "class"));
                    let is_let = children(node).iter().any(|child| {
                        child.kind() == "value_binding_pattern"
                            && child.utf8_text(source) == Ok("let")
                    });
                    let kind = match (is_static || owner.is_none(), is_let) {
                        (true, true) => Kind::Value("constant"),
                        (true, false) => Kind::Value("variable"),
                        (false, _) => Kind::Field,
                    };
                    let mut cursor = node.walk();
                    for pattern in node.children_by_field_name("name", &mut cursor) {
                        for name in bound_names(pattern) {
                            add(name, kind);
                        }
                    }
                }
                "enum_entry" => {
                    let mut cursor = node.walk();
                    for name in node.children_by_field_name("name", &mut cursor) {
                        add(name, Kind::Field);
                    }
                }
                "class_declaration" | "protocol_declaration" => {
                    let Some(name) = node.child_by_field_name("name") else {
                        continue;
                    };
                    let Some(ty) = type_name(name, source) else {
                        continue;
                    };
                    let is_protocol = node.kind() == "protocol_declaration";
                    let is_extension = !is_protocol && keyword(node) == "extension";
                    if !is_extension {
                        add(
                            name,
                            Kind::Type(if is_protocol { "trait" } else { "class" }),
                        );
                    }
                    let inner = if is_extension && file_only.contains(&ty) {
                        Access::File
                    } else if is_extension {
                        outer
                    } else {
                        own
                    };
                    let default = match written {
                        // extension に書いた公開範囲は、何も書かないメンバーの既定になる。
                        Some(written) if is_extension => written,
                        _ if is_protocol => own,
                        _ => Access::Module,
                    };
                    if let Some(body) = node.child_by_field_name("body") {
                        open.push((body, Some(ty), default, inner));
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// パターンが束縛する名前。
fn bound_names(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut names = Vec::new();
    let mut open = vec![pattern];
    while let Some(node) = open.pop() {
        for child in children(node) {
            match child.kind() {
                "simple_identifier" => names.push(child),
                "pattern" | "tuple_pattern" => open.push(child),
                _ => {}
            }
        }
    }
    names
}

/// どの宣言も、モジュールの外から見えない名前。
pub(in super::super) fn names_inside_the_module(root: Node<'_>, source: &[u8]) -> HashSet<String> {
    let name = |item: &Item<'_>| Some(ci_key(LangId::Swift, item.name.utf8_text(source).ok()?));
    let (inside, outside): (Vec<_>, Vec<_>) = items(root, source)
        .into_iter()
        .partition(|item| matches!(item.access, Access::File | Access::Module));
    let outside: HashSet<String> = outside.iter().filter_map(name).collect();
    let inside = inside.iter().filter_map(name);
    inside.filter(|name| !outside.contains(name)).collect()
}

/// モジュールの中から見える宣言と、公開範囲によらず、型のプロパティと enum の case。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    items(root, source)
        .into_iter()
        .filter(|item| item.access != Access::File)
        .filter_map(|item| {
            let kind = match item.kind {
                Kind::Function => "function",
                Kind::Type(kind) | Kind::Value(kind) => kind,
                Kind::Field if item.node.kind() == "enum_entry" => "enumerator",
                Kind::Field => "field",
            };
            // `override` を付けたプロパティは、消しても継承元のものが残る。
            let is_value = !matches!(item.kind, Kind::Function | Kind::Type(_));
            if is_value && modifiers(item.node, source, "member_modifier").contains(&"override") {
                return None;
            }
            let is_member = is_value && item.owner.is_some();
            let mut found = Declaration::new(item.name, source, LangId::Swift, kind)?;
            found.name = found.name.trim_matches('`').to_owned();
            found = found.owned_by(item.owner);
            // 型のプロパティと case は、公開していても `api.rm` に出ない。
            found.is_public = item.access == Access::Public && !is_member;
            found.crosses_modules =
                item.access == Access::Package || item.access == Access::Public && is_member;
            if is_member {
                found.ty = value_type_of(item.node, item.name, source);
            }
            if item.kind == Kind::Function {
                let tokens = call_contract(item.node, source);
                found = found.with_contract(item.node, source, LangId::Swift, tokens);
                if let Some(contract) = &mut found.contract {
                    contract.parameters = swift_parameters(item.node, source);
                }
            }
            Some(found)
        })
        .collect()
}

/// プロパティに書いた型か、case の関連値。書いていなければ `None`。
fn value_type_of(node: Node<'_>, name: Node<'_>, source: &[u8]) -> Option<String> {
    let mut written = None;
    for part in children(node) {
        if part.start_byte() < name.end_byte() {
            continue;
        }
        match part.kind() {
            "enum_type_parameters" | "type_annotation" => {
                written = Some(compact(part, source));
                break;
            }
            // `let a: A, b: B` と `case a(Int), b` の、次の名前。
            "pattern" | "simple_identifier" => break,
            _ => {}
        }
    }
    let is_case = node.kind() == "enum_entry";
    written.or_else(|| is_case.then(String::new))
}

/// ラベル・型・既定値と、戻り値。引数の内側の名前は、呼び出し側に見えない。
fn call_contract(function: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cursor = function.walk();
    for child in function.children(&mut cursor) {
        match child.kind() {
            "function_body" => break,
            "modifiers" | "func" | "comment" | "multiline_comment" => {}
            "parameter" => {
                let label = child
                    .child_by_field_name("external_name")
                    .or_else(|| child.child_by_field_name("name"));
                tokens.extend(label.map(|label| compact(label, source)));
                tokens.extend(children(child).last().map(|ty| compact(*ty, source)));
            }
            _ => tokens.push(compact(child, source)),
        }
    }
    tokens
}

/// 参照のあるファイル。
pub(super) struct File {
    is_broken: bool,
    /// `@testable import` があり、別のモジュールの `internal` も見える。
    sees_internals: bool,
    declared: Vec<Rival>,
    /// 型と、その継承元か準拠するプロトコル。
    parents: Vec<(String, Option<String>)>,
    /// プロパティ (型, 名前) と、その型。大域の変数の型は空文字。
    properties: Vec<(String, String, Receiver)>,
    uses: Vec<Use>,
}

/// 消した宣言と同じ名前の宣言。
struct Rival {
    name: String,
    owner: Option<String>,
    access: Access,
    shape: Shape,
}

enum Shape {
    /// 関数と、読み取れれば引数の並び。
    Function(Option<Parameters>),
    Type,
    /// プロパティ・定数・case。`true` なら、関数の値か付随する値を持つので呼び出せる。
    Value(bool),
}

struct Use {
    name: String,
    site: Site,
    target: Target,
    /// 呼び出しに書いた引数。呼び出しでなければ `None`。
    arguments: Option<Arguments>,
    /// 関数は指さないところ (`case .blue:`)。
    is_value: bool,
}

enum Target {
    /// 裸の名前と、囲む型。
    Bare(Option<String>),
    /// `x.name` と、`x` の型。
    Member(Receiver),
    /// 型を文脈から補う `.name` と、分かれば補う型。
    Implicit(Receiver),
    /// 型の位置の名前。`true` なら `Outer.name` の形。
    Type(bool),
}

/// 値の型。別のファイルに書いたプロパティは、全部のファイルを読んでから辿る。
#[derive(Clone, Debug, PartialEq)]
enum Receiver {
    Type(String),
    /// `store.cart` の、`store` の型と、プロパティの名前。
    Property(Box<Receiver>, String),
    /// 配列の要素。
    Element(Box<Receiver>),
    Unknown,
}

impl Receiver {
    fn property(self, name: &str) -> Self {
        match self {
            Self::Unknown => Self::Unknown,
            base => Self::Property(Box::new(base), name.to_owned()),
        }
    }
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

pub(super) fn read(file: &SourceFile<'_, '_>, is_wanted: &dyn Fn(&str) -> bool) -> File {
    let &SourceFile { root, source, .. } = file;
    let mut found = File {
        is_broken: root.has_error(),
        sees_internals: memchr::memmem::find(source, b"@testable").is_some(),
        declared: Vec::new(),
        parents: Vec::new(),
        properties: Vec::new(),
        uses: Vec::new(),
    };
    let mut own: HashSet<Point> = HashSet::new();
    for item in items(root, source) {
        let name = file.text(item.name).trim_matches('`');
        if is_wanted(name) {
            own.insert(item.name.start_position());
            found.declared.push(Rival {
                name: name.to_owned(),
                owner: item.owner,
                access: item.access,
                shape: shape(item.kind, item.node, source),
            });
        }
    }
    let mut reader = Reader {
        file,
        ancestors: Vec::new(),
        functions: HashMap::new(),
    };
    reader.read_types(&mut found);
    let excluded = non_function_names(root, source, is_wanted);
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        if node.kind() == "import_declaration" {
            return ControlFlow::Continue(Walk::Skip);
        }
        if matches!(node.kind(), "simple_identifier" | "type_identifier") {
            let name = file.text(node).trim_matches('`');
            let at = node.start_position();
            let before = node.start_byte().checked_sub(1);
            let follows_dot = before.and_then(|before| source.get(before)) == Some(&b'.');
            let is_value = excluded.contains(&at);
            if is_wanted(name)
                && !own.contains(&at)
                && (!is_value || follows_dot)
                && let Some(target) = reader.target(node)
            {
                found.uses.push(Use {
                    name: name.to_owned(),
                    site: Site::of(node),
                    arguments: reader.arguments(node),
                    target,
                    is_value,
                });
            }
        }
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

fn shape(kind: Kind, node: Node<'_>, source: &[u8]) -> Shape {
    match kind {
        Kind::Function => Shape::Function(swift_parameters(node, source)),
        Kind::Type(_) => Shape::Type,
        Kind::Value(_) | Kind::Field => {
            // 型を書いていて、それが関数の型でなければ、呼び出せない。
            let written = children(node)
                .into_iter()
                .find(|child| child.kind() == "type_annotation");
            Shape::Value(written.is_none_or(|ty| compact(ty, source).contains("->")))
        }
    }
}

struct Reader<'a, 'tree> {
    file: &'a SourceFile<'a, 'tree>,
    ancestors: Vec<Node<'tree>>,
    /// 関数の節の番号から、その中の変数の型へ。
    functions: HashMap<usize, LocalTypes<Receiver>>,
}

impl<'tree> Reader<'_, 'tree> {
    /// 型の継承元と、プロパティの型を読む。
    fn read_types(&self, found: &mut File) {
        let source = self.file.source;
        let add_properties = |owner: &str, body: Node<'tree>, found: &mut File| {
            for member in children(body) {
                if member.kind() == "property_declaration" {
                    let globals = |name: &str| global_type(name);
                    for (name, ty) in variables(member, source, &globals) {
                        found.properties.push((owner.to_owned(), name, ty));
                    }
                }
            }
        };
        add_properties("", self.file.root, found);
        let _: ControlFlow<()> = walk_preorder(self.file.root, Children::Named, |node, _| {
            if !matches!(node.kind(), "class_declaration" | "protocol_declaration") {
                // 型は関数の中にも書ける。
                return ControlFlow::Continue(Walk::Descend);
            }
            let name = node.child_by_field_name("name");
            if let Some(ty) = name.and_then(|name| type_name(name, source)) {
                let is_extension =
                    node.kind() == "class_declaration" && keyword(node) == "extension";
                if !is_extension {
                    found.parents.push((ty.clone(), None));
                }
                for child in children(node) {
                    if child.kind() == "inheritance_specifier"
                        && let Some(parent) = child.child_by_field_name("inherits_from")
                    {
                        found.parents.push((ty.clone(), type_name(parent, source)));
                    }
                }
                if let Some(body) = node.child_by_field_name("body") {
                    add_properties(&ty, body, found);
                }
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// 直近の囲む型。
    fn enclosing_type(&self) -> Option<String> {
        let ty = self
            .ancestors
            .iter()
            .rev()
            .find(|node| matches!(node.kind(), "class_declaration" | "protocol_declaration"))?;
        type_name(ty.child_by_field_name("name")?, self.file.source)
    }

    fn target(&mut self, node: Node<'tree>) -> Option<Target> {
        let parent = *self.ancestors.last()?;
        match parent.kind() {
            "navigation_suffix" => {
                let access = self.ancestors.iter().rev().nth(1)?;
                let receiver = access.child_by_field_name("target")?;
                Some(Target::Member(self.type_of(receiver)))
            }
            "prefix_expression" if self.file.source.get(parent.start_byte()) == Some(&b'.') => {
                Some(Target::Implicit(self.expected_type(parent, 1)))
            }
            // `case .name:` と `if case .name = value`。
            "guard_statement" | "if_statement" | "pattern" | "while_statement"
                if node.start_byte() > 0
                    && self.file.source.get(node.start_byte() - 1) == Some(&b'.') =>
            {
                Some(Target::Implicit(self.expected_type(node, 0)))
            }
            "user_type" => {
                let names: Vec<_> = children(parent)
                    .into_iter()
                    .filter(|part| part.kind() == "type_identifier")
                    .collect();
                Some(Target::Type(names.first() != Some(&node)))
            }
            // 型引数の宣言。
            "type_parameter" => None,
            _ if node.kind() == "type_identifier" => Some(Target::Type(false)),
            _ => Some(Target::Bare(self.enclosing_type())),
        }
    }

    /// `.name` と書いた `value` に、文脈から決まる型。`skipped` は、`value` より内側の祖先の数。
    fn expected_type(&mut self, value: Node<'tree>, skipped: usize) -> Receiver {
        let source = self.file.source;
        let outers: Vec<_> = self.ancestors.iter().rev().skip(skipped).copied().collect();
        let Some(&outer) = outers.first() else {
            return Receiver::Unknown;
        };
        let written = |ty: Option<Node<'_>>| {
            let ty = ty.and_then(|ty| type_name(ty, source));
            ty.map_or(Receiver::Unknown, Receiver::Type)
        };
        let after = |parts: &[Node<'tree>]| {
            let mut later = parts
                .iter()
                .filter(|part| part.start_byte() > value.end_byte());
            later.find(|part| part.kind() != "pattern").copied()
        };
        let other = match outer.kind() {
            "pattern" => {
                let mut outers = outers.into_iter();
                let switch = outers.find(|outer| outer.kind() == "switch_statement");
                switch.and_then(|switch| switch.child_by_field_name("expr"))
            }
            "guard_statement" | "if_statement" | "while_statement" => after(&children(outer)),
            "equality_expression" => {
                let mut sides = children(outer).into_iter();
                sides.find(|side| *side != value)
            }
            "assignment" => {
                let target = outer.child_by_field_name("target");
                target.and_then(|target| children(target).first().copied())
            }
            "property_declaration" => {
                let mut parts = children(outer).into_iter();
                return written(parts.rfind(|part| {
                    part.kind() == "type_annotation" && part.end_byte() <= value.start_byte()
                }));
            }
            // 引数の既定値は、引数の次に並ぶ。
            "function_declaration" | "init_declaration" => {
                let mut parts = children(outer).into_iter();
                let parameter = parts.rfind(|part| {
                    part.kind() == "parameter" && part.end_byte() <= value.start_byte()
                });
                return written(parameter.and_then(|one| children(one).last().copied()));
            }
            _ => None,
        };
        other.map_or(Receiver::Unknown, |other| self.type_of(other))
    }

    /// 名前 `node` を呼び出していれば、書いた引数。
    fn arguments(&self, node: Node<'tree>) -> Option<Arguments> {
        let mut callee = node;
        let mut outer = self.ancestors.iter().rev();
        let call = outer.find(|parent| match parent.kind() {
            "navigation_suffix" | "navigation_expression" | "prefix_expression" => {
                callee = **parent;
                false
            }
            _ => true,
        })?;
        (call.kind() == "call_expression" && children(*call).first() == Some(&callee))
            .then(|| swift_call_arguments(*call, outer.next().copied(), self.file.source))
    }

    fn type_of(&mut self, value: Node<'tree>) -> Receiver {
        let source = self.file.source;
        let enclosing = self.enclosing_type();
        let function = self
            .ancestors
            .iter()
            .find(|node| {
                matches!(
                    node.kind(),
                    "function_declaration" | "init_declaration" | "computed_property"
                )
            })
            .copied();
        let outer = |name: &str| outer_type(name, enclosing.as_deref());
        let Some(function) = function else {
            return value_type(value, source, enclosing.as_deref(), &outer);
        };
        let types = self
            .functions
            .entry(function.id())
            .or_insert_with(|| local_types(function, source, enclosing.as_deref()));
        let known = |name: &str| match types.get(name) {
            Some(ty) => ty.cloned().unwrap_or(Receiver::Unknown),
            None => outer(name),
        };
        value_type(value, source, enclosing.as_deref(), &known)
    }
}

/// 型の外に書いた式の中の名前。大文字で始まるものは、型とみなす。
fn global_type(name: &str) -> Receiver {
    outer_type(name, None)
}

/// 関数の外から見える名前の型。`enclosing` は、囲む型。
fn outer_type(name: &str, enclosing: Option<&str>) -> Receiver {
    match enclosing {
        Some(ty) if name == "Self" => Receiver::Type(ty.to_owned()),
        _ if name.starts_with(char::is_uppercase) => Receiver::Type(name.to_owned()),
        _ => Receiver::Type(enclosing.unwrap_or_default().to_owned()).property(name),
    }
}

/// 値の式の型。型の名前そのもの (`Rates.make()` の `Rates`) は、その型とする。
fn value_type(
    value: Node<'_>,
    source: &[u8],
    enclosing: Option<&str>,
    variable: &dyn Fn(&str) -> Receiver,
) -> Receiver {
    let own = || enclosing.map_or(Receiver::Unknown, |ty| Receiver::Type(ty.to_owned()));
    let written = |ty: Option<Node<'_>>| {
        let ty = ty.and_then(|ty| type_name(ty, source));
        ty.map_or(Receiver::Unknown, Receiver::Type)
    };
    let mut properties = Vec::new();
    let mut value = value;
    let base = loop {
        let inner = match value.kind() {
            "self_expression" => break own(),
            "simple_identifier" => {
                let name = value.utf8_text(source).unwrap_or_default();
                break variable(name.trim_matches('`'));
            }
            "try_expression" | "await_expression" => value.child_by_field_name("expr"),
            "as_expression" => break written(value.child_by_field_name("name")),
            "postfix_expression" => value.child_by_field_name("target"),
            "tuple_expression" => match children(value)[..] {
                [inner] => Some(inner),
                _ => None,
            },
            "navigation_expression" => {
                let suffix = value.child_by_field_name("suffix").map(children);
                if let Some([name]) = suffix.as_deref() {
                    properties.push(name.utf8_text(source).unwrap_or_default().to_owned());
                }
                value.child_by_field_name("target")
            }
            "call_expression" => match constructed_type(value, source) {
                Some(ty) => break Receiver::Type(ty),
                None => None,
            },
            _ => None,
        };
        let Some(inner) = inner else {
            break Receiver::Unknown;
        };
        value = inner;
    };
    properties
        .iter()
        .rev()
        .fold(base, |base, name| base.property(name))
}

/// `Rates(1)` と `Rates.init(1)` の `Rates`。
fn constructed_type(call: Node<'_>, source: &[u8]) -> Option<String> {
    let parts = children(call);
    let [callee, suffix, ..] = parts[..] else {
        return None;
    };
    // `rates[0]` も、呼び出しの形に読まれる。
    if source.get(suffix.start_byte()) == Some(&b'[') {
        return None;
    }
    let name = match callee.kind() {
        "simple_identifier" => callee,
        "navigation_expression" => {
            let suffix = children(callee.child_by_field_name("suffix")?);
            if suffix.first()?.utf8_text(source) != Ok("init") {
                return None;
            }
            callee.child_by_field_name("target")?
        }
        _ => return None,
    };
    let name = name.utf8_text(source).ok()?;
    let is_type = name.starts_with(char::is_uppercase)
        && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    is_type.then(|| name.to_owned())
}

/// `let a: A, b = B()` の変数と、その型。
fn variables(
    declaration: Node<'_>,
    source: &[u8],
    variable: &dyn Fn(&str) -> Receiver,
) -> Vec<(String, Receiver)> {
    let mut found = Vec::new();
    let mut names: Vec<Node<'_>> = Vec::new();
    let mut ty = Receiver::Unknown;
    let mut close = |names: &mut Vec<Node<'_>>, ty: &mut Receiver| {
        let ty = std::mem::replace(ty, Receiver::Unknown);
        for name in names.drain(..) {
            let name = name.utf8_text(source).unwrap_or_default();
            found.push((name.trim_matches('`').to_owned(), ty.clone()));
        }
    };
    for child in children(declaration) {
        match child.kind() {
            "pattern" => {
                close(&mut names, &mut ty);
                names = bound_names(child);
            }
            "type_annotation" => {
                ty = type_name(child, source).map_or(Receiver::Unknown, Receiver::Type);
            }
            "modifiers" | "value_binding_pattern" | "attribute" | "ownership_modifier" => {}
            _ if ty == Receiver::Unknown => ty = value_type(child, source, None, variable),
            _ => {}
        }
    }
    close(&mut names, &mut ty);
    found
}

/// 関数の中で宣言した変数の、名前と型。
fn local_types(function: Node<'_>, source: &[u8], enclosing: Option<&str>) -> LocalTypes<Receiver> {
    let mut types = LocalTypes::default();
    let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default().trim_matches('`');
    let _: ControlFlow<()> = walk_preorder(function, Children::Named, |node, _| {
        let known = |types: &LocalTypes<Receiver>, name: &str| match types.get(name) {
            Some(ty) => ty.cloned().unwrap_or(Receiver::Unknown),
            None => outer_type(name, enclosing),
        };
        match node.kind() {
            "parameter" | "lambda_parameter" => {
                let parts = children(node);
                let name = parts
                    .iter()
                    .rfind(|part| part.kind() == "simple_identifier");
                let ty = parts
                    .last()
                    .filter(|ty| ty.kind() != "simple_identifier")
                    .and_then(|ty| type_name(*ty, source));
                if let Some(name) = name {
                    types.add(text(*name), ty.map(Receiver::Type));
                }
            }
            "property_declaration" => {
                for (name, ty) in variables(node, source, &|name| known(&types, name)) {
                    types.add(&name, Some(ty));
                }
            }
            "if_statement" | "guard_statement" | "while_statement" => {
                let parts = children(node);
                for (index, part) in parts.iter().enumerate() {
                    if part.kind() != "value_binding_pattern" {
                        continue;
                    }
                    let name = parts.get(index + 1);
                    let Some(name) = name.filter(|name| name.kind() == "simple_identifier") else {
                        continue;
                    };
                    let value = parts.get(index + 2).filter(|value| {
                        !matches!(
                            value.kind(),
                            "value_binding_pattern" | "statements" | "else"
                        )
                    });
                    // `if let rates {` は、同じ名前の変数の中身。
                    let value = value.unwrap_or(name);
                    let ty = value_type(*value, source, enclosing, &|name| known(&types, name));
                    types.add(text(*name), Some(ty));
                }
            }
            "for_statement" => {
                let list = node
                    .child_by_field_name("collection")
                    .map(|list| value_type(list, source, enclosing, &|name| known(&types, name)));
                let element = match list {
                    None | Some(Receiver::Unknown) => Receiver::Unknown,
                    Some(list) => Receiver::Element(Box::new(list)),
                };
                let names = node.child_by_field_name("item").map(bound_names);
                for name in names.unwrap_or_default() {
                    types.add(text(name), Some(element.clone()));
                }
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    types
}

/// 全部のファイルの、消した宣言と同じ名前の宣言と、型の継承とプロパティ。
struct Project<'a> {
    rivals: HashMap<&'a str, Vec<(&'a str, &'a Rival)>>,
    types: Inheritance<'a>,
    /// (型, 名前) → プロパティの型。書き方が食い違えば `None`。
    properties: HashMap<(&'a str, &'a str), Option<&'a Receiver>>,
    targets: Targets<'a>,
}

/// プロパティを辿る段数の上限。
const MAX_PROPERTY_DEPTH: usize = 16;

impl Project<'_> {
    /// 値の型の名前。
    fn type_name(&self, receiver: &Receiver) -> Option<String> {
        self.type_name_within(receiver, 0)
    }

    fn type_name_within(&self, receiver: &Receiver, depth: usize) -> Option<String> {
        if depth > MAX_PROPERTY_DEPTH {
            return None;
        }
        match receiver {
            Receiver::Type(ty) => (!ty.is_empty()).then(|| ty.clone()),
            Receiver::Property(base, name) => {
                let holder = match base.as_ref() {
                    // 大域の変数。
                    Receiver::Type(ty) if ty.is_empty() => String::new(),
                    base => self.type_name_within(base, depth + 1)?,
                };
                let property = {
                    let ancestors = self.types.ancestors(&holder);
                    // 囲む型に無い名前は、大域の変数。
                    let mut holders = ancestors.into_iter().chain([""]);
                    holders
                        .find_map(|ty| self.properties.get(&(ty, name.as_str())))
                        .copied()
                };
                match property {
                    Some(ty) => self.type_name_within(ty?, depth + 1),
                    None => {
                        (INSTANCES.contains(&name.as_str()) && !holder.is_empty()).then_some(holder)
                    }
                }
            }
            Receiver::Element(list) => {
                let list = self.type_name_within(list, depth + 1)?;
                let element = list.strip_prefix('[')?.strip_suffix(']')?.trim();
                let is_name = |c: char| c.is_alphanumeric() || c == '_';
                element.chars().all(is_name).then(|| element.to_owned())
            }
            Receiver::Unknown => None,
        }
    }

    /// `file` の利用が消した宣言を指すか。指さなければ `None`、指すと言い切れるなら `Some(true)`。
    fn points_at(&self, removal: &Removal, file: &Read<File>, one: &Use) -> Option<bool> {
        let declaration = &removal.declaration;
        let name = declaration.name.as_str();
        let owner = declaration.owner.as_deref();
        if one.is_value && declaration.contract.is_some() {
            return None;
        }
        // このファイルから見える、同じ名前の宣言。
        let visible: Vec<&Rival> = self
            .rivals
            .get(name)
            .into_iter()
            .flatten()
            .filter(|(path, rival)| match rival.access {
                _ if *path == file.path => true,
                Access::File => false,
                Access::Module => self.targets.relation(path, &file.path) != Relation::Separate,
                Access::Package | Access::Public => true,
            })
            .map(|(_, rival)| *rival)
            .collect();
        let takes = |parameters: Option<&Parameters>| match (parameters, &one.arguments) {
            (Some(parameters), Some(arguments)) => parameters.may_take(arguments),
            _ => true,
        };
        let parameters = declaration
            .contract
            .as_ref()
            .and_then(|contract| contract.parameters.as_ref());
        if visible.iter().any(|rival| rival.owner.as_deref() == owner) && !takes(parameters) {
            // 残っている同じ名前の宣言の呼び出し。
            return None;
        }
        // 引数の合わない関数と、呼び出せない値は選ばれない。
        let rivals: Vec<&Rival> = visible
            .into_iter()
            .filter(|rival| match &rival.shape {
                Shape::Function(parameters) => takes(parameters.as_ref()),
                Shape::Value(is_callable) => *is_callable || one.arguments.is_none(),
                Shape::Type => true,
            })
            .collect();
        let is_value =
            |rival: &&&Rival| matches!(rival.shape, Shape::Value(_)) && one.arguments.is_none();
        let Some(owner) = owner else {
            return match &one.target {
                Target::Type(is_qualified) if declaration.is_type() => {
                    Some(!is_qualified && rivals.is_empty())
                }
                Target::Bare(_) if declaration.is_type() => Some(rivals.is_empty()),
                Target::Bare(within) => {
                    if rivals
                        .iter()
                        .filter(is_value)
                        .any(|rival| rival.owner.is_none())
                    {
                        // 同じ名前の変数に変えた。
                        return None;
                    }
                    // 型の中の裸の名前は、その型と継承元のメンバーを先に探す。
                    let hides = |rival: &&Rival| match (&rival.owner, within) {
                        (None, _) => true,
                        (Some(_), None) => false,
                        (Some(rival), Some(within)) => {
                            self.types.kinship(within, rival) != Kinship::Unrelated
                        }
                    };
                    Some(!rivals.iter().any(hides) && !STANDARD_FUNCTIONS.contains(&name))
                }
                Target::Member(_) | Target::Implicit(_) | Target::Type(_) => None,
            };
        };
        let is_field = matches!(declaration.kind, "enumerator" | "field");
        let is_static = declaration.contract.is_none() && !is_field;
        let is_retyped = removal.change == Change::Modified;
        let is_mentioned = file.mentions(owner);
        let is_common = COMMON_METHODS.contains(&name);
        // 型 `ty` の値から選ばれうる、同じ名前の別の宣言。
        let kept = |ty: &str| -> Vec<&&Rival> {
            let is_related = |rival: &&&Rival| {
                let holder = rival.owner.as_deref();
                holder.is_some_and(|holder| self.types.kinship(ty, holder) == Kinship::Related)
            };
            rivals.iter().filter(is_related).collect()
        };
        let of_type = |ty: &str, falls_to_global: bool| {
            let kept = kept(ty);
            match self.types.kinship(ty, owner) {
                Kinship::Related if is_retyped => Some(true),
                Kinship::Related if kept.iter().copied().any(|rival| is_value(&rival)) => None,
                Kinship::Related => {
                    let has_global = rivals.iter().any(|rival| rival.owner.is_none());
                    Some(kept.is_empty() && !(falls_to_global && has_global))
                }
                Kinship::Unrelated => None,
                Kinship::Unknown => {
                    let is_suspected = is_mentioned || !is_common && !is_field;
                    (kept.is_empty() && is_suspected).then_some(false)
                }
            }
        };
        match &one.target {
            // case は、型の中でも裸の名前では指せない。
            Target::Bare(Some(_)) if declaration.kind == "enumerator" => None,
            Target::Bare(Some(within)) => of_type(within, true),
            Target::Member(receiver) => match self.type_name(receiver) {
                Some(ty) => of_type(&ty, false),
                // 静的なメンバーは、型の名前から指す。
                None if is_static => None,
                None if is_field => (is_mentioned && !is_retyped).then_some(false),
                None if is_mentioned => Some(rivals.is_empty() && !is_common),
                None => (!is_common).then_some(false),
            },
            Target::Implicit(receiver) => match self.type_name(receiver) {
                Some(ty) => of_type(&ty, false),
                None => (is_mentioned && !is_retyped).then_some(false),
            },
            Target::Type(true) if declaration.is_member_type() => Some(false),
            Target::Bare(None) | Target::Type(_) => None,
        }
    }
}

pub(super) fn judge(
    removals: &Removals,
    files: &[Read<File>],
    versions: &Versions<'_>,
    found: &mut Found<'_>,
) {
    let mut project = Project {
        rivals: HashMap::new(),
        types: Inheritance::default(),
        properties: HashMap::new(),
        targets: Targets::new(versions.dir, versions.new_side),
    };
    for file in files {
        for rival in &file.content.declared {
            let rivals = project.rivals.entry(&rival.name).or_default();
            rivals.push((&file.path, rival));
        }
        for (ty, parent) in &file.content.parents {
            project.types.add(ty, parent.as_deref());
        }
        for (ty, name, value) in &file.content.properties {
            project
                .properties
                .entry((ty, name))
                .and_modify(|known| *known = known.filter(|known| *known == value))
                .or_insert(Some(value));
        }
    }
    for file in files {
        for one in &file.content.uses {
            for (index, removal) in removals.named(Tracked::Swift, &one.name) {
                let relation = project.targets.relation(&removal.old_path, &file.path);
                if relation == Relation::Separate
                    && !file.content.sees_internals
                    && !removal.declaration.crosses_modules
                {
                    continue;
                }
                if let Some(is_certain) = project.points_at(removal, file, one) {
                    let is_certain = is_certain && !file.content.is_broken;
                    found.add(index, &file.path, &one.site, is_certain);
                }
            }
        }
    }
}
