//! Python の変更済み呼び出しが、変更後の関数の引数契約を満たすか確認する。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tree_sitter::Node;

use super::python_names::PythonTree;
use super::ref_index::{ApiClosureCaches, ParsedRefFile, parsed_ref_file, parsed_ref_file_shared};
use crate::engine::node_index::NameNodes;
use crate::models::reference::SymbolReference;

mod attribute_stores;
mod mock_attributes;

/// 1 回の検出の中で答えが変わらない、Python のクラス・束縛の解決結果のキャッシュ。
///
/// メソッドの閉包判定は参照 1 件ごとに受け手のクラスを解決する。キャッシュが無いと、
/// import したクラスの定義ファイルを参照ごとに読み直して parse し、呼び出し側の解析木全体も
/// 参照ごとに走査し直すため、参照数 × ファイルの大きさ (同じファイル内では参照数の 2 乗) に
/// 比例して時間がかかっていた。キーのファイルは `parsed_ref_file` のキーと同じパス文字列で、
/// node id はそのファイルのキャッシュ済み解析木に固有なのでファイルをまたいで混ざらない。
#[derive(Default)]
pub(crate) struct PythonClassCache {
    /// (ファイル, 関数ノード id, 名前) → 関数の中に引数以外の束縛があるか
    scope_bindings: HashMap<(String, usize, String), bool>,
    /// (ファイル, クラスの本体のノード id) → 本体の束縛の一覧
    body_rebindings: HashMap<(String, usize), Rc<Rebindings>>,
    /// (ファイル, クラスのノード id) → `class_has_dynamic_hooks`
    dynamic_hooks: HashMap<(String, usize), bool>,
    /// (ファイル, クラス名) → `local_class`
    local_classes: HashMap<(String, String), bool>,
    /// (ファイル, クラス名, メソッド名) → `class_has_direct_method`
    direct_methods: HashMap<(String, String, String), bool>,
    /// (定義元ファイル, クラスノード id) → クラスや同じファイルの基底がメソッドの束縛を変え得るか
    indirect_parameter_bindings: HashMap<(String, usize), bool>,
    /// (呼び出し側ファイル, クラス名, メソッド名) → `imported_class`
    imported_classes: HashMap<(String, String, Option<String>), bool>,
    /// ファイル → `module_lookup_is_dynamic`
    dynamic_lookups: HashMap<String, bool>,
    /// (ファイル, クラス名) → `class_import_module`
    import_modules: HashMap<(String, String), Option<ClassImport>>,
    /// (ファイル, 名前) → `module_alias`
    module_aliases: HashMap<(String, String), Option<String>>,
    /// (ファイル, 名前) → `name_clues`
    name_clues: HashMap<(String, String), NameClues>,
    /// (モジュール名, クラス名, メソッド名) → `module_class`
    module_classes: HashMap<(String, String, Option<String>), bool>,
    /// (ファイル, 関数ノード id, クラス名) → 関数の本体に直接書いたクラス定義の開始位置
    nested_classes: HashMap<(String, usize, String), Option<usize>>,
    /// ファイル → 代入・削除の対象になる属性の名前 (`attribute_stores::stored_members`)
    stored_members: HashMap<String, Rc<attribute_stores::Stores>>,
    /// ファイル → `attribute_stores::reflective_names`
    reflective_names: HashMap<String, bool>,
    /// `python_module_path::modules_outside_roots` (外 `None` = 未取得、内 `None` = 取得失敗)
    modules_outside_roots: Option<Option<Rc<HashSet<String>>>>,
    /// (ファイル, 関数, 変数) → 無引数 Mock の設定にしか使われない束縛。
    mock_receivers: HashMap<(String, usize, String), bool>,
    /// ファイルごとに既存の解析木から証明した、対象メソッド以外への呼び出し位置。
    non_method_sites: HashMap<String, HashSet<usize>>,
    /// キャッシュが効いていることを確かめるための計算回数 (テスト用)。
    #[cfg(test)]
    pub(super) stats: PythonClassCacheStats,
}

#[cfg(test)]
#[derive(Default, Debug)]
pub(super) struct PythonClassCacheStats {
    pub(super) local_class_scans: usize,
    pub(super) imported_class_scans: usize,
}

/// 解析中の Python ファイル。`path` はキャッシュのキー (`parsed_ref_file` と同じ)。
#[derive(Clone, Copy)]
struct PyFile<'a> {
    path: &'a str,
    tree: PythonTree<'a>,
}

impl<'a> PyFile<'a> {
    fn new(path: &'a str, file: &'a ParsedRefFile) -> Self {
        Self {
            path,
            tree: file.python_tree(),
        }
    }
}

impl<'a> std::ops::Deref for PyFile<'a> {
    type Target = PythonTree<'a>;

    fn deref(&self) -> &Self::Target {
        &self.tree
    }
}

#[derive(Clone)]
struct Parameter {
    name: String,
    required: bool,
    positional_only: bool,
    keyword_only: bool,
}

#[derive(Clone)]
pub(super) struct CallContract {
    parameters: Vec<Parameter>,
    varargs: bool,
    kwargs: bool,
    bound_receiver: Option<String>,
}

#[derive(Clone, Copy)]
enum MethodBinding {
    Instance,
    Class,
    Static,
}

#[derive(Clone)]
pub(super) struct MethodContract {
    full: CallContract,
    bound: Option<CallContract>,
    binding: MethodBinding,
    class_name: String,
}

fn node_text<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    std::str::from_utf8(source.get(node.byte_range())?).ok()
}

fn parameter_name<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let name = if node.kind() == "identifier" {
        node
    } else {
        node.child_by_field_name("name")
            .or_else(|| node.named_child(0))?
    };
    (name.kind() == "identifier")
        .then(|| node_text(name, source))
        .flatten()
}

fn contains_identifier(node: Node<'_>, source: &[u8], name: &str) -> bool {
    visit_identifiers(node, source, &mut |bound| bound == Some(name))
}

/// 束縛する名前を受け取る。None はどの名前も束縛し得る `*`。true を返すと列挙を打ち切る。
type VisitBound<'v> = dyn FnMut(Option<&str>) -> bool + 'v;

/// `node` の部分木の識別子の字面を `visit` へ渡す。`visit` が打ち切ったら true。
fn visit_identifiers(node: Node<'_>, source: &[u8], visit: &mut VisitBound<'_>) -> bool {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if current.kind() == "identifier"
            && let Some(text) = node_text(current, source)
            && visit(Some(text))
        {
            return true;
        }
        let mut cursor = current.walk();
        stack.extend(current.named_children(&mut cursor));
    }
    false
}

fn import_binds_name(node: Node<'_>, source: &[u8], name: &str) -> bool {
    visit_import_names(node, source, &mut |bound| {
        bound.is_none_or(|bound| bound == name)
    })
}

/// import 文が束縛する名前を `visit` へ渡す。
fn visit_import_names(node: Node<'_>, source: &[u8], visit: &mut VisitBound<'_>) -> bool {
    let from_import = node.kind() == "import_from_statement";
    let module = node
        .child_by_field_name("module_name")
        .map(|child| child.id());
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| Some(child.id()) != module)
        .any(|child| {
            let bound = match child.kind() {
                "wildcard_import" => return visit(None),
                "dotted_name" if from_import => return visit_identifiers(child, source, visit),
                "aliased_import" => child.child_by_field_name("alias"),
                "dotted_name" => child.named_child(0),
                _ => None,
            };
            bound
                .and_then(|bound| node_text(bound, source))
                .is_some_and(|bound| visit(Some(bound)))
        })
}

/// `node` 自身が束縛する名前を `visit` へ渡す (引数は含まない)。
fn visit_bound_names(node: Node<'_>, source: &[u8], visit: &mut VisitBound<'_>) -> bool {
    let target = match node.kind() {
        "function_definition" | "class_definition" | "named_expression" => {
            node.child_by_field_name("name")
        }
        "assignment"
        | "augmented_assignment"
        | "for_statement"
        | "for_in_clause"
        | "type_alias_statement" => node.child_by_field_name("left"),
        "as_pattern" => u32::try_from(node.named_child_count().saturating_sub(1))
            .ok()
            .and_then(|index| node.named_child(index)),
        "import_statement" | "import_from_statement" => {
            return visit_import_names(node, source, visit);
        }
        "global_statement" | "nonlocal_statement" | "delete_statement" | "match_statement" => {
            Some(node)
        }
        _ => None,
    };
    target.is_some_and(|target| visit_identifiers(target, source, visit))
}

/// `node` 自身が `name` を束縛するか (引数は含まない)。
fn binds_name(node: Node<'_>, source: &[u8], name: &str) -> bool {
    visit_bound_names(node, source, &mut |bound| {
        bound.is_none_or(|bound| bound == name)
    })
}

fn has_other_binding(root: Node<'_>, function: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.id() != function.id() && binds_name(node, source, name) {
            return true;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    false
}

/// 解析木全体の、名前を束縛するノードの一覧 ([`visit_bound_names`])。
#[derive(Default)]
pub(super) struct Rebindings {
    names: NameNodes,
    /// どの名前も束縛し得る `from m import *`。
    wildcards: Vec<usize>,
}

impl Rebindings {
    pub(super) fn collect(root: Node<'_>, source: &[u8]) -> Self {
        let mut found = Self::default();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            visit_bound_names(node, source, &mut |bound| {
                match bound {
                    Some(name) => found.names.insert(name, node),
                    None => found.wildcards.push(node.id()),
                }
                false
            });
            let mut cursor = node.walk();
            stack.extend(node.named_children(&mut cursor));
        }
        found
    }

    /// `except` のほかに `name` を束縛するノードがあるか ([`has_other_binding`] をファイル全体に
    /// 使った結果と同じ)。
    fn has_other(&self, except: Node<'_>, name: &str) -> bool {
        self.names
            .refs(name)
            .iter()
            .map(|binding| binding.id())
            .chain(self.wildcards.iter().copied())
            .any(|id| id != except.id())
    }

    /// `name` を束縛するのが 1 つの関数定義だけなら、その定義。`root` は一覧を作った木の根。
    fn only_definition<'tree>(&self, root: Node<'tree>, name: &str) -> Option<Node<'tree>> {
        match self.names.refs(name) {
            [definition] if self.wildcards.is_empty() => definition
                .resolve(root)
                .filter(|node| node.kind() == "function_definition"),
            _ => None,
        }
    }
}

/// クラスの本体 `body` の束縛の一覧。メソッドごとに本体全体を調べ直さない。
fn body_rebindings(
    file: PyFile<'_>,
    body: Node<'_>,
    caches: &mut ApiClosureCaches,
) -> Rc<Rebindings> {
    let bindings = caches
        .python_classes
        .body_rebindings
        .entry((file.path.to_owned(), body.id()))
        .or_insert_with(|| Rc::new(Rebindings::collect(body, file.source)));
    Rc::clone(bindings)
}

fn is_identifier_attribute_chain(mut node: Node<'_>) -> bool {
    // 属性の連鎖 (`a.b.c…`) は入力次第で長くなるため、再帰せずループで受け手側へ辿る。
    loop {
        match node.kind() {
            "identifier" => return true,
            "attribute" => {
                if !node
                    .child_by_field_name("attribute")
                    .is_some_and(|member| member.kind() == "identifier")
                {
                    return false;
                }
                match node.child_by_field_name("object") {
                    Some(object) => node = object,
                    None => return false,
                }
            }
            _ => return false,
        }
    }
}

impl CallContract {
    pub(super) fn from_function(function: Node<'_>, source: &[u8]) -> Option<Self> {
        // 任意の decorator は関数の呼出し契約を変更できる。
        if function
            .parent()
            .is_some_and(|parent| parent.kind() == "decorated_definition")
        {
            return None;
        }
        Self::from_function_undecorated(function, source)
    }

    fn from_function_undecorated(function: Node<'_>, source: &[u8]) -> Option<Self> {
        let list = function.child_by_field_name("parameters")?;
        let mut parameters: Vec<Parameter> = Vec::new();
        let mut names = HashSet::new();
        let mut positional_only = false;
        let mut keyword_only = false;
        let mut varargs = false;
        let mut kwargs = false;
        let mut seen_default_positional = false;
        let mut cursor = list.walk();
        for child in list.named_children(&mut cursor) {
            match child.kind() {
                "comment" => {}
                "positional_separator" if !positional_only && !keyword_only => {
                    positional_only = true;
                    for param in &mut parameters {
                        param.positional_only = true;
                    }
                }
                "keyword_separator" if !keyword_only => keyword_only = true,
                "list_splat_pattern" if !varargs && !kwargs => {
                    varargs = true;
                    keyword_only = true;
                }
                "dictionary_splat_pattern" if !kwargs => kwargs = true,
                "typed_parameter"
                    if child
                        .named_child(0)
                        .is_some_and(|pattern| pattern.kind() == "list_splat_pattern")
                        && !varargs
                        && !kwargs =>
                {
                    varargs = true;
                    keyword_only = true;
                }
                "typed_parameter"
                    if child
                        .named_child(0)
                        .is_some_and(|pattern| pattern.kind() == "dictionary_splat_pattern")
                        && !kwargs =>
                {
                    kwargs = true;
                }
                "identifier"
                | "typed_parameter"
                | "default_parameter"
                | "typed_default_parameter"
                    if !kwargs =>
                {
                    let name = parameter_name(child, source)?.to_owned();
                    if !names.insert(name.clone()) || parameters.len() >= 64 {
                        return None;
                    }
                    let required = !matches!(
                        child.kind(),
                        "default_parameter" | "typed_default_parameter"
                    );
                    if !keyword_only && required && seen_default_positional {
                        return None;
                    }
                    if !keyword_only && !required {
                        seen_default_positional = true;
                    }
                    parameters.push(Parameter {
                        name,
                        required,
                        positional_only: false,
                        keyword_only,
                    });
                }
                _ => return None,
            }
        }
        Some(Self {
            parameters,
            varargs,
            kwargs,
            bound_receiver: None,
        })
    }

    pub(super) fn accepts_call(&self, call: Node<'_>, source: &[u8]) -> bool {
        let Some(arguments) = call.child_by_field_name("arguments") else {
            return false;
        };
        if arguments.kind() != "argument_list" {
            return false;
        }
        let mut supplied = HashSet::new();
        let mut keyword_names = HashSet::new();
        let mut positional = 0usize;
        let mut seen_keyword = false;
        let mut cursor = arguments.walk();
        for argument in arguments.named_children(&mut cursor) {
            match argument.kind() {
                "comment" => {}
                // 展開される実引数は静的に確定できない。
                "list_splat" | "dictionary_splat" => return false,
                "keyword_argument" => {
                    seen_keyword = true;
                    let Some(name) = argument
                        .child_by_field_name("name")
                        .or_else(|| argument.named_child(0))
                        .and_then(|node| node_text(node, source))
                    else {
                        return false;
                    };
                    if !keyword_names.insert(name) {
                        return false;
                    }
                    if self.bound_receiver.as_deref() == Some(name) {
                        return false;
                    }
                    if let Some(index) = self.parameters.iter().position(|p| p.name == name) {
                        let param = &self.parameters[index];
                        if param.positional_only {
                            if !self.kwargs {
                                return false;
                            }
                        } else if !supplied.insert(index) {
                            return false;
                        }
                    } else if !self.kwargs {
                        return false;
                    }
                }
                _ => {
                    if seen_keyword {
                        return false;
                    }
                    let target = self
                        .parameters
                        .iter()
                        .enumerate()
                        .filter(|(_, param)| !param.keyword_only)
                        .nth(positional)
                        .map(|(index, _)| index);
                    if let Some(index) = target {
                        if !supplied.insert(index) {
                            return false;
                        }
                    } else if !self.varargs {
                        return false;
                    }
                    positional += 1;
                }
            }
        }
        self.parameters
            .iter()
            .enumerate()
            .all(|(index, param)| !param.required || supplied.contains(&index))
    }
}

fn simple_class_base(tree: PythonTree<'_>, class: Node<'_>) -> bool {
    let PythonTree { root, source, .. } = tree;
    let Some(bases) = class.child_by_field_name("superclasses") else {
        return true;
    };
    match node_text(bases, source) {
        Some("(object)") => !tree.rebindings().has_other(class, "object"),
        Some("(Protocol)") => {
            let mut cursor = root.walk();
            root.named_children(&mut cursor).any(|node| {
                node.kind() == "import_from_statement"
                    && node_text(node, source) == Some("from typing import Protocol")
                    && !tree.rebindings().has_other(node, "Protocol")
            })
        }
        _ => false,
    }
}

/// インスタンスの生成か属性の取得を変え得るクラス。クラスの本体のスコープで `__new__`・
/// `__getattribute__` を束縛する (定義・代入・連鎖した代入・`if` の中・メソッドの引数の既定値の
/// 代入式など) クラスと、本体 (メソッドを含む) で属性の `__class__` に代入してインスタンスの
/// クラスを替えるクラス。添字の中で名前を読むだけ (`registry[object.__new__] = 1`) は数えない。
fn class_has_dynamic_hooks(class: Node<'_>, source: &[u8]) -> bool {
    let Some(body) = class.child_by_field_name("body") else {
        return true;
    };
    class_scope_binds_any(body, source, &["__new__", "__getattribute__"])
        || attribute_stores::stores(body, source)
            .attributes
            .contains("__class__")
}

/// クラスの本体 `body` のスコープで、`names` のどれかを束縛するか (定義・代入・連鎖した代入・`if` の中・
/// メソッドの引数の既定値の代入式など。メソッドなどの本体の中と内包表記の変数は数えない)。
fn class_scope_binds_any(body: Node<'_>, source: &[u8], names: &[&str]) -> bool {
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        if names.iter().any(|name| scope_binds(node, source, name)) {
            return true;
        }
        // 内包表記の変数はそのスコープの中だけの束縛で、クラスの本体の内包表記には代入式を
        // 書けない。
        if matches!(
            node.kind(),
            "list_comprehension"
                | "set_comprehension"
                | "dictionary_comprehension"
                | "generator_expression"
        ) {
            continue;
        }
        // 関数・ラムダ・クラスの本体は別のスコープ。引数の既定値・注釈・デコレータ・基底は
        // クラスの本体で評価する。
        let scoped = matches!(
            node.kind(),
            "function_definition" | "lambda" | "class_definition"
        );
        let own_body = node.child_by_field_name("body").map(|body| body.id());
        let mut cursor = node.walk();
        stack.extend(
            node.named_children(&mut cursor)
                .filter(|child| !scoped || Some(child.id()) != own_body),
        );
    }
    false
}

/// `node` 自身が、そのスコープの名前 `name` を束縛するか。代入の対象は識別子だけを数え、属性や添字
/// (`x.name = ...`・`d[name] = ...`) は数えない。
fn scope_binds(node: Node<'_>, source: &[u8], name: &str) -> bool {
    match node.kind() {
        "function_definition" | "class_definition" => node
            .child_by_field_name("name")
            .is_some_and(|child| node_text(child, source) == Some(name)),
        "import_statement" | "import_from_statement" => import_binds_name(node, source, name),
        "global_statement" | "nonlocal_statement" => contains_identifier(node, source, name),
        // `case` の pattern の捕捉だけが束縛になる。`match` の対象と `case` の本体は読むだけか、
        // 別に走査する文。
        "match_statement" => node.child_by_field_name("body").is_some_and(|body| {
            let mut cursor = body.walk();
            body.named_children(&mut cursor)
                .filter(|clause| clause.kind() == "case_clause")
                .any(|clause| {
                    let mut patterns = clause.walk();
                    clause
                        .named_children(&mut patterns)
                        .filter(|pattern| pattern.kind() == "case_pattern")
                        .any(|pattern| pattern_captures(pattern, source, name))
                })
        }),
        _ => attribute_stores::store_targets(node)
            .into_iter()
            .any(|target| target.kind() == "identifier" && node_text(target, source) == Some(name)),
    }
}

/// `case` の pattern が `name` を捕捉するか。捕捉は 1 つの名前の pattern (`case x`)・`*rest`・
/// `**rest`・`as` の対象で、`Point(x=px)` のキーワードや値の pattern (`case Color.RED`) は束縛
/// しない。
fn pattern_captures(pattern: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut stack = vec![pattern];
    while let Some(node) = stack.pop() {
        let captured = match node.kind() {
            "dotted_name" => {
                node.named_child_count() == 1
                    && node
                        .named_child(0)
                        .is_some_and(|part| node_text(part, source) == Some(name))
            }
            "splat_pattern" | "as_pattern_target" => contains_identifier(node, source, name),
            _ => false,
        };
        if captured {
            return true;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    false
}

fn method_contract_for_target(
    dir: &str,
    target_path: &str,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<MethodContract> {
    let (class_name, method_name) = name.split_once('.')?;
    if class_name.is_empty()
        || method_name.is_empty()
        || method_name.contains('.')
        || method_name.starts_with("__")
    {
        return None;
    }
    let target = parsed_ref_file_shared(dir, target_path, caches)?;
    let tree = PyFile::new(target_path, &target);
    if target.lang_id != crate::language::LangId::Python || tree.root.has_error() {
        return None;
    }
    let method = tree.function_named(name)?;
    let body = method
        .parent()
        .filter(|parent| parent.kind() == "block")
        .or_else(|| {
            method
                .parent()
                .filter(|parent| parent.kind() == "decorated_definition")?
                .parent()
        })?;
    let class = body
        .parent()
        .filter(|parent| parent.kind() == "class_definition")?;
    if class
        .parent()
        .is_none_or(|parent| parent.kind() != "module")
        || tree.rebindings().has_other(class, class_name)
    {
        return None;
    }
    // 外部基底クラスのフックや属性解決のカスタマイズは、明示的な call だけでは追えない。
    if !simple_class_base(*tree, class)
        || *caches
            .python_classes
            .dynamic_hooks
            .entry((target_path.to_owned(), class.id()))
            .or_insert_with(|| class_has_dynamic_hooks(class, &target.source))
    {
        return None;
    }
    if body_rebindings(tree, body, caches).has_other(method, method_name) {
        return None;
    }
    let binding = if let Some(decorated) = method
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition")
    {
        let mut cursor = decorated.walk();
        let decorators: Vec<_> = decorated
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "decorator")
            .collect();
        if decorators.len() != 1 {
            return None;
        }
        let decorator = decorators[0].named_child(0)?;
        let name = node_text(decorator, &target.source)?;
        if tree.rebindings().has_other(method, name) {
            return None;
        }
        match name {
            "classmethod" => MethodBinding::Class,
            "staticmethod" => MethodBinding::Static,
            _ => return None,
        }
    } else {
        MethodBinding::Instance
    };
    let full = CallContract::from_function_undecorated(method, &target.source)?;
    // クラスの中の `__x` の引数名は `_クラス名__x` に変換されるので、書いた綴りのキーワード引数で
    // 照合できない。位置専用の引数は名前で渡さない。`_cache__key` のような綴りと、`_` だけの名前の
    // クラスの中の名前は変換されない。
    let mangles = !class_name.trim_start_matches('_').is_empty();
    if mangles
        && full.parameters.iter().any(|parameter| {
            !parameter.positional_only
                && parameter.name.starts_with("__")
                && !parameter.name.ends_with("__")
        })
    {
        return None;
    }
    let bound = if matches!(binding, MethodBinding::Static) {
        None
    } else {
        if full
            .parameters
            .first()
            .is_none_or(|p| !p.required || p.keyword_only)
        {
            return None;
        }
        let mut bound = full.clone();
        let receiver = bound.parameters.remove(0);
        if !receiver.positional_only {
            bound.bound_receiver = Some(receiver.name);
        }
        Some(bound)
    };
    Some(MethodContract {
        full,
        bound,
        binding,
        class_name: class_name.to_owned(),
    })
}

#[derive(Clone, Copy)]
enum ReceiverKind {
    Instance,
    Class,
}

/// 受け手のクラスを定義した場所。
enum ClassOrigin<'tree> {
    /// 呼び出し側のファイルの名前で決まるクラス (ファイル直下の定義か from-import)。メソッドの先頭の
    /// 引数と型注釈の付いた引数 (`exact_class` でない受け手) もここに入る。
    Named,
    /// `import module` で束縛した名前の属性として参照したクラス (値はモジュール名)。
    Module(String),
    /// 受け手を囲む関数の本体に直接書いたクラス定義。
    Nested(Node<'tree>),
}

/// メソッドの先頭の引数か型注釈の付いた引数として決めた受け手の、クラスの手掛かり。受け手は
/// そのクラス (か子孫のクラス) のインスタンスとみなすだけで、クラスをちょうど決めない。
#[derive(Clone, Copy)]
enum ParameterClass<'tree> {
    /// メソッドの先頭の引数。値はメソッドを囲むクラスの定義。
    Enclosing(Node<'tree>),
    /// 型注釈のクラス (`ResolvedReceiver::owner`。ファイル直下の定義か from-import)。
    Annotation,
}

struct ResolvedReceiver<'tree> {
    kind: ReceiverKind,
    owner: String,
    origin: ClassOrigin<'tree>,
    /// 引数として決めた受け手なら、そのクラスの手掛かり (`None` なら受け手のクラスはちょうど `owner`)。
    parameter: Option<ParameterClass<'tree>>,
}

impl ResolvedReceiver<'_> {
    /// 受け手のクラスがちょうど `owner` か (子孫のクラスのインスタンスでありうる引数でないか)。
    fn exact_class(&self) -> bool {
        self.parameter.is_none()
    }
}

/// 受け手のクラスを決めた結果 (`receiver_kind`)。
enum ReceiverClass<'tree> {
    /// 受け手のクラスを決めた。
    Resolved(ResolvedReceiver<'tree>),
    /// 受け手の式にクラスの手掛かりが無い (型の分からない引数など。`receiver_names_class`)。
    Unresolved,
    /// 受け手やメソッドの束縛を変え得る書き換え・反射的な操作・束縛し直しがある
    /// (`receiver_may_be_rebound`) か、受け手の式がクラスを名指すのにそのクラスを決めきれない。
    /// 別のクラスとも、変更対象の束縛の契約で呼ぶとも決めない。
    Unsafe,
}

fn local_class(file: PyFile<'_>, name: &str, caches: &mut ApiClosureCaches) -> bool {
    let key = (file.path.to_owned(), name.to_owned());
    if let Some(found) = caches.python_classes.local_classes.get(&key) {
        return *found;
    }
    #[cfg(test)]
    {
        caches.python_classes.stats.local_class_scans += 1;
    }
    let found = local_class_uncached(file, name);
    caches.python_classes.local_classes.insert(key, found);
    found
}

fn local_class_uncached(file: PyFile<'_>, name: &str) -> bool {
    let PythonTree { root, source, .. } = *file;
    let mut cursor = root.walk();
    let mut matches = root.named_children(&mut cursor).filter(|node| {
        node.kind() == "class_definition"
            && node
                .child_by_field_name("name")
                .is_some_and(|n| node_text(n, source) == Some(name))
    });
    let Some(class) = matches.next() else {
        return false;
    };
    matches.next().is_none()
        && simple_class_base(*file, class)
        && !file.rebindings().has_other(class, name)
        && !class_has_dynamic_hooks(class, source)
}

fn class_has_direct_method(
    file: PyFile<'_>,
    class_name: &str,
    method_name: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let key = (
        file.path.to_owned(),
        class_name.to_owned(),
        method_name.to_owned(),
    );
    if let Some(found) = caches.python_classes.direct_methods.get(&key) {
        return *found;
    }
    let qualified = format!("{class_name}.{method_name}");
    let found = file.function_named(&qualified).is_some_and(|method| {
        method
            .parent()
            .filter(|parent| parent.kind() == "block")
            .is_some_and(|body| {
                body.parent()
                    .is_some_and(|parent| parent.kind() == "class_definition")
                    && !body_rebindings(file, body, caches).has_other(method, method_name)
            })
    });
    caches.python_classes.direct_methods.insert(key, found);
    found
}

fn imported_class(
    file: PyFile<'_>,
    dir: &str,
    name: &str,
    method: Option<&str>,
    caches: &mut ApiClosureCaches,
) -> bool {
    let key = (
        file.path.to_owned(),
        name.to_owned(),
        method.map(str::to_owned),
    );
    if let Some(found) = caches.python_classes.imported_classes.get(&key) {
        return *found;
    }
    #[cfg(test)]
    {
        caches.python_classes.stats.imported_class_scans += 1;
    }
    let found = imported_class_uncached(file, dir, name, method, caches);
    caches.python_classes.imported_classes.insert(key, found);
    found
}

/// `name` をファイル直下の from-import (`from module import name`) だけで束縛し、そのモジュールの
/// 直下に単純なクラス `name` があるか。モジュールの属性のクラス (`module_class`) と同じく、
/// モジュールを workspace から正確に解決でき (`.pyi`・root の外・親のパッケージの初期化子・staged の
/// snapshot が書き出さなかった要素は `python_module_path::resolve_in_view` が確かめる)、定義元の
/// ファイルがモジュールの探索を変えないことを確かめる。root と `src` の直下以外の同じ名前の
/// モジュールに隠れ得るなら決めない (`module_shadowed`)。`__main__` のような特殊な名前のモジュールは、
/// ディスク上のファイルではなく実行中のスクリプトを指し得るので決めない (`module_alias` と同じ)。
/// 同じ import 文の中の束縛し直し (`ClassImport::rebound`) は、クラスを決めたうえで受け手の確認
/// (`receiver_may_be_rebound`) が信用しない。
fn imported_class_uncached(
    file: PyFile<'_>,
    dir: &str,
    name: &str,
    method: Option<&str>,
    caches: &mut ApiClosureCaches,
) -> bool {
    class_import_module(file, name, caches).is_some_and(|import| {
        !import.module.split('.').any(dunder)
            && !module_shadowed(dir, &import.module, caches)
            && module_class(dir, &import.module, name, method, caches)
    })
}

fn known_class(file: PyFile<'_>, dir: &str, name: &str, caches: &mut ApiClosureCaches) -> bool {
    local_class(file, name, caches) || imported_class(file, dir, name, None, caches)
}

fn known_other_method(
    file: PyFile<'_>,
    dir: &str,
    class_name: &str,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    (local_class(file, class_name, caches)
        && class_has_direct_method(file, class_name, method, caches))
        || imported_class(file, dir, class_name, Some(method), caches)
}

/// クラス `class_name` が `method` を本体に直接定義し、基底が無いか `(object)` だけか。
fn ordinary_direct_method(
    file: PyFile<'_>,
    class_name: &str,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let qualified = format!("{class_name}.{method}");
    let ordinary = file
        .function_named(&qualified)
        .and_then(|m| m.parent())
        .filter(|n| n.kind() == "block")
        .and_then(|n| n.parent())
        .is_some_and(|class| {
            class
                .child_by_field_name("superclasses")
                .is_none_or(|n| node_text(n, file.source) == Some("(object)"))
        });
    ordinary && class_has_direct_method(file, class_name, method, caches)
}

/// `node` を評価するスコープがクラスの本体か。クラスの本体の名前は、メタクラスの `__prepare__` が
/// 用意する名前空間から先に引くので、外側の束縛では決まらない。関数とラムダの本体だけが独自の
/// スコープで、メソッドの引数の既定値・注釈・デコレータはクラスの本体で評価する。
fn scope_is_class_body(node: Node<'_>) -> bool {
    let mut child = node;
    let mut current = node.parent();
    while let Some(parent) = current {
        let in_body = parent
            .child_by_field_name("body")
            .is_some_and(|body| body.id() == child.id());
        match parent.kind() {
            "function_definition" | "lambda" if in_body => return false,
            "class_definition" if in_body => return true,
            _ => {}
        }
        child = parent;
        current = parent.parent();
    }
    false
}

/// クラスの中で `_クラス名__x` に変換される名前 (`__x`) か、変換後の綴り (`_C__x`) でありうる名前。
/// 末尾に `__` の付く名前は変換されず、変換の結果にもならない。書いた綴りと変換後の綴りの束縛を
/// 突き合わせられない。
pub(crate) fn mangling_sensitive(name: &str) -> bool {
    !name.ends_with("__")
        && (name.starts_with("__") || (name.starts_with('_') && name.contains("__")))
}

/// クラスの中の `__x` を変換した後の綴り (`_C__x`) でありうる名前。先頭の `_` は 1 つで、途中に
/// `__` を含み、末尾に `__` が付かない。クラスの外の変数でも、内側のクラスの `nonlocal __x` が
/// この綴りで束縛し直し得る。
fn mangled_spelling(name: &str) -> bool {
    mangling_sensitive(name) && !name.starts_with("__")
}

/// 前後に `__` の付く特殊な名前。メソッドの中の `__class__` はクラスを指す暗黙の束縛になる。
fn dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

/// `node` がクラスの本体の中 (メソッドの中を含む) にあるか。名前の変換はクラスの中だけで起きる。
fn inside_class(node: Node<'_>) -> bool {
    let mut child = node;
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "class_definition"
            && parent
                .child_by_field_name("body")
                .is_some_and(|body| body.id() == child.id())
        {
            return true;
        }
        child = parent;
        current = parent.parent();
    }
    false
}

/// `node` を本体に含む関数の引数が `name` を隠すか。引数の既定値・注釈・デコレータは関数の外で
/// 評価するので、その関数の引数は数えない。
fn shadowed_by_parameter(node: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut child = node;
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "function_definition"
            && parent
                .child_by_field_name("body")
                .is_some_and(|body| body.id() == child.id())
            && parameter_named(parent, source, name)
        {
            return true;
        }
        child = parent;
        current = parent.parent();
    }
    false
}

/// `site` の位置で識別子 `name` が指すクラス。囲む関数の本体のクラス定義は、その関数の中で
/// ファイルの名前を隠すので先に見る。`site` を本体に含む関数の引数が名前を隠すときは決めない。
/// クラスの本体で評価する名前 (メタクラスの `__prepare__` が用意し得る) は `receiver_may_be_rebound`
/// が受け手ごとに確かめる。
fn class_named<'tree>(
    site: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<ClassOrigin<'tree>> {
    if let Some(class) = nested_class(site, file, name, caches) {
        return Some(ClassOrigin::Nested(class));
    }
    (!shadowed_by_parameter(site, file.source, name) && known_class(file, dir, name, caches))
        .then_some(ClassOrigin::Named)
}

/// `site` を囲む関数の本体に直接書いた、`site` より前の単純なクラス定義 `name`。
fn nested_class<'tree>(
    site: Node<'tree>,
    file: PyFile<'tree>,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<Node<'tree>> {
    let function = enclosing_function(site)?;
    let body = function.child_by_field_name("body")?;
    let key = (file.path.to_owned(), function.id(), name.to_owned());
    let start = match caches.python_classes.nested_classes.get(&key) {
        Some(found) => *found,
        None => {
            let found =
                nested_class_uncached(function, body, file.source, name).map(|c| c.start_byte());
            caches.python_classes.nested_classes.insert(key, found);
            found
        }
    }?;
    let mut cursor = body.walk();
    let class = body
        .named_children(&mut cursor)
        .find(|statement| statement.start_byte() == start)?;
    (class.end_byte() <= site.start_byte()).then_some(class)
}

/// 関数の中のほかの束縛 (引数・代入・import・global / nonlocal の宣言など) があれば決めない。
/// 基底・メタクラス・デコレータの無い、生成と属性の取得を変えないクラスに限る。
fn nested_class_uncached<'tree>(
    function: Node<'tree>,
    body: Node<'tree>,
    source: &[u8],
    name: &str,
) -> Option<Node<'tree>> {
    if parameter_named(function, source, name) {
        return None;
    }
    let mut cursor = body.walk();
    let class = body.named_children(&mut cursor).find(|statement| {
        statement.kind() == "class_definition"
            && statement
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))
                == Some(name)
    })?;
    (class
        .child_by_field_name("superclasses")
        .is_none_or(|bases| bases.named_child_count() == 0)
        && !has_other_binding(function, class, source, name)
        && nested_class_body_is_simple(class, source)
        && !class_has_dynamic_hooks(class, source))
    .then_some(class)
}

/// 関数の中のクラスの本体が、docstring・`pass`・デコレータの無いメソッドの定義・名前へのリテラルの
/// 代入だけか。特殊な名前は、定義なら `__init__`、代入なら `__slots__`・`__doc__` だけを許す。
/// クラスの属性の値は `__set_name__` でクラスを書き換え得るので、呼び出しを含む値は許さない。
fn nested_class_body_is_simple(class: Node<'_>, source: &[u8]) -> bool {
    let Some(body) = class.child_by_field_name("body") else {
        return false;
    };
    let special = |name: &str| name.starts_with("__") && name.ends_with("__");
    let mut cursor = body.walk();
    body.named_children(&mut cursor)
        .all(|statement| match statement.kind() {
            "comment" | "pass_statement" => true,
            "function_definition" => statement
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))
                .is_some_and(|name| !special(name) || name == "__init__"),
            "expression_statement" => {
                statement
                    .named_child(0)
                    .is_some_and(|expression| match expression.kind() {
                        "assignment" => {
                            expression
                                .child_by_field_name("left")
                                .filter(|left| left.kind() == "identifier")
                                .and_then(|left| node_text(left, source))
                                .is_some_and(|name| {
                                    !special(name) || matches!(name, "__slots__" | "__doc__")
                                })
                                && expression
                                    .child_by_field_name("right")
                                    .is_none_or(literal_value)
                        }
                        _ => literal_value(expression),
                    })
            }
            _ => false,
        })
}

/// 呼び出しや名前を含まないリテラル (数・文字列・真偽値・`None` と、それだけを並べた入れ物)。
fn literal_value(node: Node<'_>) -> bool {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if current.is_extra() {
            continue;
        }
        match current.kind() {
            "integer" | "float" | "true" | "false" | "none" | "string_start" | "string_content"
            | "string_end" | "escape_sequence" => {}
            "string"
            | "concatenated_string"
            | "list"
            | "tuple"
            | "set"
            | "dictionary"
            | "pair"
            | "parenthesized_expression"
            | "unary_operator" => {
                let mut cursor = current.walk();
                stack.extend(current.named_children(&mut cursor));
            }
            _ => return false,
        }
    }
    true
}

/// 関数の中で定義したクラスの本体に、`method` を直接定義しているか。
fn nested_class_has_direct_method(
    class: Node<'_>,
    file: PyFile<'_>,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let Some(body) = class.child_by_field_name("body") else {
        return false;
    };
    body_rebindings(file, body, caches)
        .only_definition(file.root, method)
        .and_then(|definition| definition.parent())
        .is_some_and(|parent| parent.id() == body.id())
}

/// `name` をファイル直下の 1 項目だけの `import module` か `import module as name` で束縛し、
/// ほかで束縛せず、`name.属性` の読み取りにしか使わなければ、そのモジュール名。
/// モジュールの探索を動的に変えるファイルでは決めない。
fn module_alias(file: PyFile<'_>, name: &str, caches: &mut ApiClosureCaches) -> Option<String> {
    let key = (file.path.to_owned(), name.to_owned());
    if let Some(found) = caches.python_classes.module_aliases.get(&key) {
        return found.clone();
    }
    let found = module_alias_uncached(file, name, caches);
    caches
        .python_classes
        .module_aliases
        .insert(key, found.clone());
    found
}

fn module_alias_uncached(
    file: PyFile<'_>,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<String> {
    let PythonTree { root, source, .. } = *file;
    if module_lookup_is_dynamic(file, caches) || !alias_only_reads_attributes(root, source, name) {
        return None;
    }
    let mut found = None;
    let mut cursor = root.walk();
    let statements: Vec<_> = root.named_children(&mut cursor).collect();
    for statement in statements {
        if statement.kind() != "import_statement" || !import_binds_name(statement, source, name) {
            continue;
        }
        if found.is_some() {
            return None;
        }
        // `import stages as pkg, pkg.child` の後の項目は前の項目の束縛を書き換えるので、
        // 1 項目だけの文に限る。`import a.b` は `a` を束縛するので、名前全体が一致する場合だけ。
        let mut names = statement.walk();
        let items: Vec<_> = statement
            .named_children(&mut names)
            .filter(|item| item.kind() != "comment")
            .collect();
        let [item] = items[..] else {
            return None;
        };
        let module = match item.kind() {
            "dotted_name" if node_text(item, source) == Some(name) => item,
            "aliased_import" => item.child_by_field_name("name")?,
            _ => return None,
        };
        found = Some((statement, node_text(module, source)?.to_owned()));
    }
    let (statement, module) = found?;
    // `__main__` のような特殊な名前のモジュールは、ディスク上のファイルではなく実行中のモジュールを指し得る。
    (!module.split('.').any(dunder)
        && !file.rebindings().has_other(statement, name)
        && !module_imported_elsewhere(root, statement, source, &module))
    .then_some(module)
}

/// `module` (かその親のパッケージや子のモジュール) を、`except` の文のほかでも import しているか。
/// 同じモジュールの別の名前 (`import helpers as alt`・`import pkg` の `pkg.impl`) を通すと、
/// 別名の読み取りだけの検査を通らずにモジュールの属性を書き換えられる。相対 import は末尾の名前で
/// 比べる。
fn module_imported_elsewhere(
    root: Node<'_>,
    except: Node<'_>,
    source: &[u8],
    module: &str,
) -> bool {
    let related = |imported: &str| {
        imported == module
            || imported.starts_with(&format!("{module}."))
            || module.starts_with(&format!("{imported}."))
    };
    let last = module.rsplit('.').next().unwrap_or(module);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.id() != except.id() {
            match node.kind() {
                "import_statement" => {
                    // 別名の無い `import pkg.sibling` は先頭のパッケージ `pkg` を束縛する。
                    let first = module.split('.').next().unwrap_or(module);
                    let mut cursor = node.walk();
                    if node.named_children(&mut cursor).any(|item| {
                        if item.kind() == "aliased_import" {
                            item.child_by_field_name("name")
                                .and_then(|n| node_text(n, source))
                                .is_some_and(related)
                        } else {
                            node_text(item, source).is_some_and(|imported| {
                                related(imported) || imported.split('.').next() == Some(first)
                            })
                        }
                    }) {
                        return true;
                    }
                }
                "import_from_statement" => {
                    let from = node.child_by_field_name("module_name");
                    let package = from.and_then(|n| node_text(n, source)).unwrap_or_default();
                    let relative = from.is_none_or(|n| n.kind() == "relative_import");
                    let mut cursor = node.walk();
                    let imported_module = node
                        .named_children(&mut cursor)
                        .filter(|item| Some(item.id()) != from.map(|n| n.id()))
                        .any(|item| {
                            let name = if item.kind() == "aliased_import" {
                                item.child_by_field_name("name")
                            } else {
                                Some(item)
                            };
                            // `from stages import Joiner` はクラスを束縛するだけなので、
                            // モジュールそのものか親のパッケージを束縛する場合だけ数える。
                            match name.and_then(|n| node_text(n, source)) {
                                _ if item.kind() == "wildcard_import" => {
                                    relative || related(package)
                                }
                                Some(name) if relative => name == last,
                                Some(name) => {
                                    let full = format!("{package}.{name}");
                                    full == module || module.starts_with(&format!("{full}."))
                                }
                                None => true,
                            }
                        });
                    if imported_module {
                        return true;
                    }
                }
                _ => {}
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    false
}

/// ファイルの中の識別子 `name` が、import 文を除いて、特殊な名前でない属性の読み取り
/// (`name.属性`) の受け手にしか現れないか。`monkeypatch.setattr(name, ...)` のようにモジュール
/// そのものを値として渡すと、属性を書き換え得る。
fn alias_only_reads_attributes(root: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            // import 文の名前は束縛 (`Rebindings::has_other` で数える) かモジュールの経路。
            "import_statement" | "import_from_statement" => continue,
            "identifier" if node_text(node, source) == Some(name) => {
                let Some(parent) = node.parent() else {
                    return false;
                };
                let field = |field: &str| {
                    parent
                        .child_by_field_name(field)
                        .is_some_and(|child| child.id() == node.id())
                };
                let member = parent.kind() == "attribute" && field("attribute");
                let keyword = parent.kind() == "keyword_argument" && field("name");
                let read = parent.kind() == "attribute"
                    && field("object")
                    && parent
                        .child_by_field_name("attribute")
                        .and_then(|attribute| node_text(attribute, source))
                        .is_some_and(|attribute| !attribute.starts_with("__"));
                if !(member || keyword || read) {
                    return false;
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    true
}

/// workspace から正確に解決したモジュールのファイル。親のパッケージの初期化が作用を持たないことと、
/// staged の snapshot が書き出さなかった要素が解決を変え得ないことも確かめる
/// (`python_module_path::resolve_in_view`)。
fn resolved_module_path(dir: &str, module: &str, caches: &mut ApiClosureCaches) -> Option<String> {
    caches
        .python_module_paths
        .entry(module.to_owned())
        .or_insert_with(|| super::python_module_path::resolve_in_view(dir, module))
        .clone()
}

/// `dir` からの相対パスか絶対パスの実体。
fn workspace_canonical(dir: &str, path: &str) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(path);
    std::fs::canonicalize(if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::Path::new(dir).join(path)
    })
    .ok()
}

/// モジュール (ドット区切りの名前) の定義ファイルの直下に、単純なクラス `name` があるか。
/// `method` を渡すと、そのクラスが基底を持たずに本体に直接定義したメソッドであることも確かめる。
fn module_class(
    dir: &str,
    module: &str,
    name: &str,
    method: Option<&str>,
    caches: &mut ApiClosureCaches,
) -> bool {
    let key = (
        module.to_owned(),
        name.to_owned(),
        method.map(str::to_owned),
    );
    if let Some(found) = caches.python_classes.module_classes.get(&key) {
        return *found;
    }
    let found = module_class_uncached(dir, module, name, method, caches);
    caches.python_classes.module_classes.insert(key, found);
    found
}

fn module_class_uncached(
    dir: &str,
    module: &str,
    name: &str,
    method: Option<&str>,
    caches: &mut ApiClosureCaches,
) -> bool {
    let Some(path) = resolved_module_path(dir, module, caches) else {
        return false;
    };
    let Some(module_file) = parsed_ref_file_shared(dir, &path, caches) else {
        return false;
    };
    if module_file.source.len() > 1_000_000
        || module_file.lang_id != crate::language::LangId::Python
        || module_file.tree.root_node().has_error()
    {
        return false;
    }
    let module = PyFile::new(&path, &module_file);
    !module_lookup_is_dynamic(module, caches)
        && local_class(module, name, caches)
        && method.is_none_or(|m| ordinary_direct_method(module, name, m, caches))
}

/// `module.Class` (`module` は `module_alias` の名前) が指す、定義元のモジュール直下の単純なクラス。
fn module_attribute_class<'tree>(
    attribute: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    caches: &mut ApiClosureCaches,
) -> Option<(String, ClassOrigin<'tree>)> {
    let object = attribute.child_by_field_name("object")?;
    let member = attribute.child_by_field_name("attribute")?;
    if object.kind() != "identifier" || member.kind() != "identifier" {
        return None;
    }
    let alias = node_text(object, file.source)?;
    let class = node_text(member, file.source)?;
    if [alias, class]
        .iter()
        .any(|name| mangling_sensitive(name) || dunder(name))
    {
        return None;
    }
    let module = module_alias(file, alias, caches)?;
    module_class(dir, &module, class, None, caches)
        .then(|| (class.to_owned(), ClassOrigin::Module(module)))
}

/// `callee(...)` で作るインスタンスのクラス。
fn constructor_class<'tree>(
    callee: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    caches: &mut ApiClosureCaches,
) -> Option<(String, ClassOrigin<'tree>)> {
    match callee.kind() {
        "identifier" => {
            let name = node_text(callee, file.source)?;
            if dunder(name) || inside_class(callee) && mangling_sensitive(name) {
                return None;
            }
            Some((
                name.to_owned(),
                class_named(callee, file, dir, name, caches)?,
            ))
        }
        "attribute" => module_attribute_class(callee, file, dir, caches),
        _ => None,
    }
}

/// 受け手のクラスが `method` を本体に直接定義しているか。クラスを定義した場所ごとに確かめる。
fn receiver_has_direct_method(
    receiver: &ResolvedReceiver<'_>,
    file: PyFile<'_>,
    dir: &str,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    match &receiver.origin {
        ClassOrigin::Named => known_other_method(file, dir, &receiver.owner, method, caches),
        ClassOrigin::Module(module) => {
            module_class(dir, module, &receiver.owner, Some(method), caches)
        }
        ClassOrigin::Nested(class) => nested_class_has_direct_method(*class, file, method, caches),
    }
}

/// 受け手のクラスが変更対象のクラスと別のクラスか。ファイルの名前で決めたクラスは名前で比べ、
/// モジュールの属性のクラスは定義したファイルでも比べる。関数の中のクラスは、ファイル直下の
/// 変更対象のクラスではない。
fn distinct_from_target(
    receiver: &ResolvedReceiver<'_>,
    target_class: &str,
    target_path: &str,
    dir: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    match &receiver.origin {
        ClassOrigin::Named => receiver.owner != target_class,
        ClassOrigin::Nested(_) => true,
        ClassOrigin::Module(module) => {
            receiver.owner != target_class
                || resolved_module_path(dir, module, caches).is_some_and(|path| {
                    match (
                        workspace_canonical(dir, &path),
                        workspace_canonical(dir, target_path),
                    ) {
                        (Some(origin), Some(target)) => origin != target,
                        _ => false,
                    }
                })
        }
    }
}

/// ファイルの名前で決めたクラスを、変更対象のファイル以外で定義しているか (ファイル直下の定義は
/// 呼び出し側のファイル、from-import は解決したモジュールのファイル)。`distinct_from_target` は
/// このクラスを名前だけで比べるので、同じ名前の別のファイルのクラスはここで見分ける。
fn named_class_defined_elsewhere(
    receiver: &ResolvedReceiver<'_>,
    file: PyFile<'_>,
    dir: &str,
    target_path: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    if !matches!(receiver.origin, ClassOrigin::Named) {
        return false;
    }
    let origin = if local_class(file, &receiver.owner, caches) {
        Some(file.path.to_owned())
    } else {
        class_import_module(file, &receiver.owner, caches)
            .and_then(|import| resolved_module_path(dir, &import.module, caches))
    };
    let Some(origin) = origin else {
        return true;
    };
    origin != target_path
        && match (
            workspace_canonical(dir, &origin),
            workspace_canonical(dir, target_path),
        ) {
            (Some(origin), Some(target)) => origin != target,
            _ => true,
        }
}

fn enclosing_function(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "function_definition" {
            return Some(parent);
        }
        current = parent.parent();
    }
    None
}

/// `node` を本体に含む、最も内側の関数。引数の既定値・注釈・戻り値の注釈は関数の外で評価するので、
/// そこにある `node` には、その関数の引数や本体の束縛を使わない (`None`)。
fn function_with_body(node: Node<'_>) -> Option<Node<'_>> {
    let function = enclosing_function(node)?;
    let body = function.child_by_field_name("body")?;
    (body.start_byte() <= node.start_byte() && node.end_byte() <= body.end_byte())
        .then_some(function)
}

fn parameter_named(function: Node<'_>, source: &[u8], name: &str) -> bool {
    let Some(parameters) = function.child_by_field_name("parameters") else {
        return false;
    };
    let mut cursor = parameters.walk();
    parameters
        .named_children(&mut cursor)
        .any(|parameter| parameter_name(parameter, source) == Some(name))
}

fn parameter_in_enclosing_scopes(node: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "function_definition" && parameter_named(parent, source, name) {
            return true;
        }
        current = parent.parent();
    }
    false
}

fn local_constructor_binding<'tree>(
    receiver: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<(String, ClassOrigin<'tree>)> {
    let source = file.source;
    let function = function_with_body(receiver)?;
    if parameter_named(function, source, name) {
        return None;
    }
    let body = function.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let statements: Vec<_> = body.named_children(&mut cursor).collect();
    statements.into_iter().find_map(|statement| {
        let assignment = if statement.kind() == "expression_statement" {
            statement.named_child(0)
        } else {
            Some(statement)
        };
        let assignment = assignment?;
        if assignment.kind() != "assignment"
            || assignment.end_byte() > receiver.start_byte()
            || assignment.child_by_field_name("left").is_none_or(|left| {
                left.kind() != "identifier" || node_text(left, source) != Some(name)
            })
        {
            return None;
        }
        let value = assignment.child_by_field_name("right")?;
        let constructor = value.child_by_field_name("function")?;
        if value.kind() != "call" || file.rebindings().has_other(assignment, name) {
            return None;
        }
        constructor_class(constructor, file, dir, caches)
    })
}

/// `has_other_binding(function, function, ..)` (関数の中の引数以外の束縛) を関数ごとに 1 回だけ計算する。
fn function_rebinds_name(
    file: PyFile<'_>,
    function: Node<'_>,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let key = (file.path.to_owned(), function.id(), name.to_owned());
    if let Some(found) = caches.python_classes.scope_bindings.get(&key) {
        return *found;
    }
    let found = has_other_binding(function, function, file.source, name);
    caches.python_classes.scope_bindings.insert(key, found);
    found
}

fn parameter_receiver_kind<'tree>(
    receiver: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    caches: &mut ApiClosureCaches,
) -> Option<ResolvedReceiver<'tree>> {
    let source = file.source;
    let name = node_text(receiver, source)?;
    // 引数の既定値・注釈の `j` は、その関数の引数ではなく外側の名前を引く。
    let function = function_with_body(receiver)?;
    if function_rebinds_name(file, function, name, caches) {
        return None;
    }
    let parameters = function.child_by_field_name("parameters")?;
    let mut cursor = parameters.walk();
    let params: Vec<_> = parameters
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment")
        .collect();
    for (index, parameter) in params.iter().enumerate() {
        if parameter_name(*parameter, source) != Some(name) {
            continue;
        }
        if index == 0
            && function.parent().is_some_and(|p| p.kind() == "block")
            && function
                .parent()
                .and_then(|p| p.parent())
                .is_some_and(|p| p.kind() == "class_definition")
        {
            let class = function.parent()?.parent()?;
            // デコレータの無い暗黙の classmethod・staticmethod の先頭の引数はクラスになる。
            let method_name = function
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source));
            if matches!(
                method_name,
                Some("__init_subclass__" | "__class_getitem__" | "__new__")
            ) {
                return None;
            }
            let owner = class
                .child_by_field_name("name")
                .and_then(|n| node_text(n, source))?;
            return Some(ResolvedReceiver {
                kind: ReceiverKind::Instance,
                owner: owner.to_owned(),
                origin: ClassOrigin::Named,
                parameter: Some(ParameterClass::Enclosing(class)),
            });
        }
        if parameter.kind() == "typed_parameter" {
            let annotation = parameter.child_by_field_name("type")?.named_child(0)?;
            if annotation.kind() == "identifier"
                && known_class(file, dir, node_text(annotation, source)?, caches)
            {
                return Some(ResolvedReceiver {
                    kind: ReceiverKind::Instance,
                    owner: node_text(annotation, source)?.to_owned(),
                    origin: ClassOrigin::Named,
                    parameter: Some(ParameterClass::Annotation),
                });
            }
        }
    }
    None
}

/// クラスまたは同じファイルの基底が属性の探索を差し替えるか、基底からメタクラスと分かるか。
fn class_changes_parameter_binding(class: Node<'_>, file: PyFile<'_>) -> bool {
    let mut pending = vec![class];
    let mut seen = HashSet::new();
    while let Some(class) = pending.pop() {
        if !seen.insert(class.id()) {
            continue;
        }
        if class.child_by_field_name("body").is_none_or(|body| {
            class_scope_binds_any(body, file.source, &["__getattr__", "__getattribute__"])
        }) {
            return true;
        }
        let Some(bases) = class.child_by_field_name("superclasses") else {
            continue;
        };
        let mut cursor = bases.walk();
        for base in bases.named_children(&mut cursor) {
            let name = match base.kind() {
                "identifier" => node_text(base, file.source),
                "attribute" => base
                    .child_by_field_name("attribute")
                    .and_then(|member| node_text(member, file.source)),
                // `metaclass=...` などのキーワードは基底ではない。
                _ => None,
            };
            match name {
                Some("type" | "ABCMeta" | "EnumMeta" | "EnumType") => return true,
                Some(name) => pending.extend(top_level_class(file.root, file.source, name)),
                None => {}
            }
        }
    }
    false
}

/// ファイル直下の class 定義 `name` (最初のもの)。
fn top_level_class<'tree>(root: Node<'tree>, source: &[u8], name: &str) -> Option<Node<'tree>> {
    let mut cursor = root.walk();
    root.named_children(&mut cursor).find(|node| {
        node.kind() == "class_definition"
            && node
                .child_by_field_name("name")
                .is_some_and(|n| node_text(n, source) == Some(name))
    })
}

/// `receiver.method(...)` の受け手のクラス。決めたクラスは、どの経路でも受け手の正体を変え得る書き方が
/// 無い場合に限る (`receiver_may_be_rebound`)。書き換えがあると、受け手がクラスそのものやほかの
/// クラスのインスタンスになり、メソッドがインスタンスの属性 (素の関数) に替わり得るので、別のクラスと
/// みなす場合だけでなく、変更対象への呼び出しとして引数を照合する場合も確かめる。
///
/// クラスを決めきれない受け手のうち、式がクラスを名指すもの (`receiver_names_class`) は `Unsafe` にする。
/// 別のクラスのメソッドの呼び出しかもしれず、staticmethod・classmethod の契約に見かけの引数が合って
/// 変更対象の呼び出しと数えると、ほかに呼び出しが無い変更まで閉じる (基点の解決なら別のクラスと決めて
/// 除外した呼び出しを含む)。`Unresolved` (契約で照合する) は、式にクラスの手掛かりが無い受け手に限る。
fn receiver_kind<'tree>(
    receiver: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> ReceiverClass<'tree> {
    let Some(resolved) = resolve_receiver(receiver, file, dir, caches) else {
        return if receiver_names_class(receiver, file, caches) {
            ReceiverClass::Unsafe
        } else {
            ReceiverClass::Unresolved
        };
    };
    if receiver_may_be_rebound(receiver, &resolved, file, dir, method, caches) {
        ReceiverClass::Unsafe
    } else {
        ReceiverClass::Resolved(resolved)
    }
}

/// ファイルの中で名前を束縛する文の種類 (`name_clues`)。
#[derive(Clone, Copy, Default)]
struct NameClues {
    /// class 定義か from-import の項目で束縛する (クラスを指し得る)。
    class: bool,
    /// import 文か from-import の項目で束縛する (モジュールを指し得る)。
    imported: bool,
}

/// ファイルのどこかで `name` を class 定義・from-import の項目・import 文で束縛するか。
/// (ファイル, 名前) ごとに 1 回だけ走査する。
fn name_clues(file: PyFile<'_>, name: &str, caches: &mut ApiClosureCaches) -> NameClues {
    let key = (file.path.to_owned(), name.to_owned());
    if let Some(found) = caches.python_classes.name_clues.get(&key) {
        return *found;
    }
    let source = file.source;
    let mut clues = NameClues::default();
    let mut stack = vec![file.root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "class_definition"
                if node
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(n, source) == Some(name)) =>
            {
                clues.class = true;
            }
            "import_from_statement" => {
                let module = node.child_by_field_name("module_name").map(|m| m.id());
                let mut cursor = node.walk();
                let binds = node
                    .named_children(&mut cursor)
                    .filter(|item| Some(item.id()) != module)
                    .any(|item| match item.kind() {
                        "dotted_name" => node_text(item, source) == Some(name),
                        "aliased_import" => item
                            .child_by_field_name("alias")
                            .is_some_and(|alias| node_text(alias, source) == Some(name)),
                        _ => false,
                    });
                if binds {
                    clues.class = true;
                    clues.imported = true;
                }
            }
            "import_statement" if import_binds_name(node, source, name) => {
                clues.imported = true;
            }
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    caches.python_classes.name_clues.insert(key, clues);
    clues
}

/// 識別子 `name` (`site` の位置) がクラスを指し得るか。ファイルの中の class 定義か from-import の項目で
/// 束縛した名前と、メソッドの中の暗黙の `__class__`。
fn name_may_be_class(
    site: Node<'_>,
    file: PyFile<'_>,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    (name == "__class__" && inside_class(site)) || name_clues(file, name, caches).class
}

/// 呼び出しの関数 `callee` がクラスを名指し得るか。クラスを指し得る名前 (`Loader()`) か、import した
/// 名前の属性 (`stages.Loader()`・`pkg.mod.Loader()`)。
fn callee_names_class(callee: Node<'_>, file: PyFile<'_>, caches: &mut ApiClosureCaches) -> bool {
    match callee.kind() {
        "identifier" => node_text(callee, file.source)
            .is_none_or(|name| name_may_be_class(callee, file, name, caches)),
        "attribute" => {
            // 属性の連鎖は入力次第で長くなるため、再帰せずループで先頭へ辿る。
            let mut object = callee;
            while object.kind() == "attribute" {
                let Some(next) = object.child_by_field_name("object") else {
                    return false;
                };
                object = next;
            }
            object.kind() == "identifier"
                && node_text(object, file.source)
                    .is_some_and(|name| name_clues(file, name, caches).imported)
        }
        _ => false,
    }
}

/// 受け手の式がクラスを名指しているか。クラスを指し得る名前 (`Loader`) とコンストラクタの呼び出し
/// (`Loader()`・`stages.Loader()`) と、受け手を本体に含む関数の本体 (関数の外ならファイル直下) で受け手
/// より前にそれらを代入した変数 (`loader = Loader()`)。
fn receiver_names_class(
    receiver: Node<'_>,
    file: PyFile<'_>,
    caches: &mut ApiClosureCaches,
) -> bool {
    let source = file.source;
    match receiver.kind() {
        "call" => receiver
            .child_by_field_name("function")
            .is_none_or(|callee| callee_names_class(callee, file, caches)),
        "identifier" => {
            let Some(name) = node_text(receiver, source) else {
                return true;
            };
            if name_may_be_class(receiver, file, name, caches) {
                return true;
            }
            let scope = match function_with_body(receiver) {
                Some(function) => function.child_by_field_name("body"),
                None => Some(file.root),
            };
            let Some(scope) = scope else {
                return false;
            };
            let mut cursor = scope.walk();
            let values: Vec<_> = scope
                .named_children(&mut cursor)
                .filter_map(|statement| {
                    if statement.kind() == "expression_statement" {
                        statement.named_child(0)
                    } else {
                        Some(statement)
                    }
                })
                .filter(|assignment| {
                    assignment.kind() == "assignment"
                        && assignment.end_byte() <= receiver.start_byte()
                        && assignment.child_by_field_name("left").is_some_and(|left| {
                            left.kind() == "identifier" && node_text(left, source) == Some(name)
                        })
                })
                .filter_map(|assignment| assignment.child_by_field_name("right"))
                .collect();
            values.into_iter().any(|value| match value.kind() {
                "call" => value
                    .child_by_field_name("function")
                    .is_none_or(|callee| callee_names_class(callee, file, caches)),
                "identifier" => node_text(value, source)
                    .is_none_or(|class| name_may_be_class(value, file, class, caches)),
                _ => false,
            })
        }
        _ => false,
    }
}

/// `resolve_receiver` で決めた受け手の正体を、実行時の書き換えが変え得るか。次のどれかがあれば変え得る
/// とする。
///
/// - 受け手をクラスの本体 (メソッドの引数の既定値・デコレータを含む) で評価する。名前はメタクラスの
///   `__prepare__` が用意する名前空間から先に引く
/// - 受け手の変数の名前が変換を受け得る。ファイルの名前で決めたクラスの受け手は、クラスの外なら
///   変換後の綴り (`_C__x`) だけを数える (内側のクラスの `nonlocal __x` が束縛し直し得る。`__x` は
///   内側のクラスからは書けない)。クラスの中の変換を受け得る名前は `resolve_receiver` が決めない
/// - 呼び出し側のファイルに、名前を書かずに名前空間などを読み書きする操作か、NFKC で同じ名前になり
///   得る ASCII 以外の識別子がある (`attribute_stores::reflective_names`。`ｊ = Joiner` のように
///   綴りの違う名前で引数やクラスの名前を束縛し直す形もここで数える)
/// - 呼び出し側のファイルに、呼び出し先を変え得る属性の書き換えがある (別名を通した
///   `alias.__class__ = ...`・`alias.step = ...` など。`attribute_stores::rebinds_call_target`)
/// - クラスの名前を同じ import 文のほかの項目が束縛し直す (`from stages import Loader, Joiner as Loader`)
/// - クラスを別のモジュールから引く (`import module` の属性か from-import) なら、呼び出し側がモジュールの
///   探索を動的に変える、モジュールを workspace から正確に解決できない、root と `src` の直下以外の同じ
///   名前のモジュールに隠れ得る、定義元のファイルが探索を変えるか、上の 2 つを持つ
///
/// メソッドの先頭の引数と型注釈の付いた引数 (`exact_class` でない受け手) は、クラスを別のクラスとの
/// 区別に使わず、インスタンスの束縛済みのメソッドを呼ぶことだけに使う。受け手がクラスそのものになる形
/// (`ｓelf = Joiner`) と、インスタンスの属性に素の関数を入れる形 (`__init__` の
/// `setattr(self, "step", ...)`) を、呼び出し側のファイルと、型注釈のクラスを from-import していれば
/// その定義元のファイルで確かめる (モジュールの探索や隠れは、インスタンスであることを変えないので見ない)。
/// そのクラスが `__getattr__`・`__getattribute__` で属性を返し得るか、型注釈のクラスがメソッドを本体に
/// 定義しなければ、メソッドは束縛済みとは限らない (`parameter_class_forwards`)。変更対象のファイルの
/// 書き換えは、契約で照合する前に `contract_binding_may_be_replaced` が確かめる。
fn receiver_may_be_rebound(
    receiver: Node<'_>,
    resolved: &ResolvedReceiver<'_>,
    file: PyFile<'_>,
    dir: &str,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    if scope_is_class_body(receiver) {
        return true;
    }
    if receiver.kind() == "identifier" {
        let Some(name) = node_text(receiver, file.source) else {
            return true;
        };
        let rebindable = match resolved.origin {
            ClassOrigin::Named => mangled_spelling(name),
            ClassOrigin::Module(_) | ClassOrigin::Nested(_) => mangling_sensitive(name),
        };
        if rebindable {
            return true;
        }
    }
    let module = match &resolved.origin {
        ClassOrigin::Module(module) => Some(module.clone()),
        // ファイル直下のクラスとメソッドを囲むクラスは呼び出し側のファイルが定義元。それ以外は
        // from-import したクラス。
        ClassOrigin::Named if !local_class(file, &resolved.owner, caches) => {
            match class_import_module(file, &resolved.owner, caches) {
                Some(import) if import.rebound => return true,
                Some(import) => Some(import.module),
                // `self` のクラス (基底を持つなど `local_class` でないものを含む) は呼び出し側で定義する。
                None if !resolved.exact_class() => None,
                None => return true,
            }
        }
        ClassOrigin::Named | ClassOrigin::Nested(_) => None,
    };
    // `import pkg.impl as m` は親のパッケージの属性 `impl` を読むので、その書き換えも数える。
    // from-import は `sys.modules` のモジュールの属性を直接読むので、親のパッケージの属性を読まない。
    let packages: Vec<&str> = match &resolved.origin {
        ClassOrigin::Module(module) => module.split('.').skip(1).collect(),
        ClassOrigin::Named | ClassOrigin::Nested(_) => Vec::new(),
    };
    if attribute_stores::reflective_names(file, caches)
        || attribute_stores::rebinds_call_target(
            file,
            method,
            &resolved.owner,
            &packages,
            true,
            caches,
        )
    {
        return true;
    }
    let Some(module) = module else {
        return parameter_class_forwards(resolved, file, method, caches);
    };
    if resolved.exact_class()
        && (module_lookup_is_dynamic(file, caches) || module_shadowed(dir, &module, caches))
    {
        return true;
    }
    let Some(path) = resolved_module_path(dir, &module, caches) else {
        return true;
    };
    let Some(parsed) = parsed_ref_file_shared(dir, &path, caches) else {
        return true;
    };
    let origin = PyFile::new(&path, &parsed);
    (resolved.exact_class() && module_lookup_is_dynamic(origin, caches))
        || attribute_stores::reflective_names(origin, caches)
        || attribute_stores::rebinds_call_target(
            origin,
            method,
            &resolved.owner,
            &packages,
            false,
            caches,
        )
        || parameter_class_forwards(resolved, origin, method, caches)
}

/// 引数として決めた受け手のクラス (`file` で定義する、メソッドを囲むクラスか型注釈のクラス) から、
/// `method` が束縛済みのメソッドとは限らないか。クラスが `__getattr__`・`__getattribute__` で属性を
/// 返し得る (`getattr(Joiner, name)` は素の関数を返す) か、型注釈のクラスが `method` を本体に定義しない
/// (渡されるインスタンスのメソッドの出所が分からない) 場合。
fn parameter_class_forwards(
    resolved: &ResolvedReceiver<'_>,
    file: PyFile<'_>,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let (class, annotation) = match resolved.parameter {
        None => return false,
        Some(ParameterClass::Enclosing(class)) => (class, false),
        Some(ParameterClass::Annotation) => {
            let Some(class) = top_level_class(file.root, file.source, &resolved.owner) else {
                return true;
            };
            (class, true)
        }
    };
    let Some(body) = class.child_by_field_name("body") else {
        return true;
    };
    let changes_binding = caches
        .python_classes
        .indirect_parameter_bindings
        .entry((file.path.to_owned(), class.id()))
        .or_insert_with(|| class_changes_parameter_binding(class, file));
    *changes_binding || (annotation && !class_defines_method(body, file, method, caches))
}

/// クラスの本体 `body` が `method` を 1 つだけ定義する (デコレータ付きを含む) か。本体のほかの束縛で
/// 名前を書き換えるなら定義とみなさない。
fn class_defines_method(
    body: Node<'_>,
    file: PyFile<'_>,
    method: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    body_rebindings(file, body, caches)
        .only_definition(file.root, method)
        .and_then(|definition| {
            let parent = definition.parent()?;
            if parent.kind() == "decorated_definition" {
                parent.parent()
            } else {
                Some(parent)
            }
        })
        .is_some_and(|parent| parent.id() == body.id())
}

/// `module` の先頭の名前のモジュールかパッケージが、root と `src` の直下以外にもあるか
/// (`python_module_path::modules_outside_roots`)。workspace の走査は 1 回の検出で 1 回だけ行う。
fn module_shadowed(dir: &str, module: &str, caches: &mut ApiClosureCaches) -> bool {
    let names = caches
        .python_classes
        .modules_outside_roots
        .get_or_insert_with(|| super::python_module_path::modules_outside_roots(dir).map(Rc::new))
        .clone();
    let first = module.split('.').next().unwrap_or(module);
    names.is_none_or(|names| names.contains(first))
}

fn resolve_receiver<'tree>(
    receiver: Node<'tree>,
    file: PyFile<'tree>,
    dir: &str,
    caches: &mut ApiClosureCaches,
) -> Option<ResolvedReceiver<'tree>> {
    let source = file.source;
    let mut current = receiver.parent();
    let mut comprehension = false;
    while let Some(parent) = current {
        if parent.kind() == "lambda" {
            return None;
        }
        if matches!(
            parent.kind(),
            "list_comprehension"
                | "set_comprehension"
                | "dictionary_comprehension"
                | "generator_expression"
        ) {
            comprehension = true;
        }
        current = parent.parent();
    }
    // 前後に `__` の付く名前は暗黙の束縛になり得る (メソッドの中の `__class__` は囲むクラスを指す) ので、
    // 同じ名前のファイル直下のクラスや変数・引数として決めない。
    if receiver.kind() == "identifier"
        && (node_text(receiver, source).is_none_or(dunder)
            || inside_class(receiver)
                && node_text(receiver, source).is_some_and(mangling_sensitive))
    {
        return None;
    }
    if comprehension {
        if receiver.kind() != "identifier" {
            return None;
        }
        // 内包表記の新しい束縛に隠れない、関数直下の通常コンストラクタ代入だけを扱う。
        let name = node_text(receiver, source)?;
        let (owner, origin) = local_constructor_binding(receiver, file, dir, name, caches)?;
        // ファイルの名前で決めたクラスだけ、クラス名を隠す引数を確かめる (モジュールの属性と
        // 関数の中のクラスは、クラス名を変数として引かない)。
        if matches!(origin, ClassOrigin::Named)
            && parameter_in_enclosing_scopes(receiver, source, &owner)
        {
            return None;
        }
        return Some(ResolvedReceiver {
            kind: ReceiverKind::Instance,
            owner,
            origin,
            parameter: None,
        });
    }
    match receiver.kind() {
        "identifier" => {
            let name = node_text(receiver, source)?;
            if known_class(file, dir, name, caches)
                && !parameter_in_enclosing_scopes(receiver, source, name)
            {
                return Some(ResolvedReceiver {
                    kind: ReceiverKind::Class,
                    owner: name.to_owned(),
                    origin: ClassOrigin::Named,
                    parameter: None,
                });
            }
            if let Some(resolved) = parameter_receiver_kind(receiver, file, dir, caches) {
                return Some(resolved);
            }
            local_constructor_binding(receiver, file, dir, name, caches).map(|(owner, origin)| {
                ResolvedReceiver {
                    kind: ReceiverKind::Instance,
                    owner,
                    origin,
                    parameter: None,
                }
            })
        }
        "call" => {
            let function = receiver.child_by_field_name("function")?;
            let (owner, origin) = constructor_class(function, file, dir, caches)?;
            Some(ResolvedReceiver {
                kind: ReceiverKind::Instance,
                owner,
                origin,
                parameter: None,
            })
        }
        _ => None,
    }
}

/// メソッド呼び出しの実引数と暗黙の receiver を変更後契約に照合する。
/// 束縛形を証明できない参照は blocking 側に残す。
pub(super) enum MethodCallMatch {
    Target,
    Other,
    Unknown,
}

pub(super) fn definition_belongs_to_method(
    dir: &str,
    name: &str,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    let Some(file) = parsed_ref_file(dir, &reference.path, caches) else {
        return false;
    };
    if file.lang_id != crate::language::LangId::Python || file.tree.root_node().has_error() {
        return false;
    }
    let Some(function) = file.python_tree().function_named(name) else {
        return false;
    };
    function.child_by_field_name("name").is_some_and(|node| {
        node.start_position()
            == tree_sitter::Point {
                row: reference.line,
                column: reference.column,
            }
    })
}

pub(super) fn reference_is_non_method(
    dir: &str,
    name: &str,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    let Some(file) = parsed_ref_file_shared(dir, &reference.path, caches) else {
        return false;
    };
    if file.lang_id != crate::language::LangId::Python {
        return false;
    }
    let point = tree_sitter::Point {
        row: reference.line,
        column: reference.column,
    };
    let Some(node) = file
        .tree
        .root_node()
        .descendant_for_point_range(point, point)
    else {
        return false;
    };
    if node.kind() != "identifier" || node_text(node, &file.source) != Some(name) {
        return false;
    }
    let sites = caches
        .python_classes
        .non_method_sites
        .entry(reference.path.clone())
        .or_insert_with(|| {
            let load = || {
                let root = std::path::Path::new(dir).canonicalize().ok()?;
                let path = root.join(&reference.path).canonicalize().ok()?;
                path.starts_with(&root).then_some(())?;
                Some(crate::engine::impact::python_non_method_sites(
                    file.tree.root_node(),
                    &file.source,
                    &crate::engine::impact::PythonImportRoots::new(
                        &root,
                        &path,
                        &caches.python_imports.namespaces,
                    ),
                    |_| true,
                ))
            };
            load().unwrap_or_default()
        });
    sites.contains(&node.id())
}

fn module_lookup_is_dynamic(file: PyFile<'_>, caches: &mut ApiClosureCaches) -> bool {
    if let Some(found) = caches.python_classes.dynamic_lookups.get(file.path) {
        return *found;
    }
    let found = module_lookup_is_dynamic_uncached(file.root, file.source);
    caches
        .python_classes
        .dynamic_lookups
        .insert(file.path.to_owned(), found);
    found
}

/// モジュールの `__getattr__`・`sys.path`・`sys.modules`・import hook (`sys.meta_path` など) を
/// 使うか。`from sys import path`・`import sys as s`・`runtime = sys` のように別名で `sys` の属性を
/// 引き得る書き方も、探索の書き換えを追えないので含める。
pub(crate) fn module_lookup_is_dynamic_uncached(root: Node<'_>, source: &[u8]) -> bool {
    uses_module_lookup(root, source, |name| {
        name == "path" || is_module_replacement(name)
    })
}

/// [`module_lookup_is_dynamic_uncached`] のうち、`sys.path` だけを使うものを除く。ワークスペースのどこにも候補が
/// 無いモジュールは、`sys.path` に何を足してもワークスペースの中からは読まれない。
pub(crate) fn modules_may_be_replaced(root: Node<'_>, source: &[u8]) -> bool {
    uses_module_lookup(root, source, is_module_replacement)
}

/// import する名前に別のモジュールを割り当てうる、`sys` の属性か。
fn is_module_replacement(name: &str) -> bool {
    matches!(
        name,
        "modules" | "meta_path" | "path_hooks" | "path_importer_cache"
    )
}

/// モジュールの `__getattr__` か、`lookup_state` に当たる `sys` の属性を使うか。
fn uses_module_lookup(
    root: Node<'_>,
    source: &[u8],
    lookup_state: impl Fn(&str) -> bool + Copy,
) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let dynamic = match node.kind() {
            "function_definition" => {
                node.child_by_field_name("name")
                    .and_then(|n| node_text(n, source))
                    == Some("__getattr__")
            }
            "attribute" => {
                let member = node
                    .child_by_field_name("attribute")
                    .and_then(|n| node_text(n, source));
                // `os.sys` のように別のモジュールの属性として引いた `sys` も追えない。
                member == Some("sys")
                    || member.is_some_and(lookup_state)
                        && node
                            .child_by_field_name("object")
                            .and_then(|n| node_text(n, source))
                            == Some("sys")
            }
            "import_from_statement" => {
                let module = node.child_by_field_name("module_name");
                module.and_then(|n| node_text(n, source)) == Some("sys") && {
                    let mut cursor = node.walk();
                    node.named_children(&mut cursor)
                        .filter(|child| Some(child.id()) != module.map(|m| m.id()))
                        .any(|child| match child.kind() {
                            "wildcard_import" => true,
                            "aliased_import" => child
                                .child_by_field_name("name")
                                .and_then(|n| node_text(n, source))
                                .is_some_and(lookup_state),
                            _ => node_text(child, source).is_some_and(lookup_state),
                        })
                }
            }
            "aliased_import" => {
                node.child_by_field_name("name")
                    .and_then(|n| node_text(n, source))
                    == Some("sys")
            }
            _ => false,
        };
        if dynamic {
            return true;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    // `sys` を import したファイルで、属性の読み取り以外に使う (`runtime = sys`) なら追えない。
    let mut imports_sys = false;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "import_statement" | "import_from_statement")
            && import_binds_name(node, source, "sys")
        {
            imports_sys = true;
            break;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    imports_sys && !alias_only_reads_attributes(root, source, "sys")
}

/// ファイル直下の from-import で束縛したクラスの名前 (`class_import_module`)。
#[derive(Clone)]
struct ClassImport {
    /// import 元のモジュール名。
    module: String,
    /// 同じ文のほかの項目も同じ名前を束縛する (`from stages import Loader, Joiner as Loader` の
    /// `Loader` は後の項目の `Joiner`)。名前は決まるが、受け手は信用しない (`receiver_may_be_rebound`)。
    rebound: bool,
}

fn class_import_module(
    file: PyFile<'_>,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<ClassImport> {
    let key = (file.path.to_owned(), name.to_owned());
    if let Some(found) = caches.python_classes.import_modules.get(&key) {
        return found.clone();
    }
    let found = class_import_module_uncached(file, name);
    caches
        .python_classes
        .import_modules
        .insert(key, found.clone());
    found
}

/// `name` をファイル直下の 1 つの from-import の別名の無い項目だけで束縛していれば、そのモジュール名。
/// `Rebindings::has_other` は文を丸ごと除くので、同じ文の中でローカル名が `name` のほかの項目は
/// `rebound` として数える。
fn class_import_module_uncached(file: PyFile<'_>, name: &str) -> Option<ClassImport> {
    let PythonTree { root, source, .. } = *file;
    let mut found = None;
    let mut cursor = root.walk();
    let statements: Vec<_> = root.named_children(&mut cursor).collect();
    for node in statements {
        if node.kind() != "import_from_statement" {
            continue;
        }
        let module = node.child_by_field_name("module_name")?;
        if module.kind() != "dotted_name" {
            continue;
        }
        let mut children = node.walk();
        if node.named_children(&mut children).any(|n| {
            n.id() != module.id() && n.kind() == "dotted_name" && node_text(n, source) == Some(name)
        }) {
            if found.is_some() || file.rebindings().has_other(node, name) {
                return None;
            }
            found = Some(ClassImport {
                module: node_text(module, source)?.to_owned(),
                rebound: import_items_binding(node, module, source, name) != 1,
            });
        }
    }
    found
}

/// from-import の文 `statement` の項目のうち、ローカル名 `name` を束縛するものの数 (`Joiner as Loader`
/// は `Loader` を束縛し、`*` はどの名前も束縛し得る)。
fn import_items_binding(statement: Node<'_>, module: Node<'_>, source: &[u8], name: &str) -> usize {
    let mut cursor = statement.walk();
    statement
        .named_children(&mut cursor)
        .filter(|item| item.id() != module.id())
        .filter(|item| match item.kind() {
            "wildcard_import" => true,
            "aliased_import" => item
                .child_by_field_name("alias")
                .is_some_and(|alias| node_text(alias, source) == Some(name)),
            "dotted_name" => node_text(*item, source) == Some(name),
            _ => false,
        })
        .count()
}

/// 他 owner の無変更定義を除外する追加証拠。曖昧な receiver は除外しない。
pub(super) fn method_reference_owner(
    dir: &str,
    target_path: &str,
    name: &str,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> MethodCallMatch {
    let Some((target_class, method_name)) = name.split_once('.') else {
        return MethodCallMatch::Unknown;
    };
    let Some(caller) = parsed_ref_file_shared(dir, &reference.path, caches) else {
        return MethodCallMatch::Unknown;
    };
    let root = caller.tree.root_node();
    let caller_file = PyFile::new(&reference.path, &caller);
    if caller.lang_id != crate::language::LangId::Python
        || root.has_error()
        || module_lookup_is_dynamic(caller_file, caches)
    {
        return MethodCallMatch::Unknown;
    }
    let point = tree_sitter::Point {
        row: reference.line,
        column: reference.column,
    };
    let Some(member) = root.descendant_for_point_range(point, point) else {
        return MethodCallMatch::Unknown;
    };
    if member.kind() != "identifier" || node_text(member, &caller.source) != Some(method_name) {
        return MethodCallMatch::Unknown;
    }
    let Some(attribute) = member.parent().filter(|n| {
        n.kind() == "attribute"
            && n.child_by_field_name("attribute")
                .is_some_and(|a| a.id() == member.id())
    }) else {
        return MethodCallMatch::Unknown;
    };
    if mock_attributes::proves_configuration(attribute, caller_file, dir, caches) {
        return MethodCallMatch::Other;
    }
    if attribute.parent().is_none_or(|n| {
        n.kind() != "call"
            || n.child_by_field_name("function")
                .is_none_or(|f| f.id() != attribute.id())
    }) {
        return MethodCallMatch::Unknown;
    }
    let Some(ReceiverClass::Resolved(receiver)) = attribute
        .child_by_field_name("object")
        .map(|r| receiver_kind(r, caller_file, dir, method_name, caches))
    else {
        return MethodCallMatch::Unknown;
    };
    if !receiver.exact_class() {
        return MethodCallMatch::Unknown;
    }
    let ResolvedReceiver { owner, origin, .. } = receiver;
    let module = match origin {
        // 関数の中で定義したクラスは、ファイル直下で定義した変更対象のクラスとは別のクラス。
        ClassOrigin::Nested(class) => {
            return if nested_class_has_direct_method(class, caller_file, method_name, caches) {
                MethodCallMatch::Other
            } else {
                MethodCallMatch::Unknown
            };
        }
        ClassOrigin::Module(module) => Some(module),
        ClassOrigin::Named if local_class(caller_file, &owner, caches) => None,
        ClassOrigin::Named => {
            let Some(import) = class_import_module(caller_file, &owner, caches) else {
                return MethodCallMatch::Unknown;
            };
            Some(import.module)
        }
    };
    let origin = match module {
        None => Some(reference.path.clone()),
        Some(module) => resolved_module_path(dir, &module, caches),
    };
    let Some(origin) = origin else {
        return MethodCallMatch::Unknown;
    };
    let (Some(origin_path), Some(target)) = (
        workspace_canonical(dir, &origin),
        workspace_canonical(dir, target_path),
    ) else {
        return MethodCallMatch::Unknown;
    };
    let Some(file) = parsed_ref_file_shared(dir, &origin, caches) else {
        return MethodCallMatch::Unknown;
    };
    let root = file.tree.root_node();
    let origin_file = PyFile::new(&origin, &file);
    if root.has_error()
        || module_lookup_is_dynamic(origin_file, caches)
        || !local_class(origin_file, &owner, caches)
    {
        return MethodCallMatch::Unknown;
    }
    if origin_path == target && owner == target_class {
        return MethodCallMatch::Target;
    }
    if ordinary_direct_method(origin_file, &owner, method_name, caches) {
        MethodCallMatch::Other
    } else {
        MethodCallMatch::Unknown
    }
}

/// 呼び出し側のファイルか変更対象のメソッドを定義したファイルに、メソッドの呼び出し先を名前を書かずに
/// 差し替え得る操作 (`attribute_stores::reflective_names`。`setattr`・`__dict__` など) か、呼び出し先を
/// 変え得る属性の書き換え (`attribute_stores::rebinds_call_target`) があるか。受け手のクラスを確かめて
/// いない呼び出しを、変更対象の契約で照合してよいかの確認に使う。読めないファイルは書き換え得るとする。
fn contract_binding_may_be_replaced(
    caller: PyFile<'_>,
    dir: &str,
    target_path: &str,
    method: &str,
    class_name: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    if attribute_stores::reflective_names(caller, caches)
        || attribute_stores::rebinds_call_target(caller, method, class_name, &[], true, caches)
    {
        return true;
    }
    let Some(parsed) = parsed_ref_file_shared(dir, target_path, caches) else {
        return true;
    };
    let target = PyFile::new(target_path, &parsed);
    attribute_stores::reflective_names(target, caches)
        || attribute_stores::rebinds_call_target(target, method, class_name, &[], false, caches)
}

pub(super) fn changed_method_call_matches_signature(
    dir: &str,
    target_path: &str,
    name: &str,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> MethodCallMatch {
    let key = (target_path.to_owned(), name.to_owned());
    let contract = if let Some(cached) = caches.python_method_contracts.get(&key) {
        cached.clone()
    } else {
        let loaded = method_contract_for_target(dir, target_path, name, caches);
        caches.python_method_contracts.insert(key, loaded.clone());
        loaded
    };
    let Some(contract) = contract else {
        return MethodCallMatch::Unknown;
    };
    let Some(caller) = parsed_ref_file_shared(dir, &reference.path, caches) else {
        return MethodCallMatch::Unknown;
    };
    let root = caller.tree.root_node();
    let caller_file = PyFile::new(&reference.path, &caller);
    if caller.lang_id != crate::language::LangId::Python || root.has_error() {
        return MethodCallMatch::Unknown;
    }
    let point = tree_sitter::Point {
        row: reference.line,
        column: reference.column,
    };
    let Some(member) = root.descendant_for_point_range(point, point) else {
        return MethodCallMatch::Unknown;
    };
    if member.kind() != "identifier"
        || node_text(member, &caller.source) != name.split_once('.').map(|(_, method)| method)
    {
        return MethodCallMatch::Unknown;
    }
    let Some(attribute) = member
        .parent()
        .filter(|parent| parent.kind() == "attribute")
    else {
        return MethodCallMatch::Unknown;
    };
    if attribute
        .child_by_field_name("attribute")
        .map(|node| node.id())
        != Some(member.id())
    {
        return MethodCallMatch::Unknown;
    }
    if mock_attributes::proves_configuration(attribute, caller_file, dir, caches) {
        return MethodCallMatch::Other;
    }
    let Some(call) = attribute.parent().filter(|parent| parent.kind() == "call") else {
        return MethodCallMatch::Unknown;
    };
    if call.child_by_field_name("function").map(|node| node.id()) != Some(attribute.id()) {
        return MethodCallMatch::Unknown;
    }
    let receiver = attribute.child_by_field_name("object");
    let method_name = name
        .split_once('.')
        .map(|(_, method)| method)
        .unwrap_or(name);
    let resolved =
        match receiver.map(|node| receiver_kind(node, caller_file, dir, method_name, caches)) {
            // 受け手やメソッドの束縛が変わり得るので、staticmethod・classmethod の契約でも照合しない。
            Some(ReceiverClass::Unsafe) => return MethodCallMatch::Unknown,
            Some(ReceiverClass::Resolved(resolved)) => Some(resolved),
            Some(ReceiverClass::Unresolved) | None => None,
        };
    if let Some(other) = &resolved
        && other.exact_class()
    {
        let distinct = distinct_from_target(other, &contract.class_name, target_path, dir, caches);
        // 別のクラスと決めた受け手が `method` を直接定義しないなら、`__getattr__` などが変更対象の
        // メソッドを素の関数として返し得るので、変更対象のインスタンスの引数の契約で照合しない。
        // ファイルの名前で決めたクラスは名前で比べるので、変更対象と同じ名前の別のファイルのクラスも
        // 同じく確かめる (メソッドを直接定義するなら、従来どおり変更対象の契約で照合する)。
        if (distinct || named_class_defined_elsewhere(other, caller_file, dir, target_path, caches))
            && !receiver_has_direct_method(other, caller_file, dir, method_name, caches)
        {
            return MethodCallMatch::Unknown;
        }
        if distinct {
            return MethodCallMatch::Other;
        }
    }
    // 受け手のクラスを確かめていない (分からないか、インスタンスであることしか分からない) 呼び出しも、
    // staticmethod・classmethod を含めて変更対象の契約で照合する前に、呼び出し側と変更対象のファイルの
    // 書き換えを確かめる。インスタンスの属性に差した関数 (`setattr(obj, "step", partial(...))` や
    // 変更対象の `__init__` の `setattr(self, "step", ...)`) は、変更対象を違う引数で呼ぶ。
    if resolved
        .as_ref()
        .is_none_or(|receiver| !receiver.exact_class())
        && contract_binding_may_be_replaced(
            caller_file,
            dir,
            target_path,
            method_name,
            &contract.class_name,
            caches,
        )
    {
        return MethodCallMatch::Unknown;
    }
    let selected = match contract.binding {
        MethodBinding::Static => &contract.full,
        MethodBinding::Class => {
            let Some(bound) = contract.bound.as_ref() else {
                return MethodCallMatch::Unknown;
            };
            bound
        }
        MethodBinding::Instance => match resolved {
            Some(ResolvedReceiver {
                kind: ReceiverKind::Instance,
                ..
            }) => {
                let Some(bound) = contract.bound.as_ref() else {
                    return MethodCallMatch::Unknown;
                };
                bound
            }
            Some(ResolvedReceiver {
                kind: ReceiverKind::Class,
                owner,
                ..
            }) if owner == contract.class_name => &contract.full,
            _ => return MethodCallMatch::Unknown,
        },
    };
    if selected.accepts_call(call, &caller.source) {
        MethodCallMatch::Target
    } else {
        MethodCallMatch::Unknown
    }
}

fn contract_for_target(
    dir: &str,
    target_path: &str,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<CallContract> {
    let target = parsed_ref_file(dir, target_path, caches)?;
    if target.lang_id != crate::language::LangId::Python || target.tree.root_node().has_error() {
        return None;
    }
    let tree = target.python_tree();
    let function = tree.function_named(name)?;
    if tree.rebindings().has_other(function, name) {
        return None;
    }
    CallContract::from_function(function, &target.source)
}

/// direct call のみ対象とする。値参照・decorator・解析エラー・展開引数は証明しない。`callee_name` は呼び出しに書いた
/// 名前で、`name` か、import で付けた別名。
pub(super) fn changed_top_level_call_matches_signature(
    dir: &str,
    target_path: &str,
    name: &str,
    callee_name: &str,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    let key = (target_path.to_owned(), name.to_owned());
    let contract = if let Some(cached) = caches.python_call_contracts.get(&key) {
        cached.clone()
    } else {
        let loaded = contract_for_target(dir, target_path, name, caches);
        caches.python_call_contracts.insert(key, loaded.clone());
        loaded
    };
    let Some(contract) = contract else {
        return false;
    };
    let Some(caller) = parsed_ref_file(dir, &reference.path, caches) else {
        return false;
    };
    if caller.lang_id != crate::language::LangId::Python || caller.tree.root_node().has_error() {
        return false;
    }
    let point = tree_sitter::Point {
        row: reference.line,
        column: reference.column,
    };
    let Some(callee) = caller
        .tree
        .root_node()
        .descendant_for_point_range(point, point)
    else {
        return false;
    };
    if callee.kind() != "identifier" || node_text(callee, &caller.source) != Some(callee_name) {
        return false;
    }
    let function = match callee.parent() {
        Some(call) if call.kind() == "call" => callee,
        Some(attribute)
            if attribute.kind() == "attribute"
                && attribute
                    .child_by_field_name("attribute")
                    .is_some_and(|field| field.id() == callee.id())
                && attribute
                    .child_by_field_name("object")
                    .is_some_and(is_identifier_attribute_chain) =>
        {
            attribute
        }
        _ => return false,
    };
    let Some(call) = function.parent().filter(|parent| parent.kind() == "call") else {
        return false;
    };
    if call.child_by_field_name("function").map(|node| node.id()) != Some(function.id()) {
        return false;
    }
    contract.accepts_call(call, &caller.source)
}

/// `node` が、直下の関数 `name` を定義したファイル `path` の中の、その関数の呼び出し (`name(...)`) の名前か。
///
/// 名前を束縛するのが関数の定義だけで、囲む関数と lambda の引数にも隠されなければ、メソッドや内包表記の中の
/// 呼び出しも同じ関数を呼ぶ。定義より前の呼び出しは、ファイルを読み込んだ後に動く関数の本体にあるものだけを
/// 数え、関数自身の中の再帰は数えない。`globals()` などによる実行時の差し替えは見ないので、参照を追随の
/// 対象から外す証拠には使わない。
pub(super) fn calls_function_of_same_file(
    dir: &str,
    path: &str,
    name: &str,
    node: Node<'_>,
    caches: &mut ApiClosureCaches,
) -> bool {
    let is_callee = node.parent().is_some_and(|call| {
        call.kind() == "call"
            && call
                .child_by_field_name("function")
                .is_some_and(|callee| callee.id() == node.id())
    });
    if !is_callee {
        return false;
    }
    let Some(parsed) = parsed_ref_file_shared(dir, path, caches) else {
        return false;
    };
    let file = PyFile::new(path, &parsed);
    let Some(function) = file.function_named(name) else {
        return false;
    };
    let after_definition = function.end_byte() <= node.start_byte();
    let before_definition = node.end_byte() <= function.start_byte();
    (after_definition || before_definition && function_with_body(node).is_some())
        && !file.rebindings().has_other(function, name)
        && !shadowed_by_parameter(node, file.source, name)
        && !shadowed_by_lambda_parameter(node, file.source, name)
        && !(mangling_sensitive(name) && inside_class(node))
}

/// `node` を囲む lambda の引数が `name` を隠すか。引数の既定値の中の名前も隠すとみなす。
fn shadowed_by_lambda_parameter(node: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "lambda"
            && parent
                .child_by_field_name("parameters")
                .is_some_and(|parameters| contains_identifier(parameters, source, name))
        {
            return true;
        }
        current = parent.parent();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// import したクラスのメソッド呼び出しが多数あっても、クラスの定義ファイルの解析と
    /// 呼び出し側の解析は (ファイル, 名前) ごとに 1 回だけ行う。参照ごとに定義ファイルを
    /// 読み直していたため、参照数 × モジュールの大きさに比例して Stop hook の時間制限を超えていた。
    /// 判定結果は従来どおり (別クラスの同名メソッドは Other、対象クラスは Target)。
    #[test]
    fn imported_class_resolution_is_computed_once_per_file_and_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("pkg")).expect("mkdir");
        std::fs::write(root.join("pkg/__init__.py"), "").expect("write");
        std::fs::write(
            root.join("pkg/store.py"),
            "class Store:\n    def save(self, a, b):\n        return a + b\n",
        )
        .expect("write");
        let mut models = String::from("class Cache:\n    def save(self, a):\n        return a\n");
        for i in 0..200 {
            models.push_str(&format!("\ndef helper_{i}(x):\n    return x + {i}\n"));
        }
        std::fs::write(root.join("models.py"), models).expect("write");
        let calls = 40;
        let mut caller = String::from(
            "from models import Cache\nfrom pkg.store import Store\n\ndef main():\n    Store().save(1, 2)\n",
        );
        for j in 0..calls {
            caller.push_str(&format!("    Cache().save({j})\n"));
        }
        std::fs::write(root.join("use.py"), &caller).expect("write");
        let dir_str = root.to_str().expect("utf-8");
        let mut caches = ApiClosureCaches::default();
        let reference = |line: usize, column: usize| SymbolReference {
            path: "use.py".to_string(),
            line,
            column,
            context: None,
            kind: Some(crate::models::reference::RefKind::Reference),
            confidence: None,
        };
        // `Store().save(1, 2)` (4 行目) は対象メソッドの呼び出し
        assert!(matches!(
            changed_method_call_matches_signature(
                dir_str,
                "pkg/store.py",
                "Store.save",
                &reference(4, 12),
                &mut caches,
            ),
            MethodCallMatch::Target
        ));
        // `Cache().save(j)` は import した別クラスの同名メソッド
        for j in 0..calls {
            assert!(
                matches!(
                    changed_method_call_matches_signature(
                        dir_str,
                        "pkg/store.py",
                        "Store.save",
                        &reference(5 + j, 12),
                        &mut caches,
                    ),
                    MethodCallMatch::Other
                ),
                "line {}",
                5 + j
            );
        }
        let stats = &caches.python_classes.stats;
        assert!(
            stats.imported_class_scans <= 3 && stats.local_class_scans <= 4,
            "参照数 ({calls}) に比例して解析し直してはならない: {stats:?}"
        );
    }

    /// 変更対象のクラスの本体の呼び出しのキーワードにした `__class__` (`dict(__class__=value)`) は
    /// 属性の書き換えではないので、メソッドの引数の契約は決まる (Issue #729)。同じファイルの受け手を
    /// 信用しないのは呼び出し側の確認 (`receiver_may_be_rebound`) で、契約とは別 (Issue #735)。
    #[test]
    fn dunder_keywords_in_the_class_body_keep_the_method_contract() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("stages.py"),
            "class Joiner:\n    def config(self, value):\n        return dict(__class__=value)\n\n    def step(self, first, second):\n        return first + second\n",
        )
        .expect("write");
        let dir_str = dir.path().to_str().expect("utf-8");
        let mut caches = ApiClosureCaches::default();
        let contract = method_contract_for_target(dir_str, "stages.py", "Joiner.step", &mut caches)
            .expect("contract");
        assert_eq!(contract.class_name, "Joiner");
        assert!(matches!(contract.binding, MethodBinding::Instance));
    }

    #[test]
    fn python_top_level_binding_scan_distinguishes_import_sources_and_aliases() {
        for (label, suffix, expected) in [
            ("no later binding", "", false),
            ("value use is not a binding", "handler = render\n", false),
            ("assignment", "render = legacy\n", true),
            (
                "named expression",
                "if (render := legacy):\n    pass\n",
                true,
            ),
            (
                "exception alias",
                "try:\n    pass\nexcept Error as render:\n    pass\n",
                true,
            ),
            ("type alias", "type render = str\n", true),
            (
                "import module named like function",
                "from .render import helpers\n",
                false,
            ),
            ("import qualified module", "import pkg.render\n", false),
            (
                "renamed import does not bind original",
                "from x import render as other\n",
                false,
            ),
            ("import alias", "from x import fast as render\n", true),
            (
                "qualified import alias",
                "import pkg.fast as render\n",
                true,
            ),
            ("wildcard import", "from x import *\n", true),
        ] {
            let source = format!("def render(name, color):\n    return name + color\n{suffix}");
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&tree_sitter_python::LANGUAGE.into())
                .expect("Python grammar");
            let tree = parser.parse(&source, None).expect("Python parse");
            assert!(!tree.root_node().has_error(), "{label}: {source}");
            let function = super::super::python_signature::find_python_function_by_name(
                tree.root_node(),
                source.as_bytes(),
                "render",
            )
            .expect("function");
            assert_eq!(
                has_other_binding(tree.root_node(), function, source.as_bytes(), "render"),
                expected,
                "{label}: {source}"
            );
            let bindings = Rebindings::collect(tree.root_node(), source.as_bytes());
            assert_eq!(
                bindings.has_other(function, "render"),
                expected,
                "index, {label}: {source}"
            );
            assert_eq!(
                bindings
                    .only_definition(tree.root_node(), "render")
                    .map(|definition| definition.id()),
                (!expected).then_some(function.id()),
                "definition, {label}: {source}"
            );
        }
    }

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn is_identifier_attribute_chain_recursive(node: Node<'_>) -> bool {
        match node.kind() {
            "identifier" => true,
            "attribute" => {
                node.child_by_field_name("attribute")
                    .is_some_and(|member| member.kind() == "identifier")
                    && node
                        .child_by_field_name("object")
                        .is_some_and(is_identifier_attribute_chain_recursive)
            }
            _ => false,
        }
    }

    /// ループ版が、浅い入力のすべての部分木で再帰版と同じ判定を返す。
    #[test]
    fn is_identifier_attribute_chain_matches_recursive_version() {
        let source = "a.b.c(1)\nf()(x).y.z\nd[0].e\n(g).h\npkg.mod.Class().method\nx = q.r\n";
        let tree =
            crate::engine::parser::parse_source(source.as_bytes(), crate::language::LangId::Python)
                .unwrap();
        let mut checked = 0;
        let mut accepted = 0;
        let _: std::ops::ControlFlow<()> = crate::engine::tree_walk::walk_preorder(
            tree.root_node(),
            crate::engine::tree_walk::Children::All,
            |node, _| {
                let expected = is_identifier_attribute_chain_recursive(node);
                assert_eq!(
                    is_identifier_attribute_chain(node),
                    expected,
                    "{}",
                    node.to_sexp()
                );
                checked += 1;
                accepted += usize::from(expected && node.kind() == "attribute");
                std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
            },
        );
        assert!(checked > 30);
        assert!(accepted >= 3, "属性の連鎖を受理する場合も比べる");
    }
}
