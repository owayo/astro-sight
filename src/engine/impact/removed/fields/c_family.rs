//! C と C++: 変数・引数に書いた型から、`rate.percent` の持ち主を決める。
//!
//! `typedef` と `using` の別名は、元の型を継承する型と同じに扱う。C++ の `auto` は、その場で作った値だけを読む。

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::rc::Rc;

use tree_sitter::Node;

use super::super::{LocalTypes, children};
use super::errors::Errors;
use super::uses::{File, Found, Held, Holder, Written};
use crate::engine::impact::member_types::{MAX_STEPS, Step};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::type_members::{self, Access, Kind};
use crate::language::LangId;

const TYPES: &[&str] = &[
    "class_specifier",
    "enum_specifier",
    "struct_specifier",
    "union_specifier",
];

/// 中の値と同じように使える入れ物。
const POINTERS: &[&str] = &[
    "optional",
    "reference_wrapper",
    "shared_ptr",
    "unique_ptr",
    "weak_ptr",
];

/// ヘッダーではないソースか。中の宣言は、ほかのファイルからは見えない。
pub(super) fn is_unit(lang: LangId, path: &str) -> bool {
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    matches!(lang, LangId::C | LangId::Cpp)
        && matches!(
            extension.to_ascii_lowercase().as_str(),
            "c" | "cc" | "cpp" | "cxx"
        )
}

/// 型の別名か、継承する型の宣言があるか。
pub(super) fn may_link(source: &[u8]) -> bool {
    let words: [&[u8]; 5] = [b"typedef", b"using ", b"class ", b"struct ", b"@import"];
    let mut words = words.into_iter();
    words.any(|word| memchr::memmem::find(source, word).is_some())
}

/// `start..end` の名前が、中を書いた型か、別名の名前かもしれないか。使うだけの所は、前後の字句で分かる。
pub(super) fn may_declare(lang: LangId, source: &[u8], start: usize, end: usize) -> bool {
    let after = source[end..].trim_ascii_start();
    let is_bound = after.starts_with(b"=");
    if lang == LangId::Zig || is_bound {
        return is_bound;
    }
    if after.starts_with(b"{") || after.starts_with(b":") || after.starts_with(b"final") {
        return true;
    }
    let head = &source[..start];
    // `rate_t *make_rate(void)`
    if after.starts_with(b"(") {
        let before = head.trim_ascii_end();
        let is_part = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
        let word = before.iter().rev().take_while(|byte| is_part(byte)).count();
        let word = &before[before.len() - word..];
        return !matches!(word, b"" | b"case" | b"else" | b"return") || before.ends_with(b"*");
    }
    // `typedef struct rate rate_t;` と `} Rate, *RatePtr;`
    let is_end = |byte: &u8| matches!(byte, b';' | b'{' | b'}');
    let last = head.iter().rposition(is_end);
    let statement = &head[last.map_or(0, |last| last + 1)..];
    last.is_some_and(|last| head[last] == b'}') && !statement.contains(&b'\n')
        || memchr::memmem::find(statement, b"typedef").is_some()
}

/// 引数の並びを持つ宣言子の、関数の名前。
fn function_name(declarator: Node<'_>) -> Option<Node<'_>> {
    let mut node = declarator;
    while node.kind() != "function_declarator" {
        node = match node.kind() {
            "pointer_declarator" => node.child_by_field_name("declarator")?,
            "reference_declarator" => *children(node).first()?,
            _ => return None,
        };
    }
    let name = node.child_by_field_name("declarator");
    name.filter(|name| name.kind() == "identifier")
}

/// フィールド `is_wanted` の型と、関数 `is_wanted` の戻り値の型。関数の名前には `()` を付け、型の名前は空にする。
pub(super) fn steps(
    lang: LangId,
    root: Node<'_>,
    source: &[u8],
    is_wanted: &dyn Fn(&str) -> bool,
) -> Vec<Step> {
    let reader = Reader::new(lang, root, source);
    // 名前の無い型 → それを直に書いたフィールドのうち、最初のもの。
    let mut inline: HashMap<usize, String> = HashMap::new();
    let mut found = Vec::new();
    for member in type_members::read(lang, root, source).members {
        let Some(owner) = member.owner.last().filter(|_| member.kind == Kind::Field) else {
            continue;
        };
        let ty = member.ty_at.and_then(|ty| {
            let has = |field| ty.child_by_field_name(field).is_some();
            if has("body") && !has("name") {
                let first = inline.entry(ty.id());
                let first = first.or_insert_with(|| format!("{owner}.{}", member.name));
                return Some(first.clone());
            }
            reader.type_name(ty)
        });
        if is_wanted(&member.name) {
            found.push(Step {
                owner: owner.clone(),
                name: member.name,
                ty,
            });
        }
    }
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if matches!(node.kind(), "declaration" | "function_definition")
            && let Some(name) = node
                .child_by_field_name("declarator")
                .and_then(function_name)
        {
            let name = format!("{}()", reader.text(name));
            if is_wanted(&name) {
                found.push(Step {
                    owner: String::new(),
                    name,
                    ty: reader.declared_type(node),
                });
            }
        }
        let is_body = node.kind() == "compound_statement";
        ControlFlow::Continue(if is_body { Walk::Skip } else { Walk::Descend })
    });
    found
}

/// 型と、その基底か、別名の元の型。
pub(super) fn links(lang: LangId, root: Node<'_>, source: &[u8]) -> Vec<(String, String)> {
    if lang == LangId::Zig {
        return super::zig::links(root, source);
    }
    let reader = Reader::new(lang, root, source);
    let mut found = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if TYPES.contains(&node.kind()) {
            let mut parts = children(node).into_iter();
            let bases = parts.find(|part| part.kind() == "base_class_clause");
            let bases = bases.map_or_else(Vec::new, children).into_iter();
            if let Some(name) = reader.type_name(node) {
                let bases = bases.filter_map(|base| reader.type_name(base));
                found.extend(bases.map(|base| (name.clone(), base)));
            }
        }
        if matches!(node.kind(), "alias_declaration" | "type_definition") {
            let real = node.child_by_field_name("type");
            let real = real.and_then(|ty| reader.type_name(ty));
            let mut cursor = node.walk();
            let declarators = node.children_by_field_name("declarator", &mut cursor);
            let names = declarators
                .filter_map(declared_name)
                .chain(node.child_by_field_name("name"));
            for name in names {
                let name = reader.text(name).to_owned();
                found.extend(real.clone().map(|real| (name, real)));
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

struct Reader<'a, 't> {
    lang: LangId,
    root: Node<'t>,
    source: &'a [u8],
    ancestors: Vec<Node<'t>>,
    /// 関数かファイルの節の番号 → 中の変数の型。
    tables: HashMap<usize, Rc<LocalTypes<Written<'t>>>>,
    errors: Option<Errors>,
}

pub(super) fn read(
    lang: LangId,
    root: Node<'_>,
    source: &[u8],
    is_wanted: &dyn Fn(&str) -> bool,
) -> File {
    let mut file = File::default();
    for member in type_members::read(lang, root, source).members {
        if is_wanted(&member.name) {
            let owner = member.owner.last().cloned().unwrap_or_default();
            let is_hidden = member.access == Access::Hidden;
            if member.kind == Kind::OpenEnumerator {
                let open = Held::value(String::new(), member.name.clone());
                file.holders.push(Held { is_hidden, ..open });
            }
            let own = Held::value(owner, member.name);
            file.holders.push(Held { is_hidden, ..own });
        }
    }
    let mut reader = Reader::new(lang, root, source);
    reader.errors = Errors::read(lang, root, source);
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        reader.visit(node, is_wanted, &mut file);
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    file
}

/// 宣言子の、いちばん内側の名前。関数の宣言なら `None`。
fn declared_name(declarator: Node<'_>) -> Option<Node<'_>> {
    let mut node = declarator;
    loop {
        match node.kind() {
            "field_identifier" | "identifier" | "type_identifier" => return Some(node),
            "function_declarator" | "structured_binding_declarator" => return None,
            _ => {}
        }
        node = node
            .child_by_field_name("declarator")
            .or_else(|| children(node).last().copied())?;
    }
}

impl<'a, 't> Reader<'a, 't> {
    fn new(lang: LangId, root: Node<'t>, source: &'a [u8]) -> Self {
        Self {
            lang,
            root,
            source,
            ancestors: Vec::new(),
            tables: HashMap::new(),
            errors: None,
        }
    }

    fn text(&self, node: Node<'_>) -> &str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// 型の節の、名前。中身を読めない入れ物と `auto` は `None`。
    fn type_name(&self, ty: Node<'_>) -> Option<String> {
        let mut ty = ty;
        loop {
            let field = |name| ty.child_by_field_name(name);
            ty = match ty.kind() {
                "type_identifier" | "primitive_type" | "sized_type_specifier" => {
                    return Some(self.text(ty).to_owned());
                }
                "qualified_identifier" => field("name")?,
                "type_descriptor" => field("type")?,
                "template_type" => {
                    let name = field("name")?;
                    if !POINTERS.contains(&self.text(name)) {
                        let is_own = !matches!(self.text(name), "array" | "vector" | "span");
                        return is_own.then(|| self.text(name).to_owned());
                    }
                    *children(field("arguments")?).first()?
                }
                kind if TYPES.contains(&kind) => field("name")?,
                _ => return None,
            };
        }
    }

    /// 宣言 `node` に書いた型の名前。
    fn declared_type(&self, node: Node<'_>) -> Option<String> {
        let ty = node.child_by_field_name("type")?;
        let mut cursor = node.walk();
        let mut errors = node.children(&mut cursor).filter(Node::is_error);
        let Some(error) = errors.next() else {
            return self.type_name(ty);
        };
        // `EXPORT rate_t *make(void)` は、マクロの名前を型と読み、型の名前をエラーにする。
        let words = self.text(error).split_whitespace();
        let is_qualifier = |word: &&str| {
            matches!(
                *word,
                "class" | "const" | "enum" | "extern" | "inline" | "static" | "struct" | "volatile"
            )
        };
        let words: Vec<&str> = words.filter(|word| !is_qualifier(word)).collect();
        let is_name = |word: &str| {
            word.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        };
        match words[..] {
            [name] if errors.next().is_none() && is_name(name) => Some(name.to_owned()),
            _ => None,
        }
    }

    /// その場で作った値の型。
    fn value_type(&self, value: Node<'_>) -> Option<String> {
        let field = |name| value.child_by_field_name(name);
        match value.kind() {
            "cast_expression" | "compound_literal_expression" | "new_expression" => {
                self.type_name(field("type")?)
            }
            "call_expression" if self.lang == LangId::Cpp => {
                let mut function = field("function")?;
                while function.kind() == "qualified_identifier" {
                    function = function.child_by_field_name("name")?;
                }
                match function.kind() {
                    "identifier" => {
                        let name = self.text(function);
                        name.starts_with(char::is_uppercase)
                            .then(|| name.to_owned())
                    }
                    "template_function" => {
                        let name = function.child_by_field_name("name")?;
                        let is_maker = matches!(self.text(name), "make_shared" | "make_unique");
                        let arguments = function.child_by_field_name("arguments")?;
                        let first = *children(arguments).first().filter(|_| is_maker)?;
                        self.type_name(first)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// 関数かファイルの、変数の型。
    fn table(&mut self, scope: Node<'t>) -> Rc<LocalTypes<Written<'t>>> {
        if let Some(known) = self.tables.get(&scope.id()) {
            return known.clone();
        }
        let is_file = scope == self.root;
        let mut found = LocalTypes::default();
        let _: ControlFlow<()> = walk_preorder(scope, Children::Named, |node, depth| {
            let is_function = node.kind() == "function_definition";
            if is_file && (is_function || TYPES.contains(&node.kind())) {
                return ControlFlow::Continue(Walk::Skip);
            }
            let is_declaration = matches!(
                node.kind(),
                "declaration"
                    | "for_range_loop"
                    | "optional_parameter_declaration"
                    | "parameter_declaration"
            );
            if is_declaration {
                let written = node.child_by_field_name("type");
                let is_auto = written.is_some_and(|ty| ty.kind() == "placeholder_type_specifier");
                let ty = self.declared_type(node);
                let mut cursor = node.walk();
                for declarator in node.children_by_field_name("declarator", &mut cursor) {
                    let Some(name) = declared_name(declarator) else {
                        continue;
                    };
                    let value = declarator.child_by_field_name("value");
                    let value = value.filter(|_| is_auto).map(Written::Value);
                    let ty = ty.clone().filter(|_| !is_auto).map(Written::Type);
                    found.add(self.text(name), ty.or(value));
                }
            }
            // 引数の並びの中の関数の型は、変数を宣言しない。
            let is_prototype = node.kind() == "parameter_list"
                && depth > 3
                && !is_file
                && self.ancestors.is_empty();
            ControlFlow::Continue(if is_prototype {
                Walk::Skip
            } else {
                Walk::Descend
            })
        });
        let found = Rc::new(found);
        self.tables.insert(scope.id(), found.clone());
        found
    }

    fn function(&self) -> Option<Node<'t>> {
        let mut outers = self.ancestors.iter().rev();
        outers
            .find(|node| node.kind() == "function_definition")
            .copied()
    }

    /// 囲むメンバー関数の型 (C++)。
    fn own_type(&self) -> Option<String> {
        if self.lang != LangId::Cpp {
            return None;
        }
        let function = self.function();
        let mut declarator = function.and_then(|one| one.child_by_field_name("declarator"));
        while let Some(node) = declarator {
            if node.kind() == "qualified_identifier" {
                // `int shop::Rate::show()` は、内側の `Rate::show` を見る。
                match node.child_by_field_name("name") {
                    Some(inner) if inner.kind() == "qualified_identifier" => {
                        declarator = Some(inner);
                        continue;
                    }
                    _ => {}
                }
                let scope = node.child_by_field_name("scope")?;
                let scope = scope.child_by_field_name("name").unwrap_or(scope);
                return Some(self.text(scope).to_owned());
            }
            declarator = node.child_by_field_name("declarator").or_else(|| {
                children(node)
                    .first()
                    .copied()
                    .filter(|_| node.kind() == "reference_declarator")
            });
        }
        let mut outers = self.ancestors.iter().rev();
        let class = outers.find(|node| TYPES.contains(&node.kind()))?;
        self.type_name(*class)
    }

    /// 変数 `name` の型。外側の `None` は、このファイルに宣言が無いとき。
    fn variable(&mut self, name: &str) -> Option<Option<Written<'t>>> {
        let function = self.function();
        if let Some((errors, function)) = self.errors.as_ref().zip(function)
            && errors.may_hide(name, function)
        {
            return Some(None);
        }
        let scopes = [function, Some(self.root)];
        for scope in scopes.into_iter().flatten() {
            let table = self.table(scope);
            if let Some(found) = table.get(name) {
                return Some(found.cloned());
            }
        }
        None
    }

    fn holder(&mut self, value: Node<'t>) -> Holder {
        let mut value = value;
        let mut steps = Vec::new();
        let mut variables = 0;
        let ty = loop {
            let field = |name| value.child_by_field_name(name);
            value = match value.kind() {
                "parenthesized_expression" | "pointer_expression" | "subscript_expression" => {
                    let inner = field("argument").or_else(|| children(value).first().copied());
                    match inner {
                        Some(inner) => inner,
                        None => return Holder::Unknown,
                    }
                }
                // `order->rate.percent`
                "field_expression" => match field("argument").zip(field("field")) {
                    Some((inner, name)) => {
                        steps.push(self.text(name).to_owned());
                        inner
                    }
                    None => return Holder::Unknown,
                },
                "this" => break self.own_type(),
                "identifier" => {
                    let name = self.text(value).to_owned();
                    match self.variable(&name) {
                        // `auto &rate = order.rate;` の `rate`。
                        Some(Some(Written::Value(value))) if variables < MAX_STEPS => {
                            variables += 1;
                            value
                        }
                        Some(Some(Written::Type(ty))) => break Some(ty),
                        Some(_) => break None,
                        None => {
                            // メンバー関数の中の、自分か基底のフィールド (C++)。
                            steps.push(name);
                            break self.own_type();
                        }
                    }
                }
                "call_expression" => match field("function") {
                    // `make_rate()->percent`
                    Some(name) if name.kind() == "identifier" => {
                        let made = self.value_type(value);
                        if made.is_none() {
                            steps.push(format!("{}()", self.text(name)));
                        }
                        break Some(made.unwrap_or_default());
                    }
                    _ => break self.value_type(value),
                },
                _ => break self.value_type(value),
            };
        };
        Holder::followed(ty, steps)
    }

    /// `{ .percent = 1 }` で作る値。
    fn initialized(&self) -> Holder {
        let mut steps = Vec::new();
        // 名前も番号も書かずに開いた `{}` の数と、番号を書いた配列の要素の数。
        let (mut lists, mut elements) = (0, 0);
        let mut outers = self.ancestors.iter().rev().copied();
        let base = loop {
            let Some(outer) = outers.next() else {
                return Holder::Unknown;
            };
            match outer.kind() {
                "initializer_list" => lists += 1,
                // 自分の名前を書いた組は、数えない。
                "initializer_pair" if lists > 0 => {
                    lists -= 1;
                    let mut cursor = outer.walk();
                    let designators = outer.children_by_field_name("designator", &mut cursor);
                    for designator in designators.collect::<Vec<_>>().into_iter().rev() {
                        match designator.kind() {
                            "subscript_designator" => elements += 1,
                            "field_designator" if lists == 0 => {
                                let name = children(designator).first().copied();
                                steps.extend(name.map(|name| self.text(name).to_owned()));
                                elements = 0;
                            }
                            _ => return Holder::Unknown,
                        }
                    }
                }
                "initializer_pair" => {}
                _ => break outer,
            }
        };
        let declared = match base.kind() {
            "init_declarator" => outers.next(),
            _ => Some(base),
        };
        let ty = declared.and_then(|declared| declared.child_by_field_name("type"));
        // 配列の宣言なら、いちばん外側の `{}` は要素を並べる。
        let mut sizes = 1;
        let mut declarator = match base.kind() {
            "init_declarator" => base.child_by_field_name("declarator"),
            _ => ty.and_then(|ty| ty.child_by_field_name("declarator")),
        };
        while let Some(one) = declarator {
            sizes += usize::from(one.kind().ends_with("array_declarator"));
            declarator = one.child_by_field_name("declarator");
        }
        let ty = ty.filter(|_| lists + elements == sizes);
        Holder::followed(ty.and_then(|ty| self.type_name(ty)), steps)
    }

    fn visit(&mut self, node: Node<'t>, is_wanted: &dyn Fn(&str) -> bool, file: &mut File) {
        let field = |name| node.child_by_field_name(name);
        let source = self.source;
        let mut add = |name: Node<'_>, holder: Holder| {
            file.uses.push(Found::value(name, source, holder));
        };
        match node.kind() {
            "field_expression" => {
                let name = field("field").filter(|name| is_wanted(self.text(*name)));
                if let (Some(name), Some(value)) = (name, field("argument")) {
                    let holder = self.holder(value);
                    add(name, holder);
                }
            }
            "qualified_identifier" => {
                let name = field("name").filter(|name| is_wanted(self.text(*name)));
                if let Some(name) = name.filter(|name| name.kind() == "identifier") {
                    let scope = field("scope");
                    let scope = scope.map(|one| one.child_by_field_name("name").unwrap_or(one));
                    let scope = scope.map(|scope| self.text(scope).to_owned());
                    add(name, scope.map_or(Holder::Unknown, Holder::Type));
                }
            }
            "field_designator" => {
                if let Some(name) = children(node).first().copied()
                    && is_wanted(self.text(name))
                {
                    let holder = self.initialized();
                    add(name, holder);
                }
            }
            "offsetof_expression" => {
                let ty = field("type").and_then(|ty| self.type_name(ty));
                if let Some(name) = field("member").filter(|name| is_wanted(self.text(*name))) {
                    add(name, ty.map_or(Holder::Unknown, Holder::Type));
                }
            }
            "preproc_def" | "preproc_function_def" => {
                if let Some(name) = field("name").filter(|name| is_wanted(self.text(*name))) {
                    let name = self.text(name).to_owned();
                    file.holders.push(Held::value(String::new(), name));
                }
            }
            "identifier" if is_wanted(self.text(node)) => {
                let Some(parent) = self.ancestors.last().copied() else {
                    return;
                };
                let name = self.text(node).to_owned();
                let is_declared = parent.kind().ends_with("_declarator")
                    && parent.child_by_field_name("value") != Some(node)
                    && parent.child_by_field_name("size") != Some(node)
                    || parent.kind().starts_with("preproc_")
                        && parent.child_by_field_name("name") == Some(node)
                    || matches!(
                        parent.kind(),
                        "enumerator" | "parameter_declaration" | "qualified_identifier"
                    ) && parent.child_by_field_name("value") != Some(node)
                    || parent.kind() == "declaration";
                if is_declared {
                    // ファイルの直下の宣言は、列挙子の代わりになりうる。
                    if self.function().is_none() && parent.kind() != "qualified_identifier" {
                        file.holders.push(Held::value(String::new(), name));
                    }
                    return;
                }
                if self.variable(&name).is_some() {
                    return;
                }
                if let Some(own) = self.own_type() {
                    add(node, Holder::Type(own));
                }
                add(node, Holder::Global);
            }
            _ => {}
        }
    }
}
