//! 型の継承と別名のつながりを、名前でたどる。
//!
//! 同じ名前のメソッドを持つ別の型が、変えた型とつながらないことを確かめるために使う。型の名前は、修飾を除いた
//! 最後の部分だけで見る。同じ名前の型がいくつかあれば、どれか 1 つとでもつながるものは、つながるとみなす。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use aho_corasick::AhoCorasick;
use camino::Utf8Path;

use super::super::swift_targets::share_a_target;
use super::links::{self, Form, TypeLink};
use super::swift;
use crate::engine::parse_budget::{ParseBudget, map_with_budget};
use crate::engine::{parser, refs};
use crate::git_support::normalize_workspace_separators;
use crate::language::LangId;

/// 1 回に読むファイルの数の上限。どこにでも現れる名前では、つながりを調べない。
const MAX_FILES: usize = 4_000;

/// どの型も継承するか、どの値も入りうる型。
const ROOTS: [&str; 6] = [
    "Any",
    "AnyObject",
    "BasicObject",
    "Kernel",
    "Object",
    "object",
];

/// 互いの型を名前で指せる言語の組。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Group {
    Js,
    Jvm,
    Only(LangId),
}

impl Group {
    pub(crate) fn of(lang: LangId) -> Self {
        match lang {
            LangId::Javascript | LangId::Typescript | LangId::Tsx => Self::Js,
            LangId::Java | LangId::Kotlin => Self::Jvm,
            lang => Self::Only(lang),
        }
    }

    /// 宣言でつながない別の型でも、同じ形なら使えるか。
    fn is_structural(self) -> bool {
        matches!(self, Self::Js | Self::Only(LangId::Go))
    }

    /// 引数に型を書かないことが多く、同じ名前のメソッドを持つ代わりの型 (`FakeCache`) を渡せるか。
    fn accepts_stand_ins(self) -> bool {
        matches!(self, Self::Js | Self::Only(LangId::Php | LangId::Ruby))
    }
}

/// 組 1 つの、読んだ宣言。
#[derive(Default)]
struct Links {
    links: Vec<TypeLink>,
    by_name: HashMap<String, Vec<usize>>,
    by_super: HashMap<String, Vec<usize>>,
    /// 読んだファイルの番号。
    read: HashSet<usize>,
    /// 宣言を探した名前と、下位の型まで探した名前。
    declared: HashSet<String>,
    extended: HashSet<String>,
    /// 宣言に見える所のある名前。
    seen: HashSet<String>,
    /// 読み取れないファイルに書いてある名前。
    unreadable: HashSet<String>,
    /// 列挙ケース → 宣言したファイルの番号。
    swift_cases: HashMap<swift::Case, usize>,
}

impl Links {
    fn add(&mut self, link: TypeLink) {
        let index = self.links.len();
        if !link.name.is_empty() {
            self.by_name
                .entry(link.name.clone())
                .or_default()
                .push(index);
        }
        for name in &link.supers {
            self.by_super.entry(name.clone()).or_default().push(index);
        }
        self.links.push(link);
    }

    fn named(&self, name: &str) -> impl Iterator<Item = &TypeLink> {
        let indexes = self.by_name.get(name).into_iter().flatten();
        indexes.map(|index| &self.links[*index])
    }

    fn below(&self, name: &str) -> impl Iterator<Item = &TypeLink> {
        let indexes = self.by_super.get(name).into_iter().flatten();
        indexes.map(|index| &self.links[*index])
    }
}

/// 変えた型と、つながる型の名前。
pub(crate) struct Family {
    /// 変えた型・下位の型と、それらの上位の型。別名も含む。
    names: HashSet<String>,
    /// 上位の型の宣言を、全部読めたか。
    is_closed: bool,
    owner: String,
}

/// 型の名前の使い方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    /// 同じ名前のメソッドを、この型に宣言している。
    Declares,
    /// この型か、下位の型の値。
    Holds,
    /// この型ちょうどの値。
    Creates,
    /// 名前だけ。型の名前とは限らない。
    Names,
}

#[derive(Default)]
pub(crate) struct TypeIndex {
    /// 解析の対象のファイル。一覧を作れなければ、内側が `None`。
    files: Option<Option<Files>>,
    groups: HashMap<Group, Links>,
    families: HashMap<(Group, String), Option<Rc<Family>>>,
}

type Files = Vec<(PathBuf, LangId)>;

fn list_files(dir: &str) -> Option<Files> {
    let files = refs::collect_files(Path::new(dir), None).ok()?;
    let with_lang = files.into_iter().filter_map(|path| {
        let lang = refs::detect_source_lang(&path)?;
        Some((path, lang))
    });
    Some(with_lang.collect())
}

impl TypeIndex {
    fn files(&mut self, dir: &str) -> Option<&Files> {
        self.files.get_or_insert_with(|| list_files(dir)).as_ref()
    }

    /// `names` の宣言を読む。`is_extended` なら、`names` を継承する型の宣言も読む。
    fn search(
        &mut self,
        dir: &str,
        group: Group,
        names: &[String],
        is_extended: bool,
    ) -> Option<()> {
        let links = self.groups.entry(group).or_default();
        let searched = |links: &Links, name: &String| {
            links.extended.contains(name) || !is_extended && links.declared.contains(name)
        };
        let wanted: Vec<&String> = names.iter().filter(|name| !searched(links, name)).collect();
        if wanted.is_empty() {
            return Some(());
        }
        let ignores_case = group == Group::Only(LangId::Php);
        let matcher = AhoCorasick::builder()
            .ascii_case_insensitive(ignores_case)
            .build(&wanted)
            .ok()?;
        let files = self.files.get_or_insert_with(|| list_files(dir));
        let files: Vec<(usize, &PathBuf, LangId)> = files
            .as_ref()?
            .iter()
            .enumerate()
            .filter(|(index, (_, lang))| Group::of(*lang) == group && !links.read.contains(index))
            .map(|(index, (path, lang))| (index, path, *lang))
            .collect();
        let read = |(index, path, _): &(usize, &PathBuf, LangId)| {
            let path = Utf8Path::from_path(path)?;
            let source = parser::read_file(path).ok()?;
            let found = matcher.find_overlapping_iter(&source[..]);
            // 名前の番号 → 宣言に見える所があるか。
            let mut names: HashMap<usize, bool> = HashMap::new();
            for one in found.filter(|one| is_word(&source, one.start(), one.end())) {
                let is_seen = names.entry(one.pattern().as_usize()).or_default();
                *is_seen = *is_seen || may_declare(&source, one.start(), one.end());
            }
            names.retain(|_, is_seen| is_extended || *is_seen);
            if names.is_empty() {
                return None;
            }
            let read = parser::parse_file(path, &source)
                .ok()
                .and_then(|(tree, lang)| {
                    let root = tree.root_node();
                    let links = links::links(root, &source, lang)?;
                    let cases = if lang == LangId::Swift {
                        swift::declarations(root, &source)
                    } else {
                        Vec::new()
                    };
                    Some((links, cases))
                });
            Some((*index, names, read))
        };
        let size = |(_, path, _): &(usize, &PathBuf, LangId)| {
            std::fs::metadata(path).map_or(0, |metadata| metadata.len())
        };
        let pool = refs::build_bounded_pool().ok()?;
        let found = pool
            .install(|| map_with_budget(&files, ParseBudget::default(), size, read))
            .ok()?;
        let found: Vec<_> = found.into_iter().flatten().collect();
        if found.len() > MAX_FILES {
            return None;
        }
        let wanted: Vec<String> = wanted.into_iter().cloned().collect();
        for (index, names, read) in found {
            let seen = names.iter().filter(|(_, is_seen)| **is_seen);
            links
                .seen
                .extend(seen.map(|(name, _)| wanted[*name].clone()));
            match read {
                Some((read, cases)) => {
                    links.read.insert(index);
                    read.into_iter().for_each(|link| links.add(link));
                    links
                        .swift_cases
                        .extend(cases.into_iter().map(|case| (case, index)));
                }
                None => {
                    let names = names.keys().map(|name| wanted[*name].clone());
                    links.unreadable.extend(names);
                }
            }
        }
        match is_extended {
            true => links.extended.extend(wanted),
            false => links.declared.extend(wanted),
        }
        Some(())
    }

    /// 同じターゲットの、同名の型や拡張のない列挙型のケースか。
    pub(in crate::engine::impact) fn has_swift_case(
        &self,
        dir: &str,
        path: &str,
        case: &swift::Case,
    ) -> bool {
        let Some(links) = self.groups.get(&Group::Only(LangId::Swift)) else {
            return false;
        };
        let Some(&index) = links.swift_cases.get(case) else {
            return false;
        };
        let files = self.files.as_ref().and_then(Option::as_ref);
        let Some((file, _)) = files.and_then(|files| files.get(index)) else {
            return false;
        };
        let relative = file.strip_prefix(dir).ok().and_then(Path::to_str);
        links.named(&case.ty).count() == 1
            && relative
                .is_some_and(|from| share_a_target(&normalize_workspace_separators(from), path))
    }

    /// 型 `owner` と、つながる型。読み取れない宣言があれば `None`。
    pub(crate) fn family(&mut self, dir: &str, group: Group, owner: &str) -> Option<Rc<Family>> {
        let key = (group, owner.to_owned());
        if let Some(known) = self.families.get(&key) {
            return known.clone();
        }
        let family = self.read_family(dir, group, owner).map(Rc::new);
        self.families.insert(key, family.clone());
        family
    }

    fn read_family(&mut self, dir: &str, group: Group, owner: &str) -> Option<Family> {
        // 下位の型と別名。
        let mut names: HashSet<String> = HashSet::from([owner.to_owned()]);
        let mut pending = vec![owner.to_owned()];
        // 名前の無い型の上位の型も、値を通して変えた型とつながる。
        let mut upper: Vec<String> = Vec::new();
        while !pending.is_empty() {
            self.search(dir, group, &pending, true)?;
            let links = self.groups.get(&group)?;
            if pending.iter().any(|name| links.unreadable.contains(name)) {
                return None;
            }
            let mut next = Vec::new();
            for name in &pending {
                let own = links.named(name).chain(links.below(name));
                upper.extend(own.flat_map(|link| link.supers.iter().cloned()));
                for link in links.below(name).filter(|link| !link.name.is_empty()) {
                    if names.insert(link.name.clone()) {
                        next.push(link.name.clone());
                    }
                }
            }
            pending = next;
        }
        let links = self.groups.get(&group)?;
        let is_class = |link: &TypeLink| link.form == Form::Class;
        if group.is_structural() && !links.named(owner).all(is_class) {
            return None;
        }
        let mut is_closed = true;
        while !upper.is_empty() {
            upper.retain(|name| names.insert(name.clone()));
            self.search(dir, group, &upper, false)?;
            let links = self.groups.get(&group)?;
            let mut next = Vec::new();
            for name in &upper {
                let is_root = ROOTS.contains(&name.as_str());
                is_closed &= is_root || links.named(name).next().is_some();
                is_closed &= !links.unreadable.contains(name);
                next.extend(
                    links
                        .named(name)
                        .flat_map(|link| link.supers.iter().cloned()),
                );
            }
            upper = next;
        }
        let links = self.groups.get(&group)?;
        let is_read = |link: &TypeLink| !link.is_opaque && link.form != Form::Unknown;
        is_closed &= names.iter().all(|name| links.named(name).all(is_read));
        names.extend(ROOTS.map(str::to_owned));
        Some(Family {
            names,
            is_closed,
            owner: owner.to_owned(),
        })
    }

    /// `names` の宣言と、それらの上位の型の宣言を読む。
    pub(crate) fn read(&mut self, dir: &str, group: Group, names: &[String]) -> Option<()> {
        let mut known: HashSet<String> = HashSet::new();
        let mut pending: Vec<String> = names.to_vec();
        loop {
            pending.retain(|name| known.insert(name.clone()));
            if pending.is_empty() {
                return Some(());
            }
            self.search(dir, group, &pending, false)?;
            let links = self.groups.get(&group)?;
            let supers = pending.iter().flat_map(|name| links.named(name));
            pending = supers
                .flat_map(|link| link.supers.iter().cloned())
                .collect();
        }
    }

    /// 型 `name` と、その上位の型の名前。先に [`Self::read`] で宣言を読んでおく。
    pub(crate) fn ancestors(&self, group: Group, name: &str) -> HashSet<String> {
        let mut known: HashSet<String> = HashSet::from([name.to_owned()]);
        let mut pending = vec![name.to_owned()];
        while let Some(one) = pending.pop() {
            let links = self.groups.get(&group);
            for link in links.into_iter().flat_map(|links| links.named(&one)) {
                let supers = link.supers.iter().filter(|name| !known.contains(*name));
                pending.extend(supers.cloned());
            }
            known.extend(pending.iter().cloned());
        }
        known
    }

    /// 型 `name` の宣言があるか。先に [`Self::read`] で宣言を読んでおく。
    pub(crate) fn declares(&self, group: Group, name: &str) -> bool {
        let links = self.groups.get(&group);
        links.is_some_and(|links| links.named(name).next().is_some())
    }

    /// 型 `owners` と、それらの下位の型の名前。読むファイルが多すぎれば `None`。
    ///
    /// 型ごとに呼ぶ前に、全部をまとめて 1 度呼んでおくと、ファイルを何度も読まずに済む。
    pub(crate) fn descendants(
        &mut self,
        dir: &str,
        group: Group,
        owners: &[String],
    ) -> Option<HashSet<String>> {
        let mut names: HashSet<String> = owners.iter().cloned().collect();
        let mut pending: Vec<String> = names.iter().cloned().collect();
        while !pending.is_empty() {
            self.search(dir, group, &pending, true)?;
            let links = self.groups.get(&group)?;
            let below = pending.iter().flat_map(|name| links.below(name));
            let below = below.filter(|link| !link.name.is_empty());
            pending = below
                .map(|link| link.name.clone())
                .filter(|name| names.insert(name.clone()))
                .collect();
        }
        Some(names)
    }

    /// `group` の言語のファイルを、並べて `read` で読む。一覧を作れなければ `None`。
    pub(crate) fn visit<R: Send + Sync>(
        &mut self,
        dir: &str,
        group: Group,
        read: impl Fn(&Path, LangId) -> Option<R> + Sync,
    ) -> Option<Vec<R>> {
        let files: Vec<(&PathBuf, LangId)> = self
            .files(dir)?
            .iter()
            .filter(|(_, lang)| Group::of(*lang) == group)
            .map(|(path, lang)| (path, *lang))
            .collect();
        let size = |(path, _): &(&PathBuf, LangId)| {
            std::fs::metadata(path).map_or(0, |metadata| metadata.len())
        };
        let pool = refs::build_bounded_pool().ok()?;
        let read = |(path, lang): &(&PathBuf, LangId)| read(path, *lang);
        let found = pool.install(|| map_with_budget(&files, ParseBudget::default(), size, read));
        Some(found.ok()?.into_iter().flatten().collect())
    }

    /// 型 `name` が、型 `ancestor` か、その下位の型か。先に [`Self::read`] で宣言を読んでおく。
    pub(crate) fn inherits(&self, group: Group, name: &str, ancestor: &str) -> bool {
        let Some(links) = self.groups.get(&group) else {
            return true;
        };
        let mut known: HashSet<&str> = HashSet::from([name]);
        let mut pending = vec![name];
        while let Some(one) = pending.pop() {
            if one == ancestor {
                return true;
            }
            let supers = links.named(one).flat_map(|link| &link.supers);
            pending.extend(supers.map(String::as_str).filter(|name| known.insert(name)));
        }
        false
    }

    /// 型 `name` の値が、変えた型の値ではありえないか。先に [`Self::read`] で宣言を読んでおく。
    pub(crate) fn is_unrelated(&self, group: Group, family: &Family, name: &str, how: Use) -> bool {
        let Some(links) = self.groups.get(&group) else {
            return false;
        };
        if family.names.contains(name) || links.unreadable.contains(name) {
            return false;
        }
        if group.accepts_stand_ins()
            && (name.contains(&family.owner) || family.owner.contains(name))
        {
            return false;
        }
        let is_type = |link: &TypeLink| match group.is_structural() {
            true => link.form == Form::Class,
            false => link.form != Form::Unknown,
        };
        if links.named(name).next().is_none() {
            // リポジトリの外の型。変えた型の継承が全部リポジトリの中で終わるなら、変えた型の値は入らない。
            let is_outside = !links.seen.contains(name);
            return match how {
                Use::Creates => is_outside,
                Use::Holds => is_outside && family.is_closed && !group.is_structural(),
                Use::Declares | Use::Names => false,
            };
        }
        // 上位の型の名前を読み取れなければ、変えた型を継承しているかもしれない。
        let mut known: HashSet<&str> = HashSet::from([name]);
        let mut pending = vec![name];
        while let Some(one) = pending.pop() {
            if links.unreadable.contains(one) {
                return false;
            }
            for link in links.named(one) {
                if link.is_opaque || !is_type(link) {
                    return false;
                }
                let supers = link.supers.iter().map(String::as_str);
                pending.extend(supers.filter(|name| known.insert(name)));
            }
        }
        true
    }
}

fn is_word_byte(byte: Option<&u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii())
}

/// `start..end` が、名前の一部ではないか。
fn is_word(source: &[u8], start: usize, end: usize) -> bool {
    let before = start.checked_sub(1).and_then(|index| source.get(index));
    !is_word_byte(before) && !is_word_byte(source.get(end))
}

/// `start..end` の名前が、宣言か別名の名前かもしれないか。使うだけの所は、前後の字句で分かる。
pub(crate) fn may_declare(source: &[u8], start: usize, end: usize) -> bool {
    let is_space = |byte: &u8| byte.is_ascii_whitespace();
    // `class Shop::Log`・`extension Shop.Log` の修飾と、文字列の中の `App\\Log`。
    let is_path =
        |byte: &u8| is_word_byte(Some(byte)) || matches!(byte, b':' | b'.' | b'\\' | b'`');
    let head = &source[..start];
    let path = head.iter().rev().take_while(|byte| is_path(byte)).count();
    let head = &head[..start - path];
    if matches!(head.last(), Some(b'\'' | b'"')) {
        return true;
    }
    let spaces = head.iter().rev().take_while(|byte| is_space(byte)).count();
    let (head, spaces) = head.split_at(head.len() - spaces);
    // Go の `type (` の中。
    if head.is_empty() || spaces.contains(&b'\n') {
        return true;
    }
    // `Log = Cache` と `{ Log: class {} }`。`log: Log = ...` は、使うだけ。
    let mut after = source[end..].iter().filter(|byte| !is_space(byte));
    let is_bound = match (after.next(), after.next()) {
        (Some(b'='), next) => !matches!(next, Some(b'=' | b'>')) && head.last() != Some(&b':'),
        (Some(b':'), next) => next != Some(&b':') && matches!(head.last(), Some(b'{' | b',')),
        _ => false,
    };
    let word = head
        .iter()
        .rev()
        .take_while(|byte| is_word_byte(Some(byte)));
    let word = &head[head.len() - word.count()..];
    is_bound
        || matches!(
            word,
            b"actor"
                | b"as"
                | b"associatedtype"
                | b"class"
                | b"const"
                | b"delegate"
                | b"enum"
                | b"extension"
                | b"fun"
                | b"func"
                | b"function"
                | b"interface"
                | b"let"
                | b"module"
                | b"namespace"
                | b"object"
                | b"protocol"
                | b"record"
                | b"struct"
                | b"trait"
                | b"type"
                | b"typealias"
                | b"using"
                | b"var"
        )
}
