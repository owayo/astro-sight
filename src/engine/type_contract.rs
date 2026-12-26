//! 型の宣言の見出しを、使う側に見える部分で比べる。
//!
//! 先頭の行の文字列で比べると、2 行目より後ろの変更 (主コンストラクターの引数や、次の行の基底) を見落とし、
//! 折り返しただけの変更を別の宣言とみなす。構文木から部品に分けて比べ、空白・改行・コメント・末尾のカンマ・
//! `{` の位置と、使う側に見えないもの (既定値の中身、基底へ渡す式) は比べない。
//!
//! 本体のうち、値を持つメンバーと列挙子は [`super::type_members`] が比べる。

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;

use tree_sitter::{Node, Point};

use crate::engine::callable_contract::{TypeAnnotation, is_literal_node, type_annotations};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::type_members;
use crate::language::LangId;

#[cfg(test)]
mod tests;

/// 旧新の見出しの違い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderChange {
    /// 使う側に見える部分は同じ。
    Same,
    /// 違うが、使う側を壊さない。
    Compatible,
    /// 主コンストラクターの引数だけが違う。作る所と継承する所だけに響く。
    Constructor,
    /// 型を使うすべての所に響きうる。
    Breaking,
    /// 決められない。先頭の行で比べる。
    Unknown,
}

/// 言語ごとの節の種類。
struct Rules {
    declarations: &'static [&'static str],
    /// 本体。見出しはこの直前で終わる。
    bodies: &'static [&'static str],
    type_parameters: &'static [&'static str],
    /// 主コンストラクターの引数。
    constructors: &'static [&'static str],
    bases: &'static [&'static str],
    /// 修飾子を 1 語ずつ持つ節。
    modifiers: &'static [&'static str],
    annotations: &'static [&'static str],
    /// 本体の節を持たず、`{` から後ろが本体になる節。
    braced: &'static [&'static str],
}

const NONE: Rules = Rules {
    declarations: &[],
    bodies: &[],
    type_parameters: &[],
    constructors: &[],
    bases: &[],
    modifiers: &[],
    annotations: &[],
    braced: &[],
};

/// 宣言の外側に書く、型の名前や型引数を持つ節。
const WRAPPERS: &[&str] = &[
    "template_declaration",
    "type_definition",
    "variable_declaration",
];

const ZIG_TYPES: &[&str] = &[
    "enum_declaration",
    "opaque_declaration",
    "struct_declaration",
    "union_declaration",
];

fn rules(lang: LangId) -> Option<Rules> {
    Some(match lang {
        LangId::Kotlin => Rules {
            declarations: &["class_declaration", "object_declaration"],
            bodies: &["class_body", "enum_class_body"],
            type_parameters: &["type_parameters"],
            constructors: &["primary_constructor"],
            bases: &["delegation_specifier"],
            modifiers: &["modifiers"],
            annotations: &["annotation"],
            ..NONE
        },
        LangId::Swift => Rules {
            declarations: &["class_declaration", "protocol_declaration"],
            bodies: &["class_body", "enum_class_body", "protocol_body"],
            type_parameters: &["type_parameters"],
            bases: &["inheritance_specifier"],
            modifiers: &["modifiers"],
            annotations: &["attribute"],
            ..NONE
        },
        LangId::CSharp => Rules {
            declarations: &[
                "class_declaration",
                "enum_declaration",
                "interface_declaration",
                "record_declaration",
                "struct_declaration",
            ],
            bodies: &["declaration_list", "enum_member_declaration_list"],
            type_parameters: &["type_parameter_list"],
            constructors: &["parameter_list"],
            bases: &["base_list"],
            modifiers: &["modifier"],
            annotations: &["attribute_list"],
            ..NONE
        },
        LangId::Php => Rules {
            declarations: &[
                "class_declaration",
                "enum_declaration",
                "interface_declaration",
                "trait_declaration",
            ],
            bodies: &["declaration_list", "enum_declaration_list"],
            bases: &["base_clause", "class_interface_clause"],
            modifiers: &["abstract_modifier", "final_modifier", "readonly_modifier"],
            annotations: &["attribute_list"],
            ..NONE
        },
        LangId::Java => Rules {
            declarations: &[
                "annotation_type_declaration",
                "class_declaration",
                "enum_declaration",
                "interface_declaration",
                "record_declaration",
            ],
            bodies: &[
                "annotation_type_body",
                "class_body",
                "enum_body",
                "interface_body",
            ],
            type_parameters: &["type_parameters"],
            constructors: &["formal_parameters"],
            bases: &["extends_interfaces", "super_interfaces", "superclass"],
            modifiers: &["modifiers"],
            annotations: &["annotation", "marker_annotation"],
            ..NONE
        },
        LangId::Python => Rules {
            declarations: &["class_definition"],
            bodies: &["block"],
            type_parameters: &["type_parameter"],
            bases: &["argument_list"],
            ..NONE
        },
        LangId::Go => Rules {
            declarations: &["type_spec", "type_alias"],
            bodies: &["field_declaration_list"],
            type_parameters: &["type_parameter_list"],
            braced: &["interface_type"],
            ..NONE
        },
        LangId::C => Rules {
            declarations: &["enum_specifier", "struct_specifier", "union_specifier"],
            bodies: &["enumerator_list", "field_declaration_list"],
            ..NONE
        },
        LangId::Cpp => Rules {
            declarations: &[
                "class_specifier",
                "enum_specifier",
                "struct_specifier",
                "union_specifier",
            ],
            bodies: &["enumerator_list", "field_declaration_list"],
            type_parameters: &["template_parameter_list"],
            bases: &["base_class_clause"],
            modifiers: &["virtual_specifier"],
            annotations: &["attribute_declaration"],
            ..NONE
        },
        LangId::Zig => Rules {
            declarations: ZIG_TYPES,
            braced: ZIG_TYPES,
            ..NONE
        },
        LangId::Ruby => Rules {
            declarations: &["class", "module"],
            bodies: &["body_statement"],
            bases: &["superclass"],
            ..NONE
        },
        LangId::Javascript => Rules {
            declarations: &["class_declaration"],
            bodies: &["class_body"],
            bases: &["class_heritage"],
            annotations: &["decorator"],
            ..NONE
        },
        LangId::Typescript | LangId::Tsx => Rules {
            declarations: &[
                "abstract_class_declaration",
                "class_declaration",
                "enum_declaration",
                "interface_declaration",
            ],
            bodies: &["class_body", "enum_body", "interface_body"],
            type_parameters: &["type_parameters"],
            bases: &["class_heritage", "extends_type_clause"],
            annotations: &["decorator"],
            ..NONE
        },
        LangId::Rust => Rules {
            declarations: &["enum_item", "struct_item", "trait_item", "union_item"],
            bodies: &[
                "declaration_list",
                "enum_variant_list",
                "field_declaration_list",
            ],
            type_parameters: &["type_parameters"],
            ..NONE
        },
        LangId::Bash | LangId::Xojo => return None,
    })
}

/// 型の宣言の見出し。
pub(crate) struct TypeHeader<'t> {
    lang: LangId,
    source: &'t [u8],
    /// 宣言の先頭の行。
    first_line: &'t str,
    /// 1 行にした見出し。
    display: String,
    /// 宣言の種類と名前 (`enum class Color`)。
    subject: Vec<String>,
    modifiers: BTreeSet<&'t str>,
    annotations: Vec<TypeAnnotation>,
    type_parameters: Vec<String>,
    constructor: Vec<Vec<String>>,
    bases: Vec<Vec<String>>,
    /// 制約・元の型・`permits` など。
    rest: Vec<String>,
    body: Option<Node<'t>>,
    /// 宣言の始まりの行に、本体の中身があるか。
    is_inline: bool,
}

/// 範囲 `start..end` の型の宣言の見出し。表に無い形と、見出しに構文エラーのある宣言は `None`。
pub(crate) fn header<'t>(
    lang: LangId,
    root: Node<'t>,
    source: &'t [u8],
    (start, end): (Point, Point),
) -> Option<TypeHeader<'t>> {
    let rules = rules(lang)?;
    let declaration = declaration_at(&rules, root, start, end)?;
    read(lang, &rules, declaration, source)
}

/// 名前 `name` の型の宣言の見出し。同じ名前の型がいくつかあれば `None`。
pub(crate) fn unique_header<'t>(
    lang: LangId,
    root: Node<'t>,
    source: &'t [u8],
    name: &str,
) -> Option<TypeHeader<'t>> {
    let rules = rules(lang)?;
    let mut found = Vec::new();
    let mut parent: Vec<Node<'t>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        parent.truncate(depth);
        let outer = parent
            .last()
            .filter(|outer| WRAPPERS.contains(&outer.kind()));
        if rules.declarations.contains(&node.kind())
            && declared_name(node, outer.copied()).is_some_and(|own| {
                own.utf8_text(source).is_ok_and(|own| own.trim_matches('`') == name)
            })
            // `struct rate;` は、定義ではない。
            && (node.child_by_field_name("body").is_some() || !lang_forwards(lang))
        {
            found.push(outer.copied().unwrap_or(node));
        }
        parent.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    match found[..] {
        [only] => read(lang, &rules, only, source),
        _ => None,
    }
}

/// 本体を書かない宣言が、別の所にある定義を指す言語か。
fn lang_forwards(lang: LangId) -> bool {
    matches!(lang, LangId::C | LangId::Cpp)
}

/// 型の宣言 `node` の名前。`outer` は、名前を外側に書く形の外側の節。
fn declared_name<'t>(node: Node<'t>, outer: Option<Node<'t>>) -> Option<Node<'t>> {
    let is_name = |child: &Node<'_>| {
        matches!(
            child.kind(),
            "identifier" | "simple_identifier" | "type_identifier"
        )
    };
    if let Some(name) = node.child_by_field_name("name") {
        return Some(name.child_by_field_name("name").unwrap_or(name));
    }
    let own = children(node).into_iter().find(is_name);
    own.or_else(|| children(outer?).into_iter().find(is_name))
}

/// 型の宣言の節。名前や型引数を外側に書く形では、その外側の節。
fn declaration_at<'t>(rules: &Rules, root: Node<'t>, start: Point, end: Point) -> Option<Node<'t>> {
    let mut node = root.descendant_for_point_range(start, end)?;
    // シンボルの範囲が名前だけを指すこともある。
    for _ in 0..3 {
        if WRAPPERS.contains(&node.kind()) {
            return children(node)
                .iter()
                .any(|child| rules.declarations.contains(&child.kind()))
                .then_some(node);
        }
        if rules.declarations.contains(&node.kind()) {
            return Some(match node.parent() {
                Some(parent) if WRAPPERS.contains(&parent.kind()) => parent,
                _ => node,
            });
        }
        node = node.parent()?;
    }
    None
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

fn read<'t>(
    lang: LangId,
    rules: &Rules,
    declaration: Node<'t>,
    source: &'t [u8],
) -> Option<TypeHeader<'t>> {
    let line = |node: Node<'_>| {
        let start = node.start_byte() - node.start_position().column;
        let rest = source.get(start..)?;
        let end = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
        std::str::from_utf8(&rest[..end]).ok().map(str::trim)
    };
    let inner = children(declaration)
        .into_iter()
        .find(|child| {
            WRAPPERS.contains(&declaration.kind()) && rules.declarations.contains(&child.kind())
        })
        .unwrap_or(declaration);
    let mut header = TypeHeader {
        lang,
        source,
        first_line: line(inner)?,
        display: String::new(),
        subject: Vec::new(),
        modifiers: BTreeSet::new(),
        annotations: Vec::new(),
        type_parameters: Vec::new(),
        constructor: Vec::new(),
        bases: Vec::new(),
        rest: Vec::new(),
        body: None,
        is_inline: false,
    };
    // Go の別名は、構造体やインターフェースの中身も参照先の型の一部。
    if lang == LangId::Go && declaration.kind() == "type_alias" {
        let words = tokens_with_separators(declaration, source, GO_ALIAS_MEMBERS)?;
        header.display = format!("type {}", words.join(" "));
        header.subject = words.into_iter().map(str::to_owned).collect();
        return Some(header);
    }
    // 見出しの節を、書いた順に並べる。
    let mut parts: Vec<Node<'t>> = Vec::new();
    let mut open = children(declaration);
    open.reverse();
    let mut braced: Option<Node<'t>> = None;
    while let Some(node) = open.pop() {
        if let Some(body) = header.body
            && node.end_byte() <= body.end_byte()
        {
            continue;
        }
        if node.is_error() || node.is_missing() || node.kind().starts_with("preproc") {
            return None;
        }
        if rules.bodies.contains(&node.kind()) {
            header.body = Some(node);
        } else if node.kind() == "{" {
            header.body = braced;
        } else if node == inner && node != declaration
            || matches!(node.kind(), "interface_type" | "struct_type")
        {
            open.extend(children(node).into_iter().rev());
        } else if node.has_error() {
            return None;
        } else {
            parts.push(node);
        }
        if rules.braced.contains(&node.kind()) {
            braced = Some(node);
        }
    }
    let row = inner.start_position().row;
    let mut members = header.members().into_iter();
    header.is_inline = members.any(|member| member.start_position().row == row);
    header.fill(rules, &parts)?;
    Some(header)
}

const GO_ALIAS_MEMBERS: &[&str] = &["field_declaration", "method_elem", "type_elem"];

/// `node` の葉の字句。構文エラーがあれば `None`。
fn tokens<'t>(node: Node<'t>, source: &'t [u8]) -> Option<Vec<&'t str>> {
    tokens_with_separators(node, source, &[])
}

fn tokens_with_separators<'t>(
    node: Node<'t>,
    source: &'t [u8],
    members: &[&str],
) -> Option<Vec<&'t str>> {
    let mut found = Vec::new();
    let result = walk_preorder(node, Children::All, |node, _| {
        if node.is_error() || node.is_missing() {
            return ControlFlow::Break(());
        }
        if node.is_extra() {
            return ControlFlow::Continue(Walk::Skip);
        }
        // Go の改行で入る暗黙のセミコロンを復元し、単一の欄「X Y」と埋め込みの「X; Y」を区別する。
        if members.contains(&node.kind()) && !matches!(found.last(), Some(&"{" | &";")) {
            found.push(";");
        }
        if node.child_count() > 0 && !is_literal_node(node.kind()) {
            return ControlFlow::Continue(Walk::Descend);
        }
        match node.utf8_text(source) {
            Ok(text) if text.trim().is_empty() => {}
            Ok(text) => found.push(text.trim()),
            Err(_) => return ControlFlow::Break(()),
        }
        ControlFlow::Continue(Walk::Skip)
    });
    // 並びの末尾のカンマは落とす。
    let kept = (0..found.len()).filter(|&index| {
        found[index] != ","
            || found
                .get(index + 1)
                .is_some_and(|next| !matches!(*next, ")" | "]" | ">" | "}"))
    });
    let kept: Vec<&str> = kept.map(|index| found[index]).collect();
    result.is_continue().then_some(kept)
}

/// コメントを除いて 1 行にした綴り。元の空白のある所にだけ、空白を 1 つ入れる。
fn one_line(parts: &[Node<'_>], source: &[u8]) -> Option<String> {
    let mut found = String::new();
    let mut end = None;
    let mut leaves: Vec<(usize, usize)> = Vec::new();
    for part in parts {
        let _: ControlFlow<()> = walk_preorder(*part, Children::All, |node, _| {
            if node.is_extra() {
                return ControlFlow::Continue(Walk::Skip);
            }
            if node.child_count() > 0 && !is_literal_node(node.kind()) {
                return ControlFlow::Continue(Walk::Descend);
            }
            if node.start_byte() < node.end_byte() {
                leaves.push((node.start_byte(), node.end_byte()));
            }
            ControlFlow::Continue(Walk::Skip)
        });
    }
    for (index, &(start, stop)) in leaves.iter().enumerate() {
        let text = std::str::from_utf8(source.get(start..stop)?).ok()?.trim();
        let closes = |text: &str| matches!(text, ")" | "]" | ">" | "}");
        let next = leaves.get(index + 1);
        let next = next.and_then(|&(start, stop)| source.get(start..stop));
        if text == "," && next.is_none_or(|next| std::str::from_utf8(next).is_ok_and(closes)) {
            continue;
        }
        let is_apart = end.is_some_and(|end| end < start);
        let is_open = found.ends_with(['(', '[']) || found.ends_with('<') && !found.ends_with(" <");
        if is_apart && !is_open && !matches!(text, ")" | "]" | "," | ">" | ";") {
            found.push(' ');
        }
        found.push_str(text);
        end = Some(stop);
    }
    Some(found.trim_end_matches(';').trim_end().to_owned())
}

impl<'t> TypeHeader<'t> {
    fn fill(&mut self, rules: &Rules, parts: &[Node<'t>]) -> Option<()> {
        let source = self.source;
        let mut shown = Vec::new();
        for &part in parts {
            let kind = part.kind();
            if kind == "modifiers" {
                for child in children(part) {
                    if rules.annotations.contains(&child.kind()) {
                        self.annotate(child, &mut shown);
                    } else {
                        self.modifiers.insert(child.utf8_text(source).ok()?.trim());
                        shown.push(child);
                    }
                }
                continue;
            }
            if rules.annotations.contains(&kind) {
                self.annotate(part, &mut shown);
                continue;
            }
            shown.push(part);
            if rules.modifiers.contains(&kind) {
                self.modifiers.insert(part.utf8_text(source).ok()?.trim());
            } else if rules.type_parameters.contains(&kind) {
                let tokens = tokens(part, source)?;
                self.type_parameters
                    .extend(tokens.into_iter().map(str::to_owned));
            } else if rules.constructors.contains(&kind) {
                self.constructor = parameters(part, source)?;
            } else if rules.bases.contains(&kind) {
                let bases = bases(self.lang, part, source)?;
                // C# の enum と PHP の enum の、値の型。
                if self.lang == LangId::CSharp && self.subject.iter().any(|word| word == "enum") {
                    self.rest.extend(bases.concat());
                } else {
                    self.bases.extend(bases);
                }
            } else if self.lang == LangId::Rust && kind == "visibility_modifier" {
                self.modifiers.insert(part.utf8_text(source).ok()?.trim());
            } else if part.is_named() && self.has_name() {
                let tokens = tokens(part, source)?;
                self.rest.extend(tokens.into_iter().map(str::to_owned));
            } else if part.is_named() || !matches!(kind, ":" | "," | "{" | "}" | ";" | "end") {
                self.subject
                    .push(part.utf8_text(source).ok()?.trim().to_owned());
            }
        }
        self.rename_type_parameters();
        self.display = one_line(&shown, source)?;
        if self.lang == LangId::Go {
            self.display.insert_str(0, "type ");
        }
        Some(())
    }

    /// 宣言の名前まで読んだか。
    fn has_name(&self) -> bool {
        let last = self.subject.last();
        last.is_some_and(|last| {
            !matches!(
                last.as_str(),
                "abstract"
                    | "actor"
                    | "class"
                    | "enum"
                    | "extension"
                    | "interface"
                    | "module"
                    | "object"
                    | "protocol"
                    | "record"
                    | "struct"
                    | "trait"
                    | "union"
                    | "@interface"
            )
        })
    }

    /// 使う側に効きうる注釈だけを、見出しの綴りに残す。
    fn annotate(&mut self, node: Node<'t>, shown: &mut Vec<Node<'t>>) {
        for (item, annotation) in type_annotations(self.lang, node, self.source) {
            if !annotation.is_harmless {
                shown.push(item);
            }
            self.annotations.push(annotation);
        }
    }

    /// 型引数の名前は、使う側に見えない。何番目かに置き換える。
    fn rename_type_parameters(&mut self) {
        // C++ は、型でない引数 (`int N`) も並べる。型の名前だと分かるのは、`typename` か `class` の次だけ。
        let is_marked = self.lang == LangId::Cpp;
        let mut names: HashMap<String, usize> = HashMap::new();
        let mut is_name = !is_marked;
        let mut depth = 0usize;
        for token in &self.type_parameters {
            match token.as_str() {
                "<" | "[" | "(" => depth += 1,
                ">" | "]" | ")" => depth = depth.saturating_sub(1),
                "," if depth <= 1 => is_name = !is_marked,
                "class" | "typename" if is_marked => is_name = depth <= 1,
                // `out T`・`const N: usize`・`typename... T`
                "const" | "each" | "in" | "out" | "reified" | "..." | "'" => {}
                name if is_name && depth <= 1 => {
                    let index = names.len();
                    names.entry(name.to_owned()).or_insert(index);
                    is_name = false;
                }
                _ => {}
            }
        }
        let rename = |token: &mut String| {
            if let Some(index) = names.get(token.as_str()) {
                *token = format!("#{index}");
            }
        };
        self.type_parameters.iter_mut().for_each(rename);
        self.rest.iter_mut().for_each(rename);
        let lists = self.constructor.iter_mut().chain(&mut self.bases);
        lists.flatten().for_each(rename);
    }

    /// 1 行にした見出し。見出しと同じ行に書いた本体は、値を持つメンバーと列挙子を除いて含める。
    pub(crate) fn display(&self) -> String {
        let is_other = |member: &Node<'_>| {
            !matches!(member.kind(), "," | ";")
                && !type_members::is_member(self.lang, member.kind())
        };
        let mut members = self.members();
        members.retain(is_other);
        if !self.is_inline || members.is_empty() {
            return self.display.clone();
        }
        let lines: Option<Vec<String>> = members
            .iter()
            .map(|member| one_line(&[*member], self.source))
            .collect();
        let body = lines.map_or_else(String::new, |lines| lines.join("; "));
        format!("{} {{ {body} }}", self.display)
    }

    /// 自分のほかの型が、メンバーを実装することを求められる型か。
    fn has_requirements(&self) -> bool {
        self.modifiers.contains("abstract")
            || self
                .subject
                .iter()
                .any(|word| matches!(word.as_str(), "interface" | "protocol" | "trait"))
    }

    /// 見出しを、変えた後の見出し `new` と比べる。
    pub(crate) fn compare(&self, new: &TypeHeader<'_>) -> HeaderChange {
        let parts = self.compare_parts(new);
        if parts == HeaderChange::Breaking || !(self.is_inline || new.is_inline) {
            return parts;
        }
        // 1 行に書いた本体は、先頭の行の比較がメンバーの変更も拾っていた。
        if self.only_adds_record_methods(new) || self.other_members() == new.other_members() {
            parts
        } else {
            HeaderChange::Unknown
        }
    }

    /// C# の位置指定 record に足したメソッドは、型とは別のシンボルとして調べる。
    /// 既存のメソッドの変更や削除、実装を要求する抽象メソッドの追加は除かない。
    fn only_adds_record_methods(&self, new: &TypeHeader<'_>) -> bool {
        if self.lang != LangId::CSharp
            || self.subject.first().is_none_or(|word| word != "record")
            || self.constructor.is_empty()
            || self.body.is_some_and(|body| body.has_error())
            || new.body.is_none_or(|body| body.has_error())
        {
            return false;
        }
        let mut old = self
            .members()
            .into_iter()
            .map(|member| tokens(member, self.source))
            .peekable();
        for member in new.members() {
            if old
                .next_if(|words| words.is_some() && *words == tokens(member, new.source))
                .is_some()
            {
                continue;
            }
            if member.kind() != "method_declaration" || member.child_by_field_name("body").is_none()
            {
                return false;
            }
        }
        old.next().is_none()
    }

    fn compare_parts(&self, new: &TypeHeader<'_>) -> HeaderChange {
        use HeaderChange::{Breaking, Compatible, Constructor, Same, Unknown};
        if matches!(self.lang, LangId::Rust | LangId::Tsx | LangId::Typescript) {
            // 公開の形は、API の差分が別に比べる。ここでは、書き方だけの変更かを決める。
            let is_same = self.subject == new.subject
                && self.modifiers == new.modifiers
                && self.annotations == new.annotations
                && self.type_parameters == new.type_parameters
                && self.bases == new.bases
                && self.rest == new.rest
                // `struct Rate;` と `struct Rate { … }` は、値の作り方が違う。
                && self.body.is_some() == new.body.is_some();
            return if is_same { Same } else { Unknown };
        }
        if self.subject != new.subject
            || self.type_parameters != new.type_parameters
            || self.rest != new.rest
        {
            return Breaking;
        }
        let is_kept = |base: &Vec<String>| new.bases.contains(base);
        let bases = if self.bases == new.bases {
            Same
        } else if !self.bases.iter().all(is_kept) || is_ordered(self.lang) {
            Breaking
        } else if self.bases.len() == new.bases.len() {
            Same
        } else if new.has_requirements() {
            // 足した基底のメンバーを、ほかのファイルの型が実装していないかもしれない。
            Unknown
        } else {
            Compatible
        };
        let modifiers = compare_modifiers(self.lang, &self.modifiers, &new.modifiers);
        let annotations = compare_annotations(&self.annotations, &new.annotations);
        let rest = [Breaking, Unknown, Compatible]
            .into_iter()
            .find(|change| [bases, modifiers, annotations].contains(change))
            .unwrap_or(Same);
        match rest {
            _ if self.constructor == new.constructor => rest,
            Breaking => Breaking,
            // 決められない所のある見出しは、先頭の行が変われば、変わったとする。
            Unknown if self.changes_first_line(new) => Unknown,
            _ => Constructor,
        }
    }

    /// 主コンストラクターの引数の末尾に足しただけか。
    pub(crate) fn appends_parameters(&self, new: &TypeHeader<'_>) -> bool {
        new.constructor.starts_with(&self.constructor)
    }

    /// 宣言の先頭の行が違うか。
    pub(crate) fn changes_first_line(&self, new: &TypeHeader<'_>) -> bool {
        self.first_line != new.first_line
    }

    /// 本体に直に書いたもの。
    fn members(&self) -> Vec<Node<'t>> {
        let mut found = self.body.map_or_else(Vec::new, children);
        if let Some(start) = found.iter().position(|node| node.kind() == "{") {
            found.drain(..=start);
        }
        found.retain(|node| node.kind() != "}");
        found
    }

    /// 本体のうち、値を持つメンバーと列挙子のほかの字句。読み取れなければ `None`。
    fn other_members(&self) -> Option<Vec<&str>> {
        let mut found = Vec::new();
        for child in self.members() {
            if type_members::is_member(self.lang, child.kind()) {
                // 読み取れないメンバーは、消えたかどうかも分からない。
                if child.has_error() {
                    return None;
                }
                continue;
            }
            if !matches!(child.kind(), "," | ";") {
                found.extend(tokens(child, self.source)?);
            }
        }
        Some(found)
    }
}

/// 基底の並ぶ順に意味のある言語か。
fn is_ordered(lang: LangId) -> bool {
    matches!(
        lang,
        LangId::C
            | LangId::Cpp
            | LangId::Go
            | LangId::Javascript
            | LangId::Python
            | LangId::Ruby
            | LangId::Rust
            | LangId::Tsx
            | LangId::Typescript
            | LangId::Zig
    )
}

/// 主コンストラクターの引数 1 つずつの字句。既定値は、有無だけを残す。
fn parameters(list: Node<'_>, source: &[u8]) -> Option<Vec<Vec<String>>> {
    let mut found = Vec::new();
    for parameter in children(list) {
        if !parameter.is_named() {
            continue;
        }
        if parameter.kind() == "modifiers" {
            // `class Rate private constructor(…)` の公開範囲。
            let words = tokens(parameter, source)?;
            found.push(words.into_iter().map(str::to_owned).collect());
            continue;
        }
        let mut words = Vec::new();
        for part in children(parameter) {
            if part.kind() == "=" {
                words.push("=".to_owned());
                break;
            }
            // C# の既定値は、`=` を持たない節になる。
            if part.kind().contains("literal") {
                words.push("=".to_owned());
                break;
            }
            if matches!(part.kind(), "attribute_list" | "val" | "var") {
                continue;
            }
            let own = match part.kind() {
                "modifiers" => modifier_words(part, source)?,
                _ => tokens(part, source)?,
            };
            words.extend(own.into_iter().map(str::to_owned));
        }
        found.push(words);
    }
    Some(found)
}

/// 引数の修飾子のうち、渡し方に効くもの。公開範囲は、プロパティのもの。
fn modifier_words<'t>(modifiers: Node<'t>, source: &'t [u8]) -> Option<Vec<&'t str>> {
    let mut found = Vec::new();
    for child in children(modifiers) {
        let text = child.utf8_text(source).ok()?.trim();
        if matches!(text, "vararg" | "noinline" | "crossinline") {
            found.push(text);
        }
    }
    Some(found)
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    let children = children(node).into_iter();
    children.filter(Node::is_named).collect()
}

/// 基底の型。基底のコンストラクターへ渡す引数と、委譲する式は含めない。
fn bases(lang: LangId, list: Node<'_>, source: &[u8]) -> Option<Vec<Vec<String>>> {
    let words = |node: Node<'_>| -> Option<Vec<String>> {
        Some(
            tokens(node, source)?
                .into_iter()
                .map(str::to_owned)
                .collect(),
        )
    };
    match lang {
        LangId::Kotlin => {
            let base = *named(list).first()?;
            let ty = match base.kind() {
                "constructor_invocation" | "explicit_delegation" => *named(base).first()?,
                _ => base,
            };
            Some(vec![words(ty)?])
        }
        LangId::CSharp => named(list)
            .into_iter()
            .filter(|base| base.kind() != "argument_list")
            .map(|base| words(base.child_by_field_name("type").unwrap_or(base)))
            .collect(),
        LangId::Java => {
            let mut types = named(list);
            if let [only] = types[..]
                && only.kind() == "type_list"
            {
                types = named(only);
            }
            types.into_iter().map(words).collect()
        }
        LangId::Php => named(list).into_iter().map(words).collect(),
        LangId::Python => {
            let bases = named(list).into_iter().map(words);
            bases.collect()
        }
        _ => Some(vec![words(list)?]),
    }
}

/// 修飾子の違い。
fn compare_modifiers(lang: LangId, old: &BTreeSet<&str>, new: &BTreeSet<&str>) -> HeaderChange {
    let is_default = |word: &&&str| match lang {
        LangId::Kotlin | LangId::Php => **word == "public",
        LangId::Swift | LangId::CSharp => **word == "internal",
        _ => false,
    };
    let mut changed = HeaderChange::Same;
    let removed = old.difference(new).filter(|word| !is_default(word));
    let added = new.difference(old).filter(|word| !is_default(word));
    // 足しても外しても、使う側に見えない語。
    let is_invisible = |word: &str| {
        matches!(
            (lang, word),
            (LangId::CSharp, "partial" | "unsafe" | "new")
                | (LangId::Java, "strictfp")
                | (LangId::Swift, "indirect")
        )
    };
    for word in removed {
        if is_invisible(word) {
            continue;
        }
        let is_wider = match (lang, *word) {
            // 公開範囲を広げるなら、書き換えた先の語がある。
            (_, "internal" | "package" | "private" | "fileprivate" | "protected") => {
                ["public", "open", "internal"]
                    .iter()
                    .any(|wide| new.contains(wide))
                    || lang == LangId::Kotlin
            }
            (LangId::Swift, "public") => new.contains("open"),
            (_, "abstract" | "final") => true,
            // Kotlin と Java の `sealed` を外すと、場合分けが網羅にならなくなる。
            (LangId::CSharp, "sealed") => true,
            _ => false,
        };
        if !is_wider {
            return HeaderChange::Breaking;
        }
        changed = HeaderChange::Compatible;
    }
    for word in added {
        if is_invisible(word) {
            continue;
        }
        let is_wider =
            matches!(
                (lang, *word),
                (LangId::Kotlin, "data" | "open")
                    | (LangId::CSharp | LangId::Java | LangId::Swift, "public")
                    | (LangId::Swift, "open")
                    | (LangId::CSharp, "readonly")
            ) || lang == LangId::CSharp && *word == "protected" && old.contains("private");
        if !is_wider {
            return HeaderChange::Breaking;
        }
        changed = HeaderChange::Compatible;
    }
    changed
}

/// 注釈の違い。型に付ける注釈は、足しただけなら使う側を壊さない。外すと、注釈から作っていたメンバーが
/// 無くなるかもしれない。
fn compare_annotations(old: &[TypeAnnotation], new: &[TypeAnnotation]) -> HeaderChange {
    let count = |list: &[TypeAnnotation], one: &TypeAnnotation| {
        list.iter().filter(|other| *other == one).count()
    };
    let is_kept = |one: &TypeAnnotation| one.is_harmless || count(new, one) >= count(old, one);
    let is_added = |one: &&TypeAnnotation| count(new, one) > count(old, one);
    if old.iter().all(is_kept) && new.iter().filter(is_added).all(|one| one.is_addable) {
        HeaderChange::Same
    } else {
        HeaderChange::Unknown
    }
}
