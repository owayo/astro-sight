//! 名前で引く式に渡す名前のうち、文字列リテラルで決まっている部分。

use tree_sitter::Node;

use super::super::removed_scope::python_string_value;
use super::ungroup;

/// 実行時に決まる部分の印で、任意の文字列を表す。`python_string_value` が補間を置き換える文字と同じ。
pub(super) const UNKNOWN: char = '\0';

/// 名前の式がとりうる値。
pub(super) enum LookupName {
    /// 文字列リテラルだけで決まる。
    Literal(String),
    /// 一部が文字列リテラルで決まる。残りは [`UNKNOWN`]。
    Partial(String),
    /// どの名前にもなりうる。
    Any,
}

impl LookupName {
    /// f-string と、`+` でつないだ文字列リテラルを読む。`%` や `.format()` は、どの名前にもなりうる。
    pub(super) fn of(expr: Node<'_>, source: &[u8]) -> Self {
        let mut name = String::new();
        let mut operands = vec![expr];
        while let Some(operand) = operands.pop() {
            let operand = ungroup(operand);
            if operand.kind() == "binary_operator"
                && operand
                    .child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == "+")
            {
                operands.extend(operand.child_by_field_name("right"));
                operands.extend(operand.child_by_field_name("left"));
                continue;
            }
            let value = matches!(operand.kind(), "string" | "concatenated_string")
                .then(|| python_string_value(operand, source))
                .flatten();
            match value {
                Some(value) => name.push_str(&value),
                None => name.push(UNKNOWN),
            }
        }
        if !name.contains(UNKNOWN) {
            Self::Literal(name)
        } else if name.chars().all(|c| c == UNKNOWN) {
            Self::Any
        } else {
            Self::Partial(name)
        }
    }
}

/// 一部が決まっている名前 `partial` が、`name` になりうるか。
pub(super) fn may_equal(partial: &str, name: &str) -> bool {
    let mut parts = partial.split(UNKNOWN);
    let head = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(head) else {
        return false;
    };
    if let Some(tail) = parts.next_back() {
        let Some(middle) = rest.strip_suffix(tail) else {
            return false;
        };
        rest = middle;
    } else if !rest.is_empty() {
        return false;
    }
    parts.all(|part| {
        let found = rest.split_once(part);
        rest = found.map_or(rest, |(_, after)| after);
        found.is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `getattr(x, <expr>)` の名前を読む。分からない部分は `*` で表す。
    fn read(expr: &str) -> String {
        let source = format!("getattr(x, {expr})");
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        assert!(!tree.root_node().has_error(), "{expr}");
        let call = tree.root_node().named_child(0).unwrap().named_child(0);
        let args = call.unwrap().child_by_field_name("arguments").unwrap();
        match LookupName::of(args.named_child(1).unwrap(), source.as_bytes()) {
            LookupName::Literal(name) => format!("literal {name}"),
            LookupName::Partial(name) => format!("partial {}", name.replace(UNKNOWN, "*")),
            LookupName::Any => "any".to_owned(),
        }
    }

    #[test]
    fn lookup_names_keep_the_parts_written_as_string_literals() {
        for (expr, expected) in [
            ("'settle'", "literal settle"),
            ("'set' r'tle'", "literal settle"),
            ("('set' + 'tle')", "literal settle"),
            ("''", "literal "),
            ("f'on_{event}'", "partial on_*"),
            ("f'{verb!r:>{width}}tle'", "partial *tle"),
            ("'on_' f'{event}_{step}'", "partial on_*_*"),
            ("'on_' + event", "partial on_*"),
            ("prefix + ('_' + step) + '_done'", "partial *_*_done"),
            // 連結の一部だけが分からなくても、残りの部分は読める。
            ("'on_%s' % event + '_done'", "partial *_done"),
            ("'on_' + '\\N{DIGIT ONE}'", "partial on_*"),
            ("name", "any"),
            ("f'{name}'", "any"),
            ("name + suffix", "any"),
            ("'\\N{LATIN SMALL LETTER S}ettle'", "any"),
            ("'on_%s' % event", "any"),
            ("'on_{}'.format(event)", "any"),
            ("'_'.join(['on', event])", "any"),
            ("f'ON_{event}'.lower()", "any"),
            ("'on_' * 2", "any"),
        ] {
            assert_eq!(read(expr), expected, "{expr}");
        }
    }

    /// 長い連結でもスタックを使わず、最初と最後の部分を読む。
    #[test]
    fn long_concatenations_are_read_without_recursion() {
        let expr = format!("'on_' + {}'_done'", "event + ".repeat(20_000));
        assert_eq!(
            read(&expr),
            format!("partial on_{}_done", "*".repeat(20_000))
        );
    }

    #[test]
    fn partial_names_match_only_names_that_keep_the_written_parts_in_order() {
        for (partial, matching, others) in [
            ("on_*", ["on_start", "on_"], ["settle", "on"]),
            ("*tle", ["settle", "tle"], ["settled", "le"]),
            ("set*", ["settle", "set"], ["opening", "reset"]),
            ("s*t*e", ["settle", "ste"], ["sel", "stel"]),
            // 決まっている部分どうしは重ならない。
            ("sett*ttle", ["settttle", "sett_ttle"], ["settle", "sett"]),
            ("*a*b*", ["ab", "xaybz"], ["ba", "a"]),
            ("a*b*c", ["abc", "a_b_c"], ["ac", "acb"]),
        ] {
            let partial = partial.replace('*', "\0");
            for name in matching {
                assert!(may_equal(&partial, name), "{partial:?}, {name}");
            }
            for name in others {
                assert!(!may_equal(&partial, name), "{partial:?}, {name}");
            }
        }
        assert!(may_equal("settle", "settle") && !may_equal("settle", "settled"));
    }
}
