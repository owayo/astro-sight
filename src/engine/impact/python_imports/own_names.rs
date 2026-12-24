//! 変えた関数を取り込んでいないファイルの、ファイル自身の変数と、呼び出しの引数の名前の証明。

use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, Range};

use tree_sitter::{Node, Point};

use super::{blocked_names, bound_name, normalized};
use crate::engine::python_scope::{is_comprehension, namespace, parameter_target};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// Python 3 の組み込みの関数と型。二分探索するので、バイト順に並べる。`exec` のように名前空間を書き換えうる
/// ものは、使うだけでファイル全体を証明しないので入れない。
#[rustfmt::skip]
const BUILTINS: &[&str] = &[
    "abs", "aiter", "all", "anext", "any", "ascii", "bin", "bool", "breakpoint", "bytearray",
    "bytes", "callable", "chr", "classmethod", "compile", "complex", "dict", "dir", "divmod",
    "enumerate", "filter", "float", "format", "frozenset", "hasattr", "hash", "help", "hex", "id",
    "input", "int", "isinstance", "issubclass", "iter", "len", "list", "map", "max", "memoryview",
    "min", "next", "object", "oct", "open", "ord", "pow", "print", "property", "range", "repr",
    "reversed", "round", "set", "slice", "sorted", "staticmethod", "str", "sum", "super", "tuple",
    "type", "zip",
];

/// 別のファイルを同じ名前空間で実行する書き方。`import *` と同じく、知らない名前を束縛する。`%run` は、
/// Python に書き出したノートブックのコメントに現れる。
const SHARED_NAMESPACE: [&[u8]; 3] = [b"%run", b"get_ipython", b"execfile"];

/// 識別子か属性の使い方。値を読む位置には付けない。
#[derive(Clone, Copy, PartialEq)]
enum Use {
    /// 属性の名前。変数を指さない。
    Label,
    /// 呼び出しの引数の名前 (`f(total=1)` の `total`)。
    Argument,
    /// 代入先や引数。変数を束縛するだけで、値を読まない。
    Write,
    /// 呼び出す関数かデコレータ。
    Call,
}

#[derive(Default)]
struct Scope<'n> {
    parent: Option<usize>,
    is_class: bool,
    is_comprehension: bool,
    /// 内包表記の先頭の iterable。外側のスコープで評価する。
    outside: Range<usize>,
    names: HashSet<&'n str>,
    /// `global` で宣言した名前。代入は、モジュールの変数を束縛する。
    globals: HashSet<&'n str>,
}

struct Site<'n> {
    name: &'n str,
    start: usize,
    point: Point,
    scope: usize,
    usage: Option<Use>,
}

struct Scan<'n, 's> {
    names: &'n HashMap<String, usize>,
    source: &'s [u8],
    scopes: Vec<Scope<'n>>,
    /// 走査中のノードを囲むスコープの、始まりの深さと番号。
    open: Vec<(usize, usize)>,
    /// 関数やクラスの本体のノードから、そのスコープへ。
    bodies: HashMap<usize, usize>,
    uses: HashMap<usize, Use>,
    /// import 文が取り込む名前。別名を付けたものは、元の名前も数える。
    imported: HashSet<&'n str>,
    /// 値を読む属性の名前。同じ名前の変数が、その値を持ちうる。
    passed: HashSet<&'n str>,
    /// 実行時に決まる名前で属性を引くか。
    reflects: bool,
    sites: Vec<Site<'n>>,
}

/// `names` と同じ名前の識別子のうち、ほかのファイルの関数を指さない位置。
///
/// 変数は、その名前を import せず、関数の値を渡しうる書き方も無いファイルでだけ証明する。呼び出す位置の
/// 変数は、値の出所が分からないので証明しない。
pub(super) fn sites(
    root: Node<'_>,
    source: &[u8],
    names: &HashMap<String, usize>,
) -> HashSet<Point> {
    if root.has_error() {
        return HashSet::new();
    }
    let mut scan = Scan {
        names,
        source,
        scopes: vec![Scope::default()],
        open: Vec::new(),
        bodies: HashMap::new(),
        uses: HashMap::new(),
        imported: HashSet::new(),
        passed: HashSet::new(),
        reflects: false,
        sites: Vec::new(),
    };
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        ControlFlow::<(), _>::Continue(scan.visit(node, depth))
    });
    // star import や `exec` などがあると、何がどの名前を束縛するか決められない。
    let is_static = LazyCell::new(|| {
        SHARED_NAMESPACE
            .iter()
            .all(|marker| memchr::memmem::find(source, marker).is_none())
            && blocked_names(root, source, &HashSet::new()).is_some()
    });
    let own = scan.sites.iter().filter(|site| {
        site.usage == Some(Use::Argument) || scan.is_own_variable(site) && *is_static
    });
    own.map(|site| site.point).collect()
}

/// コメントを除いた、名前付きの子。
fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

impl<'n> Scan<'n, '_> {
    fn visit(&mut self, node: Node<'_>, depth: usize) -> Walk {
        while self.open.last().is_some_and(|&(start, _)| start >= depth) {
            self.open.pop();
        }
        if let Some(scope) = self.bodies.remove(&node.id()) {
            self.open.push((depth, scope));
        }
        let scope = self.open.last().map_or(0, |&(_, scope)| scope);
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "identifier" => self.identifier(node, scope),
            "import_statement" | "import_from_statement" | "future_import_statement" => {
                self.import(node);
                return Walk::Skip;
            }
            "function_definition" | "class_definition" | "lambda" => self.declare(node, scope),
            kind if is_comprehension(kind) => {
                let first = children(node)
                    .into_iter()
                    .find(|child| child.kind() == "for_in_clause")
                    .and_then(|clause| clause.child_by_field_name("right"));
                let inner = self.add_scope(Scope {
                    parent: Some(scope),
                    is_comprehension: true,
                    outside: first.map_or(0..0, |iterable| iterable.byte_range()),
                    ..Scope::default()
                });
                self.open.push((depth, inner));
            }
            // `total: int` は注釈を付けるだけで、値を持たない。
            "assignment" => self.write(field("left"), scope, field("right").is_some()),
            "augmented_assignment" => self.write(field("left"), scope, false),
            "for_statement" | "for_in_clause" => self.write(field("left"), scope, true),
            // 内包表記の中の代入式は、外側の変数を束縛する。
            "named_expression" => {
                let mut home = scope;
                while self.scopes[home].is_comprehension
                    && let Some(parent) = self.scopes[home].parent
                {
                    home = parent;
                }
                self.write(field("name"), home, true);
            }
            // `case` の中の `as` は、フィールドを持たない。
            "as_pattern" => {
                let captured = || children(node).into_iter().find(is_identifier);
                self.write(field("alias").or_else(captured), scope, true);
            }
            "splat_pattern" => self.write(node.named_child(0), scope, true),
            "case_pattern" | "keyword_pattern" => {
                for child in children(node) {
                    if child.kind() == "dotted_name" && child.named_child_count() == 1 {
                        self.write(Some(child), scope, true);
                    } else if is_identifier(&child) {
                        // `case Point(total=x)` の `total` は、属性の名前。
                        self.label(child, true);
                    }
                }
            }
            // import 文のほかでは、`case invoice.total` に現れる。
            "dotted_name" => {
                for name in children(node).into_iter().skip(1) {
                    self.label(name, true);
                }
            }
            "member_type" => {
                for name in children(node).into_iter().filter(is_identifier) {
                    self.label(name, true);
                }
            }
            "global_statement" => {
                for target in children(node) {
                    self.write(Some(target), scope, false);
                    let name = self.name(target);
                    self.scopes[scope].globals.extend(name);
                }
            }
            "nonlocal_statement" | "delete_statement" => {
                for target in children(node) {
                    self.write(Some(target), scope, false);
                }
            }
            "attribute" => {
                let is_read = self.uses.remove(&node.id()).is_none();
                if let Some(name) = field("attribute") {
                    self.label(name, is_read);
                }
            }
            "keyword_argument" => {
                if let Some(name) = field("name").filter(|name| self.name(*name).is_some()) {
                    self.uses.entry(name.id()).or_insert(Use::Argument);
                }
            }
            "decorator" => self.callee(children(node).first().copied()),
            "call" => self.call(node),
            _ => {}
        }
        Walk::Descend
    }

    /// 探す名前と同じ名前なら、その名前。綴りは NFKC にそろえる。
    fn name(&self, node: Node<'_>) -> Option<&'n str> {
        let text = normalized(node.utf8_text(self.source).ok()?);
        let (name, _) = self.names.get_key_value(&*text)?;
        Some(name)
    }

    fn identifier(&mut self, node: Node<'_>, scope: usize) {
        let usage = self.uses.remove(&node.id());
        if usage == Some(Use::Label) {
            return;
        }
        let text = node.utf8_text(self.source).unwrap_or_default();
        self.reflects |= reads_by_name(text);
        // 別の綴りで書いた名前は、参照に数えていない。
        if let Some(name) = self.name(node).filter(|name| *name == text) {
            self.sites.push(Site {
                name,
                start: node.start_byte(),
                point: node.start_position(),
                scope,
                usage,
            });
        }
    }

    fn import(&mut self, statement: Node<'_>) {
        let is_from = statement.kind() == "import_from_statement";
        let mut cursor = statement.walk();
        for item in statement.children_by_field_name("name", &mut cursor) {
            let original = item.child_by_field_name("name").filter(|_| is_from);
            for name in [bound_name(item), original].into_iter().flatten() {
                self.imported.extend(self.name(name));
                self.reflects |= reads_by_name(name.utf8_text(self.source).unwrap_or_default());
            }
        }
    }

    fn add_scope(&mut self, scope: Scope<'n>) -> usize {
        self.scopes.push(scope);
        self.scopes.len() - 1
    }

    /// 関数・クラス・lambda の名前と引数を束縛する。既定値・注釈・基底クラスは、外側で評価する。
    fn declare(&mut self, node: Node<'_>, scope: usize) {
        self.write(node.child_by_field_name("name"), scope, true);
        let Some(body) = node.child_by_field_name("body") else {
            return;
        };
        let inner = self.add_scope(Scope {
            parent: Some(scope),
            is_class: node.kind() == "class_definition",
            ..Scope::default()
        });
        self.bodies.insert(body.id(), inner);
        for parameter in node
            .child_by_field_name("parameters")
            .into_iter()
            .flat_map(children)
        {
            self.write(parameter_target(parameter), inner, true);
        }
    }

    /// `target` の変数を代入先にする。`binds` なら、`scope` の変数に数える。
    fn write(&mut self, target: Option<Node<'_>>, scope: usize, binds: bool) {
        let mut pending: Vec<_> = target.into_iter().collect();
        while let Some(node) = pending.pop() {
            match node.kind() {
                "identifier" => {
                    if let Some(name) = self.name(node) {
                        self.uses.insert(node.id(), Use::Write);
                        if binds {
                            let is_global = self.scopes[scope].globals.contains(name);
                            let home = if is_global { 0 } else { scope };
                            self.scopes[home].names.insert(name);
                        }
                    }
                }
                // 属性への代入は、属性の値を読まない。
                "attribute" => {
                    self.uses.insert(node.id(), Use::Write);
                }
                "pattern_list"
                | "tuple_pattern"
                | "list_pattern"
                | "list_splat_pattern"
                | "dictionary_splat_pattern"
                | "as_pattern_target"
                | "expression_list"
                | "tuple"
                | "list"
                | "list_splat"
                | "parenthesized_expression"
                | "dotted_name" => pending.extend(children(node)),
                _ => {}
            }
        }
    }

    /// 属性の名前にする。`is_read` なら、属性の値を呼び出しのほかに使っている。
    fn label(&mut self, node: Node<'_>, is_read: bool) {
        if let Some(name) = self.name(node) {
            self.uses.insert(node.id(), Use::Label);
            if is_read {
                self.passed.insert(name);
            }
        }
    }

    fn callee(&mut self, mut function: Option<Node<'_>>) {
        while let Some(node) = function {
            match node.kind() {
                "parenthesized_expression" => function = children(node).first().copied(),
                "identifier" | "attribute" => {
                    self.uses.insert(node.id(), Use::Call);
                    return;
                }
                _ => return,
            }
        }
    }

    fn call(&mut self, node: Node<'_>) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        self.callee(Some(function));
        let arguments = || {
            node.child_by_field_name("arguments")
                .into_iter()
                .flat_map(children)
        };
        if self.identifier_text(Some(function)) == Some("getattr") {
            // `getattr(args, "verbose", None)` が読むのは、その名前の属性だけ。反射に数えない。
            let parts = arguments()
                .nth(1)
                .filter(|name| name.kind() == "string")
                .map(children);
            if let Some([_, name, _]) = parts.as_deref()
                && name.kind() == "string_content"
                && name.named_child_count() == 0
            {
                self.passed.extend(self.name(*name));
                self.uses.insert(function.id(), Use::Label);
            }
        } else if self.replaces_attributes(function) {
            for argument in arguments().filter(|argument| argument.kind() == "keyword_argument") {
                if let Some(name) = argument.child_by_field_name("name") {
                    self.label(name, false);
                }
            }
        }
    }

    /// 引数の名前で、モジュールの属性を差し替える関数か (`patch.multiple(invoice, total=fake)`・
    /// `vars(invoice).update(total=fake)`)。
    fn replaces_attributes(&self, function: Node<'_>) -> bool {
        let receiver = function.child_by_field_name("object").and_then(|object| {
            object
                .child_by_field_name("attribute")
                .or_else(|| object.child_by_field_name("function"))
        });
        self.identifier_text(function.child_by_field_name("attribute")) == Some("multiple")
            || matches!(
                self.identifier_text(receiver),
                Some("__dict__" | "vars" | "globals" | "locals")
            )
    }

    /// 識別子の綴り。長い式の文字列は取り出さない。
    fn identifier_text(&self, node: Option<Node<'_>>) -> Option<&str> {
        node.filter(is_identifier)?.utf8_text(self.source).ok()
    }

    fn is_own_variable(&self, site: &Site<'n>) -> bool {
        if self.imported.contains(site.name) {
            return false;
        }
        match site.usage {
            Some(Use::Write) => true,
            // どこでも束縛しない名前は、組み込みでなければ、実行する側が名前空間に足したものかもしれない。
            _ if !self.is_bound(site) => BUILTINS.binary_search(&site.name).is_ok(),
            Some(_) => false,
            None => !self.reflects && !self.passed.contains(site.name),
        }
    }

    /// `site` から見えるスコープに、同じ名前の束縛があるか。
    fn is_bound(&self, site: &Site<'n>) -> bool {
        let mut current = Some(site.scope);
        let mut left_function = false;
        while let Some(index) = current {
            let scope = &self.scopes[index];
            if !scope.outside.contains(&site.start) {
                // クラスの変数は、クラスの中の関数や内包表記からは見えない。
                if !(scope.is_class && left_function) && scope.names.contains(site.name) {
                    return true;
                }
                left_function |= !scope.is_class;
            }
            current = scope.parent;
        }
        false
    }
}

fn is_identifier(node: &Node<'_>) -> bool {
    node.kind() == "identifier"
}

/// 属性を、実行時に決まる名前で読む関数か。
fn reads_by_name(name: &str) -> bool {
    let name = normalized(name);
    namespace::reflective_name(&name) || matches!(&*name, "getattr" | "import_module")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `marked` から印を除いたソースで、`«name»` と書いた位置だけがファイル自身の名前になるか。
    fn assert_own(name: &str, marked: &str) {
        let source = marked.replace(['«', '»'], "");
        let expected: HashSet<_> = marked
            .lines()
            .enumerate()
            .flat_map(|(row, line)| {
                line.match_indices('«').map(move |(start, _)| {
                    let before = line[..start].replace(['«', '»'], "");
                    Point::new(row, before.len())
                })
            })
            .collect();
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        let names = HashMap::from([(name.to_owned(), 0)]);
        let found = sites(tree.root_node(), source.as_bytes(), &names);
        assert_eq!(found, expected, "{marked}");
    }

    #[test]
    fn python_argument_names_are_not_variables() {
        for marked in [
            "render(«total»=n)\n",
            "class Movie(TypedDict, «total»=False): pass\n",
            "@field(«total»=1)\ndef run(): pass\n",
            // 値は、変数を読む。
            "render(«total»=total)\n",
            "from invoice import total\nrender(«total»=total)\n",
            // 引数の名前は、名前空間を書き換えても変数にならない。
            "from invoice import *\nrender(«total»=total)\n",
            "exec(code)\nrender(«total»=1)\n",
            "def first[T](value: T): pass\nrender(«total»=1)\n",
            // 引数の名前で、モジュールの属性を差し替える。
            "patch.multiple(invoice, total=fake)\n",
            "vars(invoice).update(total=fake)\ninvoice.__dict__.update(total=fake)\n",
            "row.update(«total»=1)\n",
            // 構文エラーのあるファイル。
            "render(total=n)\ndef broken(\n",
        ] {
            assert_own("total", marked);
        }
    }

    #[test]
    fn python_variables_bound_in_the_file_are_its_own() {
        for marked in [
            "«total» = 0\ndef show():\n    return «total»\n",
            "«total»: int = 0\nprint(«total»)\n",
            "for «total» in values:\n    print(«total»)\n",
            "«total» = 0\n«total» += 1\ndel «total»\n",
            "a, («total», *rest) = pair\nprint(«total»)\n",
            "class Row:\n    «total» = 0\n    half = «total» / 2\n",
            "class Row:\n    «total»: int\n",
            "with opened() as («total», size):\n    print(«total»)\n",
            "try: pass\nexcept Error as «total»:\n    print(«total»)\n",
            "if («total» := load()):\n    print(«total»)\n",
            "def load():\n    global «total»\n    «total» = 1\nprint(«total»)\n",
            "def «total»(lines): pass\nHANDLERS = [«total»]\n",
            "@property\ndef «total»(self): pass\n@«total».setter\ndef «total»(self, value): pass\n",
            // 引数。既定値と注釈は、外側の名前を読む。
            "«total» = 1\nrun = lambda «total», size=«total»: «total» + size\n",
            "def show(«total»: int = total) -> total:\n    return «total»\n",
            // 内包表記。先頭の iterable は、外側の名前を読む。
            "[«total» for «total» in total]\n",
            "[«total» for row in rows for «total» in row if «total»]\n",
            "{«total»: size for size, «total» in rows}\n",
            "any((«total» := row) for row in rows)\nprint(«total»)\n",
            // match の捕捉。
            "match value:\n    case «total»:\n        print(«total»)\n",
            "match value:\n    case [first, *«total»]: pass\n    case {**«total»}: pass\n",
            "match value:\n    case Point(x=«total») | (1 as «total»):\n        print(«total»)\n",
            // 属性への代入と、属性の呼び出しは、関数の値を渡さない。
            "«total» = 0\nself.total = 1\nself.total += «total»\nprint(«total»)\n",
            "«total» = cart.total()\nprint(«total»)\n",
            "«total» = getattr(args, 'verbose', None)\nprint(«total»)\n",
            // 同じ名前のモジュールは、変数を束縛しない。
            "import shop.total\nfrom total import size\n«total» = 0\nprint(«total»)\n",
        ] {
            assert_own("total", marked);
        }
    }

    #[test]
    fn python_names_that_may_hold_the_function_stay_unproven() {
        for marked in [
            // どこかで import している。
            "from invoice import total\ntotal = 0\nprint(total)\n",
            "def load():\n    from invoice import total\ntotal = 0\n",
            "if flag:\n    import total\ntotal = 0\n",
            "import total.rates\ntotal = 0\n",
            "import invoice as total\ntotal = 0\n",
            "from receipt import size as total\ntotal = 0\n",
            "from invoice import ｔｏｔａｌ\ntotal = 0\n",
            // 別名の値を、クラスの属性に置く。
            "from invoice import total as t\nclass Row:\n    total = staticmethod(t)\n",
            // 名前空間を書き換えうる。
            "from invoice import *\ntotal = 0\n",
            "exec(code)\ntotal = 0\n",
            "globals().update(values)\ntotal = 0\n",
            "setattr(module, name, value)\ntotal = 0\n",
            "# MAGIC %run ./invoice\ntotal = 0\nopen(total)\n",
            "get_ipython().run_line_magic('run', './invoice.py')\ntotal = 0\n",
            // 変数に入れた関数を渡す。代入先は、値を読まない。
            "«total» = invoice.total\nregister(total)\n",
            "for «total» in [invoice.total, receipt.total]:\n    register(total)\n",
            "[register(total) for «total» in (invoice.total,)]\n",
            "(lambda «total»: register(total))(invoice.total)\n",
            "match invoice:\n    case object(total=«total»):\n        register(total)\n",
            "match kind:\n    case invoice.total: pass\n«total» = 0\nregister(total)\n",
            "«total» = getattr(invoice, 'total')\nregister(total)\n",
            "«total» = getattr(invoice, name)\nregister(total)\n",
            "«total» = operator.attrgetter(name)(invoice)\nregister(total)\n",
            "from operator import attrgetter as read\n«total» = read(name)(invoice)\nregister(total)\n",
            // 呼び出す変数は、値の出所が分からない。
            "«total» = load()\ntotal(1)\n(total)(1)\n",
            "[total(1) for «total» in handlers]\n",
            "«total» = load()\n@total\ndef run(): pass\n",
            // 束縛が無いか、読む位置から見えない。
            "register(total)\ntotal(1)\n",
            "«total»: Callable\nregister(total)\n",
            "def show():\n    global «total»\n    register(total)\n",
            "def show(«total»): pass\nregister(total)\n",
            "class Row:\n    «total» = 0\n    def show(self):\n        return total\n",
            "class Row:\n    «total» = 0\n    rows = [total for _ in «total»]\n",
        ] {
            assert_own("total", marked);
        }
    }

    #[test]
    fn python_unbound_builtin_names_are_not_other_functions() {
        for marked in [
            "with «open»(path) as file:\n    rows = map(«open», paths)\n",
            "class File:\n    def «open»(self):\n        return «open»(self.path)\n",
            "from io import open\nopen(path)\n",
            "from storage import *\nopen(path)\n",
            "def «open»(path): pass\nopen(path)\n",
        ] {
            assert_own("open", marked);
        }
    }

    #[test]
    fn python_builtin_table_is_sorted() {
        assert!(BUILTINS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn python_own_name_node_kinds_exist_in_the_grammar() {
        for kind in [
            "as_pattern",
            "as_pattern_target",
            "attribute",
            "augmented_assignment",
            "call",
            "case_pattern",
            "decorator",
            "delete_statement",
            "dictionary_splat_pattern",
            "dotted_name",
            "expression_list",
            "for_in_clause",
            "for_statement",
            "function_definition",
            "future_import_statement",
            "global_statement",
            "keyword_argument",
            "keyword_pattern",
            "lambda",
            "list",
            "list_pattern",
            "list_splat",
            "list_splat_pattern",
            "member_type",
            "named_expression",
            "nonlocal_statement",
            "parenthesized_expression",
            "pattern_list",
            "splat_pattern",
            "string_content",
            "tuple",
            "tuple_pattern",
        ] {
            let query = format!("({kind}) @node");
            tree_sitter::Query::new(&LangId::Python.ts_language(), &query)
                .unwrap_or_else(|error| panic!("{kind}: {error}"));
        }
    }
}
