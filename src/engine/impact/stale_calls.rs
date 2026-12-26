//! 引数の並びを変えた関数の、差分のファイルに残った古い呼び出し。
//!
//! 変更したシンボルのあるファイルの呼び出しは、見直したものとして未解決から外している
//! (`DiffCallerResolution`)。次の 3 つがそろう呼び出しは、直し忘れと言い切れるので外さない。
//!
//! 1. 変えた関数を指すと、構文と取り込みで決まる。
//! 2. 書いた引数が、変える前の宣言に合い、変えた後の同じ名前の宣言のどれにも合わない。
//! 3. 名前から引数の終わりまでの行を、差分で変えていない。Rust の自由関数は、呼び出し先が
//!    決まれば、行を編集していても引数の個数を確かめる。
//!
//! 引数の型・並べ替え・渡した関数の本体・受け手の型が分からないメソッドは見ない。C++ は対象にしない。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::{Range, RangeInclusive};
use std::path::Path;

use camino::Utf8Path;
use tree_sitter::{Node, Point};

use super::constructors::{Arguments, Contract};
use super::declaration::DeclarationChangeInput;
use super::narrowed::{self, Narrowed};
use super::removed::{Side, Versions};
use super::test_context::TestRegions;
use crate::engine::calls::EnclosingCallers;
use crate::engine::diff::{ChangedLineFacts, FileSections, extract_changed_line_facts};
use crate::engine::{parser, refs};
use crate::language::{LangId, normalize_identifier};
use crate::models::impact::{AffectedSymbol, DiffFile, FileImpact, ImpactedCaller};

mod imports;
mod scan;
pub(super) mod syntax;

use scan::{Call, Scan, Target};

/// 引数の並びを変えた関数 1 つ。
pub(super) struct Change {
    /// 変更したファイルの番号。
    pub(super) context: usize,
    path: String,
    lang: LangId,
    name: String,
    /// 囲む型の経路。型に属さない関数では空。
    owner: Vec<String>,
    is_static: bool,
    /// 囲む型が、書いていないメンバーを持ちうるか。
    is_open: bool,
    /// 変えた後は、別のファイルから見えないか。
    is_hidden: bool,
    previous: Vec<Contract>,
    current: Vec<Contract>,
}

impl Change {
    /// `call` が、変える前だけ引数の合う呼び出しか。
    fn breaks(&self, call: &Arguments) -> bool {
        let takes = |contracts: &[Contract]| {
            let mut contracts = contracts.iter();
            contracts.any(|contract| contract.may_take(call))
        };
        call.is_known() && takes(&self.previous) && !takes(&self.current)
    }

    /// `path` のファイルからは、書き方に関わらず使えなくなったか。
    fn hides_from(&self, path: &str) -> bool {
        self.is_hidden && self.path != path
    }
}

/// 変更したファイルの、引数の並びを変えた関数。`old` は変更前の構文木とソースを返す。
pub(super) fn changes<'t>(
    input: &DeclarationChangeInput<'_>,
    affected: &[AffectedSymbol],
    hidden: &HashSet<(usize, usize)>,
    old: impl FnOnce() -> Option<(Node<'t>, &'t [u8])>,
) -> Vec<Change> {
    let lang = input.lang_id;
    let is_callable = |symbol: &&AffectedSymbol| {
        symbol.change_type == "modified"
            && matches!(
                symbol.kind.as_str(),
                "constant" | "function" | "method" | "variable"
            )
    };
    let names: HashSet<String> = affected
        .iter()
        .filter(is_callable)
        .map(|symbol| normalize_identifier(lang, &symbol.name).into_owned())
        .collect();
    if names.is_empty() || syntax::call_kinds(lang).is_empty() {
        return Vec::new();
    }
    let is_wanted = |name: &str| names.contains(name);
    let Some(new) = Scan::read(input.root, input.source, lang, &is_wanted) else {
        return Vec::new();
    };
    let is_touched = |rows: &RangeInclusive<usize>| {
        rows.clone()
            .any(|row| input.facts.added_lines.contains(&row))
            || (rows.start() + 1..=*rows.end()).any(|row| input.facts.deletion_gaps.contains(&row))
    };
    if !new.functions.iter().any(|one| is_touched(&one.rows)) {
        return Vec::new();
    }
    let Some(old) = old().and_then(|(root, source)| Scan::read(root, source, lang, &is_wanted))
    else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for one in &new.functions {
        if !seen.insert((&one.owner, &one.name)) {
            continue;
        }
        let contracts = |scan: &Scan| -> Option<Vec<Contract>> {
            let functions = scan.functions_of(&one.owner, &one.name);
            functions
                .map(|function| function.contract.clone())
                .collect()
        };
        let is_hidden = hidden.contains(&(one.start.row, one.start.column));
        // 1 つでも読み取れなければ、合わないとは言えない。
        let (previous, current) = match (contracts(&old), contracts(&new)) {
            (Some(previous), Some(current)) => (previous, current),
            _ if is_hidden => (Vec::new(), Vec::new()),
            _ => continue,
        };
        let change = Change {
            context: 0,
            path: input.file_path.to_owned(),
            lang,
            name: one.name.clone(),
            owner: one.owner.clone(),
            is_static: one.is_static,
            is_open: new.types.get(&one.owner).is_some_and(|ty| ty.is_open),
            is_hidden,
            previous,
            current,
        };
        let is_changed = change
            .previous
            .iter()
            .any(|old| !change.current.iter().any(|new| new.has_shape_of(old)));
        if is_changed || is_hidden {
            found.push(change);
        }
    }
    found
}

/// 変更した型が受け付けなくなった生成・分解の呼び出し。
pub(super) struct RejectedCall {
    pub(super) operation: super::constructors::RejectedOperation,
    /// 変更したファイルの番号。
    pub(super) context: usize,
    pub(super) path: String,
    /// 影響に載せるクラスの名前。
    pub(super) name: String,
    pub(super) at: Point,
    pub(super) bytes: Range<usize>,
    pub(super) rows: RangeInclusive<usize>,
}

/// 直し忘れの呼び出し 1 つ。
pub(super) struct Site {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) caller: Option<String>,
    pub(super) name: String,
}

impl Site {
    /// `impact` に、直し忘れの印を付ける。載っていない呼び出しは足す。
    fn add_to(self, impact: &mut FileImpact) {
        let callers = &mut impact.impacted_callers;
        let is_same =
            |caller: &ImpactedCaller| caller.path == self.path && caller.line == self.line;
        let index = callers.iter().position(is_same).unwrap_or_else(|| {
            callers.push(ImpactedCaller {
                path: self.path.clone(),
                name: self.caller.clone().unwrap_or_else(|| self.name.clone()),
                line: self.line,
                symbols: Vec::new(),
                confidence: None,
                removed_symbols: Vec::new(),
                stale_symbols: Vec::new(),
            });
            callers.len() - 1
        });
        let caller = &mut callers[index];
        for names in [&mut caller.symbols, &mut caller.stale_symbols] {
            if !names.contains(&self.name) {
                names.push(self.name.clone());
                names.sort_unstable();
            }
        }
    }
}

/// 変更したファイルの番号ごとの、直し忘れの呼び出し。
#[derive(Default)]
pub(super) struct StaleCalls(
    HashMap<usize, Vec<Site>>,
    BTreeMap<usize, Vec<(Narrowed, Site)>>,
);

pub(super) struct Input<'a> {
    pub(super) dir: &'a Path,
    pub(super) changes: &'a [Change],
    pub(super) rejected_calls: &'a [RejectedCall],
    /// 公開範囲を狭めたメンバーと、その利用。
    pub(super) narrowed: &'a [narrowed::Member],
    pub(super) uses: &'a [narrowed::FileUses],
    pub(super) diff_files: &'a [DiffFile],
    pub(super) versions: &'a Versions<'a>,
    pub(super) sections: &'a FileSections<'a>,
}

/// 差分のファイル 1 つ。
struct File<'a> {
    path: &'a str,
    lang: LangId,
    scan: Scan,
    facts: ChangedLineFacts,
    tests: TestRegions,
    callers: EnclosingCallers,
}

/// 呼び出しが、変えた関数を指すか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    No,
    Yes,
    /// 当てはまる宣言が、ほかのファイルに無ければ指す。
    Unless(Rivals),
}

/// 呼び出しの指す先になりうる、ほかの宣言。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rivals {
    /// 型に属さない関数。
    Free,
    /// 同じ名前の型のメンバー。
    Namesakes,
    /// どの型のメンバーも。継承するものが分からないとき。
    Any,
}

/// まだ決まっていない呼び出し。
struct Candidate<'a> {
    change: &'a Change,
    call: &'a Call,
    file: &'a File<'a>,
    rivals: Option<Rivals>,
}

fn is_same_family(a: LangId, b: LangId) -> bool {
    a == b || syntax::is_js(a) && syntax::is_js(b)
}

impl StaleCalls {
    /// `is_caller` は、番号のファイルの変更の影響に、パス・行・名前の参照が載っているかを答える。
    pub(super) fn find(
        input: &Input<'_>,
        mut is_caller: impl FnMut(usize, &str, usize, &str) -> bool,
    ) -> Self {
        let mut found = Self(HashMap::new(), narrowed::settle(input.narrowed, input.uses));
        if input.changes.is_empty() && input.rejected_calls.is_empty() {
            return found;
        }
        let files: Vec<File<'_>> = input
            .diff_files
            .iter()
            .filter_map(|file| File::read(input, &file.new_path))
            .collect();
        let mut candidates = Vec::new();
        for file in &files {
            for call in &file.scan.calls {
                let changes = input.changes.iter();
                for change in changes.filter(|change| change.name == call.name) {
                    if !is_same_family(change.lang, file.lang) || file.tests.contains(call.at) {
                        continue;
                    }
                    let hidden = change.hides_from(file.path);
                    if !hidden && !change.breaks(&call.arguments) {
                        continue;
                    }
                    let edited = !hidden && file.is_touched(&call.bytes, &call.rows);
                    if edited
                        && (file.lang != LangId::Rust
                            || !change.owner.is_empty()
                            || imports::has_competing_import(
                                &file.scan.imports,
                                call,
                                &change.path,
                            ))
                    {
                        continue;
                    }
                    let mut is_caller =
                        || is_caller(change.context, file.path, call.at.row, &change.name);
                    let rivals = match file.reach(change, call, &mut is_caller) {
                        Reach::No => continue,
                        Reach::Yes => None,
                        Reach::Unless(_) if edited => continue,
                        Reach::Unless(rivals) => Some(rivals),
                    };
                    candidates.push(Candidate {
                        change,
                        call,
                        file,
                        rivals,
                    });
                }
            }
        }
        settle(input.dir, &files, &mut candidates);
        for one in candidates {
            found.add(one.change.context, one.file, one.call.at, &one.change.name);
        }
        for call in input.rejected_calls {
            let mut files = files.iter();
            // 同じ行で生成の引数を直しても、分解先の個数は独立に確かめられる。
            if let Some(file) = files.find(|file| file.path == call.path)
                && (matches!(
                    call.operation,
                    super::constructors::RejectedOperation::Deconstruct
                ) || !file.is_touched(&call.bytes, &call.rows))
            {
                found.add(call.context, file, call.at, &call.name);
            }
        }
        found
    }

    fn add(&mut self, context: usize, file: &File<'_>, at: Point, name: &str) {
        let caller = file.callers.at(at.row, at.column);
        self.0.entry(context).or_default().push(Site {
            path: file.path.to_owned(),
            line: at.row,
            caller: caller.map(str::to_owned),
            name: name.to_owned(),
        });
    }

    /// 番号 `context` のファイルの影響に、直し忘れの呼び出しを加える。
    pub(super) fn add_to(&mut self, context: usize, impact: &mut FileImpact) {
        let sites = self.0.remove(&context).unwrap_or_default();
        let narrowed = self.1.remove(&context).unwrap_or_default();
        if sites.is_empty() && narrowed.is_empty() {
            return;
        }
        for (member, site) in narrowed {
            member.add_to(impact);
            site.add_to(impact);
        }
        for site in sites {
            site.add_to(impact);
        }
        let callers = &mut impact.impacted_callers;
        callers.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    }
}

impl<'a> File<'a> {
    /// 変えた関数か、引数の並びを変えたコンストラクターを呼び出すファイル。
    fn read(input: &Input<'a>, path: &'a str) -> Option<Self> {
        let lang = LangId::from_path(Utf8Path::new(path)).ok()?;
        let names: HashSet<&str> = input
            .changes
            .iter()
            .filter(|change| is_same_family(change.lang, lang))
            .map(|change| change.name.as_str())
            .collect();
        let is_rejected = input.rejected_calls.iter().any(|call| call.path == path);
        if names.is_empty() && !is_rejected {
            return None;
        }
        let source = input.versions.read(Side::New, path)?;
        if !mentions(&source, &names) && !is_rejected {
            return None;
        }
        let (tree, lang) = parser::parse_file(Utf8Path::new(path), &source).ok()?;
        let root = tree.root_node();
        let scan = Scan::read(root, &source, lang, &|name| names.contains(name))?;
        if scan.calls.is_empty() && !is_rejected {
            return None;
        }
        Some(Self {
            path,
            lang,
            scan,
            facts: extract_changed_line_facts(&input.sections.get(path), path),
            tests: TestRegions::in_tree(path, root, &source, lang),
            callers: EnclosingCallers::collect(root, &source, lang),
        })
    }

    /// 差分が、呼び出しの行に触れているか。渡した関数の本体の行は数えない。
    fn is_touched(&self, bytes: &Range<usize>, rows: &RangeInclusive<usize>) -> bool {
        self.scan.touches(bytes, rows, |row| {
            self.facts.added_lines.contains(&row)
                || row > *rows.start() && self.facts.deletion_gaps.contains(&row)
        })
    }

    fn reach(&self, change: &Change, call: &Call, is_caller: &mut dyn FnMut() -> bool) -> Reach {
        let is_same_file = self.path == change.path;
        match &call.target {
            Target::Own(owner) if *owner == change.owner => self.member(change, is_same_file),
            Target::Own(_) => Reach::No,
            Target::Bare => {
                if has_implicit_receiver(self.lang) {
                    for depth in (1..=call.scope.len()).rev() {
                        let ty = &call.scope[..depth];
                        if self.scan.functions_of(ty, &call.name).next().is_some() {
                            return match ty == change.owner {
                                true => self.member(change, is_same_file),
                                false => Reach::No,
                            };
                        }
                        // 継承したメンバーを指すかもしれない。
                        if self.scan.types.get(ty).is_none_or(|ty| ty.is_open) {
                            return Reach::No;
                        }
                    }
                }
                self.free(change, call, is_same_file, is_caller)
            }
            Target::Named(path) if change.owner.is_empty() => {
                let is_module =
                    || imports::is_module(self.lang, &self.scan.imports, path, &change.path);
                match !is_same_file && is_module() && is_caller() {
                    true => Reach::Yes,
                    false => Reach::No,
                }
            }
            Target::Named(path) => {
                if !change.is_static || path.last() != change.owner.last() {
                    return Reach::No;
                }
                if is_same_file {
                    return match self.scan.types.contains_key(&change.owner) {
                        true => self.member(change, true),
                        false => Reach::No,
                    };
                }
                let mut types = self.scan.types.keys();
                if types.any(|ty| ty.last() == path.last()) || !is_caller() {
                    return Reach::No;
                }
                Reach::Unless(match change.is_open {
                    true => Rivals::Any,
                    false => Rivals::Namesakes,
                })
            }
        }
    }

    /// 自分自身のメンバーとして呼んだメソッド。
    fn member(&self, change: &Change, is_same_file: bool) -> Reach {
        if self.scan.replaced.contains(&change.name) {
            return Reach::No;
        }
        match self.lang {
            // 型の宣言はファイルをまたがない。書いたメソッドが、継承したものを隠す。
            LangId::Python
            | LangId::Javascript
            | LangId::Typescript
            | LangId::Tsx
            | LangId::Php
            | LangId::Rust => match is_same_file {
                true => Reach::Yes,
                false => Reach::No,
            },
            // メソッドは、同じパッケージのどのファイルにも書ける。
            LangId::Go => match directory(self.path) == directory(&change.path) {
                true => Reach::Yes,
                false => Reach::No,
            },
            // 同じ名前のメソッドを、引数の数で選ぶ。
            LangId::Java | LangId::Kotlin | LangId::CSharp | LangId::Swift | LangId::Ruby => {
                match (is_same_file, change.is_open) {
                    (_, true) => Reach::Unless(Rivals::Any),
                    (true, false) if self.lang == LangId::Java => Reach::Yes,
                    _ => Reach::Unless(Rivals::Namesakes),
                }
            }
            LangId::C | LangId::Zig | LangId::Cpp | LangId::Bash | LangId::Xojo => Reach::No,
        }
    }

    /// 修飾を付けずに呼んだ、型に属さない関数。
    fn free(
        &self,
        change: &Change,
        call: &Call,
        is_same_file: bool,
        is_caller: &mut dyn FnMut() -> bool,
    ) -> Reach {
        let name = change.name.as_str();
        let imports = &self.scan.imports;
        if !change.owner.is_empty() || self.scan.bound.contains(name) {
            return Reach::No;
        }
        if is_same_file {
            if imports.iter().any(|import| import.local == name) {
                return Reach::No;
            }
            return match self.lang {
                // ほかのファイルにも、同じ名前の関数を書ける。
                LangId::Kotlin | LangId::Swift | LangId::Ruby => Reach::Unless(Rivals::Free),
                _ => Reach::Yes,
            };
        }
        if self.scan.functions_of(&[], name).next().is_some() || !is_caller() {
            return Reach::No;
        }
        let is_known = match self.lang {
            LangId::Go => directory(self.path) == directory(&change.path),
            _ => imports::names_file(self.lang, imports, (&call.written, name), &change.path),
        };
        match is_known {
            true => Reach::Yes,
            false => Reach::Unless(Rivals::Free),
        }
    }
}

/// 型の中の修飾の無い名前が、その型のメンバーを指す言語か。
fn has_implicit_receiver(lang: LangId) -> bool {
    matches!(
        lang,
        LangId::Java | LangId::Kotlin | LangId::CSharp | LangId::Swift | LangId::Ruby
    )
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn mentions(source: &[u8], names: &HashSet<&str>) -> bool {
    let mut names = names.iter();
    names.any(|name| memchr::memmem::find(source, name.as_bytes()).is_some())
}

/// 引数の合う宣言がほかの所にある呼び出しを、`candidates` から除く。
fn settle(dir: &Path, files: &[File<'_>], candidates: &mut Vec<Candidate<'_>>) {
    let mut names: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, one) in candidates.iter().enumerate() {
        if one.rivals.is_some() {
            names.entry(&one.change.name).or_default().push(index);
        }
    }
    if names.is_empty() {
        return;
    }
    let mut doubtful: BTreeSet<usize> = BTreeSet::new();
    let wanted: HashSet<&str> = names.keys().copied().collect();
    let langs: Vec<LangId> = names
        .values()
        .flatten()
        .map(|index| candidates[*index].change.lang)
        .collect();
    // 読めないファイルに宣言があるかもしれないので、一覧を作れなければ決めない。
    let Ok(paths) = refs::collect_files(dir, None) else {
        candidates.retain(|one| one.rivals.is_none());
        return;
    };
    for path in paths {
        let Some(utf8) = Utf8Path::from_path(&path) else {
            continue;
        };
        let is_wanted = LangId::from_path(utf8)
            .is_ok_and(|lang| langs.iter().any(|other| is_same_family(lang, *other)));
        let Some(source) = is_wanted.then(|| parser::read_file(utf8).ok()).flatten() else {
            continue;
        };
        if !mentions(&source, &wanted) {
            continue;
        }
        let relative = path.strip_prefix(dir).unwrap_or(&path).to_string_lossy();
        let relative = crate::git_support::normalize_workspace_separators(&relative);
        let known = files.iter().find(|file| file.path == relative);
        let read = match known {
            Some(_) => None,
            None => parser::parse_file(utf8, &source)
                .ok()
                .and_then(|(tree, lang)| {
                    Scan::read(tree.root_node(), &source, lang, &|name| {
                        wanted.contains(name)
                    })
                }),
        };
        let scan = known.map(|file| &file.scan).or(read.as_ref());
        for (name, indexes) in &names {
            for index in indexes {
                let one = &candidates[*index];
                let is_rival = match scan {
                    Some(scan) => one.has_rival_in(scan, relative == one.change.path),
                    // 読めないファイルに書いた名前は、宣言かもしれない。
                    None => memchr::memmem::find(&source, name.as_bytes()).is_some(),
                };
                if is_rival {
                    doubtful.insert(*index);
                }
            }
        }
    }
    let mut index = 0;
    candidates.retain(|_| {
        index += 1;
        !doubtful.contains(&(index - 1))
    });
}

impl Candidate<'_> {
    /// `scan` のファイルに、この呼び出しの引数の合う、別の宣言があるか。
    fn has_rival_in(&self, scan: &Scan, is_own_file: bool) -> bool {
        let change = self.change;
        let is_near = |owner: &[String]| match self.rivals {
            Some(Rivals::Free) => {
                owner.is_empty() || matches!(owner, [only] if only == "Kernel" || only == "Object")
            }
            Some(Rivals::Namesakes) => owner.last() == change.owner.last(),
            Some(Rivals::Any) => true,
            None => false,
        };
        scan.functions
            .iter()
            .filter(|function| function.name == change.name && is_near(&function.owner))
            // 変えた宣言そのものは、合わないと分かっている。
            .filter(|function| !is_own_file || function.owner != change.owner)
            .any(|function| {
                let contract = function.contract.as_ref();
                contract.is_none_or(|contract| contract.may_take(&self.call.arguments))
            })
    }
}
