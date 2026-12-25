//! Go: 小文字の宣言は、同じパッケージ (同じフォルダで、パッケージ句が同じ) のファイルからだけ指せる。
//!
//! 根拠は言語仕様の Declarations and scope と Selectors。直下の宣言のスコープはパッケージ全体で、同じ
//! パッケージに同じ名前の直下の宣言は 2 つ置けない。小文字のフィールドとメソッドは、宣言したパッケージの
//! 外から選択できない。だから `x.apply` の `apply` は、同じパッケージで宣言したフィールドかメソッドを指す。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::{Node, Point};

use super::{
    Category, Declaration, Found, LocalTypes, Place, Read, Removal, Removals, Site, SourceFile,
    Tracked, children, compact, directory,
};
use crate::engine::go_scope::{GoFile, GoName, package_name};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 言語があらかじめ宣言している名前。パッケージの宣言を消すと、こちらを指すようになる
/// (`max` を自分で書いていたコードを Go 1.21 に上げた、など)。
const PREDECLARED: &[&str] = &[
    "any",
    "append",
    "bool",
    "byte",
    "cap",
    "clear",
    "close",
    "comparable",
    "complex",
    "complex128",
    "complex64",
    "copy",
    "delete",
    "error",
    "false",
    "float32",
    "float64",
    "imag",
    "int",
    "int16",
    "int32",
    "int64",
    "int8",
    "iota",
    "len",
    "make",
    "max",
    "min",
    "new",
    "nil",
    "panic",
    "print",
    "println",
    "real",
    "recover",
    "rune",
    "string",
    "true",
    "uint",
    "uint16",
    "uint32",
    "uint64",
    "uint8",
    "uintptr",
];

/// ファイル名の末尾で、ビルドの対象を絞る語 (`rates_linux_arm64.go`)。
const PLATFORMS: &[&str] = &[
    "aix",
    "android",
    "darwin",
    "dragonfly",
    "freebsd",
    "hurd",
    "illumos",
    "ios",
    "js",
    "linux",
    "nacl",
    "netbsd",
    "openbsd",
    "plan9",
    "solaris",
    "unix",
    "wasip1",
    "windows",
    "zos",
    "386",
    "amd64",
    "arm",
    "arm64",
    "loong64",
    "mips",
    "mips64",
    "mips64le",
    "mipsle",
    "ppc64",
    "ppc64le",
    "riscv64",
    "s390x",
    "wasm",
];

/// ファイルの属するパッケージ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Package {
    directory: String,
    name: String,
}

impl Package {
    pub(super) fn directory(&self) -> &str {
        &self.directory
    }

    pub(super) fn name(&self) -> String {
        self.name.clone()
    }
}

pub(super) fn package(path: &str, root: Node<'_>, source: &[u8]) -> Option<Package> {
    Some(Package {
        directory: directory(path).to_owned(),
        name: package_name(root, source)?,
    })
}

/// ビルドの条件で、コンパイルされないことのあるファイルか。
fn is_conditional(path: &str, root: Node<'_>, source: &[u8]) -> bool {
    let stem = path.rsplit('/').next().unwrap_or(path);
    let stem = stem.strip_suffix(".go").unwrap_or(stem);
    if stem
        .split('_')
        .skip(1)
        .any(|word| PLATFORMS.contains(&word))
    {
        return true;
    }
    let mut cursor = root.walk();
    root.children(&mut cursor)
        .take_while(|node| node.kind() == "comment")
        .filter_map(|comment| comment.utf8_text(source).ok())
        .any(|text| text.starts_with("//go:build") || text.starts_with("// +build"))
}

/// パッケージの直下の宣言と、型のメソッド。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    let mut found = Vec::new();
    let mut add =
        |name: Option<Node<'_>>, kind, owner: Option<String>, function: Option<Node<'_>>| {
            let Some(declaration) =
                name.and_then(|name| Declaration::new(name, source, LangId::Go, kind))
            else {
                return;
            };
            if matches!(declaration.name.as_str(), "init" | "main" | "_") {
                return;
            }
            let mut declaration = declaration.owned_by(owner);
            declaration.is_public = declaration
                .name
                .chars()
                .next()
                .is_some_and(char::is_uppercase);
            if let Some(function) = function {
                let contract = call_contract(function, source);
                declaration = declaration.with_contract(function, source, LangId::Go, contract);
            }
            found.push(declaration);
        };
    for item in children(root) {
        let name = item.child_by_field_name("name");
        match item.kind() {
            "function_declaration" => add(name, "function", None, Some(item)),
            "method_declaration" => {
                if let Some(owner) = receiver_type(item, source) {
                    add(name, "method", Some(owner), Some(item));
                }
            }
            "type_declaration" => {
                for spec in children(item) {
                    let name = spec.child_by_field_name("name");
                    add(name, "type", None, None);
                    let owner = name.and_then(|name| name.utf8_text(source).ok());
                    for method in members(spec, "interface_type", "method_elem") {
                        let name = method.child_by_field_name("name");
                        add(name, "method", owner.map(str::to_owned), None);
                    }
                }
            }
            "const_declaration" | "var_declaration" => {
                let kind = if item.kind() == "const_declaration" {
                    "constant"
                } else {
                    "variable"
                };
                for spec in value_specs(item) {
                    let mut cursor = spec.walk();
                    for name in spec.children_by_field_name("name", &mut cursor) {
                        add(Some(name), kind, None, None);
                    }
                }
            }
            _ => {}
        }
    }
    found
}

fn value_specs(declaration: Node<'_>) -> Vec<Node<'_>> {
    let mut specs = Vec::new();
    for child in children(declaration) {
        if child.kind() == "var_spec_list" {
            specs.extend(children(child));
        } else {
            specs.push(child);
        }
    }
    specs
}

/// 型の宣言 `spec` の中身が `container` なら、その直下の `kind` の節。
fn members<'tree>(spec: Node<'tree>, container: &str, kind: &str) -> Vec<Node<'tree>> {
    let Some(body) = spec
        .child_by_field_name("type")
        .filter(|body| body.kind() == container)
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for child in children(body) {
        if child.kind() == "field_declaration_list" {
            found.extend(children(child));
        } else {
            found.push(child);
        }
    }
    found.retain(|member| member.kind() == kind);
    found
}

fn receiver_type(method: Node<'_>, source: &[u8]) -> Option<String> {
    let receiver = children(method.child_by_field_name("receiver")?)
        .into_iter()
        .next()?;
    type_name(receiver.child_by_field_name("type")?, source)
}

/// ポインターと型引数を外した型の名前。名前の無い型は、綴りのまま返す。
fn type_name(ty: Node<'_>, source: &[u8]) -> Option<String> {
    let mut ty = ty;
    loop {
        ty = match ty.kind() {
            "pointer_type" | "parenthesized_type" => *children(ty).first()?,
            "generic_type" => ty.child_by_field_name("type")?,
            _ => return ty.utf8_text(source).ok().map(str::to_owned),
        };
    }
}

/// 引数と戻り値の型の並び。引数の名前は、呼び出し側に見えない。
fn call_contract(function: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut tokens = Vec::new();
    let text = |node: Node<'_>| compact(node, source);
    if let Some(parameters) = function.child_by_field_name("type_parameters") {
        tokens.push(text(parameters));
    }
    for field in ["parameters", "result"] {
        tokens.push(field.to_owned());
        let Some(list) = function.child_by_field_name(field) else {
            continue;
        };
        if list.kind() != "parameter_list" {
            tokens.push(text(list));
            continue;
        }
        for parameter in children(list) {
            let ty = parameter
                .child_by_field_name("type")
                .map_or(String::new(), text);
            let ty = if parameter.kind() == "variadic_parameter_declaration" {
                format!("...{ty}")
            } else {
                ty
            };
            let mut cursor = parameter.walk();
            let names = parameter
                .children_by_field_name("name", &mut cursor)
                .count();
            tokens.extend(std::iter::repeat_n(ty, names.max(1)));
        }
    }
    tokens
}

/// 参照のあるファイル。
pub(super) struct File {
    package: Option<Package>,
    is_conditional: bool,
    is_broken: bool,
    /// パッケージの直下で宣言した名前と、その種類。
    declared: Vec<(String, Declared)>,
    /// 型のメンバー (型, 名前)。
    members: Vec<(String, String)>,
    /// 埋め込みのある構造体とインターフェース。
    embedding: HashSet<String>,
    uses: Vec<Use>,
}

struct Use {
    name: String,
    site: Site,
    target: Target,
}

/// パッケージの直下の宣言の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Declared {
    category: Category,
    is_constant: bool,
}

enum Target {
    /// 裸の名前。`true` なら、呼び出している。
    Package(bool),
    /// 複合リテラルのキー。`true` なら、配列の添字か map のキー。
    Key(bool),
    /// `x.name` と、分かれば `x` の型の名前。
    Member(Option<String>),
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

pub(super) fn read(file: &SourceFile<'_, '_>, is_wanted: &dyn Fn(&str) -> bool) -> File {
    let &SourceFile {
        path, root, source, ..
    } = file;
    let mut found = File {
        package: package(path, root, source),
        is_conditional: is_conditional(path, root, source),
        is_broken: root.has_error(),
        declared: Vec::new(),
        members: Vec::new(),
        embedding: HashSet::new(),
        uses: Vec::new(),
    };
    let own = found.read_declarations(file, is_wanted);
    let scopes = GoFile::read(root, source, is_wanted);
    let mut reader = Reader {
        file,
        ancestors: Vec::new(),
        functions: HashMap::new(),
    };
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        if node.kind() == "import_declaration" {
            return ControlFlow::Continue(Walk::Skip);
        }
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "field_identifier"
        ) && is_wanted(file.text(node))
            && !own.contains(&node.start_position())
        {
            let target = match scopes.name_at(node.start_position()) {
                Some(GoName::Selected) => reader.member(node),
                Some(GoName::Key) => Some(Target::Key(reader.is_collection_key())),
                Some(GoName::Bare) => Some(Target::Package(reader.is_called(node))),
                Some(GoName::InterfaceMethod | GoName::Unrelated) => None,
                // 構文エラーのあるファイル。
                None => Some(match node.kind() {
                    "field_identifier" => Target::Member(None),
                    _ => Target::Package(reader.is_called(node)),
                }),
            };
            if let Some(target) = target {
                found.uses.push(Use {
                    name: file.text(node).to_owned(),
                    site: Site::of(node),
                    target,
                });
            }
        }
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

impl File {
    /// 探す名前の宣言を読み、宣言した名前の位置を返す。
    fn read_declarations(
        &mut self,
        file: &SourceFile<'_, '_>,
        is_wanted: &dyn Fn(&str) -> bool,
    ) -> HashSet<Point> {
        let mut own = HashSet::new();
        for declaration in declarations(file.root, file.source) {
            if is_wanted(&declaration.name) {
                own.insert(declaration.at);
                let declared = Declared {
                    category: declaration.category(),
                    is_constant: declaration.kind == "constant",
                };
                match declaration.owner {
                    Some(owner) => self.members.push((owner, declaration.name)),
                    None => self.declared.push((declaration.name, declared)),
                }
            }
        }
        for item in children(file.root) {
            if item.kind() != "type_declaration" {
                continue;
            }
            for spec in children(item) {
                let Some(owner) = spec.child_by_field_name("name").map(|name| file.text(name))
                else {
                    continue;
                };
                for field in members(spec, "struct_type", "field_declaration") {
                    let mut cursor = field.walk();
                    let mut names = field.children_by_field_name("name", &mut cursor).peekable();
                    if names.peek().is_none() {
                        // 埋め込んだ型の名前が、フィールドの名前になる。
                        self.embedding.insert(owner.to_owned());
                        let ty = field.child_by_field_name("type");
                        let name = ty.and_then(|ty| type_name(ty, file.source));
                        self.members
                            .extend(name.map(|name| (owner.to_owned(), name)));
                    }
                    for name in names.map(|name| file.text(name)) {
                        if is_wanted(name) {
                            self.members.push((owner.to_owned(), name.to_owned()));
                        }
                    }
                }
                if !members(spec, "interface_type", "type_elem").is_empty() {
                    self.embedding.insert(owner.to_owned());
                }
            }
        }
        own
    }
}

struct Reader<'a, 'tree> {
    file: &'a SourceFile<'a, 'tree>,
    ancestors: Vec<Node<'tree>>,
    /// 関数の節の番号から、その中の変数の型へ。
    functions: HashMap<usize, LocalTypes>,
}

impl<'tree> Reader<'_, 'tree> {
    /// `convert(1)` か `convert[int](1)` の `convert` か。
    fn is_called(&self, node: Node<'tree>) -> bool {
        let mut callee = node;
        for outer in self.ancestors.iter().rev() {
            match outer.kind() {
                "call_expression" => {
                    return outer.child_by_field_name("function") == Some(callee);
                }
                "generic_type" | "type_instantiation_expression" | "index_expression" => {
                    callee = *outer;
                }
                _ => return false,
            }
        }
        false
    }

    /// `x.name` の `name` の行き先。cgo の `C.name` は Go の宣言を指さない。
    fn member(&mut self, _: Node<'tree>) -> Option<Target> {
        let operand = self
            .ancestors
            .last()
            .filter(|parent| parent.kind() == "selector_expression")
            .and_then(|selector| selector.child_by_field_name("operand"));
        let Some(operand) = operand else {
            return Some(Target::Member(None));
        };
        if operand.kind() == "identifier" && self.file.text(operand) == "C" {
            return None;
        }
        Some(Target::Member(self.type_of(operand)))
    }

    /// 識別子が、`map[string]int{base: 1}` や `[…]int{base: 1}` の要素のキーか。
    fn is_collection_key(&self) -> bool {
        let literal = self
            .ancestors
            .iter()
            .rev()
            .find(|node| node.kind() == "composite_literal");
        let elements = self
            .ancestors
            .iter()
            .filter(|node| node.kind() == "literal_value")
            .count();
        let literals = self
            .ancestors
            .iter()
            .filter(|node| node.kind() == "composite_literal")
            .count();
        // `{ {base: 1} }` のように、内側の型を省いた要素は決めない。
        elements == literals
            && literal
                .and_then(|literal| literal.child_by_field_name("type"))
                .is_some_and(|ty| {
                    matches!(
                        ty.kind(),
                        "map_type" | "slice_type" | "array_type" | "implicit_length_array_type"
                    )
                })
    }

    fn type_of(&mut self, operand: Node<'tree>) -> Option<String> {
        let ty = value_type(operand, self.file.source);
        if ty.is_some() {
            return ty;
        }
        let name = variable(operand).map(|name| self.file.text(name))?;
        let function = self
            .ancestors
            .iter()
            .find(|node| matches!(node.kind(), "function_declaration" | "method_declaration"))
            .copied();
        if let Some(function) = function {
            let source = self.file.source;
            let types = self
                .functions
                .entry(function.id())
                .or_insert_with(|| local_types(function, source));
            if let Some(ty) = types.get(name) {
                return ty.cloned();
            }
        }
        // `rates.apply` と `(*rates).apply` はメソッド式。型でなければ、どの型の名前とも合わない。
        Some(name.to_owned())
    }
}

/// `x`・`(x)`・`&x`・`*x` の変数の名前。
fn variable(operand: Node<'_>) -> Option<Node<'_>> {
    let mut operand = operand;
    loop {
        operand = match operand.kind() {
            "identifier" => return Some(operand),
            "parenthesized_expression" => *children(operand).first()?,
            "unary_expression" => operand.child_by_field_name("operand")?,
            _ => return None,
        };
    }
}

/// 式の形だけで分かる型の名前。
fn value_type(value: Node<'_>, source: &[u8]) -> Option<String> {
    let mut value = value;
    loop {
        value = match value.kind() {
            "parenthesized_expression" => *children(value).first()?,
            "unary_expression" => value.child_by_field_name("operand")?,
            "composite_literal" | "type_assertion_expression" => {
                return type_name(value.child_by_field_name("type")?, source);
            }
            "call_expression" => {
                let function = value.child_by_field_name("function")?;
                if function.utf8_text(source).ok()? != "new" {
                    return None;
                }
                let arguments = value.child_by_field_name("arguments")?;
                return type_name(*children(arguments).first()?, source);
            }
            _ => return None,
        };
    }
}

/// 関数の中で宣言した変数の、名前と型。
fn local_types(function: Node<'_>, source: &[u8]) -> LocalTypes {
    let mut types = LocalTypes::default();
    let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default().to_owned();
    let _: ControlFlow<()> = walk_preorder(function, Children::Named, |node, _| {
        match node.kind() {
            "parameter_declaration" | "variadic_parameter_declaration" | "var_spec" => {
                let ty = node
                    .child_by_field_name("type")
                    .filter(|_| node.kind() != "variadic_parameter_declaration")
                    .and_then(|ty| type_name(ty, source));
                let values = node.child_by_field_name("value").map(children);
                let mut cursor = node.walk();
                let names: Vec<_> = node.children_by_field_name("name", &mut cursor).collect();
                for (index, name) in names.iter().enumerate() {
                    let value = values
                        .as_ref()
                        .filter(|values| values.len() == names.len())
                        .and_then(|values| value_type(values[index], source));
                    types.add(&text(*name), ty.clone().or(value));
                }
            }
            "short_var_declaration" | "range_clause" | "receive_statement" | "const_spec" => {
                let left = node.child_by_field_name("left").map(children);
                let right = node
                    .child_by_field_name("right")
                    .filter(|_| node.kind() == "short_var_declaration")
                    .map(children);
                let left = left.unwrap_or_default();
                for (index, name) in left.iter().enumerate() {
                    let value = right
                        .as_ref()
                        .filter(|right| right.len() == left.len())
                        .and_then(|right| value_type(right[index], source));
                    types.add(&text(*name), value);
                }
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    types.add(&text(name), None);
                }
            }
            "type_switch_statement" => {
                let names = node.child_by_field_name("alias").map(children);
                for name in names.unwrap_or_default() {
                    types.add(&text(name), None);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    types
}

/// パッケージに残った宣言。
#[derive(Default)]
struct Remaining<'a> {
    /// 直下の名前 → 種類と、いつもコンパイルされるファイルにあるか。
    declared: HashMap<&'a str, Vec<(Declared, bool)>>,
    /// 名前 → それを持つ型と、いつもコンパイルされるファイルにあるか。
    members: HashMap<&'a str, HashMap<&'a str, bool>>,
    embedding: HashSet<&'a str>,
}

pub(super) fn judge(removals: &Removals, files: &[Read<File>], found: &mut Found<'_>) {
    let mut packages: HashMap<(&str, &str), Remaining<'_>> = HashMap::new();
    for Read { content: file, .. } in files {
        let Some(package) = &file.package else {
            continue;
        };
        let key = (package.directory.as_str(), package.name.as_str());
        let remaining = packages.entry(key).or_default();
        let is_certain = !file.is_conditional;
        for (name, declared) in &file.declared {
            let known = remaining.declared.entry(name).or_default();
            known.push((*declared, is_certain));
        }
        for (owner, name) in &file.members {
            let owners = remaining.members.entry(name).or_default();
            *owners.entry(owner).or_default() |= is_certain;
        }
        remaining
            .embedding
            .extend(file.embedding.iter().map(String::as_str));
    }
    for Read {
        path,
        content: file,
        ..
    } in files
    {
        let Some(package) = &file.package else {
            continue;
        };
        let Some(remaining) = packages.get(&(package.directory.as_str(), package.name.as_str()))
        else {
            continue;
        };
        for one in &file.uses {
            for (index, removal) in removals.named(Tracked::Go, &one.name) {
                if !matches!(&removal.place, Place::Go(Some(place)) if place == package) {
                    continue;
                }
                if let Some(is_certain) = points_at(removal, &one.target, remaining) {
                    found.add(index, path, &one.site, is_certain && !file.is_broken);
                }
            }
        }
    }
}

/// `target` が消した宣言を指すか。指さなければ `None`、指すと言い切れるなら `Some(true)`。
fn points_at(removal: &Removal, target: &Target, remaining: &Remaining<'_>) -> Option<bool> {
    let declaration = &removal.declaration;
    let name = declaration.name.as_str();
    let members = remaining.members.get(name);
    let Some(owner) = &declaration.owner else {
        // 直下の宣言。同じ名前の宣言が別のファイルにあれば、そちらを指す。
        let category = declaration.category();
        let declared = remaining.declared.get(name).map_or(&[][..], Vec::as_slice);
        if declared
            .iter()
            .any(|(other, is_certain)| *is_certain && other.category == category)
        {
            return None;
        }
        let mut is_certain = declared.is_empty() && !PREDECLARED.contains(&name);
        let is_replaced =
            !declared.is_empty() && declared.iter().all(|(other, _)| other.category != category);
        if matches!(target, Target::Package(true)) && is_replaced {
            // 種類の違う宣言に変わった名前。関数なら新しい宣言を呼び、定数なら呼べない。
            if declared
                .iter()
                .any(|(other, _)| other.category == Category::Callable)
            {
                return None;
            }
            is_certain = category == Category::Callable
                && declared.iter().all(|(other, _)| other.is_constant);
        }
        return match target {
            Target::Package(_) => Some(is_certain),
            // 関数の値はキーになれず、構造体のリテラルのキーはフィールドの名前。
            Target::Key(_) if category == Category::Callable => None,
            Target::Key(is_collection) => {
                (*is_collection || members.is_none()).then_some(is_certain)
            }
            Target::Member(_) => None,
        };
    };
    let Target::Member(receiver) = target else {
        return None;
    };
    let Some(members) = members else {
        // 同じ名前のメンバーがパッケージに無いので、どの型の値でも消したメンバーを指していた。
        return Some(true);
    };
    match members.get(owner.as_str()) {
        Some(true) => return None,
        Some(false) => return Some(false),
        None => {}
    }
    match receiver.as_deref() {
        // 埋め込んだ型の同じ名前のメンバーが、代わりに選ばれうる。
        Some(ty) if ty == owner => Some(!remaining.embedding.contains(ty)),
        Some(ty) if members.contains_key(ty) => None,
        _ => Some(false),
    }
}
