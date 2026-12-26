//! Python: モジュールの直下の名前は、`from rates import _convert` か `rates._convert` で指す。
//!
//! 先頭の `_` は、名前を書いた import を妨げない。import の先が変えたファイルかは、経路の末尾で確かめる。
//! メソッドと属性は、`self`・`super()`・`_Loader()` の値のように、受け手のクラスが分かるときだけ決める。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;

use tree_sitter::Node;

use super::{
    Category, Declaration, Found, Inheritance, Kinship, LocalTypes, Read, Removals, SeenNames,
    Side, Site, SourceFile, Tracked, Versions, children, directory,
};
use crate::engine::impact::python_module_names::{assigned_names, bound_names, visit_statements};
use crate::engine::parser;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// モジュールの直下で宣言する名前と、クラスのメソッドと属性。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    let mut found = Vec::new();
    let mut attributes = Vec::new();
    let mut add = |name: Option<Node<'_>>, kind, owner: Option<String>, node: Node<'_>| {
        let declaration =
            name.and_then(|name| Declaration::new(name, source, LangId::Python, kind));
        // `__version__` や `__init__` のような特別な名前と、クラスの外から見えない `__x`。
        if let Some(declaration) = declaration
            && !declaration.name.starts_with("__")
        {
            found.push(declaration.owned_by(owner).within(node));
        }
    };
    visit_statements(root, |statement| {
        let name = statement.child_by_field_name("name");
        match statement.kind() {
            "function_definition" => add(name, "function", None, statement),
            "class_definition" => {
                add(name, "class", None, statement);
                let owner = name.and_then(|name| name.utf8_text(source).ok());
                if let (Some(owner), Some(body)) = (owner, statement.child_by_field_name("body")) {
                    visit_statements(body, |member| {
                        if member.kind() == "function_definition" {
                            let name = member.child_by_field_name("name");
                            add(name, "function", Some(owner.to_owned()), member);
                        }
                    });
                    attributes.extend(
                        self::attributes(body, source)
                            .into_iter()
                            .map(|(name, member)| (name, owner.to_owned(), member)),
                    );
                }
            }
            "expression_statement" => {
                for name in assigned_names(statement) {
                    add(Some(name), "variable", None, statement);
                }
            }
            _ => {}
        }
    });
    let mut seen = HashSet::new();
    for (name, owner, node) in attributes {
        let declared = Declaration::new(name, source, LangId::Python, "field");
        if let Some(declared) = declared.filter(|one| !one.name.starts_with("__"))
            && seen.insert((owner.clone(), declared.name.clone()))
        {
            found.push(declared.owned_by(Some(owner)).within(node));
        }
    }
    found
}

/// クラスの本体 `body` で値を入れる属性の、名前と文。`self` に入れるものも含む。
fn attributes<'tree>(body: Node<'tree>, source: &[u8]) -> Vec<(Node<'tree>, Node<'tree>)> {
    let mut found = Vec::new();
    // 書いていない属性も返すクラスでは、消えたか分からない。
    let mut is_open = false;
    visit_statements(body, |member| match member.kind() {
        "expression_statement" => {
            let names = assigned_names(member).into_iter();
            found.extend(names.map(|name| (name, member)));
        }
        "function_definition" => {
            let name = member.child_by_field_name("name");
            let name = name.and_then(|name| name.utf8_text(source).ok());
            is_open |= matches!(name, Some("__getattr__" | "__getattribute__"));
            found.extend(own_attributes(member, source));
        }
        _ => {}
    });
    if is_open {
        found.clear();
    }
    found
}

/// メソッドの中で `self.name = …` と値を入れる名前。
fn own_attributes<'tree>(method: Node<'tree>, source: &[u8]) -> Vec<(Node<'tree>, Node<'tree>)> {
    let mut found = Vec::new();
    let _: ControlFlow<()> = walk_preorder(method, Children::Named, |node, _| {
        if !matches!(node.kind(), "assignment" | "augmented_assignment") {
            return ControlFlow::Continue(Walk::Descend);
        }
        let mut targets: Vec<Node<'tree>> = node.child_by_field_name("left").into_iter().collect();
        while let Some(target) = targets.pop() {
            match target.kind() {
                "attribute" => {
                    let object = target.child_by_field_name("object");
                    let is_own = object.is_some_and(|object| {
                        matches!(object.utf8_text(source), Ok("cls" | "self"))
                    });
                    let name = target.child_by_field_name("attribute");
                    found.extend(name.filter(|_| is_own).map(|name| (name, node)));
                }
                "list_pattern" | "pattern_list" | "tuple_pattern" => {
                    targets.extend(children(target));
                }
                _ => {}
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

/// 参照のあるファイル。
pub(super) struct File {
    is_broken: bool,
    /// モジュールの直下で束縛する、探す名前。
    bound: HashSet<String>,
    /// クラスのメソッドか、代入した属性 (クラス, 名前)。
    members: Vec<(Option<String>, String)>,
    /// クラスと、その継承元。
    parents: Vec<(String, Option<String>)>,
    uses: Vec<Use>,
}

struct Use {
    name: String,
    site: Site,
    target: Target,
    is_certain: bool,
    /// `rate.percent = 1` のように、外から値を入れるところ。
    is_write: bool,
}

enum Target {
    /// `from module import name` で取り込んだ名前。
    Imported(String),
    /// `rates.name`。`rates` が指しうるモジュール。
    Attribute(Vec<String>),
    /// 値の属性と、分かれば値のクラス。
    Member(Option<String>),
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

/// import で束縛した名前の出所。
struct Origin {
    /// 元のモジュール。`import a.b as x` は `a.b`、`from a import b` は `a`。
    module: String,
    /// `from` で取り込んだ、元の名前。
    member: Option<String>,
    /// 無くてもよい import (`try` の中と、型の検査だけのもの)。
    is_optional: bool,
}

pub(super) fn read(
    file: &SourceFile<'_, '_>,
    is_wanted: &dyn Fn(&str) -> bool,
    seen: &SeenNames,
) -> File {
    let &SourceFile { root, source, .. } = file;
    let mut found = File {
        is_broken: root.has_error(),
        bound: bound_names(root, source)
            .names
            .into_keys()
            .filter(|name| is_wanted(name))
            .collect(),
        members: Vec::new(),
        parents: Vec::new(),
        uses: Vec::new(),
    };
    let mut reader = Reader {
        file,
        ancestors: Vec::new(),
        origins: HashMap::new(),
        functions: HashMap::new(),
    };
    reader.read_imports();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        if node.kind() == "class_definition" {
            reader.read_class(node, is_wanted, &mut found);
        }
        if node.kind() == "identifier" && is_wanted(file.text(node)) {
            let name = file.text(node).to_owned();
            let is_write = reader.is_assigned_attribute(node);
            if is_write {
                let owner = reader
                    .enclosing_class()
                    .filter(|_| reader.is_own_attribute());
                let is_own = owner.is_some();
                found.members.push((owner, name.clone()));
                if is_own {
                    reader.ancestors.push(node);
                    return ControlFlow::Continue(Walk::Descend);
                }
            }
            if !seen.bound.contains(&node.start_position())
                && let Some((target, is_certain)) = reader.target(node)
            {
                found.uses.push(Use {
                    name,
                    site: Site::of(node),
                    target,
                    is_certain,
                    is_write,
                });
            }
        }
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

struct Reader<'a, 'tree> {
    file: &'a SourceFile<'a, 'tree>,
    ancestors: Vec<Node<'tree>>,
    /// import で束縛した名前から、出所へ。
    origins: HashMap<String, Vec<Origin>>,
    /// 関数かファイルの節の番号から、その中の変数のクラスへ。
    functions: HashMap<usize, LocalTypes>,
}

impl<'tree> Reader<'_, 'tree> {
    fn read_imports(&mut self) {
        let file = self.file;
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            if matches!(node.kind(), "import_statement" | "import_from_statement") {
                let is_optional = is_optional(&ancestors, file);
                let module = node.child_by_field_name("module_name");
                let mut cursor = node.walk();
                for item in node.children_by_field_name("name", &mut cursor) {
                    let alias = item.child_by_field_name("alias");
                    let name = file.text(item.child_by_field_name("name").unwrap_or(item));
                    let local = match alias {
                        Some(alias) => file.text(alias),
                        None => name.split('.').next().unwrap_or(name),
                    };
                    let origin = match module {
                        Some(module) => Origin {
                            module: file.text(module).to_owned(),
                            member: Some(name.to_owned()),
                            is_optional,
                        },
                        None => Origin {
                            module: if alias.is_some() { name } else { local }.to_owned(),
                            member: None,
                            is_optional,
                        },
                    };
                    self.origins
                        .entry(local.to_owned())
                        .or_default()
                        .push(origin);
                }
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
    }

    fn read_class(&self, class: Node<'tree>, is_wanted: &dyn Fn(&str) -> bool, found: &mut File) {
        let Some(name) = class.child_by_field_name("name") else {
            return;
        };
        let owner = self.file.text(name).to_owned();
        found.parents.push((owner.clone(), None));
        let parents = class.child_by_field_name("superclasses").map(children);
        for parent in parents.unwrap_or_default() {
            let parent = match parent.kind() {
                "identifier" => parent,
                "attribute" => match parent.child_by_field_name("attribute") {
                    Some(name) => name,
                    None => continue,
                },
                _ => continue,
            };
            let parent = self.file.text(parent).to_owned();
            found.parents.push((owner.clone(), Some(parent)));
        }
        if let Some(body) = class.child_by_field_name("body") {
            visit_statements(body, |member| {
                let names = match member.kind() {
                    "function_definition" => {
                        member.child_by_field_name("name").into_iter().collect()
                    }
                    "expression_statement" => assigned_names(member),
                    _ => Vec::new(),
                };
                for name in names.into_iter().map(|name| self.file.text(name)) {
                    if is_wanted(name) {
                        found.members.push((Some(owner.clone()), name.to_owned()));
                    }
                }
            });
        }
    }

    /// いま見ている名前が、`self` の属性か。
    fn is_own_attribute(&self) -> bool {
        let object = self
            .ancestors
            .last()
            .and_then(|attribute| attribute.child_by_field_name("object"));
        object.is_some_and(|object| matches!(self.file.text(object), "cls" | "self"))
    }

    /// `self._load = …` の `_load`。
    fn is_assigned_attribute(&self, node: Node<'tree>) -> bool {
        let mut outer = self.ancestors.iter().rev();
        let Some(attribute) = outer.next().filter(|parent| {
            parent.kind() == "attribute" && parent.child_by_field_name("attribute") == Some(node)
        }) else {
            return false;
        };
        outer.next().is_some_and(|assignment| {
            assignment.kind() == "assignment"
                && assignment.child_by_field_name("left") == Some(*attribute)
        })
    }

    fn target(&mut self, node: Node<'tree>) -> Option<(Target, bool)> {
        let parent = *self.ancestors.last()?;
        let is_field = |field: &str| parent.child_by_field_name(field) == Some(node);
        match parent.kind() {
            "attribute" if is_field("attribute") => {
                return Some(self.attribute(parent.child_by_field_name("object")?));
            }
            "dotted_name" => {
                let statement = self
                    .ancestors
                    .iter()
                    .rev()
                    .find(|node| node.kind() == "import_from_statement")?;
                let module = statement.child_by_field_name("module_name")?;
                if module.start_byte() <= node.start_byte() && node.end_byte() <= module.end_byte()
                {
                    return None;
                }
                let is_optional = is_optional(&self.ancestors, self.file);
                let module = self.file.text(module).to_owned();
                return Some((Target::Imported(module), !is_optional));
            }
            "aliased_import" | "keyword_argument" | "global_statement" | "nonlocal_statement"
                if parent.kind() != "keyword_argument" || is_field("name") =>
            {
                return None;
            }
            "function_definition" | "class_definition" if is_field("name") => return None,
            "assignment" | "augmented_assignment" if is_field("left") => return None,
            _ => {}
        }
        // `from rates import _convert` で取り込んだ名前。
        let name = self.file.text(node);
        let origins = self.origins.get(name)?;
        let imports = |origin: &&Origin| origin.member.as_deref() == Some(name);
        let origin = origins.iter().find(imports)?;
        let is_only = origins.len() == 1 && !origin.is_optional;
        Some((Target::Imported(origin.module.clone()), is_only))
    }

    /// `object.name` の行き先。
    fn attribute(&mut self, object: Node<'tree>) -> (Target, bool) {
        let mut parts = Vec::new();
        let mut current = object;
        while current.kind() == "attribute" {
            let (Some(name), Some(inner)) = (
                current.child_by_field_name("attribute"),
                current.child_by_field_name("object"),
            ) else {
                break;
            };
            parts.push(self.file.text(name).to_owned());
            current = inner;
        }
        parts.reverse();
        if current.kind() == "identifier"
            && let Some(origins) = self.origins.get(self.file.text(current))
        {
            let modules = origins.iter().map(|origin| {
                let separator = if origin.module.ends_with('.') {
                    ""
                } else {
                    "."
                };
                let mut module = origin.module.clone();
                for part in origin.member.iter().chain(&parts) {
                    module = if module.ends_with('.') {
                        format!("{module}{part}")
                    } else {
                        format!("{module}{separator}{part}")
                    };
                }
                module
            });
            let modules = modules.collect();
            // 取り込んだクラスから、メソッドを直に指す形もある。
            let class = origins
                .iter()
                .find_map(|origin| origin.member.clone())
                .filter(|_| parts.is_empty());
            return match class {
                Some(class)
                    if class
                        .trim_start_matches('_')
                        .starts_with(char::is_uppercase) =>
                {
                    (Target::Member(Some(class)), true)
                }
                _ => (Target::Attribute(modules), true),
            };
        }
        (Target::Member(self.class_of(object)), true)
    }

    fn enclosing_class(&self) -> Option<String> {
        let class = self
            .ancestors
            .iter()
            .rev()
            .find(|node| node.kind() == "class_definition")?;
        let name = class.child_by_field_name("name")?;
        Some(self.file.text(name).to_owned())
    }

    fn class_of(&mut self, value: Node<'tree>) -> Option<String> {
        let source = self.file.source;
        if value.kind() == "identifier" {
            let name = self.file.text(value);
            if matches!(name, "self" | "cls") {
                return self.enclosing_class();
            }
            let mut outers = self.ancestors.iter();
            let function = outers.find(|node| node.kind() == "function_definition");
            for scope in function.into_iter().chain([&self.file.root]) {
                let types = self
                    .functions
                    .entry(scope.id())
                    .or_insert_with(|| local_types(*scope, source));
                if let Some(ty) = types.get(name) {
                    return ty.cloned();
                }
            }
            return None;
        }
        let class = constructed(value, source)?;
        if class == "super" {
            self.enclosing_class()
        } else {
            Some(class)
        }
    }
}

/// 例外を受け取る `try` か、型の検査だけの `if` の中か。
fn is_optional(ancestors: &[Node<'_>], file: &SourceFile<'_, '_>) -> bool {
    ancestors.iter().any(|node| match node.kind() {
        "try_statement" => true,
        "if_statement" => node
            .child_by_field_name("condition")
            .is_some_and(|condition| file.text(condition).contains("TYPE_CHECKING")),
        _ => false,
    })
}

/// `_Loader(1)` の `_Loader`。
fn constructed(value: Node<'_>, source: &[u8]) -> Option<String> {
    let function = value
        .child_by_field_name("function")
        .filter(|_| value.kind() == "call")?;
    let name = match function.kind() {
        "identifier" => function,
        "attribute" => function.child_by_field_name("attribute")?,
        _ => return None,
    };
    let name = name.utf8_text(source).ok()?;
    let is_class = name.trim_start_matches('_').starts_with(char::is_uppercase);
    (is_class || name == "super").then(|| name.to_owned())
}

/// 関数の中か、モジュールの直下で宣言した変数の、名前とクラス。
fn local_types(scope: Node<'_>, source: &[u8]) -> LocalTypes {
    let mut types = LocalTypes::default();
    let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default();
    let class_name = |ty: Node<'_>| {
        let name = text(ty).trim_matches(['"', '\'']);
        let name = name.rsplit('.').next().unwrap_or(name);
        name.chars()
            .all(|c| c.is_alphanumeric() || c == '_')
            .then(|| name.to_owned())
    };
    let is_module = scope.kind() == "module";
    let _: ControlFlow<()> = walk_preorder(scope, Children::Named, |node, _| {
        if is_module && matches!(node.kind(), "class_definition" | "function_definition") {
            return ControlFlow::Continue(Walk::Skip);
        }
        match node.kind() {
            "typed_parameter" | "typed_default_parameter" => {
                let name = node
                    .child_by_field_name("name")
                    .or_else(|| children(node).first().copied());
                let ty = node.child_by_field_name("type").and_then(class_name);
                if let Some(name) = name {
                    types.add(text(name), ty);
                }
            }
            "assignment" => {
                let ty = node.child_by_field_name("type").and_then(class_name);
                let value = node.child_by_field_name("right");
                let value = value.and_then(|value| constructed(value, source));
                if let Some(name) = node
                    .child_by_field_name("left")
                    .filter(|left| left.kind() == "identifier")
                {
                    types.add(text(name), ty.or(value));
                }
            }
            "for_statement" | "for_in_clause" => {
                if let Some(name) = node.child_by_field_name("left") {
                    types.add(text(name), None);
                }
            }
            "as_pattern_target" => types.add(text(node), None),
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    types
}

/// `module` を `importer` から取り込むと `file` を読むか。読まないと分かれば `None`、探す場所から
/// 読むと言い切れるなら `Some(true)`。
fn reads(importer: &str, module: &str, file: &str) -> Option<bool> {
    let name = module.trim_start_matches('.');
    let dots = module.len() - name.len();
    let inner = name.replace('.', "/");
    let candidates = |base: &str| {
        let module = match (base.is_empty(), inner.is_empty()) {
            (_, true) => base.to_owned(),
            (true, false) => inner.clone(),
            (false, false) => format!("{base}/{inner}"),
        };
        let package = if module.is_empty() {
            "__init__.py".to_owned()
        } else {
            format!("{module}/__init__.py")
        };
        // Windows では、`.pyw` のファイルも import できる。
        [format!("{module}.py"), format!("{module}.pyw"), package]
    };
    if dots > 0 {
        let folder = Path::new(directory(importer)).ancestors().nth(dots - 1)?;
        return candidates(folder.to_str()?)
            .iter()
            .any(|candidate| candidate == file)
            .then_some(true);
    }
    if inner.is_empty() {
        return None;
    }
    if !candidates("")
        .iter()
        .any(|candidate| Path::new(file).ends_with(candidate))
    {
        return None;
    }
    let mut bases = vec!["", "src"];
    let mut folder = directory(importer);
    while !folder.is_empty() {
        bases.push(folder);
        folder = directory(folder);
    }
    Some(
        bases
            .iter()
            .any(|base| candidates(base).iter().any(|candidate| candidate == file)),
    )
}

/// 変えたモジュールが、変更後も名前を渡しうるか。
struct Provided {
    /// 束縛が残っている。
    is_kept: bool,
    /// 見えない所から渡されうる。
    may_be_kept: bool,
}

fn provided(old_path: &str, name: &str, versions: &Versions<'_>) -> Provided {
    // `rates.py` を `rates/__init__.py` に変えても、同じモジュールのままになる。
    let other = match old_path.strip_suffix("/__init__.py") {
        Some(package) => format!("{package}.py"),
        None => format!("{}/__init__.py", old_path.trim_end_matches(".py")),
    };
    let mut result = Provided {
        is_kept: false,
        may_be_kept: false,
    };
    for path in [old_path, &other] {
        let Some(source) = versions.read(Side::New, path) else {
            continue;
        };
        let Ok(tree) = parser::parse_source(&source, LangId::Python) else {
            continue;
        };
        let bound = bound_names(tree.root_node(), &source);
        result.is_kept |= bound.names.contains_key(name);
        result.may_be_kept |= bound.is_open || !bound.wildcards.is_empty();
    }
    result
}

pub(super) fn judge(
    removals: &Removals,
    files: &[Read<File>],
    versions: &Versions<'_>,
    found: &mut Found<'_>,
) {
    let mut provisions = HashMap::new();
    let mut classes = Inheritance::default();
    let mut members: HashMap<&str, BTreeSet<Option<&str>>> = HashMap::new();
    for file in files {
        for (class, parent) in &file.content.parents {
            classes.add(class, parent.as_deref());
        }
        for (class, name) in &file.content.members {
            members.entry(name).or_default().insert(class.as_deref());
        }
    }
    for file in files {
        let path = file.path.as_str();
        for one in &file.content.uses {
            for (index, removal) in removals.named(Tracked::Python, &one.name) {
                let is_attribute = removal.declaration.category() == Category::Value
                    && removal.declaration.owner.is_some();
                // 外から値を入れて、消したメソッドの代わりを作るところ。
                if one.is_write && !is_attribute {
                    continue;
                }
                let certainty = match (&removal.declaration.owner, &one.target) {
                    (None, Target::Imported(module)) => Some((std::slice::from_ref(module), path)),
                    (None, Target::Attribute(modules)) => Some((modules.as_slice(), path)),
                    _ => None,
                }
                .map(|(modules, importer)| {
                    let read = modules
                        .iter()
                        .filter_map(|module| reads(importer, module, &removal.old_path))
                        .max()?;
                    let provided = provisions
                        .entry(index)
                        .or_insert_with(|| provided(&removal.old_path, &one.name, versions));
                    // 経路の合う別のファイルに、同じ名前がある。
                    let has_rival = files.iter().any(|other| {
                        other.path != importer
                            && other.path != removal.old_path
                            && other.content.bound.contains(&one.name)
                            && modules
                                .iter()
                                .any(|module| reads(importer, module, &other.path).is_some())
                    });
                    (!provided.is_kept).then_some(read && !has_rival && !provided.may_be_kept)
                });
                // `_` で始まる名前は重なりにくいので、受け手のクラスが分からなくても、低い確信度で出す。
                let is_suspected = |owner: &str| {
                    (one.name.starts_with('_') || file.mentions(owner)).then_some(false)
                };
                let certainty = match (&removal.declaration.owner, &one.target) {
                    (Some(owner), Target::Member(Some(class))) => {
                        let ancestors = classes.ancestors(class);
                        let holders = members.get(one.name.as_str());
                        // メソッドは、外から入れた値に差し替わることがある。
                        let is_kept = holders.into_iter().flatten().any(|holder| {
                            holder.map_or(!is_attribute, |holder| ancestors.contains(holder))
                        });
                        match classes.kinship(class, owner) {
                            // 自分か上位のクラスが、同じ名前の属性を持つ。
                            Kinship::Related if is_attribute && is_kept => None,
                            Kinship::Related => Some(!is_kept),
                            Kinship::Unknown if !is_kept => is_suspected(owner),
                            Kinship::Unknown | Kinship::Unrelated => None,
                        }
                    }
                    (Some(owner), Target::Member(None)) => is_suspected(owner),
                    _ => certainty.flatten(),
                };
                if let Some(is_certain) = certainty {
                    let is_certain = is_certain && one.is_certain && !file.content.is_broken;
                    found.add(index, path, &one.site, is_certain);
                }
            }
        }
    }
}
