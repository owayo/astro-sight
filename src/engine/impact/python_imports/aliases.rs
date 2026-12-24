//! from-import の別名を直接呼ぶ位置を、取り込みうる変更した関数に帰属させる。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::normalized;
use crate::engine::python_scope::{self, collect_targets, parameter_target};
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};

/// 変更した関数を取り込みうる、別名の import。
struct Import {
    local: String,
    /// 取り込みうる関数 (変更したファイルとシンボル)。1 つに決められなければ複数になる。
    owners: Vec<(u32, u32)>,
    multiline_site: Option<(u32, u32)>,
}

/// 名前を束縛する文。
struct Binding<'a> {
    /// 変更した関数を取り込みうる import。ほかの束縛は `None`。
    import: Option<&'a Import>,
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
    /// 同じスコープで囲む、最も外側のループの範囲。
    repeats: Option<(usize, usize)>,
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

struct Call<'a, 'tree> {
    callee: Node<'tree>,
    name: &'a str,
    scope: usize,
    site: Site,
}

fn direct_callee(node: Node<'_>) -> Option<Node<'_>> {
    let mut callee = node.child_by_field_name("function")?;
    while callee.kind() == "parenthesized_expression" {
        let mut cursor = callee.walk();
        callee = callee
            .named_children(&mut cursor)
            .find(|child| !child.is_extra())?;
    }
    (callee.kind() == "identifier").then_some(callee)
}

fn imported_aliases(
    root: Node<'_>,
    source: &[u8],
    resolve: &mut impl FnMut(&str, &str) -> Vec<(u32, u32)>,
) -> HashMap<usize, Import> {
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

/// 複数行 import を情報扱いにする前に、別名の値がコールバックなどへ渡る例を外す。
fn multiline_import_sites(
    root: Node<'_>,
    source: &[u8],
    imports: &HashMap<usize, Import>,
) -> HashSet<(u32, u32)> {
    let names: HashSet<_> = imports
        .values()
        .filter(|import| import.multiline_site.is_some())
        .map(|import| import.local.as_str())
        .collect();
    if names.is_empty() {
        return HashSet::new();
    }
    let mut handled = HashSet::new();
    let mut value_uses = HashSet::new();
    let _ = walk_preorder(root, Children::Named, |node, _| {
        if handled.remove(&node.id()) {
            return ControlFlow::Continue(Walk::Skip);
        }
        match node.kind() {
            "import_statement" | "import_from_statement" => {
                return ControlFlow::Continue(Walk::Skip);
            }
            "call" => handled.extend(direct_callee(node).map(|n| n.id())),
            "function_definition" | "class_definition" | "keyword_argument" => {
                handled.extend(node.child_by_field_name("name").map(|n| n.id()));
            }
            "attribute" => handled.extend(node.child_by_field_name("attribute").map(|n| n.id())),
            "parameters" | "lambda_parameters" => {
                let mut cursor = node.walk();
                handled.extend(
                    node.named_children(&mut cursor)
                        .filter_map(parameter_target)
                        .map(|n| n.id()),
                );
            }
            "identifier" => {
                if let Ok(name) = node.utf8_text(source)
                    && let Some(name) = names.get(&*normalized(name))
                {
                    value_uses.insert(*name);
                }
            }
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    imports
        .values()
        .filter(|import| !value_uses.contains(import.local.as_str()))
        .filter_map(|import| import.multiline_site)
        .collect()
}

/// 別名を束縛する文と、別名を直接呼ぶ位置を、字句スコープごとに集める。
struct Scan<'a, 'tree> {
    source: &'a [u8],
    imports: &'a HashMap<usize, Import>,
    names: HashSet<&'a str>,
    scopes: Vec<Scope<'a>>,
    /// ブロックから、同じスコープでそれを囲むブロックへ。
    blocks: HashMap<usize, Option<usize>>,
    calls: Vec<Call<'a, 'tree>>,
}

impl<'a, 'tree> Scan<'a, 'tree> {
    fn new(source: &'a [u8], imports: &'a HashMap<usize, Import>) -> Self {
        Self {
            source,
            imports,
            names: imports.values().map(|i| i.local.as_str()).collect(),
            scopes: Vec::new(),
            blocks: HashMap::new(),
            calls: Vec::new(),
        }
    }

    /// `node` の綴りが別名なら、その名前。
    fn alias(&self, node: Node<'_>) -> Option<&'a str> {
        let name = normalized(node.utf8_text(self.source).ok()?);
        self.names.get(&*name).copied()
    }

    /// `target` に現れる別名を、`binding` の束縛として記録する。
    fn bind(&mut self, scope: usize, target: Node<'_>, binding: impl Fn(&str) -> Binding<'a>) {
        let mut targets = HashSet::new();
        collect_targets(target, self.source, &mut targets);
        for target in &targets {
            if let Some(&name) = self.names.get(&*normalized(target)) {
                self.record(scope, name, binding(name));
            }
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
        let target = match kind {
            "assignment" | "augmented_assignment" => node.child_by_field_name("left"),
            // 繰り返しの変数は、本体に入るたびに束縛する。
            "for_statement" => {
                let left = node.child_by_field_name("left");
                block = node.child_by_field_name("body").map(|body| body.id());
                end = left.map(|left| left.end_byte());
                left
            }
            "as_pattern" => node.child_by_field_name("alias"),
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
            _ => None,
        };
        let Some(target) = target else {
            return;
        };
        let source = self.source;
        let value = node.child_by_field_name("right");
        self.bind(scope, target, |name| Binding {
            import: None,
            end,
            block,
            replaces: match kind {
                "for_statement" => true,
                // `with_tax = cached(with_tax)` は、取り込んだ関数を包んでいるだけのことがある。
                "assignment" => value.is_some_and(|value| {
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
            let (nodes, outside) = if is_comprehension {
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
                    let site = Site {
                        start: node.start_byte(),
                        block: blocks.last().map_or(outer.block, |&(_, id)| Some(id)),
                        repeats: outer
                            .repeats
                            .or_else(|| loops.first().map(|&(_, range)| range)),
                    };
                    if Some(node) == outside {
                        return ControlFlow::Continue(Walk::Skip);
                    }
                    match node.kind() {
                        "block" => {
                            self.blocks.insert(node.id(), site.block);
                            blocks.push((depth, node.id()));
                        }
                        "for_statement" | "while_statement" => {
                            loops.push((depth, (node.start_byte(), node.end_byte())));
                        }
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
                        kind => {
                            match kind {
                                "global_statement" | "nonlocal_statement" if index != 0 => {
                                    let mut cursor = node.walk();
                                    for name in node.named_children(&mut cursor) {
                                        if let Some(name) = self.alias(name) {
                                            let global = kind == "global_statement";
                                            self.scopes[index].outer.insert(name, global);
                                        }
                                    }
                                }
                                "for_in_clause" => {
                                    if let Some(left) = node.child_by_field_name("left") {
                                        self.bind(index, left, |_| first_binding());
                                    }
                                }
                                "call" => {
                                    if let Some(callee) = direct_callee(node)
                                        && let Some(name) = self.alias(callee)
                                    {
                                        self.calls.push(Call {
                                            callee,
                                            name,
                                            scope: index,
                                            site,
                                        });
                                    }
                                }
                                _ => self.statement(index, node, site.block),
                            }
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
                        (node, parent, site.and(declared_at))
                    } else {
                        (node, Some(index), site)
                    });
                    ControlFlow::Continue(Walk::Skip)
                });
            }
        }
    }

    /// 呼び出しの時点で別名が指しうる import。無関係な束縛に隠れていると分かれば空になる。
    fn reaching(&self, call: &Call<'a, 'tree>) -> Vec<&'a Import> {
        let mut found = Vec::new();
        let mut current = Some(call.scope);
        let mut site = Some(call.site);
        while let Some(here) = current {
            let scope = &self.scopes[here];
            if let Some(&global) = scope.outer.get(call.name) {
                current = if global { Some(0) } else { scope.parent };
                site = None;
                continue;
            }
            if let Some(bindings) = scope.bindings.get(call.name) {
                let last = site.and_then(|site| self.last_replacement(bindings, site));
                let reaches = |binding: &&Binding<'a>| match (site, binding.end) {
                    (Some(site), Some(end)) => {
                        last.is_none_or(|last| end >= last)
                            && (end <= site.start
                                || site
                                    .repeats
                                    .is_some_and(|(from, to)| from <= end && end <= to))
                    }
                    _ => true,
                };
                let reached = bindings.iter().filter(reaches);
                found.extend(reached.filter_map(|binding| binding.import));
                if !scope.is_class || last.is_some() {
                    break;
                }
                // class の本体で束縛する名前は、束縛する前ならモジュールから読む (囲む関数は見ない)。
                site = site.and(scope.site).filter(|_| scope.parent == Some(0));
                current = Some(0);
                continue;
            }
            site = site.and(scope.site);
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

/// 別名を直接呼ぶ位置ごとに、取り込みうる変更した関数を `emit` に渡す。`resolve` は、モジュールと名前から
/// その関数を返す。戻り値は、情報扱いにできる複数行 import の位置。
pub(in crate::engine::impact) fn visit_calls<'tree>(
    root: Node<'tree>,
    source: &[u8],
    mut resolve: impl FnMut(&str, &str) -> Vec<(u32, u32)>,
    mut emit: impl FnMut(Node<'tree>, u32, u32),
) -> HashSet<(u32, u32)> {
    if memchr::memmem::find(source, b"as").is_none() {
        return HashSet::new();
    }
    let imports = imported_aliases(root, source, &mut resolve);
    if imports.is_empty() {
        return HashSet::new();
    }
    let mut scan = Scan::new(source, &imports);
    scan.run(root);
    for call in &scan.calls {
        let mut owners: Vec<_> = scan
            .reaching(call)
            .into_iter()
            .flat_map(|import| import.owners.iter().copied())
            .collect();
        owners.sort_unstable();
        owners.dedup();
        for (owner, symbol) in owners {
            emit(call.callee, owner, symbol);
        }
    }
    multiline_import_sites(root, source, &imports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `rates.convert` だけを変えたとき、`# hit` を付けた行の呼び出しだけが載るか。
    fn assert_hits(source: &str) {
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        let mut actual = Vec::new();
        visit_calls(
            tree.root_node(),
            source.as_bytes(),
            |module, name| match (module, name) {
                ("rates", "convert") => vec![(0, 0)],
                _ => Vec::new(),
            },
            |node, _, _| actual.push(node.start_position().row),
        );
        actual.sort_unstable();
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
            "tax = None\nif fast:\n    from rates import convert as tax\nif tax:\n    tax(1)  # hit\n",
            "def run(tax=None):\n    if tax is None:\n        from rates import convert as tax\n    return tax(1)  # hit\n",
            "for name in names:\n    if ready:\n        tax(1)  # hit\n    from rates import convert as tax\n    ready = True\n",
            // 取り込んだ関数を包むか、束縛しないことのある文。
            "from rates import convert as tax\ntax = cached(tax)\ntax(1)  # hit\n",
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
}
