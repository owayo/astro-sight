//! Ruby のメソッドの公開範囲。
//!
//! `private`・`protected`・`public` は、宣言の行に書くとは限らない。語だけの行は、同じ本体の後ろのメソッドに
//! 効く。`private :name` は、書いた場所によらず名前で効く。クラスメソッドには、`private_class_method` か、
//! `class << self` の中の `private` だけが効く。

use tree_sitter::Node;

/// 狭い順に並べた公開範囲。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RubyVisibility {
    Private,
    Protected,
    Public,
}

/// 公開範囲を変える語の効くメソッド。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RubyMethods {
    Instance,
    Class,
}

/// 公開範囲を変える語。`module_function` にした関数は `Mod.name` で呼べるので、公開とみなす。
fn keyword(word: &str) -> Option<(RubyMethods, RubyVisibility)> {
    match word {
        "private" => Some((RubyMethods::Instance, RubyVisibility::Private)),
        "protected" => Some((RubyMethods::Instance, RubyVisibility::Protected)),
        "module_function" | "public" => Some((RubyMethods::Instance, RubyVisibility::Public)),
        "private_class_method" => Some((RubyMethods::Class, RubyVisibility::Private)),
        "public_class_method" => Some((RubyMethods::Class, RubyVisibility::Public)),
        _ => None,
    }
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

/// 受け手の無い呼び出し `private :total` の、語と引数の並び。
fn bare_call<'t>(
    node: Node<'t>,
    source: &[u8],
) -> Option<((RubyMethods, RubyVisibility), Node<'t>)> {
    if node.kind() != "call" || node.child_by_field_name("receiver").is_some() {
        return None;
    }
    let word = keyword(text(node.child_by_field_name("method")?, source))?;
    Some((word, node.child_by_field_name("arguments")?))
}

/// 公開範囲を変える文と、名指した名前 (`private :total, "other"`・`private %i[total]`)。
pub(crate) fn named_methods<'s>(
    statement: Node<'_>,
    source: &'s [u8],
) -> Option<((RubyMethods, RubyVisibility), Vec<&'s str>)> {
    let (word, arguments) = bare_call(statement, source)?;
    let mut names = Vec::new();
    let mut open = vec![arguments];
    while let Some(node) = open.pop() {
        match node.kind() {
            "argument_list" | "array" | "symbol_array" => {
                let mut cursor = node.walk();
                open.extend(node.named_children(&mut cursor));
            }
            "simple_symbol" => names.push(text(node, source).trim_start_matches(':')),
            "bare_symbol" => names.push(text(node, source)),
            "string" => names.push(text(node, source).trim_matches(['"', '\''])),
            _ => {}
        }
    }
    Some((word, names))
}

/// `body` の直下の文が、`name` の `methods` に付ける公開範囲。後の文が勝つ。
fn override_in(
    body: Node<'_>,
    source: &[u8],
    methods: RubyMethods,
    name: &str,
) -> Option<RubyVisibility> {
    let mut cursor = body.walk();
    let statements = body.named_children(&mut cursor);
    let found = statements.filter_map(|statement| {
        let ((target, visibility), names) = named_methods(statement, source)?;
        (target == methods && names.contains(&name)).then_some(visibility)
    });
    found.last()
}

/// `method` か `singleton_method` の節の公開範囲。決められない形は公開とみなす。
pub(crate) fn of_method(method: Node<'_>, source: &[u8]) -> RubyVisibility {
    let methods = if method.kind() == "singleton_method" {
        RubyMethods::Class
    } else {
        RubyMethods::Instance
    };
    let (Some(name), Some(body)) = (method.child_by_field_name("name"), method.parent()) else {
        return RubyVisibility::Public;
    };
    // `private def total`
    if body.kind() == "argument_list" {
        let word = body.parent().and_then(|call| bare_call(call, source));
        let word = word.filter(|((target, _), _)| *target == methods);
        return word.map_or(RubyVisibility::Public, |((_, visibility), _)| visibility);
    }
    if !matches!(body.kind(), "block_body" | "body_statement" | "program") {
        return RubyVisibility::Public;
    }
    let name = text(name, source);
    if let Some(visibility) = override_in(body, source, methods, name) {
        return visibility;
    }
    if methods == RubyMethods::Class {
        return RubyVisibility::Public;
    }
    // `class << self` の中のメソッドには、外側のクラスの `private_class_method :name` も効く。
    let singleton = body
        .parent()
        .filter(|class| class.kind() == "singleton_class");
    if let Some(outer) = singleton.and_then(|class| class.parent())
        && let Some(visibility) = override_in(outer, source, RubyMethods::Class, name)
    {
        return visibility;
    }
    // 語だけの行は、後ろのメソッドに効く。
    let mut cursor = body.walk();
    let before = body
        .named_children(&mut cursor)
        .take_while(|statement| statement.id() != method.id());
    let words = before
        .filter(|statement| statement.kind() == "identifier")
        .filter_map(|word| keyword(text(word, source)));
    let last = words
        .filter(|(target, _)| *target == RubyMethods::Instance)
        .last();
    last.map_or(RubyVisibility::Public, |(_, visibility)| visibility)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// ソースの中のメソッドを、書いた順に (名前, 公開範囲) で並べる。
    fn visibilities(source: &str) -> Vec<(String, RubyVisibility)> {
        let bytes = source.as_bytes();
        let tree = parser::parse_source(bytes, LangId::Ruby).unwrap();
        let mut found = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if matches!(node.kind(), "method" | "singleton_method") {
                let name = node.child_by_field_name("name").unwrap();
                found.push((text(name, bytes).to_owned(), of_method(node, bytes)));
            }
            let mut cursor = node.walk();
            let children: Vec<_> = node.named_children(&mut cursor).collect();
            stack.extend(children.into_iter().rev());
        }
        found
    }

    fn assert_visibilities(source: &str, expected: &[(&str, RubyVisibility)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(name, visibility)| ((*name).to_owned(), *visibility))
            .collect();
        assert_eq!(visibilities(source), expected, "{source}");
    }

    use RubyVisibility::{Private, Protected, Public};

    #[test]
    fn a_bare_keyword_applies_to_the_methods_after_it() {
        assert_visibilities(
            "class Rates\n  def total(value)\n    round(value)\n  end\n\n  private\n\n  def round(value)\n    value.to_i\n  end\n\n  protected\n\n  def same?(other)\n    true\n  end\n\n  public\n\n  def name\n  end\nend\n",
            &[
                ("total", Public),
                ("round", Private),
                ("same?", Protected),
                ("name", Public),
            ],
        );
    }

    #[test]
    fn a_named_keyword_applies_wherever_it_is_written() {
        assert_visibilities(
            "class Rates\n  def total; end\n  def round; end\n  def scale; end\n  def label; end\n  private :round, \"scale\"\n  protected %i[label]\nend\n",
            &[
                ("total", Public),
                ("round", Private),
                ("scale", Private),
                ("label", Protected),
            ],
        );
    }

    #[test]
    fn a_keyword_before_def_applies_only_to_that_method() {
        assert_visibilities(
            "class Rates\n  private def round(value)\n    value\n  end\n\n  def total; end\nend\n",
            &[("round", Private), ("total", Public)],
        );
    }

    #[test]
    fn a_nested_body_keeps_its_own_visibility() {
        assert_visibilities(
            "class Rates\n  private\n\n  class Inner\n    def open; end\n  end\n\n  def hidden; end\nend\n\ndef top; end\n",
            &[("open", Public), ("hidden", Private), ("top", Public)],
        );
    }

    #[test]
    fn class_methods_ignore_a_bare_private() {
        assert_visibilities(
            "class Rates\n  private\n\n  def self.make; end\n  def self.build; end\n  private_class_method :build\n\n  class << self\n    def open; end\n    def parse; end\n\n    private\n\n    def read; end\n  end\n  private_class_method :parse\nend\n",
            &[
                ("make", Public),
                ("build", Private),
                ("open", Public),
                ("parse", Private),
                ("read", Private),
            ],
        );
    }

    #[test]
    fn module_functions_stay_public() {
        assert_visibilities(
            "module Rounding\n  private\n\n  def hidden; end\n\n  module_function\n\n  def helper; end\nend\n",
            &[("hidden", Private), ("helper", Public)],
        );
    }

    /// 存在しないノード名は 1 つもマッチしないだけで、エラーにならない。
    #[test]
    fn node_kinds_exist_in_the_grammar() {
        let language = LangId::Ruby.ts_language();
        for kind in [
            "method",
            "singleton_method",
            "singleton_class",
            "class",
            "module",
            "body_statement",
            "block_body",
            "program",
            "argument_list",
            "call",
            "identifier",
            "simple_symbol",
            "bare_symbol",
            "symbol_array",
            "array",
            "string",
        ] {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{kind}");
        }
    }
}
