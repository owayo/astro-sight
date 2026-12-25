//! 宣言を残したまま、公開範囲だけを狭めた変更。
//!
//! 公開範囲を宣言の行に書く言語では、宣言の見出しも変わる。変更前は別のファイルから見えていた宣言として、
//! 残った参照を探す ([`hidden`])。
//!
//! C++ の `private:` と Ruby の `private` は、範囲を別の行に書き、狭めた後も使える所がある (メンバー関数・
//! friend・受け手を書かない呼び出し)。狭めたメンバー ([`Member`]) の、受け手の型が分かる利用だけを読む。
//! 分からない利用は出さない。

use std::collections::{BTreeMap, HashMap, HashSet};

use tree_sitter::{Node, Point};

use super::declaration::{DeclarationChangeInput, LazyOldSide};
use super::stale_calls::Site;
use super::symbol_reach::{self, Published, Visibility};
use super::test_context::TestRegions;
use crate::engine::calls::EnclosingCallers;
use crate::engine::diff::{FileDiffLine, FileDiffLines, HunkBodyLine};
use crate::language::LangId;
use crate::models::impact::{AffectedSymbol, FileImpact, SignatureChange};
use crate::models::symbol::Symbol;

mod cpp;
mod ruby;

/// 変更前は別のファイルから見え、変更後は同じファイルの中からしか見えない宣言の、始まりの位置。
///
/// 同じ型の同じ名前の宣言が別のファイルから見えるまま残っていれば、残った参照はそちらを指しうるので含めない。
pub(super) fn hidden<'t>(
    input: &DeclarationChangeInput<'t>,
    old_side: &LazyOldSide,
    changed: &[&Symbol],
    published: &Published<'t>,
) -> HashSet<(usize, usize)> {
    let lang = input.lang_id;
    if !matches!(
        lang,
        LangId::Java
            | LangId::Javascript
            | LangId::Kotlin
            | LangId::Php
            | LangId::Swift
            | LangId::Tsx
            | LangId::Typescript
            | LangId::Zig
    ) {
        return HashSet::new();
    }
    let is_seen = |symbol: &Symbol| {
        let seen = symbol_reach::visibility(input.root, input.source, lang, symbol, published);
        seen != Visibility::File
    };
    let mut candidates: Vec<&&Symbol> = changed.iter().filter(|symbol| !is_seen(symbol)).collect();
    if candidates.is_empty() {
        return HashSet::new();
    }
    let Some((root, source, symbols)) = old_side.declarations(input) else {
        return HashSet::new();
    };
    let is_same = |one: &Symbol, other: &Symbol| {
        one.name == other.name && one.container == other.container && one.kind == other.kind
    };
    let published = Published::default();
    let was_seen = |symbol: &Symbol| {
        let seen = symbol_reach::visibility(root, source, lang, symbol, &published);
        match lang {
            // 公開 API でない宣言は、消した宣言として利用を探している。
            LangId::Swift => seen == Visibility::Public,
            _ => seen != Visibility::File,
        }
    };
    candidates.retain(|symbol| {
        let mut before = symbols.iter().filter(|old| is_same(old, symbol));
        let mut after = input.syms.iter().filter(|new| is_same(new, symbol));
        before.any(was_seen) && !after.any(is_seen)
    });
    let start = |symbol: &&&Symbol| (symbol.range.start.line, symbol.range.start.column);
    candidates.iter().map(start).collect()
}

/// 狭めた後の公開範囲。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Access {
    Private,
    Protected,
    Public,
}

/// 型のメンバーの宣言。
struct Declared {
    owner: Vec<String>,
    name: String,
    /// 型の名前だけで呼べるか。
    is_static: bool,
    access: Access,
    /// 宣言の見出し。
    signature: String,
    /// 宣言そのものではなく、名前だけを挙げた文か (Ruby の `private :total`)。
    is_named: bool,
}

/// 公開範囲を狭めたメンバー。
pub(super) struct Member {
    /// 変更したファイルの番号。
    pub(super) context: usize,
    lang: LangId,
    pub(super) name: String,
    owner: Vec<String>,
    is_static: bool,
    access: Access,
    old_signature: String,
    new_signature: String,
    /// 宣言を別のファイルに書いてあるか (Ruby で、開き直したクラスから狭めた)。
    is_elsewhere: bool,
    /// 狭めた後も使える、関数とクラスの名前 (C++ の friend)。
    friends: HashSet<String>,
}

impl Member {
    /// `lang` のファイルで、`name` と書いて指しうるか。
    fn is_named(&self, lang: LangId, name: &str) -> bool {
        self.lang == lang && self.name == name
    }

    /// `written` と書いた型が、このメンバーを持つ型か。
    fn is_owned_by(&self, written: &[String]) -> bool {
        !written.is_empty() && self.owner.ends_with(written)
    }
}

/// 公開範囲を別の行に書く言語の読み方。
struct Reader {
    /// 範囲を狭める行に現れる語。
    words: &'static [&'static str],
    members: fn(Node<'_>, &[u8]) -> Vec<Declared>,
    uses: fn(Node<'_>, &[u8], &[Member]) -> Vec<Found>,
}

impl Reader {
    fn of(lang: LangId) -> Option<Self> {
        match lang {
            LangId::Cpp => Some(Self {
                words: &["class", "private", "protected", "struct"],
                members: cpp::members,
                uses: cpp::uses,
            }),
            LangId::Ruby => Some(Self {
                words: &["private", "private_class_method", "protected"],
                members: ruby::members,
                uses: ruby::uses,
            }),
            LangId::C
            | LangId::CSharp
            | LangId::Java
            | LangId::Javascript
            | LangId::Typescript
            | LangId::Tsx
            | LangId::Kotlin
            | LangId::Swift
            | LangId::Php
            | LangId::Python
            | LangId::Go
            | LangId::Rust
            | LangId::Bash
            | LangId::Zig
            | LangId::Xojo => None,
        }
    }
}

/// 変更したファイルの、公開範囲を狭めたメンバー (C++ と Ruby)。
pub(super) fn members(input: &DeclarationChangeInput<'_>, old_side: &LazyOldSide) -> Vec<Member> {
    let lang = input.lang_id;
    let Some(reader) = Reader::of(lang) else {
        return Vec::new();
    };
    let is_added = FileDiffLines::new(input.file_diff, input.file_path).any(|line| {
        matches!(line, FileDiffLine::Body(HunkBodyLine::Added(text)) if has_word(text, reader.words))
    });
    // 範囲の語を消すだけでも、前の語が後ろのメンバーに効く。
    if !is_added && input.facts.deletion_gaps.is_empty() || input.root.has_error() {
        return Vec::new();
    }
    let Some((root, source, _)) = old_side
        .declarations(input)
        .filter(|old| !old.0.has_error())
    else {
        return Vec::new();
    };
    let before = (reader.members)(root, source);
    let after = (reader.members)(input.root, input.source);
    let mut found: Vec<Member> = Vec::new();
    for one in after.iter().filter(|one| one.access != Access::Public) {
        let is_same = |other: &&Declared| {
            other.owner == one.owner
                && other.name == one.name
                && other.is_static == one.is_static
                && other.is_named == one.is_named
        };
        let known = |member: &Member| {
            member.owner == one.owner
                && member.name == one.name
                && member.is_static == one.is_static
        };
        if found.iter().any(known) || after.iter().filter(is_same).any(|o| o.access > one.access) {
            continue;
        }
        let was = before.iter().filter(is_same).max_by_key(|old| old.access);
        let signature = match (one.is_named, was) {
            // 宣言は別のファイルにある。前から狭めていれば、変わっていない。
            (true, None) => String::new(),
            (true, Some(_)) => continue,
            (false, Some(old)) if old.access == Access::Public => old.signature.clone(),
            (false, _) => continue,
        };
        let word = match one.access {
            Access::Private => "private",
            Access::Protected | Access::Public => "protected",
        };
        found.push(Member {
            context: 0,
            lang,
            name: one.name.clone(),
            owner: one.owner.clone(),
            is_static: one.is_static,
            access: one.access,
            old_signature: signature.clone(),
            new_signature: format!("{word} {}", one.signature),
            is_elsewhere: one.is_named,
            friends: match lang {
                LangId::Cpp => cpp::friends(input.root, input.source, &one.owner),
                _ => HashSet::new(),
            },
        });
    }
    // 名前だけを挙げた文の宣言が同じファイルにあれば、宣言の側で決める。
    let is_written = |member: &Member| {
        after.iter().any(|one| {
            !one.is_named
                && one.owner == member.owner
                && one.name == member.name
                && one.is_static == member.is_static
        })
    };
    found.retain(|member| !member.is_elsewhere || !is_written(member));
    found
}

fn has_word(text: &str, words: &[&str]) -> bool {
    let mut found = text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
    found.any(|word| words.contains(&word))
}

/// 狭めたメンバーと同じ名前の、ファイル 1 つの利用と宣言。
pub(super) struct FileUses {
    path: String,
    uses: Vec<Use>,
    /// 同じ名前の宣言の、型の経路・名前・公開か。
    declared: Vec<(Vec<String>, String, bool)>,
}

/// 狭めたメンバーの利用 1 つ。
struct Use {
    /// [`Member`] の番号。
    member: usize,
    /// 書いた型の経路。
    ty: Vec<String>,
    at: Point,
    caller: Option<String>,
}

/// 受け手の型が分かる利用と、書いた型。
struct Found {
    member: usize,
    ty: Vec<String>,
    at: Point,
}

/// `members` のどれかと同じ名前の現れるファイルから、利用を読む。
pub(super) fn read(
    members: &[Member],
    lang: LangId,
    path: &str,
    root: Node<'_>,
    source: &[u8],
) -> Option<FileUses> {
    let reader = Reader::of(lang)?;
    let is_member = |name: &str| members.iter().any(|one| one.is_named(lang, name));
    let has_name = |one: &Member| {
        one.lang == lang && memchr::memmem::find(source, one.name.as_bytes()).is_some()
    };
    if !members.iter().any(has_name) || root.has_error() {
        return None;
    }
    let declared = (reader.members)(root, source)
        .into_iter()
        .filter(|one| !one.is_named && is_member(&one.name))
        .map(|one| (one.owner, one.name, one.access == Access::Public))
        .collect();
    let found = (reader.uses)(root, source, members);
    let mut uses = Vec::new();
    if !found.is_empty() {
        let tests = TestRegions::in_tree(path, root, source, lang);
        let callers = EnclosingCallers::collect(root, source, lang);
        for one in found.into_iter().filter(|one| !tests.contains(one.at)) {
            let caller = callers.at(one.at.row, one.at.column);
            uses.push(Use {
                member: one.member,
                ty: one.ty,
                at: one.at,
                caller: caller.map(str::to_owned),
            });
        }
    }
    Some(FileUses {
        path: path.to_owned(),
        uses,
        declared,
    })
}

/// 変更したファイルの番号ごとの、狭めたメンバーと、残った利用。
pub(super) fn settle(
    members: &[Member],
    files: &[FileUses],
) -> BTreeMap<usize, Vec<(Narrowed, Site)>> {
    let mut found: BTreeMap<usize, Vec<(Narrowed, Site)>> = BTreeMap::new();
    let mut declared: HashMap<&str, Vec<(&[String], bool)>> = HashMap::new();
    for (owner, name, is_public) in files.iter().flat_map(|file| &file.declared) {
        declared.entry(name).or_default().push((owner, *is_public));
    }
    for file in files {
        for one in &file.uses {
            let member = &members[one.member];
            let same = declared.get(member.name.as_str());
            let mut same = same.into_iter().flatten();
            // 同じ書き方で指せる別の型に、同じ名前のメンバーがある。
            let is_ambiguous = same
                .clone()
                .any(|(owner, _)| *owner != member.owner.as_slice() && owner.ends_with(&one.ty));
            // 別のファイルの宣言は、公開していたときだけ狭まる。
            let was_public = !member.is_elsewhere
                || same.any(|(owner, is_public)| *owner == member.owner.as_slice() && *is_public);
            if is_ambiguous || !was_public {
                continue;
            }
            found.entry(member.context).or_default().push((
                Narrowed {
                    name: member.name.clone(),
                    old_signature: member.old_signature.clone(),
                    new_signature: member.new_signature.clone(),
                },
                Site {
                    path: file.path.clone(),
                    line: one.at.row,
                    caller: one.caller.clone(),
                    name: member.name.clone(),
                },
            ));
        }
    }
    found
}

/// 影響に載せる、狭めたメンバー。
pub(super) struct Narrowed {
    name: String,
    old_signature: String,
    new_signature: String,
}

impl Narrowed {
    /// 範囲を別の行に書いた変更では、メンバーが変更したシンボルに現れない。
    pub(super) fn add_to(self, impact: &mut FileImpact) {
        let mut affected = impact.affected_symbols.iter();
        if !affected.any(|symbol| symbol.name == self.name && symbol.change_type == "modified") {
            impact.affected_symbols.push(AffectedSymbol {
                qualified_name: None,
                change_evidence: None,
                name: self.name.clone(),
                kind: "method".to_owned(),
                change_type: "modified".to_owned(),
            });
        }
        let mut changes = impact.signature_changes.iter();
        if !self.old_signature.is_empty() && !changes.any(|change| change.name == self.name) {
            impact.signature_changes.push(SignatureChange {
                name: self.name,
                old_signature: self.old_signature,
                new_signature: self.new_signature,
            });
        }
    }
}

/// 空白をまとめた綴り。
fn spelling(range: std::ops::Range<usize>, source: &[u8]) -> String {
    let text = String::from_utf8_lossy(source.get(range).unwrap_or_default());
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
