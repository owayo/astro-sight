//! `symbols` の一覧にだけ出す宣言。
//!
//! コンストラクター・デストラクター・演算子・添字は構文から呼ばれ、名前では利用を探せない。名前空間は、中の宣言が
//! 別に一覧に出る。名前の無い構造体に付けた `typedef` の名前は、構造体に名前を付けただけで宣言の形が変わる。
//! どれも、影響の分析・公開 API の差分・dead-code には使わない。

use tree_sitter::Node;

use super::cpp::cpp_enclosing_function_definition;
use crate::language::LangId;
use crate::models::symbol::SymbolKind;

/// 名前を [`read`] で決める宣言を捕捉する名前。
pub(super) const CAPTURE: &str = "listed";

/// ふつうの宣言のクエリに足すもの。
pub(super) fn query(lang: LangId) -> &'static str {
    match lang {
        LangId::CSharp => {
            r#"
            (file_scoped_namespace_declaration name: (_) @module.name)
            (constructor_declaration name: (identifier) @method.name)
            (destructor_declaration) @listed
            (operator_declaration) @listed
            (conversion_operator_declaration) @listed
            (indexer_declaration) @listed
            (local_function_statement name: (identifier) @function.name)
            "#
        }
        LangId::Swift => {
            r#"
            (init_declaration) @listed
            (deinit_declaration) @listed
            (subscript_declaration) @listed
            (function_declaration) @listed
            (protocol_function_declaration) @listed
            "#
        }
        LangId::Kotlin => "(secondary_constructor) @listed",
        LangId::C => {
            r#"
            (type_definition type: (struct_specifier !name body: (_)) declarator: (type_identifier) @struct.name)
            (type_definition type: (union_specifier !name body: (_)) declarator: (type_identifier) @union.name)
            (type_definition type: (enum_specifier !name body: (_)) declarator: (type_identifier) @enum.name)
            "#
        }
        LangId::Cpp => {
            r#"
            (type_definition type: (struct_specifier !name body: (_)) declarator: (type_identifier) @struct.name)
            (type_definition type: (union_specifier !name body: (_)) declarator: (type_identifier) @union.name)
            (type_definition type: (enum_specifier !name body: (_)) declarator: (type_identifier) @enum.name)
            (destructor_name) @listed
            (operator_name) @listed
            (operator_cast) @listed
            (namespace_definition name: (nested_namespace_specifier) @module.name)
            "#
        }
        LangId::Typescript | LangId::Tsx => "(internal_module) @listed (module) @listed",
        LangId::Java => "(compact_constructor_declaration name: (identifier) @method.name)",
        LangId::Rust => {
            "(trait_item body: (declaration_list (associated_type name: (type_identifier) @type.name)))"
        }
        LangId::Python
        | LangId::Javascript
        | LangId::Go
        | LangId::Php
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => "",
    }
}

/// 名前を決めた宣言。
pub(super) struct Listed<'tree> {
    pub(super) name: String,
    pub(super) kind: SymbolKind,
    /// 名前か、名前の代わりになるキーワード。
    pub(super) at: Node<'tree>,
    /// `path` の中の、宣言の位置。
    pub(super) declaration: usize,
}

/// 捕捉したノードを末尾に置いた、根からの列 `path` から、宣言の名前を決める。
pub(super) fn read<'tree>(
    path: &[Node<'tree>],
    source: &[u8],
    lang: LangId,
) -> Option<Listed<'tree>> {
    let (&node, ancestors) = path.split_last()?;
    let text = |node: Node<'_>| node.utf8_text(source).ok();
    let field = |name: &str| node.child_by_field_name(name);
    let method = |name: String, at: Node<'tree>| {
        Some(Listed {
            name,
            kind: SymbolKind::Method,
            at,
            declaration: path.len() - 1,
        })
    };
    match node.kind() {
        // C#。`~Order()`
        "destructor_declaration" => {
            let at = field("name")?;
            method(format!("~{}", text(at)?), at)
        }
        // `operator +(Order a, Order b)`・`implicit operator int(Order a)`
        "operator_declaration" | "conversion_operator_declaration" => {
            let at = token(node, "operator")?;
            let end = field("parameters")?.start_byte();
            let name = std::str::from_utf8(source.get(at.start_byte()..end)?).ok()?;
            method(spelling(name), at)
        }
        "indexer_declaration" => method("this[]".to_owned(), token(node, "this")?),
        // Swift。
        "init_declaration" => method("init".to_owned(), token(node, "init")?),
        "deinit_declaration" => method("deinit".to_owned(), token(node, "deinit")?),
        "subscript_declaration" => method("subscript".to_owned(), token(node, "subscript")?),
        // `static func == (a: P, b: P) -> Bool`。ふつうの名前の関数は、ふつうの宣言のクエリで出る。
        "function_declaration" | "protocol_function_declaration" => {
            let mut cursor = node.walk();
            let mut children = node.children(&mut cursor);
            children.find(|child| child.kind() == "func")?;
            let at = children.next()?;
            if at.kind() == "simple_identifier" {
                return None;
            }
            let is_member = ancestors
                .last()
                .is_some_and(|outer| outer.kind().ends_with("_body"));
            Some(Listed {
                name: text(at)?.to_owned(),
                kind: if is_member {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                },
                at,
                declaration: path.len() - 1,
            })
        }
        // Kotlin。Java と同じく、クラスの名前にする。
        "secondary_constructor" => {
            let class = ancestors
                .iter()
                .rfind(|outer| outer.kind() == "class_declaration")?;
            let name = text(token(*class, "type_identifier")?)?;
            method(name.to_owned(), token(node, "constructor")?)
        }
        // TypeScript。`namespace Geometry { … }`・`declare module 'x' { … }`
        "internal_module" | "module" => {
            let name = field("name")?;
            let at = token(name, "string_fragment").unwrap_or(name);
            Some(Listed {
                name: text(at)?.to_owned(),
                kind: SymbolKind::Module,
                at,
                declaration: path.len() - 1,
            })
        }
        // C++。
        "destructor_name" | "operator_name" | "operator_cast" if lang == LangId::Cpp => {
            let is_qualified = |outer: &Node<'_>| outer.kind() == "qualified_identifier";
            // 式の中の `Base::operator=(other)`・`value->~Buffer()` は、呼び出し。
            let declaration = ancestors.iter().rposition(|outer| {
                !is_qualified(outer) && !outer.kind().ends_with("_declarator")
            })?;
            if !matches!(
                ancestors[declaration].kind(),
                "function_definition" | "field_declaration"
            ) {
                return None;
            }
            cpp_enclosing_function_definition(&ancestors[..=declaration])?;
            let declarators = &ancestors[declaration + 1..];
            let is_member = ancestors[..declaration]
                .iter()
                .rev()
                .take_while(|outer| outer.kind() != "declaration_list")
                .any(|outer| outer.kind() == "field_declaration_list");
            Some(Listed {
                name: cpp_special_name(node, source)?,
                kind: if is_member || declarators.iter().any(is_qualified) {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                },
                at: node,
                declaration,
            })
        }
        _ => None,
    }
}

/// C++ のデストラクターと演算子の名前。`~Buffer`・`operator==`・`operator bool`。
pub(crate) fn cpp_special_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?;
    match node.kind() {
        "destructor_name" | "operator_name" => Some(spelling(text)),
        // `operator bool() const`
        "operator_cast" => Some(spelling(text.split_once('(')?.0)),
        _ => None,
    }
}

/// `node` の直接の子のうち、種類が `kind` の最初のもの。
fn token<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|child| child.kind() == kind)
}

/// 空白の書き方をそろえた名前。`operator ==` は `operator==`、`operator new` はそのまま。
fn spelling(name: &str) -> String {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut spelled = String::new();
    for part in name.split_whitespace() {
        if spelled.ends_with(is_word) && part.starts_with(is_word) {
            spelled.push(' ');
        }
        spelled.push_str(part);
    }
    spelled
}
