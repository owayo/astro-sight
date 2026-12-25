//! Python の `__init__` と `@dataclass` のフィールド、クラスを呼び出す式。

use std::cell::LazyCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::contract::{Argument, Arguments, Contract, Kind, Parameter, Rules};
use super::{
    Call, CallerFile, Class, Constructor, Index, MAX_INHERITANCE, Otherwise, Scope, children, text,
};
use crate::engine::impact::python_imports::PythonImportCache;
use crate::engine::impact::python_imports::may_change_search_path;
use crate::engine::impact::python_imports::reexports::ChangedFunction;
use crate::engine::python_scope::{collect_targets, parameter_target};
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::language::LangId;

/// 引数を受け取らない基底。
const PLAIN_BASES: [&str; 5] = ["object", "ABC", "Generic", "Protocol", "Hashable"];

/// `dataclasses` の、フィールドの読み取りに使う名前。
const DATACLASS_NAMES: [&str; 3] = ["dataclass", "field", "KW_ONLY"];

/// `dataclasses` から取り込んだ名前。綴りごとの、元の名前。
struct Library(HashMap<String, &'static str>);

impl Library {
    fn read(root: Node<'_>, source: &[u8]) -> Self {
        let mut names = HashMap::new();
        for statement in children(root) {
            let (imports, _) = imports_of(statement, source);
            for import in imports {
                for name in DATACLASS_NAMES {
                    match import.member {
                        Some(member) if import.module == "dataclasses" && member == name => {
                            names.insert(import.local.to_owned(), name);
                        }
                        None if import.module == "dataclasses" => {
                            names.insert(format!("{}.{name}", import.local), name);
                        }
                        _ => {}
                    }
                }
            }
        }
        Self(names)
    }

    fn name(&self, spelling: &str) -> Option<&'static str> {
        self.0.get(spelling).copied()
    }
}

/// dataclass のフィールド 1 つ。
#[derive(Clone)]
struct Field {
    name: String,
    is_keyword_only: bool,
    is_optional: bool,
}

/// デコレーターによる `__init__` の作り方。
enum Generator {
    None,
    /// 本体に書いたフィールドから作る。フィールドを読み取れなければ `None`。
    Dataclass(Option<Vec<Field>>),
    Unknown,
}

struct Declaration {
    class: Class,
    initializers: Vec<Constructor>,
    allocators: Vec<Constructor>,
    bases: Vec<Option<Vec<String>>>,
    generator: Generator,
}

/// 関数の外で宣言したクラス。
pub(super) fn classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    let library = Library::read(root, source);
    let mut found: Vec<Declaration> = Vec::new();
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while open.last().is_some_and(|&(start, _)| start >= depth) {
            open.pop();
        }
        let decorators = ancestors
            .last()
            .map_or_else(Vec::new, |parent| decorators_of(*parent, source));
        ancestors.push(node);
        match node.kind() {
            "class_definition" => {
                let outer = open.last().map(|&(_, class)| &found[class].class.path);
                let mut path = outer.cloned().unwrap_or_default();
                path.extend(
                    node.child_by_field_name("name")
                        .map(|n| text(n, source).into()),
                );
                open.push((depth, found.len()));
                found.push(Declaration {
                    class: Class::new(path, 0, node),
                    initializers: Vec::new(),
                    allocators: Vec::new(),
                    bases: bases_of(node, source),
                    generator: generator(node, &decorators, source, &library),
                });
            }
            "function_definition" => {
                let is_overload = decorators
                    .iter()
                    .any(|(name, _)| name.ends_with("overload"));
                let name = node.child_by_field_name("name");
                if let Some(&(_, class)) = open.last()
                    && !is_overload
                    && let Some(constructor) = constructor(node, source)
                {
                    match name.map(|name| text(name, source)) {
                        Some("__init__") => found[class].initializers.push(constructor),
                        Some("__new__") => found[class].allocators.push(constructor),
                        _ => {}
                    }
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            "lambda" => return ControlFlow::Continue(Walk::Skip),
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    let generated: Vec<_> = (0..found.len()).map(|i| generated(&found, i)).collect();
    found
        .into_iter()
        .zip(generated)
        .map(|(declaration, generated)| declaration.finish(generated))
        .collect()
}

impl Declaration {
    /// 明示した `__init__` があれば、dataclass は `__init__` を作らない。
    fn finish(self, generated: Option<Constructor>) -> Class {
        let mut class = self.class;
        class.is_generated =
            self.initializers.is_empty() && matches!(self.generator, Generator::Dataclass(_));
        class.constructors = if !self.initializers.is_empty() {
            self.initializers
        } else if generated.is_some() {
            generated.into_iter().collect()
        } else {
            self.allocators
        };
        class.otherwise = match self.generator {
            Generator::None if self.bases.is_empty() => {
                Otherwise::Provided(Contract::empty(Rules::STRICT))
            }
            Generator::None => Otherwise::Inherited(self.bases),
            Generator::Dataclass(_) | Generator::Unknown => Otherwise::Unknown,
        };
        class
    }
}

fn constructor(function: Node<'_>, source: &[u8]) -> Option<Constructor> {
    let parameters = function.child_by_field_name("parameters")?;
    let contract = contract(parameters, source);
    Some(Constructor::new(function, parameters, source).with_contract(parameters, contract))
}

/// 先頭の `self` を除いた引数の並び。
fn contract(list: Node<'_>, source: &[u8]) -> Option<Contract> {
    let mut contract = Contract {
        rules: Rules::STRICT,
        parameters: parameters(list, source)?,
    };
    contract.drop_receiver();
    Some(contract)
}

pub(super) fn parameters(list: Node<'_>, source: &[u8]) -> Option<Vec<Parameter>> {
    let mut found: Vec<Parameter> = Vec::new();
    let mut free = Kind::Either;
    for parameter in children(list) {
        let target = parameter_target(parameter)?;
        let kind = match target.kind() {
            "keyword_separator" => {
                free = Kind::Named;
                continue;
            }
            "positional_separator" => {
                for parameter in &mut found {
                    parameter.kind = Kind::Positional;
                    parameter.label = None;
                }
                continue;
            }
            "list_splat_pattern" => {
                free = Kind::Named;
                Kind::Rest
            }
            "dictionary_splat_pattern" => Kind::NamedRest,
            "identifier" => free,
            _ => return None,
        };
        let is_optional = matches!(
            parameter.kind(),
            "default_parameter" | "typed_default_parameter"
        );
        let name = (target.kind() == "identifier").then(|| text(target, source));
        found.push(Parameter::new(kind, name).optional(is_optional));
    }
    Some(found)
}

/// `decorated_definition` に付いたデコレーターの、名前と引数。
fn decorators_of<'t>(node: Node<'t>, source: &[u8]) -> Vec<(String, Option<Node<'t>>)> {
    if node.kind() != "decorated_definition" {
        return Vec::new();
    }
    children(node)
        .into_iter()
        .filter(|child| child.kind() == "decorator")
        .filter_map(|decorator| decorator.named_child(0))
        .map(|expression| {
            let function = expression
                .child_by_field_name("function")
                .filter(|_| expression.kind() == "call");
            let arguments = expression.child_by_field_name("arguments");
            let name = text(function.unwrap_or(expression), source);
            (name.to_owned(), arguments)
        })
        .collect()
}

/// 基底のクラス。引数を受け取らないと分かるものは除く。
fn bases_of(class: Node<'_>, source: &[u8]) -> Vec<Option<Vec<String>>> {
    let bases = class.child_by_field_name("superclasses");
    bases
        .into_iter()
        .flat_map(children)
        .filter(|base| base.kind() != "keyword_argument")
        .map(|base| dotted(base, source))
        .filter(|base| {
            let name = base.as_ref().and_then(|parts| parts.last());
            !name.is_some_and(|name| PLAIN_BASES.contains(&name.as_str()))
        })
        .collect()
}

fn generator(
    class: Node<'_>,
    decorators: &[(String, Option<Node<'_>>)],
    source: &[u8],
    library: &Library,
) -> Generator {
    let dataclass = decorators
        .iter()
        .find(|(name, _)| library.name(name) == Some("dataclass"));
    let Some((_, arguments)) = dataclass else {
        // ほかのデコレーターは、フィールドから `__init__` を作ることがある (attrs など)。
        return if decorators.is_empty() {
            Generator::None
        } else {
            Generator::Unknown
        };
    };
    let options = Options::read(*arguments, source);
    match (options.flag("init"), options.flag("kw_only")) {
        _ if options.is_open => Generator::Unknown,
        (Flag::Off, _) => Generator::None,
        (Flag::Unset | Flag::On, kw_only @ (Flag::Unset | Flag::On | Flag::Off)) => {
            let body = class.child_by_field_name("body");
            let fields = body.and_then(|body| fields(body, source, library, kw_only == Flag::On));
            Generator::Dataclass(fields)
        }
        _ => Generator::Unknown,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flag {
    Unset,
    On,
    Off,
    Unknown,
}

/// `dataclass(...)` か `field(...)` の、名前付きの引数。
struct Options<'s> {
    values: HashMap<&'s str, &'s str>,
    /// `**options` のように、名前の分からない引数があるか。
    is_open: bool,
}

impl<'s> Options<'s> {
    fn read(arguments: Option<Node<'_>>, source: &'s [u8]) -> Self {
        let mut options = Self {
            values: HashMap::new(),
            is_open: false,
        };
        for argument in arguments.into_iter().flat_map(children) {
            let field = |name| argument.child_by_field_name(name);
            match (argument.kind(), field("name"), field("value")) {
                ("keyword_argument", Some(name), Some(value)) => {
                    options
                        .values
                        .insert(text(name, source), text(value, source));
                }
                ("dictionary_splat", ..) => options.is_open = true,
                _ => {}
            }
        }
        options
    }

    fn flag(&self, name: &str) -> Flag {
        match self.values.get(name).copied() {
            None => Flag::Unset,
            Some("True") => Flag::On,
            Some("False") => Flag::Off,
            Some(_) => Flag::Unknown,
        }
    }
}

/// 本体に直に書いた、注釈の付いた名前。
fn fields(
    body: Node<'_>,
    source: &[u8],
    library: &Library,
    is_keyword_only: bool,
) -> Option<Vec<Field>> {
    let mut found: Vec<Field> = Vec::new();
    let mut is_keyword_only = is_keyword_only;
    for statement in children(body) {
        let assignment = statement
            .named_child(0)
            .filter(|_| statement.kind() == "expression_statement")
            .filter(|child| child.kind() == "assignment");
        let Some(assignment) = assignment else {
            continue;
        };
        let part = |name| assignment.child_by_field_name(name);
        let (Some(name), Some(annotation)) = (part("left"), part("type")) else {
            continue;
        };
        let annotation = text(annotation, source).trim_matches(['"', '\'']);
        if library.name(annotation) == Some("KW_ONLY") {
            is_keyword_only = true;
            continue;
        }
        let ty = annotation.split('[').next().unwrap_or_default();
        if name.kind() != "identifier" || ty.rsplit('.').next() == Some("ClassVar") {
            continue;
        }
        let value = part("right");
        let mut field = Field {
            name: text(name, source).to_owned(),
            is_keyword_only,
            is_optional: value.is_some(),
        };
        let function = value.and_then(|value| value.child_by_field_name("function"));
        if let Some(function) = function
            && library.name(text(function, source)) == Some("field")
        {
            let arguments = value.and_then(|value| value.child_by_field_name("arguments"));
            let options = Options::read(arguments, source);
            let flags = [options.flag("init"), options.flag("kw_only")];
            if options.is_open || flags.contains(&Flag::Unknown) {
                return None;
            }
            if flags[0] == Flag::Off {
                continue;
            }
            if flags[1] != Flag::Unset {
                field.is_keyword_only = flags[1] == Flag::On;
            }
            field.is_optional = ["default", "default_factory"]
                .iter()
                .any(|name| options.values.contains_key(name));
        }
        replace(&mut found, field);
    }
    Some(found)
}

/// 同じ名前のフィールドは、前の位置のまま置き換える。
fn replace(fields: &mut Vec<Field>, field: Field) {
    match fields.iter_mut().find(|other| other.name == field.name) {
        Some(same) => *same = field,
        None => fields.push(field),
    }
}

/// dataclass が作る `__init__`。別のファイルの基底があれば、そのフィールドが分からないので `None`。
fn generated(found: &[Declaration], index: usize) -> Option<Constructor> {
    let class = &found[index].class;
    if !matches!(found[index].generator, Generator::Dataclass(_)) {
        return None;
    }
    let mut chain = vec![index];
    while let Some(base) = match found[chain[chain.len() - 1]].bases.as_slice() {
        [] => None,
        [base] => Some(base.as_ref()?),
        _ => return None,
    } {
        let same_name = |other: &Declaration| other.class.path == *base;
        chain.push(found.iter().position(same_name)?);
        if chain.len() > MAX_INHERITANCE {
            return None;
        }
    }
    let mut fields = Vec::new();
    for index in chain.into_iter().rev() {
        if let Generator::Dataclass(own) = &found[index].generator {
            own.as_ref()?
                .iter()
                .for_each(|field| replace(&mut fields, field.clone()));
        }
    }
    // キーワード専用の引数は、ほかの引数の後ろに集める。
    let (named, positional): (Vec<_>, Vec<_>) =
        fields.into_iter().partition(|field| field.is_keyword_only);
    let parameters: Vec<_> = positional
        .iter()
        .chain(&named)
        .map(|field| {
            let kind = if field.is_keyword_only {
                Kind::Named
            } else {
                Kind::Either
            };
            Parameter::new(kind, Some(&field.name)).optional(field.is_optional)
        })
        .collect();
    Some(Constructor {
        contract: Some(Contract {
            rules: Rules::STRICT,
            parameters,
        }),
        spelling: String::new(),
        scope: Scope::Outside,
        rows: class.range.start.line..=class.range.end.line,
        in_header: false,
    })
}

/// `a.b.C` の各部分。型引数の添字 (`C[int]`) は除く。
fn dotted(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut current = node;
    if current.kind() == "subscript" {
        current = current.child_by_field_name("value")?;
    }
    let mut parts = Vec::new();
    while current.kind() == "attribute" {
        parts.push(text(current.child_by_field_name("attribute")?, source).to_owned());
        current = current.child_by_field_name("object")?;
    }
    if current.kind() != "identifier" {
        return None;
    }
    parts.push(text(current, source).to_owned());
    parts.reverse();
    Some(parts)
}

/// import が束縛する名前 1 つ。
struct Import<'s> {
    local: &'s str,
    module: String,
    /// `from module import member` の `member`。モジュールの import なら `None`。
    member: Option<&'s str>,
}

/// import 文が束縛する名前と、`from module import *` のモジュール。
fn imports_of<'s>(statement: Node<'_>, source: &'s [u8]) -> (Vec<Import<'s>>, Option<String>) {
    let mut found = Vec::new();
    let mut cursor = statement.walk();
    let items = statement.children_by_field_name("name", &mut cursor);
    let origin = statement.child_by_field_name("module_name");
    let origin = origin.map(|module| text(module, source).split_whitespace().collect::<String>());
    if !matches!(
        statement.kind(),
        "import_statement" | "import_from_statement"
    ) {
        return (found, None);
    }
    for item in items {
        let name = text(item.child_by_field_name("name").unwrap_or(item), source);
        let alias = item
            .child_by_field_name("alias")
            .map(|alias| text(alias, source));
        found.push(match &origin {
            Some(module) => Import {
                local: alias.unwrap_or(name),
                module: module.clone(),
                member: Some(name),
            },
            None => {
                // `import a.b` が束縛するのは `a`。
                let first = name.split('.').next().unwrap_or(name);
                Import {
                    local: alias.unwrap_or(first),
                    module: if alias.is_some() { name } else { first }.to_owned(),
                    member: None,
                }
            }
        });
    }
    let has_star = children(statement)
        .iter()
        .any(|child| child.kind() == "wildcard_import");
    (found, origin.filter(|_| has_star))
}

/// 呼び出す側のファイルにあるクラス。
struct LocalClass {
    path: Vec<String>,
    bases: Vec<Option<Vec<String>>>,
    has_constructor: bool,
}

/// 呼び出す側のファイルの、名前の束縛と呼び出し。
#[derive(Default)]
struct Scan<'t> {
    imports: Vec<Import<'t>>,
    stars: Vec<String>,
    classes: Vec<LocalClass>,
    /// import とクラスのほかで束縛した、変更したクラスと同じ名前。値は、別の所の同じ名前を渡しているか。
    bound: HashMap<String, bool>,
    /// 呼び出しと、それを囲むクラスの番号。
    calls: Vec<(Node<'t>, Option<usize>)>,
}

impl<'t> Scan<'t> {
    fn read(index: &Index, file: &CallerFile<'t>) -> Self {
        let source = file.source;
        let mut scan = Self::default();
        // 開いているクラスか関数の、深さとクラスの番号。
        let mut open: Vec<(usize, Option<usize>)> = Vec::new();
        let mut targets = HashSet::new();
        let _ = walk_preorder(file.root, Children::Named, |node, depth| {
            while open.last().is_some_and(|&(start, _)| start >= depth) {
                open.pop();
            }
            let field = |name| node.child_by_field_name(name);
            match node.kind() {
                "import_statement" | "import_from_statement" => {
                    let (imports, star) = imports_of(node, source);
                    scan.imports.extend(imports);
                    scan.stars.extend(star);
                    return ControlFlow::Continue(Walk::Skip);
                }
                "class_definition" => {
                    let outer = open.last().and_then(|&(_, class)| class);
                    let mut path = outer.map_or_else(Vec::new, |c| scan.classes[c].path.clone());
                    path.extend(field("name").map(|name| text(name, source).to_owned()));
                    open.push((depth, Some(scan.classes.len())));
                    scan.classes.push(LocalClass {
                        path,
                        bases: bases_of(node, source),
                        has_constructor: false,
                    });
                }
                "function_definition" | "lambda" => {
                    let name = field("name").map(|name| text(name, source));
                    if let Some(&(_, Some(class))) = open.last()
                        && matches!(name, Some("__init__" | "__new__"))
                    {
                        scan.classes[class].has_constructor = true;
                    }
                    open.push((depth, None));
                    targets.extend(name.map(str::to_owned));
                    for parameter in field("parameters").into_iter().flat_map(children) {
                        if let Some(target) = parameter_target(parameter) {
                            collect_targets(target, source, &mut targets);
                        }
                    }
                }
                "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                    if let Some(left) = field("left") {
                        collect_targets(left, source, &mut targets);
                    }
                }
                "as_pattern" => {
                    if let Some(alias) = field("alias") {
                        collect_targets(alias, source, &mut targets);
                    }
                }
                "named_expression" => {
                    targets.extend(field("name").map(|name| text(name, source).to_owned()));
                }
                "call" => {
                    let class = open.iter().rev().find_map(|&(_, class)| class);
                    scan.calls.push((node, class));
                }
                _ => {}
            }
            for name in targets.drain() {
                if !index.names.contains_key(&name) {
                    continue;
                }
                // `Rates = rates.Rates` は、変更したクラスを渡していることがある。
                let is_forwarded = field("right").is_some_and(|right| {
                    any_node(right, Children::Named, |node| {
                        node.kind() == "attribute"
                            && node
                                .child_by_field_name("attribute")
                                .is_some_and(|attribute| text(attribute, source) == name)
                    })
                });
                *scan.bound.entry(name).or_default() |= is_forwarded;
            }
            ControlFlow::<(), _>::Continue(Walk::Descend)
        });
        scan
    }
}

/// 呼び出す側のファイルの式が、変更したクラスを指すかを調べる。
struct Resolver<'a, 't, D> {
    index: &'a Index,
    cache: &'a PythonImportCache,
    file: &'a CallerFile<'t>,
    scan: Scan<'t>,
    /// モジュールを探す場所を変えうるファイルか。
    changes_search_path: D,
    known: HashMap<Vec<String>, BTreeSet<usize>>,
}

impl<D: std::ops::Deref<Target = bool>> Resolver<'_, '_, D> {
    /// `parts` をつないだ式が指しうる、変更したクラス。別のものを指すと分からなければ残す。
    fn targets(&mut self, parts: &[String]) -> BTreeSet<usize> {
        if let Some(found) = self.known.get(parts) {
            return found.clone();
        }
        let mut found = BTreeSet::new();
        let mut seen = HashSet::new();
        let mut pending = vec![parts.to_vec()];
        while let Some(parts) = pending.pop() {
            if seen.len() < MAX_INHERITANCE && seen.insert(parts.clone()) {
                pending.extend(self.follow(&parts, &mut found));
            }
        }
        self.known.insert(parts.to_vec(), found.clone());
        found
    }

    /// `parts` が指すクラスを `found` に足す。自分では `__init__` を書いていない、このファイルのクラスなら、
    /// その基底を返す。
    fn follow(&self, parts: &[String], found: &mut BTreeSet<usize>) -> Vec<Vec<String>> {
        let Some((first, rest)) = parts.split_first() else {
            return Vec::new();
        };
        let last = &parts[parts.len() - 1];
        let mut is_imported = false;
        for import in self.scan.imports.iter().filter(|i| i.local == first) {
            is_imported = true;
            match import.member {
                Some(member) => {
                    found.extend(self.imported(&import.module, member, rest));
                    if !rest.is_empty() {
                        let module = join(&import.module, member);
                        self.follow_module(&module, rest, Some(&import.module), found);
                    }
                }
                None => self.follow_module(&import.module, rest, None, found),
            }
        }
        for star in &self.scan.stars {
            found.extend(self.imported(star, first, rest));
        }
        if is_imported {
            return Vec::new();
        }
        let local = self.scan.classes.iter().rev();
        if let Some(class) = local.into_iter().find(|class| class.path.ends_with(parts)) {
            return self.follow_class(class, found);
        }
        // このファイルの変数か、`import *` で取り込む別の名前。
        let is_local = self.scan.bound.get(first) == Some(&false)
            || rest.is_empty() && !self.scan.stars.is_empty();
        if !is_local {
            found.extend(self.index.named(self.file, last).map(|(change, _)| change));
        }
        Vec::new()
    }

    /// このファイルのクラス `class` を作るときに使う、変更したクラス。
    fn follow_class(&self, class: &LocalClass, found: &mut BTreeSet<usize>) -> Vec<Vec<String>> {
        let name = &class.path[class.path.len() - 1];
        let same = self.index.named(self.file, name).filter(|(_, change)| {
            change.file == self.file.path && change.product.path == class.path
        });
        found.extend(same.map(|(change, _)| change));
        if class.has_constructor {
            return Vec::new();
        }
        self.reachable_bases(class)
    }

    /// `class` の基底のうち、`__init__` を探すもの。先に書いた基底に `__init__` があれば、後ろは探さない。
    fn reachable_bases(&self, class: &LocalClass) -> Vec<Vec<String>> {
        let has_constructor = |base: &Option<Vec<String>>| {
            let Some([name]) = base.as_deref() else {
                return false;
            };
            let is_imported = self.scan.imports.iter().any(|import| import.local == name);
            let mut classes = self.scan.classes.iter().rev();
            let class = classes.find(|class| class.path.last() == Some(name));
            !is_imported && class.is_some_and(|class| class.has_constructor)
        };
        let end = class.bases.iter().position(has_constructor);
        let bases = &class.bases[..end.map_or(class.bases.len(), |end| end + 1)];
        bases.iter().flatten().cloned().collect()
    }

    /// `module` の属性 `rest` を足す。`parent` は、`module` を取り込んだ `from` のモジュール。
    fn follow_module(
        &self,
        module: &str,
        rest: &[String],
        parent: Option<&str>,
        found: &mut BTreeSet<usize>,
    ) {
        let mut path = module.to_owned();
        for (index, member) in rest.iter().enumerate() {
            found.extend(self.imported(&path, member, &rest[index + 1..]));
            path = join(&path, member);
        }
        let Some((last, submodules)) = rest.split_last() else {
            return;
        };
        let mut candidates = self.index.named(self.file, last).peekable();
        if !found.is_empty() || candidates.peek().is_none() {
            return;
        }
        // 途中の名前がモジュールでなければ、ワークスペースのモジュールの変数で、出所が分からない。
        let exists = |module: &str| {
            let cache = self.cache;
            cache.has_module(&self.index.dir, self.file.path, module)
        };
        let owner = submodules
            .iter()
            .fold(module.to_owned(), |path, name| join(&path, name));
        let is_workspace = parent.is_some_and(exists) || !submodules.is_empty() && exists(module);
        if is_workspace && !exists(&owner) {
            found.extend(candidates.map(|(change, _)| change));
        }
    }

    /// `from module import member` が取り込みうる、変更したクラス。`rest` は、その中のクラスの名前。
    fn imported(&self, module: &str, member: &str, rest: &[String]) -> Vec<usize> {
        let changes = || {
            let changes = self.index.changes.iter().enumerate();
            changes.filter(|(_, change)| change.lang == LangId::Python)
        };
        let owners = self.cache.alias_owners(
            &self.index.dir,
            self.file.path,
            module,
            member,
            *self.changes_search_path,
            |name| {
                changes()
                    .filter(|(_, change)| {
                        change
                            .product
                            .path
                            .first()
                            .is_some_and(|first| first == name)
                    })
                    .map(|(index, change)| ChangedFunction {
                        owner: index as u32,
                        symbol: 0,
                        file: &change.file,
                    })
                    .collect()
            },
        );
        owners
            .into_iter()
            .map(|(owner, _)| owner as usize)
            .filter(|owner| {
                let path = &self.index.changes[*owner].product.path;
                path[0] == member && path[1..] == *rest
            })
            .collect()
    }
}

fn join(module: &str, name: &str) -> String {
    // `from . import rates` のモジュールは `.rates`。
    let separator = if module.ends_with('.') { "" } else { "." };
    format!("{module}{separator}{name}")
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let Some(cache) = &index.python else {
        return Vec::new();
    };
    let source = file.source;
    let mut scan = Scan::read(index, file);
    let calls = std::mem::take(&mut scan.calls);
    let mut resolver = Resolver {
        index,
        cache,
        file,
        scan,
        changes_search_path: LazyCell::new(|| may_change_search_path(file.root, source)),
        known: HashMap::new(),
    };
    let mut found = Vec::new();
    for (call, class) in calls {
        let Some(callee) = call.child_by_field_name("function") else {
            continue;
        };
        let mut arguments = arguments(call, source);
        let (targets, scope, at) = match constructed(callee, source) {
            Constructed::Named(parts) => {
                let name = callee.child_by_field_name("attribute").unwrap_or(callee);
                (resolver.targets(&parts), Scope::Outside, name)
            }
            // `cls(...)` は、囲むクラスか、その派生クラスを作る。
            Constructed::Own => {
                let Some(class) = class else {
                    continue;
                };
                let path = resolver.scan.classes[class].path.clone();
                (resolver.targets(&path), Scope::Inside, call)
            }
            Constructed::Bases(named) => {
                let local = |name: &str| {
                    let classes = resolver.scan.classes.iter();
                    let mut same = classes
                        .enumerate()
                        .filter(|(_, c)| c.path.ends_with(&[name.to_owned()]));
                    same.next_back().map(|(index, _)| index)
                };
                let Some(class) = named.and_then(local).or(class) else {
                    continue;
                };
                let bases = resolver.reachable_bases(&resolver.scan.classes[class]);
                let targets = bases
                    .iter()
                    .flat_map(|base| resolver.targets(base))
                    .collect();
                (targets, Scope::Derived, call)
            }
            // `Rates.__init__(self, 1)`。
            Constructed::Unbound(parts) => {
                let receiver = arguments
                    .items
                    .iter()
                    .position(|i| *i == Argument::Positional);
                if let Some(receiver) = receiver {
                    arguments.items.remove(receiver);
                }
                (resolver.targets(&parts), Scope::Derived, call)
            }
            Constructed::Nothing => continue,
        };
        found.extend(
            targets
                .into_iter()
                .map(|change| Call::new(change, arguments.clone(), scope, at).up_to(call)),
        );
    }
    found
}

/// 呼び出す式が作るもの。
enum Constructed<'s> {
    Named(Vec<String>),
    /// 囲むクラス自身。
    Own,
    /// `super().__init__`。値は `super(Sub, self)` に書いたクラスの名前。
    Bases(Option<&'s str>),
    Unbound(Vec<String>),
    Nothing,
}

fn constructed<'s>(callee: Node<'_>, source: &'s [u8]) -> Constructed<'s> {
    let is_call_of = |node: Node<'_>, name: &str| {
        let function = node.child_by_field_name("function");
        node.kind() == "call" && function.is_some_and(|function| text(function, source) == name)
    };
    // 長い連なりを、呼び出しごとに読み直さない。
    let is_short = callee.byte_range().len() <= "self.__class__".len();
    if is_short
        && matches!(
            text(callee, source),
            "cls" | "self.__class__" | "type(self)"
        )
    {
        return Constructed::Own;
    }
    let object = callee.child_by_field_name("object").filter(|_| {
        callee
            .child_by_field_name("attribute")
            .is_some_and(|name| text(name, source) == "__init__")
    });
    let Some(object) = object else {
        return dotted(callee, source).map_or(Constructed::Nothing, Constructed::Named);
    };
    if is_call_of(object, "super") {
        let arguments = object.child_by_field_name("arguments");
        let class = arguments.and_then(|arguments| arguments.named_child(0));
        return Constructed::Bases(class.map(|class| text(class, source)));
    }
    dotted(object, source).map_or(Constructed::Nothing, Constructed::Unbound)
}

pub(super) fn arguments(call: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let Some(list) = call.child_by_field_name("arguments") else {
        return found;
    };
    if list.kind() == "generator_expression" {
        found.push(None);
        return found;
    }
    for argument in children(list) {
        match argument.kind() {
            "list_splat" => found.more_positional = true,
            "dictionary_splat" => found.more_named = true,
            "keyword_argument" => {
                let name = argument.child_by_field_name("name");
                found.push(name.map(|name| text(name, source)));
            }
            _ => found.push(None),
        }
    }
    found
}
