//! JavaScript・TypeScript のモジュールが、宣言とは別の文か値で公開するもの。
//!
//! CommonJS (`module.exports = …`・`exports.f = …`) と、`export default f`・`export = f`・`export { f }` を読む。
//! 公開する中身が決まらない書き方 (`module.exports[name] = f`・`wrap(f)`) でも、式に直に書いた名前は、外から使われる
//! かもしれないものとして数える。ほかの宣言は、公開していないとみなす。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::{Node, Point};

use super::exported::is_private_class_member_js_ts;
use super::is_js_function_body;
use crate::engine::js_require::{Required, bindings, property_name, required};
use crate::engine::js_scope::{Namespace, find_binding_in_scope};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// `module.exports` に直に入れた、名前の無い関数の名前。
const MODULE_EXPORTS: &str = "module.exports";

/// 公開名の中身。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Exported {
    /// このファイルでの名前。
    Local(String),
    Required(Required),
    /// 名前を持たない値。
    Value,
}

/// 公開の文に直に書いた、宣言の名前を持たない関数。
#[derive(Clone)]
pub(crate) struct ExportedFunction<'t> {
    pub(crate) name: String,
    /// 名前か、その代わりの字句。
    pub(crate) at: Node<'t>,
    /// 関数を入れる代入・オブジェクトの 1 項目・`export default` の文。
    pub(crate) binding: Node<'t>,
}

/// モジュール 1 つが公開するもの。節の番号は、読んだ木の中でだけ使える。
#[derive(Default)]
pub(crate) struct ModuleExports<'t> {
    /// 公開したローカルの名前と、公開の文の位置。
    locals: HashMap<String, Vec<usize>>,
    /// 公開した値の中に書いた、関数・クラス・オブジェクト。
    values: HashSet<usize>,
    /// 公開したクラスが継承する、ファイル直下のクラス。
    bases: HashSet<String>,
    pub(crate) functions: Vec<ExportedFunction<'t>>,
    /// CommonJS の公開名。
    pub(crate) names: HashMap<String, Exported>,
    /// `names` の、最初に書いてある所。
    pub(crate) keys: Vec<(String, Node<'t>)>,
    /// CommonJS の公開名が、書いてあるもののほかにもありうる。
    pub(crate) is_open: bool,
    /// 公開する式の中に書いた名前。公開名が決まらないので、自分の名前で公開されるとみなす。
    pub(crate) mentioned: HashSet<String>,
    /// `module.exports` に入れたもの。
    pub(crate) whole: Option<Exported>,
    /// `export default` の値。
    pub(crate) default: Option<Exported>,
    /// 公開名をすべて引き継ぐモジュール。
    pub(crate) spreads: Vec<String>,
    /// ファイル直下の `require` で受けた名前。
    pub(crate) required: HashMap<String, Required>,
    /// 公開名と、その値として書いた識別子の位置。
    pub(crate) sites: HashSet<Point>,
}

impl<'t> ModuleExports<'t> {
    pub(crate) fn collect(root: Node<'t>, source: &[u8]) -> Self {
        let has = |word: &[u8]| memchr::memmem::find(source, word).is_some();
        let has_common_js = has(b"exports");
        if !has_common_js && !has(b"export") {
            return Self::default();
        }
        let mut reader = Reader {
            source,
            constants: HashMap::new(),
            declared: HashSet::new(),
            aliases: HashSet::new(),
            heritage: HashMap::new(),
            entered: HashSet::new(),
            found: Self::default(),
        };
        reader.read_statements(root);
        if has_common_js {
            reader.read_common_js(root);
        }
        reader.find_bases();
        let functions = &mut reader.found.functions;
        functions.sort_by_key(|function| function.binding.start_byte());
        reader.found
    }

    /// 宣言 `node` が、宣言とは別の文か値として公開されているか。クラスを公開していれば、そのメソッドも含む。
    pub(crate) fn publishes(&self, node: Node<'_>, source: &[u8]) -> bool {
        if is_private_class_member_js_ts(node, source) {
            return false;
        }
        let name_of = |node: Node<'_>| {
            let name = node.child_by_field_name("name")?;
            name.utf8_text(source).ok().map(str::to_owned)
        };
        let is_local = |name: &String, function: &Option<std::ops::Range<usize>>| {
            self.locals.get(name).is_some_and(|sites| {
                sites
                    .iter()
                    .any(|site| function.as_ref().is_none_or(|body| body.contains(site)))
            })
        };
        let mut classes = Vec::new();
        let mut current = Some(node);
        // 宣言を囲む、いちばん内側の関数。
        let mut function = None;
        while let Some(outer) = current {
            if self.values.contains(&outer.id()) {
                return true;
            }
            if is_js_function_body(outer) {
                function = Some(outer.byte_range());
                break;
            }
            let is_class = matches!(
                outer.kind(),
                "class" | "class_declaration" | "abstract_class_declaration"
            );
            if is_class && outer.id() != node.id() {
                classes.extend(name_of(outer));
            }
            current = outer.parent();
        }
        // 分割代入の束縛は、名前そのものの節で渡される。
        let own = match node.kind() {
            "method_definition" => None,
            "identifier" | "shorthand_property_identifier_pattern" => {
                node.utf8_text(source).ok().map(str::to_owned)
            }
            _ => name_of(node),
        };
        let is_published = |name: &String| is_local(name, &function);
        own.iter().any(is_published)
            || classes
                .iter()
                .any(|name| is_published(name) || self.bases.contains(name))
    }
}

/// 公開した値の、公開名の側。
#[derive(Clone)]
enum Public<'t> {
    /// 名前と、その書いてある所と、値を入れる節。
    Name(String, Node<'t>, Node<'t>),
    /// モジュール全体と、その書いてある所と、値を入れる節。
    Whole(Node<'t>, Node<'t>),
    /// ES Modules の `export default` の文。
    Default(Node<'t>),
    /// 公開した値の中の値。
    Inside,
}

/// これから読む、公開した値。
enum Work<'t> {
    Value(Public<'t>, Node<'t>),
    /// 中身をすべて公開する値。
    Members(Node<'t>),
}

/// 代入の左辺が指す公開先。
enum Slot<'t> {
    Whole(Node<'t>),
    Name(String, Node<'t>),
    /// 名前の決まらない公開 (`exports[name]`)。
    Computed,
    /// 公開したものの中への代入 (`exports.a.b`)。
    Inside,
}

struct Reader<'t, 's> {
    source: &'s [u8],
    /// ファイル直下の `const api = { … }` と `const Rates = class { … }`。
    constants: HashMap<String, Node<'t>>,
    /// ファイル直下の関数とクラス。
    declared: HashSet<String>,
    /// `module.exports` を指す、ファイル直下の名前。
    aliases: HashSet<String>,
    /// ファイル直下のクラスと、その基底。
    heritage: HashMap<String, String>,
    /// 中身を読んだ `constants` の節。
    entered: HashSet<usize>,
    found: ModuleExports<'t>,
}

impl<'t> Reader<'t, '_> {
    fn text(&self, node: Node<'_>) -> &str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// ファイル直下の宣言と、ES Modules の公開の文。
    fn read_statements(&mut self, root: Node<'t>) {
        let mut exports = Vec::new();
        for statement in children(root) {
            let declaration = statement.child_by_field_name("declaration");
            let class = declaration.unwrap_or(statement);
            let is_class = matches!(
                class.kind(),
                "class_declaration" | "abstract_class_declaration"
            );
            let is_function = matches!(
                class.kind(),
                "function_declaration" | "generator_function_declaration"
            );
            if is_class || is_function {
                let name = class.child_by_field_name("name");
                let name = name.map(|name| self.text(name).to_owned());
                self.declared.extend(name.clone());
                if let Some((name, base)) = name.zip(self.base_of(class)) {
                    if declaration.is_some() {
                        self.found.bases.insert(base.clone());
                    }
                    self.heritage.insert(name, base);
                }
            }
            match statement.kind() {
                "lexical_declaration" | "variable_declaration" => {
                    for declarator in children(statement) {
                        self.read_declarator(declarator);
                    }
                }
                "export_statement" => exports.push(statement),
                "expression_statement" => {
                    // `module.exports = api` の後の `api.convert = …` は、公開名を足す。
                    let mut value = statement.named_child(0);
                    let mut is_whole = false;
                    while let Some(assignment) =
                        value.filter(|v| v.kind() == "assignment_expression")
                    {
                        let left = assignment.child_by_field_name("left");
                        is_whole |= left.is_some_and(|left| self.is_module_object(left));
                        value = assignment.child_by_field_name("right");
                    }
                    if let Some(name) = value.filter(|v| is_whole && v.kind() == "identifier") {
                        let name = self.text(name).to_owned();
                        self.aliases.insert(name);
                    }
                }
                _ => {}
            }
        }
        for statement in exports {
            self.read_export(statement);
        }
    }

    fn read_declarator(&mut self, declarator: Node<'t>) {
        let (Some(target), Some(mut value)) = (
            declarator.child_by_field_name("name"),
            declarator.child_by_field_name("value"),
        ) else {
            return;
        };
        if let Some(required) = required(value, self.source) {
            for (local, required) in bindings(target, &required, self.source) {
                let local = self.text(local).to_owned();
                self.found.required.insert(local, required);
            }
            return;
        }
        if target.kind() != "identifier" {
            return;
        }
        let name = self.text(target).to_owned();
        // `const app = module.exports = {}`。
        let mut is_alias = false;
        while value.kind() == "assignment_expression" {
            let (Some(left), Some(right)) = (
                value.child_by_field_name("left"),
                value.child_by_field_name("right"),
            ) else {
                return;
            };
            is_alias |= self.is_module_object(left);
            value = right;
        }
        if is_alias || self.is_exports(value) {
            self.aliases.insert(name);
        } else if matches!(
            value.kind(),
            "function_expression" | "generator_function" | "arrow_function"
        ) {
            self.declared.insert(name);
        } else if matches!(value.kind(), "object" | "class") {
            if let Some(base) = self.base_of(value) {
                self.heritage.insert(name.clone(), base);
            }
            self.constants.insert(name, value);
        }
    }

    /// クラスの基底の名前。
    fn base_of(&self, class: Node<'_>) -> Option<String> {
        let heritage = children(class)
            .into_iter()
            .find(|child| child.kind() == "class_heritage")?;
        let base = children(heritage).into_iter().next()?;
        let base = match base.kind() {
            "extends_clause" => base.child_by_field_name("value")?,
            _ => base,
        };
        (base.kind() == "identifier").then(|| self.text(base).to_owned())
    }

    /// 公開したクラスから、公開していない基底をたどる。
    fn find_bases(&mut self) {
        let locals = self.found.locals.keys();
        let mut pending: Vec<&String> = locals
            .filter_map(|name| self.heritage.get(name))
            .chain(&self.found.bases)
            .collect();
        let mut bases = HashSet::new();
        while let Some(base) = pending.pop() {
            if bases.insert(base.clone()) {
                pending.extend(self.heritage.get(base));
            }
        }
        self.found.bases = bases;
    }

    fn read_export(&mut self, statement: Node<'t>) {
        let token = |kind: &str| {
            let mut cursor = statement.walk();
            statement
                .children(&mut cursor)
                .find(|child| child.kind() == kind)
        };
        let at = statement.start_byte();
        if token("default").is_some() {
            if let Some(value) = statement.child_by_field_name("value") {
                self.publish(Work::Value(Public::Default(statement), value), at);
            }
        } else if token("=").is_some() {
            // TypeScript の `export = f`。
            for value in children(statement) {
                self.publish(Work::Value(Public::Whole(value, statement), value), at);
            }
        } else if statement.child_by_field_name("source").is_none() {
            for clause in children(statement) {
                for specifier in children(clause) {
                    let is_specifier = specifier.kind() == "export_specifier";
                    let name = specifier.child_by_field_name("name");
                    if let Some(name) = name.filter(|_| is_specifier) {
                        self.publish(Work::Value(Public::Inside, name), at);
                    }
                }
            }
        }
    }

    /// `exports` かその別名を書いた文だけを読む。
    fn read_common_js(&mut self, root: Node<'t>) {
        let mut words: Vec<Vec<u8>> = vec![b"exports".to_vec()];
        words.extend(self.aliases.iter().map(|name| name.clone().into_bytes()));
        for statement in children(root) {
            let text = &self.source[statement.byte_range()];
            if words
                .iter()
                .any(|word| memchr::memmem::find(text, word).is_some())
            {
                self.read_assignments(statement);
            }
        }
    }

    /// `module.exports` への代入。`exports` か `module` を別のものに束縛した関数の中は除く。
    fn read_assignments(&mut self, statement: Node<'t>) {
        let source = self.source;
        // 囲む関数の、深さと、`exports` か `module` を束縛するか。
        let mut functions: Vec<(usize, Node<'t>, Option<bool>)> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(statement, Children::Named, |node, depth| {
            while functions.last().is_some_and(|(outer, ..)| *outer >= depth) {
                functions.pop();
            }
            match node.kind() {
                "function_declaration"
                | "function_expression"
                | "generator_function"
                | "generator_function_declaration"
                | "arrow_function"
                | "method_definition" => functions.push((depth, node, None)),
                "assignment_expression" | "call_expression" => {
                    if !self.publishes_here(node) {
                        return ControlFlow::Continue(Walk::Descend);
                    }
                    let is_hidden = functions.iter_mut().any(|(_, function, is_bound)| {
                        *is_bound.get_or_insert_with(|| {
                            ["exports", "module"].iter().any(|name| {
                                find_binding_in_scope(*function, source, name, Namespace::Value)
                                    .is_some()
                            })
                        })
                    });
                    match node.kind() {
                        _ if is_hidden => {}
                        "call_expression" => self.read_definition_call(node),
                        _ => self.read_assignment(node),
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// 代入か呼び出しの `node` が、このモジュールの公開名を書き換えるか。
    fn publishes_here(&self, node: Node<'t>) -> bool {
        match node.child_by_field_name("left") {
            Some(left) => self.slot(left).is_some(),
            None => node
                .child_by_field_name("arguments")
                .and_then(|arguments| arguments.named_child(0))
                .is_some_and(|target| self.is_exports(target)),
        }
    }

    fn read_assignment(&mut self, assignment: Node<'t>) {
        let (Some(left), Some(mut value)) = (
            assignment.child_by_field_name("left"),
            assignment.child_by_field_name("right"),
        ) else {
            return;
        };
        let Some(slot) = self.slot(left) else {
            return;
        };
        // `exports.a = exports.b = f` の、値を入れる節は 1 つにする。
        let mut binding = assignment;
        while value.kind() == "assignment_expression" {
            let Some(right) = value.child_by_field_name("right") else {
                return;
            };
            binding = value;
            value = right;
        }
        let public = match slot {
            Slot::Whole(at) => Public::Whole(at, binding),
            Slot::Name(name, at) => Public::Name(name, at, binding),
            Slot::Computed => {
                self.found.is_open = true;
                Public::Inside
            }
            Slot::Inside => Public::Inside,
        };
        self.publish(Work::Value(public, value), assignment.start_byte());
    }

    /// `Object.assign(exports, …)` と `Object.defineProperty(exports, "f", { … })`。
    fn read_definition_call(&mut self, call: Node<'t>) {
        let function = call.child_by_field_name("function");
        let arguments = call.child_by_field_name("arguments");
        let (Some(function), Some(arguments)) = (function, arguments.map(children)) else {
            return;
        };
        let Some((target, rest)) = arguments.split_first() else {
            return;
        };
        if !self.is_exports(*target) {
            return;
        }
        let at = call.start_byte();
        match self.text(function) {
            "Object.assign" => {
                for value in rest {
                    self.publish(Work::Members(*value), at);
                }
            }
            "Object.defineProperty" => {
                let [key, descriptor] = rest else {
                    return;
                };
                let name = property_name(*key, self.source);
                for entry in children(*descriptor) {
                    let field = |field| entry.child_by_field_name(field);
                    let entry_key = field("key").or(field("name"));
                    let entry_key = entry_key.map(|key| self.text(key).to_owned());
                    let value = field("value").unwrap_or(entry);
                    let values = match entry_key.as_deref() {
                        Some("value") => vec![value],
                        Some("get") => returned(value),
                        _ => continue,
                    };
                    for value in values {
                        let public = name
                            .clone()
                            .map_or(Public::Inside, |name| Public::Name(name, *key, call));
                        self.publish(Work::Value(public, value), at);
                    }
                }
            }
            _ => {}
        }
    }

    /// `module.exports`。
    fn is_module_object(&self, node: Node<'_>) -> bool {
        node.kind() == "member_expression"
            && node.child_by_field_name("object").is_some_and(|object| {
                object.kind() == "identifier" && self.text(object) == "module"
            })
            && node
                .child_by_field_name("property")
                .is_some_and(|property| self.text(property) == "exports")
    }

    /// `exports`・`module.exports` と、その別名。
    fn is_exports(&self, node: Node<'_>) -> bool {
        let is_name = node.kind() == "identifier"
            && (self.text(node) == "exports" || self.aliases.contains(self.text(node)));
        is_name || self.is_module_object(node)
    }

    fn slot(&self, left: Node<'t>) -> Option<Slot<'t>> {
        if self.is_module_object(left) {
            return Some(Slot::Whole(left));
        }
        let object = left.child_by_field_name("object")?;
        let key = match left.kind() {
            "member_expression" => left.child_by_field_name("property")?,
            "subscript_expression" => left.child_by_field_name("index")?,
            _ => return None,
        };
        if self.is_exports(object) {
            let name = property_name(key, self.source);
            return Some(name.map_or(Slot::Computed, |name| Slot::Name(name, key)));
        }
        let mut inner = object;
        while let Some(object) = inner.child_by_field_name("object") {
            if self.is_exports(inner) {
                break;
            }
            inner = object;
        }
        self.is_exports(inner).then_some(Slot::Inside)
    }

    /// 公開した値を読む。式の入れ子は深くなりうるので、再帰しない。`at` は、公開の文の位置。
    fn publish(&mut self, work: Work<'t>, at: usize) {
        let mut pending = vec![work];
        while let Some(work) = pending.pop() {
            match work {
                Work::Value(public, value) => self.read_value(&public, value, at, &mut pending),
                Work::Members(value) => self.read_members(value, &mut pending),
            }
        }
    }

    fn read_value(
        &mut self,
        public: &Public<'t>,
        value: Node<'t>,
        at: usize,
        pending: &mut Vec<Work<'t>>,
    ) {
        let mut inside = |values: Vec<Node<'t>>| {
            let values = values.into_iter();
            pending.extend(values.map(|value| Work::Value(Public::Inside, value)));
        };
        match value.kind() {
            "identifier" | "shorthand_property_identifier" => {
                let name = self.text(value).to_owned();
                self.name(public, self.exported_local(&name));
                let is_known = self.constants.contains_key(&name)
                    || self.declared.contains(&name)
                    || self.found.required.contains_key(&name);
                self.found.is_open |= matches!(public, Public::Whole(..)) && !is_known;
                if matches!(public, Public::Name(..) | Public::Whole(..)) {
                    self.found.sites.insert(value.start_position());
                }
                self.found.locals.entry(name.clone()).or_default().push(at);
                if matches!(public, Public::Inside) {
                    self.found.mentioned.insert(name.clone());
                }
                // `const api = { convert }` の中身も、外から見える。
                if let Some(&constant) = self.constants.get(&name)
                    && self.entered.insert(constant.id())
                {
                    self.found.values.insert(constant.id());
                    self.read_object(public, constant, pending);
                }
            }
            "object" => {
                self.found.values.insert(value.id());
                self.name(public, Exported::Value);
                self.read_object(public, value, pending);
            }
            "function_expression" | "generator_function" | "arrow_function" => {
                self.found.values.insert(value.id());
                self.read_function(public, value);
            }
            "class" => {
                self.found.values.insert(value.id());
                self.found.bases.extend(self.base_of(value));
                let own = value.child_by_field_name("name");
                let own = own.map(|name| self.text(name).to_owned());
                let name = match public {
                    Public::Name(name, ..) => Some(name.clone()),
                    _ => own,
                };
                self.name(public, name.map_or(Exported::Value, Exported::Local));
            }
            "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression" => {
                let inner = value.named_child(0);
                pending.extend(inner.map(|inner| Work::Value(public.clone(), inner)));
            }
            _ => {
                let required = self.required_value(value);
                if value.kind() == "member_expression"
                    && let Some(property) = value.child_by_field_name("property")
                {
                    self.found.sites.insert(property.start_position());
                }
                if required.is_none() {
                    inside(operands(value));
                    self.found.is_open |= matches!(public, Public::Whole(..));
                }
                if required.is_some() {
                    self.found.sites.insert(value.start_position());
                }
                self.name(public, required.map_or(Exported::Value, Exported::Required));
            }
        }
    }

    /// `require("./rates").convert` と、`rates` をモジュール全体で受けた後の `rates.convert`。
    fn required_value(&self, value: Node<'t>) -> Option<Required> {
        required(value, self.source).or_else(|| {
            let object = value.child_by_field_name("object")?;
            let property = value.child_by_field_name("property")?;
            let module = self.found.required.get(self.text(object))?;
            module.name.is_none().then(|| Required {
                specifier: module.specifier.clone(),
                name: Some(self.text(property).to_owned()),
            })
        })
    }

    fn exported_local(&self, name: &str) -> Exported {
        match self.found.required.get(name) {
            Some(required) => Exported::Required(required.clone()),
            None => Exported::Local(name.to_owned()),
        }
    }

    /// オブジェクトの項目。モジュール全体なら、キーが公開名になる。
    fn read_object(&mut self, public: &Public<'t>, object: Node<'t>, pending: &mut Vec<Work<'t>>) {
        if object.kind() != "object" {
            return;
        }
        let is_whole = matches!(public, Public::Whole(..));
        for member in children(object) {
            let key = match member.kind() {
                "method_definition" => member.child_by_field_name("name"),
                "pair" => member.child_by_field_name("key"),
                _ => Some(member),
            };
            let name = key.and_then(|key| Some((property_name(key, self.source)?, key)));
            let public = match name.filter(|_| is_whole) {
                Some((name, key)) => Public::Name(name, key, member),
                None => {
                    self.found.is_open |= is_whole && member.kind() != "spread_element";
                    Public::Inside
                }
            };
            match member.kind() {
                "shorthand_property_identifier" => pending.push(Work::Value(public, member)),
                "pair" => {
                    let value = member.child_by_field_name("value");
                    pending.extend(value.map(|value| Work::Value(public, value)));
                }
                "method_definition" => {
                    if let Public::Name(name, ..) = &public {
                        self.name(&public, Exported::Local(name.clone()));
                    }
                }
                "spread_element" => {
                    let value = member.named_child(0);
                    pending.extend(value.map(|value| match is_whole {
                        true => Work::Members(value),
                        false => Work::Value(Public::Inside, value),
                    }));
                }
                _ => {}
            }
        }
    }

    /// `{ ...helpers }` と `Object.assign(exports, helpers)` の、中身をすべて公開する値。
    fn read_members(&mut self, value: Node<'t>, pending: &mut Vec<Work<'t>>) {
        let is_name = value.kind() == "identifier";
        let module = match is_name {
            true => self.found.required.get(self.text(value)).cloned(),
            false => required(value, self.source),
        };
        if let Some(module) = module {
            if module.name.is_none() {
                self.found.spreads.push(module.specifier);
            }
            return;
        }
        let object = match is_name {
            true => self.constants.get(self.text(value)).copied(),
            false => Some(value),
        };
        match object.filter(|object| object.kind() == "object") {
            Some(object) if self.entered.insert(object.id()) => {
                self.found.values.insert(object.id());
                self.read_object(&Public::Whole(value, value), object, pending);
            }
            Some(_) => {}
            None => {
                self.found.is_open = true;
                pending.push(Work::Value(Public::Inside, value));
            }
        }
    }

    /// 公開名の中身を覚える。中身の分かるものを、分からないもので上書きしない。
    fn name(&mut self, public: &Public<'t>, exported: Exported) {
        match public {
            Public::Name(name, at, _) => {
                self.found.sites.insert(at.start_position());
                let known = self.found.names.get(name);
                if known.is_none() {
                    self.found.keys.push((name.clone(), *at));
                }
                if exported != Exported::Value || known.is_none() {
                    self.found.names.insert(name.clone(), exported);
                }
            }
            Public::Whole(..) => self.found.whole = Some(exported),
            Public::Default(_) => self.found.default = Some(exported),
            Public::Inside => {}
        }
    }

    fn read_function(&mut self, public: &Public<'t>, function: Node<'t>) {
        let own = function.child_by_field_name("name");
        let own = own.map(|name| (self.text(name).to_owned(), name));
        let (name, at, binding) = match public {
            Public::Name(name, at, binding) => (name.clone(), *at, *binding),
            Public::Whole(at, binding) => {
                let (name, at) = own.unwrap_or_else(|| (MODULE_EXPORTS.to_owned(), *at));
                (name, at, *binding)
            }
            Public::Default(statement) => {
                let (name, at) = own.unwrap_or_else(|| ("default".to_owned(), *statement));
                (name, at, *statement)
            }
            Public::Inside => return,
        };
        self.name(public, Exported::Local(name.clone()));
        self.found.values.insert(binding.id());
        self.found
            .functions
            .push(ExportedFunction { name, at, binding });
    }
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() != "comment")
        .collect()
}

/// 式に直に書いた、値になりうる式。
fn operands(value: Node<'_>) -> Vec<Node<'_>> {
    match value.kind() {
        // `wrap(convert)`・`connect(state)(View)`。呼ぶ関数の名前は、公開する値ではない。
        "call_expression" | "new_expression" => {
            let callee = value.child_by_field_name("function");
            let callee = callee.filter(|callee| callee.kind() == "call_expression");
            let arguments = value.child_by_field_name("arguments");
            callee
                .into_iter()
                .chain(arguments.into_iter().flat_map(children))
                .collect()
        }
        "member_expression" => value.child_by_field_name("object").into_iter().collect(),
        "ternary_expression" => ["consequence", "alternative"]
            .into_iter()
            .filter_map(|field| value.child_by_field_name(field))
            .collect(),
        _ => children(value),
    }
}

/// `function () { return convert; }`・`() => convert` の `convert`。
fn returned(function: Node<'_>) -> Vec<Node<'_>> {
    let Some(body) = function.child_by_field_name("body") else {
        return Vec::new();
    };
    if body.kind() != "statement_block" {
        return vec![body];
    }
    children(body)
        .into_iter()
        .filter(|statement| statement.kind() == "return_statement")
        .filter_map(|statement| statement.named_child(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::engine::symbols::extract_symbols;
    use crate::language::LangId;

    /// 宣言とは別の文か値で公開したシンボルの名前。
    fn published(source: &str, lang: LangId) -> Vec<String> {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        let exports = ModuleExports::collect(root, source.as_bytes());
        let symbols = extract_symbols(root, source.as_bytes(), lang).unwrap();
        symbols
            .into_iter()
            .filter(|symbol| {
                let point = |at: crate::models::location::Point| Point::new(at.line, at.column);
                let (start, end) = (point(symbol.range.start), point(symbol.range.end));
                let node = root.descendant_for_point_range(start, end).unwrap();
                exports.publishes(node, source.as_bytes())
            })
            .map(|symbol| symbol.name)
            .collect()
    }

    #[test]
    fn declarations_are_published_only_by_the_expression_that_mentions_them() {
        const FUNCTIONS: &str = "function convert(v) {}\nfunction helper(v) {}\n";
        for (tail, expected) in [
            ("module.exports = { convert };", &["convert"][..]),
            ("module.exports = exports = convert;", &["convert"]),
            ("module.exports[name] = convert;", &["convert"]),
            ("module.exports = require('./wrap')(convert);", &["convert"]),
            ("module.exports = flag ? convert : null;", &["convert"]),
            (
                "module.exports = { nested: { deep: [convert] } };",
                &["convert"],
            ),
            (
                "const api = { convert };\nmodule.exports = api;",
                &["convert", "api"],
            ),
            (
                "exports.convert = convert;\nexports.convert.cache = helper;",
                &["convert", "helper"],
            ),
            ("if (flag) exports.convert = convert;", &["convert"]),
            // ほかの宣言まで公開したことにしない。
            ("module.exports = createApp({ port: 1 });", &[]),
            ("module.exports = { ...require('./other') };", &[]),
            ("config.exports.convert = convert;", &[]),
            (
                "function run() {\n  const exports = {};\n  exports.helper = helper;\n}",
                &[],
            ),
            (
                "define(function (require, exports) {\n  exports.helper = helper;\n});",
                &[],
            ),
            // 関数の中の公開は、その関数の中の宣言を指す。
            (
                "(function () {\n  function inner(v) {}\n  module.exports = { inner };\n})();\nfunction other() {\n  function inner(v) {}\n}",
                &["inner"],
            ),
        ] {
            let source = format!("{FUNCTIONS}{tail}\n");
            assert_eq!(published(&source, LangId::Javascript), expected, "{source}");
        }
    }

    #[test]
    fn methods_of_published_classes_and_their_bases_are_published() {
        for lang in [LangId::Javascript, LangId::Typescript] {
            let source = "class Root {\n  root() {}\n}\nclass Base extends Root {\n  base() {}\n  #hidden() {}\n}\nclass Rates extends Base {\n  convert() {}\n}\nclass Local {\n  local() {}\n}\nexport { Rates };\nexport default class extends Local {}\n";
            assert_eq!(
                published(source, lang),
                ["root", "base", "Rates", "convert", "local"]
            );
        }
    }

    #[test]
    fn functions_without_a_declared_name_take_the_public_name() {
        let source = "exports.a = function (v) {};\nmodule.exports.b = (v) => v;\nmodule.exports = { c: function (v) {}, 'd-e': (v) => v, f(v) {}, g: 1 };\nmodule.exports = function (v) {};\nmodule.exports = function named(v) {};\n";
        let expected = ["a", "b", "c", "d-e", "f", "module.exports", "named"];
        assert_eq!(published(source, LangId::Javascript), expected);
        let source = "export default (v: number) => v;\n";
        assert_eq!(published(source, LangId::Typescript), ["default"]);
    }
}
