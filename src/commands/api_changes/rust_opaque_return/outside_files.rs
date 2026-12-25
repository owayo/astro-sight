//! lib crate の module の木に無いファイルを、不透明な戻り値の比較から外す (Issue #684)。
//!
//! 木に無いファイル (`scripts/` に置いた単独のスクリプト、bin だけが使う module など) は、lib の型を変えない。
//! そのファイルの use 宣言は置いた module が分からないので package 全体の印を束縛名に持ち、取り込む名前が変わると
//! package 中の不透明な戻り値の関数が全て変化に入っていた。
//!
//! 版ごとに、lib 側 (木のファイル・置き場の分からないファイル・取り込みで残したファイル) の構成が lib に取り込み
//! 得るファイルだけを残す: `include!` の文字列のパスが名指すファイル、マクロの引数・属性の文字列 (書いたファイル
//! からと package root から。`$CARGO_MANIFEST_DIR` で始まれば package root から) が名指すファイルとディレクトリの
//! 中 (`automod::dir!` などはディレクトリの中のファイルを module にする)、`OUT_DIR` の生成物を取り込むなら
//! build script とその module が実行時やマクロで名指すファイルとディレクトリの中 (ディレクトリを列挙する build script では、package root
//! を指す `.`・`CARGO_MANIFEST_DIR`・`current_dir` は package の全て)。残したファイルの構成も同じように数える。
//! 取り込み得るファイルを決め切れない版では、今までどおり
//! 全てのファイルを比べる: lib の木をたどり切れないか全てを読めていない、取り込み先の決まらない `include` がある、
//! マクロの中に `mod <名前>;` がある (木に無いファイルを module にし得る)、`OUT_DIR` の取り込みで組み込みのマクロを
//! 隠し得る名前があるか build script を読めない。

mod build_output;

use super::*;
use crate::commands::api_changes::rust_dependencies::crates::{join_path, parent_dir};
use build_output::Binding;
use std::collections::HashMap;
use tree_sitter::Node;

/// `include!(concat!(env!("OUT_DIR"), ..))` の形で使う組み込みのマクロの名前。
const BUILTIN_MACROS: [&str; 3] = ["include", "concat", "env"];
/// 組み込みのマクロを置く crate (この経路の `include` などは組み込みのもの)。
const BUILTIN_CRATES: [&str; 2] = ["core", "std"];
/// 組み込みのマクロを隠さない crate (glob と `#[macro_use]` で取り込んでも、同じ名前のマクロを持たない)。
const STANDARD_CRATES: [&str; 3] = ["core", "std", "alloc"];
/// proc macro が package root に置き換える、マクロの引数の文字列の接頭辞 (`include_dir!` などの書き方)。
const MANIFEST_DIR_PREFIXES: [&str; 2] = ["$CARGO_MANIFEST_DIR", "${CARGO_MANIFEST_DIR}"];
/// package root を指す環境変数 (build script はこれらから package のファイルをたどれる)。
const PACKAGE_ROOT_VARIABLES: [&str; 2] = ["CARGO_MANIFEST_DIR", "CARGO_MANIFEST_PATH"];
/// ディレクトリの中を列挙する関数・型の名前 (std の `read_dir`、walkdir の `WalkDir`、ignore の `WalkBuilder`、glob の
/// `glob`・`glob_with`)。build script がこれらを使うときだけ、package root の参照が package の全てを名指す。
const ENUMERATING_NAMES: [&str; 5] = ["read_dir", "WalkDir", "WalkBuilder", "glob", "glob_with"];
/// glob の経路の先頭のうち、この crate の中を指すもの。
const LOCAL_ROOTS: [&str; 3] = ["crate", "self", "super"];
/// 名前を宣言する項目 (glob の経路の先頭が同じファイルの宣言かを確かめる)。
const NAMED_ITEMS: [&str; 10] = [
    "mod_item",
    "enum_item",
    "struct_item",
    "union_item",
    "trait_item",
    "type_item",
    "function_item",
    "const_item",
    "static_item",
    "macro_definition",
];

/// lib 側のファイルの、ほかのファイルを lib に取り込み得る構成 (Issue #684)。
#[derive(Clone, Default)]
pub(super) struct Sources {
    /// 組み込みの `include!` の文字列のパスの取り込み先 (dir 相対、小文字)。読んだファイルでなければ、中の構成が
    /// 分からないので決め切れない。
    included: BTreeSet<String>,
    /// マクロの引数と属性の文字列が、書いたファイルからの相対で名指すパス (dir 相対、小文字)。ファイルか、
    /// ディレクトリならその中のファイル。
    named: BTreeSet<String>,
    /// マクロの引数と属性の文字列 (`\` を `/` にそろえたもの。package root からの相対でも名指し得る。proc macro
    /// は package root から読むことが多い)。
    literals: BTreeSet<String>,
    /// マクロの引数か属性の文字列が package root そのもの (`$CARGO_MANIFEST_DIR`) を名指す。
    package_root: bool,
    /// 組み込みの `include!(concat!(env!("OUT_DIR"), ..))` (`..` の無いパス) がある。
    out_dir: bool,
    /// 取り込み先を決められない `include` がある (文字列でも `OUT_DIR` の形でもない引数、`.rs` でないか解けない
    /// パス、別名、core・std の外の経路の `include`、読めなかったファイル)。
    unresolved: bool,
    /// 組み込みの `include`・`concat`・`env` を隠し得る: 同じ名前の `macro_rules!`、core・std の外からの同じ名前の
    /// 取り込み、この crate の外の glob、core・std・alloc の外の `#[macro_use] extern crate`。
    shadowed: bool,
    /// マクロの中に `mod <名前>;` がある (`cfg_if!` などの中の module は木に無い)。
    modules: bool,
    /// std の derive とマクロを別のマクロに当て得る名前 (Issue #697): `macro_rules!` の名前と、core・std・alloc の外
    /// からの取り込みの束縛名。
    macro_names: BTreeSet<String>,
    /// どの名前のマクロも持ち込み得る構成がある (Issue #697): この crate の外の glob と、core・std・alloc の外の
    /// `#[macro_use] extern crate`。
    foreign_macros: bool,
}

impl Sources {
    /// 読めなかったファイルがある (中の構成が分からない)。
    pub(super) fn unresolve(&mut self) {
        self.unresolved = true;
    }

    /// `other` の構成を足す。
    pub(super) fn merge(&mut self, other: Self) {
        self.included.extend(other.included);
        self.named.extend(other.named);
        self.literals.extend(other.literals);
        self.package_root |= other.package_root;
        self.out_dir |= other.out_dir;
        self.unresolved |= other.unresolved;
        self.shadowed |= other.shadowed;
        self.modules |= other.modules;
        self.macro_names.extend(other.macro_names);
        self.foreign_macros |= other.foreign_macros;
    }

    /// std の derive かマクロの名前 `name` を、crate が別のマクロに当て得るか (Issue #697)。
    pub(super) fn macro_name(&self, name: &str) -> bool {
        self.macro_names.contains(name)
    }

    /// どの名前のマクロも持ち込み得る構成があるか (Issue #697)。
    pub(super) fn foreign_macros(&self) -> bool {
        self.foreign_macros
    }

    /// ファイル `path` の構文木 `root` の構成を足す。
    pub(super) fn scan(&mut self, root: Node<'_>, source: &[u8], path: &str) {
        // 同じファイルで宣言した名前と、glob の経路の先頭 (この crate の中の名前かを最後に確かめる)。
        let mut declared = BTreeSet::new();
        let mut globs = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            let kind = node.kind();
            if NAMED_ITEMS.contains(&kind)
                && let Some(name) = node.child_by_field_name("name")
            {
                declared.insert(name_of(name, source));
            }
            let walk = match kind {
                "macro_invocation" => {
                    let mut cursor = node.walk();
                    let argument = node
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "token_tree");
                    if let Some(argument) = argument {
                        match node
                            .child_by_field_name("macro")
                            .and_then(|name| include_name(name, source))
                        {
                            Some(true) => self.include(argument, source, path),
                            Some(false) => self.unresolved = true,
                            None => {}
                        }
                        self.tokens(argument, source, path);
                    }
                    Walk::Skip
                }
                "macro_definition" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        let name = name_of(name, source);
                        if BUILTIN_MACROS.contains(&name.as_str()) {
                            self.shadowed = true;
                            self.unresolved |= name == "include";
                        }
                        self.macro_names.insert(name);
                    }
                    let mut cursor = node.walk();
                    for rule in node.named_children(&mut cursor) {
                        if let Some(body) = rule.child_by_field_name("right") {
                            self.tokens(body, source, path);
                        }
                    }
                    Walk::Skip
                }
                // 属性の引数のトークンと、値の文字列 (`#[doc = include_str!(..)]` などの値の式の中のマクロは
                // 降りて見る)。
                "attribute" => {
                    if let Some(arguments) = node.child_by_field_name("arguments") {
                        self.tokens(arguments, source, path);
                    }
                    if let Some(value) = node.child_by_field_name("value").filter(|value| {
                        matches!(value.kind(), "string_literal" | "raw_string_literal")
                    }) {
                        self.literal(value, source, path);
                    }
                    Walk::Descend
                }
                "use_declaration" => {
                    if let Some(argument) = node.child_by_field_name("argument") {
                        self.use_tree(argument, None, source, &mut declared, &mut globs);
                    }
                    Walk::Skip
                }
                "extern_crate_declaration" => {
                    let name = node
                        .child_by_field_name("name")
                        .map(|name| name_of(name, source));
                    if macro_use(node, source)
                        && !name.is_some_and(|name| STANDARD_CRATES.contains(&name.as_str()))
                    {
                        self.shadowed = true;
                        self.foreign_macros = true;
                    }
                    Walk::Skip
                }
                _ => Walk::Descend,
            };
            ControlFlow::Continue(walk)
        });
        if globs.iter().any(|root| {
            !(LOCAL_ROOTS.contains(&root.as_str())
                || STANDARD_CRATES.contains(&root.as_str())
                || declared.contains(root))
        }) {
            self.shadowed = true;
            self.foreign_macros = true;
        }
    }

    /// トークンの木 `tree` (`token_tree`・`token_repetition`) の中の、`include` の呼び出しと `mod <名前>;` と
    /// 文字列を確かめる (マクロの引数と本体の中の呼び出しは構文木にならない)。
    fn tokens(&mut self, tree: Node<'_>, source: &[u8], path: &str) {
        let mut cursor = tree.walk();
        let tokens: Vec<_> = tree.children(&mut cursor).collect();
        for (index, token) in tokens.iter().enumerate() {
            let next = |offset: usize| tokens.get(index + offset).map(Node::kind);
            match token.kind() {
                "token_tree" | "token_repetition" => self.tokens(*token, source, path),
                "string_literal" | "raw_string_literal" => self.literal(*token, source, path),
                "mod"
                    if matches!(next(1), Some("identifier" | "metavariable"))
                        && next(2) == Some(";") =>
                {
                    self.modules = true;
                }
                "identifier" if name_of(*token, source) == "include" => {
                    match tokens.get(index + 2) {
                        Some(argument)
                            if next(1) == Some("!")
                                && argument.kind() == "token_tree"
                                && builtin_position(&tokens, index, source) =>
                        {
                            self.include(*argument, source, path);
                        }
                        // 呼び出しでない `include` (別のマクロに名前を渡す) と、ほかの経路の `include`。
                        _ => self.unresolved = true,
                    }
                }
                _ => {}
            }
        }
    }

    /// 組み込みの `include!` の引数 `argument` (トークンの木) の取り込み先を確かめる。
    fn include(&mut self, argument: Node<'_>, source: &[u8], path: &str) {
        let tokens = inner_tokens(argument);
        if let [literal] = tokens.as_slice()
            && matches!(literal.kind(), "string_literal" | "raw_string_literal")
        {
            match super::string_value(*literal, source)
                .filter(|value| value.to_ascii_lowercase().ends_with(".rs"))
                .and_then(|value| join_path(parent_dir(path), &value))
            {
                Some(target) => {
                    self.included.insert(target.to_lowercase());
                }
                None => self.unresolved = true,
            }
        } else if out_dir_path(&tokens, source)
            .is_some_and(|value| !value.split(['/', '\\']).any(|segment| segment == ".."))
        {
            self.out_dir = true;
        } else {
            self.unresolved = true;
        }
    }

    /// マクロの引数か属性の文字列 `literal` が名指し得るパス (ファイルか、ディレクトリならその中のファイル) を
    /// 覚える。書いたファイルのディレクトリと package root そのもの (空・`.`) は名指しとしない (書式の文字列に
    /// 多い)。`$CARGO_MANIFEST_DIR` で始まるパスは package root から名指し、それだけなら package root を名指す。
    /// つなげないパス (絶対パス・リポジトリの外・`concat!(env!("OUT_DIR"), "/x.rs")` の後半など) は
    /// リポジトリのファイルを名指さない。値を解けなければ決め切れない。
    fn literal(&mut self, literal: Node<'_>, source: &[u8], path: &str) {
        let Some(value) = super::string_value(literal, source) else {
            self.unresolved = true;
            return;
        };
        let value = value.replace('\\', "/");
        if let Some(rest) = MANIFEST_DIR_PREFIXES.iter().find_map(|prefix| {
            value
                .strip_prefix(prefix)
                .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        }) {
            let relative = rest.trim_start_matches('/').trim_end_matches('/');
            let relative = relative.trim_start_matches("./");
            if relative.is_empty() || relative == "." {
                self.package_root = true;
            } else {
                self.literals.insert(relative.to_owned());
            }
            return;
        }
        let relative = value.trim_start_matches("./").trim_end_matches('/');
        if relative.is_empty() || relative == "." {
            return;
        }
        if let Some(target) = join_path(parent_dir(path), relative) {
            self.named.insert(target.to_lowercase());
        }
        self.literals.insert(relative.to_owned());
    }

    /// use の木 `node` の束縛を確かめる。`root` は外側から引き継いだ経路の先頭。束縛名を `declared` に、glob の
    /// 経路の先頭を `globs` に足す。
    fn use_tree(
        &mut self,
        node: Node<'_>,
        root: Option<String>,
        source: &[u8],
        declared: &mut BTreeSet<String>,
        globs: &mut Vec<String>,
    ) {
        match node.kind() {
            "scoped_use_list" => {
                let root = root.or_else(|| {
                    node.child_by_field_name("path")
                        .and_then(|path| first_segment(path, source))
                });
                if let Some(list) = node.child_by_field_name("list") {
                    self.use_tree(list, root, source, declared, globs);
                }
            }
            "use_list" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.use_tree(child, root.clone(), source, declared, globs);
                }
            }
            "use_wildcard" => {
                let mut cursor = node.walk();
                let path = node.named_children(&mut cursor).next();
                let root = root.or_else(|| path.and_then(|path| first_segment(path, source)));
                globs.push(root.unwrap_or_default());
            }
            "use_as_clause" => {
                let path = node.child_by_field_name("path");
                let alias = node
                    .child_by_field_name("alias")
                    .map(|alias| name_of(alias, source));
                let original = path.and_then(|path| last_segment(path, source));
                let root = root.or_else(|| path.and_then(|path| first_segment(path, source)));
                self.binding(alias, original, root, declared);
            }
            _ => {
                let original = last_segment(node, source);
                let root = root.or_else(|| first_segment(node, source));
                self.binding(original.clone(), original, root, declared);
            }
        }
    }

    /// 経路の先頭 `root`、元の名前 `original` の取り込みが、名前 `bound` を束縛する。組み込みのマクロと同じ名前を
    /// core・std の外から取り込めば隠し得る。`include` の別名は、ほかの名前で取り込みを呼べる。
    fn binding(
        &mut self,
        bound: Option<String>,
        original: Option<String>,
        root: Option<String>,
        declared: &mut BTreeSet<String>,
    ) {
        let builtin = root
            .as_deref()
            .is_some_and(|root| BUILTIN_CRATES.contains(&root));
        if let Some(bound) = &bound {
            if BUILTIN_MACROS.contains(&bound.as_str()) && !builtin {
                self.shadowed = true;
                self.unresolved |= bound == "include";
            }
            if !root
                .as_deref()
                .is_some_and(|root| STANDARD_CRATES.contains(&root))
            {
                self.macro_names.insert(bound.clone());
            }
            declared.insert(bound.clone());
        }
        if original.as_deref() == Some("include") && bound.as_deref() != Some("include") {
            self.unresolved = true;
        }
    }

    /// lib 側の構成が名指すパス (dir 相対、小文字。ディレクトリならその中のファイルも)。`included` は文字列の
    /// パスで読み得るファイル ([`Snapshot::included`])、`package` は package のディレクトリ。
    fn names(&self, included: &BTreeSet<String>, package: &str) -> BTreeSet<String> {
        included
            .iter()
            .chain(&self.included)
            .chain(&self.named)
            .cloned()
            .chain(
                self.literals
                    .iter()
                    .filter_map(|literal| join_path(package, literal))
                    .map(|path| path.to_lowercase()),
            )
            .collect()
    }
}

/// 版の lib crate の木に無いファイル (Issue #684)。
pub(super) struct Outside {
    pub(super) path: String,
    /// 宣言 (読めなければ None)。
    pub(super) snapshot: Option<Snapshot>,
}

/// 版 `version` (package のディレクトリ `package`) の比べる宣言 `snapshot` に、lib crate の木に無いファイル
/// `outside` のうち lib 側から取り込み得るものを足す。取り込み得るファイルを決め切れなければ、全てを足す
/// (今までどおり)。足したファイルのうち読めなかったもののパスを返す。
pub(super) fn settle(
    snapshot: &mut Snapshot,
    outside: Vec<Outside>,
    version: Option<&CrateVersion<'_>>,
    package: &str,
) -> Vec<String> {
    let mut failed = Vec::new();
    let mut pending = outside;
    // build script が名指すパス (`OUT_DIR` の取り込みがあるときに 1 度だけ読む)。
    let mut scripted: Option<Option<BTreeSet<String>>> = None;
    let mut script = |snapshot: &Snapshot| {
        snapshot.sources.out_dir.then(|| {
            scripted
                .get_or_insert_with(|| version.and_then(|version| build_paths(version, package)))
                .clone()
        })
    };
    while !pending.is_empty() {
        let named = snapshot.sources.names(&snapshot.included, package);
        let whole = snapshot.sources.package_root;
        let built = script(snapshot);
        let (kept, rest): (Vec<_>, Vec<_>) = pending.into_iter().partition(|file| {
            let path = file.path.to_lowercase();
            whole
                || names(&named, &path)
                || built
                    .as_ref()
                    .is_some_and(|paths| paths.as_ref().is_some_and(|paths| covers(paths, &path)))
        });
        pending = rest;
        if kept.is_empty() {
            break;
        }
        for file in kept {
            absorb(snapshot, file, &mut failed);
        }
    }
    if pending.is_empty() {
        return failed;
    }
    let read: BTreeSet<String> = snapshot
        .added
        .iter()
        .map(|path| path.to_lowercase())
        .collect();
    let sources = &snapshot.sources;
    let drops = version.is_some_and(|version| snapshot.read_library(Some(version.placements())))
        && !sources.unresolved
        && !sources.modules
        && sources.included.iter().all(|target| read.contains(target))
        && (!sources.out_dir || (!sources.shadowed && matches!(script(snapshot), Some(Some(_)))));
    if !drops {
        for file in pending {
            absorb(snapshot, file, &mut failed);
        }
    }
    failed
}

/// パス `path` (小文字) か、その祖先のディレクトリ (repository の root を除く) を `named` が名指すか。
fn names(named: &BTreeSet<String>, path: &str) -> bool {
    let mut current = path;
    loop {
        if named.contains(current) {
            return true;
        }
        match current.rsplit_once('/') {
            Some((parent, _)) => current = parent,
            None => return false,
        }
    }
}

/// 木に無いファイル `file` を比べる宣言に足す。読めなかったファイルは、中の構成が分からない。
fn absorb(snapshot: &mut Snapshot, file: Outside, failed: &mut Vec<String>) {
    match file.snapshot {
        Some(other) => snapshot.absorb(other),
        None => {
            snapshot.sources.unresolve();
            failed.push(file.path);
        }
    }
}

/// パス `path` (小文字) が、build script が名指すパス `paths` か、その中か (空は repository の全て)。
fn covers(paths: &BTreeSet<String>, path: &str) -> bool {
    paths.iter().any(|named| {
        named.is_empty()
            || path == named
            || path
                .strip_prefix(named.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// 版 `version` の package `package` の build script とその module が入力に使い得るパス (dir 相対、小文字)。生成物
/// (`OUT_DIR`) は build script が書くので、build script が名指すファイルとディレクトリの中を、生成物が取り込み得る
/// (追跡中のファイルを写す・絶対パスで取り込むコードを書く)。package root の参照 (`.` の文字列、package root を
/// 指す環境変数の名前、作業ディレクトリ `current_dir`。build script は package root で動く) は、build script が
/// ディレクトリの中を列挙する ([`ENUMERATING_NAMES`]) ときだけ package の全てを名指す。列挙しなければ、root に
/// つなぐ文字列 (`manifest.join("data/table.txt")` など) が名指すファイルだけを読める。空と `/` だけの文字列は、
/// それだけではどこも名指さない (書き込む中身などに多い)。build script を決められないか読めなければ None。
fn build_paths(version: &CrateVersion<'_>, package: &str) -> Option<BTreeSet<String>> {
    let in_package = |name: &str| {
        if package.is_empty() {
            name.to_owned()
        } else {
            format!("{package}/{name}")
        }
    };
    let manifest_path = in_package("Cargo.toml");
    let manifest = version.read(&manifest_path)?;
    let manifest = toml::from_str::<toml::Value>(std::str::from_utf8(&manifest).ok()?).ok()?;
    let script = match manifest.get("package").and_then(|table| table.get("build")) {
        None | Some(toml::Value::Boolean(true)) => "build.rs".to_owned(),
        Some(toml::Value::String(script)) => script.clone(),
        // build script が無い (`OUT_DIR` を決められない) か、読めない指定。
        Some(_) => return None,
    };
    let script = join_path(package, &script)?;
    // 生成器自身を変えた差分は、数表の配列長などを経て lib の型に届き得る。
    let files = version.unchanged_target_files(&manifest_path, script)?;
    let mut inputs = BuildInputs::default();
    for path in files {
        let source = version.read(&path)?;
        let tree = parser::parse_source(&source, crate::language::LangId::Rust).ok()?;
        inputs.scan(tree.root_node(), &source, &path, package)?;
    }
    if inputs.rooted && inputs.enumerates {
        inputs.paths.insert(package.to_lowercase());
    }
    if inputs.has_module_paths {
        // 外部の生成器や追い切れない入力を持つとき、生成物には任意のファイルが入り得る。
        let has_deps = |table: &toml::Value| {
            ["build-dependencies", "build_dependencies"]
                .iter()
                .any(|key| table.get(*key).is_some())
        };
        if has_deps(&manifest)
            || manifest
                .get("target")
                .and_then(toml::Value::as_table)
                .is_some_and(|targets| targets.values().any(has_deps))
            || inputs.opaque
            || !inputs.calls.is_subset(&inputs.functions)
            || !inputs.scope_roots.is_subset(&inputs.modules)
            || !inputs.needed_numbers.is_disjoint(&inputs.non_numbers)
        {
            return None;
        }
    }
    Some(inputs.paths)
}

#[derive(Default)]
struct BuildInputs {
    paths: BTreeSet<String>,
    // 単独の #[path] を入力のリテラルから除いた版だけ、生成器を閉じて確認する。
    has_module_paths: bool,
    functions: HashSet<String>,
    modules: HashSet<String>,
    scope_roots: HashSet<String>,
    non_numbers: HashSet<String>,
    needed_numbers: HashSet<String>,
    calls: HashSet<String>,
    rooted: bool,
    enumerates: bool,
    opaque: bool,
}

impl BuildInputs {
    fn scan(&mut self, root: Node<'_>, source: &[u8], path: &str, package: &str) -> Option<()> {
        if root.has_error() {
            return None;
        }
        let module_literals = module_path_literals(root, source);
        self.has_module_paths |= !module_literals.is_empty();
        let mut text_bindings = HashMap::new();
        let scan = walk_preorder(root, Children::Named, |node, _| {
            match node.kind() {
                "function_item" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        let name = name_of(name, source);
                        if !build_output::returns_numbers(node, source) {
                            self.non_numbers.insert(name.clone());
                        }
                        self.functions.insert(name);
                    }
                }
                "mod_item" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        self.modules.insert(name_of(name, source));
                    }
                }
                "use_declaration" => {
                    self.opaque |= !node
                        .child_by_field_name("argument")
                        .is_some_and(|argument| {
                            let text = name_of(argument, source);
                            let words: Vec<_> = text
                                .split(|c: char| c != '_' && !c.is_alphanumeric())
                                .filter(|s| !s.is_empty())
                                .collect();
                            matches!(words.first().copied(), Some("crate" | "self" | "super"))
                                || (words.first() == Some(&"std")
                                    && words.iter().all(|word| {
                                        matches!(
                                            *word,
                                            "std" | "fs" | "env" | "path" | "Path" | "PathBuf"
                                        )
                                    }))
                        });
                }
                "block" => {
                    let mut previous = None;
                    let mut cursor = node.walk();
                    for statement in node.named_children(&mut cursor) {
                        let next = build_output::binding(
                            statement,
                            source,
                            previous.as_ref(),
                            &mut self.needed_numbers,
                        );
                        if let Some(binding) = previous.take() {
                            text_bindings.insert(statement.start_byte(), binding);
                        }
                        previous = next;
                    }
                }
                "call_expression" => self.call(node, source, &text_bindings),
                // 関数値を別の名前で呼べる場合は、呼び出しの名前から入力を決めない。
                "let_declaration"
                    if node.child_by_field_name("value").is_some_and(|value| {
                        matches!(
                            value.kind(),
                            "identifier"
                                | "scoped_identifier"
                                | "closure_expression"
                                | "reference_expression"
                        )
                    }) =>
                {
                    self.opaque = true
                }
                "macro_invocation" => {
                    let name = node
                        .child_by_field_name("macro")
                        .and_then(|name| last_segment(name, source));
                    match name.as_deref() {
                        Some(name @ ("format" | "vec")) => {
                            // マクロの引数の呼び出しは call_expression にならない。
                            let mut cursor = node.walk();
                            let args = node
                                .named_children(&mut cursor)
                                .find(|n| n.kind() == "token_tree");
                            self.opaque |= !args
                                .is_some_and(|args| simple_build_arguments(name, args, source));
                        }
                        _ => self.opaque = true,
                    }
                }
                "macro_definition"
                | "foreign_mod_item"
                | "extern_crate_declaration"
                | "use_as_clause"
                | "use_wildcard"
                | "unsafe_block"
                | "impl_item"
                | "trait_item"
                | "type_item"
                | "enum_item"
                | "struct_item"
                | "union_item"
                | "closure_expression"
                | "char_literal"
                | "type_cast_expression"
                | "function_type"
                | "assignment_expression" => self.opaque = true,
                _ => {}
            }
            if matches!(node.kind(), "identifier" | "type_identifier") {
                let name = name_of(node, source);
                self.rooted |= name == "current_dir";
                self.enumerates |= ENUMERATING_NAMES.contains(&name.as_str());
                // include! の先で宣言する module は build script の木に載らない。
                if name == "include" {
                    return ControlFlow::Break(());
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            if node.kind() == "token_tree" {
                let mut cursor = node.walk();
                if node
                    .children(&mut cursor)
                    .any(|child| child.kind() == "mod")
                {
                    return ControlFlow::Break(());
                }
            }
            if !matches!(node.kind(), "string_literal" | "raw_string_literal") {
                return ControlFlow::Continue(Walk::Descend);
            }
            let Some(value) = super::string_value(node, source) else {
                return ControlFlow::Break(());
            };
            let value = value.replace('\\', "/");
            let relative = value.trim_start_matches("./").trim_matches('/');
            if module_literals.contains(&node.id()) {
                return ControlFlow::Continue(Walk::Skip);
            }
            // 生成する Rust 自体に module やマクロを書き込む場合は、さらに別の入力を開き得る。
            self.opaque |= value.contains(['!', '#'])
                || value
                    .split(|c: char| c != '_' && !c.is_alphanumeric())
                    .any(|word| word == "mod");
            if PACKAGE_ROOT_VARIABLES.contains(&value.as_str())
                || relative == "."
                || (relative.is_empty() && value.contains('.'))
            {
                self.rooted = true;
            } else if !relative.is_empty() {
                // ファイル操作は package root、include_str! などは呼び出し元が基準になる。
                for dir in [package, parent_dir(path)] {
                    if let Some(target) = join_path(dir, relative) {
                        self.paths.insert(target.to_lowercase());
                    }
                }
            }
            ControlFlow::Continue(Walk::Skip)
        });
        scan.is_continue().then_some(())
    }

    fn call(&mut self, node: Node<'_>, source: &[u8], bindings: &HashMap<usize, Binding>) {
        let Some(function) = node.child_by_field_name("function") else {
            self.opaque = true;
            return;
        };
        if function.kind() == "field_expression" {
            self.opaque |= !function.child_by_field_name("field").is_some_and(|field| {
                matches!(name_of(field, source).as_str(), "join" | "len" | "unwrap")
            });
            return;
        }
        let path: String = name_of(function, source).split_whitespace().collect();
        let path = path.trim_start_matches("::");
        match path {
            "env::var" | "env::var_os" | "std::env::var" | "std::env::var_os" => {
                let value = node
                    .child_by_field_name("arguments")
                    .and_then(|args| args.named_child(0))
                    .filter(|arg| matches!(arg.kind(), "string_literal" | "raw_string_literal"))
                    .and_then(|arg| super::string_value(arg, source));
                self.opaque |= value.as_deref() != Some("OUT_DIR");
            }
            "fs::write" | "std::fs::write" => {
                let data = node
                    .child_by_field_name("arguments")
                    .and_then(|args| args.named_child(1));
                let previous = bindings.get(&node.start_byte());
                self.opaque |= !data.is_some_and(|data| {
                    build_output::is_data(data, source, previous, &mut self.needed_numbers)
                        || (data.kind() == "identifier"
                            && matches!(previous, Some(Binding::Text(name)) if *name == name_of(data, source)))
                });
            }
            "Path::new" | "std::path::Path::new" | "PathBuf::from" | "std::path::PathBuf::from" => {
            }
            _ => {
                // 標準ライブラリの呼び出しを同名のローカル関数に当てない。
                if matches!(function.kind(), "identifier" | "scoped_identifier")
                    && let Some(name) = last_segment(function, source)
                {
                    if let Some((first, _)) = path.split_once("::")
                        && !LOCAL_ROOTS.contains(&first)
                    {
                        if STANDARD_CRATES.contains(&first)
                            || matches!(first, "fs" | "env" | "Path" | "PathBuf")
                        {
                            self.opaque = true;
                        }
                        self.scope_roots.insert(first.to_owned());
                    }
                    self.calls.insert(name);
                } else {
                    self.opaque = true;
                }
            }
        }
    }
}

/// 数表の format! は、長さの十進数と Debug 表示だけを補間する。任意の文字列を Rust の字句として
/// 埋め込める書式や、トークンの中で評価される不明な呼び出しがあれば、生成物の入力を決めない。
fn simple_build_arguments(name: &str, tree: Node<'_>, source: &[u8]) -> bool {
    let tokens = inner_tokens(tree);
    let mut args = tokens.split(|token| token.kind() == ",");
    if name == "vec" {
        return args.all(
            |arg| matches!(arg, [item] if matches!(item.kind(), "identifier" | "integer_literal")),
        );
    }
    let Some([literal]) = args.next() else {
        return false;
    };
    if !matches!(literal.kind(), "string_literal" | "raw_string_literal") {
        return false;
    }
    let Some(format) = super::string_value(*literal, source) else {
        return false;
    };
    let mut rest = format.as_str();
    while let Some((prefix, tail)) = rest.split_once('{') {
        let Some((specifier, tail)) = tail.split_once('}') else {
            return false;
        };
        if prefix.contains('}') {
            return false;
        }
        match (specifier, args.next()) {
            (":?", Some([value])) if matches!(value.kind(), "identifier" | "integer_literal") => {}
            ("", Some([binding, dot, method, call]))
                if binding.kind() == "identifier"
                    && dot.kind() == "."
                    && method.kind() == "identifier"
                    && name_of(*method, source) == "len"
                    && call.kind() == "token_tree"
                    && inner_tokens(*call).is_empty() => {}
            _ => return false,
        }
        rest = tail;
    }
    !rest.contains('}') && args.next().is_none()
}

/// ファイル直下の外部 module に単独で付いた `#[path = "…"]` の文字列。他の属性が module を書き換え得る場合は残す。
fn module_path_literals(root: Node<'_>, source: &[u8]) -> HashSet<usize> {
    let mut literals = HashSet::new();
    let mut attributes = Vec::new();
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        match item.kind() {
            "line_comment" | "block_comment" => continue,
            "attribute_item" => {
                attributes.push(item);
                continue;
            }
            "mod_item" if item.child_by_field_name("body").is_none() => {
                if let [outer] = attributes.as_slice()
                    && let Some(attribute) = outer.named_child(0)
                    && let Some(name) = attribute.named_child(0)
                    && name.kind() == "identifier"
                    && name_of(name, source) == "path"
                    && let Some(value) = attribute.child_by_field_name("value")
                {
                    literals.insert(value.id());
                }
            }
            _ => {}
        }
        attributes.clear();
    }
    literals
}

/// 識別子 `node` の名前 (`r#` を外す)。
fn name_of(node: Node<'_>, source: &[u8]) -> String {
    node.utf8_text(source)
        .map(|text| {
            crate::language::normalize_identifier(crate::language::LangId::Rust, text).into_owned()
        })
        .unwrap_or_default()
}

/// マクロの名前 `name` (`macro_invocation` の `macro`) が `include` なら、組み込みのもの (経路が無いか、core・std
/// (先頭の `::` も可) の直下) か。`include` でなければ None。
fn include_name(name: Node<'_>, source: &[u8]) -> Option<bool> {
    let text: String = name.utf8_text(source).ok()?.split_whitespace().collect();
    let segments: Vec<String> = text
        .trim_start_matches("::")
        .split("::")
        .map(|segment| {
            crate::language::normalize_identifier(crate::language::LangId::Rust, segment)
                .into_owned()
        })
        .collect();
    match segments.as_slice() {
        [.., last] if last != "include" => None,
        [_] => Some(true),
        [root, _] => Some(BUILTIN_CRATES.contains(&root.as_str())),
        _ => Some(false),
    }
}

/// Cargo の OUT_DIR に生成される Rust ソースを取り込む項目マクロか。
pub(super) fn includes_build_output(call: Node<'_>, source: &[u8]) -> bool {
    if call
        .child_by_field_name("macro")
        .and_then(|name| include_name(name, source))
        != Some(true)
    {
        return false;
    }
    let mut cursor = call.walk();
    call.named_children(&mut cursor)
        .find(|child| child.kind() == "token_tree")
        .is_some_and(|argument| out_dir_path(&inner_tokens(argument), source).is_some())
}

/// トークンの並び `tokens` の `index` の名前が、経路の無い名前か、core・std (先頭の `::` も可) の直下の名前か。
fn builtin_position(tokens: &[Node<'_>], index: usize, source: &[u8]) -> bool {
    let kind = |offset: usize| index.checked_sub(offset).map(|at| tokens[at].kind());
    if kind(1) != Some("::") {
        return true;
    }
    let standard = kind(2) == Some("identifier")
        && BUILTIN_CRATES.contains(&name_of(tokens[index - 2], source).as_str());
    standard
        && (kind(3) != Some("::")
            || !matches!(
                kind(4),
                Some("identifier" | "self" | "super" | "crate" | "metavariable")
            ))
}

/// トークンの木 `tree` の中のトークン (区切りの括弧と、末尾の `,` を除く)。
fn inner_tokens(tree: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = tree.walk();
    let mut tokens: Vec<_> = tree.children(&mut cursor).collect();
    if tokens.len() >= 2 {
        tokens.pop();
        tokens.remove(0);
    }
    if tokens.last().is_some_and(|token| token.kind() == ",") {
        tokens.pop();
    }
    tokens
}

/// トークンの並び `tokens` が組み込みのマクロ `name` の呼び出し (`name!(..)`・`core::name!(..)`・
/// `::std::name!(..)`) だけなら、その引数のトークン。
fn builtin_call<'t>(tokens: &[Node<'t>], name: &str, source: &[u8]) -> Option<Vec<Node<'t>>> {
    let (argument, rest) = tokens.split_last()?;
    let (bang, path) = rest.split_last()?;
    if argument.kind() != "token_tree" || bang.kind() != "!" {
        return None;
    }
    let is = |token: &Node<'_>, names: &[&str]| {
        token.kind() == "identifier" && names.contains(&name_of(*token, source).as_str())
    };
    let qualified = |path: &[Node<'_>]| {
        matches!(path, [root, separator, last]
            if is(root, &BUILTIN_CRATES) && separator.kind() == "::" && is(last, &[name]))
    };
    let matched = match path {
        [last] => is(last, &[name]),
        [leading, rest @ ..] if leading.kind() == "::" => qualified(rest),
        _ => qualified(path),
    };
    matched.then(|| inner_tokens(*argument))
}

/// `include!` の引数のトークン `tokens` が `concat!(env!("OUT_DIR"), "<文字列>", ..)` (組み込みのマクロ、
/// `env!` の 2 つめの引数の文字列も可) なら、`OUT_DIR` の後のパス (文字列をつないだもの)。
fn out_dir_path(tokens: &[Node<'_>], source: &[u8]) -> Option<String> {
    let arguments = builtin_call(tokens, "concat", source)?;
    let split = arguments.iter().position(|token| token.kind() == ",")?;
    let variable = builtin_call(&arguments[..split], "env", source)?;
    let string = |token: &Node<'_>| {
        matches!(token.kind(), "string_literal" | "raw_string_literal")
            .then(|| super::string_value(*token, source))
            .flatten()
    };
    match variable.as_slice() {
        [name] | [name, _, _] if string(name).as_deref() == Some("OUT_DIR") => {}
        _ => return None,
    }
    if let [_, separator, message] = variable.as_slice()
        && (separator.kind() != "," || string(message).is_none())
    {
        return None;
    }
    let mut value = String::new();
    for pair in arguments[split..].chunks(2) {
        let [separator, literal] = pair else {
            return None;
        };
        if separator.kind() != "," {
            return None;
        }
        value.push_str(&string(literal)?);
    }
    Some(value)
}

/// 経路 `node` (`identifier`・`scoped_identifier` など) の先頭の名前 (先頭の `::` の後の名前も)。
fn first_segment(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "scoped_identifier" => match node.child_by_field_name("path") {
            Some(path) => first_segment(path, source),
            None => node
                .child_by_field_name("name")
                .map(|name| name_of(name, source)),
        },
        "identifier" | "crate" | "self" | "super" | "metavariable" => Some(name_of(node, source)),
        _ => None,
    }
}

/// 経路 `node` の最後の名前。
fn last_segment(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "scoped_identifier" => node
            .child_by_field_name("name")
            .map(|name| name_of(name, source)),
        "identifier" | "crate" | "self" | "super" | "metavariable" => Some(name_of(node, source)),
        _ => None,
    }
}

/// `extern crate` の宣言 `node` に `#[macro_use]` が付くか。
fn macro_use(node: Node<'_>, source: &[u8]) -> bool {
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => {
                let mut cursor = sibling.walk();
                let named = sibling
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "attribute")
                    .and_then(|attribute| {
                        let mut cursor = attribute.walk();
                        attribute.named_children(&mut cursor).next()
                    })
                    .is_some_and(|path| name_of(path, source) == "macro_use");
                if named {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => return false,
        }
        previous = sibling.prev_sibling();
    }
    false
}
