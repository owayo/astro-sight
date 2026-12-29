//! 変えたメソッドの型とつながらない、別の型の同じ名前のメソッドの呼び出し。
//!
//! 影響の分析は、変えたメソッドの型の名前が現れるファイル (Go ではどのファイルでも) で、同じ名前の呼び出しを
//! 全部拾う。受け手の型が別の型だと読み取れる呼び出しを、影響から外す。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use camino::Utf8Path;

use super::declaration::{DeclarationChangeInput, LazyOldSide};
use super::member_types::{
    Called, Group, Receiver, TypeIndex, is_supported, members, swift, type_key,
};
use crate::engine::parser;
use crate::language::{LangId, normalize_identifier};
use crate::models::impact::{FileImpact, ImpactedCaller};
use crate::models::symbol::{Symbol, SymbolKind};

/// 読むファイルの数の上限。超えたら、どれも外さない。
const MAX_FILES: usize = 400;

/// 変更したファイル 1 つの、変えたメソッドの名前と、それを宣言した型。
#[derive(Default)]
pub(super) struct ChangedMethods {
    lang: Option<LangId>,
    /// 名前 → 旧新の宣言の型。メソッドでない同じ名前の宣言があれば含めない。
    owners: HashMap<String, BTreeSet<String>>,
}

impl ChangedMethods {
    /// `included` は、別のファイルの参照を探す宣言。
    pub(super) fn of<'s>(
        input: &DeclarationChangeInput<'_>,
        old_side: &LazyOldSide,
        included: impl Iterator<Item = &'s Symbol>,
    ) -> Self {
        let lang = input.lang_id;
        if !is_supported(lang) {
            return Self::default();
        }
        let name_of = |symbol: &Symbol| normalize_identifier(lang, &symbol.name).into_owned();
        let is_method = |symbol: &Symbol| {
            matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
                && symbol.container.is_some()
        };
        let names: HashSet<String> = included
            .filter(|symbol| is_method(symbol))
            .map(name_of)
            .collect();
        if names.is_empty() {
            return Self::default();
        }
        let Some((_, _, before)) = old_side.declarations(input) else {
            return Self::default();
        };
        let mut owners: HashMap<String, Option<BTreeSet<String>>> = HashMap::new();
        for symbol in before.iter().chain(input.syms) {
            let name = name_of(symbol);
            if !names.contains(&name) {
                continue;
            }
            let owner = symbol
                .container
                .as_deref()
                .filter(|_| is_method(symbol))
                .map(super::symbol_reach::owner_name)
                // どのクラスのものかは、名前から分からない (Kotlin)。
                .filter(|owner| *owner != "Companion");
            let known = owners.entry(name).or_insert_with(|| Some(BTreeSet::new()));
            match (owner, known.as_mut()) {
                (Some(owner), Some(known)) => {
                    known.insert(type_key(lang, owner));
                }
                _ => *known = None,
            }
        }
        let owners = owners
            .into_iter()
            .filter_map(|(name, owners)| Some((name, owners?)));
        Self {
            lang: Some(lang),
            owners: owners.collect(),
        }
    }
}

/// 影響の行 1 つの、同じ名前の呼び出しの全部。
struct Line {
    path: String,
    line: usize,
    name: String,
    receivers: Vec<Receiver>,
    swift_cases: Vec<swift::Case>,
}

/// 型のつながりを、変更したファイルの間で使い回す。
pub(super) struct OtherTypes<'a> {
    dir: &'a Path,
    types: TypeIndex,
}

impl<'a> OtherTypes<'a> {
    pub(super) fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            types: TypeIndex::default(),
        }
    }

    /// 変えたメソッドのものではないと分かる呼び出しを、`impact` から外す。
    pub(super) fn drop_from(&mut self, methods: &ChangedMethods, impact: &mut FileImpact) {
        let Some(lang) = methods.lang.filter(|_| !methods.owners.is_empty()) else {
            return;
        };
        let mut lines: BTreeMap<String, BTreeMap<usize, BTreeSet<String>>> = BTreeMap::new();
        let callers = impact.impacted_callers.iter();
        for caller in callers.chain(&impact.low_confidence_callers) {
            for symbol in &caller.symbols {
                let name = normalize_identifier(lang, symbol);
                if methods.owners.contains_key(&*name) {
                    let lines = lines.entry(caller.path.clone()).or_default();
                    let names = lines.entry(caller.line).or_default();
                    names.insert(name.into_owned());
                }
            }
        }
        if lines.is_empty() || lines.len() > MAX_FILES {
            return;
        }
        let found: Vec<Line> = lines
            .iter()
            .flat_map(|(path, lines)| self.read(methods, path, lines))
            .collect();
        let dropped = self.unrelated(methods, lang, found);
        if dropped.is_empty() {
            return;
        }
        let keep = |caller: &mut ImpactedCaller| {
            if caller.symbols.is_empty() {
                return true;
            }
            let (path, line) = (caller.path.clone(), caller.line);
            let unfixed: Vec<String> = caller
                .symbols
                .iter()
                .filter(|symbol| caller.is_unfixed(symbol))
                .cloned()
                .collect();
            caller.symbols.retain(|symbol| {
                let name = normalize_identifier(lang, symbol).into_owned();
                unfixed.contains(symbol) || !dropped.contains(&(path.clone(), line, name))
            });
            !caller.symbols.is_empty()
        };
        impact.impacted_callers.retain_mut(keep);
        impact.low_confidence_callers.retain_mut(keep);
    }

    /// `path` のファイルの、同じ名前の呼び出しの受け手を全部読み取れる行。
    fn read(
        &self,
        methods: &ChangedMethods,
        path: &str,
        lines: &BTreeMap<usize, BTreeSet<String>>,
    ) -> Vec<Line> {
        let absolute = self.dir.join(path);
        let read = || {
            let absolute = Utf8Path::from_path(&absolute)?;
            let source = parser::read_file(absolute).ok()?;
            let (tree, lang) = parser::parse_file(absolute, &source).ok()?;
            let is_wanted = |name: &str| methods.owners.contains_key(name);
            let members = members(tree.root_node(), &source, lang, &is_wanted)?;
            Some((source, lang, members))
        };
        let Some((source, lang, members)) = read() else {
            return Vec::new();
        };
        let mut called: HashMap<usize, (Vec<&Called>, Vec<swift::Case>)> = HashMap::new();
        for (at, call) in &members.called {
            called.entry(at.row).or_default().0.push(call);
        }
        for (at, case) in members.swift_cases {
            called.entry(at.row).or_default().1.push(case);
        }
        let texts: Vec<&[u8]> = source.split(|byte| *byte == b'\n').collect();
        let mut found = Vec::new();
        for (line, names) in lines {
            let (Some((calls, cases)), Some(text)) = (called.get(line), texts.get(*line)) else {
                continue;
            };
            for name in names {
                let same = calls.iter().filter(|call| call.name == *name);
                let Some(mut receivers) = same
                    .map(|call| call.receiver.clone())
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let swift_cases: Vec<_> = cases
                    .iter()
                    .filter(|case| case.name == *name)
                    .cloned()
                    .collect();
                receivers.extend(
                    swift_cases
                        .iter()
                        .map(|case| Receiver::Named(case.ty.clone())),
                );
                // 呼び出しのほかにも書いてあれば (`run(log::put)`)、全部は分からない。
                let written = String::from_utf8_lossy(text);
                let words = written.split(|c: char| !(c.is_alphanumeric() || c == '_'));
                let count = words
                    .filter(|word| normalize_identifier(lang, word) == *name)
                    .count();
                if receivers.len() == count {
                    found.push(Line {
                        path: path.to_owned(),
                        line: *line,
                        name: name.clone(),
                        receivers,
                        swift_cases,
                    });
                }
            }
        }
        found
    }

    /// `lines` のうち、どの受け手も、変えたメソッドの型とつながらない行。
    fn unrelated(
        &mut self,
        methods: &ChangedMethods,
        lang: LangId,
        lines: Vec<Line>,
    ) -> HashSet<(String, usize, String)> {
        let mut found = HashSet::new();
        let Some(dir) = self.dir.to_str().filter(|_| !lines.is_empty()) else {
            return found;
        };
        let group = Group::of(lang);
        let names: BTreeSet<String> = lines
            .iter()
            .flat_map(|line| &line.receivers)
            .filter_map(|receiver| Some(receiver.ty()?.0.to_owned()))
            .collect();
        let names: Vec<String> = names.into_iter().collect();
        if self.types.read(dir, group, &names).is_none() {
            return found;
        }
        // 下位の型を、変えたメソッドの型の全部について、まとめて読んでおく。
        let owners: BTreeSet<&String> = lines
            .iter()
            .flat_map(|line| &methods.owners[&line.name])
            .collect();
        let owners: Vec<String> = owners.into_iter().cloned().collect();
        let _ = self.types.descendants(dir, group, &owners);
        for line in lines {
            let mut owners = methods.owners[&line.name].iter();
            let is_unrelated = owners.all(|owner| {
                let Some(family) = self.types.family(dir, group, owner) else {
                    return false;
                };
                line.receivers.iter().all(|receiver| match receiver.ty() {
                    Some((ty, how)) => self.types.is_unrelated(group, &family, ty, how),
                    None => true,
                })
            });
            if is_unrelated
                && line
                    .swift_cases
                    .iter()
                    .all(|case| self.types.has_swift_case(dir, &line.path, case))
            {
                found.insert((line.path, line.line, line.name));
            }
        }
        found
    }
}
