//! フィールドを追加した型の既存の Vec を借りる反復子の証明 (Issue #751)。
use super::*;
use tree_sitter::Node;

type Position = (usize, usize);

#[derive(Clone, Default)]
pub(super) struct Candidates {
    target: Vec<String>,
    by_module: HashMap<Vec<String>, (String, Methods)>,
}

impl Candidates {
    pub(super) fn merge(&mut self, other: Self) {
        self.target.extend(other.target);
        self.by_module.extend(other.by_module);
    }

    pub(super) fn scan(
        &mut self,
        root: Node<'_>,
        source: &[u8],
        path: &str,
        file: &FilePlacement<'_>,
    ) {
        let Some([module]) = file.modules.as_deref() else {
            return;
        };
        // lib.rs が外部 mod を一つ宣言するだけなら、子の外に impl やマクロはない。
        // ファイルの読み取り順に依存しないよう、候補と照合する経路を別々に持つ。
        if module.is_empty() {
            let mut cursor = root.walk();
            let mut items = root
                .named_children(&mut cursor)
                .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"));
            if let Some(item) = items.next()
                && item.kind() == "mod_item"
                && item.child_by_field_name("body").is_none()
                && items.next().is_none()
                && let Some(name) = item
                    .child_by_field_name("name")
                    .and_then(|n| text(n, source))
            {
                self.target.push(name.trim_start_matches("r#").to_owned());
                return;
            }
        } else if module.len() != 1 || file.index.is_none() {
            return;
        }
        if let Some(methods) = Methods::read(root, source) {
            self.by_module
                .insert(module.clone(), (path.to_owned(), methods));
        }
    }
}

#[derive(Clone, Default)]
struct Methods {
    fields: HashMap<String, (blake3::Hash, Vec<blake3::Hash>)>,
    iterators: HashMap<String, (String, Position)>,
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    node.utf8_text(source).ok()
}

fn scalar(name: &str) -> bool {
    matches!(
        name,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "bool"
            | "char"
            | "f32"
            | "f64"
    )
}

fn type_argument<'t>(node: Node<'t>, source: &[u8], name: &str) -> Option<Node<'t>> {
    if node.kind() != "generic_type" || text(node.child_by_field_name("type")?, source)? != name {
        return None;
    }
    let args = node.child_by_field_name("type_arguments")?;
    (args.named_child_count() == 1)
        .then(|| args.named_child(0))
        .flatten()
}

// bool や usize も型の束縛で隠れる。呼び出し元で、候補全体について名前の衝突を先に除く。
fn safe_type(node: Node<'_>, source: &[u8], records: &HashSet<&str>) -> bool {
    let mut pending = vec![node];
    while let Some(ty) = pending.pop() {
        let name = text(ty, source).unwrap_or("");
        match ty.kind() {
            "primitive_type" | "type_identifier"
                if scalar(name) || name == "String" || records.contains(name) => {}
            "unit_type" => {}
            "tuple_type" => pending.extend(ty.named_children(&mut ty.walk())),
            "array_type"
                if ty
                    .child_by_field_name("length")
                    .is_some_and(|n| n.kind() == "integer_literal") =>
            {
                let Some(element) = ty.child_by_field_name("element") else {
                    return false;
                };
                pending.push(element);
            }
            "generic_type" => {
                let Some(argument) = ["Vec", "Box", "Option"]
                    .into_iter()
                    .find_map(|base| type_argument(ty, source, base))
                else {
                    return false;
                };
                pending.push(argument);
            }
            _ => return false,
        }
    }
    true
}

fn fields(item: Node<'_>) -> Option<Vec<Node<'_>>> {
    if item.child_by_field_name("type_parameters").is_some() {
        return None;
    }
    let body = item.child_by_field_name("body")?;
    if body.kind() != "field_declaration_list" {
        return None;
    }
    body.named_children(&mut body.walk())
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        .map(|n| (n.kind() == "field_declaration").then_some(n))
        .collect()
}

fn safe_fields(fields: &[Node<'_>], source: &[u8], records: &HashSet<&str>) -> bool {
    fields.iter().all(|field| {
        field
            .child_by_field_name("type")
            .is_some_and(|ty| safe_type(ty, source, records))
    })
}

// 尾式のレシーバと引数を返す。型引数付きの呼び出し、UFCS、マクロなどは扱わない。
fn call<'t>(node: Node<'t>, name: &str, source: &[u8]) -> Option<(Node<'t>, Node<'t>)> {
    if node.kind() != "call_expression" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    if function.kind() != "field_expression"
        || text(function.child_by_field_name("field")?, source)? != name
    {
        return None;
    }
    Some((
        function.child_by_field_name("value")?,
        node.child_by_field_name("arguments")?,
    ))
}

// クロージャの比較を引数・その長さ・self のフィールド・リテラルに限定する。
// size_of::<Self>() や自作関数への依存を、receiver の型と一緒に除いてしまわないため。
fn simple_predicate(closure: Node<'_>, source: &[u8]) -> Option<()> {
    if closure.kind() != "closure_expression" {
        return None;
    }
    let parameters = closure.child_by_field_name("parameters")?;
    let parameter = parameters.named_child(0)?;
    if parameters.named_child_count() != 1 || parameter.kind() != "identifier" {
        return None;
    }
    let parameter = text(parameter, source)?;
    let body = closure.child_by_field_name("body")?;
    if body.kind() != "binary_expression"
        || !matches!(
            text(body.child_by_field_name("operator")?, source)?,
            "<" | "<=" | "==" | "!=" | ">=" | ">"
        )
    {
        return None;
    }
    for side in ["left", "right"] {
        let operand = body.child_by_field_name(side)?;
        match operand.kind() {
            "integer_literal" | "boolean_literal" | "char_literal" | "float_literal" => {}
            "identifier" if text(operand, source)? == parameter => {}
            "field_expression" if operand.child_by_field_name("value")?.kind() == "self" => {}
            "call_expression" => {
                let (receiver, arguments) = call(operand, "len", source)?;
                if arguments.named_child_count() != 0 || text(receiver, source)? != parameter {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

fn self_field<'s>(field: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    if field.kind() != "field_expression" || field.child_by_field_name("value")?.kind() != "self" {
        return None;
    }
    text(field.child_by_field_name("field")?, source)
}

// (0..self.flags.len()).filter(|&i| !self.flags[i]) で同じ Vec<bool> と添字を使う。
fn range_field<'s>(iter: Node<'_>, closure: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    let range = iter.named_child(0)?;
    if iter.kind() != "parenthesized_expression"
        || iter.named_child_count() != 1
        || range.kind() != "range_expression"
        || range.child_count() != 3
        || text(range.child(0)?, source)? != "0"
        || range.child(1)?.kind() != ".."
    {
        return None;
    }
    let (receiver, args) = call(range.child(2)?, "len", source)?;
    let field = self_field(receiver, source)?;
    if args.named_child_count() != 0 || closure.kind() != "closure_expression" {
        return None;
    }
    let params = closure.child_by_field_name("parameters")?;
    let pattern = params.named_child(0)?;
    let index = pattern.named_child(0)?;
    let body = closure.child_by_field_name("body")?;
    let access = body.named_child(0)?;
    if params.named_child_count() != 1
        || pattern.kind() != "reference_pattern"
        || pattern.named_child_count() != 1
        || index.kind() != "identifier"
        || body.kind() != "unary_expression"
        || body.child(0)?.kind() != "!"
        || access.kind() != "index_expression"
        || access.named_child_count() != 2
        || self_field(access.named_child(0)?, source)? != field
        || access.named_child(1)?.kind() != "identifier"
        || text(access.named_child(1)?, source)? != text(index, source)?
    {
        return None;
    }
    Some(field)
}

// &self だけを受け、既存の Vec の要素か添字を filter して返すメソッド。
fn iterator_field<'s>(item: Node<'_>, source: &'s [u8]) -> Option<(&'s str, &'s str)> {
    if item.kind() != "function_item"
        || item.child_by_field_name("type_parameters").is_some()
        || item
            .named_children(&mut item.walk())
            .any(|n| matches!(n.kind(), "function_modifiers" | "where_clause"))
    {
        return None;
    }
    let parameters = item.child_by_field_name("parameters")?;
    let receiver = parameters.named_child(0)?;
    if parameters.named_child_count() != 1
        || receiver.kind() != "self_parameter"
        || text(receiver, source)?
            .split_whitespace()
            .collect::<String>()
            != "&self"
    {
        return None;
    }
    let result = item.child_by_field_name("return_type")?;
    let result = if result.kind() == "bounded_type"
        && result.named_child_count() == 2
        && text(result.named_child(1)?, source)? == "'_"
    {
        result.named_child(0)?
    } else {
        result
    };
    if result.kind() != "abstract_type" {
        return None;
    }
    let binding = type_argument(result.child_by_field_name("trait")?, source, "Iterator")?;
    if binding.kind() != "type_binding"
        || text(binding.child_by_field_name("name")?, source)? != "Item"
    {
        return None;
    }
    let yielded = binding.child_by_field_name("type")?;
    let body = item.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let mut expressions = body
        .named_children(&mut cursor)
        .filter(|n| !matches!(n.kind(), "line_comment" | "block_comment"));
    let (iter, arguments) = call(expressions.next()?, "filter", source)?;
    if expressions.next().is_some() {
        return None;
    }
    if arguments.named_child_count() != 1 {
        return None;
    }
    let closure = arguments.named_child(0)?;
    if text(yielded, source)? == "usize" {
        return Some((range_field(iter, closure, source)?, "bool"));
    }
    if yielded.kind() != "reference_type" || yielded.named_child_count() != 1 {
        return None;
    }
    let element = text(yielded.child_by_field_name("type")?, source)?;
    if !scalar(element) && element != "String" {
        return None;
    }
    simple_predicate(closure, source)?;
    let (field, empty) = call(iter, "iter", source)?;
    if empty.named_child_count() != 0 {
        return None;
    }
    Some((self_field(field, source)?, element))
}

impl Methods {
    fn read(root: Node<'_>, source: &[u8]) -> Option<Self> {
        let mut methods = Vec::new();
        let mut records = HashMap::new();
        for item in root.named_children(&mut root.walk()) {
            match item.kind() {
                "impl_item"
                    if item.child_by_field_name("type_parameters").is_none()
                        && item.child_by_field_name("trait").is_none() =>
                {
                    let owner = item.child_by_field_name("type")?;
                    if owner.kind() != "type_identifier" {
                        continue;
                    }
                    let owner = text(owner, source)?;
                    let body = item.child_by_field_name("body")?;
                    for member in body.named_children(&mut body.walk()) {
                        if let Some((field, element)) = iterator_field(member, source) {
                            let name = text(member.child_by_field_name("name")?, source)?;
                            let start = member.start_position();
                            methods.push((owner, name, field, element, (start.row, start.column)));
                        }
                    }
                }
                "struct_item" => {
                    let name =
                        text(item.child_by_field_name("name")?, source)?.trim_start_matches("r#");
                    if PRELUDE_TYPES.contains(&name) || records.contains_key(name) {
                        return None;
                    }
                    records.insert(name, (item, fields(item)));
                }
                "attribute_item" | "line_comment" | "block_comment" | "function_item" => {}
                _ => return None,
            }
        }
        if methods.is_empty() {
            return None;
        }
        // 関数内の impl やマクロの展開も crate 全体に作用する。別の trait の iter/filter や
        // auto trait の明示的な impl、生成される型・属性の可能性を否定できない crate は証明しない。
        if any_node(root, Children::Named, |n| match n.kind() {
            "macro_invocation" | "macro_definition" | "inner_attribute_item" | "mod_item" => true,
            "impl_item" => n.child_by_field_name("trait").is_some(),
            "attribute_item" => known_attribute(n, source).is_none(),
            _ => false,
        }) {
            return None;
        }
        let empty = HashSet::new();
        let plain: HashSet<_> = records
            .iter()
            .filter_map(|(&name, (_, fields))| {
                safe_fields(fields.as_ref()?, source, &empty).then_some(name)
            })
            .collect();
        let receivers: HashSet<_> = methods.iter().map(|(owner, ..)| *owner).collect();
        let mut result = Self::default();
        let mut vectors = HashMap::new();
        for (owner, (item, fields)) in records {
            let Some(fields) = fields else { continue };
            if !receivers.contains(owner) || !safe_fields(&fields, source, &plain) {
                continue;
            }
            for field in &fields {
                if let Some(ty) = field
                    .child_by_field_name("type")
                    .and_then(|ty| type_argument(ty, source, "Vec"))
                {
                    let name = text(field.child_by_field_name("name")?, source)?;
                    vectors.insert((owner, name), text(ty, source)?);
                }
            }
            let header = item_fingerprint(item, source, None, item.child_by_field_name("body"));
            result.fields.insert(
                owner.to_owned(),
                (
                    header,
                    fields
                        .iter()
                        .map(|n| blake3::hash(&source[n.byte_range()]))
                        .collect(),
                ),
            );
        }
        for (owner, method, field, element, start) in methods {
            if vectors.get(&(owner, field)) == Some(&element) {
                result
                    .iterators
                    .insert(format!("{owner}.{method}"), (owner.to_owned(), start));
            }
        }
        (!result.iterators.is_empty()).then_some(result)
    }

    fn additions(&self, previous: &Self) -> BTreeMap<String, (String, [Position; 2])> {
        let owners: HashSet<_> = self
            .fields
            .iter()
            .filter_map(|(owner, (header, new))| {
                let (old_header, old) = previous.fields.get(owner)?;
                if old_header != header || new.len() <= old.len() {
                    return None;
                }
                let mut retained = old.iter().peekable();
                for field in new {
                    if retained.peek().is_some_and(|before| *before == field) {
                        retained.next();
                    }
                }
                retained.peek().is_none().then_some(owner.as_str())
            })
            .collect();
        self.iterators
            .iter()
            .filter_map(|(name, (owner, new))| {
                let (before, old) = previous.iterators.get(name)?;
                (owners.contains(owner.as_str()) && before == owner)
                    .then(|| (name.clone(), (owner.clone(), [*old, *new])))
            })
            .collect()
    }
}

pub(super) fn compare(
    old: &mut Snapshot,
    new: &mut Snapshot,
    library: Option<&LibraryVersions<'_>>,
    dependencies: Option<&HashSet<String>>,
) {
    let (Some(library), Some(deps), Some((old_path, previous)), Some((new_path, current))) = (
        library,
        dependencies,
        old.field_iterators
            .by_module
            .get(&old.field_iterators.target),
        new.field_iterators
            .by_module
            .get(&new.field_iterators.target),
    ) else {
        return;
    };
    if old_path != new_path
        || old.field_iterators.target != new.field_iterators.target
        || deps.iter().any(|name| {
            PRELUDE_TYPES.contains(&name.as_str()) || matches!(name.as_str(), "std" | "core")
        })
        || library.old.root_path() != library.new.root_path()
        || !old.confinable(Some(library.old.placements()))
        || !new.confinable(Some(library.new.placements()))
    {
        return;
    }
    let methods = current.additions(previous);
    if methods.is_empty() {
        return;
    }
    for (version, entries) in [&mut old.declarations, &mut new.declarations]
        .into_iter()
        .enumerate()
    {
        for ((path, ..), declarations) in entries {
            if path != new_path {
                continue;
            }
            let [declaration] = declarations.as_mut_slice() else {
                continue;
            };
            if let Some(function) = &mut declaration.public
                && let Some((owner, positions)) = methods.get(&function.name)
                && function.context.start == positions[version]
            {
                function.references.remove(owner);
            }
        }
    }
}
