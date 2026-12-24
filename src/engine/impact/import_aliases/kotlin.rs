//! Kotlin の `import demo.convert as conv`。

use std::borrow::Cow;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{AliasImport, Changed, Position, Sources, Uses, is_type};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};

pub(super) const IMPORTS: &[&str] = &["package_header", "import_list", "import_header"];

/// メンバーを持つ型の宣言と、その本体。
const TYPES: &[&str] = &[
    "class_declaration",
    "object_declaration",
    "companion_object",
];
const TYPE_BODIES: &[&str] = &["class_body", "enum_class_body"];
/// Kotlin から取り込める、Java の型の宣言と、その本体。
const JAVA_TYPES: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "annotation_type_declaration",
];
const JAVA_TYPE_BODIES: &[&str] = &[
    "class_body",
    "interface_body",
    "enum_body",
    "enum_body_declarations",
    "annotation_type_body",
];

/// 直下に、宣言した名前の識別子を持つノード。
const DECLARATIONS: &[&str] = &[
    "function_declaration",
    "class_declaration",
    "object_declaration",
    "companion_object",
    "type_alias",
    "variable_declaration",
    "parameter",
    "parameter_with_optional_type",
    "enum_entry",
    "type_parameter",
    "type_constraint",
    "catch_block",
];

/// 点でつないだ名前。
type Path<'a> = Vec<Cow<'a, str>>;

/// `demo.Rates.Companion.convert` の、最後の名前の前まで。
pub(super) struct Origin<'a>(Path<'a>);

pub(super) fn read<'a>(
    ancestors: &[Node<'_>],
    name: Node<'_>,
    source: &'a [u8],
) -> Option<AliasImport<'a>> {
    let &[.., header, path] = ancestors else {
        return None;
    };
    if header.kind() != "import_header" || path.kind() != "identifier" {
        return None;
    }
    let alias = child(header, &["import_alias"])?.named_child(0)?;
    let mut qualifier = segments(path, source);
    // `demo.Rates.convert` の `Rates` は、取り込む名前ではない。
    let imported = qualifier
        .pop()
        .filter(|_| name.end_byte() == path.end_byte())?;
    let local = text(alias, source);
    (local != imported).then_some(AliasImport {
        local,
        scope: 0..source.len(),
        origin: super::Origin::Kotlin(Origin(qualifier)),
    })
}

impl Origin<'_> {
    pub(super) fn uses(&self, changed: &Changed<'_>, sources: &mut Sources<'_>) -> Option<Uses> {
        if !matches!(changed.context.lang_id, LangId::Kotlin | LangId::Java) {
            return None;
        }
        let places = sources
            .changed(changed)
            .map(|(tree, source, lang)| Places::read(tree.root_node(), source, *lang, changed.name))
            .unwrap_or_default();
        let imports = |types: bool| {
            changed.kinds.iter().any(|kind| is_type(kind) == types)
                && places.may_be(&self.0, changed.member, types)
        };
        let (function, class) = (imports(false), imports(true));
        let uses = Uses {
            call: function || class,
            member: function && changed.may_have_receiver(),
            name: class,
        };
        (uses != Uses::default()).then_some(uses)
    }
}

/// 変えたファイルで、同じ名前を宣言している場所。
#[derive(Default)]
struct Places<'a> {
    source: &'a [u8],
    /// ファイルのパッケージ。読めなければ `None`。
    package: Option<Path<'a>>,
    /// 宣言ごとの、それを囲む型の名前と、いちばん内側が object か。読めなければ空。
    owners: Vec<(Path<'a>, bool)>,
}

impl<'a> Places<'a> {
    fn read(root: Node<'_>, source: &'a [u8], lang: LangId, name: &str) -> Self {
        let mut package = None;
        let mut owners = Vec::new();
        let mut types: Vec<(usize, Cow<'a, str>, bool)> = Vec::new();
        let (type_kinds, bodies) = match lang {
            LangId::Java => (JAVA_TYPES, JAVA_TYPE_BODIES),
            _ => (TYPES, TYPE_BODIES),
        };
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            while types.last().is_some_and(|&(start, ..)| start >= depth) {
                types.pop();
            }
            let kind = node.kind();
            let is_type = type_kinds.contains(&kind);
            if is_type || matches!(kind, "function_declaration" | "method_declaration") {
                let declared = node
                    .child_by_field_name("name")
                    .or_else(|| child(node, &["simple_identifier", "type_identifier"]))
                    .map_or(Cow::Borrowed("Companion"), |name| text(name, source));
                if declared == name {
                    let path = types.iter().map(|(_, name, _)| name.clone()).collect();
                    owners.push((path, types.last().is_some_and(|&(.., object)| object)));
                }
                if is_type {
                    let is_object = matches!(kind, "object_declaration" | "companion_object");
                    types.push((depth, declared, is_object));
                }
            } else if matches!(kind, "package_header" | "package_declaration") {
                let path = child(node, &["identifier", "scoped_identifier"]);
                package = path.filter(|_| !node.has_error()).map(|path| match lang {
                    LangId::Java => java_path(path, source),
                    _ => segments(path, source),
                });
            }
            let inside = depth == 0 || is_type || bodies.contains(&kind);
            ControlFlow::Continue(if inside { Walk::Descend } else { Walk::Skip })
        });
        let has_error = root.has_error();
        if has_error {
            // 囲む型を取り違えうる。
            owners.clear();
        }
        // `package` の行が無ければ、名前の無いパッケージになる。
        if !has_error || memchr::memmem::find(source, b"package").is_none() {
            package.get_or_insert_default();
        }
        Self {
            source,
            package,
            owners,
        }
    }

    /// `qualifier` に続けて書いた名前が、この中の宣言でありうるか。
    fn may_be(&self, qualifier: &[Cow<'_, str>], member: Option<bool>, is_type: bool) -> bool {
        let Some(package) = &self.package else {
            return true;
        };
        let Some(inside) = qualifier.strip_prefix(package.as_slice()) else {
            return false;
        };
        // クラスのメンバーは、それを継いだ object の名前で取り込める。
        let is_inherited = |is_member: bool, in_object: bool| {
            !is_type && is_member && !in_object && !inside.is_empty()
        };
        if self.owners.is_empty() {
            // 囲む型の名前がどこにも出てこないファイルは、その中に宣言を持たない。
            return is_inherited(member == Some(true), false)
                || inside.iter().all(|name| self.mentions(name));
        }
        self.owners.iter().any(|(owners, in_object)| {
            let is_member = !owners.is_empty();
            member.is_none_or(|member| member == is_member)
                && (owners.as_slice() == inside || is_inherited(is_member, *in_object))
        })
    }

    fn mentions(&self, name: &str) -> bool {
        // 名前を省いた companion object。
        let name = if name == "Companion" {
            "companion"
        } else {
            name
        };
        memchr::memmem::find(self.source, name.as_bytes()).is_some()
    }
}

/// 別名 `name` と同じ綴りの識別子 `node` の使われ方。変えた宣言を指さない名前なら `None`。
pub(super) fn position(
    node: Node<'_>,
    parent: Node<'_>,
    name: &str,
    type_parameters: &TypeParameters<'_>,
) -> Option<Position> {
    match parent.kind() {
        kind if DECLARATIONS.contains(&kind) => None,
        // 後ろの識別子は既定値。
        "class_parameter" if child(parent, &["simple_identifier"]) == Some(node) => None,
        "value_argument" if is_label(node, parent) => None,
        // `pkg.conv` は、別名を使わずに書いた型。
        "user_type" if parent.named_child(0) != Some(node) => None,
        "user_type" | "function_type" if type_parameters.hide(name) && is_bare_type(parent) => None,
        "navigation_suffix" => Some(Position::Member),
        "call_expression" if parent.named_child(0) == Some(node) => Some(Position::Call),
        // `Int::conv` の受け手は `type_identifier`。
        "callable_reference" if node.kind() == "simple_identifier" => {
            Some(match child(parent, &["type_identifier"]) {
                Some(_) => Position::Member,
                None => Position::Call,
            })
        }
        "infix_expression" if is_operator(node, parent) => Some(Position::Member),
        _ => Some(Position::Name),
    }
}

/// 名前だけの型か。`R.Entry` と `R<Int>` は、型引数の `R` があっても import を指す。
fn is_bare_type(ty: Node<'_>) -> bool {
    match ty.kind() {
        "user_type" => ty.named_child_count() == 1,
        // `R.() -> Unit` の `R`。
        _ => child(ty, &["type_arguments"]).is_none(),
    }
}

/// 名前付き引数 `conv = 1` の名前か。
fn is_label(node: Node<'_>, argument: Node<'_>) -> bool {
    let mut cursor = argument.walk();
    let mut children = argument.children(&mut cursor);
    children.any(|child| child == node)
        && children
            .find(|child| !child.is_extra())
            .is_some_and(|child| child.kind() == "=")
}

/// `price conv 1` の `conv` か。
fn is_operator(node: Node<'_>, expression: Node<'_>) -> bool {
    let mut cursor = expression.walk();
    let mut operands = expression
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra());
    operands.nth(1) == Some(node)
}

/// 走査している宣言の型引数。同じ名前の import を隠す。
#[derive(Default)]
pub(super) struct TypeParameters<'a> {
    /// 囲む宣言の深さと、その型引数。型の宣言に入った所は `None`。
    names: Vec<(usize, Option<Cow<'a, str>>)>,
}

impl<'a> TypeParameters<'a> {
    /// 深さ `depth` のノード `node` に進む。
    pub(super) fn enter(&mut self, node: Node<'_>, depth: usize, source: &'a [u8]) {
        // 型引数は、宣言した関数やクラスを出るまで届く。
        while self.names.last().is_some_and(|&(owner, _)| owner >= depth) {
            self.names.pop();
        }
        if TYPES.contains(&node.kind()) {
            self.names.push((depth, None));
        } else if node.kind() == "type_parameter"
            && let Some(name) = child(node, &["type_identifier"])
        {
            // 宣言と型引数の間に、`type_parameters` を挟む。
            let owner = depth.saturating_sub(2);
            self.names.push((owner, Some(text(name, source))));
        }
    }

    /// `name` という型引数がここに届くか。外側の宣言の型引数は、入れ子の型の中には届かない。
    pub(super) fn hide(&self, name: &str) -> bool {
        let reaching = self.names.iter().rev();
        reaching
            .map_while(|(_, hidden)| hidden.as_ref())
            .any(|hidden| hidden == name)
    }
}

/// `kinds` のどれかの、最初の子。
fn child<'tree>(node: Node<'tree>, kinds: &[&str]) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| kinds.contains(&child.kind()))
}

fn segments<'a>(path: Node<'_>, source: &'a [u8]) -> Path<'a> {
    let mut cursor = path.walk();
    path.named_children(&mut cursor)
        .filter(|child| child.kind() == "simple_identifier")
        .map(|child| text(child, source))
        .collect()
}

fn java_path<'a>(path: Node<'_>, source: &'a [u8]) -> Path<'a> {
    let path = path.utf8_text(source).unwrap_or_default();
    path.split('.').map(|name| name.trim().into()).collect()
}

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> Cow<'a, str> {
    normalize_identifier(LangId::Kotlin, node.utf8_text(source).unwrap_or_default())
}

#[cfg(test)]
pub(super) fn node_kinds() -> Vec<&'static str> {
    [IMPORTS, TYPES, TYPE_BODIES, DECLARATIONS]
        .concat()
        .into_iter()
        .chain([
            "call_expression",
            "callable_reference",
            "class_parameter",
            "function_type",
            "identifier",
            "import_alias",
            "infix_expression",
            "interpolated_identifier",
            "navigation_suffix",
            "simple_identifier",
            "type_arguments",
            "type_identifier",
            "user_type",
            "value_argument",
        ])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    /// `import <path>.convert as conv` が、変えたファイル `source` の `convert` でありうるか。
    fn may_be(lang: LangId, source: &str, path: &str, member: Option<bool>, is_type: bool) -> bool {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        let places = Places::read(tree.root_node(), source.as_bytes(), lang, "convert");
        let qualifier: Path<'_> = path
            .split('.')
            .filter(|name| !name.is_empty())
            .map(Cow::from)
            .collect();
        places.may_be(&qualifier, member, is_type)
    }

    #[test]
    fn kotlin_imports_name_the_package_and_the_types_around_the_declaration() {
        const TOP: &str = "package demo.shop\n\nfun convert(amount: Int) = amount\n";
        const MEMBERS: &str = "package demo\n\nobject Rates {\n    fun convert(amount: Int) = amount\n}\n\nclass Book {\n    companion object {\n        fun convert(amount: Int) = amount\n    }\n}\n";
        const INHERITED: &str =
            "package demo\n\nopen class Base {\n    fun convert(amount: Int) = amount\n}\n";
        const NESTED: &str = "package demo\n\nclass Screen {\n    class convert\n}\n";
        const BROKEN: &str = "package demo\n\nclass Rates {\n    companion object {\n        fun convert() = 1\n    }\n}\n\nfun broken( {\n";
        for (source, path, is_type, expected) in [
            (TOP, "demo.shop", false, true),
            (TOP, "demo", false, false),
            (TOP, "demo.shop.web", false, false),
            (TOP, "demo.shopping", false, false),
            (TOP, "", false, false),
            ("fun convert() = 1\n", "", false, true),
            ("fun convert() = 1\n", "demo", false, false),
            (
                "package `in`.demo\n\nfun `convert`() = 1\n",
                "in.demo",
                false,
                true,
            ),
            // object のメンバーは、その object の名前でだけ取り込める。
            (MEMBERS, "demo.Rates", false, true),
            (MEMBERS, "demo.Book.Companion", false, true),
            (MEMBERS, "demo.Other", false, false),
            (MEMBERS, "demo", false, false),
            // クラスのメンバーは、それを継いだ object の名前で取り込める。
            (INHERITED, "demo.Rates", false, true),
            (INHERITED, "demo", false, false),
            (INHERITED, "other.Rates", false, false),
            // 入れ子の型は継がれない。
            (NESTED, "demo.Screen", true, true),
            (NESTED, "demo.Other", true, false),
            (NESTED, "demo", true, false),
            // 構文エラーがあれば、囲む型の名前がファイルに出てくるかだけを見る。
            (BROKEN, "demo", false, true),
            (BROKEN, "demo.Rates", false, true),
            (BROKEN, "demo.Rates.Companion", false, true),
            (BROKEN, "demo.web", false, false),
            (BROKEN, "other", false, false),
            ("fun convert() = 1\n\nfun broken( {\n", "", false, true),
            (
                "fun convert() = 1\n\nfun broken( {\n",
                "other",
                false,
                false,
            ),
            (
                "package\n\nfun convert() = 1\n\nfun broken( {\n",
                "other",
                false,
                true,
            ),
        ] {
            assert_eq!(
                may_be(LangId::Kotlin, source, path, None, is_type),
                expected,
                "{path}: {source}"
            );
        }
    }

    #[test]
    fn kotlin_imports_tell_a_changed_member_from_a_top_level_function() {
        let source =
            "package demo\n\nfun convert() = 1\n\nobject Rates {\n    fun convert() = 1\n}\n";
        for (path, member, expected) in [
            ("demo", None, true),
            ("demo", Some(false), true),
            ("demo", Some(true), false),
            ("demo.Rates", None, true),
            ("demo.Rates", Some(false), false),
            ("demo.Rates", Some(true), true),
        ] {
            assert_eq!(
                may_be(LangId::Kotlin, source, path, member, false),
                expected,
                "{path} {member:?}"
            );
        }
    }

    #[test]
    fn kotlin_imports_name_java_types_by_package() {
        let source = "package demo.shop;\n\npublic class convert {\n    interface Inner {\n        enum convert { A }\n    }\n}\n";
        for (path, expected) in [
            ("demo.shop", true),
            ("demo.shop.convert.Inner", true),
            ("demo.shop.convert", false),
            ("demo", false),
        ] {
            assert_eq!(
                may_be(LangId::Java, source, path, None, true),
                expected,
                "{path}"
            );
        }
        let language = LangId::Java.ts_language();
        for kind in [
            JAVA_TYPES,
            JAVA_TYPE_BODIES,
            &["package_declaration", "scoped_identifier"],
        ]
        .concat()
        {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{kind}");
        }
    }
}
