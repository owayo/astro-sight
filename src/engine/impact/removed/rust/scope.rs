//! Rust の経路が、変更前と変更後の版でどの宣言に着くか。
//!
//! モジュールは、クレートの根のファイルと `mod` の並びで表す。`rates.rs` を `rates/mod.rs` に変えても、
//! 同じモジュールのままになる。`use`・glob・再公開は、書いたファイルの宣言まで辿る。項目を作りうるマクロや
//! 外部のクレートの glob のために、名前が無いと言えないときは、不明とする。

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use tree_sitter::Node;

use super::super::{Side, Versions, children, directory, has_word};
use crate::engine::parser;
use crate::language::LangId;

/// 経路の部分の並び。先頭が空文字なら `::` で始まる。
pub(super) type Path = Vec<String>;

/// 1 つの問い合わせで調べる (モジュール, 名前) の上限。
const MAX_VISITS: usize = 256;
/// `use a::{b::{c}}` の経路の入れ子の上限。
const MAX_PATH_DEPTH: usize = 64;
/// `type A = B; type B = C;` を辿る回数の上限。
const MAX_ALIASES: usize = 8;

/// 名前空間。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Space {
    Type,
    Value,
    /// `use` と、マクロの引数の中の名前。
    Any,
}

impl Space {
    fn accepts(self, item: Self) -> bool {
        self == item || self == Self::Any || item == Self::Any
    }
}

/// 名前の指す項目。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Content {
    /// `mod rates { … }`
    Inline,
    /// `mod rates;` と、`#[path]` の値。
    File(Option<String>),
    /// 読み手を決められない `mod`。
    Unreadable,
    Enum(Vec<String>),
    /// 構造体のフィールドの名前と型。
    Struct(Vec<(String, Path)>),
    /// `type Rates = shop::Rates;`
    Alias(Option<Path>),
    /// `extern crate`
    External,
    Other,
}

#[derive(Clone, Debug)]
struct Item {
    space: Space,
    content: Content,
    /// 項目に付いた属性。
    attributes: String,
}

/// 1 つのモジュールかブロックで、宣言するか取り込む名前。
#[derive(Clone, Debug, Default)]
pub(super) struct Names {
    items: HashMap<String, Vec<Item>>,
    imports: HashMap<String, Vec<Path>>,
    globs: Vec<Path>,
    /// 項目を作りうるマクロの呼び出し。
    macros: BTreeSet<String>,
}

impl Names {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
            && self.imports.is_empty()
            && self.globs.is_empty()
            && self.macros.is_empty()
    }

    /// 節 `scope` の直下に書いた名前。
    fn read(scope: Node<'_>, source: &[u8]) -> Self {
        let mut names = Self::default();
        let mut attributes = Vec::new();
        for node in children(scope) {
            if node.kind() == "attribute_item" {
                attributes.push(node.utf8_text(source).unwrap_or_default());
            } else {
                names.add(node, source, &attributes);
                attributes.clear();
            }
        }
        names
    }

    /// 関数の本体のブロックに書いた項目と `use`。マクロが作る名前は、文なので見ない。
    pub(super) fn read_block(block: Node<'_>, source: &[u8]) -> Self {
        let mut names = Self::read(block, source);
        names.macros.clear();
        names
    }

    fn add(&mut self, node: Node<'_>, source: &[u8], attributes: &[&str]) {
        let name = node.child_by_field_name("name");
        let mut add = |space, content| {
            if let Some(name) = name {
                let items = self.items.entry(identifier(name, source)).or_default();
                items.push(Item {
                    space,
                    content,
                    attributes: attributes.concat(),
                });
            }
        };
        match node.kind() {
            "function_item" | "function_signature_item" | "const_item" | "static_item" => {
                add(Space::Value, Content::Other);
            }
            "struct_item" => {
                let body = node.child_by_field_name("body");
                let has_fields = body.is_some_and(|body| body.kind() == "field_declaration_list");
                let space = if has_fields { Space::Type } else { Space::Any };
                let fields = body.map(|body| fields(body, source)).unwrap_or_default();
                add(space, Content::Struct(fields));
            }
            "enum_item" => {
                let variants = node.child_by_field_name("body").map(children);
                let variants = variants
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|variant| variant.child_by_field_name("name"))
                    .map(|name| identifier(name, source))
                    .collect();
                add(Space::Type, Content::Enum(variants));
            }
            "type_item" => {
                let ty = node.child_by_field_name("type");
                add(
                    Space::Type,
                    Content::Alias(ty.and_then(|ty| type_path(ty, source))),
                );
            }
            "union_item" | "trait_item" => add(Space::Type, Content::Other),
            "mod_item" => {
                let path = attributes.iter().find(|text| text.contains("path"));
                let content = match (node.child_by_field_name("body"), path) {
                    (Some(_), None) => Content::Inline,
                    (None, None) => Content::File(None),
                    (None, Some(path)) => match path_value(path) {
                        Some(path) => Content::File(Some(path)),
                        None => Content::Unreadable,
                    },
                    _ => Content::Unreadable,
                };
                add(Space::Type, content);
            }
            "extern_crate_declaration" => {
                let name = node.child_by_field_name("alias").or(name);
                if let Some(name) = name {
                    let items = self.items.entry(identifier(name, source)).or_default();
                    items.push(Item {
                        space: Space::Type,
                        content: Content::External,
                        attributes: String::new(),
                    });
                }
            }
            "foreign_mod_item" => {
                let body = node.child_by_field_name("body").map(children);
                for item in body.unwrap_or_default() {
                    self.add(item, source, &[]);
                }
            }
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    self.add_use(argument, source);
                }
            }
            "macro_invocation" => {
                self.macros
                    .insert(node.utf8_text(source).unwrap_or_default().to_owned());
            }
            "expression_statement" => {
                if let [inner] = children(node)[..]
                    && inner.kind() == "macro_invocation"
                {
                    self.macros
                        .insert(inner.utf8_text(source).unwrap_or_default().to_owned());
                }
            }
            _ => {}
        }
    }

    fn add_use(&mut self, argument: Node<'_>, source: &[u8]) {
        let mut open = vec![(argument, Path::new())];
        while let Some((node, prefix)) = open.pop() {
            let joined = |node: Option<Node<'_>>| {
                let mut path = prefix.clone();
                if let Some(node) = node {
                    path.extend(segments(node, source)?);
                }
                Some(path)
            };
            match node.kind() {
                "use_list" => {
                    open.extend(
                        children(node)
                            .into_iter()
                            .map(|item| (item, prefix.clone())),
                    );
                }
                "scoped_use_list" => {
                    let path = node.child_by_field_name("path");
                    let list = node.child_by_field_name("list");
                    if let Some((path, list)) = joined(path).zip(list) {
                        let path = if path.is_empty() {
                            vec![String::new()]
                        } else {
                            path
                        };
                        open.push((list, path));
                    }
                }
                "use_wildcard" => {
                    self.globs.extend(joined(children(node).first().copied()));
                }
                "use_as_clause" => {
                    let alias = node.child_by_field_name("alias");
                    let path = joined(node.child_by_field_name("path"));
                    if let Some((alias, path)) = alias.zip(path) {
                        self.add_import(identifier(alias, source), path);
                    }
                }
                _ => {
                    if let Some(path) = joined(Some(node))
                        && let Some(name) = path.iter().rfind(|part| *part != "self").cloned()
                    {
                        self.add_import(name, path);
                    }
                }
            }
        }
    }

    fn add_import(&mut self, name: String, mut path: Path) {
        // `use a::b::{self}` は `use a::b` と同じ。
        if path.len() > 1 && path.last().is_some_and(|part| part == "self") {
            path.pop();
        }
        if name != "_" {
            self.imports.entry(name).or_default().push(path);
        }
    }
}

/// `#[path = "x.rs"]` の値。ほかの形は `None`。
fn path_value(attribute: &str) -> Option<String> {
    let value = attribute
        .strip_prefix("#[")?
        .strip_suffix(']')?
        .trim()
        .strip_prefix("path")?
        .trim_start()
        .strip_prefix('=')?
        .trim();
    let value = value.strip_prefix('"')?.strip_suffix('"')?;
    (!value.contains(['\\', '"'])).then(|| value.to_owned())
}

fn fields(body: Node<'_>, source: &[u8]) -> Vec<(String, Path)> {
    children(body)
        .into_iter()
        .filter(|field| field.kind() == "field_declaration")
        .filter_map(|field| {
            let name = identifier(field.child_by_field_name("name")?, source);
            Some((name, type_path(field.child_by_field_name("type")?, source)?))
        })
        .collect()
}

/// `r#` を外した識別子。
pub(super) fn identifier(node: Node<'_>, source: &[u8]) -> String {
    let text = node.utf8_text(source).unwrap_or_default();
    text.strip_prefix("r#").unwrap_or(text).to_owned()
}

/// 経路の節の、型引数を除いた部分の並び。`<Rates as Shape>::area` の始めは、トレイトの経路とする。
pub(super) fn segments(node: Node<'_>, source: &[u8]) -> Option<Path> {
    let mut parts = Vec::new();
    let mut node = node;
    for _ in 0..MAX_PATH_DEPTH {
        node = match node.kind() {
            "identifier" | "type_identifier" | "crate" | "super" | "self" | "metavariable" => {
                let text = identifier(node, source);
                parts.push(if text == "$crate" {
                    "crate".to_owned()
                } else {
                    text
                });
                parts.reverse();
                return Some(parts);
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                parts.push(identifier(node.child_by_field_name("name")?, source));
                match node.child_by_field_name("path") {
                    Some(path) => path,
                    None => {
                        parts.push(String::new());
                        parts.reverse();
                        return Some(parts);
                    }
                }
            }
            "generic_type" | "generic_type_with_turbofish" => node.child_by_field_name("type")?,
            "bracketed_type" => *children(node).first()?,
            "qualified_type" => node.child_by_field_name("alias")?,
            _ => return None,
        };
    }
    None
}

/// 参照と `Box`・`Rc`・`Arc` を外した型の経路。
pub(super) fn type_path(ty: Node<'_>, source: &[u8]) -> Option<Path> {
    let mut ty = ty;
    for _ in 0..MAX_PATH_DEPTH {
        ty = match ty.kind() {
            "reference_type" | "pointer_type" => ty.child_by_field_name("type")?,
            "dynamic_type" | "abstract_type" => ty.child_by_field_name("trait")?,
            "generic_type" => {
                let base = ty.child_by_field_name("type")?;
                let name = segments(base, source)?.pop()?;
                if matches!(name.as_str(), "Box" | "Rc" | "Arc") {
                    *children(ty.child_by_field_name("type_arguments")?).first()?
                } else {
                    base
                }
            }
            "primitive_type" => return Some(vec![identifier(ty, source)]),
            _ => return segments(ty, source),
        };
    }
    None
}

/// ファイルの中の、モジュールごとの名前。
#[derive(Debug, Default)]
pub(super) struct FileNames {
    modules: HashMap<Path, Names>,
    /// 構文エラーのあるファイルの中身。読み落とした宣言の名前を、綴りで探す。
    broken_source: Option<Vec<u8>>,
}

impl FileNames {
    pub(super) fn names(&self, modules: &[String]) -> Option<&Names> {
        self.modules.get(modules)
    }

    pub(super) fn read(root: Node<'_>, source: &[u8]) -> Self {
        let mut modules = HashMap::new();
        let mut open = vec![(root, Path::new())];
        while let Some((scope, path)) = open.pop() {
            for node in children(scope) {
                if node.kind() == "mod_item"
                    && let Some(body) = node.child_by_field_name("body")
                    && let Some(name) = node.child_by_field_name("name")
                {
                    let mut inner = path.clone();
                    inner.push(identifier(name, source));
                    open.push((body, inner));
                }
            }
            modules.insert(path, Names::read(scope, source));
        }
        Self {
            modules,
            broken_source: root.has_error().then(|| source.to_vec()),
        }
    }

    pub(super) fn is_broken(&self) -> bool {
        self.broken_source.is_some()
    }

    /// 構文エラーのために、`name` の宣言を読み落としうるか。
    fn may_hide(&self, name: &str) -> bool {
        let source = self.broken_source.as_ref();
        source.is_some_and(|source| has_word(source, name))
    }
}

/// クレートの根のファイルと、`mod` の並び。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Module {
    root: String,
    path: Path,
}

impl Module {
    pub(super) fn child(&self, name: &str) -> Self {
        let mut path = self.path.clone();
        path.push(name.to_owned());
        Self {
            root: self.root.clone(),
            path,
        }
    }

    fn inner(&self, modules: &[String]) -> Self {
        modules
            .iter()
            .fold(self.clone(), |module, name| module.child(name))
    }
}

/// 項目を書いた場所。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Place {
    pub(super) file: String,
    pub(super) modules: Path,
}

/// 経路の着いた項目。
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub(super) place: Place,
    pub(super) name: String,
    /// 属性マクロや derive が、型のメソッドを作りうる。
    pub(super) attributes: String,
    pub(super) module: Module,
    content: Content,
}

impl Target {
    pub(super) fn is_same(&self, other: &Self) -> bool {
        self.place == other.place && self.name == other.name
    }

    /// 構造体のフィールド `name` の型の経路。
    pub(super) fn field(&self, name: &str) -> Option<&Path> {
        match &self.content {
            Content::Struct(fields) => fields
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, ty)| ty),
            _ => None,
        }
    }

    fn child(&self) -> Option<Module> {
        matches!(self.content, Content::Inline | Content::File(_))
            .then(|| self.module.child(&self.name))
    }
}

/// 経路の行き先。
#[derive(Clone, Debug)]
pub(super) enum Found {
    Item(Target),
    /// モジュールそのもの (`crate`・`self`・`super`)。
    Module(Module),
    /// 型の後に続く名前 (`Rates::new` の `new`)。
    Member,
    /// 外部のクレート・標準の名前・ブロックの中の宣言。
    Elsewhere,
    /// 無いと確かめた名前。
    Missing(String),
    Unknown(Doubt),
}

/// 行き先を決められない理由。後のものほど、分かることが少ない。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Doubt {
    /// 経路を書いたファイル自身に、項目を作りうるマクロか、外部の glob がある。
    Own,
    /// 経路の途中に、項目を作りうるマクロか、読み手を決められないモジュールがある。
    Elsewhere,
    /// 探索の上限に達したか、構文エラーのために読み切れない。
    Unread,
}

impl Doubt {
    /// 別の場所から引いた名前についての理由にする。
    fn passed_on(self) -> Self {
        self.max(Self::Elsewhere)
    }
}

/// 経路を書いた場所。
#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    pub(super) module: &'a Module,
    /// 経路を書いたファイルの、モジュールの直下の名前。`None` なら、`side` の版のファイルから読む。
    pub(super) names: Option<(&'a Names, &'a Place)>,
    /// 囲むブロックの名前。内側から並べる。
    pub(super) blocks: &'a [Arc<Names>],
}

/// 1 つの問い合わせで調べている途中の名前。glob の循環で止まらなくなるのを防ぐ。
#[derive(Default)]
struct Seen {
    active: HashSet<(Module, String, Space)>,
    visits: usize,
}

/// 版ごとに覚えた答え。
type Known<K, V> = RefCell<HashMap<(Side, K), V>>;

/// 2 つの版のモジュールを、要る分だけ読む。
pub(in super::super) struct Resolver<'a> {
    versions: &'a Versions<'a>,
    files: Known<String, Option<Rc<FileNames>>>,
    places: Known<Module, Rc<Vec<Place>>>,
    modules: Known<String, Rc<Vec<Module>>>,
}

impl<'a> Resolver<'a> {
    pub(in super::super) fn new(versions: &'a Versions<'a>) -> Self {
        Self {
            versions,
            files: RefCell::default(),
            places: RefCell::default(),
            modules: RefCell::default(),
        }
    }

    fn file(&self, side: Side, path: &str) -> Option<Rc<FileNames>> {
        let key = (side, path.to_owned());
        if let Some(known) = self.files.borrow().get(&key) {
            return known.clone();
        }
        let names = self.versions.read(side, path).and_then(|source| {
            let tree = parser::parse_source(&source, LangId::Rust).ok()?;
            Some(Rc::new(FileNames::read(tree.root_node(), &source)))
        });
        self.files.borrow_mut().insert(key, names.clone());
        names
    }

    /// `path` のファイルが表すモジュール。根の側から `mod` の宣言で辿れたものだけを返す。
    pub(super) fn modules(&self, side: Side, path: &str) -> Rc<Vec<Module>> {
        let key = (side, path.to_owned());
        if let Some(known) = self.modules.borrow().get(&key) {
            return known.clone();
        }
        let mut found = Vec::new();
        let folder = directory(path);
        let name = path.rsplit('/').next().unwrap_or(path);
        let stem = name.strip_suffix(".rs").unwrap_or(name);
        if matches!(name, "lib.rs" | "main.rs" | "build.rs")
            || is_target_folder(folder) && stem != "mod"
        {
            found.push(Module {
                root: path.to_owned(),
                path: Path::new(),
            });
        }
        let mut above = Some(folder);
        while let Some(root_folder) = above.filter(|_| found.is_empty()) {
            for root in ["lib.rs", "main.rs"] {
                let root = join(root_folder, root);
                if root == path || self.file(side, &root).is_none() {
                    continue;
                }
                let inner = folder.strip_prefix(root_folder).unwrap_or(folder);
                let mut modules: Path = inner
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect();
                if stem != "mod" {
                    modules.push(stem.to_owned());
                }
                let module = Module {
                    root,
                    path: modules,
                };
                let is_declared = self
                    .places(side, &module)
                    .iter()
                    .any(|place| place.file == path && place.modules.is_empty());
                if is_declared {
                    found.push(module);
                }
            }
            above = (!root_folder.is_empty()).then(|| directory(root_folder));
        }
        let found = Rc::new(found);
        self.modules.borrow_mut().insert(key, found.clone());
        found
    }

    /// モジュールを書いた場所。条件付きの `mod` があれば、いくつかになる。
    fn places(&self, side: Side, module: &Module) -> Rc<Vec<Place>> {
        let key = (side, module.clone());
        if let Some(known) = self.places.borrow().get(&key) {
            return known.clone();
        }
        let mut places = vec![Place {
            file: module.root.clone(),
            modules: Path::new(),
        }];
        for name in &module.path {
            let mut inner = Vec::new();
            for place in &places {
                let Some(file) = self.file(side, &place.file) else {
                    continue;
                };
                let items = file
                    .modules
                    .get(&place.modules)
                    .and_then(|names| names.items.get(name));
                for item in items.into_iter().flatten() {
                    match &item.content {
                        Content::Inline => {
                            let mut modules = place.modules.clone();
                            modules.push(name.clone());
                            inner.push(Place {
                                file: place.file.clone(),
                                modules,
                            });
                        }
                        Content::File(path) => {
                            let is_root = place.file == module.root;
                            let files = module_files(place, is_root, name, path.as_deref());
                            let files = files
                                .into_iter()
                                .filter(|file| self.file(side, file).is_some());
                            inner.extend(files.map(|file| Place {
                                file,
                                modules: Path::new(),
                            }));
                        }
                        _ => {}
                    }
                }
            }
            places = inner;
        }
        let places = Rc::new(places);
        self.places.borrow_mut().insert(key, places.clone());
        places
    }

    /// `path` のファイルの `modules` に書いた項目が、`side` の版で属するモジュール。
    pub(super) fn module_of(&self, side: Side, path: &str, modules: &[String]) -> Vec<Module> {
        let files = self.modules(side, path);
        files.iter().map(|file| file.inner(modules)).collect()
    }

    /// `scope` に書いた経路の行き先。
    pub(super) fn resolve(
        &self,
        side: Side,
        scope: Scope<'_>,
        path: &[String],
        space: Space,
    ) -> Found {
        let mut seen = Seen::default();
        let [first, rest @ ..] = path else {
            return Found::Unknown(Doubt::Elsewhere);
        };
        if matches!(first.as_str(), "" | "crate" | "self" | "super") {
            return self.follow_path(side, scope.module, path, space, &mut seen);
        }
        let first_space = if rest.is_empty() { space } else { Space::Type };
        let mut doubt = None;
        for names in scope.blocks {
            if let Some(items) = names.items.get(first)
                && items.iter().any(|item| first_space.accepts(item.space))
            {
                return Found::Elsewhere;
            }
            let own = Provider {
                names,
                module: scope.module,
                place: None,
                is_own: true,
            };
            match self.lookup_in(side, own, first, first_space, &mut seen) {
                Found::Missing(name) if &name == first && !names.imports.contains_key(first) => {}
                Found::Unknown(found) => doubt = doubt.max(Some(found)),
                found => return self.follow(side, found, rest, space, &mut seen),
            }
        }
        let found = match scope.names {
            Some((names, place)) => {
                let own = Provider {
                    names,
                    module: scope.module,
                    place: Some(place),
                    is_own: true,
                };
                self.lookup_in(side, own, first, first_space, &mut seen)
            }
            None => self.lookup(side, scope.module, first, first_space, &mut seen),
        };
        match (found, doubt) {
            (Found::Missing(_), Some(doubt)) => Found::Unknown(doubt),
            (Found::Missing(name), None) if &name == first && is_prelude(first) => Found::Elsewhere,
            (found, _) => self.follow(side, found, rest, space, &mut seen),
        }
    }

    /// モジュール `module` に書いた経路の行き先。
    fn follow_path(
        &self,
        side: Side,
        module: &Module,
        path: &[String],
        space: Space,
        seen: &mut Seen,
    ) -> Found {
        let mut current = module.clone();
        let mut rest = path;
        let mut is_anchored = false;
        while let [first, tail @ ..] = rest {
            match first.as_str() {
                "crate" => current.path.clear(),
                "self" => {}
                "super" => {
                    if current.path.pop().is_none() {
                        return Found::Unknown(Doubt::Elsewhere);
                    }
                }
                "" => {
                    // 2015 の `::rates` はクレートの根から、2018 以降は外部のクレートを指す。
                    current.path.clear();
                    let found = self.follow_path(side, &current, tail, space, seen);
                    return match found {
                        Found::Item(_) | Found::Module(_) | Found::Member => found,
                        _ => Found::Elsewhere,
                    };
                }
                _ => break,
            }
            is_anchored = true;
            rest = tail;
        }
        let [first, tail @ ..] = rest else {
            return Found::Module(current);
        };
        let first_space = if tail.is_empty() { space } else { Space::Type };
        let mut found = self.lookup(side, &current, first, first_space, seen);
        if !is_anchored
            && !tail.is_empty()
            && matches!(found, Found::Unknown(Doubt::Own | Doubt::Elsewhere))
        {
            // 外部の glob が渡しうる名前も、`use ext::prelude::*` の `ext` も、外部のもの。
            found = Found::Missing(first.clone());
        }
        if !is_anchored && matches!(found, Found::Missing(_)) && !current.path.is_empty() {
            // 2015 の `use rates::convert;` は、クレートの根から読む。
            let root = Module {
                root: current.root.clone(),
                path: Path::new(),
            };
            let from_root = self.lookup(side, &root, first, first_space, seen);
            if matches!(from_root, Found::Item(_)) {
                found = from_root;
            }
        }
        self.follow(side, found, tail, space, seen)
    }

    /// `found` の後に続く部分 `rest` を辿る。
    fn follow(
        &self,
        side: Side,
        found: Found,
        rest: &[String],
        space: Space,
        seen: &mut Seen,
    ) -> Found {
        let mut found = found;
        let mut rest = rest;
        loop {
            // 型の別名の先まで辿る。
            if let Found::Item(target) = &found
                && let Content::Alias(Some(path)) = &target.content
                && !rest.is_empty()
            {
                let module = target.module.clone();
                let aliased = self.follow_path(side, &module, path, Space::Type, seen);
                if matches!(aliased, Found::Item(_)) {
                    found = aliased;
                }
            }
            let [name, tail @ ..] = rest else {
                return found;
            };
            let module = match found {
                Found::Module(module) => module,
                Found::Item(target) => match target.child() {
                    Some(module) => module,
                    None if target.content == Content::External => return Found::Elsewhere,
                    None if target.content == Content::Unreadable => {
                        return Found::Unknown(Doubt::Elsewhere);
                    }
                    None => return Found::Member,
                },
                other => return other,
            };
            let name_space = if tail.is_empty() { space } else { Space::Type };
            found = self.lookup(side, &module, name, name_space, seen);
            rest = tail;
        }
    }

    /// モジュールの直下の名前。
    fn lookup(
        &self,
        side: Side,
        module: &Module,
        name: &str,
        space: Space,
        seen: &mut Seen,
    ) -> Found {
        let key = (module.clone(), name.to_owned(), space);
        if !seen.active.insert(key.clone()) {
            return Found::Missing(name.to_owned());
        }
        seen.visits += 1;
        let found = if seen.visits > MAX_VISITS {
            Found::Unknown(Doubt::Unread)
        } else {
            self.lookup_places(side, module, name, space, seen)
        };
        seen.active.remove(&key);
        found
    }

    fn lookup_places(
        &self,
        side: Side,
        module: &Module,
        name: &str,
        space: Space,
        seen: &mut Seen,
    ) -> Found {
        let places = self.places(side, module);
        if places.is_empty() {
            return Found::Unknown(Doubt::Elsewhere);
        }
        let mut result = Found::Missing(name.to_owned());
        for place in places.iter() {
            let Some(file) = self.file(side, &place.file) else {
                continue;
            };
            let Some(names) = file.modules.get(&place.modules) else {
                continue;
            };
            let provider = Provider {
                names,
                module,
                place: Some(place),
                is_own: false,
            };
            match self.lookup_in(side, provider, name, space, seen) {
                Found::Missing(missing) => {
                    if file.may_hide(name) {
                        result = Found::Unknown(Doubt::Unread);
                    } else if missing != name {
                        result = Found::Missing(missing);
                    }
                }
                Found::Unknown(doubt) => result = Found::Unknown(doubt.passed_on()),
                found => return found,
            }
        }
        result
    }

    fn lookup_in(
        &self,
        side: Side,
        provider: Provider<'_>,
        name: &str,
        space: Space,
        seen: &mut Seen,
    ) -> Found {
        let Provider {
            names,
            module,
            place,
            is_own,
        } = provider;
        let mut items = names.items.get(name).into_iter().flatten();
        if let Some(item) = items.find(|item| space.accepts(item.space)) {
            let Some(place) = place else {
                return Found::Elsewhere;
            };
            return Found::Item(Target {
                place: place.clone(),
                name: name.to_owned(),
                attributes: item.attributes.clone(),
                module: module.clone(),
                content: item.content.clone(),
            });
        }
        if let Some(paths) = names.imports.get(name) {
            let mut result = Found::Missing(name.to_owned());
            for path in paths {
                match self.follow_path(side, module, path, space, seen) {
                    Found::Missing(missing) => {
                        let is_first = path.first() == Some(&missing) && path.len() > 1;
                        if is_first {
                            // `use serde::Serialize;` の `serde` は、外部のクレート。
                            return Found::Elsewhere;
                        }
                        result = Found::Missing(missing);
                    }
                    Found::Unknown(doubt) => return Found::Unknown(doubt.passed_on()),
                    found => return found,
                }
            }
            return result;
        }
        let mut unknown = None;
        for path in &names.globs {
            let found = match self.follow_path(side, module, path, Space::Type, seen) {
                Found::Module(module) => self.lookup(side, &module, name, space, seen),
                Found::Item(target) => match (&target.content, target.child()) {
                    (Content::Enum(variants), _) if variants.iter().any(|one| one == name) => {
                        Found::Elsewhere
                    }
                    (_, Some(module)) => self.lookup(side, &module, name, space, seen),
                    (Content::Unreadable, _) => Found::Unknown(Doubt::Elsewhere),
                    (Content::External, _) => {
                        unknown = unknown.max(Some(Doubt::Own));
                        continue;
                    }
                    _ => continue,
                },
                Found::Elsewhere => {
                    unknown = unknown.max(Some(Doubt::Own));
                    continue;
                }
                // `use anyhow::*;` の `anyhow` も、外部のクレート。
                Found::Missing(missing) if path.first() == Some(&missing) => {
                    unknown = unknown.max(Some(Doubt::Own));
                    continue;
                }
                Found::Missing(_) | Found::Member => continue,
                found @ Found::Unknown(_) => found,
            };
            match found {
                Found::Missing(_) => {}
                Found::Unknown(doubt) => unknown = unknown.max(Some(doubt.passed_on())),
                found => return found,
            }
        }
        // 変更前から同じマクロは、消した宣言と同じ名前を作らない (二重の宣言になる)。
        let is_same_macros = || {
            let old = place.filter(|_| side == Side::New);
            old.and_then(|place| {
                let file = self.file(Side::Old, &place.file)?;
                Some(file.modules.get(&place.modules)?.macros == names.macros)
            }) == Some(true)
        };
        if !names.macros.is_empty() && !is_same_macros() {
            let doubt = if is_own { Doubt::Own } else { Doubt::Elsewhere };
            unknown = unknown.max(Some(doubt));
        }
        match unknown {
            Some(doubt) => Found::Unknown(doubt),
            None => Found::Missing(name.to_owned()),
        }
    }

    /// 2 つの版で、`place` に書いた取り込みと、項目を作りうるマクロが同じか。
    pub(super) fn has_same_providers(&self, place: &Place, new: &Names) -> bool {
        let old = self.file(Side::Old, &place.file);
        old.as_ref()
            .and_then(|old| old.modules.get(&place.modules))
            .is_some_and(|old| {
                old.globs == new.globs && old.imports == new.imports && old.macros == new.macros
            })
    }

    /// 型の経路が指す型。別名の先まで辿る。
    pub(super) fn type_target(&self, side: Side, scope: Scope<'_>, path: &[String]) -> Found {
        let mut found = self.resolve(side, scope, path, Space::Type);
        for _ in 0..MAX_ALIASES {
            let Found::Item(target) = &found else {
                return found;
            };
            match &target.content {
                Content::Alias(Some(path)) => {
                    let mut seen = Seen::default();
                    found = self.follow_path(side, &target.module, path, Space::Type, &mut seen);
                }
                Content::Alias(None) => return Found::Unknown(Doubt::Elsewhere),
                _ => return found,
            }
        }
        Found::Unknown(Doubt::Unread)
    }
}

/// 名前を引く場所。
#[derive(Clone, Copy)]
struct Provider<'a> {
    names: &'a Names,
    module: &'a Module,
    /// `names` を書いた場所。ブロックなら `None`。
    place: Option<&'a Place>,
    /// 経路を書いたファイル自身の名前か。
    is_own: bool,
}

/// `mod name;` の読むファイル。
fn module_files(place: &Place, is_root: bool, name: &str, path: Option<&str>) -> Vec<String> {
    let folder = directory(&place.file);
    let file = place.file.rsplit('/').next().unwrap_or(&place.file);
    let stem = file.strip_suffix(".rs").unwrap_or(file);
    let is_folder_module = is_root || matches!(stem, "mod" | "lib" | "main");
    if let (Some(path), true) = (path, place.modules.is_empty()) {
        return normalize(&join(folder, path)).into_iter().collect();
    }
    let mut base = folder.to_owned();
    if !is_folder_module {
        base = join(&base, stem);
    }
    for module in &place.modules {
        base = join(&base, module);
    }
    match path {
        Some(path) => normalize(&join(&base, path)).into_iter().collect(),
        None => vec![
            join(&base, &format!("{name}.rs")),
            join(&base, &format!("{name}/mod.rs")),
        ],
    }
}

/// 直下のファイルが、どれもクレートの根になるフォルダか。
pub(super) fn is_target_folder(folder: &str) -> bool {
    matches!(
        folder.rsplit('/').next(),
        Some("bin" | "examples" | "tests" | "benches")
    )
}

pub(super) fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// `..` と `.` を解いたパス。木の外に出るなら `None`。
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// 何も取り込まなくても使える標準の名前と、組み込みの型。
fn is_prelude(name: &str) -> bool {
    matches!(
        name,
        "AsMut"
            | "AsRef"
            | "AsyncFn"
            | "AsyncFnMut"
            | "AsyncFnOnce"
            | "Box"
            | "Clone"
            | "Copy"
            | "Debug"
            | "Default"
            | "DoubleEndedIterator"
            | "Drop"
            | "Eq"
            | "Err"
            | "ExactSizeIterator"
            | "Extend"
            | "Fn"
            | "FnMut"
            | "FnOnce"
            | "From"
            | "FromIterator"
            | "Hash"
            | "Into"
            | "IntoIterator"
            | "Iterator"
            | "None"
            | "Ok"
            | "Option"
            | "Ord"
            | "PartialEq"
            | "PartialOrd"
            | "Result"
            | "Self"
            | "Send"
            | "Sized"
            | "Some"
            | "String"
            | "Sync"
            | "ToOwned"
            | "ToString"
            | "TryFrom"
            | "TryInto"
            | "Unpin"
            | "Vec"
            | "bool"
            | "char"
            | "drop"
            | "f32"
            | "f64"
            | "i128"
            | "i16"
            | "i32"
            | "i64"
            | "i8"
            | "isize"
            | "size_of"
            | "size_of_val"
            | "align_of"
            | "align_of_val"
            | "std"
            | "core"
            | "alloc"
            | "str"
            | "u128"
            | "u16"
            | "u32"
            | "u64"
            | "u8"
            | "usize"
    )
}
