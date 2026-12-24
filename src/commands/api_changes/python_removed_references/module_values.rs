//! 消した関数を、名前を書かずにインスタンスやほかのモジュールの属性へ持ち込みうる式。
//!
//! 関数を名指しする識別子と、モジュールから名前で引く式は、それぞれの場所で参照に数える。残るのは、
//! モジュールそのものを値として渡す式 (`vars(ledger)` の中身をまとめて属性に入れる、`ledger` を
//! `self` の引数に渡すなど) と、クラスのインスタンスがモジュールになる場合だけになる。
//!
//! モジュールの名前は、点をパスの区切りに替えて持つ (`app.ledger` は `app/ledger`)。workspace の
//! ファイルは絶対パス、import に書いた名前はその範囲だけのパスになるので、絶対パスの末尾と比べる。

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tree_sitter::Node;

use super::{field_text, first_argument, leaf_name, ungroup};
use crate::engine::tree_walk::{Children, any_node};

#[derive(Default)]
pub(super) struct ModuleValues {
    /// クラスのインスタンスがモジュールになりうる。
    module_class: bool,
    /// どのモジュールか分からない値を渡している。
    unknown: bool,
    /// 値として渡したモジュールを、最後の名前ごとに持つ。
    passed: HashMap<OsString, HashSet<PathBuf>>,
    /// import を、`source` の最後の名前ごとに持つ。
    imports: HashMap<OsString, Vec<Import>>,
}

/// `importer` のモジュールが、`source` のモジュールか、その中の値を取り込む import。
struct Import {
    importer: Rc<Path>,
    source: PathBuf,
    /// `source` そのものを束縛する名前。
    bound: Option<String>,
    wildcard: bool,
}

/// 消した関数が、名前を書かずに入りうる属性。
pub(super) struct Exposure {
    /// ほかのモジュールの属性。
    modules: bool,
    /// `self`・`cls` の属性。
    pub(super) instances: bool,
    /// 消した関数を名前空間に持ちえたモジュール。
    holders: HashSet<PathBuf>,
}

impl Exposure {
    /// `file` の `sys.modules[__name__]` の属性に入りうるか。
    pub(super) fn reaches_module(&self, file: &Path) -> bool {
        self.modules || self.holders.contains(&module_path(file))
    }
}

/// 走査中のファイルで、モジュールを指しうる名前。
pub(super) struct ModuleNames<'a> {
    /// ファイルのあるフォルダ。
    package: PathBuf,
    /// ファイル自身のモジュール。
    own: Rc<Path>,
    /// import で束縛した名前と、その中身。
    imported: HashMap<&'a str, Vec<PathBuf>>,
    /// `import *` があるので、どの名前もモジュールを指しうる。
    wildcard: bool,
}

/// 式が表すモジュール。
enum Module {
    Path(PathBuf),
    Unknown,
}

/// `file` のモジュール。`pkg/__init__.py` は `pkg` になる。
fn module_path(file: &Path) -> PathBuf {
    let module = file.with_extension("");
    if module.ends_with("__init__") {
        module.parent().unwrap_or(&module).to_path_buf()
    } else {
        module
    }
}

impl<'a> ModuleNames<'a> {
    pub(super) fn new(file: &Path) -> Self {
        Self {
            package: file.parent().unwrap_or(file).to_path_buf(),
            own: module_path(file).into(),
            imported: HashMap::new(),
            wildcard: false,
        }
    }

    /// `node` が、import で束縛した名前か。
    pub(super) fn binds(&self, node: Node<'_>, source: &[u8]) -> bool {
        node.kind() == "identifier"
            && node
                .utf8_text(source)
                .is_ok_and(|name| !self.targets(name).is_empty())
    }

    /// `name` が指しうるもの。
    fn targets(&self, name: &str) -> Vec<Module> {
        match self.imported.get(name) {
            Some(targets) => targets.iter().cloned().map(Module::Path).collect(),
            None if self.wildcard => vec![Module::Path(name.into())],
            None => Vec::new(),
        }
    }

    /// `from` の後に書いたモジュール。相対 import は、起点のパッケージのフォルダから続ける。
    fn source_module(&self, module: Node<'_>, source: &[u8]) -> PathBuf {
        if module.kind() == "dotted_name" {
            return dotted_path(module, source);
        }
        let mut path = PathBuf::new();
        let mut cursor = module.walk();
        for part in module.named_children(&mut cursor) {
            if part.kind() == "import_prefix" {
                let dots = part.utf8_text(source).unwrap_or_default();
                let mut packages = self.package.ancestors();
                path.extend(packages.nth(dots.matches('.').count().saturating_sub(1)));
            } else {
                path.push(dotted_path(part, source));
            }
        }
        path
    }
}

impl ModuleValues {
    /// import 文が束縛する名前を `names` に足し、モジュールどうしの関係を記録する。
    pub(super) fn import<'a>(
        &mut self,
        statement: Node<'_>,
        source: &'a [u8],
        names: &mut ModuleNames<'a>,
    ) {
        let importer = Rc::clone(&names.own);
        let mut add = |source: PathBuf, bound, wildcard| {
            let imports = self.imports.entry(last_name(&source)).or_default();
            imports.push(Import {
                importer: Rc::clone(&importer),
                source,
                bound,
                wildcard,
            });
        };
        let mut cursor = statement.walk();
        let from = statement
            .child_by_field_name("module_name")
            .map(|module| names.source_module(module, source));
        if let Some(from) = &from {
            let wildcard = statement
                .named_children(&mut cursor)
                .any(|child| child.kind() == "wildcard_import");
            names.wildcard |= wildcard;
            add(from.clone(), None, wildcard);
        }
        for item in statement.children_by_field_name("name", &mut cursor) {
            let written = dotted_path(item.child_by_field_name("name").unwrap_or(item), source);
            let module = from.as_deref().unwrap_or(Path::new("")).join(&written);
            let bound = field_text(item, "alias", source).or_else(|| {
                let first = item.named_child(0)?;
                first.utf8_text(source).ok()
            });
            let Some(bound) = bound else { continue };
            // `import a.b` が束縛するのは `a`。
            let binds_first = item.kind() == "dotted_name" && item.named_child_count() > 1;
            let target = if binds_first {
                PathBuf::from(bound)
            } else {
                module.clone()
            };
            let targets = names.imported.entry(bound).or_default();
            if !targets.contains(&target) {
                targets.push(target);
            }
            add(module, (!binds_first).then(|| bound.to_owned()), false);
        }
    }

    /// 走査中の `node` が、モジュールを値として渡す式か、モジュールの型のクラスを作りうる式なら
    /// 記録する。`ancestors` は `node` の祖先、`receivers` は名前で引く式の受け手 (引く側で数える)。
    pub(super) fn visit<'tree>(
        &mut self,
        node: Node<'tree>,
        ancestors: &[Node<'tree>],
        names: &ModuleNames<'_>,
        receivers: &HashSet<usize>,
        source: &[u8],
    ) {
        if self.unknown {
            return;
        }
        let modules = match node.kind() {
            "identifier" => match node.utf8_text(source).unwrap_or_default() {
                "ModuleType" => {
                    self.module_class = true;
                    return;
                }
                "__globals__" | "f_globals" => {
                    self.unknown = true;
                    return;
                }
                "__import__" => vec![Module::Path("__import__".into())],
                name => names.targets(name),
            },
            "call" => self.modules_from_call(node, names, receivers, source),
            "attribute" if field_text(node, "attribute", source) == Some("__dict__") => {
                self.pass_namespace(node.child_by_field_name("object"), receivers, source);
                return;
            }
            "class_definition" => {
                self.module_class |= may_extend_module_type(node, source);
                return;
            }
            // `sys.modules[__name__].__class__ = Lazy`
            "assignment" => {
                let target = node.child_by_field_name("left").map(ungroup);
                self.module_class |= target.is_some_and(|target| {
                    target.kind() == "attribute"
                        && field_text(target, "attribute", source) == Some("__class__")
                });
                return;
            }
            _ => return,
        };
        for module in modules {
            match passed_module(node, module, ancestors, names, receivers, source) {
                // 表や関数を渡すと、どのモジュールを得るか分からない (`map(import_module, names)`)。
                Some(Module::Path(path))
                    if !(path == Path::new("sys/modules")
                        || path.ends_with("import_module")
                        || path.ends_with("__import__")) =>
                {
                    self.pass(path);
                }
                Some(_) => self.unknown = true,
                None => {}
            }
        }
    }

    /// 呼び出しの値になるモジュール。名前空間をまとめて読む呼び出しは、ここで記録する。
    fn modules_from_call(
        &mut self,
        call: Node<'_>,
        names: &ModuleNames<'_>,
        receivers: &HashSet<usize>,
        source: &[u8],
    ) -> Vec<Module> {
        let arguments = call.child_by_field_name("arguments");
        let argument = arguments.and_then(first_argument);
        let function = call.child_by_field_name("function").map(ungroup);
        let Some(name) = function.and_then(|function| leaf_name(function, source)) else {
            return Vec::new();
        };
        let is_bare = function.is_some_and(|function| function.kind() == "identifier");
        // 別名で import した関数は、元の名前で見分ける。
        let original = is_bare
            .then(|| names.imported.get(name)?.first()?.file_name()?.to_str())
            .flatten();
        match original.unwrap_or(name) {
            "globals" | "locals" | "vars" if argument.is_none() => {
                if !receivers.contains(&call.id()) {
                    self.pass(names.own.to_path_buf());
                }
                Vec::new()
            }
            "vars" | "getmembers" | "getmembers_static" => {
                self.pass_namespace(argument, receivers, source);
                Vec::new()
            }
            "import_module" | "__import__" | "importorskip" => vec![named_module(argument, source)],
            "getmodule" | "load_module" | "load_source" | "module_from_spec" | "resolve_name"
            | "run_module" | "run_path" => vec![Module::Unknown],
            // 実行するコードが、渡した名前空間に何を入れるか分からない。
            "exec" if is_bare && arguments.is_some_and(|args| args.named_child_count() > 1) => {
                self.unknown = true;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// 名前空間をまとめて読まれる `owner` は、どこから来た値でも、名前でモジュールかどうかを見分ける
    /// (`vars(package.ledger)`)。
    fn pass_namespace(
        &mut self,
        owner: Option<Node<'_>>,
        receivers: &HashSet<usize>,
        source: &[u8],
    ) {
        if let Some(owner) = owner.map(ungroup)
            && !receivers.contains(&owner.id())
            && let Some(name) = leaf_name(owner, source)
        {
            self.pass(PathBuf::from(name));
        }
    }

    fn pass(&mut self, module: PathBuf) {
        let passed = self.passed.entry(last_name(&module)).or_default();
        passed.insert(module);
    }

    /// workspace の `root` の `file` から消した関数が、名前を書かずに入りうる属性。
    pub(super) fn exposure(&self, root: &Path, file: &Path) -> Exposure {
        let removed = module_path(&root.join(file));
        // 関数を含むパッケージは、`__init__.py` で再公開していたかもしれない。
        let mut holders: HashSet<_> = removed
            .ancestors()
            .take_while(|package| package.starts_with(root))
            .map(Path::to_path_buf)
            .collect();
        let mut pending: Vec<_> = holders.iter().cloned().collect();
        // 消した関数を、名指しで import できたモジュール。
        let mut exporters = HashSet::from([removed]);
        while let Some(module) = pending.pop() {
            let exported = exporters.contains(&module);
            let imports = self.imports.get(&last_name(&module));
            for import in imports.into_iter().flatten() {
                if !module.ends_with(&import.source) {
                    continue;
                }
                let importer = import.importer.to_path_buf();
                if import.wildcard && exported && exporters.insert(importer.clone()) {
                    pending.push(importer.clone());
                }
                // 関数を名指しする import は、関数と同じ差分で消したかもしれない。今も同じモジュール
                // から import していれば、変更前は関数も持ちえたとみなす。
                let holds = import.wildcard || exported;
                let alias = import.bound.as_ref().map(|name| importer.join(name));
                for holder in holds.then_some(importer).into_iter().chain(alias) {
                    if holders.insert(holder.clone()) {
                        pending.push(holder);
                    }
                }
            }
        }
        let modules = self.unknown
            || holders.iter().any(|holder| {
                let passed = self.passed.get(&last_name(holder));
                passed.is_some_and(|passed| passed.iter().any(|path| holder.ends_with(path)))
            });
        Exposure {
            modules,
            instances: modules || self.module_class,
            holders,
        }
    }
}

fn last_name(module: &Path) -> OsString {
    module.file_name().unwrap_or_default().to_owned()
}

/// `node` が表すモジュールをほかへ渡す式なら、渡すモジュール。属性を読むだけの式と、名前で引く式の
/// 受け手は渡さない。
fn passed_module<'tree>(
    mut node: Node<'tree>,
    mut module: Module,
    ancestors: &[Node<'tree>],
    names: &ModuleNames<'_>,
    receivers: &HashSet<usize>,
    source: &[u8],
) -> Option<Module> {
    for parent in ancestors.iter().rev() {
        if receivers.contains(&node.id()) {
            return None;
        }
        let is = |field| {
            parent
                .child_by_field_name(field)
                .is_some_and(|child| child.id() == node.id())
        };
        let is_table = matches!(&module, Module::Path(path) if path == Path::new("sys/modules"));
        match parent.kind() {
            "parenthesized_expression" => {}
            "attribute" if is("object") => {
                let attribute = field_text(*parent, "attribute", source)?;
                if is_table {
                    return Some(Module::Unknown);
                }
                if matches!(attribute, "__dict__" | "__class__" | "__getattribute__") {
                    return Some(module);
                }
                let mut path = match module {
                    Module::Path(path) => path,
                    Module::Unknown => PathBuf::new(),
                };
                path.push(attribute);
                module = Module::Path(path);
            }
            "subscript" if is_table && is("value") => {
                let key = parent.child_by_field_name("subscript");
                let is_own = key.is_some_and(|key| {
                    key.kind() == "identifier" && key.utf8_text(source).ok() == Some("__name__")
                });
                module = if is_own {
                    Module::Path(names.own.to_path_buf())
                } else {
                    named_module(key, source)
                };
            }
            // 属性・キーワード・引数の名前と、定義や宣言の名前は、値を読まない。
            "attribute"
            | "dotted_name"
            | "aliased_import"
            | "parameters"
            | "lambda_parameters"
            | "typed_parameter"
            | "function_definition"
            | "class_definition"
            | "global_statement"
            | "nonlocal_statement" => return None,
            "keyword_argument" | "default_parameter" | "typed_default_parameter" if is("name") => {
                return None;
            }
            // 呼び出し・比較・書き換えでは、モジュールの値は渡らない。
            "call" if is("function") => return None,
            "assignment" if is("left") => return None,
            "comparison_operator" | "delete_statement" | "expression_statement" => return None,
            _ => return Some(module),
        }
        node = *parent;
    }
    None
}

/// 基底クラスを式で決めるクラスは、モジュールの型 (`type(sys)` など) を継承しうる。
fn may_extend_module_type(class: Node<'_>, source: &[u8]) -> bool {
    class
        .child_by_field_name("superclasses")
        .is_some_and(|bases| {
            any_node(bases, Children::Named, |node| match node.kind() {
                "list_splat" => true,
                // 名前付きタプルを作る関数は、タプルの型を返す。
                "call" => !matches!(
                    node.child_by_field_name("function")
                        .and_then(|function| leaf_name(function, source)),
                    Some("namedtuple" | "NamedTuple")
                ),
                _ => false,
            })
        })
}

/// 文字列リテラル `name` が指すモジュール。エスケープや補間があれば決めない。
fn named_module(name: Option<Node<'_>>, source: &[u8]) -> Module {
    let text = name.map(ungroup).and_then(|name| {
        let mut cursor = name.walk();
        let mut parts = name
            .named_children(&mut cursor)
            .filter(|part| !matches!(part.kind(), "string_start" | "string_end"));
        let content = parts.next()?;
        let plain = name.kind() == "string"
            && parts.next().is_none()
            && content.kind() == "string_content"
            && content.named_child_count() == 0;
        plain.then(|| content.utf8_text(source).ok()).flatten()
    });
    text.map_or(Module::Unknown, |text| {
        Module::Path(text.split('.').filter(|part| !part.is_empty()).collect())
    })
}

fn dotted_path(name: Node<'_>, source: &[u8]) -> PathBuf {
    let mut cursor = name.walk();
    name.named_children(&mut cursor)
        .filter_map(|segment| segment.utf8_text(source).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;

    use super::*;
    use crate::engine::parser;
    use crate::engine::tree_walk::{Walk, walk_preorder};
    use crate::language::LangId;

    /// `/w/app/ledger.py` から関数を消したとき、`files` (`/w` からのパスと中身) の式で入りうる属性。
    fn exposure(files: &[(&str, &str)]) -> Exposure {
        let root = Path::new("/w");
        let mut modules = ModuleValues::default();
        for (file, source) in files {
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            let tree = tree.root_node();
            assert!(!tree.has_error(), "{source}");
            let source = source.as_bytes();
            let mut names = ModuleNames::new(&root.join(file));
            let mut receivers = HashSet::new();
            let _: ControlFlow<()> = walk_preorder(tree, Children::Named, |node, _| {
                if matches!(node.kind(), "import_statement" | "import_from_statement") {
                    modules.import(node, source, &mut names);
                }
                let function = node.child_by_field_name("function");
                if function.and_then(|name| leaf_name(name, source)) == Some("getattr") {
                    let arguments = node.child_by_field_name("arguments");
                    receivers.extend(arguments.and_then(first_argument).map(|n| n.id()));
                }
                ControlFlow::Continue(Walk::Descend)
            });
            let mut ancestors = Vec::new();
            let _: ControlFlow<()> = walk_preorder(tree, Children::Named, |node, depth| {
                ancestors.truncate(depth);
                modules.visit(node, &ancestors, &names, &receivers, source);
                ancestors.push(node);
                ControlFlow::Continue(Walk::Descend)
            });
        }
        modules.exposure(root, Path::new("app/ledger.py"))
    }

    fn assert_exposes(files: &[(&str, &str)], expected: bool) {
        let found = exposure(files);
        assert_eq!(found.modules, expected, "{files:?}");
        assert_eq!(found.instances, expected, "{files:?}");
    }

    #[test]
    fn module_objects_passed_as_values_expose_the_function() {
        for source in [
            "import ledger\nBox(**vars(ledger))",
            "import ledger\nself.__dict__.update(ledger.__dict__)",
            "import ledger\nfor k, v in inspect.getmembers(ledger):\n    setattr(self, k, v)",
            "import ledger\nBox.run(ledger, name)",
            "import ledger\nread = functools.partial(getattr, ledger)",
            "import ledger\nread = ledger.__getattribute__",
            "import ledger\nmodules = [(ledger)]",
            "def load():\n    import ledger\n    return ledger",
            "import app.ledger as lib\nload(lib)",
            "import app.ledger\nload(app.ledger)",
            "from app import ledger\nload(module=ledger)",
            "from . import ledger as lib\nload(lib)",
            "from shop import *\nload(ledger)",
            "from ledger import *\nBox(**globals())",
            "from ledger import *\nBox(**vars())",
            "def load(package): return vars(package.ledger)",
            "def load(package): return dict((package.ledger).__dict__)",
            "def load(ledger): return inspect.getmembers(ledger, callable)",
            // 消した関数のモジュールを含むパッケージは、`__init__.py` で再公開していたかもしれない。
            "import app\nload(app)",
            // どのモジュールか分からない値。
            "load(importlib.import_module(name))",
            "module = __import__(name)",
            "load(import_module(f'app.{name}'))",
            "load(import_module('app.ledger'))",
            "module = pytest.importorskip('app.ledger')",
            "from importlib import import_module as get\nload(get(name))",
            "import importlib\nload(*map(importlib.import_module, names))",
            "loaders = [__import__]",
            "load(inspect.getmodule(value))",
            "namespace = runpy.run_path(path)",
            "import sys\nload(sys.modules[name])",
            "import sys\nload(sys.modules['app.ledger'])",
            "import sys as s\nmodule = s.modules.get(name)",
            "from sys import modules as table\nload(table[name])",
            "load(opening.__globals__)",
            "exec(code, self.__dict__)",
        ] {
            assert_exposes(&[("app/use.py", source)], true);
        }
        for source in [
            "Box(**globals())",
            "import sys\nload(sys.modules[__name__])",
        ] {
            assert_exposes(&[("app/ledger.py", source)], true);
        }
        assert_exposes(
            &[("app/api/use.py", "from .. import ledger\nload(ledger)")],
            true,
        );
    }

    /// クラスのインスタンスがモジュールになる式は、`self`・`cls` の属性だけに関係する。
    #[test]
    fn classes_that_may_extend_the_module_type_expose_it_to_instances() {
        for source in [
            "class Lazy(types.ModuleType): pass",
            "from types import ModuleType as Module\nclass Lazy(Module): pass",
            "def load() -> ModuleType: pass",
            "class Lazy(type(sys)): pass",
            "class Lazy(Base, make_base()): pass",
            "class Lazy(*bases): pass",
            "sys.modules[__name__].__class__ = Lazy",
        ] {
            let found = exposure(&[("app/use.py", source)]);
            assert!(found.instances && !found.modules, "{source}");
        }
    }

    #[test]
    fn other_uses_of_modules_do_not_expose_the_function() {
        for source in [
            "import ledger\nledger.opening()\nload(ledger.opening)\nledger.LIMIT = 1",
            "import ledger\ngetattr(ledger, name)\ngetattr((ledger), name)",
            "import ledger\nassert ledger is not None",
            "import app.ledger\napp.ledger.opening()",
            "from ledger import opening\nload(opening)",
            "import config\nload(config)",
            "import numpy as np\nload(np, xp=np)",
            // 同じ名前の、別のモジュールと、モジュールの中の値。
            "import shop.ledger\nload(shop.ledger)",
            "from app.config import ledger\nload(ledger)",
            "from app.main import app\nload(app)",
            // import していない名前と、属性・キーワード・宣言の名前。
            "load(ledger)",
            "vars(args)\nself.__dict__.update(value.__dict__)",
            "import ledger\nload(self.ledger, ledger=1)",
            "import ledger\ndef load(x, *, y: ledger.Total): return x",
            "def load():\n    global ledger\n    import ledger",
            // `globals()` が渡すのは、そのファイルの名前だけ。
            "Box(**globals())",
            "from importlib import import_module\nimport_module(name)\nimport_module(name).main()",
            "getattr(importlib.import_module(name), 'main')",
            "load(import_module('app.config'))",
            "import sys\nsys.modules['app.ledger'] = stub\ndel sys.modules[name]\nsys.path.append(name)",
            "import sys\nif 'ledger' not in sys.modules: pass",
            "import sys\ngetattr(sys.modules[name], 'main')",
            "for module in self.modules(): load(module)",
            "exec(code)\nsession.exec(query, options)",
            "class Point(namedtuple('Point', 'x y')): pass",
            "class Point(typing.NamedTuple('Point', [])): pass",
            "class Box(Base, Generic[T], metaclass=Meta): pass",
            "name = value.__class__",
        ] {
            assert_exposes(&[("app/use.py", source)], false);
        }
    }

    /// 別のファイルが公開したモジュールも、消した関数を持ちうる。
    #[test]
    fn modules_that_may_reexport_the_function_expose_it() {
        let others = [
            (
                "app/bridge.py",
                "import ledger as lib\nfrom ledger import *\n",
            ),
            ("app/again.py", "from .bridge import *\n"),
            // 前の版では、消した関数も import していたかもしれない。
            ("app/api.py", "from app.ledger import opening\n"),
            ("app/client.py", "from app.api import opening\n"),
            ("app/extra.py", "from .again import opening\n"),
            ("facade.py", "from app import *\n"),
        ];
        for (source, expected) in [
            ("from app import bridge\nload(bridge)", true),
            ("from app import bridge\nload(bridge.lib)", true),
            ("from app.bridge import lib\nload(lib)", true),
            ("from app.bridge import lib as x\nload(x)", true),
            ("from app import again\nload(again)", true),
            ("from app import api\nload(api)", true),
            ("from app import extra\nload(extra)", true),
            ("import facade\nload(facade)", true),
            ("from app import client\nload(client)", false),
            ("from app import bridge\nload(bridge.opening)", false),
        ] {
            for user in ["a.py", "z.py"] {
                let files: Vec<_> = [(user, source)].into_iter().chain(others).collect();
                assert_exposes(&files, expected);
            }
        }
        let found = exposure(&others);
        for (file, expected) in [
            ("app/ledger.py", true),
            ("app/__init__.py", true),
            ("app/bridge.py", true),
            ("app/again.py", true),
            ("app/api.py", true),
            ("app/client.py", false),
            ("shop/ledger.py", false),
        ] {
            let reached = found.reaches_module(&Path::new("/w").join(file));
            assert_eq!(reached, expected, "{file}");
        }
    }
}
