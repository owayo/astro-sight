//! 変更した宣言を、別のファイルのどこから指せるか。
//!
//! API の差分と dead-code は「公開 API か」(`symbols::is_symbol_exported`) で対象を決める。影響先を探す
//! 範囲はそれより広い。公開 API でなくても、同じパッケージ・同じモジュール・継承したクラスから見える
//! 宣言なら、引数を変えると別のファイルの呼び出しが壊れる。見える範囲の外の同名の参照は、言語の規則で
//! 確かめられるときだけ外す。

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use tree_sitter::{Node, Point};

use crate::engine::callable_contract::{Side, bound_function};
use crate::engine::go_scope::{self, GoFile, GoName};
use crate::engine::optional_params::ExtendedFunctions;
use crate::engine::own_bindings::{ChangedFunction, ChangedFunctions};
use crate::engine::python_signature::normalize_signature_range;
use crate::engine::symbols;
use crate::engine::symbols::js_module_exports::ModuleExports;
use crate::language::LangId;
use crate::models::symbol::{Symbol, SymbolKind};

use super::declaration::{DeclarationChangeInput, LazyOldSide};
use super::removed::{Moved, Relation, swift_names_inside_the_module};
use super::swift_targets::{self, ReadTargets};
use super::{c_includes, ci_key, descendant_for_range};

mod js_calls;

/// JavaScript・TypeScript のファイルが、宣言とは別の文で公開するもの。初めて要るときに 1 度だけ読む。
#[derive(Default)]
pub(super) struct Published<'t>(OnceCell<ModuleExports<'t>>);

impl<'t> Published<'t> {
    /// 関数かメソッドの `symbol` を公開しているか。ほかの値は、変えても使う側が壊れるかを決められないので含めない。
    fn contains(&self, root: Node<'t>, source: &[u8], lang_id: LangId, symbol: &Symbol) -> bool {
        let Some(node) = descendant_for_range(root, symbol.identity_range()) else {
            return false;
        };
        let is_callable = matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
            || bound_function(node, lang_id).is_some();
        let exports = || self.0.get_or_init(|| ModuleExports::collect(root, source));
        is_callable && exports().publishes(node, source)
    }
}

/// クラスのメソッドか。`{ convert(value) {} }` のメソッドは、公開名からたどれる。
pub(super) fn is_js_class_member(root: Node<'_>, symbol: &Symbol) -> bool {
    symbol.kind == SymbolKind::Method
        && descendant_for_range(root, &symbol.range)
            .and_then(|method| method.parent())
            .is_some_and(|parent| parent.kind() == "class_body")
}

/// 宣言の見える範囲。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Visibility {
    /// 公開 API (`symbols::is_symbol_exported`)。
    Public,
    /// 公開 API ではないが、別のファイルから見える。
    NonPublic,
    /// 同じファイルの中だけ。
    File,
}

pub(super) fn visibility<'t>(
    root: Node<'t>,
    source: &[u8],
    lang_id: LangId,
    symbol: &Symbol,
    published: &Published<'t>,
) -> Visibility {
    if symbols::is_symbol_exported(root, source, lang_id, symbol.identity_range()) {
        return Visibility::Public;
    }
    let visible = match lang_id {
        // 同じパッケージのほかのファイルから指せる。範囲は `GoReach` が絞る。
        LangId::Go => true,
        LangId::Swift => swift_is_visible(root, source, symbol),
        LangId::Python => python_is_visible(root, symbol),
        LangId::Php => php_is_visible(root, source, symbol),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            published.contains(root, source, lang_id, symbol)
        }
        // 別のファイルから見える宣言は、どれも公開になる (C / C++ の `static` は `Reach` が絞る)。
        // Rust の非公開の宣言は、モジュールの配置の証明で別に探す。
        LangId::C
        | LangId::Cpp
        | LangId::Rust
        | LangId::Java
        | LangId::Kotlin
        | LangId::CSharp
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => false,
    };
    if visible {
        Visibility::NonPublic
    } else {
        Visibility::File
    }
}

/// Swift: `private`・`fileprivate` の宣言とその中の宣言、関数の本体に書いた宣言は、ファイルの外から
/// 見えない。何も書かない宣言・`internal`・`package` は見える。
fn swift_is_visible(root: Node<'_>, source: &[u8], symbol: &Symbol) -> bool {
    // すぐ内側の宣言に公開範囲が無い。extension に書いた公開範囲は、その既定値になる。
    let mut unmarked = false;
    let mut current = descendant_for_range(root, &symbol.range);
    while let Some(node) = current {
        match node.kind() {
            "statements" => return false,
            "function_declaration"
            | "protocol_function_declaration"
            | "class_declaration"
            | "protocol_declaration" => {
                let modifier = swift_modifier(node, source);
                let file_only = matches!(modifier, Some("private" | "fileprivate"));
                let hidden = if is_swift_extension(node) {
                    file_only && unmarked || extends_file_only_type(root, source, node)
                } else {
                    file_only
                };
                if hidden {
                    return false;
                }
                unmarked = modifier.is_none();
            }
            _ => {}
        }
        current = node.parent();
    }
    true
}

fn swift_modifier<'s>(declaration: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    let mut cursor = declaration.walk();
    let modifiers = declaration
        .children(&mut cursor)
        .find(|child| child.kind() == "modifiers")?;
    let mut cursor = modifiers.walk();
    modifiers
        .children(&mut cursor)
        .find(|modifier| modifier.kind() == "visibility_modifier")?
        .utf8_text(source)
        .ok()
        .map(str::trim)
}

/// `extension Rates { … }` も `class_declaration` になる。
fn is_swift_extension(declaration: Node<'_>) -> bool {
    let mut cursor = declaration.walk();
    declaration
        .children(&mut cursor)
        .any(|child| child.kind() == "extension")
}

/// 同じファイルの `private struct Secret` への extension か。
fn extends_file_only_type(root: Node<'_>, source: &[u8], extension: Node<'_>) -> bool {
    let name = |declaration: Node<'_>| {
        declaration
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
    };
    let extended = name(extension);
    let mut cursor = root.walk();
    extended.is_some()
        && root.named_children(&mut cursor).any(|declaration| {
            declaration.kind() == "class_declaration"
                && name(declaration) == extended
                && matches!(
                    swift_modifier(declaration, source),
                    Some("private" | "fileprivate")
                )
                && !is_swift_extension(declaration)
        })
}

/// Python: 名前の `_` と `__all__` は、名前を書いた import を妨げない。関数の中の宣言と、クラスの中の
/// `__x` (`_Class__x` に変わる) は、ほかのファイルから見えない。`__init__` のような特殊メソッドはどのクラスにも
/// あり、名前で探すと無関係なクラスの `super().__init__()` が出るので、見えるとみなさない。
fn python_is_visible(root: Node<'_>, symbol: &Symbol) -> bool {
    let mut in_class = false;
    let mut current = descendant_for_range(root, &symbol.range).and_then(|node| node.parent());
    while let Some(node) = current {
        match node.kind() {
            "function_definition" | "lambda" => return false,
            "class_definition" => in_class = true,
            _ => {}
        }
        current = node.parent();
    }
    !(in_class && symbol.name.starts_with("__"))
}

/// PHP: `private` はクラスの中だけ、`protected` は継承したクラスまで。トレイトのメソッドは、使う側の
/// クラスのものになる。名前の無いクラスは継承できない。
fn php_is_visible(root: Node<'_>, source: &[u8], symbol: &Symbol) -> bool {
    let Some(method) = descendant_for_range(root, &symbol.range)
        .filter(|node| node.kind() == "method_declaration")
    else {
        return true;
    };
    let mut cursor = method.walk();
    let modifier = method
        .children(&mut cursor)
        .find(|child| child.kind() == "visibility_modifier")
        .and_then(|modifier| modifier.utf8_text(source).ok())
        .map(str::to_ascii_lowercase);
    let owner = method.parent().and_then(|body| body.parent());
    match owner.map_or("", |owner| owner.kind()) {
        "trait_declaration" => true,
        "anonymous_class" => !matches!(modifier.as_deref(), Some("private" | "protected")),
        _ => modifier.as_deref() != Some("private"),
    }
}

/// 別のファイルの参照を探す変更 1 件。
pub(super) struct IncludedChange {
    /// メソッドの所有型。
    pub(super) parent: Option<String>,
    /// 公開 API ではない。所有型は `method_parent_types` に載せず `Reach` が持つ (同じ名前のメソッドを
    /// いくつかの型で変えていれば、どの型も照らす)。
    pub(super) non_public: bool,
    /// JavaScript のクラスのメソッド。受け手の値は、名前からはたどれない。
    pub(super) is_member: bool,
}

/// 変更したファイル 1 つの、別のファイルから指せる範囲。名前は `ci_key` で正規化する。
#[derive(Default)]
pub(super) struct Reach {
    non_public: BTreeMap<String, NonPublic>,
    go: Option<GoReach>,
    /// 旧新とも、ソースに書いた C / C++ の `static` 関数だけの名前。
    c_statics: HashSet<String>,
    /// 旧新とも基底クラスのない Python のメソッド名と、そのクラス名。
    pub(super) python_methods: HashMap<String, String>,
    functions: ChangedFunctions,
    extended: ExtendedFunctions,
    swift: Option<SwiftReach>,
}

/// SwiftPM のターゲットに置いた Swift のファイル。
struct SwiftReach {
    /// 旧新のファイル。
    paths: [String; 2],
    /// 旧新とも、宣言したモジュールの外から見えない名前。
    names: HashSet<String>,
}

/// 公開 API ではない宣言を変えた名前。
pub(super) struct NonPublic {
    /// 同じ名前の公開 API も変えた。
    pub(super) also_public: bool,
    /// 参照のあるファイルに現れるはずの所有型。所有型で絞らない宣言があれば `None`。
    owners: Option<BTreeSet<String>>,
    /// どの変更も、末尾に省略できる引数を足しただけ。
    compatible: bool,
    /// JavaScript のクラスのメソッド。受け手の値は、名前からはたどれない。
    pub(super) is_member: bool,
}

/// Go の宣言は、公開かどうかによらずパッケージで範囲が決まる。
struct GoReach {
    /// 旧新の置き場所 (ディレクトリと、パッケージ句の名前)。
    packages: Vec<(String, Option<String>)>,
    /// `packages` の順の、import の経路。分からなければ `None`。
    import_paths: Vec<Option<String>>,
    names: HashMap<String, GoKinds>,
}

#[derive(Default)]
struct GoKinds {
    function: bool,
    method: bool,
}

impl GoKinds {
    fn add(&mut self, kind: SymbolKind) {
        self.function |= kind == SymbolKind::Function;
        self.method |= kind == SymbolKind::Method;
    }
}

impl Reach {
    /// `included` は、別のファイルの参照を探す変更と、その元のシンボル。
    pub(super) fn collect(
        dir: &Path,
        input: &DeclarationChangeInput<'_>,
        old_side: &LazyOldSide,
        included: &[(&Symbol, &IncludedChange)],
    ) -> Self {
        let swift = SwiftReach::collect(input, old_side);
        if included.is_empty() {
            return Self {
                swift,
                ..Self::default()
            };
        }
        let is_go = input.lang_id == LangId::Go;
        let is_c = matches!(input.lang_id, LangId::C | LangId::Cpp);
        let extended = extended_functions(input, old_side, included);
        Self {
            non_public: non_public_names(input, old_side, included, &extended),
            go: is_go.then(|| GoReach::collect(dir, input, old_side, included)),
            c_statics: if is_c {
                c_statics(input, old_side, included)
            } else {
                HashSet::new()
            },
            python_methods: super::python_imports::self_calls::changed_methods(
                input,
                old_side,
                included.iter().map(|(symbol, _)| symbol.name.as_str()),
            ),
            functions: changed_functions(input, old_side, included),
            extended,
            swift,
        }
    }

    /// `path` のファイルへ移して呼び出し方を変えた関数かメソッドを、変えた宣言に加える。
    pub(super) fn add_moved(&mut self, lang_id: LangId, path: &str, moved: &Moved) {
        self.extended.remove(&ci_key(lang_id, &moved.name));
        let key = ci_key(lang_id, &moved.name);
        self.python_methods.remove(&key);
        if lang_id != LangId::Rust && !moved.is_public {
            let entry = self
                .non_public
                .entry(key.clone())
                .or_insert_with(|| NonPublic {
                    also_public: false,
                    owners: Some(BTreeSet::new()),
                    compatible: false,
                    is_member: false,
                });
            entry.compatible = false;
            match &moved.owner {
                Some(owner) if follows_owner(lang_id) => {
                    if let Some(owners) = &mut entry.owners {
                        owners.insert(owner.clone());
                    }
                }
                _ => entry.owners = None,
            }
        } else if let Some(entry) = self.non_public.get_mut(&key) {
            entry.also_public = true;
            entry.compatible = false;
        }
        match lang_id {
            LangId::Go => {
                let go = self.go.get_or_insert_with(|| GoReach {
                    packages: Vec::new(),
                    import_paths: Vec::new(),
                    names: HashMap::new(),
                });
                let place = (directory_of(path).to_owned(), moved.package.clone());
                if !go.packages.contains(&place) {
                    go.packages.push(place);
                    go.import_paths.push(None);
                }
                go.names
                    .entry(key)
                    .or_default()
                    .add(if moved.owner.is_some() {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    });
            }
            LangId::Swift => {
                // 移す前のモジュールに、直していない呼び出しが残りうる。
                if let Some(swift) = &mut self.swift {
                    swift.names.remove(&key);
                }
                self.functions.insert(key, moved.owner.is_none());
            }
            _ => {}
        }
    }

    pub(super) fn non_public(&self, name: &str) -> Option<&NonPublic> {
        self.non_public.get(name)
    }

    /// 別のターゲットから見えない Swift の宣言を変えたか。
    pub(super) fn has_hidden_names(&self) -> bool {
        self.swift
            .as_ref()
            .is_some_and(|swift| !swift.names.is_empty())
    }

    /// 参照の検索と一緒に探す所有型の名前。
    pub(super) fn owners(&self) -> impl Iterator<Item = &String> {
        self.non_public
            .values()
            .filter_map(|names| names.owners.as_ref())
            .flatten()
    }

    /// 公開 API と同じ規則で、呼び出しを直さなくてよいと分かる変更か。公開 API の変更は、API の差分の
    /// 結果で決める。
    pub(super) fn is_compatible(&self, name: &str) -> bool {
        self.non_public
            .get(name)
            .is_some_and(|names| names.compatible)
    }

    pub(super) fn is_c_static(&self, name: &str) -> bool {
        self.c_statics.contains(name)
    }

    pub(super) fn function<'a>(&'a self, name: &'a str) -> Option<ChangedFunction<'a>> {
        self.functions.get(name)
    }

    /// Swift のファイル `path` が別のモジュールに入り、`name` の宣言がそこから見えないか。
    pub(super) fn is_hidden_from(&self, name: &str, path: &str, targets: &ReadTargets) -> bool {
        self.swift.as_ref().is_some_and(|swift| {
            swift.names.contains(name)
                && swift
                    .paths
                    .iter()
                    .all(|declared| targets.relation(declared, path) == Relation::Separate)
        })
    }

    /// 末尾に省略できる引数を足しただけの関数。
    pub(super) fn extended(&self) -> &ExtendedFunctions {
        &self.extended
    }

    pub(super) fn revoke_extended(&mut self, name: &str) {
        self.extended.remove(name);
    }

    /// `path` のファイルから `name` の宣言を指しうるか。ファイルの中身を読まずに決める。
    pub(super) fn may_reach(&self, name: &str, path: &str) -> bool {
        self.go.as_ref().is_none_or(|go| {
            is_exported_go_name(name)
                || go
                    .packages
                    .iter()
                    .any(|(directory, _)| same_directory(directory, directory_of(path)))
        })
    }

    /// `path` の Go のファイルの `at` にある `name` が、変えた関数やメソッドを指さないと言えるか。
    pub(super) fn excludes_go_name(
        &self,
        name: &str,
        path: &str,
        file: Option<&GoFile>,
        at: Point,
    ) -> bool {
        let Some(go) = &self.go else {
            return false;
        };
        let Some(kinds) = go.names.get(name) else {
            return false;
        };
        let same_package = go.same_package(path, file.and_then(|file| file.package.as_deref()));
        let exported = is_exported_go_name(name);
        if !exported && same_package == Some(false) {
            return true;
        }
        let Some((file, found)) = file.and_then(|file| Some((file, file.name_at(at)?))) else {
            return false;
        };
        match found {
            GoName::Unrelated | GoName::Key => true,
            // 変えたメソッドを求めるインターフェースも、直す箇所になりうる。
            GoName::InterfaceMethod => !kinds.method,
            // 関数を選択式で指せるのは、別のパッケージの `shop.Convert(1)` だけ。
            GoName::Selected => {
                !kinds.method
                    && (!exported || same_package == Some(true) || !go.is_selected(file, at))
            }
            GoName::Bare => {
                !kinds.function
                    || file.declares_function(name)
                    || same_package == Some(false) && !go.is_dotted(file)
            }
        }
    }
}

impl NonPublic {
    /// 所有型の名前がファイルに無い (`mentioned` は、ファイルに現れた名前か)。
    pub(super) fn lacks_owner(&self, mentioned: impl Fn(&str) -> bool) -> bool {
        self.owners
            .as_ref()
            .is_some_and(|owners| !owners.iter().any(|owner| mentioned(owner)))
    }
}

fn non_public_names(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    included: &[(&Symbol, &IncludedChange)],
    extended: &ExtendedFunctions,
) -> BTreeMap<String, NonPublic> {
    let mut names: BTreeMap<String, NonPublic> = BTreeMap::new();
    for (symbol, change) in included.iter().filter(|(_, change)| change.non_public) {
        let entry = names
            .entry(ci_key(input.lang_id, &symbol.name))
            .or_insert_with(|| NonPublic {
                also_public: false,
                owners: Some(BTreeSet::new()),
                compatible: true,
                is_member: false,
            });
        entry.is_member |= change.is_member;
        match change.parent.as_deref() {
            Some(parent) if follows_owner(input.lang_id) => {
                if let Some(owners) = &mut entry.owners {
                    owners.insert(owner_name(parent).to_owned());
                }
            }
            _ => entry.owners = None,
        }
        entry.compatible &= match input.lang_id {
            LangId::Python => adds_only_optional(input, old_side, symbol),
            // 末尾に省略できる引数を足しただけの関数は、`extended` が使い方ごとに決める。
            LangId::Javascript | LangId::Typescript | LangId::Tsx => {
                let is_extended = extended.get(&ci_key(input.lang_id, &symbol.name)).is_some();
                !is_extended && js_keeps_calls(input, old_side, symbol)
            }
            _ => false,
        };
    }
    for (symbol, _) in included.iter().filter(|(_, change)| !change.non_public) {
        if let Some(entry) = names.get_mut(&ci_key(input.lang_id, &symbol.name)) {
            entry.also_public = true;
            entry.compatible = false;
        }
    }
    names
}

/// 所有型の名前が無いファイルの参照を、公開のメソッドと同じく外すか。Python と JavaScript は受け手の型を
/// 書かないので外さない。
fn follows_owner(lang_id: LangId) -> bool {
    !matches!(
        lang_id,
        LangId::Python | LangId::Javascript | LangId::Typescript | LangId::Tsx
    )
}

/// JavaScript・TypeScript の関数の、呼び出しを直さなくてよい変更か。
fn js_keeps_calls(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    symbol: &Symbol,
) -> bool {
    let Some((old_root, old_source, symbols)) = old_side.declarations(input) else {
        return false;
    };
    // 関数をアロー関数に書き換えても、呼び方は変わらない。
    let mut same = symbols
        .iter()
        .filter(|other| other.name == symbol.name && other.container == symbol.container);
    let Some(old) = same.next().filter(|_| same.next().is_none()) else {
        return false;
    };
    let old = descendant_for_range(old_root, &old.range);
    let new = descendant_for_range(input.root, &symbol.range);
    old.zip(new).is_some_and(|(old, new)| {
        js_calls::keeps_calls(input.lang_id, (old, old_source), (new, input.source))
    })
}

/// `extension Shop.Rates<Int>` の所有型は、`Rates` と書いて使える。
pub(super) fn owner_name(parent: &str) -> &str {
    let name = parent.split('<').next().unwrap_or(parent);
    name.rsplit('.').next().unwrap_or(name).trim()
}

/// Python の関数の変更が、末尾に省略できる引数を足しただけか (`review` が公開の関数を
/// `trailing_optional_params` とみなす条件と同じ)。
fn adds_only_optional(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    symbol: &Symbol,
) -> bool {
    // 引数の前後 (デコレーター・名前・戻り値の注釈) と、引数ごとの綴りと省略できるか。
    let header = |root: Node<'_>, source: &[u8], symbols: &[Symbol]| {
        let mut same = symbols
            .iter()
            .filter(|other| same_declaration(other, symbol));
        let declaration = same.next().filter(|_| same.next().is_none())?;
        let function = descendant_for_range(root, &declaration.range)
            .filter(|node| node.kind() == "function_definition")?;
        let outer = function
            .parent()
            .filter(|parent| parent.kind() == "decorated_definition")
            .unwrap_or(function);
        let list = function.child_by_field_name("parameters")?;
        let body = function.child_by_field_name("body")?;
        let mut cursor = list.walk();
        let parameters = list
            .named_children(&mut cursor)
            .filter(|parameter| !parameter.is_extra())
            .map(|parameter| {
                let text = normalize_signature_range(parameter, source, parameter.byte_range())?;
                let optional = matches!(
                    parameter.kind(),
                    "default_parameter" | "typed_default_parameter" | "keyword_separator"
                );
                Some((text, optional))
            })
            .collect::<Option<Vec<_>>>()?;
        Some((
            normalize_signature_range(outer, source, outer.start_byte()..list.start_byte())?,
            normalize_signature_range(function, source, list.end_byte()..body.start_byte())?,
            parameters,
        ))
    };
    let old = old_side
        .declarations(input)
        .and_then(|(root, source, symbols)| header(root, source, symbols));
    let new = header(input.root, input.source, input.syms);
    old.zip(new).is_some_and(|(old, new)| {
        (&old.0, &old.1) == (&new.0, &new.1)
            && new.2.strip_prefix(old.2.as_slice()).is_some_and(|added| {
                !added.is_empty() && added.iter().all(|(_, optional)| *optional)
            })
    })
}

fn same_declaration(a: &Symbol, b: &Symbol) -> bool {
    a.name == b.name && a.kind == b.kind && a.container == b.container
}

impl SwiftReach {
    fn collect(input: &DeclarationChangeInput<'_>, old_side: &LazyOldSide) -> Option<Self> {
        let paths = [input.old_file_path, input.file_path];
        let is_in_targets = |path: &&str| swift_targets::target(path).is_some();
        if input.lang_id != LangId::Swift || !paths.iter().all(is_in_targets) {
            return None;
        }
        let (root, source, _) = old_side.declarations(input)?;
        let old = swift_names_inside_the_module(root, source);
        let new = swift_names_inside_the_module(input.root, input.source);
        Some(Self {
            paths: paths.map(str::to_owned),
            names: new.intersection(&old).cloned().collect(),
        })
    }
}

impl GoReach {
    fn collect(
        dir: &Path,
        input: &DeclarationChangeInput<'_>,
        old_side: &LazyOldSide,
        included: &[(&Symbol, &IncludedChange)],
    ) -> Self {
        let old = old_side.declarations(input);
        let mut packages = vec![(
            directory_of(input.file_path).to_owned(),
            go_scope::package_name(input.root, input.source),
        )];
        // 別のパッケージへ移したファイルでは、移す前のパッケージの呼び出しも壊れる。
        if let Some((root, source, _)) = old {
            let before = (
                directory_of(input.old_file_path).to_owned(),
                go_scope::package_name(root, source),
            );
            if !packages.contains(&before) {
                packages.push(before);
            }
        }
        // 名前の使われ方で絞るのは関数とメソッドだけ。ほかの種別は、どの参照も残す。
        let mut names: HashMap<String, GoKinds> = HashMap::new();
        for (symbol, _) in included
            .iter()
            .filter(|(symbol, _)| matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method))
        {
            names
                .entry(ci_key(LangId::Go, &symbol.name))
                .or_default()
                .add(symbol.kind);
        }
        let readable = |(root, _, _): &(Node<'_>, &[u8], &[Symbol])| {
            !root.has_error() && !input.root.has_error()
        };
        match old.filter(readable) {
            // 関数とメソッドを書き換えた変更では、変更前の形の呼び出しも壊れる。
            Some((_, _, before)) => {
                for symbol in before.iter().filter(|symbol| {
                    !input
                        .syms
                        .iter()
                        .any(|after| same_declaration(after, symbol))
                }) {
                    if let Some(kinds) = names.get_mut(&ci_key(LangId::Go, &symbol.name)) {
                        kinds.add(symbol.kind);
                    }
                }
            }
            None => {
                for kinds in names.values_mut() {
                    *kinds = GoKinds {
                        function: true,
                        method: true,
                    };
                }
            }
        }
        let import_paths = packages
            .iter()
            .map(|(directory, _)| go_scope::import_path(dir, directory))
            .collect();
        Self {
            packages,
            import_paths,
            names,
        }
    }

    /// `at` の `x.name` の `x` が、変えたパッケージの import かもしれないか。
    fn is_selected(&self, file: &GoFile, at: Point) -> bool {
        let mut packages = self.packages.iter().zip(&self.import_paths);
        packages.any(|((_, package), path)| {
            path.as_deref()
                .is_none_or(|path| file.selects_from(at, path, package.as_deref()))
        })
    }

    /// 変えたパッケージの宣言を、修飾せずに使える import があるかもしれないか。
    fn is_dotted(&self, file: &GoFile) -> bool {
        let mut paths = self.import_paths.iter();
        paths.any(|path| file.has_dot_import(path.as_deref()))
    }

    /// `path` のファイルが、変えたファイルと同じパッケージか。
    fn same_package(&self, path: &str, package: Option<&str>) -> Option<bool> {
        let directory = directory_of(path);
        let mut known = true;
        for (_, name) in self
            .packages
            .iter()
            .filter(|(changed, _)| same_directory(changed, directory))
        {
            match (name.as_deref(), package) {
                (Some(changed), Some(package)) if changed == package => return Some(true),
                (Some(_), Some(_)) => {}
                _ => known = false,
            }
        }
        known.then_some(false)
    }
}

fn is_exported_go_name(name: &str) -> bool {
    name.starts_with(char::is_uppercase)
}

fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

/// 大文字小文字を区別しないファイルシステムでは、diff と走査でディレクトリの綴りが違いうる。
fn same_directory(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// 旧新のどちらでも、ソースのファイル直下に書いた `static` 関数だけの名前。`static` を付けた変更では、
/// 変更前に見えていたほかのファイルの呼び出しが壊れる。
fn c_statics(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    included: &[(&Symbol, &IncludedChange)],
) -> HashSet<String> {
    if ![input.file_path, input.old_file_path]
        .into_iter()
        .all(c_includes::is_source_file)
    {
        return HashSet::new();
    }
    let only_statics = |root: Node<'_>, source: &[u8], symbols: &[Symbol], name: &str| {
        let mut same = symbols
            .iter()
            .filter(|symbol| symbol.name == name)
            .peekable();
        same.peek().is_some() && same.all(|symbol| is_file_static(root, source, symbol))
    };
    let mut names: HashSet<_> = included
        .iter()
        .map(|(symbol, _)| symbol.name.as_str())
        .collect();
    names.retain(|name| only_statics(input.root, input.source, input.syms, name));
    if names.is_empty() {
        return HashSet::new();
    }
    let Some((root, source, symbols)) = old_side.declarations(input) else {
        return HashSet::new();
    };
    names
        .into_iter()
        .filter(|name| only_statics(root, source, symbols, name))
        .map(|name| ci_key(input.lang_id, name))
        .collect()
}

/// 変えた宣言のうち、末尾に省略できる引数を足しただけの関数。
fn extended_functions(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    included: &[(&Symbol, &IncludedChange)],
) -> ExtendedFunctions {
    let new = Side {
        root: input.root,
        source: input.source,
        symbols: input.syms,
    };
    let changed = included.iter().map(|(symbol, _)| *symbol);
    ExtendedFunctions::of(input.lang_id, new, changed, || {
        let (root, source, symbols) = old_side.declarations(input)?;
        Some(Side {
            root,
            source,
            symbols,
        })
    })
}

/// 変えた宣言のうち、旧新とも関数かメソッドのもの。
fn changed_functions(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    included: &[(&Symbol, &IncludedChange)],
) -> ChangedFunctions {
    let new = Side {
        root: input.root,
        source: input.source,
        symbols: &[],
    };
    let changed = included.iter().map(|(symbol, _)| *symbol);
    ChangedFunctions::of(input.lang_id, new, changed, || {
        let (root, source, symbols) = old_side.declarations(input)?;
        Some(Side {
            root,
            source,
            symbols,
        })
    })
}

/// クラスの外に書いた `static` 関数の定義か (クラスの中の `static` は、別のファイルから呼べるメンバー)。
fn is_file_static(root: Node<'_>, source: &[u8], symbol: &Symbol) -> bool {
    let Some(function) = descendant_for_range(root, &symbol.range)
        .filter(|node| node.kind() == "function_definition")
    else {
        return false;
    };
    let mut cursor = function.walk();
    let is_static = function.named_children(&mut cursor).any(|child| {
        child.kind() == "storage_class_specifier" && child.utf8_text(source) == Ok("static")
    });
    is_static
        && std::iter::successors(function.parent(), Node::parent)
            .all(|ancestor| ancestor.kind() != "field_declaration_list")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    fn visibilities(source: &str, lang_id: LangId) -> Vec<(String, Visibility)> {
        let tree = parser::parse_source(source.as_bytes(), lang_id).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        symbols::extract_symbols(root, source.as_bytes(), lang_id)
            .unwrap()
            .into_iter()
            .map(|symbol| {
                let published = Published::default();
                let found = visibility(root, source.as_bytes(), lang_id, &symbol, &published);
                (symbol.name, found)
            })
            .collect()
    }

    fn assert_visibility(source: &str, lang_id: LangId, expected: &[(&str, Visibility)]) {
        let found = visibilities(source, lang_id);
        for (name, visibility) in expected {
            let named: Vec<_> = found.iter().filter(|(found, _)| found == name).collect();
            assert_eq!(named.len(), 1, "{name}: {found:?}");
            assert_eq!(named[0].1, *visibility, "{name}: {source}");
        }
    }

    use Visibility::{File, NonPublic, Public};

    #[test]
    fn swift_declarations_are_visible_unless_file_private() {
        assert_visibility(
            "func plain() {}\ninternal func inner() {}\npackage func packaged() {}\npublic func shared() {}\nprivate func hidden() {}\n@objc fileprivate func fileOnly() {}\nfunc outer() {\n    func local() {}\n    struct Local { func member() {} }\n}\nlet stored = { func inClosure() {} }\n",
            LangId::Swift,
            &[
                ("plain", NonPublic),
                ("inner", NonPublic),
                ("packaged", NonPublic),
                ("shared", Public),
                ("hidden", File),
                ("fileOnly", File),
                ("outer", NonPublic),
                ("local", File),
                ("Local", File),
                ("member", File),
                ("inClosure", File),
            ],
        );
        // 型の中のメンバーは、型より広い範囲から見えない。
        assert_visibility(
            "struct Rates {\n    func open1() {}\n    private func hidden1() {}\n    static func open2() {}\n    private struct Inner { func hidden2() {} }\n    var total: Int { func hidden3() {}; return 1 }\n}\nprivate final class Secret { func hidden4() {} }\nfileprivate protocol Shape { func hidden5() }\nprotocol Drawable { func open3() }\nenum Kind { case a; func open4() {} }\nactor Bank { func open5() {} }\n",
            LangId::Swift,
            &[
                ("Rates", NonPublic),
                ("open1", NonPublic),
                ("open2", NonPublic),
                ("open3", NonPublic),
                ("open4", NonPublic),
                ("open5", NonPublic),
                ("hidden1", File),
                ("Inner", File),
                ("hidden2", File),
                ("hidden3", File),
                ("Secret", File),
                ("hidden4", File),
                ("Shape", File),
                ("hidden5", File),
            ],
        );
        // extension の公開範囲は、公開範囲を書かないメンバーの既定値。
        assert_visibility(
            "extension Rates { func open1() {} }\npublic extension Rates { func shared() {} }\nprivate extension Rates {\n    func hidden1() {}\n    internal func open2() {}\n    struct Inner { func hidden2() {} }\n    public struct Outer { func open3() {} }\n}\nprivate struct Secret {}\nextension Secret { func hidden3() {} }\n",
            LangId::Swift,
            &[
                ("open1", NonPublic),
                ("shared", Public),
                ("hidden1", File),
                ("open2", NonPublic),
                ("Inner", File),
                ("hidden2", File),
                ("Outer", Public),
                ("open3", NonPublic),
                ("hidden3", File),
            ],
        );
    }

    #[test]
    fn python_names_are_visible_unless_local_or_mangled() {
        let source = "__all__ = ['shared']\n\ndef shared(): pass\ndef unlisted(): pass\ndef _hidden(): pass\ndef __module(): pass\n_bound = lambda x: x\n\nclass _Loader:\n    def load(self): pass\n    def _load(self): pass\n    def __init__(self): pass\n    def __mangled(self): pass\n    class _Inner:\n        def _deep(self): pass\n\ndef outer():\n    def _local(): pass\n    class _Local:\n        def _member(self): pass\n";
        assert_visibility(
            source,
            LangId::Python,
            &[
                ("shared", Public),
                ("unlisted", NonPublic),
                ("_hidden", NonPublic),
                ("__module", NonPublic),
                ("_bound", NonPublic),
                ("_Loader", NonPublic),
                ("load", Public),
                ("_load", NonPublic),
                ("__init__", File),
                ("__mangled", File),
                ("_Inner", NonPublic),
                ("_deep", NonPublic),
                ("_local", File),
                ("_Local", File),
                ("_member", File),
            ],
        );
    }

    #[test]
    fn php_private_members_are_visible_only_through_traits() {
        assert_visibility(
            "<?php\nclass Rates {\n    public function shared() { return new class { private function inner1() {} protected function inner2() {} }; }\n    protected function inherited() {}\n    private function own() {}\n    final private function sealed() {}\n}\nabstract class Base { abstract protected function hook(); }\ninterface Shape { public function draw(); }\ntrait Rounding {\n    private function mixedIn() {}\n    abstract private function needed();\n    protected function shared2() {}\n}\nenum Suit { case A; private function pick() {} }\nfunction free() {}\n",
            LangId::Php,
            &[
                ("shared", Public),
                ("inherited", NonPublic),
                ("own", File),
                ("sealed", File),
                ("inner1", File),
                ("inner2", File),
                ("hook", NonPublic),
                ("draw", NonPublic),
                ("mixedIn", NonPublic),
                ("needed", NonPublic),
                ("shared2", NonPublic),
                ("pick", File),
                ("free", Public),
            ],
        );
    }

    /// 見える範囲を公開 API の判定から広げない言語。
    #[test]
    fn other_languages_keep_the_exported_judgement() {
        for (source, lang_id) in [
            ("fn hidden() {}\n", LangId::Rust),
            ("function hidden() {}\n", LangId::Javascript),
            ("function hidden(): void {}\n", LangId::Typescript),
            ("class A { private void hidden() {} }\n", LangId::Java),
            ("private fun hidden() {}\n", LangId::Kotlin),
            ("fn hidden() void {}\n", LangId::Zig),
            ("class A { int hidden() { return 1; } };\n", LangId::Cpp),
        ] {
            assert_visibility(source, lang_id, &[("hidden", File)]);
        }
        for (source, lang_id) in [
            ("static int shown(void) { return 1; }\n", LangId::C),
            ("class A { void shown() {} }\n", LangId::Java),
            ("class A { private void shown() {} }\n", LangId::CSharp),
            ("shown() { :; }\n", LangId::Bash),
            ("def shown\nend\n", LangId::Ruby),
        ] {
            assert_visibility(source, lang_id, &[("shown", Public)]);
        }
        assert_visibility(
            "package shop\nfunc shown() {}\nfunc Shared() {}\nfunc (r Rates) method() {}\n",
            LangId::Go,
            &[
                ("shown", NonPublic),
                ("Shared", Public),
                ("method", NonPublic),
            ],
        );
    }

    #[test]
    fn file_statics_exclude_members_and_external_functions() {
        let statics = |source: &str, lang_id: LangId| {
            let tree = parser::parse_source(source.as_bytes(), lang_id).unwrap();
            let root = tree.root_node();
            symbols::extract_symbols(root, source.as_bytes(), lang_id)
                .unwrap()
                .iter()
                .filter(|symbol| is_file_static(root, source.as_bytes(), symbol))
                .map(|symbol| symbol.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            statics(
                "static int a(int x) { return x; }\nstatic inline const char *b(void) { return 0; }\ninline static int c(void) { return 1; }\nint\nstatic d(void) { return 1; }\nextern int e(void) { return 1; }\nint f(void) { static int n; return n; }\n#ifdef X\nstatic int g(void) { return 1; }\n#endif\n",
                LangId::C
            ),
            ["a", "b", "c", "d", "g"]
        );
        assert_eq!(
            statics(
                "namespace shop { static int a() { return 1; } int b() { return 1; } }\ntemplate <typename T> static T c(T x) { return x; }\nclass Tank { public: static int d() { return 1; } };\nstruct Holder { static int e() { return 1; } };\nextern \"C\" { static int f() { return 1; } }\n",
                LangId::Cpp
            ),
            ["a", "c", "f"]
        );
    }

    #[test]
    fn go_packages_are_compared_by_directory_and_clause() {
        let reach = GoReach {
            packages: vec![
                ("shop".to_owned(), Some("shop".to_owned())),
                ("old/shop".to_owned(), Some("store".to_owned())),
            ],
            import_paths: vec![None, None],
            names: HashMap::new(),
        };
        for (path, package, expected) in [
            ("shop/a.go", Some("shop"), Some(true)),
            ("Shop/a.go", Some("shop"), Some(true)),
            ("old/shop/a.go", Some("store"), Some(true)),
            ("shop/a.go", Some("shop_test"), Some(false)),
            ("shop/a.go", Some("store"), Some(false)),
            ("shop/a.go", None, None),
            ("shop/sub/a.go", Some("shop"), Some(false)),
            ("a.go", None, Some(false)),
        ] {
            assert_eq!(
                reach.same_package(path, package),
                expected,
                "{path} {package:?}"
            );
        }
        assert_eq!(directory_of("a.go"), "");
        for (name, exported) in [
            ("Convert", true),
            ("convert", false),
            ("Über", true),
            ("_X", false),
        ] {
            assert_eq!(is_exported_go_name(name), exported, "{name}");
        }
    }

    #[test]
    fn owner_names_drop_qualifiers_and_type_arguments() {
        for (parent, expected) in [
            ("Rates", "Rates"),
            ("Shop.Rates", "Rates"),
            ("Array<Shop.Rates>", "Array"),
            ("Shop.Box<Int>", "Box"),
        ] {
            assert_eq!(owner_name(parent), expected);
        }
        for (lang_id, follows) in [
            (LangId::Python, false),
            (LangId::Php, true),
            (LangId::Swift, true),
        ] {
            assert_eq!(follows_owner(lang_id), follows, "{lang_id:?}");
        }
    }

    /// 判定に使うノード名が、それぞれの文法に実在する。
    #[test]
    fn node_kinds_exist_in_the_grammars() {
        for (lang_id, kinds) in [
            (
                LangId::Swift,
                &[
                    "statements",
                    "function_declaration",
                    "protocol_function_declaration",
                    "class_declaration",
                    "protocol_declaration",
                    "modifiers",
                    "visibility_modifier",
                ][..],
            ),
            (
                LangId::Python,
                &[
                    "function_definition",
                    "lambda",
                    "class_definition",
                    "decorated_definition",
                    "default_parameter",
                    "typed_default_parameter",
                    "keyword_separator",
                ],
            ),
            (
                LangId::Php,
                &[
                    "method_declaration",
                    "visibility_modifier",
                    "trait_declaration",
                    "anonymous_class",
                ],
            ),
            (
                LangId::C,
                &[
                    "function_definition",
                    "storage_class_specifier",
                    "field_declaration_list",
                ],
            ),
            (
                LangId::Cpp,
                &[
                    "function_definition",
                    "storage_class_specifier",
                    "field_declaration_list",
                ],
            ),
        ] {
            let language = lang_id.ts_language();
            for kind in kinds {
                assert_ne!(
                    language.id_for_node_kind(kind, true),
                    0,
                    "{lang_id}: {kind}"
                );
            }
        }
        assert_ne!(
            LangId::Swift
                .ts_language()
                .id_for_node_kind("extension", false),
            0
        );
    }
}
