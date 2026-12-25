//! Go のファイルに書いた名前が、ほかのファイルの関数やメソッドを指しうるか。
//!
//! impact が無関係な同名の行を外すために使う。ローカルの宣言は、宣言の終わりからブロックの終わり
//! まで効く (`total := total(xs)` の右辺は、パッケージの `total` を指す)。`refs` の出現一覧は変えない。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;

use tree_sitter::{Node, Point};

use super::tree_walk::{Children, Walk, walk_preorder};

/// 名前の出現が指しうるもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GoName {
    /// ローカルの宣言に隠れていない裸の名前。パッケージの宣言を指しうる。
    Bare,
    /// `x.name` の `name`。値のフィールドかメソッド、または import したパッケージの宣言を指す。
    Selected,
    /// インターフェースに書いたメソッドの宣言。
    InterfaceMethod,
    /// 複合リテラルのキー。構造体ではフィールドの名前、配列の添字と map のキーではパッケージの定数や
    /// 変数。関数もメソッドも指さない。
    Key,
    /// ローカルの宣言とその利用、構造体のフィールドの宣言、パッケージの名前。ほかのファイルの宣言を
    /// 指さない。
    Unrelated,
}

/// import 1 つ。
pub(crate) struct GoImport {
    /// 付けた名前。`.` は、名前を付けずに全部を取り込む。書いていなければ `None`。
    alias: Option<String>,
    path: String,
}

/// 参照のある Go のファイル。
pub(crate) struct GoFile {
    /// パッケージ句の名前。読めなければ `None`。
    pub(crate) package: Option<String>,
    /// このファイルで宣言した関数。裸の名前は、ほかのファイルの同じ名前の関数ではなく、これを指す
    /// (別のパッケージか、ビルドの条件で分けた実装)。
    functions: HashSet<String>,
    /// 名前の位置ごとの判定。構文エラーのあるファイルでは `None`。
    names: Option<HashMap<Point, GoName>>,
    /// `x.name` の `name` の位置 → `x`。名前でない式には無い。
    operands: HashMap<Point, String>,
    imports: Vec<GoImport>,
}

impl GoFile {
    /// `root` のファイルに現れた、`wanted` の名前を調べる。
    pub(crate) fn read(root: Node<'_>, source: &[u8], wanted: impl Fn(&str) -> bool) -> Self {
        let mut reader = Reader {
            source,
            wanted,
            open: Vec::new(),
            function_depth: 0,
            bound: HashMap::new(),
            functions: HashSet::new(),
            names: HashMap::new(),
            operands: HashMap::new(),
        };
        let mut imports = Vec::new();
        let readable = !root.has_error();
        if readable {
            let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
                // import に書いた名前は決めない (呼び出し側が、import の行として扱う)。
                if node.kind() == "import_declaration" {
                    read_imports(node, source, &mut imports);
                    return ControlFlow::Continue(Walk::Skip);
                }
                reader.visit(node, depth);
                ControlFlow::Continue(Walk::Descend)
            });
        }
        Self {
            package: package_name(root, source),
            functions: reader.functions,
            names: readable.then_some(reader.names),
            operands: reader.operands,
            imports,
        }
    }

    /// `point` の `x.name` の `x` が、経路 `path` で import したパッケージか。`package` は、そのパッケージの名前。
    pub(crate) fn selects_from(&self, point: Point, path: &str, package: Option<&str>) -> bool {
        let Some(operand) = self.operands.get(&point) else {
            return false;
        };
        let mut imports = self.imports.iter().filter(|import| import.path == path);
        imports.any(|import| match &import.alias {
            Some(alias) => alias == operand,
            None => package.is_none_or(|package| package == operand),
        })
    }

    /// 経路 `path` のパッケージの宣言を、修飾せずに使えるか。`path` が分からなければ、どれかの import でそう書くか。
    pub(crate) fn has_dot_import(&self, path: Option<&str>) -> bool {
        self.imports.iter().any(|import| {
            import.alias.as_deref() == Some(".") && path.is_none_or(|path| import.path == path)
        })
    }

    /// `point` から始まる名前の判定。決められなければ `None`。
    pub(crate) fn name_at(&self, point: Point) -> Option<GoName> {
        self.names.as_ref()?.get(&point).copied()
    }

    /// このファイルが関数 `name` を宣言しているか。
    pub(crate) fn declares_function(&self, name: &str) -> bool {
        self.functions.contains(name)
    }
}

fn read_imports(declaration: Node<'_>, source: &[u8], found: &mut Vec<GoImport>) {
    let _: ControlFlow<()> = walk_preorder(declaration, Children::Named, |node, _| {
        let text = |name| {
            let node: Node<'_> = node.child_by_field_name(name)?;
            node.utf8_text(source).ok()
        };
        if node.kind() == "import_spec"
            && let Some(path) = text("path")
        {
            found.push(GoImport {
                alias: text("name").map(str::to_owned),
                path: path.trim_matches(['"', '`']).to_owned(),
            });
        }
        ControlFlow::Continue(Walk::Descend)
    });
}

/// `dir` の中のフォルダ `directory` のパッケージを import する経路。囲むモジュールが無ければ `None`。
pub(crate) fn import_path(dir: &Path, directory: &str) -> Option<String> {
    let mut module = directory;
    loop {
        if let Ok(text) = std::fs::read_to_string(dir.join(module).join("go.mod")) {
            let mut lines = text.lines();
            let name = lines.find_map(|line| line.trim().strip_prefix("module "))?;
            let name = name.split("//").next()?.trim().trim_matches('"');
            let rest = directory[module.len()..].trim_start_matches('/');
            return Some(match rest {
                "" => name.to_owned(),
                rest => format!("{name}/{rest}"),
            });
        }
        if module.is_empty() {
            return None;
        }
        module = module.rsplit_once('/').map_or("", |(outer, _)| outer);
    }
}

/// パッケージ句の名前。
pub(crate) fn package_name(root: Node<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = root.walk();
    let clause = root
        .named_children(&mut cursor)
        .find(|child| child.kind() == "package_clause")?;
    let mut cursor = clause.walk();
    clause
        .named_children(&mut cursor)
        .find(|child| child.kind() == "package_identifier")?
        .utf8_text(source)
        .ok()
        .map(str::to_owned)
}

/// 走査で開いている構文。
enum Open<'s> {
    Scope(Scope<'s>),
    /// 終わった後から、囲むスコープで有効になる宣言。
    Declaration(Vec<&'s str>),
}

#[derive(Default)]
struct Scope<'s> {
    /// 関数の本体のスコープ。この外の `var`・`const`・`type` はパッケージの宣言。
    is_function: bool,
    names: Vec<&'s str>,
    /// 本体のノードと、そこに入ってから有効になる名前 (引数と、型 switch の変数)。
    in_body: Option<(usize, Vec<&'s str>)>,
    /// 型 switch の `switch v := x.(type)` の `v`。節ごとに宣言される。
    in_clauses: Vec<&'s str>,
}

struct Reader<'s, F> {
    source: &'s [u8],
    wanted: F,
    /// (根からの深さ, 構文)
    open: Vec<(usize, Open<'s>)>,
    /// 開いている関数の数。
    function_depth: usize,
    /// 有効なローカルの宣言の数。
    bound: HashMap<&'s str, usize>,
    functions: HashSet<String>,
    names: HashMap<Point, GoName>,
    operands: HashMap<Point, String>,
}

impl<'s, F: Fn(&str) -> bool> Reader<'s, F> {
    fn visit(&mut self, node: Node<'_>, depth: usize) {
        self.close(depth);
        if let Some((_, Open::Scope(scope))) = self.open.last_mut()
            && let Some((_, names)) = scope.in_body.take_if(|(body, _)| *body == node.id())
        {
            self.bind(names);
        }
        match node.kind() {
            "function_declaration" | "method_declaration" | "func_literal" => {
                if node.kind() == "function_declaration"
                    && let Some(name) = node.child_by_field_name("name")
                {
                    self.functions.extend(self.text(name).map(str::to_owned));
                }
                self.open_function(node, depth);
            }
            "type_spec" | "type_alias" => {
                // 型の名前は、その型の定義の中でも有効。
                if self.function_depth > 0 {
                    let names = self.declare_field(node, "name");
                    self.bind(names);
                }
                self.open_scope(depth, Scope::default());
                let names = self.type_parameters(node);
                self.bind(names);
            }
            "block"
            | "if_statement"
            | "for_statement"
            | "expression_switch_statement"
            | "expression_case"
            | "select_statement"
            | "communication_case" => self.open_scope(depth, Scope::default()),
            "type_switch_statement" => {
                let in_clauses = self.declare_list(node.child_by_field_name("alias"));
                self.open_scope(
                    depth,
                    Scope {
                        in_clauses,
                        ..Default::default()
                    },
                );
            }
            "type_case" | "default_case" => {
                let names = match self.open.last() {
                    Some((_, Open::Scope(scope))) => scope.in_clauses.clone(),
                    _ => Vec::new(),
                };
                let mut cursor = node.walk();
                let in_body = node
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "statement_list")
                    .map(|body| (body.id(), names));
                self.open_scope(
                    depth,
                    Scope {
                        in_body,
                        ..Default::default()
                    },
                );
            }
            "short_var_declaration" => self.open_declaration(node, depth, "left"),
            // `for total = range ch` と `case total = <-ch:` は、宣言ではなく代入。
            "range_clause" | "receive_statement" if has_token(node, ":=") => {
                self.open_declaration(node, depth, "left");
            }
            "var_spec" | "const_spec" if self.function_depth > 0 => {
                self.open_declaration(node, depth, "name");
            }
            // 引数の名前は宣言。関数の型とインターフェースの引数の名前は、どこからも指せない。
            "parameter_declaration"
            | "variadic_parameter_declaration"
            | "type_parameter_declaration" => {
                self.declare_field(node, "name");
            }
            "selector_expression" => {
                let name = node.child_by_field_name("field");
                self.mark(name, GoName::Selected);
                self.select(name, node.child_by_field_name("operand"));
            }
            // `shop.Convert[int](1)` の `shop.Convert` は、型の形で読まれる。
            "qualified_type" => {
                let name = node.child_by_field_name("name");
                self.mark(name, GoName::Selected);
                self.select(name, node.child_by_field_name("package"));
            }
            "method_elem" => {
                self.mark(node.child_by_field_name("name"), GoName::InterfaceMethod);
            }
            "keyed_element" => {
                // 構造体ではフィールドの名前。配列の添字と map のキーに、関数の値は使えない。
                let key = node.child_by_field_name("key").and_then(only_child);
                if let Some(name) = key.filter(|name| name.kind() == "identifier") {
                    let hidden = self.text(name).is_some_and(|name| self.is_hidden(name));
                    let found = if hidden {
                        GoName::Unrelated
                    } else {
                        GoName::Key
                    };
                    self.mark(Some(name), found);
                }
            }
            // `convert[int](1)` の `convert` は、型の名前として読まれる。
            "identifier" | "type_identifier" => {
                if let Some(name) = self.text(node) {
                    let found = if self.is_hidden(name) {
                        GoName::Unrelated
                    } else {
                        GoName::Bare
                    };
                    self.names.entry(node.start_position()).or_insert(found);
                }
            }
            "field_identifier" | "package_identifier" if self.text(node).is_some() => {
                self.names
                    .entry(node.start_position())
                    .or_insert(GoName::Unrelated);
            }
            _ => {}
        }
    }

    /// `x.name` の `name` を、`x` から選んだものとして記録する。
    fn select(&mut self, name: Option<Node<'_>>, operand: Option<Node<'_>>) {
        let Some(name) = name.filter(|name| self.text(*name).is_some()) else {
            return;
        };
        let operand = operand
            .filter(|operand| matches!(operand.kind(), "identifier" | "package_identifier"))
            .and_then(|operand| operand.utf8_text(self.source).ok());
        if let Some(operand) = operand {
            self.operands
                .insert(name.start_position(), operand.to_owned());
        }
    }

    /// ローカルの宣言に隠れているか。
    fn is_hidden(&self, name: &str) -> bool {
        self.bound.get(name).is_some_and(|&count| count > 0)
    }

    /// 深さ `depth` 以下に戻ったので、そこまでに終わった構文を閉じる。
    fn close(&mut self, depth: usize) {
        while self.open.last().is_some_and(|(opened, _)| *opened >= depth) {
            match self.open.pop() {
                Some((_, Open::Declaration(names))) => self.bind(names),
                Some((_, Open::Scope(scope))) => {
                    self.function_depth -= usize::from(scope.is_function);
                    for name in scope.names {
                        if let Some(count) = self.bound.get_mut(name) {
                            *count -= 1;
                        }
                    }
                }
                None => {}
            }
        }
    }

    /// 囲むスコープで `names` を有効にする。
    fn bind(&mut self, names: Vec<&'s str>) {
        let scope = self.open.iter_mut().rev().find_map(|(_, open)| match open {
            Open::Scope(scope) => Some(scope),
            Open::Declaration(_) => None,
        });
        if let Some(scope) = scope {
            for name in names {
                *self.bound.entry(name).or_default() += 1;
                scope.names.push(name);
            }
        }
    }

    fn open_scope(&mut self, depth: usize, scope: Scope<'s>) {
        self.function_depth += usize::from(scope.is_function);
        self.open.push((depth, Open::Scope(scope)));
    }

    fn open_declaration(&mut self, node: Node<'_>, depth: usize, field: &str) {
        let names = if field == "left" {
            self.declare_list(node.child_by_field_name(field))
        } else {
            self.declare_field(node, field)
        };
        self.open.push((depth, Open::Declaration(names)));
    }

    /// 型引数は宣言全体で、引数・レシーバー・名前付きの戻り値は本体で有効になる。
    fn open_function(&mut self, node: Node<'_>, depth: usize) {
        let mut type_parameters = self.type_parameters(node);
        let mut parameters = Vec::new();
        for field in ["receiver", "parameters", "result"] {
            let Some(list) = node
                .child_by_field_name(field)
                .filter(|list| list.kind() == "parameter_list")
            else {
                continue;
            };
            let mut cursor = list.walk();
            for parameter in list.named_children(&mut cursor) {
                parameters.extend(self.declare_field(parameter, "name"));
                if field == "receiver" {
                    type_parameters.extend(self.receiver_type_parameters(parameter));
                }
            }
        }
        self.open_scope(
            depth,
            Scope {
                is_function: true,
                in_body: node
                    .child_by_field_name("body")
                    .map(|body| (body.id(), parameters)),
                ..Default::default()
            },
        );
        self.bind(type_parameters);
    }

    fn type_parameters(&mut self, node: Node<'_>) -> Vec<&'s str> {
        let Some(list) = node.child_by_field_name("type_parameters") else {
            return Vec::new();
        };
        let mut cursor = list.walk();
        list.named_children(&mut cursor)
            .flat_map(|parameter| self.declare_field(parameter, "name"))
            .collect()
    }

    /// `func (s *Stack[T]) Push(v T)` のレシーバーの `T` は、型引数の宣言。
    fn receiver_type_parameters(&mut self, parameter: Node<'_>) -> Vec<&'s str> {
        let mut receiver = parameter.child_by_field_name("type");
        while let Some(wrapper) =
            receiver.filter(|ty| matches!(ty.kind(), "pointer_type" | "parenthesized_type"))
        {
            receiver = only_child(wrapper);
        }
        let Some(arguments) = receiver.and_then(|ty| ty.child_by_field_name("type_arguments"))
        else {
            return Vec::new();
        };
        let mut cursor = arguments.walk();
        arguments
            .named_children(&mut cursor)
            .filter_map(|argument| self.declare(only_child(argument)?))
            .collect()
    }

    /// `node` のフィールド `field` に並ぶ名前を、宣言として印を付けて返す。
    fn declare_field(&mut self, node: Node<'_>, field: &str) -> Vec<&'s str> {
        let mut cursor = node.walk();
        node.children_by_field_name(field, &mut cursor)
            .filter_map(|name| self.declare(name))
            .collect()
    }

    /// 式の並び `a, total` の名前を、宣言として印を付けて返す。
    fn declare_list(&mut self, list: Option<Node<'_>>) -> Vec<&'s str> {
        let Some(list) = list else {
            return Vec::new();
        };
        let mut cursor = list.walk();
        list.named_children(&mut cursor)
            .filter_map(|name| self.declare(name))
            .collect()
    }

    fn declare(&mut self, name: Node<'_>) -> Option<&'s str> {
        if !matches!(name.kind(), "identifier" | "type_identifier") {
            return None;
        }
        self.mark(Some(name), GoName::Unrelated);
        self.text(name)
    }

    fn mark(&mut self, name: Option<Node<'_>>, found: GoName) {
        if let Some(name) = name
            && self.text(name).is_some()
        {
            self.names.insert(name.start_position(), found);
        }
    }

    /// 調べる名前なら、その綴り。
    fn text(&self, node: Node<'_>) -> Option<&'s str> {
        node.utf8_text(self.source)
            .ok()
            .filter(|name| (self.wanted)(name))
    }
}

/// コメントを除いて子が 1 つなら、その子。
fn only_child(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    let mut children = node
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra());
    children.next().filter(|_| children.next().is_none())
}

fn has_token(node: Node<'_>, token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| child.kind() == token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `source` に現れる `total` の判定 (出現順)。B = 裸、S = 選択式、I = インターフェースのメソッド、
    /// K = 複合リテラルのキー、. = 無関係。
    fn names(source: &str) -> String {
        let tree = parser::parse_source(source.as_bytes(), LangId::Go).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        let file = GoFile::read(tree.root_node(), source.as_bytes(), |name| name == "total");
        let mut names: Vec<_> = file.names.unwrap().into_iter().collect();
        names.sort_unstable_by_key(|(point, _)| *point);
        names
            .into_iter()
            .map(|(_, name)| match name {
                GoName::Bare => 'B',
                GoName::Selected => 'S',
                GoName::InterfaceMethod => 'I',
                GoName::Key => 'K',
                GoName::Unrelated => '.',
            })
            .collect()
    }

    fn assert_bodies(cases: &[(&str, &str)]) {
        for (body, expected) in cases {
            let source =
                format!("package shop\n\nfunc report(xs []int, ch chan int) {{\n{body}\n}}\n");
            assert_eq!(names(&source), *expected, "{body}");
        }
    }

    /// 裸の名前は、隠す宣言が無ければパッケージの宣言を指しうる。呼び出しのほか、値として渡す形、
    /// 型引数を書いた呼び出し (構文木では型の名前になる) も数える。
    #[test]
    fn names_without_a_local_declaration_can_be_the_package_function() {
        assert_bodies(&[
            ("total(xs)", "B"),
            ("run(total)", "B"),
            ("f := total\nf(xs)", "B"),
            ("go total(xs)\ndefer total(xs)", "BB"),
            ("(total)(xs)", "B"),
            ("_ = []any{total}", "B"),
            ("_ = Row{Sum: total}", "B"),
            ("_ = Row{Sum: total(xs)}", "B"),
            ("_ = map[int]int{total(xs): 1}", "B"),
            ("_ = total[int](1)", "B"),
            ("_ = total[int](1, 2)", "B"),
            ("_ = total[int, string](1)", "B"),
            ("f := total[int]\nf(1)", "B"),
            ("g := total[int, string]\ng(1)", "B"),
            ("_ = total[map[string]int](xs, 1)", "B"),
            ("return total(xs), nil", "B"),
            ("ch <- total(xs)", "B"),
            ("for total(xs) > 0 {\n}", "B"),
            ("switch total(xs) {\ncase total(nil):\n}", "BB"),
        ]);
    }

    #[test]
    fn local_declarations_hide_the_name_from_their_end_to_the_end_of_the_block() {
        assert_bodies(&[
            ("total := 1\nuse(total)", ".."),
            // 宣言の右辺は、まだ外側の名前を指す。
            ("total := total(xs)\nuse(total)", ".B."),
            ("var total = total(xs)\nuse(total)", ".B."),
            ("var total int\nuse(total)", ".."),
            ("var a, total = 1, 2\nuse(total)", ".."),
            ("const total = 1\nuse(total)", ".."),
            ("const (\n\ta = iota\n\ttotal\n)\nuse(total)", ".."),
            ("total, err := total(xs)\nuse(total, err)", ".B."),
            // 宣言より前と、ブロックの外では隠れない。
            ("total(xs)\ntotal := 1\nuse(total)", "B.."),
            ("{\n\ttotal := 1\n\tuse(total)\n}\ntotal(xs)", "..B"),
            ("if ok {\n\ttotal := 1\n\tuse(total)\n}\ntotal(xs)", "..B"),
            // 同じスコープで 2 回目の `:=` の右辺は、1 回目の変数を指す。
            (
                "total := 1\ntotal, err := next(total)\nuse(total, err)",
                "....",
            ),
            (
                "total := 1\n{\n\ttotal := total\n\tuse(total)\n}\nuse(total)",
                ".....",
            ),
            ("total := 1\ntotal = 2\ntotal++\ntotal += 1", "...."),
            (
                "total := map[int]int{}\ntotal[1] = 2\ndelete(total, 1)",
                "...",
            ),
            // 代入だけでは隠れない。
            ("f = total", "B"),
        ]);
    }

    #[test]
    fn statement_headers_and_clauses_open_scopes() {
        assert_bodies(&[
            (
                "for i, total := range xs {\n\tuse(i, total)\n}\ntotal(xs)",
                "..B",
            ),
            // range の右辺は、ループの変数を宣言する前に評価する。
            ("for total := range total(xs) {\n\tuse(total)\n}", ".B."),
            ("for total = range ch {\n}", "B"),
            (
                "for total := 0; total < 3; total++ {\n\tuse(total)\n}\ntotal(xs)",
                "....B",
            ),
            (
                "if total := next(); total > 0 {\n\tuse(total)\n} else if ok {\n\tuse(total)\n} else {\n\tuse(total)\n}\ntotal(xs)",
                ".....B",
            ),
            ("if total := total(xs); total > 0 {\n}", ".B."),
            (
                "switch total := next(); total {\ncase 1:\n\tuse(total)\n}\ntotal(xs)",
                "...B",
            ),
            // 節の中の宣言は、次の節に届かない。
            (
                "switch x {\ncase 1:\n\ttotal := 2\n\tuse(total)\ncase 2:\n\ttotal(xs)\ndefault:\n\ttotal(xs)\n}",
                "..BB",
            ),
            // 型 switch の変数は、節の本体だけで有効。
            (
                "switch total := x.(type) {\ncase int:\n\tuse(total)\ndefault:\n\tuse(total)\n}\ntotal(xs)",
                "...B",
            ),
            ("switch x.(type) {\ncase int:\n\ttotal(xs)\n}", "B"),
            (
                "select {\ncase total := <-ch:\n\tuse(total)\ncase x := <-ch:\n\ttotal(xs)\n}",
                "..B",
            ),
            (
                "select {\ncase total, ok := <-ch:\n\tuse(total, ok)\ndefault:\n\ttotal(xs)\n}",
                "..B",
            ),
            ("select {\ncase total = <-ch:\n}", "B"),
        ]);
    }

    #[test]
    fn function_literals_scope_their_parameters_to_the_body() {
        assert_bodies(&[
            (
                "f := func(total int) int { return total }\nf(1)\ntotal(xs)",
                "..B",
            ),
            (
                "f := func() (total int) { total = 1; return }\nf()\ntotal(xs)",
                "..B",
            ),
            ("f := func(total ...int) { use(total) }\nf()", ".."),
            ("total := 1\nf := func() int { return total }\nf()", ".."),
            // 宣言の前に書いた関数リテラルの中は、外側の名前を指す。
            (
                "f := func() int { return total(xs) }\ntotal := f()\nuse(total)",
                "B..",
            ),
            // 再帰する関数リテラル。`:=` の右辺では、まだ自分を指せない。
            (
                "var total func(int) int\ntotal = func(n int) int { return total(n) }",
                "...",
            ),
            (
                "total := func(n int) int { return total(n) }\ntotal(1)",
                ".B.",
            ),
            // 関数の型の引数の名前は、何も隠さない。
            ("var f func(total int) (sum int)\nf(total(xs))", ".B"),
        ]);
    }

    #[test]
    fn declarations_cover_parameters_receivers_results_and_type_parameters() {
        for (source, expected) in [
            ("func f(total int) int { return total }", ".."),
            ("func f(a, total int) int { return total }", ".."),
            ("func f(total ...int) int { return len(total) }", ".."),
            ("func f() (total int) { total = 1; return }", ".."),
            ("func (total *Row) f() int { return total.id }", ".."),
            // 引数のスコープは本体だけ。
            ("func f(total int, xs [total]int) {}", ".B"),
            ("func f(total int) {}\nfunc g() { total(nil) }", ".B"),
            (
                "func f[total any](v total) total { var x total; return x }",
                "....",
            ),
            (
                "func (s *Stack[total]) f(v total) { var x total; use(x) }",
                "...",
            ),
            ("func (Stack[total]) f() {}\nfunc g() { total(nil) }", ".B"),
            (
                "func f() { type total struct{ id int }; use(total{id: 1}) }",
                "..",
            ),
            ("func f() { type total struct{ next *total } }", ".."),
            ("func f() { type total = int; var x total; use(x) }", ".."),
            (
                "type Box[total any] struct{ v total }\nfunc g() { total(nil) }",
                "..B",
            ),
            ("var f = func(total int) int { return total }", ".."),
            // 本体の無い宣言 (アセンブリの関数)。
            ("func f(total int) int\nfunc g() { total(nil) }", ".B"),
        ] {
            assert_eq!(
                names(&format!("package shop\n\n{source}\n")),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn members_keys_and_packages_are_not_bare_names() {
        for (source, expected) in [
            (
                "func f(r Row) { r.total(1); use(r.total); r.total = 2 }",
                "SSS",
            ),
            (
                "func f(r Row) { r.total.sub(1); r.sub.total(1); (*Row).total(r) }",
                "SSS",
            ),
            ("func f() { shop.total(1); _ = shop.total[int](1) }", "SS"),
            (
                "type Row struct {\n\ttotal int\n\ta, total2, total3 int\n}",
                ".",
            ),
            ("type Row struct {\n\ta, total int\n}", "."),
            (
                "func f() { _ = Row{total: 1}; _ = &shop.Row{total: 1} }",
                "KK",
            ),
            (
                "func f() { _ = []Row{{total: 1}, {total: 2}}; _ = [...]int{total: 1} }",
                "KKK",
            ),
            (
                "func f() { _ = Row{total: total(xs)}; _ = Row{total: total} }",
                "KBKB",
            ),
            ("func f() { _ = Row{/* sum */ total: 1} }", "K"),
            // 変数に隠れたキーは、その変数の値。
            ("func f(total int) { _ = map[int]int{total: 1} }", ".."),
            (
                "type Sum interface {\n\ttotal(xs []int) int\n\tother(total int) (total2 int)\n}",
                "I.",
            ),
            (
                "func f() { var s interface{ total() int }; use(s.total()) }",
                "IS",
            ),
            // import に書いた名前は決めない。
            ("import total \"example.com/total\"", ""),
            (
                "import (\n\ttotal \"example.com/total\"\n)\nfunc f() { total(1) }",
                "B",
            ),
            ("func f() { var r total.Row; use(r) }", "."),
            (
                "func f() {\ntotal:\n\tfor {\n\t\tbreak total\n\t}\n\ttotal(xs)\n}",
                "B",
            ),
            // パッケージの直下の宣言は、ローカルの宣言ではない。
            ("var total = 1\nfunc f() { use(total) }", "BB"),
        ] {
            assert_eq!(
                names(&format!("package shop\n\n{source}\n")),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn reads_the_package_clause_and_declared_functions() {
        let read = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Go).unwrap();
            GoFile::read(tree.root_node(), source.as_bytes(), |name| name == "total")
        };
        let file = read("// Package shop sells.\npackage shop // shop\n\nfunc total() {}\n");
        assert_eq!(file.package.as_deref(), Some("shop"));
        assert!(file.declares_function("total"));
        for source in [
            "package shop\n\nfunc (r Row) total() {}\n",
            "package shop\n\nvar total = func() {}\n",
            "package shop\n\nfunc f() { total := func() {}; total() }\n",
        ] {
            assert!(!read(source).declares_function("total"), "{source}");
        }
        // 構文エラーのあるファイルでは、名前を判定しない。
        let broken = "package shop\n\nfunc f() {\n\ttotal := 1\n\tuse(total\n}\n";
        let file = read(broken);
        assert_eq!(file.package.as_deref(), Some("shop"));
        assert_eq!(file.name_at(Point::new(3, 1)), None);
        assert_eq!(read("func f() {}\n").package, None);
    }

    /// 深く入れ子になったスコープでも、時間が深さの 2 乗にならない。
    #[test]
    fn deep_scopes_are_read_once() {
        crate::engine::tree_walk::run_deep_test_isolated(
            module_path!(),
            "deep_scopes_are_read_once",
            || {
                let depth = 20_000;
                let source = format!(
                    "package shop\nfunc f() {{\n{}total(1)\n{}}}\n",
                    "{ total := total(1)\n".repeat(depth),
                    "}\n".repeat(depth)
                );
                let tree = parser::parse_source(source.as_bytes(), LangId::Go).unwrap();
                let file =
                    GoFile::read(tree.root_node(), source.as_bytes(), |name| name == "total");
                let names = file.names.unwrap();
                assert_eq!(names.len(), 2 * depth + 1);
                // 一番外側の右辺だけがパッケージの宣言を指す。
                let bare = names.values().filter(|name| **name == GoName::Bare).count();
                assert_eq!(bare, 1);
            },
        );
    }

    /// 判定に使うノード名とフィールド名が、Go の文法に実在する。
    #[test]
    fn node_kinds_and_fields_exist_in_the_go_grammar() {
        let language = LangId::Go.ts_language();
        for kind in [
            "import_declaration",
            "package_clause",
            "package_identifier",
            "function_declaration",
            "method_declaration",
            "func_literal",
            "parameter_list",
            "parameter_declaration",
            "variadic_parameter_declaration",
            "type_parameter_declaration",
            "type_spec",
            "type_alias",
            "pointer_type",
            "parenthesized_type",
            "qualified_type",
            "method_elem",
            "block",
            "statement_list",
            "if_statement",
            "for_statement",
            "range_clause",
            "expression_switch_statement",
            "expression_case",
            "type_switch_statement",
            "type_case",
            "default_case",
            "select_statement",
            "communication_case",
            "receive_statement",
            "short_var_declaration",
            "var_spec",
            "const_spec",
            "selector_expression",
            "keyed_element",
            "identifier",
            "type_identifier",
            "field_identifier",
        ] {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{kind}");
        }
        assert_ne!(language.id_for_node_kind(":=", false), 0);
        for field in [
            "name",
            "type",
            "type_parameters",
            "type_arguments",
            "receiver",
            "parameters",
            "result",
            "body",
            "left",
            "alias",
            "field",
            "key",
        ] {
            assert!(language.field_id_for_name(field).is_some(), "{field}");
        }
    }
}
