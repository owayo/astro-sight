//! 末尾に省略できる引数を足しただけの関数と、その変更の届かない使い方。
//!
//! 足した引数に届かないと構文だけで言い切れるのは、変更前の引数の数までの実引数をそのまま並べた、直接の
//! 呼び出しだけになる。値として渡した関数は、受け取った側がいくつの引数で呼ぶか分からない。末尾のラムダと
//! 引数の展開も、どの引数に届くか決まらない。

use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::{Node, Point};

use super::callable_contract::{Side, declaration_body};
use super::tree_walk::{Children, Walk, ancestors, walk_preorder};
use crate::language::{LangId, normalize_identifier};
use crate::models::symbol::{Symbol, SymbolKind};

mod outline;
mod sites;
#[cfg(test)]
mod tests;
mod types;

use outline::Outline;
pub(crate) use sites::{Sites, read};
use types::Types;
pub(crate) use types::{changed_types, may_declare_types};

/// 省略できる引数の構文を持ち、使い方を読む言語か。Python は、余った実引数が必ずエラーになるので、値として渡した
/// 利用も含めて宣言だけで決める。PHP は、関数を文字列で指せる (`array_walk($rows, 'convert')`)。
fn is_supported(lang: LangId) -> bool {
    match lang {
        LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Ruby
        | LangId::Kotlin
        | LangId::Swift
        | LangId::CSharp
        | LangId::Cpp => true,
        LangId::C
        | LangId::Php
        | LangId::Python
        | LangId::Java
        | LangId::Go
        | LangId::Rust
        | LangId::Zig
        | LangId::Bash
        | LangId::Xojo => false,
    }
}

/// 末尾に省略できる引数を足しただけの関数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Extended {
    lang: LangId,
    /// 変更前の、位置で渡す引数の数。
    before: usize,
    /// 名前で渡す引数を、初めて足した (Ruby)。`f(rate: 1)` は、引数のハッシュから、名前で渡す引数に変わる。
    first_keywords: bool,
    /// 囲む型の名前。同じ名前の関数をいくつかの型で変えていれば、どの型も持つ。
    owners: Vec<Option<String>>,
    /// 見出しと、見出しに書いた型の宣言に出る名前。
    pub(crate) mentions: BTreeSet<String>,
}

impl Extended {
    /// 関数の宣言 `old` を `new` に変えた変更が、末尾に省略できる引数を足しただけか。
    fn compare(
        lang: LangId,
        (old, old_source): (Node<'_>, &[u8]),
        (new, new_source): (Node<'_>, &[u8]),
    ) -> Option<Self> {
        let outer = ancestors(new);
        let (old, new) = (
            Outline::read(lang, old, old_source)?,
            Outline::read(lang, new, new_source)?,
        );
        let added = new.added_to(&old)?;
        if sites::is_replaceable(lang, &new, &outer, new_source) {
            return None;
        }
        Some(Self {
            lang,
            before: old.positional(),
            first_keywords: added.has_keywords && !old.has_keywords(),
            owners: vec![sites::owner(lang, &outer, new_source)],
            mentions: BTreeSet::new(),
        })
    }

    /// 同じ名前の、別の関数の変更と合わせる。
    fn join(&mut self, other: Self) {
        self.before = self.before.min(other.before);
        self.first_keywords |= other.first_keywords;
        self.owners.extend(other.owners);
        self.mentions.extend(other.mentions);
    }

    /// 実引数を渡しすぎず、変更の届かない呼び出しか。
    fn accepts(&self, call: &sites::Call) -> bool {
        call.arguments <= self.before && !(self.first_keywords && call.has_keywords)
    }

    /// 同じ名前の別の宣言 `other` のために、呼び出しの指す先か、`other` そのものが変わりうるか。
    fn competes_with(&self, other: &sites::Definition) -> bool {
        match self.lang {
            // 多重定義は無い。
            LangId::Javascript | LangId::Typescript | LangId::Tsx | LangId::Ruby => false,
            // 多重定義は、別のファイルのヘッダーにも、引数の型の名前空間にも書ける。
            LangId::Cpp => true,
            _ => {
                let is_member = self.owners.iter().any(Option::is_some);
                self.owners.contains(&other.owner) || is_member && other.replaces
            }
        }
    }
}

/// 末尾に省略できる引数を足しただけの関数。
#[derive(Default)]
pub(crate) struct ExtendedFunctions(HashMap<String, Extended>);

impl ExtendedFunctions {
    /// `changed` は、新しい側で変えた宣言。同じ名前の変更がどれも引数を足しただけの名前を集める。
    pub(crate) fn of<'n>(
        lang: LangId,
        new: Side<'_>,
        changed: impl IntoIterator<Item = &'n Symbol>,
        old: impl FnOnce() -> Option<Side<'n>>,
    ) -> Self {
        let changed: Vec<&Symbol> = changed.into_iter().collect();
        if !is_supported(lang) || changed.is_empty() || new.root.has_error() {
            return Self::default();
        }
        let Some(old) = old().filter(|old| !old.root.has_error()) else {
            return Self::default();
        };
        let wanted: HashSet<&str> = changed.iter().map(|symbol| symbol.name.as_str()).collect();
        let (before, after) = (declarations(old, &wanted), declarations(new, &wanted));
        let types = OnceCell::new();
        let mut found: HashMap<&str, Option<Extended>> = HashMap::new();
        let mut compared = HashSet::new();
        for symbol in changed {
            let key = (symbol.container.as_deref(), symbol.name.as_str());
            compared.insert(key);
            // 同じ名前の宣言がいくつかあれば、多重定義の選ばれ方が変わりうる。
            let pair = match (before.get(&key), after.get(&key)) {
                (Some(before), Some(after)) => match (before.as_slice(), after.as_slice()) {
                    ([before], [after]) => {
                        declaration(old, lang, before).zip(declaration(new, lang, after))
                    }
                    _ => None,
                },
                _ => None,
            };
            let extended = pair.and_then(|(before, after)| {
                let extended = Extended::compare(lang, (before, old.source), (after, new.source))?;
                let (old_types, new_types) =
                    types.get_or_init(|| (Types::read(lang, old), Types::read(lang, new)));
                let mentions = types::unchanged_mentions(
                    lang,
                    (after, key.0),
                    (old, old_types),
                    (new, new_types),
                )?;
                Some(Extended {
                    mentions,
                    ..extended
                })
            });
            found
                .entry(&symbol.name)
                .and_modify(|known| match (known.as_mut(), extended.clone()) {
                    (Some(known), Some(extended)) => known.join(extended),
                    _ => *known = None,
                })
                .or_insert(extended);
        }
        // 公開していない型のメソッドのように、`changed` に無い同じ名前の宣言も、変えていれば壊れうる。
        for key in before.keys().chain(after.keys()) {
            let headers = |side: Side<'_>, symbols: Option<&Vec<&Symbol>>| -> Vec<Vec<u8>> {
                let symbols = symbols.into_iter().flatten();
                let headers = symbols.filter_map(|symbol| header(side, lang, symbol));
                headers.map(<[u8]>::to_owned).collect()
            };
            if !compared.contains(key)
                && headers(old, before.get(key)) != headers(new, after.get(key))
            {
                found.insert(key.1, None);
            }
        }
        let names = found.into_iter().filter_map(|(name, extended)| {
            Some((normalize_identifier(lang, name).into_owned(), extended?))
        });
        Self(names.collect())
    }

    /// `name` は、[`normalize_identifier`] を通した名前。
    pub(crate) fn get(&self, name: &str) -> Option<&Extended> {
        self.0.get(name)
    }

    pub(crate) fn remove(&mut self, name: &str) {
        self.0.remove(name);
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }
}

/// 囲む型と名前 → 宣言。
type Declarations<'a> = HashMap<(Option<&'a str>, &'a str), Vec<&'a Symbol>>;

fn declarations<'a>(side: Side<'a>, wanted: &HashSet<&str>) -> Declarations<'a> {
    let mut found = Declarations::new();
    for symbol in side.symbols {
        if wanted.contains(symbol.name.as_str()) {
            let key = (symbol.container.as_deref(), symbol.name.as_str());
            found.entry(key).or_default().push(symbol);
        }
    }
    found
}

/// `symbol` のノード。
fn node_of<'a>(side: Side<'a>, symbol: &Symbol) -> Option<Node<'a>> {
    let point = |at: &crate::models::location::Point| Point::new(at.line, at.column);
    let (start, end) = (point(&symbol.range.start), point(&symbol.range.end));
    side.root.descendant_for_point_range(start, end)
}

/// 宣言の、本体を除いた部分。
pub(crate) fn header<'a>(side: Side<'a>, lang: LangId, symbol: &Symbol) -> Option<&'a [u8]> {
    let node = node_of(side, symbol)?;
    let body = declaration_body(node, lang).flatten();
    let end = body.map_or(node.end_byte(), |body| body.start_byte());
    side.source.get(node.start_byte()..end)
}

/// 関数の宣言のノード。
fn declaration<'a>(side: Side<'a>, lang: LangId, symbol: &Symbol) -> Option<Node<'a>> {
    let node = node_of(side, symbol)?;
    let is_function = matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
        || node.kind() == "variable_declarator";
    (is_function && declaration_body(node, lang).is_some()).then_some(node)
}
