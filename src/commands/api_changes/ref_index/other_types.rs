//! 変えたか消したメソッドの型とつながらない、別の型の同じ名前のメソッド。
//!
//! 継承・実装・取り込みでつながらない型のメソッドは、名前が同じでも関係ない。呼び出しは、受け手の型を読み取れる
//! ものだけを別の型のものとし、読み取れないものは変えたメソッドのものとみなす。

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use camino::Utf8Path;
use tree_sitter::Point;

use super::go_functions::GoFunction;
use super::{ApiClosureCaches, parsed_ref_file_shared};
use crate::commands::git_input::GitBlobBatch;
use crate::engine::impact::member_types::{
    Declared, Group, Members, Owner, Receiver, Use, is_supported, links, members, type_key,
};
use crate::engine::parser;
use crate::language::{LangId, normalize_identifier};
use crate::models::reference::{RefKind, SymbolReference};

/// 変えたメソッド。
pub(super) struct Method<'a> {
    pub(super) dir: &'a str,
    /// `Cache.put` の形の名前。
    pub(super) name: &'a str,
    pub(super) lang: LangId,
    /// 変えた後の宣言。
    pub(super) target: &'a SymbolReference,
    /// 変える前も、自分のほかを受け手にして呼べないメソッドか。
    pub(super) was_private: bool,
    /// 同じ名前の宣言が、ほかの所にもあるか。
    pub(super) has_foreign_defs: bool,
}

/// 変えたメソッドと関係ないと分かった呼び出しと、直していないと分かった呼び出し。
#[derive(Default)]
pub(super) struct OtherTypes {
    pub(super) calls: HashSet<Site>,
    pub(super) rejected: HashSet<Site>,
}

pub(super) type Site = (String, usize, usize);

pub(super) fn site(reference: &SymbolReference) -> Site {
    (reference.path.clone(), reference.line, reference.column)
}

impl OtherTypes {
    /// 別の型のメソッドか、型に属さない関数の呼び出しか。
    pub(super) fn owns(&self, reference: &SymbolReference) -> bool {
        self.calls.contains(&site(reference))
    }

    /// 変えた後の宣言に、引数の合わない呼び出しか。
    pub(super) fn rejects(&self, reference: &SymbolReference) -> bool {
        self.rejected.contains(&site(reference))
    }
}

/// `path` のファイルの、名前 `bare` の宣言と呼び出し。
pub(super) fn members_of(
    dir: &str,
    path: &str,
    bare: &str,
    caches: &mut ApiClosureCaches,
) -> Option<Rc<Members>> {
    let key = (path.to_owned(), bare.to_owned());
    if let Some(known) = caches.members.get(&key) {
        return known.clone();
    }
    let read = parsed_ref_file_shared(dir, path, caches).and_then(|file| {
        let wanted = normalize_identifier(file.lang_id, bare).into_owned();
        let is_wanted = |name: &str| name == wanted;
        members(
            file.tree.root_node(),
            &file.source,
            file.lang_id,
            &is_wanted,
        )
    });
    let read = read.map(Rc::new);
    caches.members.insert(key, read.clone());
    read
}

/// 宣言した型の名前。companion object のメソッドは、囲むクラスの名前で呼ぶ。
fn owner_of(name: &str, lang: LangId) -> Option<(String, &str)> {
    let (owner, bare) = name.rsplit_once('.')?;
    let owner = owner.rsplit('.').find(|part| *part != "Companion")?;
    let owner = owner.split('<').next().unwrap_or(owner).trim();
    Some((type_key(lang, owner), bare))
}

/// 同じ名前の宣言の持ち主と、呼び出しの受け手。
#[derive(Default)]
struct Sorted {
    /// 同じ名前のメソッドを持つ型。
    owners: BTreeSet<String>,
    calls: Vec<(Site, Receiver)>,
}

impl Sorted {
    /// 宣言 `reference` を加える。持ち主を読み取れなければ `None`。
    fn add_definition(&mut self, owner: &Owner, lang: LangId) -> Option<()> {
        match owner {
            Owner::Type(ty) => {
                self.owners.insert(ty.clone());
            }
            // Ruby の、型の外に書いたメソッドは、どのオブジェクトも持つ。
            Owner::None if lang == LangId::Ruby => return None,
            Owner::None => {}
        }
        Some(())
    }

    /// 型 `owner` の値を受け手にしない呼び出し。`owner` とつながる型にも同じ名前のメソッドがあれば `None`。
    ///
    /// `supers` は、`owner` がほかに継承していた型。
    fn unrelated(
        self,
        dir: &str,
        lang: LangId,
        owner: &str,
        supers: &[String],
        caches: &mut ApiClosureCaches,
    ) -> Option<Vec<Site>> {
        let group = Group::of(lang);
        let types = &mut caches.types;
        let family = types.family(dir, group, owner)?;
        let mut names: Vec<String> = self.owners.iter().cloned().collect();
        let types_of = self.calls.iter().filter_map(|(_, receiver)| receiver.ty());
        names.extend(types_of.map(|(ty, _)| ty.to_owned()));
        names.extend(supers.iter().cloned());
        types.read(dir, group, &names)?;
        let is_unrelated = |name: &str, how| {
            types.is_unrelated(group, &family, name, how)
                && !supers.iter().any(|one| types.inherits(group, one, name))
        };
        let mut owners = self.owners.iter();
        if !owners.all(|owner| is_unrelated(owner, Use::Declares)) {
            return None;
        }
        let calls = self.calls.into_iter().filter(|(_, receiver)| {
            let ty = receiver.ty();
            ty.is_none_or(|(ty, how)| is_unrelated(ty, how))
        });
        Some(calls.map(|(site, _)| site).collect())
    }
}

/// `references` のうち、変えたメソッドと関係ないものを見分ける。
///
/// 同じ名前の宣言のどれかが、変えたメソッドの型とつながるか、持ち主を読み取れなければ `None`。
/// `may_be_updated` は、呼び出しを差分で直したかもしれないかを答える。
pub(super) fn resolve<'r>(
    method: &Method<'_>,
    references: impl Iterator<Item = &'r SymbolReference>,
    mut may_be_updated: impl FnMut(&SymbolReference) -> bool,
    caches: &mut ApiClosureCaches,
) -> Option<OtherTypes> {
    let &Method {
        dir,
        name,
        lang,
        target,
        was_private,
        has_foreign_defs,
    } = method;
    if !is_supported(lang) {
        return None;
    }
    let (owner, bare) = owner_of(name, lang)?;
    let mut found = OtherTypes::default();
    let mut sorted = Sorted::default();
    let target_at = Point::new(target.line, target.column);
    let changed = members_of(dir, &target.path, bare, caches)?
        .declared
        .get(&target_at)?
        .clone();
    let is_private = was_private && changed.is_private;
    for reference in references {
        if is_foreign(dir, reference, lang, caches) {
            found.calls.insert(site(reference));
            continue;
        }
        let at = Point::new(reference.line, reference.column);
        let members = members_of(dir, &reference.path, bare, caches);
        if reference.kind == Some(RefKind::Definition) {
            sorted.add_definition(&members?.declared.get(&at)?.owner, lang)?;
            continue;
        }
        let called = members.as_ref().and_then(|members| members.called.get(&at));
        if is_private && called.is_some_and(|called| called.has_other_receiver) {
            found.calls.insert(site(reference));
            continue;
        }
        // 同じ名前の宣言がほかに無ければ、変えた行の呼び出しは直したものとみなす。
        if has_foreign_defs && called.is_some_and(|called| changed.rejects(called)) {
            found.rejected.insert(site(reference));
        }
        match called.and_then(|called| called.receiver.clone()) {
            Some(Receiver::None) => {
                found.calls.insert(site(reference));
            }
            Some(receiver) => sorted.calls.push((site(reference), receiver)),
            // 型のつながりを調べるまでもなく、直していないかもしれない。
            None if !may_be_updated(reference) => return None,
            None => {}
        }
    }
    found
        .calls
        .extend(sorted.unrelated(dir, lang, &owner, &[], caches)?);
    Some(found)
}

/// `source` に宣言したメソッド `name` が、自分のほかを受け手にして呼べないか (Ruby)。
pub(in crate::commands::api_changes) fn is_private_method(source: &[u8], name: &str) -> bool {
    let read = || {
        let (owner, bare) = owner_of(name, LangId::Ruby)?;
        let tree = parser::parse_source(source, LangId::Ruby).ok()?;
        let members = members(tree.root_node(), source, LangId::Ruby, &|name| name == bare)?;
        let owner = Owner::Type(owner);
        let mut own = members.declared.values().filter(|one| one.owner == owner);
        let first = own.next()?.is_private;
        Some(first && own.all(|one| one.is_private))
    };
    read().unwrap_or(false)
}

/// `lang` の宣言を名前で指せない言語のファイルにある参照か。
pub(super) fn is_foreign(
    dir: &str,
    reference: &SymbolReference,
    lang: LangId,
    caches: &mut ApiClosureCaches,
) -> bool {
    parsed_ref_file_shared(dir, &reference.path, caches)
        .is_some_and(|file| !file.lang_id.can_reference_definition_in(lang))
}

/// 消したメソッドか、Go の関数 `name` を指しうる宣言と参照が、`references` に残っていないか。
///
/// 残った呼び出しは、受け手が別の型だと分かるか、引数の数が消した宣言に合わなければ、消したメソッドのものではない。
/// 同じ型に残した同じ名前のメソッド (オーバーロード) の呼び出しは、引数の数で見分ける。
pub(in crate::commands::api_changes) fn has_no_removed_uses(
    dir: &str,
    base: &GitBlobBatch,
    (path, name): (&str, &str),
    references: &[SymbolReference],
    caches: &mut ApiClosureCaches,
) -> Option<()> {
    let lang = LangId::from_path(Utf8Path::new(path)).ok()?;
    if lang == LangId::Go && !name.contains('.') {
        let function = GoFunction::new(dir, path, name, caches);
        let mut references = references.iter();
        return references
            .all(|reference| function.excludes(reference, caches))
            .then_some(());
    }
    if !is_supported(lang) {
        return None;
    }
    let (owner, bare) = owner_of(name, lang)?;
    let source = base.read(path)?;
    let tree = parser::parse_source(&source, lang).ok()?;
    let wanted = normalize_identifier(lang, bare).into_owned();
    let old = members(tree.root_node(), &source, lang, &|name| name == wanted)?;
    let is_own = |declared: &&Declared| declared.owner == Owner::Type(owner.clone());
    let new = members_of(dir, path, bare, caches);
    let kept: Vec<Declared> = new
        .iter()
        .flat_map(|new| new.declared.values())
        .filter(is_own)
        .cloned()
        .collect();
    // 残した宣言と同じ並びの宣言を、1 つずつ除いたもの。
    let mut removed: Vec<&Declared> = old.declared.values().filter(is_own).collect();
    for kept in &kept {
        let same = removed
            .iter()
            .position(|old| kept.has_shape_of(old) == Some(true));
        if let Some(index) = same {
            removed.swap_remove(index);
        }
    }
    if removed.is_empty() {
        return None;
    }
    let mut sorted = Sorted::default();
    for reference in references {
        if is_foreign(dir, reference, lang, caches) {
            continue;
        }
        let at = Point::new(reference.line, reference.column);
        let members = members_of(dir, &reference.path, bare, caches)?;
        if reference.kind == Some(RefKind::Definition) {
            let declared = members.declared.get(&at)?;
            let is_kept = reference.path == path && is_own(&declared);
            // 引数の並びの違う宣言は、消した宣言の実装でも元でもない。
            let is_other = removed
                .iter()
                .all(|old| declared.has_shape_of(old) == Some(false));
            if !is_kept && !is_other {
                sorted.add_definition(&declared.owner, lang)?;
            }
            continue;
        }
        let called = members.called.get(&at)?;
        let cannot_call =
            |old: &&Declared| old.rejects(called) || old.is_private && called.has_other_receiver;
        if removed.iter().all(cannot_call) {
            continue;
        }
        match called.receiver.clone()? {
            Receiver::None => {}
            receiver => sorted.calls.push((site(reference), receiver)),
        }
    }
    let supers = links(tree.root_node(), &source, lang)?
        .into_iter()
        .filter(|link| link.name == owner)
        .flat_map(|link| link.supers);
    let supers: Vec<String> = supers.collect();
    let left = sorted.calls.len();
    let unrelated = sorted.unrelated(dir, lang, &owner, &supers, caches)?;
    (unrelated.len() == left).then_some(())
}
