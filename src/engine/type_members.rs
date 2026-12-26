//! 型に書いた、値を持つメンバー (フィールド・プロパティ・定数・列挙子) を読む。
//!
//! シンボルにはならないので、名前や型を変えても、シンボルの比較には現れない。旧新で比べて、別のファイルに
//! 残った利用を探すために使う。メソッドと、型の中の型は、シンボルとして別に扱う。

use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};

#[cfg(test)]
mod tests;

/// メンバーの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Kind {
    Field,
    Constant,
    Enumerator,
    /// 型の外の名前としても使える列挙子 (C と、C++ の `enum`)。
    OpenEnumerator,
    /// 引数の無いメソッドとして読むもの (Java の `record` の成分と、Ruby の `attr_reader`)。
    Accessor,
}

/// 別のファイルから使える範囲。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Access {
    /// 宣言した型かファイルの中だけ。
    Hidden,
    /// 継承した型の中。
    Derived,
    /// 同じフォルダのファイル (Go の小文字の名前)。
    Package,
    Anywhere,
}

/// 値を持つメンバー 1 つ。
#[derive(Clone, Debug)]
pub(crate) struct Member<'t> {
    /// 囲む型の名前。外側から並べる。フィールドに直に書いた名前の無い型は、`Order.rate` とする。
    pub(crate) owner: Vec<String>,
    pub(crate) name: String,
    /// 名前の節。
    pub(crate) at: Node<'t>,
    pub(crate) kind: Kind,
    pub(crate) access: Access,
    /// 型の名前で指すか。
    pub(crate) is_static: bool,
    /// 書いた型。書いていなければ `None`。
    pub(crate) ty: Option<String>,
    /// 型を書いた節。
    pub(crate) ty_at: Option<Node<'t>>,
    /// 基底のメンバーを上書きするか。消しても、基底のものが残る。
    pub(crate) is_override: bool,
}

/// ファイル 1 つの、型とメンバー。
#[derive(Default)]
pub(crate) struct TypeMembers<'t> {
    /// 宣言した型の名前。外側から並べる。
    pub(crate) types: Vec<Vec<String>>,
    /// そのうち、構文エラーを含む宣言。
    pub(crate) broken: Vec<Vec<String>>,
    pub(crate) members: Vec<Member<'t>>,
    /// ほかの型に足したプロパティ (型, 名前)。Kotlin の `val Rate.percent`。
    pub(crate) extensions: Vec<(String, String)>,
}

/// 型の宣言の節。
fn type_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Java => &[
            "annotation_type_declaration",
            "class_declaration",
            "enum_declaration",
            "interface_declaration",
            "record_declaration",
        ],
        LangId::Kotlin => &[
            "class_declaration",
            "companion_object",
            "object_declaration",
        ],
        LangId::CSharp => &[
            "class_declaration",
            "enum_declaration",
            "interface_declaration",
            "record_declaration",
            "struct_declaration",
        ],
        LangId::Swift => &["class_declaration", "protocol_declaration"],
        LangId::Php => &[
            "class_declaration",
            "enum_declaration",
            "interface_declaration",
            "trait_declaration",
        ],
        LangId::Ruby => &["class", "module"],
        LangId::Go => &["struct_type", "type_spec"],
        LangId::C => &["enum_specifier", "struct_specifier", "union_specifier"],
        LangId::Cpp => &[
            "class_specifier",
            "enum_specifier",
            "struct_specifier",
            "union_specifier",
        ],
        LangId::Zig => &[
            "enum_declaration",
            "struct_declaration",
            "union_declaration",
        ],
        LangId::Javascript => &["class", "class_declaration"],
        // 公開の形を並べる専用の signature がある (Rust: #270・#276・#277、TypeScript: #286)。
        LangId::Rust | LangId::Typescript | LangId::Tsx => &[],
        // クラスの本体の外でも属性を足せるので、`impact::removed::python` が別に読む。
        LangId::Python => &[],
        LangId::Bash | LangId::Xojo => &[],
    }
}

/// メンバーの宣言の節。
fn member_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Java => &["constant_declaration", "enum_constant", "field_declaration"],
        LangId::Kotlin => &["enum_entry", "property_declaration"],
        LangId::CSharp => &[
            "enum_member_declaration",
            "event_field_declaration",
            "field_declaration",
            "property_declaration",
        ],
        LangId::Swift => &[
            "enum_entry",
            "property_declaration",
            "protocol_property_declaration",
        ],
        LangId::Php => &["const_declaration", "enum_case", "property_declaration"],
        LangId::Go => &["field_declaration"],
        LangId::C | LangId::Cpp => &["enumerator", "field_declaration"],
        LangId::Zig => &["container_field"],
        LangId::Javascript => &["field_definition"],
        LangId::Ruby => &["call"],
        LangId::Rust | LangId::Typescript | LangId::Tsx => &[],
        LangId::Python | LangId::Bash | LangId::Xojo => &[],
    }
}

/// 中に書いた型とメンバーが、外の型のものではない節 (関数の本体や、名前の無いクラス)。
fn is_closed(lang: LangId, kind: &str) -> bool {
    match lang {
        LangId::Java => matches!(
            kind,
            "block" | "constructor_declaration" | "lambda_expression" | "method_declaration"
        ),
        LangId::Kotlin => matches!(
            kind,
            "anonymous_initializer"
                | "function_declaration"
                | "getter"
                | "lambda_literal"
                | "secondary_constructor"
                | "setter"
        ),
        LangId::CSharp => matches!(
            kind,
            "constructor_declaration"
                | "destructor_declaration"
                | "indexer_declaration"
                | "method_declaration"
                | "operator_declaration"
        ),
        LangId::Swift => matches!(
            kind,
            "deinit_declaration"
                | "function_declaration"
                | "init_declaration"
                | "subscript_declaration"
        ),
        LangId::Php => matches!(kind, "compound_statement" | "function_definition"),
        LangId::Ruby => matches!(kind, "method" | "singleton_method"),
        LangId::Go => matches!(kind, "function_declaration" | "method_declaration"),
        LangId::C | LangId::Cpp => matches!(kind, "function_definition" | "compound_statement"),
        LangId::Zig => matches!(kind, "block" | "function_declaration"),
        LangId::Javascript => matches!(kind, "statement_block"),
        LangId::Rust
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Python
        | LangId::Bash
        | LangId::Xojo => true,
    }
}

/// 本体に直に書いた `kind` の節を、[`read`] がメンバーとして読むか。
pub(crate) fn is_member(lang: LangId, kind: &str) -> bool {
    // Ruby の `attr_reader` は、ほかの呼び出しと節の種類で区別できない。
    lang != LangId::Ruby && member_kinds(lang).contains(&kind)
}

pub(crate) fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

fn child_of<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    children(node)
        .into_iter()
        .find(|child| kinds.contains(&child.kind()))
}

/// 開いている型。
struct Open<'t> {
    depth: usize,
    node: Node<'t>,
    path: Vec<String>,
    /// C++ の `private:` のような、続くメンバーの範囲。
    access: Access,
    /// 名前で指せない型の中か。
    is_hidden: bool,
}

struct Reader<'t> {
    lang: LangId,
    source: &'t [u8],
    open: Vec<Open<'t>>,
    found: TypeMembers<'t>,
}

/// ファイルの型と、値を持つメンバー。
pub(crate) fn read<'t>(lang: LangId, root: Node<'t>, source: &'t [u8]) -> TypeMembers<'t> {
    let mut reader = Reader {
        lang,
        source,
        open: Vec::new(),
        found: TypeMembers::default(),
    };
    if type_kinds(lang).is_empty() {
        return reader.found;
    }
    let mut parents: Vec<Node<'t>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        while reader.open.last().is_some_and(|open| open.depth >= depth) {
            reader.open.pop();
        }
        parents.truncate(depth);
        let parent = parents.last().copied();
        parents.push(node);
        let kind = node.kind();
        if is_closed(lang, kind) {
            if lang == LangId::Php && kind == "compound_statement" {
                // 名前空間の波括弧の中は、ファイルの直下と同じ。
                let is_namespace =
                    parent.is_some_and(|parent| parent.kind() == "namespace_definition");
                return ControlFlow::Continue(if is_namespace {
                    Walk::Descend
                } else {
                    Walk::Skip
                });
            }
            return ControlFlow::Continue(Walk::Skip);
        }
        if type_kinds(lang).contains(&kind) {
            // Go の型の名前は、`struct` の外に書く。
            if kind != "struct_type" || parent.is_some_and(|parent| parent.kind() != "type_spec") {
                let field = parents.iter().rev().skip(1);
                let mut field = field.take_while(|outer| !type_kinds(lang).contains(&outer.kind()));
                let field = field.find(|outer| member_kinds(lang).contains(&outer.kind()));
                reader.enter(node, depth, parent, field.copied());
            }
            return ControlFlow::Continue(Walk::Descend);
        }
        if reader.open.is_empty() {
            if lang == LangId::Kotlin && kind == "property_declaration" {
                reader.extension(node);
                return ControlFlow::Continue(Walk::Skip);
            }
            return ControlFlow::Continue(Walk::Descend);
        }
        ControlFlow::Continue(if reader.member(node, parent) {
            Walk::Skip
        } else {
            Walk::Descend
        })
    });
    reader.found
}

impl<'t> Reader<'t> {
    fn text(&self, node: Node<'_>) -> &'t str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// 名前の綴り。引用符と、Ruby の `:`、PHP の `$` は除く。
    fn name(&self, node: Node<'_>) -> String {
        let text = self.text(node).trim();
        let text = match self.lang {
            LangId::Kotlin | LangId::Swift => text.trim_matches('`'),
            LangId::Ruby => text.trim_matches([':', '"', '\'']),
            LangId::Php => text.trim_start_matches('$'),
            LangId::CSharp => text.trim_start_matches('@'),
            _ => text,
        };
        normalize_identifier(self.lang, text).into_owned()
    }

    /// 空白を除いた型の綴り。中に書いた本体は、そのメンバーとして読むので除く。
    fn ty(&self, node: Node<'_>) -> String {
        let text = self.text(node);
        let head = text.split('{').next().unwrap_or_default();
        head.split_whitespace().collect()
    }

    fn words(&self, node: Node<'t>, kinds: &[&str]) -> Vec<&'t str> {
        let own = children(node).into_iter();
        own.filter(|child| kinds.contains(&child.kind()))
            .flat_map(|child| self.text(child).split_whitespace())
            .collect()
    }

    /// 型の中を読み始める。`field` は、型を直に書いたフィールド。
    fn enter(
        &mut self,
        node: Node<'t>,
        depth: usize,
        parent: Option<Node<'t>>,
        field: Option<Node<'t>>,
    ) {
        let name = self.type_name(node, parent);
        let outer = self.open.last();
        let mut is_hidden = outer.is_some_and(|outer| outer.is_hidden);
        let mut path = outer.map_or_else(Vec::new, |outer| outer.path.clone());
        let is_nested = !path.is_empty();
        let is_enum = node.kind() == "enum_specifier";
        match name {
            Some(names) => path.extend(names),
            None if is_nested => match field.and_then(|field| self.field_name(field)) {
                Some(field) if !is_enum => {
                    let outer = path.last().map_or("", String::as_str);
                    path.push(format!("{outer}.{field}"));
                }
                // 名前の無い構造体と共用体のメンバーは、囲む型のものになる (C と C++)。
                _ => is_hidden |= !matches!(self.lang, LangId::C | LangId::Cpp),
            },
            None => is_hidden |= !is_enum,
        }
        let words = self.words(node, &["modifier", "modifiers"]);
        is_hidden |= words.contains(&"private") || words.contains(&"fileprivate");
        let access = match (self.lang, node.kind()) {
            (LangId::Cpp, "class_specifier") | (LangId::CSharp, "class_declaration") => {
                Access::Hidden
            }
            (LangId::CSharp, "record_declaration" | "struct_declaration") => Access::Hidden,
            // 型の中の `enum` の列挙子は、その `enum` を書いた範囲と同じ所から使える。
            (LangId::Cpp, "enum_specifier") => outer.map_or(Access::Anywhere, |outer| outer.access),
            _ => Access::Anywhere,
        };
        if !is_hidden && !path.is_empty() {
            if node.has_error() {
                self.found.broken.push(path.clone());
            }
            if !self.found.types.contains(&path) {
                self.found.types.push(path.clone());
            }
        }
        self.open.push(Open {
            depth,
            node,
            path,
            access,
            is_hidden,
        });
        self.header(node);
    }

    /// 型を直に書いたフィールドの、最初の名前。
    fn field_name(&self, field: Node<'t>) -> Option<String> {
        let name = match self.lang {
            LangId::C | LangId::Cpp => field.child_by_field_name("declarator").and_then(data_name),
            LangId::Go | LangId::Zig => field.child_by_field_name("name"),
            _ => None,
        };
        name.map(|name| self.name(name))
    }

    /// 型の名前。`None` は、名前の無い型。
    fn type_name(&self, node: Node<'t>, parent: Option<Node<'t>>) -> Option<Vec<String>> {
        let field = node.child_by_field_name("name");
        let one = |name: Node<'t>| Some(vec![self.name(name)]);
        match self.lang {
            LangId::Kotlin => {
                // `companion object` のメンバーは、囲む型の名前で指す。
                if node.kind() == "companion_object" {
                    return Some(Vec::new());
                }
                child_of(node, &["type_identifier"]).and_then(one)
            }
            LangId::Zig => {
                let parent = parent.filter(|parent| parent.kind() == "variable_declaration")?;
                child_of(parent, &["identifier"]).and_then(one)
            }
            LangId::C | LangId::Cpp => {
                if let Some(name) = field {
                    // `Rate<int>` は、特殊化したテンプレート。
                    let name = name.child_by_field_name("name").unwrap_or(name);
                    return one(name);
                }
                let parent = parent.filter(|parent| parent.kind() == "type_definition")?;
                child_of(parent, &["type_identifier"]).and_then(one)
            }
            LangId::Ruby | LangId::Swift => {
                let name = field?;
                let parts = self.text(name).split("::").flat_map(|part| part.split('.'));
                Some(parts.map(|part| part.trim().to_owned()).collect())
            }
            _ => field.and_then(one),
        }
    }

    /// 見出しに書いたメンバー。
    fn header(&mut self, node: Node<'t>) {
        match (self.lang, node.kind()) {
            (LangId::Kotlin, "class_declaration") => {
                let list = child_of(node, &["primary_constructor"]).map(children);
                for parameter in list.unwrap_or_default() {
                    let mut cursor = parameter.walk();
                    let is_property = parameter
                        .children(&mut cursor)
                        .any(|child| matches!(child.kind(), "val" | "var"));
                    let parts = children(parameter);
                    let name = parts.iter().find(|part| part.kind() == "simple_identifier");
                    let (true, Some(name)) = (is_property, name) else {
                        continue;
                    };
                    let ty = parts
                        .iter()
                        .skip_while(|part| *part != name)
                        .nth(1)
                        .copied();
                    let words = self.words(parameter, &["modifiers"]);
                    self.add(*name, Kind::Field, ty, &words, false);
                }
            }
            (LangId::CSharp, "record_declaration") => {
                let list = child_of(node, &["parameter_list"]).map(children);
                for parameter in list.unwrap_or_default() {
                    if let Some(name) = parameter.child_by_field_name("name") {
                        let ty = parameter.child_by_field_name("type");
                        self.add(name, Kind::Field, ty, &["public"], false);
                    }
                }
            }
            (LangId::Java, "record_declaration") => {
                let list = node.child_by_field_name("parameters").map(children);
                for parameter in list.unwrap_or_default() {
                    let declarator = child_of(parameter, &["variable_declarator"]);
                    let name = parameter
                        .child_by_field_name("name")
                        .or_else(|| declarator?.child_by_field_name("name"));
                    if let Some(name) = name {
                        let ty = parameter.child_by_field_name("type");
                        self.add(name, Kind::Accessor, ty, &[], false);
                    }
                }
            }
            _ => {}
        }
    }

    /// `node` がメンバーか。メンバーなら読む。中へは降りない。
    fn member(&mut self, node: Node<'t>, parent: Option<Node<'t>>) -> bool {
        let kind = node.kind();
        let field = |name| node.child_by_field_name(name);
        if self.lang == LangId::Cpp && kind == "access_specifier" {
            let is_base = parent.is_some_and(|parent| parent.kind() == "base_class_clause");
            if let Some(open) = self.open.last_mut().filter(|_| !is_base) {
                open.access = match node.utf8_text(self.source).unwrap_or_default() {
                    "public" => Access::Anywhere,
                    "protected" => Access::Derived,
                    _ => Access::Hidden,
                };
            }
            return true;
        }
        if self.lang == LangId::Php && kind == "method_declaration" {
            self.promoted(node);
            return true;
        }
        if self.lang == LangId::Javascript && kind == "method_definition" {
            self.assigned(node);
            return true;
        }
        if self.lang == LangId::Ruby {
            return kind == "call" && self.attributes(node, parent);
        }
        if !member_kinds(self.lang).contains(&kind) {
            return false;
        }
        match self.lang {
            LangId::Java => {
                let words = self.words(node, &["modifiers"]);
                if kind == "enum_constant" {
                    if let Some(name) = field("name") {
                        self.add(name, Kind::Enumerator, None, &words, true);
                    }
                    return true;
                }
                let is_constant = kind == "constant_declaration" || words.contains(&"static");
                let mut cursor = node.walk();
                for declarator in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some(name) = declarator.child_by_field_name("name") {
                        let ty = field("type");
                        self.add(name, Kind::Field, ty, &words, is_constant);
                    }
                }
            }
            LangId::Kotlin => {
                if kind == "enum_entry" {
                    if let Some(name) = child_of(node, &["simple_identifier"]) {
                        self.add(name, Kind::Enumerator, None, &[], true);
                    }
                    return true;
                }
                let words = self.words(node, &["modifiers"]);
                let own = self.open.last();
                let is_static = own.is_some_and(|open| open.node.kind() != "class_declaration");
                let declared = child_of(node, &["variable_declaration"]);
                let name = declared.and_then(|declared| {
                    let parts = children(declared);
                    let name = parts
                        .iter()
                        .position(|part| part.kind() == "simple_identifier")?;
                    Some((parts[name], parts.get(name + 1).copied()))
                });
                if self.extension(node) {
                    return true;
                }
                if let Some((name, ty)) = name {
                    self.add(name, Kind::Field, ty, &words, is_static);
                }
            }
            LangId::CSharp => {
                let words = self.words(node, &["modifier"]);
                let is_static = words.contains(&"static") || words.contains(&"const");
                if kind == "enum_member_declaration" {
                    if let Some(name) = field("name") {
                        self.add(name, Kind::Enumerator, None, &["public"], true);
                    }
                    return true;
                }
                if let Some(name) = field("name") {
                    // `int INamed.Size => 1` は、interface を通してだけ使える。
                    if child_of(node, &["explicit_interface_specifier"]).is_none() {
                        self.add(name, Kind::Field, field("type"), &words, is_static);
                    }
                    return true;
                }
                let declaration = child_of(node, &["variable_declaration"]);
                let ty = declaration.and_then(|one| one.child_by_field_name("type"));
                for part in declaration.map_or_else(Vec::new, children) {
                    if part.kind() == "variable_declarator"
                        && let Some(name) = part.child_by_field_name("name")
                    {
                        self.add(name, Kind::Field, ty, &words, is_static);
                    }
                }
            }
            LangId::Php => {
                let words = self.words(
                    node,
                    &["static_modifier", "visibility_modifier", "final_modifier"],
                );
                if kind == "enum_case" {
                    if let Some(name) = field("name") {
                        self.add(name, Kind::Enumerator, None, &words, true);
                    }
                    return true;
                }
                let is_constant = kind == "const_declaration";
                for element in children(node) {
                    let name = match element.kind() {
                        "const_element" => children(element).first().copied(),
                        "property_element" => element.child_by_field_name("name"),
                        _ => None,
                    };
                    let kind = match is_constant {
                        true => Kind::Constant,
                        false => Kind::Field,
                    };
                    if let Some(name) = name {
                        let is_static = is_constant || words.contains(&"static");
                        self.add(name, kind, field("type"), &words, is_static);
                    }
                }
            }
            LangId::Go => {
                let mut cursor = node.walk();
                let names: Vec<_> = node.children_by_field_name("name", &mut cursor).collect();
                for name in &names {
                    self.add(*name, Kind::Field, field("type"), &[], false);
                }
                let has_body = field("type").is_some_and(|ty| self.text(ty).contains('{'));
                if names.is_empty()
                    && let Some(mut ty) = field("type")
                {
                    // 埋め込んだ型は、型の名前がフィールドの名前になる。
                    while let Some(inner) = ty
                        .child_by_field_name("name")
                        .or_else(|| ty.child_by_field_name("type"))
                    {
                        ty = inner;
                    }
                    self.add(ty, Kind::Field, Some(ty), &[], false);
                }
                return !has_body;
            }
            LangId::C | LangId::Cpp => {
                if kind == "enumerator" {
                    let is_scoped = self.open.last().is_some_and(|open| {
                        let mut cursor = open.node.walk();
                        open.node
                            .children(&mut cursor)
                            .any(|child| matches!(child.kind(), "class" | "struct"))
                    });
                    let kind = match is_scoped {
                        true => Kind::Enumerator,
                        false => Kind::OpenEnumerator,
                    };
                    if let Some(name) = field("name") {
                        self.push(name, kind, None, None, true, false);
                    }
                    return true;
                }
                // 型だけを書いた宣言と、名前の無い共用体は、中を読む。
                let mut cursor = node.walk();
                let declarators: Vec<_> = node
                    .children_by_field_name("declarator", &mut cursor)
                    .collect();
                let words = self.words(node, &["storage_class_specifier"]);
                // 展開しないマクロの名前を、型と読んだもの。
                let is_misread = children(node).iter().any(Node::is_error);
                for declarator in &declarators {
                    if let Some(name) = data_name(*declarator) {
                        let is_static = words.contains(&"static");
                        let shape = self.text(*declarator).replace(self.text(name), "");
                        let shape: String = shape.split_whitespace().collect();
                        let ty = field("type").filter(|_| !is_misread);
                        let ty = ty.map(|ty| (format!("{}{shape}", self.ty(ty)), ty));
                        self.push(name, Kind::Field, ty, None, is_static, false);
                    }
                }
                let has_body =
                    field("type").is_some_and(|ty| ty.child_by_field_name("body").is_some());
                return !has_body;
            }
            LangId::Zig => {
                let owner = self.open.last().map_or("", |open| open.node.kind());
                if let Some(name) = field("name").filter(|name| self.text(*name) != "_") {
                    let (kind, is_static) = match owner {
                        "enum_declaration" => (Kind::Enumerator, true),
                        _ => (Kind::Field, false),
                    };
                    self.add(name, kind, field("type"), &[], is_static);
                }
                return !field("type").is_some_and(|ty| self.text(ty).contains('{'));
            }
            LangId::Javascript => {
                let mut cursor = node.walk();
                let is_static = node
                    .children(&mut cursor)
                    .any(|child| child.kind() == "static");
                let name = field("property").filter(|name| name.kind() == "property_identifier");
                if let Some(name) = name {
                    self.add(name, Kind::Field, None, &[], is_static);
                }
            }
            LangId::Swift => {
                let words = self.words(node, &["modifiers"]);
                let is_static = words.contains(&"static") || words.contains(&"class");
                let is_case = kind == "enum_entry";
                let mut cursor = node.walk();
                let names: Vec<_> = node.children_by_field_name("name", &mut cursor).collect();
                for pattern in names {
                    let bound = pattern.child_by_field_name("bound_identifier");
                    let name = bound.unwrap_or(pattern);
                    let kind = match is_case {
                        true => Kind::Enumerator,
                        false => Kind::Field,
                    };
                    self.add(name, kind, None, &words, is_static || is_case);
                }
            }
            LangId::Ruby
            | LangId::Rust
            | LangId::Typescript
            | LangId::Tsx
            | LangId::Python
            | LangId::Bash
            | LangId::Xojo => {}
        }
        true
    }

    /// `val Rate.percent` なら、足した型と名前。
    fn extension(&mut self, node: Node<'t>) -> bool {
        let parts = children(node);
        let Some(at) = parts
            .iter()
            .position(|part| part.kind() == "variable_declaration")
        else {
            return false;
        };
        let ty = parts[..at].iter().rfind(|part| part.kind() == "user_type");
        let ty = ty.and_then(|ty| {
            let mut names = children(*ty).into_iter();
            names.rfind(|part| part.kind() == "type_identifier")
        });
        let name = child_of(parts[at], &["simple_identifier"]);
        let Some((ty, name)) = ty.zip(name) else {
            return false;
        };
        let added = (self.name(ty), self.name(name));
        self.found.extensions.push(added);
        true
    }

    /// PHP の `__construct(public int $percent)`。
    fn promoted(&mut self, method: Node<'t>) {
        let parameters = method.child_by_field_name("parameters").map(children);
        for parameter in parameters.unwrap_or_default() {
            if parameter.kind() != "property_promotion_parameter" {
                continue;
            }
            if let Some(name) = parameter.child_by_field_name("name") {
                let words = self.words(parameter, &["visibility_modifier"]);
                let ty = parameter.child_by_field_name("type");
                self.add(name, Kind::Field, ty, &words, false);
            }
        }
    }

    /// JavaScript のメソッドの中の `this.percent = …`。
    fn assigned(&mut self, method: Node<'t>) {
        let Some(body) = method.child_by_field_name("body") else {
            return;
        };
        let mut names = Vec::new();
        let _: ControlFlow<()> = walk_preorder(body, Children::Named, |node, _| {
            // `this` を外側から引き継がないもの。
            if matches!(
                node.kind(),
                "class" | "class_declaration" | "function_declaration" | "function_expression"
            ) {
                return ControlFlow::Continue(Walk::Skip);
            }
            if node.kind() == "assignment_expression" {
                let left = node.child_by_field_name("left");
                let object = left.and_then(|left| left.child_by_field_name("object"));
                let name = left.and_then(|left| left.child_by_field_name("property"));
                if object.is_some_and(|object| object.kind() == "this") {
                    names.extend(name.filter(|name| name.kind() == "property_identifier"));
                }
            }
            ControlFlow::Continue(Walk::Descend)
        });
        for name in names {
            self.add(name, Kind::Field, None, &[], false);
        }
    }

    /// Ruby の `attr_reader :percent`。`private` の後ろに書いたものは読まない。
    fn attributes(&mut self, call: Node<'t>, parent: Option<Node<'t>>) -> bool {
        let is_direct = parent.is_some_and(|parent| parent.kind() == "body_statement");
        let method = call
            .child_by_field_name("method")
            .map(|name| self.text(name));
        let Some("attr" | "attr_accessor" | "attr_reader") = method.filter(|_| is_direct) else {
            return true;
        };
        let own = self.open.last().map(|open| open.node);
        let section = own.and_then(|own| own.child_by_field_name("body"));
        // 引数を付けずに書いた `private` は、後に続く宣言に効く。
        let mut is_hidden = false;
        for sibling in section.map_or_else(Vec::new, children) {
            if sibling.start_byte() >= call.start_byte() {
                break;
            }
            if sibling.kind() == "identifier" {
                match self.text(sibling) {
                    "private" | "protected" => is_hidden = true,
                    "public" => is_hidden = false,
                    _ => {}
                }
            }
        }
        let arguments = call.child_by_field_name("arguments").map(children);
        for argument in arguments.unwrap_or_default() {
            if !is_hidden && matches!(argument.kind(), "simple_symbol" | "string") {
                self.add(argument, Kind::Accessor, None, &[], false);
            }
        }
        true
    }

    fn add(
        &mut self,
        name: Node<'t>,
        kind: Kind,
        ty: Option<Node<'t>>,
        words: &[&str],
        is_static: bool,
    ) {
        let ty = ty.map(|ty| (self.ty(ty), ty));
        let is_override = words.contains(&"override");
        let access = self.access(words, self.text(name));
        self.push(name, kind, ty, Some(access), is_static, is_override);
    }

    fn push(
        &mut self,
        name: Node<'t>,
        kind: Kind,
        ty: Option<(String, Node<'t>)>,
        access: Option<Access>,
        is_static: bool,
        is_override: bool,
    ) {
        let text = self.name(name);
        let Some(open) = self.open.last().filter(|_| !text.is_empty()) else {
            return;
        };
        let access = access.unwrap_or(open.access);
        self.found.members.push(Member {
            owner: open.path.clone(),
            name: text,
            at: name,
            kind,
            access: if open.is_hidden {
                Access::Hidden
            } else {
                access
            },
            is_static,
            ty_at: ty.as_ref().map(|(_, at)| *at),
            ty: ty.map(|(ty, _)| ty),
            is_override,
        });
    }

    fn access(&self, words: &[&str], name: &str) -> Access {
        // `private(set)` は、読む側の範囲を狭めない。
        let has = |word: &str| words.contains(&word);
        let is_first = |test: fn(char) -> bool| name.chars().next().is_some_and(test);
        match self.lang {
            LangId::Go if !is_first(char::is_uppercase) => Access::Package,
            LangId::CSharp => {
                let default = self.open.last().map_or(Access::Hidden, |open| open.access);
                match () {
                    () if has("public") || has("internal") => Access::Anywhere,
                    () if has("protected") => Access::Derived,
                    () if has("private") => Access::Hidden,
                    () => default,
                }
            }
            _ if has("private") || has("fileprivate") => Access::Hidden,
            // 同じパッケージの、ほかのファイルからも使える。
            LangId::Java => Access::Anywhere,
            _ if has("protected") => Access::Derived,
            _ => Access::Anywhere,
        }
    }
}

/// C と C++ の宣言子が、関数ではなく値なら、その名前。
fn data_name(declarator: Node<'_>) -> Option<Node<'_>> {
    let mut node = declarator;
    let mut is_function = false;
    loop {
        match node.kind() {
            "field_identifier" => return (!is_function).then_some(node),
            // `int (*cb)(int)` は、関数を指すポインター。
            "function_declarator" => is_function = true,
            "parenthesized_declarator" => is_function = false,
            _ => {}
        }
        let inner = node.child_by_field_name("declarator");
        node = inner.or_else(|| children(node).last().copied())?;
    }
}
