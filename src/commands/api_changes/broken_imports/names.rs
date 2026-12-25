//! package・namespace・module の名前で指す言語 (Java・Kotlin・C#・PHP・Go・Ruby・C++)。
//!
//! 使う側が書いた名前を、ファイルの名前空間と import から、指しうる修飾名の並びにする。差分の前は並びの
//! どれかが消えた宣言を指し、差分の後はどれも宣言を指さなければ、直し忘れとみなす。
//!
//! 壊れた import の行だけを出し、それを通した利用は重ねて出さない。直す所は import の行だけになる。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use aho_corasick::AhoCorasick;
use tree_sitter::Node;

use super::super::is_test_path;
use super::super::moved_members::Side;
use super::super::removed_attribution::path_lang;
use super::{BrokenImports, Export, Trees, scan};
use crate::engine::parser;
use crate::language::LangId;

mod cpp;
mod csharp;
mod declared;
mod go;
mod jvm;
mod php;
mod ruby;
mod scope;

/// 互いの宣言を名前で指せる言語の組。
struct Family {
    langs: &'static [LangId],
    /// 使う側の書く区切り。
    separator: &'static str,
    uses: fn(&File<'_, '_>, &Wanted) -> Uses,
}

const FAMILIES: [Family; 6] = [
    Family {
        langs: &[LangId::Java, LangId::Kotlin],
        separator: ".",
        uses: jvm::uses,
    },
    Family {
        langs: &[LangId::CSharp],
        separator: ".",
        uses: csharp::uses,
    },
    Family {
        langs: &[LangId::Php],
        separator: "\\",
        uses: php::uses,
    },
    Family {
        langs: &[LangId::Go],
        separator: ".",
        uses: go::uses,
    },
    Family {
        langs: &[LangId::Ruby],
        separator: "::",
        uses: ruby::uses,
    },
    // ヘッダーの拡張子は C と同じなので、中身で見分ける。
    Family {
        langs: &[LangId::Cpp, LangId::C],
        separator: "::",
        uses: cpp::uses,
    },
];

/// 構文解析したファイル。
struct File<'a, 'tree> {
    path: &'a str,
    lang: LangId,
    root: Node<'tree>,
    source: &'a [u8],
    /// 解析するフォルダ。
    dir: &'a Path,
}

impl<'a> File<'a, '_> {
    fn text(&self, node: Node<'_>) -> &'a str {
        node.utf8_text(self.source).unwrap_or_default()
    }
}

/// 宣言 1 つ。修飾名の区切りは、どの言語でも `.` にそろえる。
struct Declared {
    full: String,
    /// API の差分に出る名前。
    name: String,
    /// 使う側の書く修飾名。
    label: String,
    kind: &'static str,
    /// ほかのファイルから見えないか、別の名前を付けただけの宣言。
    is_minor: bool,
}

/// ファイルの中の宣言。
#[derive(Default)]
struct Declarations {
    names: Vec<Declared>,
    /// 中の名前を読み切れない、別名の付いた名前空間。
    opaque: Vec<String>,
}

/// 名前 1 つが指しうるもの。
struct Candidate {
    full: String,
    /// `import shop.*;` のような取り込みを通すなら、その行。
    via: Option<usize>,
}

/// 名前の利用 1 つ。
struct Use {
    /// 先に当てはまるものを指す。
    candidates: Vec<Candidate>,
    /// 0 始まりの行。
    line: usize,
    /// 取り込みの行か。
    is_import: bool,
    /// プロジェクト全体に効く取り込みでも指せる、修飾していない名前。
    bare: Option<String>,
}

#[derive(Default)]
struct Uses {
    list: Vec<Use>,
    /// プロジェクト全体に効く取り込みの、名前空間と行。
    global: Vec<(String, usize)>,
}

impl Uses {
    fn import(&mut self, full: String, line: usize) {
        self.list.push(Use {
            candidates: vec![Candidate { full, via: None }],
            line,
            is_import: true,
            bare: None,
        });
    }

    fn name(&mut self, candidates: Vec<Candidate>, line: usize) {
        self.list.push(Use {
            candidates,
            line,
            is_import: false,
            bare: None,
        });
    }
}

/// 探す名前。
struct Wanted {
    /// 消えた宣言と名前空間の、最後の部分。
    words: HashSet<String>,
    /// 大文字と小文字を区別しない (PHP)。
    ignores_case: bool,
}

impl Wanted {
    fn contains(&self, word: &str) -> bool {
        match self.ignores_case {
            true => self.words.contains(&word.to_ascii_lowercase()),
            false => self.words.contains(word),
        }
    }
}

/// 版 1 つの、名前の索引。
#[derive(Default)]
struct Index {
    names: HashSet<String>,
    opaque: HashSet<String>,
}

impl Index {
    fn add(&mut self, declarations: &Declarations) {
        let names = declarations.names.iter().map(|one| one.full.clone());
        self.names.extend(names);
        self.opaque.extend(declarations.opaque.iter().cloned());
    }

    /// 宣言か名前空間 `one` が、この版に無いか。
    fn lacks(&self, one: &Declared) -> bool {
        !one.is_minor && !self.names.contains(&one.full)
    }

    fn contains(&self, full: &str) -> bool {
        self.names.contains(full)
            || !self.opaque.is_empty()
                && full
                    .match_indices('.')
                    .any(|(end, _)| self.opaque.contains(&full[..end]))
    }
}

fn declarations(
    trees: &Trees<'_>,
    family: &Family,
    side: Side,
    path: &str,
) -> Option<Declarations> {
    let source = trees.read(side, path)?;
    let (tree, lang) = parser::parse_file(camino::Utf8Path::new(path), &source).ok()?;
    let file = File {
        path,
        lang,
        root: tree.root_node(),
        source: &source,
        dir: trees.dir,
    };
    Some(declared::read(&file, family.separator))
}

pub(super) fn read(trees: &Trees<'_>, found: &mut BrokenImports) {
    for family in &FAMILIES {
        read_family(trees, family, found);
    }
}

impl Family {
    fn has(&self, lang: LangId) -> bool {
        self.langs.contains(&lang)
    }

    /// `paths` のうち、この組の言語のファイル。
    fn files(&self, paths: &HashSet<&str>) -> BTreeSet<String> {
        let is_same = |path: &&str| path_lang(path).is_some_and(|lang| self.has(lang));
        let paths = paths.iter().copied().filter(is_same);
        paths.map(str::to_owned).collect()
    }
}

/// 消えた宣言か名前空間。
struct Lost<'a> {
    export: Export,
    label: &'a str,
    kind: &'static str,
}

impl Lost<'_> {
    fn is_space(&self) -> bool {
        self.kind == declared::SPACE
    }
}

type Scanned = Vec<(String, (Declarations, Uses))>;

fn read_family(trees: &Trees<'_>, family: &Family, found: &mut BrokenImports) {
    let mut old = family.files(&trees.old);
    // テストに置いた宣言は、公開 API に数えない。
    old.retain(|path| !is_test_path(Path::new(path)));
    if old.is_empty() {
        return;
    }
    let read = |side, path: String| {
        let declarations = declarations(trees, family, side, &path)?;
        Some((path, declarations))
    };
    let old: Vec<_> = old
        .into_iter()
        .filter_map(|path| read(Side::Old, path))
        .collect();
    let mut after = Index::default();
    for path in family.files(&trees.new) {
        if let Some((_, declarations)) = read(Side::New, path) {
            after.add(&declarations);
        }
    }
    let words = lost_words(family, &old, &after);
    if words.is_empty() {
        return;
    }
    let scanned = scan_family(trees, family, words);
    // 変えていないファイルの宣言は、差分の前にもある。
    let mut before = Index::default();
    for (path, (declarations, _)) in &scanned {
        after.add(declarations);
        if !trees.new.contains(path.as_str()) {
            before.add(declarations);
        }
    }
    if family.has(LangId::Go) {
        after.names.extend(go::packages(trees));
    }
    let mut lost: BTreeMap<&str, Lost<'_>> = BTreeMap::new();
    for (path, declarations) in &old {
        before.add(declarations);
        for one in declarations.names.iter().filter(|one| after.lacks(one)) {
            lost.entry(&one.full).or_insert_with(|| Lost {
                export: Export {
                    file: path.clone(),
                    name: Some(one.name.clone()),
                },
                label: &one.label,
                kind: one.kind,
            });
        }
    }
    for ((path, line), names) in stale_lines(&scanned, &before, &after, &lost) {
        for lost in outermost(&names, &lost) {
            found.add(lost.export.clone(), path, line);
            found.kinds.insert(lost.export.clone(), lost.kind);
            found
                .labels
                .insert(lost.export.clone(), lost.label.to_owned());
        }
    }
}

/// 使う側のファイルに現れる字句。
fn lost_words(family: &Family, old: &[(String, Declarations)], after: &Index) -> HashSet<String> {
    let mut words = HashSet::new();
    let names = old.iter().flat_map(|(_, declarations)| &declarations.names);
    for one in names.filter(|one| after.lacks(one)) {
        let marks = |c| c == ':' || declared::MARKS.contains(&c);
        let mut parts = one.full.trim_end_matches(marks).rsplit(['.', '/', ':']);
        words.extend(parts.next().map(str::to_owned));
        // C# の `global using Lib;` は、消えたクラスの名前を書かない。
        if family.has(LangId::CSharp) {
            words.extend(parts.next().map(str::to_owned));
        }
    }
    words.remove("");
    words
}

/// 変更後の木から、`words` のどれかを書いたファイルの、宣言と利用を読む。
fn scan_family(trees: &Trees<'_>, family: &Family, words: HashSet<String>) -> Scanned {
    let ignores_case = family.has(LangId::Php);
    let mut builder = AhoCorasick::builder();
    let Ok(matcher) = builder.ascii_case_insensitive(ignores_case).build(&words) else {
        return Vec::new();
    };
    let wanted = Wanted {
        words,
        ignores_case,
    };
    let dir = trees.dir;
    let has = |lang| family.has(lang);
    scan(trees, has, |path, source| {
        if !matcher.is_match(source) {
            return None;
        }
        let (tree, lang) = parser::parse_file(camino::Utf8Path::new(path), source).ok()?;
        let file = File {
            path,
            lang,
            root: tree.root_node(),
            source,
            dir,
        };
        let declarations = declared::read(&file, family.separator);
        let mut uses = (family.uses)(&file, &wanted);
        if file.root.has_error() {
            // 構文エラーのあるファイルでは、名前の役割を読み違えうる。取り込みの行は、経路だけで決まる。
            uses.list.retain(|one| one.is_import);
        }
        Some((declarations, uses))
    })
}

/// 差分の前だけ宣言を指した行と、指していた宣言の修飾名。
fn stale_lines<'a>(
    scanned: &'a Scanned,
    before: &Index,
    after: &Index,
    lost: &BTreeMap<&'a str, Lost<'_>>,
) -> BTreeMap<(&'a str, usize), BTreeSet<&'a str>> {
    let globals: Vec<(&str, &str, usize)> = scanned
        .iter()
        .flat_map(|(path, (_, uses))| {
            let spaces = uses.global.iter();
            spaces.map(|(space, line)| (path.as_str(), space.as_str(), *line))
        })
        .collect();
    // 壊れた取り込みの行。
    let mut broken: HashSet<(&str, usize)> = HashSet::new();
    let mut found: BTreeMap<(&str, usize), BTreeSet<&str>> = BTreeMap::new();
    for is_import in [true, false] {
        for (path, (_, uses)) in scanned {
            for one in uses.list.iter().filter(|one| one.is_import == is_import) {
                let own = one.candidates.iter().map(|candidate| {
                    let via = candidate.via.map(|line| (path.as_str(), line));
                    (candidate.full.clone(), via)
                });
                let shared = one.bare.iter().flat_map(|bare| {
                    let through = globals.iter();
                    through.map(move |&(file, space, line)| {
                        (format!("{space}.{bare}"), Some((file, line)))
                    })
                });
                let candidates: Vec<_> = own.chain(shared).collect();
                if candidates.iter().any(|(full, _)| after.contains(full)) {
                    continue;
                }
                let resolved = candidates.iter().find(|(full, _)| before.contains(full));
                let Some((full, via)) = resolved else {
                    continue;
                };
                let Some((&full, _)) = lost.get_key_value(full.as_str()) else {
                    continue;
                };
                if via.is_some_and(|via| broken.contains(&via)) {
                    continue;
                }
                if is_import {
                    broken.insert((path, one.line));
                }
                found.entry((path, one.line)).or_default().insert(full);
            }
        }
    }
    found
}

/// 同じ行に書いた `names` のうち、直す所を表すもの。`lib.Rates.Tax` は、名前空間・外側の型・内側の型を
/// 1 度に書くので、外側の型だけにする。
fn outermost<'a, 'l>(
    names: &BTreeSet<&'a str>,
    lost: &'a BTreeMap<&str, Lost<'l>>,
) -> Vec<&'a Lost<'l>> {
    let has_declaration = names.iter().any(|full| !lost[full].is_space());
    let is_inside = |full: &str, outer: &str| {
        !lost[outer].is_space()
            && full
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    names
        .iter()
        .filter(|full| !(has_declaration && lost[**full].is_space()))
        .filter(|full| !names.iter().any(|outer| is_inside(full, outer)))
        .map(|full| &lost[full])
        .collect()
}
