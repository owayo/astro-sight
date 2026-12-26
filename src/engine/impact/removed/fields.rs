//! 型の、値を持つメンバー (フィールド・プロパティ・定数・列挙子) を消すか、型を変えた後の、残った利用。
//!
//! シンボルにならないので、どの言語でも、公開でも非公開でも、API の差分に出ない。旧新の宣言を比べて消えたメンバーを
//! 求め ([`Delta`])、その名前の現れるファイルから利用を探す ([`search`])。列挙子を足した enum は、網羅しなくなった
//! 場合分けを探す ([`switches`])。
//!
//! Python は `python`、Swift は `swift` が、ほかの宣言と一緒に扱う。Rust と TypeScript は、公開の形の全体を
//! API の差分が比べる。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use camino::Utf8Path;
use tree_sitter::{Point, Tree};

use super::{Change, Declaration, Leftover, Place, Removal, Side, Versions, has_word};
use crate::engine::impact::declaration::{DeclarationChangeInput, LazyOldSide};
use crate::engine::impact::member_types::{Group, TypeIndex, type_key};
use crate::engine::impact::test_context::{TestRegions, is_test_file_path};
use crate::engine::parser;
use crate::engine::type_members::{self, Access, Kind, Member};
use crate::language::LangId;
use crate::models::impact::DiffFile;

mod bindings;
mod c_family;
mod errors;
mod search;
mod switches;
mod uses;
mod zig;

use uses::Namespace;

/// 変更したファイル 1 つの、消えたか、型の変わったメンバー。
pub(in crate::engine::impact) struct Delta {
    lang: LangId,
    path: String,
    gone: Vec<Gone>,
    grown: Vec<Grown>,
    bindings: Vec<bindings::Changed>,
}

/// 列挙子を足した enum。
struct Grown {
    owner: String,
    /// 変える前の列挙子。
    names: BTreeSet<String>,
    /// 足した列挙子のうち、最初のもの。
    added: Declaration,
}

struct Gone {
    declaration: Declaration,
    /// メンバーを持つ型の名前。比べるための綴り。
    owner: String,
    kind: Kind,
    namespace: Namespace,
    access: Access,
    /// 型の名前で指すか。
    is_static: bool,
    /// 消えたのではなく、型か、静的かどうかが変わった。
    is_retyped: bool,
}

impl Delta {
    pub(in crate::engine::impact) fn deleted(file: &DiffFile) -> Option<Self> {
        let path = &file.old_path;
        if file.new_path != "/dev/null"
            || !super::is_safe_diff_path(path)
            || is_test_file_path(path)
        {
            return None;
        }
        let source = file.deleted_old_source.as_deref()?;
        let (tree, lang) = parser::parse_file(Utf8Path::new(path), source).ok()?;
        let bindings = bindings::compare(path, lang, (tree.root_node(), source), None);
        (!bindings.is_empty()).then(|| Self {
            lang,
            path: path.clone(),
            gone: Vec::new(),
            grown: Vec::new(),
            bindings,
        })
    }

    pub(in crate::engine::impact) fn compare(
        input: &DeclarationChangeInput<'_>,
        old_side: &LazyOldSide,
    ) -> Option<Self> {
        let members = Self::members(input, old_side);
        if is_test_file_path(input.file_path) || input.facts.deletion_gaps.is_empty() {
            return members;
        }
        let Some((old, source, _)) = old_side.declarations(input) else {
            return members;
        };
        let bindings = bindings::compare(
            input.old_file_path,
            input.lang_id,
            (old, source),
            Some((input.root, input.source)),
        );
        if bindings.is_empty() {
            return members;
        }
        let mut delta = members.unwrap_or_else(|| Self {
            lang: input.lang_id,
            path: input.file_path.to_owned(),
            gone: Vec::new(),
            grown: Vec::new(),
            bindings: Vec::new(),
        });
        delta.bindings = bindings;
        Some(delta)
    }

    fn members(input: &DeclarationChangeInput<'_>, old_side: &LazyOldSide) -> Option<Self> {
        let lang = input.lang_id;
        let has_removed = !input.facts.deletion_gaps.is_empty();
        let is_out_of_reach =
            is_test_file_path(input.file_path) || c_family::is_unit(lang, input.file_path);
        if is_out_of_reach || !has_removed && !switches::is_checked(lang) {
            return None;
        }
        let new = type_members::read(lang, input.root, input.source);
        let adds_enumerator = switches::is_checked(lang)
            && new.members.iter().any(|member| {
                member.kind == Kind::Enumerator
                    && input
                        .facts
                        .added_lines
                        .contains(&member.at.start_position().row)
            });
        if !has_removed && !adds_enumerator {
            return None;
        }
        let (old_root, old_source, _) = old_side.declarations(input)?;
        let old = type_members::read(lang, old_root, old_source);
        if old.members.is_empty() {
            return None;
        }
        let is_same = |one: &Member<'_>, other: &Member<'_>| {
            one.owner == other.owner
                && one.name == other.name
                && Namespace::of(lang, one) == Namespace::of(lang, other)
        };
        // C++ の `private` なメンバーは、別のファイルに書いた自分の実装から使う。
        let is_hidden = |member: &Member<'_>| {
            member.access == Access::Hidden && lang != LangId::Cpp && lang != LangId::C
        };
        let has_error = input.root.has_error() || old_root.has_error();
        let grown = match adds_enumerator && !has_error {
            true => grown(lang, &old.members, &new.members),
            false => Vec::new(),
        };
        let mut gone = Vec::new();
        let mut seen = HashSet::new();
        // Swift は、`swift` が別に読む。
        let members = old.members.iter().filter(|_| lang != LangId::Swift);
        for member in members {
            let key = (&member.owner, &member.name, Namespace::of(lang, member));
            // 型ごと消したメンバーは、型の利用だけを出す。
            let is_kept_type = member.owner.is_empty() || new.types.contains(&member.owner);
            if is_hidden(member) || member.is_override || !is_kept_type || !seen.insert(key) {
                continue;
            }
            let is_broken =
                old.broken.contains(&member.owner) || new.broken.contains(&member.owner);
            let mut same = new.members.iter().filter(|other| is_same(member, other));
            let is_retyped = match same.next() {
                // 別のファイルから使えなくした。
                Some(other) if same.next().is_none() && is_hidden(other) => false,
                Some(other) if same.next().is_none() => {
                    // 型を書かないメンバーは、名前だけを比べる。
                    let types = member.ty.as_ref().zip(other.ty.as_ref());
                    let is_retyped = types.is_some_and(|(old, new)| old != new);
                    // Java の静的なフィールドは、値からも指せる。
                    let is_moved = member.is_static != other.is_static
                        && (lang != LangId::Java || member.is_static);
                    if is_broken || !is_retyped && !is_moved {
                        continue;
                    }
                    true
                }
                Some(_) => continue,
                None => false,
            };
            let owner = member.owner.last().cloned();
            let mut declaration =
                Declaration::named(member.name.clone(), member.at, kind_name(member.kind))
                    .owned_by(owner.clone());
            // 構文エラーのある型では、残っている宣言を読み落としうる。
            declaration.is_doubtful =
                is_broken && !is_retyped && has_word(input.source, &member.name);
            gone.push(Gone {
                declaration,
                owner: owner.map_or_else(String::new, |owner| type_key(lang, &owner)),
                kind: member.kind,
                namespace: Namespace::of(lang, member),
                access: member.access,
                is_static: member.is_static,
                is_retyped,
            });
        }
        if !gone.is_empty() {
            let tests = TestRegions::in_tree(input.old_file_path, old_root, old_source, lang);
            gone.retain(|one| !tests.contains(one.declaration.at));
        }
        (!gone.is_empty() || !grown.is_empty()).then(|| Self {
            lang,
            path: input.file_path.to_owned(),
            gone,
            grown,
            bindings: Vec::new(),
        })
    }
}

/// 旧新のどちらにもあり、列挙子の増えた enum。列挙子を消すか改名した enum は、その利用だけを出す。
fn grown(lang: LangId, old: &[Member<'_>], new: &[Member<'_>]) -> Vec<Grown> {
    fn by_owner<'m, 't>(members: &'m [Member<'t>]) -> BTreeMap<&'m [String], Vec<&'m Member<'t>>> {
        let mut found: BTreeMap<&[String], Vec<&Member<'_>>> = BTreeMap::new();
        for member in members
            .iter()
            .filter(|member| member.kind == Kind::Enumerator)
        {
            found.entry(&member.owner).or_default().push(member);
        }
        found
    }
    let after = by_owner(new);
    let mut found = Vec::new();
    for (owner, before) in by_owner(old) {
        let names: BTreeSet<String> = before.iter().map(|member| member.name.clone()).collect();
        let Some((name, after)) = owner.last().zip(after.get(owner)) else {
            continue;
        };
        let is_kept = |name: &String| after.iter().any(|member| member.name == *name);
        let added = after.iter().find(|member| !names.contains(&member.name));
        if let Some(added) = added.filter(|_| names.iter().all(is_kept)) {
            found.push(Grown {
                owner: type_key(lang, name),
                names,
                added: Declaration::named(added.name.clone(), added.at, kind_name(added.kind))
                    .owned_by(Some(name.clone())),
            });
        }
    }
    found
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Field | Kind::Accessor => "field",
        Kind::Constant => "constant",
        Kind::Enumerator | Kind::OpenEnumerator => "enumerator",
    }
}

/// 差分の後のファイル。差分のファイルは、比べる側の版 (`--staged` なら index) を読む。
struct Sources<'a> {
    dir: &'a str,
    changed: HashMap<&'a str, Vec<u8>>,
}

impl<'a> Sources<'a> {
    fn new(dir: &'a str, diff_files: &'a [DiffFile], versions: &Versions<'_>) -> Self {
        let present = diff_files
            .iter()
            .filter(|file| file.new_path != "/dev/null");
        let changed = present.filter_map(|file| {
            let source = versions.read(Side::New, &file.new_path)?;
            Some((file.new_path.as_str(), source))
        });
        Self {
            dir,
            changed: changed.collect(),
        }
    }

    /// `path` の、フォルダからの相対の綴りと中身。
    fn read(&self, path: &Path) -> Option<(String, parser::SourceBuf)> {
        let relative = path.strip_prefix(self.dir).unwrap_or(path).to_str()?;
        let relative = crate::git_support::normalize_workspace_separators(relative);
        let source = match self.changed.get(relative.as_str()) {
            Some(source) => parser::SourceBuf::Vec(source.clone()),
            None => parser::read_file(Utf8Path::from_path(path)?).ok()?,
        };
        Some((relative, source))
    }
}

/// 見つけた利用と、その宣言。
struct Rows {
    removals: Vec<Removal>,
    leftovers: Vec<Leftover>,
    /// 変更したファイルと宣言の位置 → `removals` の番号。
    known: HashMap<(String, Point), usize>,
    /// ほかの消した宣言の数。
    first: usize,
}

impl Rows {
    fn add(
        &mut self,
        (path, declaration, change): (&str, &Declaration, Change),
        (file, at, caller): (&str, Point, Option<String>),
        is_certain: bool,
    ) {
        let removals = &mut self.removals;
        let key = (path.to_owned(), declaration.at);
        let index = *self.known.entry(key).or_insert_with(|| {
            removals.push(Removal {
                declaration: declaration.clone(),
                tracked: None,
                path: path.to_owned(),
                old_path: path.to_owned(),
                place: Place::ByPath,
                change,
            });
            removals.len() - 1
        });
        self.leftovers.push(Leftover {
            removal: self.first + index,
            path: file.to_owned(),
            line: at.row,
            caller,
            is_certain,
        });
    }
}

/// 変えたメンバーと、残った利用。`first` は、ほかの消した宣言の数。
pub(in crate::engine::impact) fn leftovers(
    dir: &Path,
    deltas: &[Delta],
    diff_files: &[DiffFile],
    versions: &Versions<'_>,
    first: usize,
    changes: &mut Vec<crate::engine::impact::BindingChange>,
) -> (Vec<Removal>, Vec<Leftover>) {
    let mut rows = Rows {
        removals: Vec::new(),
        leftovers: Vec::new(),
        known: HashMap::new(),
        first,
    };
    let Some(dir) = dir.to_str().filter(|_| !deltas.is_empty()) else {
        return (rows.removals, rows.leftovers);
    };
    let sources = Sources::new(dir, diff_files, versions);
    let mut types = TypeIndex::default();
    let mut groups: Vec<(Group, Vec<&Delta>)> = Vec::new();
    for delta in deltas {
        let group = group_of(delta.lang);
        match groups.iter_mut().find(|(known, _)| *known == group) {
            Some((_, deltas)) => deltas.push(delta),
            None => groups.push((group, vec![delta])),
        }
    }
    for (group, deltas) in groups {
        bindings::find(&sources, &mut types, group, &deltas, &mut rows, changes);
        switches::find(&sources, &mut types, group, &deltas, &mut rows);
        search::find(&sources, &mut types, group, &deltas, &mut rows);
    }
    (rows.removals, rows.leftovers)
}

fn group_of(lang: LangId) -> Group {
    match lang {
        // ヘッダーは、どちらの言語からも使う。
        LangId::C | LangId::Cpp => Group::Only(LangId::C),
        lang => Group::of(lang),
    }
}

/// ファイルの構文木と言語。`.h` は、中身で C か C++ かが決まる。
fn parse(path: &Path, source: &[u8]) -> Option<(Tree, LangId)> {
    parser::parse_file(Utf8Path::from_path(path)?, source).ok()
}

/// `group` の言語のファイルを、並べて `read` で読む。ファイルの一覧を作れなければ `None`。
fn visit<R: Send + Sync>(
    types: &mut TypeIndex,
    dir: &str,
    group: Group,
    read: impl Fn(&Path, LangId) -> Option<R> + Sync,
) -> Option<Vec<R>> {
    let mut found = types.visit(dir, group, &read)?;
    if group == Group::Only(LangId::C) {
        found.extend(types.visit(dir, Group::Only(LangId::Cpp), &read)?);
    }
    Some(found)
}

fn is_word_byte(byte: Option<&u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii())
}

/// `start..end` が、名前の一部ではないか。
fn is_word(source: &[u8], start: usize, end: usize) -> bool {
    let before = start.checked_sub(1).and_then(|index| source.get(index));
    !is_word_byte(before) && !is_word_byte(source.get(end))
}
