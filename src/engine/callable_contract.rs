//! 関数・メソッドの見出しを、呼び出し方と戻り値の契約で比べる。
//!
//! 影響の分析 (`impact`) と API の差分は、見出しの文字列の違いから、呼び出し側を直す変更の候補を拾う。
//! 折り返し・コメント・`{` の位置・修飾子の順・呼び出す側が書けない引数の名前のような書き換えは、文字列が
//! 変わっても既存の呼び出しが変わらず通る。ここでは旧新の宣言から契約にあたる字句の列を取り出し、同じだと
//! 確かめられた名前だけを返す。言語ごとの違いは [`rules`] の表に置く。
//!
//! 次のどれかなら、契約が同じとは言わない (呼び出す側は、これまでどおり変更として扱う)。
//!
//! - どちらかのファイルに構文エラーがある、または見出しに読み取れない形がある
//! - 同じ名前の宣言が、囲む宣言・並ぶ順まで 1 対 1 に対応しない
//! - 害が無いと分からない注釈・修飾子が違う
//! - 戻り値の型を本体から決める関数で、本体が違う
//! - 見出しに書いた名前を取り込む import や、その名前の宣言が違う

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::{python_signature, rust_signature};
use crate::language::LangId;
use crate::models::symbol::{Symbol, SymbolKind};

mod annotations;
mod bindings;
mod header;
mod rules;
#[cfg(test)]
mod tests;

pub(crate) use annotations::{TypeAnnotation, type_annotations};
use bindings::Bindings;
use header::{Header, Token, as_name, infers_return_type, is_comment};
pub(crate) use header::{declared_name, is_literal as is_literal_node};
use rules::{Rules, callable_body, is_ruby_visibility, owner_kinds};
pub(crate) use rules::{bound_function, declaration_body, function_variable_name, is_annotation};

/// 旧新のファイルの片側。
#[derive(Clone, Copy)]
pub(crate) struct Side<'a> {
    pub(crate) root: Node<'a>,
    pub(crate) source: &'a [u8],
    pub(crate) symbols: &'a [Symbol],
}

/// 旧新の契約が同じだと確かめられた関数・メソッド。
#[derive(Default)]
pub(crate) struct UnchangedContracts {
    /// 所有する型と名前。
    members: HashSet<(Option<String>, String)>,
    /// ファイルにある同じ名前の宣言が、どれも同じ名前。
    names: HashSet<String>,
}

impl UnchangedContracts {
    /// `wanted` の名前の宣言を、同じパスの旧新のファイルで比べる。
    pub(crate) fn compare<'a>(
        lang: LangId,
        old: Side<'a>,
        new: Side<'a>,
        wanted: &HashSet<&str>,
    ) -> Self {
        let mut unchanged = Self::default();
        if wanted.is_empty() || old.root.has_error() || new.root.has_error() {
            return unchanged;
        }
        let Some(rules) = rules::rules(lang) else {
            return unchanged;
        };
        let mut before = declarations(lang, &rules, old, wanted);
        let mut after = declarations(lang, &rules, new, wanted);
        let mut same: Vec<Key<'a>> = Vec::new();
        for (key, old) in &mut before {
            if let Some(new) = after.get_mut(key)
                && are_same(old, new)
            {
                same.push(*key);
            }
        }
        if lang == LangId::Rust {
            let imports = |side: Side<'_>| {
                rust_signature::rust_parameter_import_environment(side.root, side.source)
            };
            if !same.is_empty()
                && !imports(old)
                    .zip(imports(new))
                    .is_some_and(|(old, new)| old == new)
            {
                same.clear();
            }
        } else {
            retain_with_same_bindings(lang, &rules, (old, new), (&before, &after), &mut same);
        }
        let same: HashSet<Key<'a>> = same.into_iter().collect();
        let changed: HashSet<&str> = before
            .keys()
            .chain(after.keys())
            .filter(|key| !same.contains(*key))
            .map(|(_, name)| *name)
            .collect();
        for (container, name) in same {
            if !changed.contains(name) {
                unchanged.names.insert(name.to_owned());
            }
            unchanged
                .members
                .insert((container.map(str::to_owned), name.to_owned()));
        }
        unchanged
    }

    /// ファイルにある `name` の宣言が、所有する型によらず、どれも変わっていないか。
    pub(crate) fn contains_name(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// `所有する型.名前` か、型に属さない `名前` の宣言が変わっていないか。
    pub(crate) fn contains_member(&self, qualified: &str) -> bool {
        let (container, name) = match qualified.rsplit_once('.') {
            Some((container, name)) => (Some(container.to_owned()), name),
            None => (None, qualified),
        };
        self.members.contains(&(container, name.to_owned()))
    }
}

/// 所有する型と名前。
type Key<'a> = (Option<&'a str>, &'a str);

/// 名前ごとの、ファイルに並ぶ順の契約。読み取れなかった宣言は `None`。
type Declarations<'a, 'r> = HashMap<Key<'a>, Vec<Option<Contract<'a, 'r>>>>;

/// 宣言 1 つの契約。
struct Contract<'a, 'r> {
    /// 囲む宣言の見出しと、並びの中でこの宣言に効く文。
    scope: blake3::Hash,
    tokens: Vec<Token<'a>>,
    names: Vec<&'a str>,
    assumed: Vec<&'static str>,
    /// 呼び出す側の警告を止める注釈。足すのは害が無く、外すと警告が出る。
    quiets: Vec<&'static str>,
    /// 戻り値の型を決める本体。
    body: Option<(Header<'a, 'r>, Node<'a>)>,
}

/// 対応する宣言の契約がすべて同じか。
fn are_same<'a, 'r>(
    old: &mut [Option<Contract<'a, 'r>>],
    new: &mut [Option<Contract<'a, 'r>>],
) -> bool {
    old.len() == new.len()
        && old.iter_mut().zip(new).all(|pair| {
            let (Some(old), Some(new)) = pair else {
                return false;
            };
            old.scope == new.scope
                && old.tokens == new.tokens
                && old.quiets.iter().all(|name| new.quiets.contains(name))
                && match (&mut old.body, &mut new.body) {
                    (None, None) => true,
                    (Some((old, old_body)), Some((new, new_body))) => {
                        old.has_same_body(*old_body, new, *new_body)
                    }
                    _ => false,
                }
        })
}

/// 見出しに書いた名前と、宣言そのものの名前の指す先が、旧新で同じものだけを残す。
fn retain_with_same_bindings<'a>(
    lang: LangId,
    rules: &Rules,
    (old, new): (Side<'a>, Side<'a>),
    (before, after): (&Declarations<'a, '_>, &Declarations<'a, '_>),
    same: &mut Vec<Key<'a>>,
) {
    let contracts = |key: &Key<'a>| {
        [before, after]
            .into_iter()
            .filter_map(|declarations| declarations.get(key))
            .flatten()
            .flatten()
            .collect::<Vec<_>>()
    };
    let mut names: HashSet<&str> = HashSet::new();
    for key in same.iter() {
        names.insert(key.1);
        for contract in contracts(key) {
            names.extend(&contract.names);
            names.extend(&contract.assumed);
        }
    }
    if names.is_empty() {
        return;
    }
    let old = Bindings::collect(lang, rules, old, &names);
    let new = Bindings::collect(lang, rules, new, &names);
    same.retain(|key| {
        contracts(key)
            .into_iter()
            .all(|contract| old.agree(&new, key.1, &contract.names, &contract.assumed))
    });
}

type Position = (usize, usize);

/// 走査中の祖先 1 段。
struct Frame<'a> {
    node: Node<'a>,
    /// 前に並ぶ文のうち、この宣言にも効くもの (`private:`・`package` など)。
    section: Option<blake3::Hash>,
    /// この宣言のすぐ前に付くもの (デコレーター・オーバーロードの宣言)。
    prefixes: Vec<Node<'a>>,
    next_section: Option<blake3::Hash>,
    /// Swift の `#if` に入る前の `next_section`。
    outer_sections: Vec<Option<blake3::Hash>>,
    next_prefixes: Vec<Node<'a>>,
    scope: Option<blake3::Hash>,
}

impl<'a> Frame<'a> {
    fn new(node: Node<'a>) -> Self {
        Self {
            node,
            section: None,
            prefixes: Vec::new(),
            next_section: None,
            outer_sections: Vec::new(),
            next_prefixes: Vec::new(),
            scope: None,
        }
    }

    /// 並びの前から渡されたものを `child` に付け、`child` が後の宣言に効くなら覚える。
    fn place(&mut self, child: &mut Frame<'a>, lang: LangId, rules: &Rules, source: &'a [u8]) {
        child.section = self.next_section;
        if is_prefix(child.node, lang, rules, source) {
            self.next_prefixes.push(child.node);
            return;
        }
        child.prefixes = std::mem::take(&mut self.next_prefixes);
        if is_section(child.node, lang, rules, source) {
            self.enter_section(child.node, lang, rules, source);
        }
    }

    fn enter_section(&mut self, section: Node<'a>, lang: LangId, rules: &Rules, source: &'a [u8]) {
        let mut header = Header::new(lang, rules, source, false);
        header.node(section);
        let tokens = header.take_tokens();
        // ほかの文は前の文に代わるが、Swift の `#if` は入れ子になる。
        let outer = self.next_section.filter(|_| lang == LangId::Swift);
        if lang == LangId::Swift {
            let is = |start: &[u8]| source[section.byte_range()].starts_with(start);
            if is(b"#endif") {
                self.next_section = self.outer_sections.pop().flatten();
                return;
            }
            if is(b"#if") {
                self.outer_sections.push(self.next_section);
            }
        }
        self.next_section = Some(digest(outer.unwrap_or_else(|| blake3::hash(b"")), &tokens));
    }
}

fn is_section(node: Node<'_>, lang: LangId, rules: &Rules, source: &[u8]) -> bool {
    rules.sections.contains(&node.kind())
        && match lang {
            LangId::Ruby => node.utf8_text(source).is_ok_and(is_ruby_visibility),
            // `namespace A { … }` は、中の宣言だけを囲む。
            LangId::Php => node.child_by_field_name("body").is_none(),
            _ => true,
        }
}

fn is_prefix(node: Node<'_>, lang: LangId, rules: &Rules, source: &[u8]) -> bool {
    if node.kind() == "export_statement" {
        return node
            .child_by_field_name("declaration")
            .is_some_and(is_overload);
    }
    rules.prefixes.contains(&node.kind())
        && (lang != LangId::Ruby
            || node
                .child_by_field_name("method")
                .is_some_and(|method| method.utf8_text(source) == Ok("sig")))
}

/// TypeScript のオーバーロードの宣言か。
fn is_overload(node: Node<'_>) -> bool {
    matches!(node.kind(), "function_signature" | "method_signature")
}

/// `wanted` の名前の宣言を集める。
fn declarations<'a, 'r>(
    lang: LangId,
    rules: &'r Rules,
    side: Side<'a>,
    wanted: &HashSet<&str>,
) -> Declarations<'a, 'r> {
    // 同じ名前の値の宣言があれば、どちらの変更か決められないので、読み取れない宣言として数える。
    let mut targets: Vec<(Position, Position, usize)> = side
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| {
            wanted.contains(symbol.name.as_str())
                && matches!(
                    symbol.kind,
                    SymbolKind::Function
                        | SymbolKind::Method
                        | SymbolKind::Variable
                        | SymbolKind::Constant
                        | SymbolKind::Field
                )
        })
        .map(|(index, symbol)| {
            let (start, end) = (&symbol.range.start, &symbol.range.end);
            ((start.line, start.column), (end.line, end.column), index)
        })
        .collect();
    targets.sort_unstable();
    let mut found: HashMap<usize, Contract<'a, 'r>> = HashMap::new();
    let mut frames: Vec<Frame<'a>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(side.root, Children::Named, |node, depth| {
        frames.truncate(depth);
        if is_comment(node) {
            return ControlFlow::Continue(Walk::Skip);
        }
        let mut frame = Frame::new(node);
        if let Some(parent) = frames.last_mut() {
            parent.place(&mut frame, lang, rules, side.source);
        }
        frames.push(frame);
        let (start, end) = (node.start_position(), node.end_position());
        let (start, end) = ((start.row, start.column), (end.row, end.column));
        let first = targets.partition_point(|target| target.0 < start);
        // 対象の宣言を含まない部分は辿らない。
        if targets.get(first).is_none_or(|target| target.0 >= end) {
            return ControlFlow::Continue(Walk::Skip);
        }
        for &(target_start, target_end, index) in &targets[first..] {
            if target_start != start {
                break;
            }
            if target_end == end
                && !found.contains_key(&index)
                && let Some(body) = callable_body(node, lang)
                && let Some(contract) = contract(
                    lang,
                    rules,
                    side.source,
                    &side.symbols[index].name,
                    body,
                    &mut frames,
                )
            {
                found.insert(index, contract);
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    // 宣言は、ファイルに並ぶ順にそろえる。
    let mut declarations = Declarations::new();
    for (_, _, index) in targets {
        let symbol = &side.symbols[index];
        declarations
            .entry((symbol.container.as_deref(), symbol.name.as_str()))
            .or_default()
            .push(found.remove(&index));
    }
    declarations
}

/// `frames` の最後の宣言の契約。
fn contract<'a, 'r>(
    lang: LangId,
    rules: &'r Rules,
    source: &'a [u8],
    name: &str,
    body: Option<Node<'a>>,
    frames: &mut [Frame<'a>],
) -> Option<Contract<'a, 'r>> {
    let declaration = frames.last()?.node;
    // C と C++ では、引数の関数ポインターの名前も、囲む関数の範囲を指すシンボルになる。
    if declared_name(lang, declaration)?.utf8_text(source) != Ok(name) {
        return None;
    }
    if lang == LangId::Rust {
        let tokens = rust_signature::rust_parameter_pattern_contract(declaration, source)?;
        return Some(Contract {
            scope: blake3::hash(b""),
            tokens: tokens
                .into_iter()
                .map(|token| Token::Text(token.into()))
                .collect(),
            names: Vec::new(),
            assumed: Vec::new(),
            quiets: Vec::new(),
            body: None,
        });
    }
    // `namespace A;` は後に続く宣言に、`namespace A { … }` は中の宣言に効く。
    let namespaced = lang == LangId::Php
        && frames
            .iter()
            .any(|frame| frame.section.is_some() || frame.node.kind() == "namespace_definition");
    let scope = scope(lang, rules, source, namespaced, frames)?;
    if lang == LangId::Python {
        // lambda の式本体は API の一部。呼び出し側だけを比較する impact で見出しを読む。
        if declaration.kind() != "function_definition" {
            return None;
        }
        let header = python_signature::normalize_function_header(declaration, source)?;
        return Some(Contract {
            scope,
            tokens: vec![Token::Text(header.into())],
            names: python_names(declaration, source),
            assumed: Vec::new(),
            quiets: Vec::new(),
            body: None,
        });
    }
    let function = bound_function(declaration, lang).unwrap_or(declaration);
    let (own, enclosing) = frames.split_last()?;
    let owner = enclosing
        .iter()
        .rev()
        .map(|frame| frame.node)
        .find(|node| owner_kinds(lang).contains(&node.kind()));
    // オーバーロードの宣言のほかは、関数を差し替えうる。
    let decorated = own
        .prefixes
        .iter()
        .any(|prefix| !is_overload(overload_of(*prefix)));
    let inferred =
        body.is_some_and(|body| infers_return_type(lang, declaration, function, body, source));
    let mut header = Header::new(lang, rules, source, namespaced);
    header.declaration(declaration, function, body, owner, (inferred, decorated));
    if header.failed {
        return None;
    }
    Some(Contract {
        scope,
        tokens: header.take_tokens(),
        names: std::mem::take(&mut header.names),
        assumed: std::mem::take(&mut header.assumed),
        quiets: std::mem::take(&mut header.quiets),
        body: body.filter(|_| inferred).map(|body| (header, body)),
    })
}

/// `export` で包んだ宣言なら、中の宣言。
fn overload_of(node: Node<'_>) -> Node<'_> {
    node.child_by_field_name("declaration")
        .filter(|_| node.kind() == "export_statement")
        .unwrap_or(node)
}

/// 囲む宣言の見出しと、前に並ぶ文のうち最後の宣言に効くもの。祖先 1 段ごとに 1 度だけ求める。
fn scope<'a>(
    lang: LangId,
    rules: &Rules,
    source: &'a [u8],
    namespaced: bool,
    frames: &mut [Frame<'a>],
) -> Option<blake3::Hash> {
    let known = frames.iter().rposition(|frame| frame.scope.is_some());
    let mut scope = known
        .and_then(|level| frames[level].scope)
        .unwrap_or_else(|| blake3::hash(b""));
    for level in known.map_or(1, |level| level + 1)..frames.len() {
        if let Some(section) = frames[level].section {
            scope = digest(scope, &[Token::Text(section.to_string().into())]);
        }
        let mut header = Header::new(lang, rules, source, namespaced);
        // ファイル全体を表す根は、どの宣言にも同じ。
        if level > 1 {
            let (parent, child) = (frames[level - 1].node, frames[level].node);
            if rules.lists.contains(&parent.kind()) {
                header.list(parent);
            } else {
                header.enclosing(parent, child);
            }
        }
        for &prefix in &frames[level].prefixes {
            let declaration = overload_of(prefix);
            if is_overload(declaration) {
                let mut overload = Header::new(lang, rules, source, namespaced);
                overload.declaration(declaration, declaration, None, None, (false, false));
                header.append(&mut overload);
            } else {
                header.node(prefix);
            }
        }
        if header.failed {
            return None;
        }
        let tokens = header.take_tokens();
        if !tokens.is_empty() {
            scope = digest(scope, &tokens);
        }
        frames[level].scope = Some(scope);
    }
    Some(scope)
}

fn digest(scope: blake3::Hash, tokens: &[Token<'_>]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(scope.as_bytes());
    let mut write = |tag: u8, text: &[u8]| {
        hasher.update(&[tag]);
        hasher.update(&(text.len() as u64).to_le_bytes());
        hasher.update(text);
    };
    for token in tokens {
        match token {
            Token::Open(kind) => write(0, kind.as_bytes()),
            Token::Close => write(1, b""),
            Token::Text(text) => write(2, text.as_bytes()),
            Token::Parameter(index) => write(3, &(*index as u64).to_le_bytes()),
        }
    }
    hasher.finalize()
}

/// Python の見出しの、型と既定値に書いた名前。
fn python_names<'a>(function: Node<'a>, source: &'a [u8]) -> Vec<&'a str> {
    let mut roots: Vec<Node<'a>> = function
        .child_by_field_name("return_type")
        .into_iter()
        .collect();
    if let Some(parameters) = function.child_by_field_name("parameters") {
        let mut cursor = parameters.walk();
        for parameter in parameters.named_children(&mut cursor) {
            roots.extend(parameter.child_by_field_name("type"));
            roots.extend(parameter.child_by_field_name("value"));
        }
    }
    let mut names = Vec::new();
    for root in roots {
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            if node.kind() == "identifier" {
                names.extend(node.utf8_text(source).ok().and_then(as_name));
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }
    names
}
