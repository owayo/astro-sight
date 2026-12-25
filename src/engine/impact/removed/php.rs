//! PHP: `protected` のメソッドは継承したクラスから、トレイトのメソッドは使う側のクラスから呼べる。
//!
//! どちらも `$this->load()`・`self::load()`・`parent::load()` のように、クラスの中からだけ呼ぶ。囲む
//! クラスの継承元とトレイトを辿って、消したメソッドの持ち主に着くかを見る。

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{
    Declaration, Found, Inheritance, Kinship, LocalTypes, Read, Removals, Site, SourceFile,
    Tracked, children, compact,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

const CLASSES: &[&str] = &[
    "anonymous_class",
    "class_declaration",
    "enum_declaration",
    "interface_declaration",
    "trait_declaration",
];

/// 名前空間を除いた、クラスの名前。クラスとメソッドの名前は、大文字と小文字を区別しない。
fn class_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?;
    let name = text.rsplit('\\').next().unwrap_or(text);
    Some(name.trim_start_matches('?').to_ascii_lowercase())
}

/// ファイルの名前空間。いくつかあれば、つなげて 1 つの名前とする。
pub(super) fn namespace(root: Node<'_>, source: &[u8]) -> String {
    let names: Vec<String> = children(root)
        .into_iter()
        .filter(|node| node.kind() == "namespace_definition")
        .filter_map(|node| node.child_by_field_name("name"))
        .map(|name| compact(name, source).to_ascii_lowercase())
        .collect();
    names.join(" ")
}

/// 別のファイルから見える、クラスのメソッド。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    let mut found = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if matches!(node.kind(), "function_definition" | "method_declaration") {
            return ControlFlow::Continue(Walk::Skip);
        }
        let is_trait = node.kind() == "trait_declaration";
        if CLASSES.contains(&node.kind())
            && let Some(owner) = node.child_by_field_name("name")
            && let Some(body) = node.child_by_field_name("body")
        {
            let owner = owner.utf8_text(source).ok().map(str::to_owned);
            for method in children(body) {
                if method.kind() != "method_declaration" {
                    continue;
                }
                let is_private = children(method).iter().any(|child| {
                    child.kind() == "visibility_modifier"
                        && child
                            .utf8_text(source)
                            .is_ok_and(|text| text.eq_ignore_ascii_case("private"))
                });
                let declaration = method
                    .child_by_field_name("name")
                    .and_then(|name| Declaration::new(name, source, LangId::Php, "method"));
                // `__construct` や `__get` は、処理系が呼ぶ。
                if let Some(declaration) = declaration
                    && !declaration.name.starts_with("__")
                    && (is_trait || !is_private)
                {
                    let contract = call_contract(method, source);
                    let declaration = declaration.owned_by(owner.clone()).within(method);
                    found.push(declaration.with_contract(method, source, LangId::Php, contract));
                }
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

/// 引数と戻り値。名前付きの引数があるので、引数の名前も契約に含める。
fn call_contract(method: Node<'_>, source: &[u8]) -> Vec<String> {
    let parameters = method.child_by_field_name("parameters").map(children);
    let mut tokens: Vec<_> = parameters
        .unwrap_or_default()
        .into_iter()
        .map(|parameter| compact(parameter, source))
        .collect();
    tokens.push(")".to_owned());
    let result = method.child_by_field_name("return_type");
    tokens.extend(result.map(|ty| compact(ty, source)));
    tokens
}

/// 参照のあるファイル。
pub(super) struct File {
    is_broken: bool,
    /// クラスのメソッド (クラス, 名前)。
    members: Vec<(String, String)>,
    /// クラスと、その継承元・インターフェース・使うトレイト。
    parents: Vec<(String, Option<String>)>,
    uses: Vec<Use>,
}

struct Use {
    name: String,
    site: Site,
    /// 受け手のクラス。
    receiver: Option<String>,
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

pub(super) fn read(file: &SourceFile<'_, '_>, is_wanted: &dyn Fn(&str) -> bool) -> File {
    let root = file.root;
    let mut found = File {
        is_broken: root.has_error(),
        members: Vec::new(),
        parents: Vec::new(),
        uses: Vec::new(),
    };
    let mut reader = Reader {
        file,
        ancestors: Vec::new(),
        functions: HashMap::new(),
        properties: HashMap::new(),
    };
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        if CLASSES.contains(&node.kind()) {
            reader.read_class(node, is_wanted, &mut found);
        }
        if matches!(
            node.kind(),
            "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression"
        ) && let Some(name) = node.child_by_field_name("name")
            && is_wanted(file.text(name))
        {
            let receiver = node
                .child_by_field_name("object")
                .or_else(|| node.child_by_field_name("scope"));
            found.uses.push(Use {
                name: file.text(name).to_owned(),
                site: Site::of(name),
                receiver: receiver.and_then(|receiver| reader.class_of(receiver)),
            });
        }
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

struct Reader<'a, 'tree> {
    file: &'a SourceFile<'a, 'tree>,
    ancestors: Vec<Node<'tree>>,
    /// 関数の節の番号から、その中の変数のクラスへ。
    functions: HashMap<usize, LocalTypes>,
    /// クラスのプロパティのクラス。
    properties: HashMap<String, LocalTypes>,
}

/// クラスの名前。名前の無いクラスは、位置で区別する。
fn declared_name(class: Node<'_>, source: &[u8]) -> Option<String> {
    match class.child_by_field_name("name") {
        Some(name) => class_name(name, source),
        None => Some(format!("class@{}", class.start_byte())),
    }
}

impl<'tree> Reader<'_, 'tree> {
    fn read_class(
        &mut self,
        class: Node<'tree>,
        is_wanted: &dyn Fn(&str) -> bool,
        found: &mut File,
    ) {
        let source = self.file.source;
        let Some(owner) = declared_name(class, source) else {
            return;
        };
        found.parents.push((owner.clone(), None));
        let mut add_parents = |list: Node<'_>| {
            for parent in children(list) {
                if matches!(parent.kind(), "name" | "qualified_name") {
                    let parent = class_name(parent, source);
                    found.parents.push((owner.clone(), parent));
                }
            }
        };
        for clause in children(class) {
            if matches!(clause.kind(), "base_clause" | "class_interface_clause") {
                add_parents(clause);
            }
        }
        let body = class.child_by_field_name("body").map(children);
        let body = body.unwrap_or_default();
        for member in &body {
            if member.kind() == "use_declaration" {
                add_parents(*member);
            }
        }
        let properties = self.properties.entry(owner.clone()).or_default();
        for member in body {
            match member.kind() {
                "method_declaration" => {
                    let name = member.child_by_field_name("name");
                    let name = name.map(|name| self.file.text(name));
                    if let Some(name) = name.filter(|name| is_wanted(name)) {
                        found
                            .members
                            .push((owner.clone(), name.to_ascii_lowercase()));
                    }
                    let parameters = member.child_by_field_name("parameters").map(children);
                    for parameter in parameters.unwrap_or_default() {
                        if parameter.kind() == "property_promotion_parameter" {
                            add_variable(parameter, source, properties);
                        }
                    }
                }
                "property_declaration" => {
                    let ty = member.child_by_field_name("type");
                    let ty = ty.and_then(|ty| type_name(ty, source));
                    for element in children(member) {
                        if let Some(name) = element.child_by_field_name("name") {
                            let name = name.utf8_text(source).unwrap_or_default();
                            properties.add(name.trim_start_matches('$'), ty.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn enclosing_class(&self) -> Option<String> {
        let class = self
            .ancestors
            .iter()
            .rev()
            .find(|node| CLASSES.contains(&node.kind()))?;
        declared_name(*class, self.file.source)
    }

    fn class_of(&mut self, value: Node<'tree>) -> Option<String> {
        let source = self.file.source;
        match value.kind() {
            "relative_scope" => {
                let class = self.enclosing_class()?;
                // `parent` は、囲むクラスの継承元。
                if self.file.text(value).eq_ignore_ascii_case("parent") {
                    Some(format!("{class}::parent"))
                } else {
                    Some(class)
                }
            }
            "name" | "qualified_name" => class_name(value, source),
            "variable_name" => {
                let name = self.file.text(value).trim_start_matches('$');
                if name == "this" {
                    return self.enclosing_class();
                }
                let function = *self.ancestors.iter().rev().find(|node| {
                    matches!(node.kind(), "function_definition" | "method_declaration")
                })?;
                let types = self
                    .functions
                    .entry(function.id())
                    .or_insert_with(|| local_types(function, source));
                types.get(name).flatten().cloned()
            }
            "member_access_expression" | "nullsafe_member_access_expression" => {
                let object = value.child_by_field_name("object")?;
                if self.file.text(object) != "$this" {
                    return None;
                }
                let class = self.enclosing_class()?;
                let name = self.file.text(value.child_by_field_name("name")?);
                let types = self.properties.get(&class)?;
                types.get(name).flatten().cloned()
            }
            "parenthesized_expression" => constructed(*children(value).first()?, source),
            _ => constructed(value, source),
        }
    }
}

/// 省略できる印を外した型の名前。いくつかの型を並べた型は `None`。
fn type_name(ty: Node<'_>, source: &[u8]) -> Option<String> {
    let names: Vec<_> = match ty.kind() {
        "union_type" => children(ty)
            .into_iter()
            .filter(|part| part.kind() != "primitive_type")
            .collect(),
        "optional_type" => children(ty),
        _ => vec![ty],
    };
    match names[..] {
        [name] => class_name(name, source),
        _ => None,
    }
}

/// `new Rates(1)` の `Rates`。
fn constructed(value: Node<'_>, source: &[u8]) -> Option<String> {
    let class = children(value)
        .into_iter()
        .next()
        .filter(|_| value.kind() == "object_creation_expression")?;
    matches!(class.kind(), "name" | "qualified_name")
        .then(|| class_name(class, source))
        .flatten()
}

fn add_variable(parameter: Node<'_>, source: &[u8], types: &mut LocalTypes) {
    let ty = parameter.child_by_field_name("type");
    if let Some(name) = parameter.child_by_field_name("name") {
        let name = name.utf8_text(source).unwrap_or_default();
        types.add(
            name.trim_start_matches('$'),
            ty.and_then(|ty| type_name(ty, source)),
        );
    }
}

/// 関数の中の変数の、名前とクラス。
fn local_types(function: Node<'_>, source: &[u8]) -> LocalTypes {
    let mut types = LocalTypes::default();
    let _: ControlFlow<()> = walk_preorder(function, Children::Named, |node, _| {
        match node.kind() {
            "simple_parameter" | "property_promotion_parameter" => {
                add_variable(node, source, &mut types);
            }
            "assignment_expression" => {
                let left = node.child_by_field_name("left");
                if let Some(name) = left.filter(|left| left.kind() == "variable_name") {
                    let value = node.child_by_field_name("right");
                    let name = name.utf8_text(source).unwrap_or_default();
                    types.add(
                        name.trim_start_matches('$'),
                        value.and_then(|value| constructed(value, source)),
                    );
                }
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    types
}

pub(super) fn judge(removals: &Removals, files: &[Read<File>], found: &mut Found<'_>) {
    let mut classes = Inheritance::default();
    let mut members: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for file in files {
        for (class, parent) in &file.content.parents {
            classes.add(class, parent.as_deref());
        }
        for (class, name) in &file.content.members {
            members.entry(name).or_default().insert(class);
        }
    }
    for file in files {
        for one in &file.content.uses {
            let holders = members.get(one.name.to_ascii_lowercase().as_str());
            for (index, removal) in removals.named(Tracked::Php, &one.name) {
                let Some(owner) = &removal.declaration.owner else {
                    continue;
                };
                let certainty = match one.receiver.as_deref() {
                    Some(class) => {
                        // `parent::load()` は、囲むクラスのメソッドを飛ばす。
                        let own = class.strip_suffix("::parent");
                        let class = own.unwrap_or(class);
                        let mut ancestors = classes.ancestors(class);
                        if own.is_some() {
                            ancestors.remove(class);
                        }
                        let is_kept =
                            holders.is_some_and(|holders| !holders.is_disjoint(&ancestors));
                        match classes.kinship(class, &owner.to_ascii_lowercase()) {
                            Kinship::Related => Some(!is_kept),
                            Kinship::Unknown if !is_kept => Some(false),
                            Kinship::Unknown | Kinship::Unrelated => None,
                        }
                    }
                    None => file.mentions(owner).then_some(false),
                };
                if let Some(is_certain) = certainty {
                    let is_certain = is_certain && !file.content.is_broken;
                    found.add(index, &file.path, &one.site, is_certain);
                }
            }
        }
    }
}
