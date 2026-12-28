//! コンストラクターの引数の並びを変えたとき、引数の合わなくなった生成の呼び出しを探す。
//!
//! `__init__` や `constructor` のような名前は、呼び出す側に現れない。クラスの名前が現れるファイルで
//! 生成の呼び出しを集め、書いた引数を、変える前と変えた後のコンストラクターに当てはめる。
//! Java は `java_constructors` が扱う。C++ は、クラスの参照として探す。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use super::declaration::DeclarationChangeInput;
use super::python_imports::PythonImportCache;
use super::{lang_compat_group, parser};
use crate::engine::diff::{FileDiffLine, FileDiffLines, HunkBodyLine};
use crate::language::LangId;
use crate::models::location::Range;
use crate::models::symbol::{Symbol, SymbolKind};

mod callables;
mod contract;
mod csharp;
pub(super) mod js;
mod kotlin;
mod php;
mod python;
mod ruby;
mod swift;
#[cfg(test)]
mod tests;

pub(super) use callables::{arguments, parameters};
use contract::MAX_PARAMETERS;
pub(super) use contract::{Arguments, Contract};
use js::Modules;
pub(super) use swift::{call_arguments as swift_call_arguments, parameters as swift_parameters};

/// 点でつないだ名前として読む長さの上限。
const MAX_NAME_BYTES: usize = 512;
/// 同じファイルの継承をたどる段数の上限。
const MAX_INHERITANCE: usize = 16;

/// コンストラクターを使える範囲。後ろほど、使う側が近い。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Scope {
    Outside,
    /// 派生クラス。
    Derived,
    /// クラス自身か、同じファイル。
    Inside,
}

/// 宣言したコンストラクター 1 つ。
#[derive(Clone, Debug)]
struct Constructor {
    /// 引数の並び。読み取れなければ `None`。
    contract: Option<Contract>,
    /// 引数の並びの綴り。`contract` が無いときに、変わったかを決める。
    spelling: String,
    scope: Scope,
    /// 宣言の始まりから、引数の並びの終わりまでの行。
    rows: std::ops::RangeInclusive<usize>,
}

impl Constructor {
    fn new(declaration: Node<'_>, parameters: Node<'_>, source: &[u8]) -> Self {
        Self {
            contract: None,
            spelling: compact(parameters, source),
            scope: Scope::Outside,
            rows: declaration.start_position().row..=parameters.end_position().row,
        }
    }

    /// 宣言に書かなくても使えるもの。
    fn provided(contract: Contract) -> Self {
        Self {
            contract: Some(contract),
            spelling: String::new(),
            scope: Scope::Outside,
            rows: 0..=0,
        }
    }

    /// 引数の並び。構文エラーのあるものと、引数の多すぎるものは当てはめない。
    fn with_contract(mut self, declaration: Node<'_>, contract: Option<Contract>) -> Self {
        self.contract = contract
            .filter(|_| !declaration.has_error())
            .filter(|contract| contract.parameters.len() <= MAX_PARAMETERS);
        self
    }
}

/// コンストラクターを書いていないクラスの作り方。
#[derive(Clone, Debug)]
enum Otherwise {
    /// 言語が用意する。
    Provided(Contract),
    /// 基底のクラスのものを使う。前から順に探す。`None` は名前で書いていない基底。
    Inherited(Vec<Option<Vec<String>>>),
    Unknown,
}

/// クラス 1 つの宣言。
#[derive(Clone, Debug)]
struct Class {
    /// 名前空間・外側のクラス・自分の名前。PHP は小文字にそろえる。
    path: Vec<String>,
    /// `path` のうち名前空間の部分の長さ。
    package: usize,
    /// 宣言に書いた名前。
    name: String,
    constructors: Vec<Constructor>,
    record: Option<Box<csharp::Record>>,
    otherwise: Otherwise,
    /// モジュールの外から取り込むときの名前 (JavaScript と TypeScript)。
    exports: BTreeSet<String>,
    range: Range,
    /// コンストラクターを、本体のフィールドから作るか (Python の dataclass と Swift の構造体)。
    is_generated: bool,
}

impl Class {
    fn new(path: Vec<String>, package: usize, declaration: Node<'_>) -> Self {
        Self {
            name: path.last().cloned().unwrap_or_default(),
            path,
            package,
            constructors: Vec::new(),
            record: None,
            otherwise: Otherwise::Unknown,
            exports: BTreeSet::new(),
            range: declaration.range().into(),
            is_generated: false,
        }
    }

    fn is_nested(&self) -> bool {
        self.path.len() > self.package + 1
    }
}

/// 呼び出しで作るクラス。
struct Product {
    path: Vec<String>,
    is_nested: bool,
    exports: BTreeSet<String>,
}

/// 作るときの引数の並びが変わったクラス 1 つ。
pub(super) struct Change {
    /// 影響に載せるクラスの名前。基底から継承したコンストラクターなら、その基底。
    pub(super) symbol: String,
    /// `symbol` の、変えた後の宣言の範囲。
    pub(super) range: Range,
    /// 変更したファイルの番号。
    pub(super) context: usize,
    file: String,
    lang: LangId,
    product: Product,
    /// 変わったか消えたコンストラクターの、変える前の宣言。
    previous: Vec<Constructor>,
    /// 変えた後に使えるコンストラクター。分からなければ `None`。
    current: Option<Vec<Constructor>>,
    /// C# の位置指定 record が生成しなくなった分解。
    lost_deconstruction: Option<csharp::Deconstruction>,
}

impl Change {
    /// 変える前に受け付けた `call` を、変えた後は同じ意味で受け付けないことがあるか。
    fn breaks(&self, call: &Arguments, scope: Scope) -> bool {
        self.previous
            .iter()
            .filter(|constructor| scope >= constructor.scope)
            .any(|old| is_replaced(old, self.current.as_deref(), call, scope))
    }

    /// 変える前は受け付けた `call` を、変えた後のどのコンストラクターも受け付けないか。型と、引数の役割の
    /// 変化は見ない。
    fn rejects(&self, call: &Arguments, scope: Scope) -> bool {
        let usable = |constructor: &&Constructor| scope >= constructor.scope;
        let takes = |constructor: &Constructor| {
            let contract = constructor.contract.as_ref();
            contract.map(|contract| contract.may_take(call))
        };
        let current = self.current.as_ref().map(|current| {
            let mut usable = current.iter().filter(usable);
            // 読み取れない並びは、受け付けるかもしれない。
            usable.all(|constructor| takes(constructor) == Some(false))
        });
        let mut previous = self.previous.iter().filter(usable);
        call.is_known()
            && current == Some(true)
            && previous.any(|constructor| takes(constructor) == Some(true))
    }

    /// 作るクラスの名前。生成の呼び出しのあるファイルに現れる。
    pub(super) fn name(&self) -> &str {
        self.product.path.last().map_or("", String::as_str)
    }
}

/// `old` の受け付けた `call` を、`current` が同じ意味で受け付けないことがあるか。
fn is_replaced(
    old: &Constructor,
    current: Option<&[Constructor]>,
    call: &Arguments,
    scope: Scope,
) -> bool {
    let usable = current.into_iter().flatten().filter(|c| scope >= c.scope);
    let Some(contract) = &old.contract else {
        return !usable.into_iter().any(|new| new.spelling == old.spelling);
    };
    let usable: Vec<_> = usable.filter_map(|c| c.contract.as_ref()).collect();
    contract.is_broken_by(&usable, call)
}

/// 名前の参照としては探さないコンストラクターか。PHP の `parent::__construct` は、生成の呼び出しと
/// 一緒に、引数と継承するクラスを確かめる。トレイトのものは、使う側のクラスが分からないので含めない。
pub(super) fn is_checked_by_arguments(lang: LangId, symbol: &Symbol, symbols: &[Symbol]) -> bool {
    let is_class = |name: &str| {
        let mut same = symbols.iter().filter(|other| other.name == name);
        same.any(|other| other.kind == SymbolKind::Class)
    };
    lang == LangId::Php
        && symbol.name.eq_ignore_ascii_case("__construct")
        && symbol.container.as_deref().is_some_and(is_class)
}

type ReadClasses = fn(Node<'_>, &[u8]) -> Vec<Class>;

/// クラスとコンストラクターの読み取り方。扱わない言語は `None`。
fn class_reader(lang: LangId) -> Option<ReadClasses> {
    match lang {
        LangId::Python => Some(python::classes),
        LangId::Javascript => Some(js::javascript_classes),
        LangId::Typescript | LangId::Tsx => Some(js::typescript_classes),
        LangId::Php => Some(php::classes),
        LangId::CSharp => Some(csharp::classes),
        LangId::Swift => Some(swift::classes),
        LangId::Ruby => Some(ruby::classes),
        LangId::Kotlin => Some(kotlin::classes),
        LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Go
        | LangId::Java
        | LangId::Bash
        | LangId::Zig
        | LangId::Xojo => None,
    }
}

/// 変更した行に現れたら、変更前の宣言と比べる語。
fn declaration_words(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Python => &["__init__", "__new__", "dataclass", "class"],
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &["constructor", "class"],
        LangId::Php => &["__construct", "class"],
        LangId::CSharp => &["class", "struct", "record"],
        LangId::Swift => &["init", "class", "struct", "enum", "actor", "extension"],
        LangId::Ruby => &["initialize", "class", "module"],
        LangId::Kotlin => &["constructor", "class"],
        LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Go
        | LangId::Java
        | LangId::Bash
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

/// 差分がコンストラクターの宣言に触れているか。触れていなければ、変更前のソースを復元しない。
fn touches_declaration(input: &DeclarationChangeInput<'_>, classes: &[Class]) -> bool {
    let changes_rows = |mut rows: std::ops::RangeInclusive<usize>| {
        rows.any(|row| {
            input.facts.added_lines.contains(&row) || input.facts.deletion_gaps.contains(&row)
        })
    };
    // 本体の最後の行を消した位置は、クラスの後の空行か、次の宣言の行になる。
    let row_after = |class: &Class| {
        let starts = classes.iter().map(|other| other.range.start.line);
        let next = starts.filter(|row| *row > class.range.end.line).min();
        next.unwrap_or_else(|| input.root.end_position().row + 1)
    };
    let changes_class = |class: &Class| {
        class.is_generated && changes_rows(class.range.start.line..=row_after(class))
            || class
                .constructors
                .iter()
                .any(|c| changes_rows(c.rows.clone()))
    };
    let words = declaration_words(input.lang_id);
    // C# のコンストラクターは、クラスの名前で宣言する。
    let is_class_name = |word: &str| {
        input.lang_id == LangId::CSharp && classes.iter().any(|class| class.name == word)
    };
    let is_declaration = |line: &str| {
        line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|word| {
                is_class_name(word) || words.iter().any(|known| word.eq_ignore_ascii_case(known))
            })
    };
    classes.iter().any(changes_class)
        || FileDiffLines::new(input.file_diff, input.file_path).any(|line| {
            matches!(
                line,
                FileDiffLine::Body(HunkBodyLine::Added(text) | HunkBodyLine::Removed(text))
                    if is_declaration(text)
            )
        })
}

/// 変更したファイルの、引数の並びを変えたコンストラクター。`old` は変更前の構文木とソースを返す。
pub(super) fn changes<'t>(
    input: &DeclarationChangeInput<'_>,
    old: impl FnOnce() -> Option<(Node<'t>, &'t [u8])>,
) -> Vec<Change> {
    let Some(read) = class_reader(input.lang_id) else {
        return Vec::new();
    };
    let current = read(input.root, input.source);
    if current.is_empty() || !touches_declaration(input, &current) {
        return Vec::new();
    }
    let Some((root, source)) = old() else {
        return Vec::new();
    };
    changed_classes(
        input.lang_id,
        input.file_path,
        &read(root, source),
        &current,
    )
}

fn changed_classes(lang: LangId, file: &str, old: &[Class], current: &[Class]) -> Vec<Change> {
    let mut seen = HashSet::new();
    let mut changes = Vec::new();
    let named = old.iter().filter(|class| !class.name.is_empty());
    for class in named.filter(|class| seen.insert(&class.path)) {
        let Some(present) = current.iter().find(|other| other.path == class.path) else {
            continue;
        };
        // 別のファイルの基底から継承したものは、変わったか分からない。
        let Some((owner, before)) = usable_constructors(old, class) else {
            continue;
        };
        let available = usable_constructors(current, present).map(|(_, constructors)| constructors);
        if class.is_generated && available.is_none() {
            // 書いていないコンストラクターは、変えた後のものを読み取れたときだけ比べる。
            continue;
        }
        let is_changed = |constructor: &Constructor| {
            [Scope::Outside, Scope::Derived, Scope::Inside]
                .into_iter()
                .filter(|scope| *scope >= constructor.scope)
                .any(|scope| {
                    let any = Arguments::unknown();
                    is_replaced(constructor, available.as_deref(), &any, scope)
                })
        };
        let previous: Vec<_> = before
            .into_iter()
            .filter(|constructor| is_changed(constructor))
            .collect();
        // 省略可能な引数を足すと、生成の呼び出しがすべて通っても分解は壊れる。
        let lost_deconstruction = class
            .record
            .as_ref()
            .zip(present.record.as_ref())
            .and_then(|(old, new)| old.lost_deconstruction(new));
        if previous.is_empty() && lost_deconstruction.is_none() {
            continue;
        }
        // 継承したコンストラクターが変わったなら、書いた基底の変更として載せる。
        let is_inherited = declared(current, &present.path).next().is_none()
            && matches!(
                (&class.otherwise, &present.otherwise),
                (Otherwise::Inherited(old), Otherwise::Inherited(new)) if old == new
            );
        let base = current.iter().find(|other| other.path == owner.path);
        let source = base.filter(|_| is_inherited).unwrap_or(present);
        changes.push(Change {
            symbol: source.name.clone(),
            range: source.range,
            context: 0,
            file: file.to_owned(),
            lang,
            product: Product {
                path: present.path.clone(),
                is_nested: present.is_nested(),
                exports: present.exports.clone(),
            },
            previous,
            current: available,
            lost_deconstruction,
        });
    }
    changes
}

/// `path` のクラスが宣言したコンストラクター。同じクラスを分けて書いた宣言をまとめる。
fn declared<'c>(
    classes: &'c [Class],
    path: &'c [String],
) -> impl Iterator<Item = &'c Constructor> + 'c {
    let same = classes.iter().filter(move |class| class.path == path);
    same.flat_map(|class| &class.constructors)
}

/// `class` を作るときに使えるコンストラクターと、それを書いたクラス。書いていなければ、言語が用意する
/// もの。別のファイルの基底に進むなら `None`。
fn usable_constructors<'c>(
    classes: &'c [Class],
    class: &'c Class,
) -> Option<(&'c Class, Vec<Constructor>)> {
    let mut provided = None;
    // 前に書いた基底を、その基底まで先にたどる。基底は、順番が来てから探す。
    let mut pending = vec![(None, class)];
    for _ in 0..MAX_INHERITANCE {
        let Some((base, class)) = pending.pop() else {
            break;
        };
        let class = match base {
            Some(base) => find_base(classes, class, Option::as_deref(base)?)?,
            None => class,
        };
        let found: Vec<_> = declared(classes, &class.path).cloned().collect();
        if !found.is_empty() {
            return Some((class, found));
        }
        match &class.otherwise {
            Otherwise::Unknown => return None,
            Otherwise::Provided(contract) => provided = provided.or(Some(contract)),
            Otherwise::Inherited(bases) => {
                pending.extend(bases.iter().rev().map(|base| (Some(base), class)));
            }
        }
    }
    let contract = provided.filter(|_| pending.is_empty())?;
    Some((class, vec![Constructor::provided(contract.clone())]))
}

/// `class` の基底に書いた `name` の、同じファイルの宣言。
fn find_base<'c>(classes: &'c [Class], class: &Class, name: &[String]) -> Option<&'c Class> {
    (0..class.path.len()).rev().find_map(|depth| {
        let (outer, rest) = (&class.path[..depth], name);
        classes.iter().find(|other| {
            other.path.len() == depth + rest.len()
                && other.path.starts_with(outer)
                && other.path.ends_with(rest)
                && other.path != class.path
        })
    })
}

/// 生成の呼び出しを探すファイル。
pub(super) struct CallerFile<'t> {
    pub(super) root: Node<'t>,
    pub(super) source: &'t [u8],
    pub(super) lang: LangId,
    /// ワークスペースからの経路。
    pub(super) path: &'t str,
}

/// 変更後に受け付けなくなった操作。
pub(super) enum RejectedOperation {
    Construct,
    Deconstruct,
}

/// 引数の合わなくなった生成・分解の呼び出し。
pub(super) struct Site {
    /// [`Index::change`] の番号。
    pub(super) change: usize,
    pub(super) row: usize,
    pub(super) column: usize,
    /// 変更したクラスを指すことを、import で確かめられなかった (JavaScript と TypeScript)。
    pub(super) is_unproven: bool,
    /// 書いた引数や分解の個数を、変更後に受け付けないと確かめた操作。
    pub(super) rejected: Option<RejectedOperation>,
    /// 呼び出しの始まりから終わりまで。
    pub(super) bytes: std::ops::Range<usize>,
    pub(super) end_row: usize,
}

#[derive(Clone)]
enum Operation {
    Construct(Arguments, Scope),
    Deconstruct { count: usize, package: usize },
}

/// 言語ごとに集めた、変更したクラスを指しうる生成と分解。
struct Call {
    change: usize,
    operation: Operation,
    row: usize,
    column: usize,
    is_unproven: bool,
    bytes: std::ops::Range<usize>,
    end_row: usize,
}

impl Call {
    fn new(change: usize, arguments: Arguments, scope: Scope, at: Node<'_>) -> Self {
        Self::at(change, Operation::Construct(arguments, scope), at)
    }

    fn at(change: usize, operation: Operation, at: Node<'_>) -> Self {
        let start = at.start_position();
        Self {
            change,
            operation,
            row: start.row,
            column: start.column,
            is_unproven: false,
            bytes: at.byte_range(),
            end_row: at.end_position().row,
        }
    }

    /// `at` が名前だけを指すとき、呼び出しの終わりを `call` に合わせる。
    fn up_to(mut self, call: Node<'_>) -> Self {
        self.bytes.end = call.end_byte();
        self.end_row = call.end_position().row;
        self
    }
}

/// 変更したクラスの一覧。
#[derive(Default)]
pub(super) struct Index {
    dir: String,
    changes: Vec<Change>,
    /// クラスの名前ごとの、`changes` の番号。
    names: HashMap<String, Vec<usize>>,
    python: Option<PythonImportCache>,
    namesakes: Namesakes,
    /// 同じ名前空間で従来の分解を補う拡張メソッドが一意にある、変更の番号。
    csharp_extensions: HashSet<usize>,
}

/// 変更したクラスと同じ名前の、ほかのファイルのクラス。値は宣言したファイル。
type Namesakes = HashMap<LangId, HashMap<Vec<String>, Vec<String>>>;

impl Index {
    /// `files` は走査するファイル、`changed` は差分のファイルの経路。
    pub(super) fn build<'a>(
        dir: &Path,
        files: &[PathBuf],
        changes: Vec<Change>,
        changed: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let mut index = Self::for_changes(dir, files, changes, changed);
        index.csharp_extensions = csharp::extensions::resolve(files, &index);
        index
    }

    fn for_changes<'a>(
        dir: &Path,
        files: &[PathBuf],
        changes: Vec<Change>,
        changed: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let mut names: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, change) in changes.iter().enumerate() {
            names
                .entry(change.name().to_owned())
                .or_default()
                .push(index);
        }
        let has_python = changes.iter().any(|change| change.lang == LangId::Python);
        Self {
            dir: dir.to_str().unwrap_or_default().to_owned(),
            python: has_python.then(|| PythonImportCache::new(dir, files, changed)),
            namesakes: read_namesakes(dir, files, &changes),
            csharp_extensions: HashSet::new(),
            changes,
            names,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub(super) fn change(&self, index: usize) -> &Change {
        &self.changes[index]
    }

    /// `lang` のファイルから生成の呼び出しを探すクラスの名前。
    pub(super) fn names_in(&self, lang: LangId) -> impl Iterator<Item = &str> {
        let group = lang_compat_group(lang);
        self.changes
            .iter()
            .filter(move |change| lang_compat_group(change.lang) == group)
            .map(Change::name)
    }

    /// `name` のクラスの変更。`file` と違う系統の言語のものは除く。
    fn named(&self, file: &CallerFile<'_>, name: &str) -> impl Iterator<Item = (usize, &Change)> {
        let group = lang_compat_group(file.lang);
        let indexes = self.names.get(name).into_iter().flatten();
        indexes
            .map(|index| (*index, &self.changes[*index]))
            .filter(move |(_, change)| lang_compat_group(change.lang) == group)
    }

    /// `path` のクラスを宣言した、変更したファイルのほかの `lang` のファイル。
    fn namesakes(&self, lang: LangId, path: &[String]) -> &[String] {
        let files = self.namesakes.get(&lang).and_then(|paths| paths.get(path));
        files.map_or(&[], Vec::as_slice)
    }

    /// `file` にある、引数の合わなくなった生成の呼び出し。
    pub(super) fn sites(&self, file: &CallerFile<'_>, modules: &mut Modules<'_>) -> Vec<Site> {
        self.broken_calls(file, Some(modules))
    }

    /// `modules` が無ければ、JavaScript と TypeScript の呼び出しは読まない。
    fn broken_calls(&self, file: &CallerFile<'_>, modules: Option<&mut Modules<'_>>) -> Vec<Site> {
        let calls = match file.lang {
            LangId::Python => python::calls(self, file),
            LangId::Javascript | LangId::Typescript | LangId::Tsx => {
                modules.map_or_else(Vec::new, |modules| js::calls(self, file, modules))
            }
            LangId::Php => php::calls(self, file),
            LangId::CSharp => csharp::calls(self, file),
            LangId::Swift => swift::calls(self, file),
            LangId::Ruby => ruby::calls(self, file),
            LangId::Kotlin => kotlin::calls(self, file),
            LangId::Rust
            | LangId::C
            | LangId::Cpp
            | LangId::Go
            | LangId::Java
            | LangId::Bash
            | LangId::Zig
            | LangId::Xojo => Vec::new(),
        };
        calls
            .into_iter()
            .filter_map(|call| {
                let change = &self.changes[call.change];
                let rejected = match call.operation {
                    Operation::Construct(arguments, scope) => {
                        // 非公開のコンストラクターも、宣言したファイルの中では使える。
                        let scope = if change.file == file.path {
                            Scope::Inside
                        } else {
                            scope
                        };
                        if !change.breaks(&arguments, scope) {
                            return None;
                        }
                        change
                            .rejects(&arguments, scope)
                            .then_some(RejectedOperation::Construct)
                    }
                    Operation::Deconstruct { count, .. } => {
                        if change.lost_deconstruction.as_ref().map(|lost| lost.count) != Some(count)
                        {
                            return None;
                        }
                        Some(RejectedOperation::Deconstruct)
                    }
                };
                Some(Site {
                    change: call.change,
                    row: call.row,
                    column: call.column,
                    is_unproven: call.is_unproven,
                    rejected,
                    bytes: call.bytes,
                    end_row: call.end_row,
                })
            })
            .collect()
    }
}

/// 作り方の変わった型 1 つの、生成の呼び出しの確かめ方。API の差分が使う。
pub(crate) struct ConstructorCheck {
    index: Index,
    preserved_deconstruction: Option<usize>,
}

impl ConstructorCheck {
    /// `file` の型 `name` の作り方が、旧新の構文木で変わったか。変わっていないか、比べられなければ `None`。
    /// `callers` は、`name` の現れるファイル。
    pub(crate) fn new(
        dir: &Path,
        (lang, file, name): (LangId, &str, &str),
        old: (Node<'_>, &[u8]),
        new: (Node<'_>, &[u8]),
        callers: &[PathBuf],
    ) -> Option<Self> {
        let read = class_reader(lang)?;
        let before = read(old.0, old.1);
        let after = read(new.0, new.1);
        let mut changes = changed_classes(lang, file, &before, &after);
        changes.retain(|change| change.name() == name);
        let preserved_deconstruction = if lang == LangId::CSharp {
            let record = |classes: Vec<Class>| {
                let mut matching = classes.into_iter().filter(|class| class.name == name);
                let first = matching.next()?.record?;
                matching.next().is_none().then_some(first)
            };
            record(before)
                .zip(record(after))
                .and_then(|(old, new)| old.preserved_arity(&new))
        } else {
            None
        };
        (!changes.is_empty()).then(|| Self {
            preserved_deconstruction,
            // 呼び出し側で見える拡張メソッドは、公開型自体の互換性を保証しない。
            index: Index::for_changes(dir, callers, changes, [file]),
        })
    }

    /// 名前付きの位置パターンには出力型に加えて引数名の一致も必要。
    pub(crate) fn preserves_pattern(&self, clause: Node<'_>) -> bool {
        let Some(count) = self.preserved_deconstruction else {
            return false;
        };
        let parts = children(clause);
        parts.len() == count && parts.iter().all(|part| !has_token(*part, ":"))
    }

    /// 引数の合わなくなった呼び出しの、始まりと終わりの行と、変えた後のどのコンストラクターも受け付けないか。
    pub(crate) fn broken_calls(
        &self,
        root: Node<'_>,
        source: &[u8],
        lang: LangId,
        path: &str,
    ) -> Vec<(usize, usize, bool)> {
        let file = CallerFile {
            root,
            source,
            lang,
            path,
        };
        let sites = self.index.broken_calls(&file, None).into_iter();
        sites
            .map(|site| (site.row, site.end_row, site.rejected.is_some()))
            .collect()
    }
}

/// 名前だけでは区別できない言語で、変更したクラスと同じ名前のファイルにあるクラスを集める。
/// ファイルの名前は候補の選別だけに使い、宣言は構文木で確かめる。
fn read_namesakes(dir: &Path, files: &[PathBuf], changes: &[Change]) -> Namesakes {
    let mut wanted: HashMap<(LangId, String), Vec<&str>> = HashMap::new();
    for change in changes {
        if matches!(change.lang, LangId::CSharp | LangId::Swift | LangId::Ruby) {
            let key = (change.lang, file_key(change.name()));
            wanted.entry(key).or_default().push(change.name());
        }
    }
    let mut found = Namesakes::new();
    if wanted.is_empty() {
        return found;
    }
    for path in files {
        let Some(path) = camino::Utf8Path::from_path(path) else {
            continue;
        };
        let (Ok(lang), Some(stem)) = (LangId::from_path(path), path.file_stem()) else {
            continue;
        };
        let Some(names) = wanted.get(&(lang, file_key(stem))) else {
            continue;
        };
        let relative = path
            .strip_prefix(dir)
            .map(|path| crate::git_support::normalize_workspace_separators(path.as_str()));
        let (Ok(relative), Some(read)) = (relative, class_reader(lang)) else {
            continue;
        };
        if changes.iter().any(|change| change.file == relative) {
            continue;
        }
        let classes = parser::read_file(path).ok().and_then(|source| {
            let tree = parser::parse_source(&source, lang).ok()?;
            Some(read(tree.root_node(), &source))
        });
        for class in classes.into_iter().flatten() {
            if names.contains(&class.name.as_str()) {
                let paths = found.entry(lang).or_default();
                paths.entry(class.path).or_default().push(relative.clone());
            }
        }
    }
    found
}

/// `TaxRates` と `tax_rates` を同じにする、ファイルの名前の照合用の綴り。
fn file_key(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// `parts` と書いた名前が指すクラス。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meaning {
    /// 探しているクラス。
    Target,
    /// 同じ名前の別のクラス。
    Other,
}

/// `parts` を `scopes` の順に探し、最初に見つかったのが `target` かを返す。`is_other` は、その経路に
/// 別の宣言があるか。
fn lookup<'a>(
    scopes: impl IntoIterator<Item = &'a [String]>,
    parts: &[String],
    target: &[String],
    is_other: impl Fn(&[String]) -> bool,
) -> Option<Meaning> {
    scopes.into_iter().find_map(|scope| {
        let path = [scope, parts].concat();
        if path == target {
            return Some(Meaning::Target);
        }
        is_other(&path).then_some(Meaning::Other)
    })
}

/// `path` と、それを囲む名前空間を、内側から順に返す。
fn enclosing(path: &[String]) -> impl Iterator<Item = &[String]> {
    (0..=path.len()).rev().map(|depth| &path[..depth])
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

/// コメントを除いた、名前付きの子。
fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// 名前の無い字句 `token` を、直下に持つか。
fn has_token(node: Node<'_>, token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| !child.is_named() && child.kind() == token)
}

/// 空白を除いた綴り。型と引数の並びを比べる。
fn compact(node: Node<'_>, source: &[u8]) -> String {
    text(node, source).split_whitespace().collect()
}

/// 名前をつないだ式の各部分 ([`name_parts`])。呼び出しの続く長い連なりは、名前だけではないので読まない。
fn name_of(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    (node.byte_range().len() <= MAX_NAME_BYTES).then(|| name_parts(text(node, source)))?
}

/// `a.b.C`・`a::b::C`・`\a\b\C` のような、名前をつないだ綴りの各部分。型引数と空白は除く。
/// 名前のほかのもの (呼び出しや添字) が混ざれば `None`。
fn name_parts(spelling: &str) -> Option<Vec<String>> {
    let mut depth = 0usize;
    let plain: String = spelling
        .chars()
        .filter(|c| {
            let inside = depth > 0 || *c == '<';
            match c {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                _ => {}
            }
            !inside && !c.is_whitespace()
        })
        .collect();
    let plain = plain.trim_start_matches([':', '\\']);
    let parts: Vec<_> = plain
        .split(['.', '\\', ':'])
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    let is_name = |part: &String| {
        part.chars()
            .all(|c| c.is_alphanumeric() || "_$".contains(c))
    };
    (!parts.is_empty() && parts.iter().all(is_name)).then_some(parts)
}
