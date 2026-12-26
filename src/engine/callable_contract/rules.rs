//! 見出しの比べ方の、言語ごとの表。
//!
//! ノードの名前を誤っても 1 つも一致しなくなるだけでエラーにならない。実在は
//! `rule_tables_exist_in_every_grammar` で確かめる。

use tree_sitter::Node;

use crate::language::LangId;

/// 宣言ノードから本体ノードを探す方法。
#[derive(Clone, Copy)]
pub(super) enum BodyLocator {
    /// `body` フィールド。無ければ本体を持たない宣言 (trait の必須メソッドや抽象メソッド) で、
    /// 宣言全体がヘッダになる。
    BodyField,
    /// 直下の子のうち指定した種別のノード (Kotlin の `function_body` はフィールドを持たない)。
    ChildKind(&'static str),
}

/// 関数 / メソッドのシンボルが指す宣言ノードの種別と、その本体の探し方。
///
/// シンボル抽出 (`symbols::symbol_query`) が関数 / メソッドとして捕捉する宣言ノードを
/// 列挙する。ここに無い形のノードは判定せず、行ベースの検出結果をそのまま使う
/// (本体の位置を誤るとボディの変更をヘッダの変更と取り違えるため、推測で広げない)。
pub(super) fn function_declaration_shapes(
    lang_id: LangId,
) -> &'static [(&'static str, BodyLocator)] {
    use BodyLocator::{BodyField, ChildKind};
    match lang_id {
        LangId::Rust => &[
            ("function_item", BodyField),
            ("function_signature_item", BodyField),
        ],
        LangId::C | LangId::Cpp => &[("function_definition", BodyField)],
        LangId::Python => &[("function_definition", BodyField)],
        LangId::Javascript => &[
            ("function_declaration", BodyField),
            ("generator_function_declaration", BodyField),
            ("method_definition", BodyField),
        ],
        LangId::Typescript | LangId::Tsx => &[
            ("function_declaration", BodyField),
            ("generator_function_declaration", BodyField),
            ("method_definition", BodyField),
            // `declare function` と、オーバーロードの宣言。本体は無い。
            ("function_signature", BodyField),
        ],
        LangId::Go => &[
            ("function_declaration", BodyField),
            ("method_declaration", BodyField),
        ],
        LangId::Php => &[
            ("function_definition", BodyField),
            ("method_declaration", BodyField),
        ],
        LangId::Java => &[("method_declaration", BodyField)],
        LangId::Kotlin => &[("function_declaration", ChildKind("function_body"))],
        LangId::Swift => &[
            ("function_declaration", BodyField),
            ("protocol_function_declaration", BodyField),
        ],
        LangId::CSharp => &[("method_declaration", BodyField)],
        LangId::Bash => &[("function_definition", BodyField)],
        LangId::Ruby => &[("method", BodyField), ("singleton_method", BodyField)],
        // `test_declaration` も関数として捕捉されるが、本体が `body` フィールドを持たず
        // 呼び出し契約も無いので対象外。
        LangId::Zig => &[("function_declaration", BodyField)],
        // lexer-only 言語は AST を持たない。
        LangId::Xojo => &[],
    }
}

/// 変数に関数を束縛する宣言 (`const f = (a) => a`) で、値として現れる関数ノードの種別。
/// 値ノードの `body` フィールドが本体になる。
pub(super) fn function_value_kinds(lang_id: LangId) -> &'static [&'static str] {
    match lang_id {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "arrow_function",
            "function_expression",
            "generator_function",
        ],
        LangId::Go => &["func_literal"],
        LangId::Python => &["lambda"],
        LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Php
        | LangId::Java
        | LangId::Kotlin
        | LangId::Swift
        | LangId::CSharp
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

/// 名前に関数の値を入れる宣言の種別と、値の欄。`const f = …`、`exports.f = …`、`{ f: … }`、`export default …`、
/// クラスの `f = …`、Go の `var f = …`、Python の `f = lambda …`。
fn binding_shapes(lang_id: LangId) -> &'static [(&'static str, &'static str)] {
    match lang_id {
        LangId::Javascript => &[
            ("variable_declarator", "value"),
            ("assignment_expression", "right"),
            ("pair", "value"),
            ("export_statement", "value"),
            ("field_definition", "value"),
        ],
        LangId::Typescript | LangId::Tsx => &[
            ("variable_declarator", "value"),
            ("assignment_expression", "right"),
            ("pair", "value"),
            ("export_statement", "value"),
            ("public_field_definition", "value"),
        ],
        LangId::Go => &[("var_spec", "value")],
        LangId::Python => &[("assignment", "right")],
        LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Php
        | LangId::Java
        | LangId::Kotlin
        | LangId::Swift
        | LangId::CSharp
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

/// 名前に関数の値を入れる宣言 `decl` の、関数。
pub(crate) fn bound_function(decl: Node<'_>, lang_id: LangId) -> Option<Node<'_>> {
    let mut shapes = binding_shapes(lang_id).iter();
    let (_, field) = shapes.find(|(kind, _)| *kind == decl.kind())?;
    let mut value = decl.child_by_field_name(field)?;
    if lang_id == LangId::Go {
        // `var a, b = func() {}, 1` は、名前と値を並ぶ順で対応させるので、関数の宣言とみなさない。
        let mut cursor = decl.walk();
        if decl.children_by_field_name("name", &mut cursor).count() != 1 {
            return None;
        }
        let mut cursor = value.walk();
        let mut values = value.named_children(&mut cursor);
        value = values.next().filter(|_| values.next().is_none())?;
    }
    function_value_kinds(lang_id)
        .contains(&value.kind())
        .then_some(value)
}

/// 関数を入れて、関数の宣言と同じに扱う宣言の名前。クラスのフィールドと、Go のパッケージの変数。
pub(crate) fn function_variable_name(decl: Node<'_>, lang_id: LangId) -> Option<Node<'_>> {
    let field = match decl.kind() {
        "field_definition" => "property",
        "public_field_definition" | "var_spec" => "name",
        _ => return None,
    };
    bound_function(decl, lang_id)?;
    decl.child_by_field_name(field)
}

/// 宣言ノードの本体を返す。外側の `None` は判定対象外の形、`Some(None)` は本体を持たない
/// 宣言 (宣言全体がヘッダ)。
pub(crate) fn declaration_body<'a>(decl: Node<'a>, lang_id: LangId) -> Option<Option<Node<'a>>> {
    if let Some(function) = bound_function(decl, lang_id) {
        return Some(function.child_by_field_name("body"));
    }
    let &(_, locator) = function_declaration_shapes(lang_id)
        .iter()
        .find(|(kind, _)| *kind == decl.kind())?;
    Some(match locator {
        BodyLocator::BodyField => decl.child_by_field_name("body"),
        BodyLocator::ChildKind(kind) => {
            let mut cursor = decl.walk();
            decl.children(&mut cursor)
                .find(|child| child.kind() == kind)
        }
    })
}

/// 契約を比べる宣言の本体。`declaration_body` の形に、Java のコンストラクターを足す。
pub(super) fn callable_body<'a>(decl: Node<'a>, lang: LangId) -> Option<Option<Node<'a>>> {
    if lang == LangId::Java && decl.kind() == JAVA_CONSTRUCTOR {
        return Some(decl.child_by_field_name("body"));
    }
    declaration_body(decl, lang)
}

pub(super) const JAVA_CONSTRUCTOR: &str = "constructor_declaration";

/// 引数の名前の扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Names {
    /// 呼び出す側が書ける。契約に含める。
    Called,
    /// 呼び出す側は書けない。契約に含めない。
    Local,
    /// 呼び出す側が書くのは一部だけ (Ruby のキーワード引数、Swift の外側のラベル)。
    Labelled,
}

/// 宣言や文が、見出しに書いた名前の指す先を決めるか。
#[derive(Clone, Copy, Debug)]
pub(super) enum Binds {
    /// この欄に書いた名前。本体のある宣言は、見出しだけを比べる。
    Field(&'static str),
    /// この種別の最初の子に書いた名前 (欄の無い文法)。
    Child(&'static str),
    /// 中に書いた名前すべて (import・export・代入)。
    Every,
}

/// 見出しから契約の字句を取り出すときの決まり。
pub(super) struct Rules {
    pub(super) names: Names,
    /// 引数を名前で指せる葉の種別。見出しのほかの所や本体から引数を指せない言語は空。
    pub(super) references: &'static [&'static str],
    /// 注釈・属性・デコレーター。害が無いと分かるもの (`annotations`) だけを外す。
    pub(super) annotations: &'static [&'static str],
    /// 順を入れ替えても同じ意味の修飾子。
    pub(super) modifiers: &'static [&'static str],
    /// 呼び出し方に効かない修飾子。
    pub(super) harmless_modifiers: &'static [&'static str],
    /// 波括弧で始まらない、宣言や文の並び。前に並ぶ宣言を、後の宣言の契約に混ぜない。
    pub(super) lists: &'static [&'static str],
    /// 同じ並びの、後に続く宣言すべてに効く文。
    pub(super) sections: &'static [&'static str],
    /// 同じ並びの、すぐ後の宣言だけに効くもの。
    pub(super) prefixes: &'static [&'static str],
    /// 見出しに書いた名前の指す先を決める宣言と文。
    pub(super) bindings: &'static [(&'static str, Binds)],
}

const PLAIN: Rules = Rules {
    names: Names::Called,
    references: &[],
    annotations: &[],
    modifiers: &[],
    harmless_modifiers: &[],
    lists: &[],
    sections: &[],
    prefixes: &[],
    bindings: &[],
};

/// 言語の決まり。`None` は、構文木を持たない言語。
pub(super) fn rules(lang: LangId) -> Option<Rules> {
    use Binds::{Child, Every, Field};
    Some(match lang {
        LangId::Typescript | LangId::Tsx => Rules {
            names: Names::Local,
            references: &["identifier"],
            annotations: &["decorator"],
            modifiers: &["accessibility_modifier", "override_modifier"],
            // 基底に同じ名前のメソッドがあるかを確かめるだけで、型は変わらない。
            harmless_modifiers: &["override"],
            prefixes: &["decorator", "function_signature", "method_signature"],
            bindings: &[
                ("import_statement", Every),
                ("import_alias", Every),
                ("export_statement", Every),
                ("assignment_expression", Every),
                ("type_alias_declaration", Field("name")),
                ("interface_declaration", Field("name")),
                ("class_declaration", Field("name")),
                ("abstract_class_declaration", Field("name")),
                ("enum_declaration", Field("name")),
                ("internal_module", Field("name")),
                ("variable_declarator", Field("name")),
            ],
            ..PLAIN
        },
        LangId::Javascript => Rules {
            names: Names::Local,
            references: &["identifier"],
            annotations: &["decorator"],
            bindings: &[
                ("import_statement", Every),
                ("export_statement", Every),
                ("assignment_expression", Every),
                ("class_declaration", Field("name")),
                ("variable_declarator", Field("name")),
            ],
            ..PLAIN
        },
        // 宣言の字句は `python_signature` が作る。ここでは囲む宣言と import だけを見る。
        LangId::Python => Rules {
            lists: &["block"],
            bindings: &[
                ("import_statement", Every),
                ("import_from_statement", Every),
                ("assignment", Field("left")),
                ("class_definition", Field("name")),
                ("type_alias_statement", Field("left")),
            ],
            ..PLAIN
        },
        LangId::Go => Rules {
            names: Names::Local,
            lists: &["statement_list"],
            sections: &["package_clause"],
            bindings: &[
                ("import_spec", Every),
                ("type_spec", Field("name")),
                ("type_alias", Field("name")),
                ("const_spec", Field("name")),
                ("var_spec", Field("name")),
            ],
            ..PLAIN
        },
        LangId::Java => Rules {
            names: Names::Local,
            annotations: &["annotation", "marker_annotation"],
            modifiers: &["modifiers"],
            harmless_modifiers: &["synchronized", "strictfp"],
            lists: &["enum_body_declarations"],
            sections: &["package_declaration"],
            bindings: &[
                ("import_declaration", Every),
                ("class_declaration", Field("name")),
                ("interface_declaration", Field("name")),
                ("enum_declaration", Field("name")),
                ("record_declaration", Field("name")),
                ("annotation_type_declaration", Field("name")),
                ("variable_declarator", Field("name")),
            ],
            ..PLAIN
        },
        LangId::Kotlin => Rules {
            annotations: &["annotation"],
            modifiers: &["modifiers"],
            lists: &["statements"],
            sections: &["package_header"],
            bindings: &[
                ("import_header", Every),
                ("type_alias", Child("type_identifier")),
                ("class_declaration", Child("type_identifier")),
                ("object_declaration", Child("type_identifier")),
                ("property_declaration", Child("variable_declaration")),
            ],
            ..PLAIN
        },
        LangId::Swift => Rules {
            names: Names::Labelled,
            annotations: &["attribute"],
            modifiers: &["modifiers"],
            lists: &["statements"],
            // `#if` から `#endif` までは入れ子にならず、宣言と同じ並びに現れる。
            sections: &["directive"],
            bindings: &[
                ("import_declaration", Every),
                ("typealias_declaration", Field("name")),
                ("associatedtype_declaration", Field("name")),
                ("class_declaration", Field("name")),
                ("protocol_declaration", Field("name")),
                ("property_declaration", Field("name")),
            ],
            ..PLAIN
        },
        LangId::CSharp => Rules {
            annotations: &["attribute_list"],
            modifiers: &["modifier"],
            sections: &["file_scoped_namespace_declaration"],
            bindings: &[
                ("using_directive", Every),
                ("class_declaration", Field("name")),
                ("struct_declaration", Field("name")),
                ("record_declaration", Field("name")),
                ("interface_declaration", Field("name")),
                ("enum_declaration", Field("name")),
                ("delegate_declaration", Field("name")),
                ("variable_declarator", Field("name")),
            ],
            ..PLAIN
        },
        LangId::Php => Rules {
            annotations: &["attribute_list"],
            modifiers: &[
                "visibility_modifier",
                "static_modifier",
                "final_modifier",
                "abstract_modifier",
            ],
            sections: &["namespace_definition"],
            bindings: &[
                ("namespace_use_declaration", Every),
                ("class_declaration", Field("name")),
                ("interface_declaration", Field("name")),
                ("trait_declaration", Field("name")),
                ("enum_declaration", Field("name")),
                ("const_element", Child("name")),
            ],
            ..PLAIN
        },
        LangId::C => Rules {
            names: Names::Local,
            references: &["identifier"],
            annotations: &["attribute_declaration"],
            modifiers: &["storage_class_specifier"],
            lists: &[
                "preproc_if",
                "preproc_ifdef",
                "preproc_else",
                "preproc_elif",
                "preproc_elifdef",
            ],
            bindings: &[
                ("preproc_include", Every),
                ("preproc_def", Field("name")),
                ("preproc_function_def", Field("name")),
                ("type_definition", Field("declarator")),
                ("struct_specifier", Field("name")),
                ("enum_specifier", Field("name")),
                ("union_specifier", Field("name")),
                ("init_declarator", Field("declarator")),
            ],
            ..PLAIN
        },
        LangId::Cpp => Rules {
            names: Names::Local,
            references: &["identifier"],
            annotations: &["attribute_declaration"],
            modifiers: &[
                "storage_class_specifier",
                "explicit_function_specifier",
                "virtual",
            ],
            lists: &[
                "preproc_if",
                "preproc_ifdef",
                "preproc_else",
                "preproc_elif",
                "preproc_elifdef",
            ],
            sections: &["access_specifier"],
            bindings: &[
                ("preproc_include", Every),
                ("preproc_def", Field("name")),
                ("preproc_function_def", Field("name")),
                ("using_declaration", Every),
                ("alias_declaration", Field("name")),
                ("namespace_alias_definition", Field("name")),
                ("concept_definition", Field("name")),
                ("type_definition", Field("declarator")),
                ("class_specifier", Field("name")),
                ("struct_specifier", Field("name")),
                ("enum_specifier", Field("name")),
                ("union_specifier", Field("name")),
                ("init_declarator", Field("declarator")),
            ],
            ..PLAIN
        },
        LangId::Ruby => Rules {
            names: Names::Labelled,
            references: &["identifier"],
            lists: &["body_statement", "then", "else"],
            // 引数の無い `private` など。語は `is_ruby_visibility` で確かめる。
            sections: &["identifier"],
            // Sorbet の `sig { … }`。
            prefixes: &["call"],
            bindings: &[
                ("assignment", Field("left")),
                ("class", Field("name")),
                ("module", Field("name")),
                ("call", Every),
                ("alias", Every),
                ("undef", Every),
            ],
            ..PLAIN
        },
        LangId::Zig => Rules {
            names: Names::Local,
            references: &["identifier"],
            bindings: &[
                ("variable_declaration", Child("identifier")),
                ("using_namespace_declaration", Every),
            ],
            ..PLAIN
        },
        // Bash は引数を宣言しない。Rust の字句は、囲む宣言も含めて `rust_signature` が作る。
        LangId::Bash | LangId::Rust => PLAIN,
        LangId::Xojo => return None,
    })
}

/// 宣言の中に書く注釈・属性か。C と C++ の `__attribute__` と `__declspec` は、表に無く、契約の字句に残す。
pub(crate) fn is_annotation(lang: LangId, kind: &str) -> bool {
    rules(lang).is_some_and(|rules| rules.annotations.contains(&kind))
        || (matches!(lang, LangId::C | LangId::Cpp) && C_ATTRIBUTES.contains(&kind))
}

const C_ATTRIBUTES: [&str; 2] = ["attribute_specifier", "ms_declspec_modifier"];

/// 宣言の公開範囲の既定値を決める、囲む型の宣言。
pub(super) fn owner_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Java => &[
            "class_declaration",
            "interface_declaration",
            "enum_declaration",
            "record_declaration",
            "annotation_type_declaration",
        ],
        LangId::CSharp => &[
            "class_declaration",
            "struct_declaration",
            "record_declaration",
            "interface_declaration",
        ],
        LangId::Swift => &["class_declaration", "protocol_declaration"],
        LangId::Typescript
        | LangId::Tsx
        | LangId::Kotlin
        | LangId::Php
        | LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Python
        | LangId::Javascript
        | LangId::Go
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

/// 宣言に書いた修飾子 `word` が、書かないときの既定値と同じか。`owner` は囲む型の宣言。
pub(super) fn is_default_modifier(
    lang: LangId,
    word: &str,
    words: &[&str],
    owner: Option<Node<'_>>,
    has_body: bool,
) -> bool {
    let owner_kind = owner.map_or("", |owner| owner.kind());
    match lang {
        LangId::Typescript | LangId::Tsx | LangId::Php => word == "public",
        // `override` の公開範囲は、書かなければ基底と同じになる。
        LangId::Kotlin => word == "public" && !words.contains(&"override"),
        LangId::Java => {
            matches!(
                owner_kind,
                "interface_declaration" | "annotation_type_declaration"
            ) && (word == "public" || (word == "abstract" && !has_body))
        }
        LangId::CSharp => match owner_kind {
            "interface_declaration" => word == "public",
            "class_declaration" | "struct_declaration" | "record_declaration" => word == "private",
            _ => false,
        },
        // 公開範囲を書いた extension の中では、その範囲が既定値になる。
        LangId::Swift => {
            word == "internal" && !owner.is_some_and(is_swift_extension_with_visibility)
        }
        LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Python
        | LangId::Javascript
        | LangId::Go
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => false,
    }
}

fn is_swift_extension_with_visibility(owner: Node<'_>) -> bool {
    let mut cursor = owner.walk();
    let children: Vec<_> = owner.children(&mut cursor).collect();
    children.iter().any(|child| child.kind() == "extension")
        && children
            .iter()
            .filter(|child| child.kind() == "modifiers")
            .any(|modifiers| {
                let mut cursor = modifiers.walk();
                modifiers
                    .children(&mut cursor)
                    .any(|child| child.kind() == "visibility_modifier")
            })
}

/// 引数を付けずに書くと、同じ本体の後に続くメソッドの公開範囲を変える Ruby の語か。
pub(super) fn is_ruby_visibility(word: &str) -> bool {
    matches!(word, "public" | "private" | "protected" | "module_function")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本体の探し方の表に書いたノード名・フィールド名が、その文法に実在すること。
    ///
    /// 名前を誤っても 1 つもマッチしなくなるだけでエラーにならず、「宣言ヘッダの比較が
    /// 黙って行われない = 複数行の引数変更を見逃す」という無害に見える壊れ方をする
    /// (`complexity.rs` の `branch_node_kinds_exist_in_every_grammar` と同じ理由)。
    #[test]
    fn declaration_tables_exist_in_every_grammar() {
        for &lang_id in LangId::ALL_TREE_SITTER {
            let language = lang_id.ts_language();
            let shapes = function_declaration_shapes(lang_id);
            assert!(!shapes.is_empty(), "{lang_id}: 関数宣言の形が 1 つも無い");
            let mut kinds: Vec<&str> = function_value_kinds(lang_id).to_vec();
            for &(kind, locator) in shapes {
                kinds.push(kind);
                match locator {
                    BodyLocator::BodyField => assert!(
                        language.field_id_for_name("body").is_some(),
                        "{lang_id}: `body` フィールドが文法に無い ({kind})"
                    ),
                    BodyLocator::ChildKind(child) => kinds.push(child),
                }
            }
            let bindings = binding_shapes(lang_id);
            assert_eq!(
                bindings.is_empty(),
                function_value_kinds(lang_id).is_empty()
            );
            for &(kind, field) in bindings {
                kinds.push(kind);
                assert!(
                    language.field_id_for_name(field).is_some(),
                    "{lang_id}: `{field}` フィールドが文法に無い ({kind})"
                );
            }
            for kind in kinds {
                assert!(
                    tree_sitter::Query::new(&language, &format!("({kind}) @probe")).is_ok(),
                    "{lang_id}: 実在しないノード名 \"{kind}\""
                );
            }
        }
    }

    /// 表に書いたノードの種別と欄が、その文法に実在すること。
    #[test]
    fn rule_tables_exist_in_every_grammar() {
        for &lang in LangId::ALL_TREE_SITTER {
            let language = lang.ts_language();
            let exists = |kind: &str| {
                (0..language.node_kind_count())
                    .any(|id| language.node_kind_for_id(id as u16) == Some(kind))
            };
            let mut kinds: Vec<&str> = owner_kinds(lang).to_vec();
            let rules = rules(lang).unwrap_or_else(|| panic!("{lang}: 決まりが無い"));
            kinds.extend(rules.references);
            kinds.extend(rules.annotations);
            kinds.extend(rules.modifiers);
            kinds.extend(rules.lists);
            kinds.extend(rules.sections);
            kinds.extend(rules.prefixes);
            for &(kind, binds) in rules.bindings {
                kinds.push(kind);
                match binds {
                    Binds::Field(field) => assert!(
                        language.field_id_for_name(field).is_some(),
                        "{lang}: 欄 `{field}` が文法に無い ({kind})"
                    ),
                    Binds::Child(child) => kinds.push(child),
                    Binds::Every => {}
                }
            }
            if lang == LangId::Java {
                kinds.push(JAVA_CONSTRUCTOR);
            }
            if matches!(lang, LangId::C | LangId::Cpp) {
                kinds.extend(C_ATTRIBUTES);
            }
            for kind in kinds {
                assert!(exists(kind), "{lang}: 実在しないノード名 \"{kind}\"");
            }
        }
        assert!(rules(LangId::Xojo).is_none());
    }
}
