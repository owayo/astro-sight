//! from-import の別名を読む位置を、取り込みうる変更した関数とクラスに帰属させる。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::normalized;
use crate::engine::python_scope::{self, parameter_target};
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};

/// 変更した関数かクラスを取り込みうる、別名の import。
struct Import<'tree> {
    local: String,
    /// 取り込みうる宣言 (変更したファイルとシンボル)。1 つに決められなければ複数になる。
    owners: Vec<(u32, u32)>,
    /// import に書いた、取り込む前の名前。
    name: Node<'tree>,
    multiline_site: Option<(u32, u32)>,
}

/// 別名の import の行の扱い。
#[derive(Default)]
pub(crate) struct ImportRows<'tree> {
    /// 情報扱いにできる、複数行の import の名前の位置。
    pub(in crate::engine::impact) informational: HashSet<(u32, u32)>,
    /// 別名を読む位置を追い切れない import の名前と、取り込みうる宣言。
    pub(in crate::engine::impact) unfollowed: Vec<(Node<'tree>, u32, u32)>,
}

/// 名前を束縛する文。
struct Binding<'a> {
    /// 変更した宣言を取り込みうる import。ほかの束縛は `None`。
    import: Option<&'a Import<'a>>,
    /// 束縛が済む位置。別の関数が `global`・`nonlocal` で束縛するなら、いつ済むか分からない。
    end: Option<usize>,
    /// 束縛する文のブロック。スコープの最も外側なら `None`。
    block: Option<usize>,
    /// 文を実行すれば必ず束縛し、以前の値を残さないか。
    replaces: bool,
}

#[derive(Default)]
struct Scope<'a> {
    parent: Option<usize>,
    /// その場で実行するスコープ (class の本体と内包表記) の、`parent` の中での位置。
    site: Option<Site>,
    is_class: bool,
    is_comprehension: bool,
    bindings: HashMap<&'a str, Vec<Binding<'a>>>,
    /// `global` (真) か `nonlocal` で宣言した名前。
    outer: HashMap<&'a str, bool>,
}

/// 評価する位置。
#[derive(Clone, Copy, Default)]
struct Site {
    start: usize,
    block: Option<usize>,
    /// ここまでに済む束縛が届きうる。ふつうは `start`、ループの中なら最も外側のループの終わり、後で
    /// 評価しうる型の中ならファイルの終わり。
    until: usize,
}

/// `outer` で実行するスコープの中の `site` で読む名前を、スコープの外で探す位置。
fn outside(site: Option<Site>, outer: Option<Site>) -> Option<Site> {
    let (site, outer) = (site?, outer?);
    Some(Site {
        until: outer.until.max(site.until),
        ..outer
    })
}

/// 引数や内包表記の変数の束縛。スコープの中の文より先に済む。
fn first_binding<'a>() -> Binding<'a> {
    Binding {
        import: None,
        end: Some(0),
        block: None,
        replaces: true,
    }
}

/// 別名を読む識別子。
struct AliasRead<'a, 'tree> {
    node: Node<'tree>,
    name: &'a str,
    scope: usize,
    site: Site,
}

/// `case` のパターンが束縛する名前。`case Rate():` と `case rates.RATE:` は、束縛せずに読む。
fn captured(pattern: Node<'_>) -> Option<Node<'_>> {
    let index = match pattern.kind() {
        "case_pattern" | "splat_pattern" => 0,
        // `1 as with_tax` と `amount=with_tax`。
        "as_pattern" | "keyword_pattern" => 1,
        _ => return None,
    };
    pattern.named_child(index).filter(|name| {
        name.kind() == "identifier"
            || (name.kind() == "dotted_name" && name.named_child_count() == 1)
    })
}

fn imported_aliases<'tree>(
    root: Node<'tree>,
    source: &[u8],
    resolve: &mut impl FnMut(&str, &str) -> Vec<(u32, u32)>,
) -> HashMap<usize, Import<'tree>> {
    let mut imports = HashMap::new();
    let _ = walk_preorder(root, Children::Named, |node, _| {
        if node.kind() == "import_from_statement"
            && let Some(module) = node
                .child_by_field_name("module_name")
                .and_then(|n| n.utf8_text(source).ok())
        {
            let mut cursor = node.walk();
            for name in node.children_by_field_name("name", &mut cursor) {
                let text = |field: &str| {
                    let node = name.child_by_field_name(field)?;
                    node.utf8_text(source).ok().map(normalized)
                };
                if let (Some(local), Some(remote)) = (text("alias"), text("name"))
                    && local != remote
                {
                    let owners = resolve(&normalized(module), &remote);
                    if owners.is_empty() {
                        continue;
                    }
                    let start = name.start_position();
                    let import = Import {
                        local: local.into_owned(),
                        owners,
                        name: name.child_by_field_name("name").unwrap_or(name),
                        multiline_site: (start.row != node.start_position().row)
                            .then_some((start.row as u32, start.column as u32)),
                    };
                    imports.insert(name.id(), import);
                }
            }
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    imports
}

/// 別名を束縛する文と、別名を読む位置を、字句スコープごとに集める。
struct Scan<'a, 'tree> {
    source: &'a [u8],
    imports: &'a HashMap<usize, Import<'tree>>,
    names: HashSet<&'a str>,
    scopes: Vec<Scope<'a>>,
    /// ブロックから、同じスコープでそれを囲むブロックへ。
    blocks: HashMap<usize, Option<usize>>,
    reads: Vec<AliasRead<'a, 'tree>>,
    /// 値を読まない識別子。束縛するか消すだけの名前と、変数を指さない名前。
    unread: HashSet<usize>,
}

impl<'a, 'tree> Scan<'a, 'tree> {
    fn new(source: &'a [u8], imports: &'a HashMap<usize, Import<'tree>>) -> Self {
        Self {
            source,
            imports,
            names: imports.values().map(|i| i.local.as_str()).collect(),
            scopes: Vec::new(),
            blocks: HashMap::new(),
            reads: Vec::new(),
            unread: HashSet::new(),
        }
    }

    /// `node` の綴りが別名なら、その名前。
    fn alias(&self, node: Node<'_>) -> Option<&'a str> {
        let name = normalized(node.utf8_text(self.source).ok()?);
        self.names.get(&*name).copied()
    }

    /// `target` への代入が束縛する別名。`rates[with_tax]` と `with_tax.rate` への代入は、束縛せずに読む。
    fn targets(&self, target: Node<'_>) -> Vec<(usize, &'a str)> {
        let mut found = Vec::new();
        let _ = walk_preorder(target, Children::Named, |node, _| {
            match node.kind() {
                "attribute" | "subscript" | "ERROR" => return ControlFlow::Continue(Walk::Skip),
                "identifier" => found.extend(self.alias(node).map(|name| (node.id(), name))),
                _ => {}
            }
            ControlFlow::<(), _>::Continue(Walk::Descend)
        });
        found
    }

    /// 属性の名前のように、変数を指さない名前を記録する。
    fn ignore<'n>(&mut self, labels: impl IntoIterator<Item = Node<'n>>) {
        self.unread
            .extend(labels.into_iter().map(|label| label.id()));
    }

    /// `target` に現れる別名を、`binding` の束縛として記録する。
    fn bind(&mut self, scope: usize, target: Node<'_>, binding: impl Fn(&str) -> Binding<'a>) {
        for (id, name) in self.targets(target) {
            self.unread.insert(id);
            self.record(scope, name, binding(name));
        }
    }

    fn record(&mut self, scope: usize, name: &'a str, mut binding: Binding<'a>) {
        let mut home = scope;
        if let Some(&global) = self.scopes[scope].outer.get(name) {
            binding.end = None;
            let bound = |id: usize| self.scopes[id].bindings.contains_key(name);
            let mut parents =
                std::iter::successors(self.scopes[scope].parent, |&id| self.scopes[id].parent);
            home = if global {
                0
            } else {
                parents.find(|&id| bound(id)).unwrap_or(scope)
            };
        }
        let bindings = self.scopes[home].bindings.entry(name).or_default();
        bindings.push(binding);
    }

    fn import(&mut self, scope: usize, node: Node<'_>, block: Option<usize>) {
        let imports = self.imports;
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            let import = imports.get(&name.id());
            let target = name
                .child_by_field_name("alias")
                .or_else(|| name.named_child(0));
            if let Some(target) = target {
                self.bind(scope, target, |_| Binding {
                    import,
                    end: Some(node.end_byte()),
                    block,
                    replaces: true,
                });
            }
        }
    }

    /// 代入などの文が束縛する別名を記録する。
    fn statement(&mut self, mut scope: usize, node: Node<'_>, mut block: Option<usize>) {
        let kind = node.kind();
        let mut end = Some(node.end_byte());
        let value = || node.child_by_field_name("right");
        let target = match kind {
            // 右辺の無い `(with_tax): int` は束縛しない (PEP 526)。
            "assignment" | "augmented_assignment" => node
                .child_by_field_name("left")
                .filter(|left| left.kind() == "identifier" || value().is_some()),
            // 繰り返しの変数は、本体に入るたびに束縛する。
            "for_statement" => {
                let left = node.child_by_field_name("left");
                block = node.child_by_field_name("body").map(|body| body.id());
                end = left.map(|left| left.end_byte());
                left
            }
            "as_pattern" => node.child_by_field_name("alias").or_else(|| captured(node)),
            // 内包表記の中の代入式は、内包表記を囲む関数かモジュールの名前を束縛する。
            "named_expression" => {
                while self.scopes[scope].is_comprehension
                    && let Some(parent) = self.scopes[scope].parent
                {
                    scope = parent;
                    end = None;
                }
                node.child_by_field_name("name")
            }
            _ => captured(node),
        };
        let Some(target) = target else {
            return;
        };
        let source = self.source;
        self.bind(scope, target, |name| Binding {
            import: None,
            end,
            block,
            replaces: match kind {
                "for_statement" => true,
                // `with_tax = cached(with_tax)` は、取り込んだ関数を包んでいるだけのことがある。
                "assignment" => value().is_some_and(|value| {
                    !any_node(value, Children::Named, |node| {
                        node.kind() == "identifier"
                            && node
                                .utf8_text(source)
                                .is_ok_and(|text| normalized(text) == name)
                    })
                }),
                "as_pattern" => node
                    .parent()
                    .is_some_and(|parent| parent.kind() == "with_item"),
                _ => false,
            },
        });
        // `with_tax += 1` は、束縛する前に読む。
        if kind == "augmented_assignment" {
            for (id, _) in self.targets(target) {
                self.unread.remove(&id);
            }
        }
    }

    /// `node` が別名を読むか束縛するなら記録する。
    fn visit(&mut self, scope: usize, node: Node<'tree>, site: Site) {
        let kind = node.kind();
        match kind {
            "identifier" => {
                if let Some(name) = self.alias(node) {
                    self.reads.push(AliasRead {
                        node,
                        name,
                        scope,
                        site,
                    });
                }
            }
            "attribute" => self.ignore(node.child_by_field_name("attribute")),
            "keyword_argument" => self.ignore(node.child_by_field_name("name")),
            // `case rates.with_tax:` の、点の後ろの名前。
            "dotted_name" => {
                let mut cursor = node.walk();
                self.ignore(node.named_children(&mut cursor).skip(1));
            }
            "delete_statement" => {
                let names = self.targets(node);
                self.unread.extend(names.iter().map(|&(id, _)| id));
            }
            "global_statement" | "nonlocal_statement" => {
                for (id, name) in self.targets(node) {
                    self.unread.insert(id);
                    if scope != 0 {
                        let global = kind == "global_statement";
                        self.scopes[scope].outer.insert(name, global);
                    }
                }
            }
            "for_in_clause" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.bind(scope, left, |_| first_binding());
                }
            }
            "keyword_pattern" => {
                self.ignore(node.named_child(0));
                self.statement(scope, node, site.block);
            }
            _ => self.statement(scope, node, site.block),
        }
    }

    fn run(&mut self, root: Node<'tree>) {
        let mut pending = vec![(root, None, None)];
        while let Some((declaration, parent, declared_at)) = pending.pop() {
            let index = self.scopes.len();
            let is_class = declaration.kind() == "class_definition";
            let is_comprehension = python_scope::is_comprehension(declaration.kind());
            self.scopes.push(Scope {
                parent,
                site: declared_at,
                is_class,
                is_comprehension,
                ..Scope::default()
            });
            if let Some(parameters) = declaration.child_by_field_name("parameters") {
                let mut cursor = parameters.walk();
                for target in parameters
                    .named_children(&mut cursor)
                    .filter_map(parameter_target)
                {
                    self.bind(index, target, |_| first_binding());
                }
            }
            let first_iterable = |node: Node<'tree>| {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .find(|child| child.kind() == "for_in_clause")?
                    .child_by_field_name("right")
            };
            let mut cursor = declaration.walk();
            let (nodes, evaluated_outside) = if is_comprehension {
                (
                    declaration.named_children(&mut cursor).collect::<Vec<_>>(),
                    first_iterable(declaration),
                )
            } else {
                let body = declaration.child_by_field_name("body");
                (vec![body.unwrap_or(declaration)], None)
            };
            let mut parts: Vec<_> = nodes
                .into_iter()
                .map(|node| (node, Site::default()))
                .collect();
            while let Some((part, outer)) = parts.pop() {
                let mut blocks = Vec::new();
                let mut loops = Vec::new();
                let _ = walk_preorder(part, Children::Named, |node, depth| {
                    while blocks.last().is_some_and(|&(start, _)| start >= depth) {
                        blocks.pop();
                    }
                    while loops.last().is_some_and(|&(start, _)| start >= depth) {
                        loops.pop();
                    }
                    let start = node.start_byte();
                    let site = Site {
                        start,
                        block: blocks.last().map_or(outer.block, |&(_, id)| Some(id)),
                        until: loops
                            .last()
                            .map_or(outer.until, |&(_, until)| until)
                            .max(start),
                    };
                    if Some(node) == evaluated_outside {
                        return ControlFlow::Continue(Walk::Skip);
                    }
                    match node.kind() {
                        "block" => {
                            self.blocks.insert(node.id(), site.block);
                            blocks.push((depth, node.id()));
                        }
                        "for_statement" | "while_statement" => {
                            loops.push((depth, site.until.max(node.end_byte())));
                        }
                        // 型注釈 (Python 3.14) と `type` 文の右辺は、後で評価する。
                        "type" => loops.push((depth, usize::MAX)),
                        _ => {}
                    }
                    match node.kind() {
                        "function_definition" | "class_definition" | "lambda" => {
                            if let Some(name) = node.child_by_field_name("name") {
                                self.bind(index, name, |_| Binding {
                                    import: None,
                                    end: Some(node.end_byte()),
                                    block: site.block,
                                    replaces: true,
                                });
                            }
                            let body = node.child_by_field_name("body");
                            let mut cursor = node.walk();
                            // 関数・lambda の既定値、class の基底などは外側で評価される。
                            parts.extend(
                                node.named_children(&mut cursor)
                                    .filter(|n| Some(*n) != body)
                                    .map(|n| (n, site)),
                            );
                        }
                        kind if python_scope::is_comprehension(kind) => {
                            // 内包表記で先頭の iterable だけが外側で評価される。
                            parts.extend(first_iterable(node).map(|n| (n, site)));
                        }
                        "import_from_statement" | "import_statement" => {
                            self.import(index, node, site.block);
                            return ControlFlow::Continue(Walk::Skip);
                        }
                        _ => {
                            self.visit(index, node, site);
                            return ControlFlow::<(), _>::Continue(Walk::Descend);
                        }
                    }
                    // 関数・lambda・ジェネレーター式の中は、いつ評価するか分からない。
                    let runs_here = !matches!(
                        node.kind(),
                        "function_definition" | "lambda" | "generator_expression"
                    );
                    let site = runs_here.then_some(site);
                    // メソッドや内包表記は class の名前空間を閉じ込めない。
                    pending.push(if is_class {
                        (node, parent, outside(site, declared_at))
                    } else {
                        (node, Some(index), site)
                    });
                    ControlFlow::Continue(Walk::Skip)
                });
            }
        }
        // 識別子が読む位置にあるかは、囲む文と、引数を束縛する関数を調べ終えてから決まる。
        let Self { reads, unread, .. } = self;
        reads.retain(|read| !unread.contains(&read.node.id()));
    }

    /// 読む時点で別名が指しうる import。無関係な束縛に隠れていると分かれば空になる。
    fn reaching(&self, read: &AliasRead<'a, 'tree>) -> Vec<&'a Import<'a>> {
        let mut found = Vec::new();
        let mut current = Some(read.scope);
        let mut site = Some(read.site);
        while let Some(here) = current {
            let scope = &self.scopes[here];
            if let Some(&global) = scope.outer.get(read.name) {
                current = if global { Some(0) } else { scope.parent };
                site = None;
                continue;
            }
            let outer_site = outside(site, scope.site);
            if let Some(bindings) = scope.bindings.get(read.name) {
                let last = site.and_then(|site| self.last_replacement(bindings, site));
                let reaches = |binding: &&Binding<'a>| match (site, binding.end) {
                    (Some(site), Some(end)) => {
                        last.is_none_or(|last| end >= last) && end <= site.until
                    }
                    _ => true,
                };
                let reached = bindings.iter().filter(reaches);
                found.extend(reached.filter_map(|binding| binding.import));
                if !scope.is_class || last.is_some() {
                    break;
                }
                // class の本体で束縛する名前は、束縛する前ならモジュールから読む (囲む関数は見ない)。
                site = outer_site.filter(|_| scope.parent == Some(0));
                current = Some(0);
                continue;
            }
            site = outer_site;
            current = scope.parent;
        }
        found
    }

    /// `site` に着くまでに必ず済み、以前の値を残さない最後の束縛の位置。
    fn last_replacement(&self, bindings: &[Binding<'a>], site: Site) -> Option<usize> {
        bindings
            .iter()
            .filter(|binding| binding.replaces && self.encloses(binding.block, site))
            .filter_map(|binding| binding.end.filter(|&end| end <= site.start))
            .max()
    }

    /// `block` の文が、`site` と同じブロックか、それを囲むブロックにあるか。
    fn encloses(&self, block: Option<usize>, site: Site) -> bool {
        let mut current = site.block;
        while current != block {
            let Some(id) = current else {
                return false;
            };
            current = self.blocks.get(&id).copied().flatten();
        }
        true
    }
}

/// 別名を読む位置ごとに、取り込みうる変更した宣言を `emit` に渡す。`resolve` は、モジュールと名前から
/// その宣言を返す。
pub(crate) fn visit_reads<'tree>(
    root: Node<'tree>,
    source: &[u8],
    mut resolve: impl FnMut(&str, &str) -> Vec<(u32, u32)>,
    mut emit: impl FnMut(Node<'tree>, u32, u32),
) -> ImportRows<'tree> {
    let mut rows = ImportRows::default();
    if memchr::memmem::find(source, b"as").is_none() {
        return rows;
    }
    let imports = imported_aliases(root, source, &mut resolve);
    if imports.is_empty() {
        return rows;
    }
    let mut scan = Scan::new(source, &imports);
    scan.run(root);
    for read in &scan.reads {
        let mut owners: Vec<_> = scan
            .reaching(read)
            .into_iter()
            .flat_map(|import| import.owners.iter().copied())
            .collect();
        owners.sort_unstable();
        owners.dedup();
        for (owner, symbol) in owners {
            emit(read.node, owner, symbol);
        }
    }
    for import in imports.values() {
        if root.has_error() {
            // 構文エラーに隠れて読む位置を見落としうるので、import の行を影響に残す。
            let owners = import.owners.iter();
            rows.unfollowed
                .extend(owners.map(|&(owner, symbol)| (import.name, owner, symbol)));
        } else {
            rows.informational.extend(import.multiline_site);
        }
    }
    rows.unfollowed
        .sort_unstable_by_key(|&(name, owner, symbol)| (name.start_byte(), owner, symbol));
    rows
}

/// 変数を、名前を書かずに読み書きできる書き方 (`import *`・`exec`・`globals()`・`sys.modules` など) が無いか。
/// `setattr` や `__class__` のように、変数の値を取り出さないものは数えない。
pub(crate) fn names_are_written(root: Node<'_>, source: &[u8]) -> bool {
    let mut has_builtin_label = false;
    let mut reaches_builtins_module = false;
    let mut has_modules_label = false;
    let mut names_sys = false;
    let opens_namespace = root.has_error()
        || any_node(root, Children::Named, |node| {
            if matches!(node.kind(), "wildcard_import" | "exec_statement") {
                return true;
            }
            if node.kind() != "identifier" {
                return false;
            }
            match &*normalized(node.utf8_text(source).unwrap_or_default()) {
                "__builtins__" | "__dict__" | "__globals__" | "f_globals" | "f_locals" => {
                    return true;
                }
                // `model.eval()` や `model.modules()` は、別のもの。
                "exec" | "eval" | "globals" | "locals" | "vars" if is_label(node) => {
                    has_builtin_label = true;
                }
                "modules" if is_label(node) => has_modules_label = true,
                "exec" | "eval" | "globals" | "locals" | "vars" | "modules" => return true,
                "builtins" | "__builtin__" | "import_module" | "__import__" => {
                    reaches_builtins_module = true;
                }
                "sys" => names_sys = true,
                _ => {}
            }
            false
        });
    !opens_namespace
        && !(has_builtin_label && reaches_builtins_module)
        && !(has_modules_label && names_sys)
}

/// 属性・キーワード引数・宣言の名前か。変数を指さない。
fn is_label(name: Node<'_>) -> bool {
    name.parent().is_some_and(|parent| {
        let field = match parent.kind() {
            "attribute" => "attribute",
            "keyword_argument" | "function_definition" | "class_definition" => "name",
            _ => return false,
        };
        parent.child_by_field_name(field) == Some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    #[test]
    fn python_names_are_written_unless_the_file_opens_a_namespace() {
        for (source, expected) in [
            ("from rates import convert as tax\ntax(1)\n", true),
            // 変数の値を取り出さない操作と、同じ名前の属性や引数。
            (
                "class Box[T]:\n    def __setattr__(self, name, value): pass\n    def __getattr__(self, name): pass\ntype Row = int\nsetattr(box, 'a', 1)\nprint(box.__class__)\n",
                true,
            ),
            (
                "model.eval()\nmodel.modules()\ntrain(eval=True, vars=1)\ndef locals(self): pass\n",
                true,
            ),
            ("import sys\nsys.exit(1)\n", true),
            ("import importlib\nimportlib.import_module('rates')\n", true),
            ("from rates import *\n", false),
            ("eval('tax(1)')\n", false),
            ("exec('tax(1)')\n", false),
            ("globals()['tax'](1)\n", false),
            ("vars()['tax'](1)\n", false),
            ("run = locals\n", false),
            ("report.__dict__['tax'](1)\n", false),
            (
                "import sys\ngetattr(sys.modules[__name__], 'tax')(1)\n",
                false,
            ),
            (
                "from sys import modules\ngetattr(modules[__name__], 'tax')(1)\n",
                false,
            ),
            (
                "import inspect\ninspect.currentframe().f_globals['tax'](1)\n",
                false,
            ),
            ("import builtins\nbuiltins.eval('tax(1)')\n", false),
            ("__import__('builtins').exec('tax(1)')\n", false),
            ("def broken(\n", false),
        ] {
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            assert_eq!(
                names_are_written(tree.root_node(), source.as_bytes()),
                expected,
                "{source}"
            );
        }
    }

    /// `rates.convert` だけを変えたとき、`# hit` を付けた行だけが載るか。
    fn assert_hits(source: &str) {
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        let mut actual = Vec::new();
        visit_reads(
            tree.root_node(),
            source.as_bytes(),
            |module, name| match (module, name) {
                ("rates", "convert") => vec![(0, 0)],
                _ => Vec::new(),
            },
            |node, _, _| actual.push(node.start_position().row),
        );
        actual.sort_unstable();
        actual.dedup();
        let expected: Vec<_> = source
            .lines()
            .enumerate()
            .filter(|(_, line)| line.ends_with("# hit"))
            .map(|(row, _)| row)
            .collect();
        assert_eq!(actual, expected, "{source}");
    }

    const IMPORT: &str = "from rates import convert as tax\n";

    #[test]
    fn python_alias_calls_reach_every_import_that_may_have_run() {
        for source in [
            // 条件付きの import。ブロックの外の関数と、後の文から呼ぶ。
            "try:\n    from fast import convert as tax\nexcept ImportError:\n    from rates import convert as tax\ntax(1)  # hit\ndef run():\n    return tax(1)  # hit\n",
            "try:\n    from rates import convert as tax\nexcept ImportError:\n    def tax(amount):\n        return amount\ntax(1)  # hit\n",
            "tax = None\nif fast:\n    from rates import convert as tax\nif tax:  # hit\n    tax(1)  # hit\n",
            "def run(tax=None):\n    if tax is None:\n        from rates import convert as tax\n    return tax(1)  # hit\n",
            "for name in names:\n    if ready:\n        tax(1)  # hit\n    from rates import convert as tax\n    ready = True\n",
            // 取り込んだ関数を包むか、束縛しないことのある文。
            "from rates import convert as tax\ntax = cached(tax)  # hit\ntax(1)  # hit\n",
            "from rates import convert as tax\ntax: object\ntax(1)  # hit\n",
            "from rates import convert as tax\nfast and (tax := other)\ntax(1)  # hit\n",
            "from rates import convert as tax\n[(fast and (tax := other)) or tax(1) for fast in modes]  # hit\n",
            "from rates import convert as tax\nfor tax in taxes:\n    tax(1)\ntax(1)  # hit\n",
            "from rates import convert as tax\ntry:\n    run()\nexcept Error as tax:\n    pass\ntax(1)  # hit\n",
            // 関数が外側の名前を束縛する。
            "def load():\n    global tax\n    from rates import convert as tax\ndef run():\n    return tax(1)  # hit\nload()\ntax(1)  # hit\n",
            "from rates import convert as tax\ndef run():\n    global tax\n    tax(1)  # hit\n    tax = other\n",
            "def outer():\n    tax = None\n    def load():\n        nonlocal tax\n        from rates import convert as tax\n    load()\n    return tax(1)  # hit\n",
            // class の本体で束縛する名前は、束縛する前ならモジュールから読む。
            "from rates import convert as tax\ndef run(tax):\n    class Box:\n        tax(1)  # hit\n        tax = other\n        tax(1)\n",
            "from rates import convert as tax\nclass Box:\n    tax(1)  # hit\n    from other import convert as tax\n    tax(1)\n    def run(self):\n        return tax(1)  # hit\n",
            // 後で評価する式。
            "from rates import convert as tax\nvalues = (tax(1) for _ in taxes)  # hit\ntax = other\n",
            // 構文エラーと、正規化すると同じになる綴り。
            "from rates import convert as tax\ntax(1)  # hit\ndef broken(\n",
            "from rates import convert as ｔａｘ\ntax(1)  # hit\n",
        ] {
            assert_hits(source);
        }
    }

    #[test]
    fn python_alias_calls_stop_at_bindings_that_replace_the_import() {
        for tail in [
            // 呼び出しの前に必ず済む束縛。囲むブロックにあってもよい。
            "tax = other\ntax(1)\n",
            "tax = other\nif fast:\n    tax(1)\n",
            "from other import convert as tax\ntax(1)\n",
            "import tax\ntax(1)\n",
            "def tax(amount):\n    return amount\ntax(1)\n",
            "with opened() as tax:\n    tax(1)\n",
            "if fast:\n    tax = other\n    tax(1)\nelse:\n    tax(2)  # hit\n",
            "tax = other\n[tax(1) for _ in taxes]\nclass Box:\n    tax(1)\n",
            // 別のスコープの束縛。
            "def run(tax):\n    return tax(1)\n",
            "def run(ｔａｘ):\n    return tax(1)\n",
            "def run():\n    tax = other\n    return tax(1)\n",
            "def run():\n    if fast:\n        tax = other\n    return tax(1)\n",
            "def run():\n    return [(fast and (tax := other)) or tax(1) for fast in modes]\n",
            "[tax(1) for tax in taxes]\n",
            "(lambda tax: tax(1))(other)\n",
        ] {
            assert_hits(&format!("{IMPORT}{tail}"));
        }
        // 前の束縛に隠れても、後の import はまた届く。
        assert_hits(&format!("tax = other\n{IMPORT}tax(1)  # hit\n"));
        // ループの外では、後の import は前の呼び出しに届かない。
        assert_hits(&format!("tax(1)\n{IMPORT}"));
    }

    #[test]
    fn python_alias_values_are_read_wherever_an_expression_uses_them() {
        for line in [
            // 渡す・残す・返す値。
            "print(list(map(tax, amounts)))",
            "print(sorted(amounts, key=tax))",
            "print(partial(tax)(100))",
            "print(tax(100), tax)",
            "first = taxed = tax",
            "taxed: object = tax",
            "HANDLERS = {'tax': tax}",
            "def pick(): return tax",
            "pick = lambda: tax",
            "values = [tax for _ in amounts]",
            "values = (amount for amount in tax)",
            "text = f'{amount:{tax}}'",
            // 関数と class の外側で評価する式。
            "def report(amounts, apply=tax): pass",
            "def report(amounts, *, apply: object = tax): pass",
            "pick = lambda amount, apply=tax: apply",
            "class Report(Base, metaclass=tax): pass",
            // 属性の受け手と添字。代入先や消す式の中でも読む。
            "tax.cache_clear()",
            "tax.rate = 10",
            "rates[tax] = 10",
            "del rates[tax], tax.rate",
            "tax += 1",
            // 型の中。
            "rate: Annotated[int, tax] = 10",
            "def report(rate: tax): pass",
            "def report(amount) -> tax: pass",
            "type Rate = tax",
        ] {
            assert_hits(&format!("{IMPORT}{line}  # hit\n"));
        }
        for tail in [
            "@tax  # hit\ndef report(): pass\n",
            "@app.get(handlers=[tax])  # hit\nclass Report: pass\n",
            "class Report:\n    apply = staticmethod(tax)  # hit\n    def run(self):\n        return tax  # hit\n",
            "match amount:\n    case tax.RATE:  # hit\n        pass\n    case tax():  # hit\n        pass\n    case 1 if tax:  # hit\n        pass\n",
        ] {
            assert_hits(&format!("{IMPORT}{tail}"));
        }
    }

    #[test]
    fn python_alias_names_that_are_not_read_are_skipped() {
        for tail in [
            // 変数を指さない名前。
            "report.tax(report.tax)\n",
            "report.tax = 10\n",
            "report(tax=1)\n",
            "class Report(tax=1): pass\n",
            "__all__ = ['tax']\n",
            // 束縛する名前と、宣言するか消すだけの名前。
            "tax = 10\n",
            "tax: int\n",
            "first, (*tax, [tax]) = amounts\n",
            "for tax, first in amounts: pass\n",
            "with opened() as (tax, [*tax]): pass\n",
            "print(tax := 10)\n",
            "values = [1 for tax in amounts]\n",
            "def tax(tax, *args, **kwargs): pass\n",
            "def report(amount, /, tax: int = 1, *, first=1): pass\n",
            "def report(*tax): pass\n",
            "pick = lambda first, **tax: first\n",
            "class tax: pass\n",
            "from other import tax\n",
            "global tax\ndel tax, first\n",
            // `case` のパターン。
            "match amount:\n    case [tax, 1] | [1, tax]: pass\n    case [1, *tax] | {'k': 1, **tax}: pass\n    case Rate(tax=1) | rates.tax: pass\n    case Rate(amount=tax) | (1 as tax): pass\n",
        ] {
            assert_hits(&format!("{IMPORT}{tail}"));
        }
    }

    #[test]
    fn python_alias_values_follow_the_same_scopes_as_calls() {
        for tail in [
            // 隠れているもの。
            "tax = other\nprint(map(tax, amounts))\n",
            "def tax(amount): pass\nHANDLERS = [tax]\n",
            "def report(tax, amounts):\n    return map(tax, amounts)\n",
            "def report(amounts):\n    tax = other\n    return map(tax, amounts)\n",
            "def report(amount):\n    match amount:\n        case tax:\n            return tax\n",
            "for tax in taxes:\n    print(map(tax, amounts))\n",
            "print([tax for tax in taxes])\n",
            "tax = other\ndef report(rate: tax): pass\n",
            // 束縛する前に評価する値。
            "tax = cached(tax)  # hit\nHANDLERS = [tax]  # hit\n",
            "def tax(amount, apply=tax):  # hit\n    return apply(amount)\n",
            "@cached(tax)  # hit\ndef tax(amount): pass\n",
            "def report(tax=tax):  # hit\n    return tax\n",
            "for tax in tax:  # hit\n    print(tax)\n",
            "with tax as tax:  # hit\n    print(tax)\n",
            "rates[tax], tax = 1, other  # hit\nHANDLERS = [tax]\n",
            // 右辺の無い、括弧付きの注釈は束縛しない。
            "def report(amounts): (tax): object; return map(tax, amounts)  # hit\n",
        ] {
            assert_hits(&format!("{IMPORT}{tail}"));
        }
        // 型は後で評価することがあるので、後の import も届く。
        assert_hits(&format!(
            "def report(rate: tax): pass  # hit\nclass Report:\n    rate: tax  # hit\nHANDLERS = [tax]\n{IMPORT}"
        ));
    }
}
