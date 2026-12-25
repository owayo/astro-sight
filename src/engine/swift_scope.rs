//! Swift のファイルに書いた名前のうち、関数やメソッドを指さないもの。
//!
//! impact が無関係な同名の行を外すために使う。`refs` の出現一覧は変えない。関数を値として渡せる形
//! (`map(convert)`・`rates.convert`・`Rates.convert`・`#selector(convert)`) は、呼び出しでなくても残す。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::{Node, Point};

use super::name_ranges::{Bound, NameRanges};
use super::tree_walk::{Children, Walk, walk_preorder};

/// 名前の判定。
#[derive(Default)]
pub(crate) struct Names {
    /// 関数もメソッドも指さない位置。
    pub(crate) non_functions: HashSet<Point>,
    /// `row.convert` のように、値のメンバーを指す位置。型に属さない関数は指さない。
    pub(crate) members: HashSet<Point>,
}

/// `root` のファイルに現れた `wanted` の名前の判定。
pub(crate) fn names(root: Node<'_>, source: &[u8], wanted: impl Fn(&str) -> bool) -> Names {
    if root.has_error() {
        return Names::default();
    }
    let mut members = HashSet::new();
    // メンバーの位置と、受け手の変数かもしれない名前。束縛が無ければ、モジュールか型の名前かもしれない。
    let mut named = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if node.kind() == "navigation_expression"
            && let Some((member, target)) = member_access(node)
            && member
                .utf8_text(source)
                .is_ok_and(|name| wanted(name.trim_matches('`')))
        {
            if target.kind() == "simple_identifier" {
                named.push((member.start_position(), target));
            } else {
                members.insert(member.start_position());
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    let receivers: HashSet<&str> = named
        .iter()
        .filter_map(|(_, target)| target.utf8_text(source).ok())
        .map(|name| name.trim_matches('`'))
        .collect();
    let non_functions = non_function_names(root, source, |name| {
        wanted(name) || receivers.contains(name)
    });
    let bound = named
        .into_iter()
        .filter(|(_, target)| non_functions.contains(&target.start_position()));
    members.extend(bound.map(|(member, _)| member));
    Names {
        non_functions,
        members,
    }
}

/// `row.convert`・`row?.convert`・`(row!).convert` の、`convert` と `row`。
fn member_access(access: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    let suffix = access.child_by_field_name("suffix")?;
    let member = suffix.child_by_field_name("suffix")?;
    let mut target = access.child_by_field_name("target")?;
    loop {
        let inner = match target.kind() {
            "postfix_expression" => target.child_by_field_name("target"),
            "tuple_expression" => match children(target)[..] {
                [_, inner, _] => Some(inner),
                _ => None,
            },
            _ => None,
        };
        match inner {
            Some(inner) => target = inner,
            None => return Some((member, target)),
        }
    }
}

/// `root` のファイルに現れた `wanted` の名前のうち、関数やメソッドを指さないと言える位置。
///
/// 引数のラベル、enum の case、呼び出しでない `.open`、変数や引数の名前と、それに隠れた裸の名前。構文
/// エラーのあるファイルでは、どの名前も決めない。
pub(crate) fn non_function_names(
    root: Node<'_>,
    source: &[u8],
    wanted: impl Fn(&str) -> bool,
) -> HashSet<Point> {
    if root.has_error() {
        return HashSet::new();
    }
    let mut reader = Reader {
        source,
        wanted,
        ancestors: Vec::new(),
        decided: HashMap::new(),
        bare: Vec::new(),
        bound: HashMap::new(),
        implicit_members: HashSet::new(),
        callee_ends: HashSet::new(),
    };
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.visit(node, depth);
        ControlFlow::Continue(Walk::Descend)
    });
    reader.finish()
}

/// 走査中のノードの祖先。
struct Ancestor<'t> {
    kind: &'t str,
    end: usize,
    /// 囲む型の本体の始まり。型のメンバーは、その型を囲む関数の変数より先に探される。
    type_start: usize,
    /// 直下で開いている `#if` の数。
    conditions: usize,
}

/// 入れ子になったパターンの 1 段。
struct PatternLevel<'t> {
    /// 囲む段の番号。
    outer: usize,
    children: Vec<Node<'t>>,
    /// `let` / `var` の中にあり、裸の名前が束縛になる。
    binds: bool,
    /// 束縛か `_` を含む。
    has_binding: bool,
}

impl<'t> PatternLevel<'t> {
    fn new(outer: usize, children: Vec<Node<'t>>, binds: bool) -> Self {
        Self {
            outer,
            children,
            binds,
            has_binding: false,
        }
    }
}

/// 式として書いた裸の名前。
struct Bare<'s> {
    name: &'s str,
    at: Point,
    start: usize,
    type_start: usize,
}

struct Reader<'s, 't, F> {
    source: &'s [u8],
    wanted: F,
    ancestors: Vec<Ancestor<'t>>,
    /// 隠れているかによらず決まった名前 (`true` = 関数を指さない)。
    decided: HashMap<Point, bool>,
    bare: Vec<Bare<'s>>,
    /// 名前が隠れる範囲。
    bound: HashMap<&'s str, NameRanges<Bound>>,
    /// `.open` の `open` の始まり。
    implicit_members: HashSet<usize>,
    /// 呼び出しの、引数の前の式の終わり。`a ?? .open { … }` の後置クロージャーは式全体に付く形で読まれる
    /// ので、`.open` の親だけを見ても呼び出しと分からない。
    callee_ends: HashSet<usize>,
}

impl<'s, 't, F: Fn(&str) -> bool> Reader<'s, 't, F> {
    fn visit(&mut self, node: Node<'t>, depth: usize) {
        self.ancestors.truncate(depth);
        let kind = node.kind();
        let type_start = match kind {
            "class_body" | "enum_class_body" | "protocol_body" => node.start_byte(),
            _ => self.ancestors.last().map_or(0, |parent| parent.type_start),
        };
        match kind {
            "simple_identifier" => self.visit_name(node, type_start),
            "prefix_expression" => {
                if node.child(0).is_some_and(|operator| operator.kind() == ".")
                    && let Some(target) = node.child_by_field_name("target")
                {
                    self.implicit_members.insert(target.start_byte());
                }
            }
            "call_expression" => {
                self.callee_ends
                    .extend(node.named_child(0).map(|callee| callee.end_byte()));
            }
            "enum_entry" | "tuple_expression" => {
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    self.decide(name, true);
                }
            }
            "enum_type_parameters" => {
                for pair in children(node).windows(2) {
                    if pair[1].kind() == ":" {
                        self.decide(pair[0], true);
                    }
                }
            }
            "property_declaration" => {
                let mut names = Vec::new();
                for pattern in children(node).into_iter().filter(is_pattern) {
                    names.extend(self.read_pattern(children(pattern), true));
                }
                self.bind_after(&names, node);
            }
            "if_statement" | "while_statement" => {
                self.read_conditions(node);
            }
            "guard_statement" => {
                let names = self.read_conditions(node);
                self.bind_after(&names, node);
            }
            "for_statement" => {
                if let Some(item) = node.child_by_field_name("item")
                    && let Some(collection) = node.child_by_field_name("collection")
                {
                    // `for case .some(open) in xs` の `open` は、束縛ではなく比べる式。
                    let item = children(item);
                    let binds = item.first().is_none_or(|first| first.kind() != "case");
                    let names = self.read_pattern(item, binds);
                    self.bind(&names, collection.end_byte(), node.end_byte());
                }
            }
            "switch_entry" => self.read_switch_entry(node),
            "catch_block" => {
                let children = children(node);
                let (names, start) = match children.iter().find(|child| is_pattern(child)) {
                    Some(&pattern) => (
                        self.read_pattern(self::children(pattern), false),
                        pattern.end_byte(),
                    ),
                    None => (vec!["error"], node.start_byte()),
                };
                self.bind(&names, start, node.end_byte());
            }
            "lambda_literal" => {
                let names = self.closure_names(node);
                self.bind_in(&names, node, "statements");
            }
            "function_declaration" | "init_declaration" => {
                let names = self.parameter_names(node, "parameter");
                self.bind_in(&names, node, "function_body");
            }
            "subscript_declaration" => {
                let names = self.parameter_names(node, "parameter");
                self.bind_in(&names, node, "computed_property");
            }
            "computed_setter" | "willset_clause" | "didset_clause" => {
                let name = children(node)
                    .into_iter()
                    .find(|child| child.kind() == "simple_identifier");
                let names = match name {
                    Some(name) => self.declare(name).into_iter().collect(),
                    None if kind == "didset_clause" => vec!["oldValue"],
                    None => vec!["newValue"],
                };
                self.bind_in(&names, node, "statements");
            }
            "directive" => {
                if let Some(parent) = self.ancestors.last_mut() {
                    match node.child(0).map(|token| token.kind()) {
                        Some("#if") => parent.conditions += 1,
                        Some("#endif") => parent.conditions = parent.conditions.saturating_sub(1),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        self.ancestors.push(Ancestor {
            kind,
            end: node.end_byte(),
            type_start,
            conditions: 0,
        });
    }

    fn visit_name(&mut self, node: Node<'_>, type_start: usize) {
        let Some(name) = self.text(node) else {
            return;
        };
        let at = node.start_position();
        if self.decided.contains_key(&at) {
            return;
        }
        let parent = self.ancestors.last().map_or("", |parent| parent.kind);
        let non_function = match parent {
            // 引数のラベルと名前、後置クロージャーのラベル。
            "value_argument_label"
            | "parameter"
            | "lambda_parameter"
            | "tuple_type_item"
            | "call_suffix"
            | "constructor_suffix" => true,
            // `rates.open` と `\Rates.open`。関数の値になりうる。
            "navigation_suffix" | "key_path_expression" => false,
            // 型を文脈から補う `.open` は、呼ばない限り関数にならない。
            _ if self.implicit_members.contains(&node.start_byte()) => {
                !self.callee_ends.contains(&node.end_byte())
            }
            _ => {
                self.bare.push(Bare {
                    name,
                    at,
                    start: node.start_byte(),
                    type_start,
                });
                return;
            }
        };
        self.decided.insert(at, non_function);
    }

    fn finish(mut self) -> HashSet<Point> {
        self.bound.values_mut().for_each(NameRanges::sort);
        let hidden = self.bare.iter().filter(|bare| {
            self.bound.get(bare.name).is_some_and(|bound| {
                bound.bound(bare.type_start, bare.start) == Some(Bound::Variable)
            })
        });
        self.decided
            .iter()
            .filter(|(_, non_function)| **non_function)
            .map(|(at, _)| *at)
            .chain(hidden.map(|bare| bare.at))
            .collect()
    }

    /// パターンの子の並びを読み、束縛する名前を返す。`binds` は、外側に `let` / `var` があるか。
    fn read_pattern(&mut self, pattern: Vec<Node<'_>>, binds: bool) -> Vec<&'s str> {
        let mut names = Vec::new();
        let mut members = Vec::new();
        // 入れ子のパターンは後ろに足す。
        let mut levels = vec![PatternLevel::new(0, pattern, binds)];
        let mut current = 0;
        while current < levels.len() {
            let children = std::mem::take(&mut levels[current].children);
            for (index, &child) in children.iter().enumerate() {
                let next = children.get(index + 1).map_or("", |next| next.kind());
                match child.kind() {
                    "value_binding_pattern" => levels[current].binds = true,
                    "wildcard_pattern" => levels[current].has_binding = true,
                    "pattern" => {
                        let binds = levels[current].binds;
                        levels.push(PatternLevel::new(current, self::children(child), binds));
                    }
                    "simple_identifier" if index > 0 && children[index - 1].kind() == "." => {
                        let typed = index > 1 && children[index - 2].kind() == "user_type";
                        self.decide(child, !typed && next != "(");
                        if next == "(" {
                            members.push((current, child));
                        }
                    }
                    "simple_identifier" if next == ":" => self.decide(child, true),
                    "simple_identifier" if levels[current].binds => {
                        names.extend(self.declare(child));
                        levels[current].has_binding = true;
                    }
                    _ => {}
                }
            }
            current += 1;
        }
        for index in (1..levels.len()).rev() {
            let PatternLevel {
                outer, has_binding, ..
            } = levels[index];
            levels[outer].has_binding |= has_binding;
        }
        // 中身を束縛するパターンは、enum の case にしか書けない。`.open(1)` と `Kind.open` は、値を比べる式
        // かもしれない。
        for (level, member) in members {
            if levels[level].has_binding {
                self.decide(member, true);
            }
        }
        names
    }

    /// `if`・`guard`・`while` の条件を読む。束縛は、次の条件から本体の終わり (`else` の前) まで効く。
    fn read_conditions(&mut self, node: Node<'_>) -> Vec<&'s str> {
        let children = children(node);
        let end = children
            .iter()
            .find(|child| child.kind() == "else")
            .map_or(node.end_byte(), |other| other.start_byte());
        let mut names = Vec::new();
        let mut parentheses = 0usize;
        let mut condition = Vec::new();
        for child in children.into_iter().skip(1) {
            match child.kind() {
                "(" => parentheses += 1,
                ")" => parentheses = parentheses.saturating_sub(1),
                "," | "{" | "else" if parentheses == 0 => {
                    let bound = self.read_condition(std::mem::take(&mut condition));
                    self.bind(&bound, child.start_byte(), end);
                    names.extend(bound);
                    if child.kind() != "," {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            condition.push(child);
        }
        names
    }

    /// 条件 1 つ (`let open = x`・`case .open(let open) = x`・式) のパターンを読む。
    fn read_condition(&mut self, mut condition: Vec<Node<'_>>) -> Vec<&'s str> {
        let is_pattern = condition
            .first()
            .is_some_and(|first| matches!(first.kind(), "case" | "value_binding_pattern"));
        if !is_pattern {
            return Vec::new();
        }
        if let Some(value) = condition.iter().position(|child| child.kind() == "=") {
            condition.truncate(value);
        }
        self.read_pattern(condition, false)
    }

    /// `case` のパターンの束縛は、その `where` と本体で効く。
    fn read_switch_entry(&mut self, node: Node<'_>) {
        let mut names = Vec::new();
        let mut in_where = false;
        for child in children(node) {
            match child.kind() {
                "switch_pattern" => {
                    names = match children(child).into_iter().find(is_pattern) {
                        Some(pattern) => self.read_pattern(children(pattern), false),
                        None => Vec::new(),
                    };
                }
                "where_keyword" => in_where = true,
                "statements" => self.bind(&names, child.start_byte(), child.end_byte()),
                _ if in_where => {
                    self.bind(&names, child.start_byte(), child.end_byte());
                    in_where = false;
                }
                _ => {}
            }
        }
    }

    /// クロージャーの引数と、`[total = x]` の形のキャプチャの名前。`[convert]` は外側の名前をそのまま指す。
    fn closure_names(&mut self, closure: Node<'_>) -> Vec<&'s str> {
        let mut names = Vec::new();
        for child in children(closure) {
            match child.kind() {
                "capture_list" => {
                    for item in children(child) {
                        if item.child_by_field_name("value").is_some()
                            && let Some(name) = item.child_by_field_name("name")
                        {
                            names.extend(self.declare(name));
                        }
                    }
                }
                "lambda_function_type" => {
                    for list in children(child) {
                        names.extend(self.parameter_names(list, "lambda_parameter"));
                    }
                }
                _ => {}
            }
        }
        names
    }

    /// 本体で使う引数の名前 (`func f(from open: Int)` の `open`)。
    fn parameter_names(&self, node: Node<'_>, kind: &str) -> Vec<&'s str> {
        children(node)
            .into_iter()
            .filter(|child| child.kind() == kind)
            .filter_map(|parameter| {
                children(parameter)
                    .into_iter()
                    .rfind(|child| child.kind() == "simple_identifier")
            })
            .filter_map(|name| self.text(name))
            .collect()
    }

    fn bind(&mut self, names: &[&'s str], start: usize, end: usize) {
        for &name in names {
            if start < end {
                self.bound
                    .entry(name)
                    .or_default()
                    .add(start..end, Bound::Variable);
            }
        }
    }

    /// `node` の直下にある、種別 `body` の子の中で効かせる。
    fn bind_in(&mut self, names: &[&'s str], node: Node<'_>, body: &str) {
        for child in children(node) {
            if child.kind() == body {
                self.bind(names, child.start_byte(), child.end_byte());
            }
        }
    }

    /// 文 `node` の後から、囲むブロックの終わりまで効かせる。型やファイルの直下の宣言は、変数ではなく
    /// メンバーや大域の名前。`#if` の中の宣言は、ほかの条件のビルドには無い。
    fn bind_after(&mut self, names: &[&'s str], node: Node<'_>) {
        if let Some(parent) = self.ancestors.last()
            && parent.kind == "statements"
            && parent.conditions == 0
        {
            self.bind(names, node.end_byte(), parent.end);
        }
    }

    fn decide(&mut self, name: Node<'_>, non_function: bool) {
        if self.text(name).is_some() {
            self.decided.insert(name.start_position(), non_function);
        }
    }

    /// 束縛の名前に印を付け、調べる名前なら返す。
    fn declare(&mut self, name: Node<'_>) -> Option<&'s str> {
        self.decide(name, true);
        self.text(name)
    }

    /// 調べる名前なら、その綴り (`` `default` `` は `default`)。
    fn text(&self, node: Node<'_>) -> Option<&'s str> {
        let name = node.utf8_text(self.source).ok()?.trim_matches('`');
        (self.wanted)(name).then_some(name)
    }
}

/// コメントを除いた子。
fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    node.children(&mut node.walk())
        .filter(|child| !child.is_extra())
        .collect()
}

fn is_pattern(node: &Node<'_>) -> bool {
    node.kind() == "pattern"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `source` に現れる `name` の判定 (出現順)。F = 関数を指しうる、. = 指さない。
    fn occurrences(source: &str, name: &str) -> String {
        let tree = parser::parse_source(source.as_bytes(), LangId::Swift).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        let found = non_function_names(tree.root_node(), source.as_bytes(), |text| text == name);
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut result = String::new();
        for (row, line) in source.lines().enumerate() {
            for (column, _) in line.match_indices(name) {
                if line[..column].ends_with(word) || line[column + name.len()..].starts_with(word) {
                    continue;
                }
                let column = column - usize::from(line[..column].ends_with('`'));
                let hidden = found.contains(&Point::new(row, column));
                result.push(if hidden { '.' } else { 'F' });
            }
        }
        result
    }

    /// `source` に現れる `open` のうち、値のメンバーを指すもの (出現順の番号)。
    fn members(source: &str) -> Vec<usize> {
        let tree = parser::parse_source(source.as_bytes(), LangId::Swift).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        let found = names(tree.root_node(), source.as_bytes(), |text| text == "open");
        let points = source.match_indices("open").map(|(start, _)| {
            let before = &source[..start];
            let column = start - before.rfind('\n').map_or(0, |end| end + 1);
            Point::new(before.matches('\n').count(), column)
        });
        let members = points
            .enumerate()
            .filter(|(_, at)| found.members.contains(at));
        members.map(|(index, _)| index).collect()
    }

    /// 受け手が値だと分かるメンバーだけを見分ける。束縛の無い名前は、モジュールの名前かもしれない。
    #[test]
    fn members_of_values_are_told_apart_from_module_functions() {
        for (body, expected) in [
            ("let open = row.open", &[1][..]),
            ("row.open(1)\nrow?.open(2)\n(row!).open(3)", &[0, 1, 2]),
            ("self.open(1)\nsuper.open(2)", &[0, 1]),
            (
                "make().open(1)\nrow.kind.open(2)\nxs[0].open(3)",
                &[0, 1, 2],
            ),
            ("Rates.open(1)\nother.open(2)\nopen(3)", &[]),
            ("let other = make()\nother.open(1)", &[0]),
        ] {
            let source = format!(
                "final class A: B {{\nfunc report(row: Row?, xs: [Row]) {{\n{body}\n}}\n}}\n"
            );
            assert_eq!(members(&source), expected, "{body}");
        }
    }

    fn assert_sources(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            assert_eq!(occurrences(source, "open"), *expected, "{source}");
        }
    }

    /// 関数の本体に書いた文。
    fn assert_bodies(cases: &[(&str, &str)]) {
        for (body, expected) in cases {
            let source = format!("func report(xs: [Int], x: Kind) throws {{\n{body}\n}}\n");
            assert_eq!(occurrences(&source, "open"), *expected, "{body}");
        }
    }

    /// 呼び出しのほか、関数を値として渡せる形は残す。
    #[test]
    fn calls_and_function_values_are_kept() {
        assert_bodies(&[
            ("open(1)", "F"),
            ("open { 1 }", "F"),
            ("(open)(1)", "F"),
            ("xs.map(open)", "F"),
            ("let f = open", "F"),
            ("use([open], [open: 1])", "FF"),
            ("use(\"\\(open(1))\")", "F"),
            ("let t = (open, 1)", "F"),
            ("rates.open(1)\nrates?.open(1)\nrates!.open(1)", "FFF"),
            ("self.open(1)\nxs.map(self.open)\nxs.map(rates.open)", "FFF"),
            (
                "xs.map(Kind.open)\nKind.open(1)\nuse(Shop.Kind.open)",
                "FFF",
            ),
            // 型を確かめないので、呼び出しでない `x.open` も残す。
            ("if x == Kind.open { use(rates.open) }", "FF"),
            ("use(#selector(open))\nuse(#selector(Rates.open(_:)))", "FF"),
            ("let f = rates.open(amount:)\nlet g = open(amount:)", "FF"),
            ("use(\\Rates.open)\nuse(\\.open)", "FF"),
        ]);
    }

    #[test]
    fn labels_are_not_functions() {
        assert_bodies(&[
            ("render(open: 1)", "."),
            ("render(1, open: open(1))", ".F"),
            ("use(xs[open: 1])", "."),
            ("use((open: 1, b: open(1)))", ".F"),
            ("render { 1 } open: { 2 }", "."),
            ("let f = rates.move(open:)", "."),
        ]);
        assert_sources(&[
            ("func f(open value: Int, _ open: Int) {}", ".."),
            ("class Row {\n    init(open: Int) {}\n}", "."),
            ("typealias F = (_ open: Int) -> Void", "."),
            ("func f() -> (open: Int, b: Int) { return (1, 2) }", "."),
            ("protocol P {\n    func move(open: Int)\n}", "."),
        ]);
    }

    #[test]
    fn enum_cases_are_not_functions() {
        assert_sources(&[
            ("enum Kind {\n    case open\n    case close, open\n}", ".."),
            (
                "enum Kind {\n    case open(Int)\n    case close(open: Int)\n}",
                "..",
            ),
            ("enum Kind {\n    case close(open: Int = open(1))\n}", ".F"),
        ]);
    }

    /// `.open` は、呼び出しの形でなければ static メソッドを指さない。後置クロージャーを渡す形も呼び出し。
    #[test]
    fn implicit_members_are_functions_only_when_called() {
        assert_bodies(&[
            ("send(.open)", "."),
            ("let kind: Kind = .open", "."),
            ("use(x == .open, [.open], .open.rawValue)", "..."),
            ("if x == .open {\n    use(1)\n}", "."),
            ("if x == .open\n{\n    use(1)\n}", "."),
            ("while x != .open {\n    use(1)\n}", "."),
            ("guard x == .open else { return }", "."),
            ("switch .open {\ndefault: use(1)\n}", "."),
            ("use(ok ? .open : .close)", "."),
            ("send(.open(1))\nsend(.open(1).rawValue)", "FF"),
            ("let a = .open { 1 }", "F"),
            ("let a = .open\n{\n    1\n}", "F"),
            ("let a = b ?? .open { 1 }", "F"),
            ("let a = ok ? .close : .open { 1 }", "F"),
            ("let a = b + .open { 1 }", "F"),
            ("let a = try .open { 1 }", "F"),
            ("let a = .open /* a */ (1)", "F"),
            // `.` ではない前置演算子。
            ("use(!open, -open)", "FF"),
        ]);
        assert_sources(&[("var kind: Kind { .open }", ".")]);
    }

    /// 中身を束縛するパターンは enum の case と決まる。値を比べる式とも読める形は残す。
    #[test]
    fn enum_case_patterns_are_not_functions() {
        assert_bodies(&[
            ("switch x {\ncase .open: use(1)\ndefault: use(2)\n}", "."),
            (
                "switch x {\ncase .close, .open?: use(1)\ndefault: use(2)\n}",
                ".",
            ),
            (
                "switch x {\ncase .open(let v): use(v)\ndefault: use(2)\n}",
                ".",
            ),
            (
                "switch x {\ncase let .open(v): use(v)\ndefault: use(2)\n}",
                ".",
            ),
            ("switch x {\ncase .open(_): use(1)\ndefault: use(2)\n}", "."),
            (
                "switch x {\ncase .open(.close(let v), 1): use(v)\ndefault: use(2)\n}",
                ".",
            ),
            (
                "switch x {\ncase Kind.open(let v): use(v)\ndefault: use(2)\n}",
                ".",
            ),
            (
                "switch x {\ncase let Kind.open(v): use(v)\ndefault: use(2)\n}",
                ".",
            ),
            (
                "switch x {\ncase (.open, 1): use(1)\ndefault: use(2)\n}",
                ".",
            ),
            (
                "switch x {\ncase let .close(open: v): use(v)\ndefault: use(2)\n}",
                ".",
            ),
            ("if case .open = x { use(1) }", "."),
            ("if case .open(let v) = x { use(v) }", "."),
            ("if case let Kind.open(v) = x { use(v) }", "."),
            ("guard ok, case let .open(v) = x else { return }", "."),
            ("while case .open(let v) = next() { use(v) }", "."),
            ("for case .open in xs { use(1) }", "."),
            ("do { try run() } catch .open { use(1) }", "."),
            ("do { try run() } catch Kind.open(let v) { use(v) }", "."),
            // static メソッドの結果や、型の分からないメンバーと比べる式かもしれない。
            ("switch x {\ncase .open(1): use(1)\ndefault: use(2)\n}", "F"),
            (
                "switch x {\ncase .open /* a */ (1): use(1)\ndefault: use(2)\n}",
                "F",
            ),
            (
                "switch x {\ncase .open(.close, 1): use(1)\ndefault: use(2)\n}",
                "F",
            ),
            (
                "switch x {\ncase (.open(1), let v): use(v)\ndefault: use(2)\n}",
                "F",
            ),
            (
                "switch x {\ncase Kind.open: use(1)\ndefault: use(2)\n}",
                "F",
            ),
            ("switch x {\ncase open: use(1)\ndefault: use(2)\n}", "F"),
            ("if case .open(1) = x { use(1) }", "F"),
            ("if case Kind.open = x { use(1) }", "F"),
            ("do { try run() } catch Kind.open { use(1) }", "F"),
            // 比べる式は、同じ名前の変数があっても隠れない。
            (
                "let open = 1\nswitch x {\ncase .open(1): use(open)\ndefault: use(2)\n}",
                ".F.",
            ),
        ]);
    }

    #[test]
    fn local_variables_hide_the_name_from_their_end_to_the_end_of_the_block() {
        assert_bodies(&[
            // 宣言の右辺は、まだ外側の名前を指す。
            ("let open = open(1)\nuse(open)", ".F."),
            ("open(1)\nlet open = 2\nuse(open)\nopen(3)", "F..."),
            (
                "var open: Int\nopen = 1\nopen += 1\nswap(&open, &b)",
                "....",
            ),
            ("let (open, b) = pair\nuse(open)", ".."),
            ("let a = 1, open = a\nuse(open)", ".."),
            ("async let open = open(1)\nuse(await open)", ".F."),
            ("do {\n    let open = 1\n    use(open)\n}\nopen(1)", "..F"),
            ("let open = 1\ndo {\n    use(open)\n}", ".."),
            // メンバーは隠れない。
            ("let open = self.open\nrates.open(open)", ".FF."),
        ]);
        assert_sources(&[
            // 型とファイルの直下の宣言は、変数ではない。
            ("let open = 1\nuse(open)", ".F"),
            (
                "struct Row {\n    let open: Bool\n    func f() { use(open) }\n}",
                ".F",
            ),
        ]);
    }

    #[test]
    fn conditions_bind_until_the_end_of_the_body() {
        assert_bodies(&[
            (
                "if let open = open(1), open > 0 {\n    use(open)\n} else {\n    open(2)\n}\nopen(3)",
                ".F..FF",
            ),
            ("if let open { use(open) }\nopen(1)", "..F"),
            ("if ok, var open = x, b == open { use(open) }", "..."),
            (
                "if case let (open, b) = x, open > b { use(open) }\nopen(1)",
                "...F",
            ),
            ("if case let open? = x { use(open) }", ".."),
            ("if case .close(let open) = open(1) { use(open) }", ".F."),
            (
                "if let a = b {\n    open(a)\n} else if let open = c {\n    use(open)\n} else {\n    open(1)\n}",
                "F..F",
            ),
            ("if case open = x { use(open) }", "FF"),
            (
                "guard let open = open(1), open > 0 else {\n    open(2)\n    return\n}\nuse(open)",
                ".F.F.",
            ),
            (
                "while let open = next(open) {\n    use(open)\n}\nopen(1)",
                ".F.F",
            ),
        ]);
    }

    #[test]
    fn loops_cases_and_catches_bind_in_their_bodies() {
        assert_bodies(&[
            (
                "for open in open(1) where open > 0 {\n    use(open)\n}\nopen(2)",
                ".F..F",
            ),
            (
                "for (i, open) in xs.enumerated() {\n    use(i, open)\n}",
                "..",
            ),
            ("for case let .some(open) in xs {\n    use(open)\n}", ".."),
            ("for case .some(let open) in xs {\n    use(open)\n}", ".."),
            ("for case .some(open) in xs {\n    use(open)\n}", "FF"),
            (
                "switch x {\ncase let open where open > 0: use(open)\ndefault: open(1)\n}",
                "...F",
            ),
            (
                "switch x {\ncase .a(let open), .b(let open): use(open)\ndefault: open(1)\n}",
                "...F",
            ),
            (
                "switch x {\ncase let .a(open, .open): use(open)\ndefault: use(1)\n}",
                "...",
            ),
            (
                "switch x {\ncase let open as Kind: use(open)\ndefault: use(1)\n}",
                "..",
            ),
            (
                "switch x {\ncase 1:\n    let open = 2\n    use(open)\ndefault:\n    open(1)\n}",
                "..F",
            ),
            (
                "do { try run() } catch let open as MyError { use(open) } catch { open(1) }",
                "..F",
            ),
        ]);
    }

    #[test]
    fn parameters_bind_in_the_body() {
        assert_bodies(&[
            ("xs.map { open in open + 1 }\nopen(1)", "..F"),
            ("xs.map { (open: Int) -> Int in return open }", ".."),
            ("xs.map { a, open in open(a) }", ".."),
            // `[open]` は、外側の名前をそのまま指す。
            ("xs.map { [open] in open(1) }", "FF"),
            ("let open = 1\nxs.map { [open] in open }", "..."),
            ("xs.map { [open = open(1)] in use(open) }", ".F."),
            (
                "func inner(open: Int = open(1)) { use(open) }\nopen(1)",
                ".F.F",
            ),
            ("func inner(open value: Int) { open(value) }", ".F"),
            ("func inner(from open: Int) { use(open) }", ".."),
        ]);
        assert_sources(&[
            (
                "class Row {\n    init(open: Int) { self.open = open }\n}",
                ".F.",
            ),
            (
                "class Row {\n    subscript(open: Int) -> Int { open }\n}",
                "..",
            ),
            (
                "class Row {\n    var a: Int {\n        get { open(1) }\n        set(open) { use(open) }\n    }\n}",
                "F..",
            ),
            (
                "class Row {\n    var a = 1 {\n        willSet(open) { use(open) }\n        didSet { open(1) }\n    }\n}",
                "..F",
            ),
        ]);
    }

    /// 名前を書かなくても使える、`catch` の `error` と setter の `newValue`・`oldValue`。
    #[test]
    fn implicit_parameters_bind_in_the_body() {
        for (name, source, expected) in [
            (
                "error",
                "func f() { do { try run() } catch { use(error) }; error(1) }",
                ".F",
            ),
            (
                "error",
                "func f() { do { try run() } catch MyError.a { error(1) } }",
                "F",
            ),
            (
                "newValue",
                "var a: Int { get { newValue(1) } set { use(newValue) } }",
                "F.",
            ),
            (
                "newValue",
                "var a: Int { get { 1 } set(b) { newValue(b) } }",
                "F",
            ),
            (
                "oldValue",
                "class Row {\n    var a = 1 { didSet { use(oldValue) } }\n    func f() { oldValue(1) }\n}",
                ".F",
            ),
        ] {
            assert_eq!(occurrences(source, name), expected, "{source}");
        }
    }

    /// 関数の中で宣言した型のメンバーは、外側の関数の変数より先に探される。
    #[test]
    fn members_of_local_types_are_not_hidden_by_outer_variables() {
        assert_bodies(&[(
            "let open = 1\nclass Inner: Base {\n    func g() { open(1) }\n    func h(open: Int) { use(open) }\n}\nuse(open)",
            ".F...",
        )]);
    }

    /// `#if` の中の宣言は、ほかの条件のビルドには無い。
    #[test]
    fn declarations_in_conditional_code_do_not_hide_the_name() {
        assert_bodies(&[
            ("#if DEBUG\nlet open = 1\nuse(open)\n#endif\nopen(1)", ".FF"),
            (
                "let open = 1\n#if DEBUG\nuse(open)\n#else\nuse(open)\n#endif\nuse(open)",
                "....",
            ),
            ("#if DEBUG\nuse(1)\n#endif\nlet open = 1\nuse(open)", ".."),
            (
                "#if DEBUG\ndo {\n    let open = 1\n    use(open)\n}\n#endif",
                "..",
            ),
        ]);
    }

    #[test]
    fn escaped_names_and_files_with_syntax_errors() {
        assert_sources(&[(
            "enum Kind {\n    case `open`\n}\nfunc f() {\n    render(`open`: 1)\n    `open`(1)\n}",
            "..F",
        )]);
        let broken = "func f() {\n    let open = 1\n    use(open\n}\n";
        let tree = parser::parse_source(broken.as_bytes(), LangId::Swift).unwrap();
        assert!(tree.root_node().has_error());
        assert!(non_function_names(tree.root_node(), broken.as_bytes(), |_| true).is_empty());
    }

    /// 深く入れ子になったブロックやパターンでも、時間が深さの 2 乗にならない。
    #[test]
    fn deep_scopes_are_read_once() {
        crate::engine::tree_walk::run_deep_test_isolated(
            module_path!(),
            "deep_scopes_are_read_once",
            || {
                let depth = 20_000;
                let read = |source: &str| {
                    let tree = parser::parse_source(source.as_bytes(), LangId::Swift).unwrap();
                    assert!(!tree.root_node().has_error());
                    non_function_names(tree.root_node(), source.as_bytes(), |name| name == "open")
                        .len()
                };
                let blocks = format!(
                    "func f() {{\n{}open(1)\n{}}}\n",
                    "do {\nlet open = open(1)\n".repeat(depth),
                    "}\n".repeat(depth)
                );
                // 一番外側の右辺だけが、外の関数を指す。
                assert_eq!(read(&blocks), 2 * depth);
                let patterns = format!(
                    "func f() {{\nswitch x {{\ncase {}let v{}: use(v)\ndefault: use(1)\n}}\n}}\n",
                    ".open(".repeat(depth),
                    ")".repeat(depth)
                );
                assert_eq!(read(&patterns), depth);
            },
        );
    }

    /// 判定に使うノード名とフィールド名が、Swift の文法に実在する。
    #[test]
    fn node_kinds_and_fields_exist_in_the_swift_grammar() {
        let language = LangId::Swift.ts_language();
        for kind in [
            "simple_identifier",
            "value_argument_label",
            "parameter",
            "lambda_parameter",
            "tuple_type_item",
            "call_suffix",
            "constructor_suffix",
            "navigation_suffix",
            "key_path_expression",
            "prefix_expression",
            "call_expression",
            "enum_entry",
            "tuple_expression",
            "enum_type_parameters",
            "pattern",
            "value_binding_pattern",
            "wildcard_pattern",
            "switch_pattern",
            "user_type",
            "property_declaration",
            "if_statement",
            "else",
            "guard_statement",
            "while_statement",
            "for_statement",
            "switch_entry",
            "where_keyword",
            "catch_block",
            "lambda_literal",
            "capture_list",
            "lambda_function_type",
            "function_declaration",
            "init_declaration",
            "subscript_declaration",
            "function_body",
            "computed_property",
            "computed_setter",
            "willset_clause",
            "didset_clause",
            "statements",
            "class_body",
            "enum_class_body",
            "protocol_body",
            "directive",
        ] {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{kind}");
        }
        for token in [".", ":", ",", "{", "(", ")", "=", "case", "#if", "#endif"] {
            assert_ne!(language.id_for_node_kind(token, false), 0, "{token}");
        }
        for field in ["name", "value", "target", "item", "collection"] {
            assert!(language.field_id_for_name(field).is_some(), "{field}");
        }
    }
}
