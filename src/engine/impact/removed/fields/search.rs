//! 消えたメンバーの、別のファイルに残った利用。
//!
//! 受け手の型が、消えたメンバーを宣言していた型か、その下位の型だと分かる利用だけを確かとする。受け手の型が
//! 分からない利用は、その型の名前も現れるファイルのものだけを、低い確信度で出す。
//!
//! 変えた後に、その型か上位の型が同じ名前のメンバーを宣言していれば、消えたことにしない。基底や、分けて書いた
//! 同じ型の、別のファイルへ移した変更が、これで外れる。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use aho_corasick::AhoCorasick;
use tree_sitter::Node;

use super::super::{Change, directory};
use super::errors::Errors;
use super::uses::{self, File, Found, Held, Holder};
use super::{Delta, Gone, Rows, Sources, c_family, is_word, parse, visit, zig};
use crate::engine::calls::EnclosingCallers;
use crate::engine::impact::member_types::{
    Group, MAX_STEPS, Step, TypeIndex, may_declare, step_types,
};
use crate::engine::impact::test_context::TestRegions;
use crate::engine::type_members::{Access, Kind};
use crate::language::LangId;

/// 1 回に読むファイルの数の上限。どこにでも現れる名前では、利用を探さない。
const MAX_FILES: usize = 4_000;

/// 言語の組 1 つで探すもの。
struct Search<'a> {
    sources: &'a Sources<'a>,
    group: Group,
    lang: LangId,
    /// 名前 → 変更したファイルと、消えたメンバー。
    gone: BTreeMap<&'a str, Vec<(&'a str, &'a Gone)>>,
    /// 持ち主 → 持ち主と下位の型。
    families: BTreeMap<&'a str, BTreeSet<String>>,
    /// それらの上位の型。同じ名前のメンバーを持つかもしれない。
    uppers: BTreeSet<String>,
    /// 型 → 基底か、別名の元の型。`TypeIndex` が読まない言語だけ。
    links: HashMap<String, BTreeSet<String>>,
}

pub(super) fn find(
    sources: &Sources<'_>,
    types: &mut TypeIndex,
    group: Group,
    deltas: &[&Delta],
    rows: &mut Rows,
) {
    let mut gone: BTreeMap<&str, Vec<(&str, &Gone)>> = BTreeMap::new();
    for delta in deltas {
        for one in &delta.gone {
            let same = gone.entry(one.declaration.name.as_str()).or_default();
            same.push((delta.path.as_str(), one));
        }
    }
    if gone.is_empty() {
        return;
    }
    let mut search = Search {
        sources,
        group,
        lang: deltas[0].lang,
        gone,
        families: BTreeMap::new(),
        uppers: BTreeSet::new(),
        links: HashMap::new(),
    };
    if search.find_families(types).is_none() {
        return;
    }
    if let Some(mut files) = search.read(types) {
        search.follow(types, &mut files);
        search.judge(types, &files, rows);
    }
}

/// 1 つのファイルに書いた、たどる名前の型と、型の別名。
type Declared = (Vec<Step>, Vec<(String, String)>);

/// たどった先。
enum Next {
    Type(String),
    /// 宣言はあるが、型を読み取れない。
    Unknown,
    /// 宣言が無い。
    Missing,
}

/// (型, たどる名前) → たどった先。
type Steps = HashMap<(String, String), Next>;

/// たどる名前のうち、関数かメソッドの名前。
fn function_names<'a>(steps: impl Iterator<Item = &'a String>) -> Vec<String> {
    let names = steps.filter_map(|name| name.strip_suffix("()"));
    names.map(str::to_owned).collect()
}

/// 分かった所まで `holder` をたどる。
fn advance(holder: &mut Holder, known: &Steps) {
    while let Holder::Path(path) = holder {
        let Some(step) = path.steps.last() else {
            *holder = Holder::Type(std::mem::take(&mut path.ty));
            return;
        };
        let (next, is_name) = match known.get(&(path.ty.clone(), step.clone())) {
            Some(Next::Type(ty)) => (ty.clone(), false),
            // 継承したフィールドではなく、型の名前だった。
            Some(Next::Missing) if path.is_bare => (step.clone(), true),
            Some(_) => {
                *holder = Holder::Unknown;
                return;
            }
            None => return,
        };
        path.steps.pop();
        path.is_bare = false;
        if is_name && path.steps.is_empty() {
            *holder = Holder::Likely(next);
            return;
        }
        path.ty = next;
    }
}

/// `TypeIndex` が継承を読む言語か。
fn has_index(lang: LangId) -> bool {
    !matches!(lang, LangId::C | LangId::Cpp | LangId::Zig)
}

impl<'a> Search<'a> {
    fn members(&self) -> impl Iterator<Item = &(&'a str, &'a Gone)> {
        self.gone.values().flatten()
    }

    fn find_families(&mut self, types: &mut TypeIndex) -> Option<()> {
        let owners: BTreeSet<&'a str> = self.members().map(|(_, one)| &*one.owner).collect();
        let names: Vec<String> = owners.iter().map(|owner| (*owner).to_owned()).collect();
        let dir = self.sources.dir;
        if has_index(self.lang) {
            types.descendants(dir, self.group, &names)?;
            for owner in owners {
                let family = types.descendants(dir, self.group, &[owner.to_owned()])?;
                self.families.insert(owner, family.into_iter().collect());
            }
        } else {
            self.read_links(types, names)?;
            for owner in owners {
                let known = self
                    .links
                    .keys()
                    .filter(|name| self.lineage(name).contains(owner));
                let family = known.cloned().chain([owner.to_owned()]).collect();
                self.families.insert(owner, family);
            }
        }
        let known: Vec<String> = self.families.values().flatten().cloned().collect();
        if has_index(self.lang) {
            types.read(dir, self.group, &known)?;
        }
        for name in &known {
            let upper = match has_index(self.lang) {
                true => types.ancestors(self.group, name),
                false => self.lineage(name),
            };
            self.uppers.extend(upper);
        }
        self.uppers.retain(|name| !known.contains(name));
        Some(())
    }

    /// 型 `names` の別名と、継承する型の宣言を読む。
    fn read_links(&mut self, types: &mut TypeIndex, names: Vec<String>) -> Option<()> {
        let mut known: BTreeSet<String> = names.iter().cloned().collect();
        let mut pending: Vec<String> = names.into_iter().filter(|name| !name.is_empty()).collect();
        while !pending.is_empty() {
            let matcher = AhoCorasick::new(&pending).ok()?;
            let sources = self.sources;
            let read = |path: &Path, _| {
                let (_, source) = sources.read(path)?;
                let mut found = matcher.find_overlapping_iter(&source);
                let is_mentioned = found.any(|one| is_word(&source, one.start(), one.end()));
                if !is_mentioned || !c_family::may_link(&source) {
                    return None;
                }
                let (tree, lang) = parse(path, &source)?;
                Some(c_family::links(lang, tree.root_node(), &source))
            };
            let found = visit(types, sources.dir, self.group, read)?;
            for (name, base) in found.into_iter().flatten() {
                self.links.entry(name).or_default().insert(base);
            }
            let below = self.links.iter().filter(|(name, bases)| {
                !known.contains(*name) && pending.iter().any(|one| bases.contains(one))
            });
            pending = below.map(|(name, _)| name.clone()).collect();
            known.extend(pending.iter().cloned());
        }
        Some(())
    }

    /// 型 `name` と、[`Self::links`] でたどれる元の型。
    fn lineage(&self, name: &str) -> HashSet<String> {
        let mut known: HashSet<String> = HashSet::from([name.to_owned()]);
        let mut pending = vec![name];
        while let Some(one) = pending.pop() {
            for base in self.links.get(one).into_iter().flatten() {
                if known.insert(base.clone()) {
                    pending.push(base);
                }
            }
        }
        known
    }

    /// 名前の現れるファイルを読む。多すぎれば `None`。
    fn read(&self, types: &mut TypeIndex) -> Option<Vec<File>> {
        let matcher = AhoCorasick::new(self.gone.keys()).ok()?;
        let family: BTreeSet<&String> = self.families.values().flatten().collect();
        let owners = family.iter().copied().chain(&self.uppers);
        let owners: Vec<&String> = owners.filter(|name| !name.is_empty()).collect();
        let owner_matcher = AhoCorasick::builder()
            .ascii_case_insensitive(self.lang == LangId::Php)
            .build(&owners)
            .ok()?;
        // 型の名前が現れなくても使える列挙子。
        let is_open = |(_, one): &(&str, &Gone)| one.kind == Kind::OpenEnumerator;
        let has_open = self.members().any(is_open);
        let is_wanted = |name: &str| self.gone.contains_key(name);
        // 型を書かない言語では、型の名前が現れないファイルの受け手は決まらない。
        let has_types = !matches!(self.lang, LangId::Javascript | LangId::Ruby);
        let read = |at: &Path, _| {
            let (path, source) = self.sources.read(at)?;
            // `.name` か `->name` と書いてあるか。
            let mut is_followed = false;
            let found = matcher.find_overlapping_iter(&source);
            let found = found.filter(|one| is_word(&source, one.start(), one.end()));
            let mut is_found = false;
            for one in found {
                is_found = true;
                let head = source[..one.start()].trim_ascii_end();
                is_followed |= matches!(head.last(), Some(b'.' | b'>'));
            }
            if !is_found {
                return None;
            }
            let mentioned: BTreeSet<&String> = owner_matcher
                .find_overlapping_iter(&source)
                .filter(|one| is_word(&source, one.start(), one.end()))
                .map(|one| owners[one.pattern().as_usize()])
                .collect();
            if mentioned.is_empty() && !has_open && !(is_followed && has_types) {
                return None;
            }
            let (tree, lang) = parse(at, &source)?;
            let root = tree.root_node();
            let mut file = uses::read(lang, root, &source, &is_wanted)?;
            if let Some(errors) = Errors::read(lang, root, &source) {
                for one in &mut file.uses {
                    one.is_doubtful = errors.contain(one.site.at);
                }
            }
            file.mentioned = mentioned.intersection(&family).copied().cloned().collect();
            if !file.uses.is_empty() {
                let tests = TestRegions::in_tree(&path, root, &source, lang);
                let callers = EnclosingCallers::collect(root, &source, lang);
                for one in &mut file.uses {
                    let at = one.site.at;
                    one.site.is_test = tests.contains(at);
                    one.site.caller = callers.at(at.row, at.column).map(str::to_owned);
                }
            }
            if c_family::is_unit(lang, &path) {
                file.holders
                    .iter_mut()
                    .for_each(|held| held.is_hidden = true);
            }
            file.path = path;
            Some(file)
        };
        let mut files = visit(types, self.sources.dir, self.group, read)?;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        (files.len() <= MAX_FILES).then_some(files)
    }

    /// ほかのファイルに書いたフィールドをたどる受け手 (`order.rate.percent` の `order.rate`) の型を決める。
    fn follow(&mut self, types: &mut TypeIndex, files: &mut [File]) {
        let mut known = Steps::new();
        for _ in 0..=MAX_STEPS {
            let mut wanted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for one in files.iter_mut().flat_map(|file| &mut file.uses) {
                advance(&mut one.holder, &known);
                if let Holder::Path(path) = &one.holder
                    && let Some(step) = path.steps.last()
                {
                    let steps = wanted.entry(path.ty.clone()).or_default();
                    steps.insert(step.clone());
                }
            }
            if wanted.is_empty() || self.read_steps(types, &wanted, &mut known).is_none() {
                return;
            }
        }
    }

    /// `wanted` の型と、その上位の型の宣言から、たどった先の型を読む。
    fn read_steps(
        &mut self,
        types: &mut TypeIndex,
        wanted: &BTreeMap<String, BTreeSet<String>>,
        known: &mut Steps,
    ) -> Option<()> {
        let dir = self.sources.dir;
        let mut found: HashMap<(String, String), Vec<Option<String>>> = HashMap::new();
        let mut lineages: BTreeMap<&String, HashSet<String>> = BTreeMap::new();
        if has_index(self.lang) {
            let names = wanted.keys().filter(|name| !name.is_empty());
            let names: Vec<String> = names.cloned().collect();
            types.read(dir, self.group, &names)?;
            // 上位の型も含めた、型 → たどる名前。
            let mut all: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (name, steps) in wanted {
                let lineage = types.ancestors(self.group, name);
                for one in &lineage {
                    let own = all.entry(one.clone()).or_default();
                    own.extend(steps.iter().cloned());
                }
                lineages.insert(name, lineage);
            }
            let read = |root: Node<'_>, source: &[u8], lang: LangId| {
                (step_types(root, source, lang, &all), Vec::new())
            };
            // Go のメソッドと、型に属さない関数は、型の外に書く。
            let functions = function_names(wanted.values().flatten());
            for step in self.visit_types(types, all.keys().chain(&functions), &read)? {
                found
                    .entry((step.owner, step.name))
                    .or_default()
                    .push(step.ty);
            }
        } else {
            let steps: BTreeSet<&str> = wanted.values().flatten().map(String::as_str).collect();
            let is_step = |name: &str| steps.contains(name);
            let mut read: BTreeSet<String> = BTreeSet::new();
            let mut pending: BTreeSet<String> = wanted.keys().cloned().collect();
            while !pending.is_empty() {
                let read_one = |root: Node<'_>, source: &[u8], lang: LangId| match lang {
                    LangId::Zig => (zig::steps(root, source, &is_step), zig::links(root, source)),
                    lang => (
                        c_family::steps(lang, root, source, &is_step),
                        c_family::links(lang, root, source),
                    ),
                };
                // 型に属さない関数は、関数の名前で探す。
                let functions = wanted.get("").filter(|_| pending.contains(""));
                let functions = function_names(functions.into_iter().flatten());
                let names = pending.iter().chain(&functions);
                for step in self.visit_types(types, names, &read_one)? {
                    // 前の回に読んだ型は、もう数えてある。
                    if pending.contains(&step.owner) {
                        found
                            .entry((step.owner, step.name))
                            .or_default()
                            .push(step.ty);
                    }
                }
                read.append(&mut pending);
                let upper = read.iter().flat_map(|name| self.lineage(name));
                pending = upper.filter(|name| !read.contains(name)).collect();
            }
            lineages.extend(wanted.keys().map(|name| (name, self.lineage(name))));
        }
        for (name, steps) in wanted {
            for step in steps {
                let at = |ty: &String| found.get(&(ty.clone(), step.clone()));
                // 自分の宣言が、上位の型のものを隠す。
                let own = at(name).map(|own| own.iter().collect::<BTreeSet<_>>());
                let all = own.unwrap_or_else(|| {
                    let upper = lineages[name].iter().filter_map(at);
                    upper.flatten().collect()
                });
                let mut all = all.into_iter();
                let next = match (all.next(), all.next()) {
                    (Some(Some(ty)), None) => Next::Type(ty.clone()),
                    (None, _) => Next::Missing,
                    _ => Next::Unknown,
                };
                known.insert((name.clone(), step.clone()), next);
            }
        }
        Some(())
    }

    /// `names` のどれかを宣言していそうなファイルを、`read` で読む。見つけた別名は [`Self::links`] に足す。
    fn visit_types<'n>(
        &mut self,
        types: &mut TypeIndex,
        names: impl Iterator<Item = &'n String>,
        read: &(impl Fn(Node<'_>, &[u8], LangId) -> Declared + Sync),
    ) -> Option<Vec<Step>> {
        let names: Vec<&str> = names
            .map(|name| name.split('.').next().unwrap_or(name))
            .filter(|name| !name.is_empty())
            .collect();
        let matcher = AhoCorasick::builder()
            .ascii_case_insensitive(self.lang == LangId::Php)
            .build(&names)
            .ok()?;
        let sources = self.sources;
        let has_index = has_index(self.lang);
        let read = |path: &Path, lang: LangId| {
            let (_, source) = sources.read(path)?;
            let mut found = matcher.find_overlapping_iter(&source);
            let is_declared = found.any(|one| {
                is_word(&source, one.start(), one.end())
                    && match has_index {
                        // `func (order *Order) Rate()`
                        true => {
                            may_declare(&source, one.start(), one.end())
                                || lang == LangId::Go
                                    && source[..one.start()].trim_ascii_end().ends_with(b")")
                        }
                        false => c_family::may_declare(lang, &source, one.start(), one.end()),
                    }
            });
            let (tree, lang) = is_declared.then(|| parse(path, &source))??;
            Some(read(tree.root_node(), &source, lang))
        };
        let mut steps = Vec::new();
        for (found, links) in visit(types, sources.dir, self.group, read)? {
            steps.extend(found);
            for (name, base) in links {
                self.links.entry(name).or_default().insert(base);
            }
        }
        Some(steps)
    }

    fn judge(&self, types: &mut TypeIndex, files: &[File], rows: &mut Rows) {
        let mut holders: HashMap<&str, Vec<(&str, &Held)>> = HashMap::new();
        let mut named: BTreeSet<&str> = self.families.keys().copied().collect();
        for file in files {
            for held in &file.holders {
                let same = holders.entry(&held.name).or_default();
                same.push((&file.path, held));
            }
            for one in &file.uses {
                if let Holder::Type(ty) | Holder::Named(ty) | Holder::Likely(ty) = &one.holder {
                    named.insert(ty);
                }
            }
        }
        let mut lineages: HashMap<&str, HashSet<String>> = HashMap::new();
        if has_index(self.lang) {
            let names: Vec<String> = named.iter().map(|name| (*name).to_owned()).collect();
            if types.read(self.sources.dir, self.group, &names).is_none() {
                return;
            }
            lineages.extend(
                named
                    .iter()
                    .map(|name| (*name, types.ancestors(self.group, name))),
            );
        } else {
            lineages.extend(named.iter().map(|name| (*name, self.lineage(name))));
        }
        for file in files {
            for one in file.uses.iter().filter(|one| !one.site.is_test) {
                for (path, member) in self.gone.get(one.name.as_str()).into_iter().flatten() {
                    // 同じファイルの中の残りは、出さない (署名の変更と同じ)。
                    if *path == file.path || !self.may_name(member, one, (path, &file.path)) {
                        continue;
                    }
                    // この書き方で使える、残っている宣言があるか。
                    let is_held = |types: Option<&HashSet<String>>| {
                        let mut held = holders.get(one.name.as_str()).into_iter().flatten();
                        held.any(|(path, held)| {
                            (!held.is_hidden || *path == file.path)
                                && (!held.is_function || one.is_call || takes_function(self.lang))
                                && types.is_none_or(|types| types.contains(&held.ty))
                        })
                    };
                    let own = &lineages[member.owner.as_str()];
                    let is_unknown = match &one.holder {
                        Holder::Named(name) => {
                            has_index(self.lang) && !types.declares(self.group, name)
                        }
                        holder => matches!(holder, Holder::Path(_) | Holder::Unknown),
                    };
                    let is_certain = match &one.holder {
                        Holder::Type(ty) | Holder::Named(ty) | Holder::Likely(ty)
                            if !is_unknown =>
                        {
                            let lineage = &lineages[ty.as_str()];
                            if !lineage.contains(&member.owner)
                                || !member.is_retyped && is_held(Some(lineage))
                            {
                                continue;
                            }
                            !matches!(one.holder, Holder::Likely(_)) || member.is_static
                        }
                        Holder::Global => {
                            if member.kind != Kind::OpenEnumerator || is_held(None) {
                                continue;
                            }
                            true
                        }
                        _ => {
                            let family = &self.families[member.owner.as_str()];
                            if member.is_retyped
                                || family.is_disjoint(&file.mentioned)
                                || is_held(Some(own))
                            {
                                continue;
                            }
                            false
                        }
                    };
                    let is_sound = !one.is_doubtful && !member.declaration.is_doubtful;
                    let change = match member.is_retyped {
                        true => Change::Modified,
                        false => Change::Removed,
                    };
                    rows.add(
                        (path, &member.declaration, change),
                        (&file.path, one.site.at, one.site.caller.clone()),
                        is_certain && is_sound,
                    );
                }
            }
        }
    }

    /// 利用 `one` の書き方と場所で、`member` を指しうるか。
    fn may_name(&self, member: &Gone, one: &Found, (from, to): (&str, &str)) -> bool {
        if one.namespace != member.namespace
            || member.access == Access::Package && directory(from) != directory(to)
        {
            return false;
        }
        match (self.lang, member.kind) {
            // `rate.percent()` は、`record` の成分を読む。
            (LangId::Java | LangId::Kotlin, Kind::Accessor) => one.is_call,
            (LangId::Ruby, _) => true,
            (LangId::Java | LangId::Php, _) => !one.is_call,
            _ => true,
        }
    }
}

/// 関数を、呼び出さずに値として使える言語か。値のメンバーを関数にした後も、同じ書き方で使える。
fn takes_function(lang: LangId) -> bool {
    matches!(
        lang,
        LangId::CSharp | LangId::Go | LangId::Javascript | LangId::Ruby
    )
}
