//! 対象型の参照を、値を受ける三種の宣言だけへ分類する。

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Primitive {
    String,
    Number,
    Boolean,
    BigInt,
    Void,
}
impl Primitive {
    pub(super) fn read(node: Node<'_>, source: &str) -> Option<Self> {
        if node.kind() != "predefined_type" {
            return None;
        }
        Some(match text(node, source)? {
            "string" => Self::String,
            "number" => Self::Number,
            "boolean" => Self::Boolean,
            "bigint" => Self::BigInt,
            "void" => Self::Void,
            _ => return None,
        })
    }
    pub(super) fn accepts(self, node: Node<'_>, source: &str) -> bool {
        match (self, node.kind()) {
            (Self::String, "string") => decode::string(node, source).is_some(),
            (Self::Boolean, "true" | "false") => true,
            (Self::Number, "number") => {
                text(node, source).is_some_and(|number| !number.ends_with('n'))
            }
            (Self::BigInt, "number") => {
                text(node, source).is_some_and(|number| number.ends_with('n'))
            }
            (Self::Number | Self::BigInt, "unary_expression") => {
                node.child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == "-")
                    && node
                        .child_by_field_name("argument")
                        .is_some_and(|argument| self.accepts(argument, source))
            }
            _ => false,
        }
    }
}
#[derive(Clone)]
pub(super) struct Binding {
    pub(super) path: String,
    pub(super) name: String,
    pub(super) scope: Span,
    pub(super) declaration: Span,
}
pub(super) struct Record {
    pub(super) site: Site,
    pub(super) primitive: Primitive,
}
pub(super) struct Consumer {
    /// 呼び出し側の名前が `value_owner` で解決される先。関数の中の関数宣言は、宣言のある
    /// 関数の本体の範囲になる。
    pub(super) site: Site,
    /// 宣言そのもの (`function_declaration` か、矢印関数を値に持つ `variable_declarator`)。
    pub(super) declaration: Span,
    pub(super) positions: BTreeSet<usize>,
    pub(super) arity: usize,
    pub(super) result: Primitive,
}
impl Consumer {
    /// `path` の `node` が受け口の宣言の名前か (利用ではない)。
    pub(super) fn declares(&self, node: Node<'_>, path: &str) -> bool {
        path == self.site.path
            && node.parent().is_some_and(|parent| {
                span(parent) == self.declaration
                    && parent.child_by_field_name("name").map(span) == Some(span(node))
            })
    }
}
pub(super) struct Projection {
    pub(super) object: Site,
    pub(super) field: String,
    pub(super) other_fields_optional: bool,
}

pub(super) struct Plan {
    pub(super) projection: Option<Projection>,
    pub(super) target: Site,
    pub(super) records: Vec<Record>,
    pub(super) arrays: Vec<Site>,
    pub(super) producers: Vec<Site>,
    pub(super) consumers: Vec<Consumer>,
    pub(super) bindings: Vec<Binding>,
}

pub(super) fn collect(
    inventory: &inventory::Inventory,
    site: &CompatibleModSite<'_>,
    removal: &shape::Removal,
) -> Option<Plan> {
    collect_slots(inventory, site, &removal.kept, false)
}

pub(super) fn collect_addition(
    inventory: &inventory::Inventory,
    site: &CompatibleModSite<'_>,
    values: &BTreeSet<String>,
) -> Option<Plan> {
    collect_slots(inventory, site, values, true)
}

fn collect_slots(
    inventory: &inventory::Inventory,
    site: &CompatibleModSite<'_>,
    values: &BTreeSet<String>,
    addition: bool,
) -> Option<Plan> {
    let source = inventory.source(site.new_path)?;
    let declaration = shape::declaration(inventory.root(site.new_path)?, source, site.name)?;
    let mut plan = Plan {
        projection: None,
        target: Site {
            path: site.new_path.to_owned(),
            name: site.name.to_owned(),
            span: span(declaration),
        },
        records: Vec::new(),
        arrays: Vec::new(),
        producers: Vec::new(),
        consumers: Vec::new(),
        bindings: Vec::new(),
    };
    let target = plan.target.clone();
    visit_type_uses(inventory, &target, |path, node| {
        if addition
            && let Some(property) = node
                .parent()?
                .parent()
                .filter(|p| p.kind() == "property_signature")
        {
            if plan.projection.is_some() {
                return None;
            }
            plan.projection = Some(optional_field(inventory, path, node, property)?);
            return Some(());
        }
        let record = if let Some(declarator) = carrier_declaration(node) {
            Some(record_slot(inventory, path, declarator, node, values)?)
        } else if addition && let Some(parent) = record_satisfies_expression(node) {
            Some(satisfies_record_slot(
                inventory, path, parent, node, values,
            )?)
        } else {
            None
        };
        if let Some(record) = record {
            if addition && values.contains("__proto__") {
                return None;
            }
            if !plan
                .records
                .iter()
                .any(|previous| previous.site == record.site)
            {
                plan.records.push(record);
            }
        } else if addition && node.parent()?.kind() == "array_type" {
            let producer =
                super::addition::array_producer(inventory, path, node, &plan.target, values)?;
            if !plan.producers.contains(&producer) {
                plan.producers.push(producer);
            }
        } else if !addition && let Some(declarator) = array_declaration(node) {
            let array = array_slot(inventory, path, declarator, values)?;
            if !plan.arrays.contains(&array) {
                plan.arrays.push(array);
            }
        } else {
            consumer_slot(
                inventory,
                path,
                parameter_type_use(node)?,
                &target,
                &mut plan,
            )?;
        }
        Some(())
    })?;
    if let Some(projection) = &plan.projection {
        // オブジェクトの引数を union の値そのものと同じ受け口に混ぜない。
        if !plan.records.is_empty() || !plan.consumers.is_empty() || !plan.producers.is_empty() {
            return None;
        }
        let object = projection.object.clone();
        visit_type_uses(inventory, &object, |path, node| {
            let parameter = parameter_type_use(node)?;
            if only(parameter.parent()?) != Some(parameter) {
                return None;
            }
            consumer_slot(inventory, path, parameter, &object, &mut plan)
        })?;
    }
    (!plan.records.is_empty() || !plan.arrays.is_empty() || !plan.consumers.is_empty())
        .then_some(plan)
}

fn visit_type_uses(
    inventory: &inventory::Inventory,
    target: &Site,
    mut visit: impl FnMut(&str, Node<'_>) -> Option<()>,
) -> Option<()> {
    let names = BTreeSet::from([target.name.clone()]);
    for (path, file) in inventory.relevant(&names) {
        let root = inventory.root(path)?;
        for node in nodes(root) {
            if !crate::engine::js_occurrence::identifier_kind(node.kind()) {
                continue;
            }
            let name = text(node, &file.source)?;
            if name.contains('\\') {
                if decode::identifier(name).as_deref() == Some(target.name.as_str()) {
                    return None;
                }
                continue;
            }
            if name != target.name {
                continue;
            }
            let owner = type_owner(inventory, path, node, &target.name)?;
            if owner != *target {
                continue;
            }
            if path == target.path
                && node.parent().is_some_and(|owner| {
                    span(owner) == target.span && owner.child_by_field_name("name") == Some(node)
                })
            {
                continue;
            }
            if enclosing_import(node).is_some() {
                continue;
            }
            let inventory::Kind::Source(LangId::Typescript | LangId::Tsx) = file.kind else {
                return None;
            };
            if node.kind() != "type_identifier" {
                return None;
            }
            visit(path, node)?;
        }
    }
    Some(())
}

fn parameter_type_use(node: Node<'_>) -> Option<Node<'_>> {
    let annotation = node
        .parent()
        .filter(|p| p.kind() == "type_annotation" && only(*p) == Some(node))?;
    annotation.parent().filter(|p| {
        p.kind() == "required_parameter" && p.child_by_field_name("type") == Some(annotation)
    })
}

fn optional_field(
    inventory: &inventory::Inventory,
    path: &str,
    alias: Node<'_>,
    property: Node<'_>,
) -> Option<Projection> {
    let source = inventory.source(path)?;
    let body = property.parent()?;
    let object = body.parent()?;
    let key = property.child_by_field_name("name")?;
    let field = text(key, source)?;
    if object.kind() != "interface_declaration"
        || object.child_by_field_name("body") != Some(body)
        || object.child_by_field_name("type_parameters").is_some()
        || children(object)
            .iter()
            .any(|n| n.kind() == "extends_type_clause")
        || !token(property, "?")
        || only(property.child_by_field_name("type")?) != Some(alias)
        || key.kind() != "property_identifier"
        || !plain_name(field)
        || super::super::ts_required_members::INHERITED_NAMES.contains(&field)
    {
        return None;
    }
    let mut keys = BTreeSet::new();
    let mut other_fields_optional = true;
    for member in children(body) {
        let name = member.child_by_field_name("name")?;
        if member.kind() != "property_signature"
            || name.kind() != "property_identifier"
            || !plain_name(text(name, source)?)
            || !keys.insert(text(name, source)?)
        {
            return None;
        }
        other_fields_optional &= member == property || token(member, "?");
    }
    let site = root_site(
        inventory,
        path,
        text(object.child_by_field_name("name")?, source)?,
        true,
        false,
    )?;
    (span(object) == site.span).then(|| Projection {
        object: site,
        field: field.to_owned(),
        other_fields_optional,
    })
}

pub(super) fn nodes(root: Node<'_>) -> Vec<Node<'_>> {
    let mut result = Vec::new();
    let _ = crate::engine::tree_walk::walk_preorder(root, Children::Named, |node, _| {
        result.push(node);
        std::ops::ControlFlow::<(), _>::Continue(crate::engine::tree_walk::Walk::Descend)
    });
    result
}

pub(super) fn enclosing_import(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..MAX_DEPTH {
        if node.kind() == "import_statement" {
            return Some(node);
        }
        node = node.parent()?;
    }
    None
}

pub(super) fn module(inventory: &inventory::Inventory, from: &str, spec: &str) -> Option<String> {
    inventory.caller_resolution_is_plain(from)?;
    let normalized = super::super::removed_attribution::normalize_relative_specifier(from, spec)?;
    let candidates = super::super::removed_attribution::relative_import_candidates(from, spec)?;
    // 明示の実装 source (`./x.ts` など) は exact path だけを肯定する。TypeScript は無ければ
    // 同じ名前の宣言や JS へ進むが、所有元の証明ではそれを当てにしない。
    let explicit_source = matches!(
        std::path::Path::new(&normalized)
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("ts" | "tsx" | "mts" | "cts")
    );
    let existing = candidates
        .into_iter()
        .filter(|candidate| !explicit_source || *candidate == normalized)
        .filter(|candidate| inventory.dir.join(candidate).is_file())
        .collect::<Vec<_>>();
    let [target] = existing.as_slice() else {
        return None;
    };
    let mut alternatives = preceding_alternatives(&normalized);
    alternatives.retain(|alternative| alternative != target);
    inventory.alternative_inputs_are_absent(&alternatives)?;
    let target_path = std::path::Path::new(target);
    if target_path.parent() == Some(std::path::Path::new(&normalized)) {
        inventory.directory_index_is_plain(target)?;
    }
    inventory
        .files
        .get(target)
        .filter(|file| matches!(file.kind, inventory::Kind::Source(_)))?;
    Some(target.clone())
}

/// TS の解決順で共有候補より先に試され得る入力を、所有元の肯定前に監査する。
fn preceding_alternatives(normalized: &str) -> Vec<String> {
    for (suffix, implementations) in [
        (".d.ts", &["ts", "tsx"][..]),
        (".d.mts", &["mts"][..]),
        (".d.cts", &["cts"][..]),
    ] {
        if let Some(stem) = normalized.strip_suffix(suffix) {
            return implementations
                .iter()
                .map(|extension| format!("{stem}.{extension}"))
                .collect();
        }
    }
    let extension = std::path::Path::new(normalized)
        .extension()
        .and_then(|extension| extension.to_str());
    // 明示の実装 source は exact path が第一。存在しなければ共有候補も成功しない。
    if matches!(extension, Some("ts" | "tsx" | "mts" | "cts")) {
        return Vec::new();
    }
    let javascript = matches!(extension, Some("js" | "jsx" | "mjs" | "cjs"));
    let stem = if javascript {
        normalized
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .unwrap_or(normalized)
    } else {
        normalized
    };
    const SOURCE_SUFFIXES: [&str; 7] = ["ts", "tsx", "mts", "cts", "d.ts", "d.mts", "d.cts"];
    let index = if normalized.is_empty() {
        "index".to_owned()
    } else {
        format!("{normalized}/index")
    };
    let package = if normalized.is_empty() {
        "package.json".to_owned()
    } else {
        format!("{normalized}/package.json")
    };
    let mut alternatives = SOURCE_SUFFIXES
        .map(|extension| format!("{stem}.{extension}"))
        .to_vec();
    if javascript {
        // node10/classic は拡張子を残した TS source を、JS source より先に調べる。
        alternatives.extend(SOURCE_SUFFIXES.map(|extension| format!("{normalized}.{extension}")));
    } else if let Some((stem, extension)) = normalized.rsplit_once('.')
        && !extension.contains('/')
    {
        alternatives.push(format!("{stem}.d.{extension}.ts"));
    }
    alternatives.extend(SOURCE_SUFFIXES.map(|extension| format!("{index}.{extension}")));
    alternatives.push(package);
    alternatives.sort();
    alternatives.dedup();
    alternatives
}

fn imported(
    inventory: &inventory::Inventory,
    path: &str,
    statement: Node<'_>,
    name: &str,
    value: bool,
) -> Option<String> {
    let source = inventory.source(path)?;
    if statement.parent()?.kind() != "program" || (value && token(statement, "type")) {
        return None;
    }
    let specifiers = nodes(statement)
        .into_iter()
        .filter(|node| {
            node.kind() == "import_specifier"
                && node
                    .child_by_field_name("name")
                    .and_then(|node| text(node, source))
                    == Some(name)
        })
        .collect::<Vec<_>>();
    let [specifier] = specifiers.as_slice() else {
        return None;
    };
    if specifier.child_by_field_name("alias").is_some() || (value && token(*specifier, "type")) {
        return None;
    }
    let literal = statement.child_by_field_name("source")?;
    let raw = text(literal, source)?;
    if raw.contains('\\') {
        return None;
    }
    module(inventory, path, &decode::string(literal, source)?)
}

pub(super) fn type_owner(
    inventory: &inventory::Inventory,
    path: &str,
    node: Node<'_>,
    name: &str,
) -> Option<Site> {
    let source = inventory.source(path)?;
    if let Some(statement) = enclosing_import(node) {
        let target = imported(inventory, path, statement, name, false)?;
        return root_site(inventory, &target, name, true, true);
    }
    match resolve_binding_scope(node, source.as_bytes(), name, Namespace::Type)? {
        (scope, ScopeBinding::TypeDeclaration) => {
            if scope.kind() == "program" {
                root_site(inventory, path, name, true, false)
            } else {
                Some(Site {
                    path: path.to_owned(),
                    name: name.to_owned(),
                    span: span(scope),
                })
            }
        }
        (_, ScopeBinding::Import(statement)) => {
            let target = imported(inventory, path, statement, name, false)?;
            root_site(inventory, &target, name, true, true)
        }
        _ => None,
    }
}

pub(super) fn value_owner(
    inventory: &inventory::Inventory,
    path: &str,
    node: Node<'_>,
    name: &str,
) -> Option<Site> {
    let source = inventory.source(path)?;
    if let Some(statement) = enclosing_import(node) {
        let target = imported(inventory, path, statement, name, true)?;
        return root_site(inventory, &target, name, false, true);
    }
    match resolve_binding_scope(node, source.as_bytes(), name, Namespace::Value)? {
        (scope, ScopeBinding::FunctionDeclaration) if scope.kind() == "program" => {
            root_site(inventory, path, name, false, false)
        }
        (_, ScopeBinding::Variable(declaration)) => Some(Site {
            path: path.to_owned(),
            name: name.to_owned(),
            span: span(declaration),
        }),
        (_, ScopeBinding::Import(statement)) => {
            let target = imported(inventory, path, statement, name, true)?;
            root_site(inventory, &target, name, false, true)
        }
        (scope, _) => Some(Site {
            path: path.to_owned(),
            name: name.to_owned(),
            span: span(scope),
        }),
    }
}

fn root_site(
    inventory: &inventory::Inventory,
    path: &str,
    name: &str,
    type_only: bool,
    require_export: bool,
) -> Option<Site> {
    let source = inventory.source(path)?;
    let root = inventory.root(path)?;
    let bindings =
        super::super::ts_const_arg::collect_bindings_named(root, source.as_bytes(), name);
    let [binding] = bindings.as_slice() else {
        return None;
    };
    let expected = if type_only {
        matches!(
            binding.kind(),
            "type_alias_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "class_declaration"
        )
    } else {
        matches!(
            binding.kind(),
            "function_declaration" | "variable_declarator" | "class_declaration"
        )
    };
    if !expected || outer_declaration(*binding).is_none() || (require_export && !exported(*binding))
    {
        return None;
    }
    Some(Site {
        path: path.to_owned(),
        name: name.to_owned(),
        span: span(*binding),
    })
}

pub(super) fn declared_site(
    inventory: &inventory::Inventory,
    path: &str,
    declaration: Node<'_>,
) -> Option<Site> {
    outer_declaration(declaration)?;
    let source = inventory.source(path)?;
    let name = text(declaration.child_by_field_name("name")?, source)?;
    if !plain_name(name) {
        return None;
    }
    let expected = root_site(inventory, path, name, false, false)?;
    (expected.span == span(declaration)).then_some(expected)
}

fn carrier_declaration(node: Node<'_>) -> Option<Node<'_>> {
    let arguments = node
        .parent()
        .filter(|parent| parent.kind() == "type_arguments")?;
    let generic = arguments
        .parent()
        .filter(|parent| parent.kind() == "generic_type")?;
    let annotation = generic
        .parent()
        .filter(|parent| parent.kind() == "type_annotation")?;
    let declaration = annotation
        .parent()
        .filter(|parent| parent.kind() == "variable_declarator")?;
    (declaration.child_by_field_name("type")?.id() == annotation.id()).then_some(declaration)
}

fn record_satisfies_expression(node: Node<'_>) -> Option<Node<'_>> {
    let arguments = node
        .parent()
        .filter(|node| node.kind() == "type_arguments")?;
    let generic = arguments
        .parent()
        .filter(|node| node.kind() == "generic_type")?;
    generic
        .parent()
        .filter(|node| node.kind() == "satisfies_expression")
}
fn array_declaration(mut node: Node<'_>) -> Option<Node<'_>> {
    node = node
        .parent()
        .filter(|parent| parent.kind() == "array_type")?;
    if node.parent()?.kind() == "readonly_type" {
        node = node.parent()?;
    }
    let annotation = node
        .parent()
        .filter(|parent| parent.kind() == "type_annotation")?;
    annotation
        .parent()
        .filter(|parent| parent.kind() == "variable_declarator")
}
pub(super) fn is_const(declaration: Node<'_>) -> bool {
    declaration
        .parent()
        .is_some_and(|parent| parent.kind() == "lexical_declaration" && token(parent, "const"))
}

fn record_slot(
    inventory: &inventory::Inventory,
    path: &str,
    declaration: Node<'_>,
    mode: Node<'_>,
    values: &BTreeSet<String>,
) -> Option<Record> {
    if !is_const(declaration) {
        return None;
    }
    let source = inventory.source(path)?;
    let generic = only(declaration.child_by_field_name("type")?)?;
    let object = declaration.child_by_field_name("value")?;
    let primitive = record_value_type(generic, object, mode, source, values)?;
    Some(Record {
        site: declared_site(inventory, path, declaration)?,
        primitive,
    })
}

fn satisfies_record_slot(
    inventory: &inventory::Inventory,
    path: &str,
    expression: Node<'_>,
    mode: Node<'_>,
    values: &BTreeSet<String>,
) -> Option<Record> {
    let declaration = expression
        .parent()
        .filter(|node| node.kind() == "variable_declarator")?;
    if !is_const(declaration)
        || declaration.child_by_field_name("type").is_some()
        || declaration.child_by_field_name("value") != Some(expression)
    {
        return None;
    }
    let children = children(expression);
    let [object, generic] = children.as_slice() else {
        return None;
    };
    let primitive = record_value_type(*generic, *object, mode, inventory.source(path)?, values)?;
    Some(Record {
        site: declared_site(inventory, path, declaration)?,
        primitive,
    })
}

fn record_value_type(
    generic: Node<'_>,
    object: Node<'_>,
    mode: Node<'_>,
    source: &str,
    values: &BTreeSet<String>,
) -> Option<Primitive> {
    if generic.kind() != "generic_type"
        || generic
            .child_by_field_name("name")
            .and_then(|node| text(node, source))
            != Some("Record")
    {
        return None;
    }
    let arguments = children(generic.child_by_field_name("type_arguments")?);
    let [key, value] = arguments.as_slice() else {
        return None;
    };
    if span(*key) != span(mode) {
        return None;
    }
    let primitive = Primitive::read(*value, source)?;
    if primitive == Primitive::Void || object.kind() != "object" {
        return None;
    }
    let mut keys = BTreeSet::new();
    for member in children(object) {
        if member.kind() != "pair" {
            return None;
        }
        let key = member.child_by_field_name("key")?;
        let name = match key.kind() {
            "property_identifier" => text(key, source)?.to_owned(),
            "string" => decode::string(key, source)?,
            _ => return None,
        };
        if text(key, source)?.contains('\\')
            || !keys.insert(name)
            || !primitive.accepts(member.child_by_field_name("value")?, source)
        {
            return None;
        }
    }
    (keys == *values).then_some(primitive)
}
fn array_slot(
    inventory: &inventory::Inventory,
    path: &str,
    declaration: Node<'_>,
    values: &BTreeSet<String>,
) -> Option<Site> {
    if !is_const(declaration) {
        return None;
    }
    let source = inventory.source(path)?;
    let array = declaration.child_by_field_name("value")?;
    literal_array(array, source, values)?;
    declared_site(inventory, path, declaration)
}

pub(super) fn literal_array(
    array: Node<'_>,
    source: &str,
    values: &BTreeSet<String>,
) -> Option<()> {
    if array.kind() != "array" {
        return None;
    }
    let mut expect = true;
    let mut cursor = array.walk();
    for node in array.children(&mut cursor) {
        match node.kind() {
            "[" | "]" | "comment" => {}
            "," => {
                if expect {
                    return None;
                }
                expect = true;
            }
            "string" => {
                if !values.contains(&decode::string(node, source)?) {
                    return None;
                }
                expect = false;
            }
            _ => return None,
        }
    }
    Some(())
}
fn consumer_slot(
    inventory: &inventory::Inventory,
    path: &str,
    parameter: Node<'_>,
    target: &Site,
    plan: &mut Plan,
) -> Option<()> {
    let function = parameter
        .parent()
        .filter(|parent| parent.kind() == "formal_parameters")?
        .parent()?;
    if function.child_by_field_name("type_parameters").is_some()
        || token(function, "async")
        || token(function, "*")
        || function.child_by_field_name("body").is_none()
    {
        return None;
    }
    // 対象の型の引数が複数ある関数は、最初の引数で全引数を登録済み。走査をやり直さない。
    let declaration = if function.kind() == "arrow_function" {
        function.parent()?
    } else {
        function
    };
    if plan
        .consumers
        .iter()
        .any(|consumer| consumer.site.path == path && consumer.declaration == span(declaration))
    {
        return Some(());
    }
    let source = inventory.source(path)?;
    let (site, declaration) = consumer_site(inventory, path, function, source)?;
    // `arguments` は、追跡する引数の名前を使わずにその値を読み出せる。
    if reads_arguments(function, source) {
        return None;
    }
    let result = Primitive::read(only(function.child_by_field_name("return_type")?)?, source)?;
    let parameters = children(function.child_by_field_name("parameters")?);
    let mut names = BTreeSet::new();
    let mut positions = BTreeSet::new();
    for (index, param) in parameters.iter().enumerate() {
        let name = param.child_by_field_name("pattern")?;
        if param.kind() != "required_parameter"
            || name.kind() != "identifier"
            || param.child_by_field_name("value").is_some()
            || !plain_name(text(name, source)?)
            || !names.insert(text(name, source)?)
        {
            return None;
        }
        let ty = only(param.child_by_field_name("type")?)?;
        if ty.kind() == "type_identifier" && text(ty, source)? == target.name {
            if type_owner(inventory, path, ty, &target.name)? != *target {
                return None;
            }
            positions.insert(index);
            let binding = Binding {
                path: path.to_owned(),
                name: text(name, source)?.to_owned(),
                scope: span(function),
                declaration: span(name),
            };
            if !plan.bindings.iter().any(|previous| {
                previous.path == binding.path && previous.declaration == binding.declaration
            }) {
                plan.bindings.push(binding);
            }
        } else if Primitive::read(ty, source).is_none_or(|primitive| primitive == Primitive::Void) {
            return None;
        }
    }
    if positions.is_empty() {
        return None;
    }
    if !plan.consumers.iter().any(|consumer| consumer.site == site) {
        plan.consumers.push(Consumer {
            site,
            declaration: span(declaration),
            positions,
            arity: parameters.len(),
            result,
        });
    }
    Some(())
}

const FUNCTION_LIKE_KINDS: &[&str] = &[
    "function_declaration",
    "function_expression",
    "arrow_function",
    "method_definition",
    "generator_function_declaration",
    "generator_function",
];

/// 受け口の関数の宣言と、呼び出し側の名前が `value_owner` で解決される先。ファイル直下の
/// 関数宣言と `const` に直接代入した矢印関数、関数の本体の直下にある同じ 2 つの形を扱う。
fn consumer_site<'t>(
    inventory: &inventory::Inventory,
    path: &str,
    function: Node<'t>,
    source: &str,
) -> Option<(Site, Node<'t>)> {
    match function.kind() {
        "function_declaration" => {
            if function.parent().is_some_and(|parent| {
                parent.kind() == "export_statement" && token(parent, "default")
            }) {
                return None;
            }
            if outer_declaration(function).is_some() {
                return Some((declared_site(inventory, path, function)?, function));
            }
            // 関数の中の関数宣言への参照は、宣言のある本体のブロックへ解決される。
            let block = function
                .parent()
                .filter(|parent| parent.kind() == "statement_block")?;
            let owner = function_body_owner(block)?;
            let name = text(function.child_by_field_name("name")?, source)?;
            if !plain_name(name) || !local_function_is_unique(owner, function, name, source) {
                return None;
            }
            let site = Site {
                path: path.to_owned(),
                name: name.to_owned(),
                span: span(block),
            };
            Some((site, function))
        }
        "arrow_function" => {
            let declarator = function.parent().filter(|parent| {
                parent.kind() == "variable_declarator"
                    && parent.child_by_field_name("value").map(span) == Some(span(function))
            })?;
            let name = declarator
                .child_by_field_name("name")
                .filter(|name| name.kind() == "identifier")?;
            // 変数の型注釈は、呼び出し側から見える引数の型を矢印関数の注釈から変えうる。
            if !is_const(declarator) || declarator.child_by_field_name("type").is_some() {
                return None;
            }
            if outer_declaration(declarator).is_some() {
                return Some((declared_site(inventory, path, declarator)?, declarator));
            }
            let block = declarator
                .parent()?
                .parent()
                .filter(|parent| parent.kind() == "statement_block")?;
            function_body_owner(block)?;
            let name = text(name, source)?;
            plain_name(name).then(|| {
                let site = Site {
                    path: path.to_owned(),
                    name: name.to_owned(),
                    span: span(declarator),
                };
                (site, declarator)
            })
        }
        _ => None,
    }
}

/// `block` を本体に持つ関数。
fn function_body_owner(block: Node<'_>) -> Option<Node<'_>> {
    block.parent().filter(|owner| {
        FUNCTION_LIKE_KINDS.contains(&owner.kind())
            && owner.child_by_field_name("body").map(span) == Some(span(block))
    })
}

/// 関数の本体の直下の関数宣言 `declaration` が、`owner` の中で `name` の唯一の束縛か。
/// 引数 (既定値の式の中の出現を含む。既定値の式から本体の宣言は見えない)、巻き上げられる
/// `var`、ほかの宣言と overload、ループと catch の束縛があれば、参照の解決を確かめられない。
fn local_function_is_unique(
    owner: Node<'_>,
    declaration: Node<'_>,
    name: &str,
    source: &str,
) -> bool {
    let in_parameters = ["parameters", "parameter"].iter().any(|field| {
        owner.child_by_field_name(field).is_some_and(|parameters| {
            any_node(parameters, Children::Named, |node| {
                crate::engine::js_occurrence::identifier_kind(node.kind())
                    && text(node, source) == Some(name)
            })
        })
    });
    let Some(body) = owner.child_by_field_name("body") else {
        return false;
    };
    let conflict = crate::engine::tree_walk::walk_preorder(body, Children::Named, |node, _| {
        if node.id() == declaration.id() {
            return std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Skip);
        }
        let declares = match node.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "function_signature"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module" => node
                .child_by_field_name("name")
                .is_some_and(|declared| text(declared, source) == Some(name)),
            // 分割代入の既定値の式 (`{ a = describe() }`) は束縛ではないので数えない。
            "variable_declarator" => node.child_by_field_name("name").is_some_and(|pattern| {
                crate::engine::js_scope::pattern_binds_name(pattern, source.as_bytes(), name)
            }),
            "for_in_statement" => node.child_by_field_name("left").is_some_and(|pattern| {
                crate::engine::js_scope::pattern_binds_name(pattern, source.as_bytes(), name)
            }),
            "catch_clause" => node
                .child_by_field_name("parameter")
                .is_some_and(|pattern| {
                    crate::engine::js_scope::pattern_binds_name(pattern, source.as_bytes(), name)
                }),
            _ => false,
        };
        if declares {
            return std::ops::ControlFlow::Break(());
        }
        // 入れ子の関数の内側の束縛は、その関数のもの。
        if node.id() != body.id() && FUNCTION_LIKE_KINDS.contains(&node.kind()) {
            return std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Skip);
        }
        std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
    });
    !in_parameters && conflict.is_continue()
}

/// 関数 (その中の矢印関数を含む) が `arguments` を読むか。矢印関数の `arguments` は外側の
/// 関数のものなので、入れ子の通常の関数の内側だけを除く。メソッドの計算名は外側で評価される
/// ので、メソッドを除くときも計算名は調べる。
fn reads_arguments(function: Node<'_>, source: &str) -> bool {
    let Some(body) = function.child_by_field_name("body") else {
        return true;
    };
    let names_arguments = |node: Node<'_>| {
        matches!(node.kind(), "identifier" | "shorthand_property_identifier")
            && text(node, source).is_some_and(|name| {
                name == "arguments"
                    || (name.contains('\\')
                        && decode::identifier(name).as_deref() == Some("arguments"))
            })
    };
    crate::engine::tree_walk::walk_preorder(body, Children::Named, |node, _| {
        if names_arguments(node) {
            return std::ops::ControlFlow::Break(());
        }
        if node.id() != body.id()
            && FUNCTION_LIKE_KINDS.contains(&node.kind())
            && node.kind() != "arrow_function"
        {
            // 計算名と引数のデコレータは、入れ子の関数の外 (この関数の中) で評価される。
            let computed_name = node
                .child_by_field_name("name")
                .filter(|name| name.kind() == "computed_property_name");
            let decorated = node
                .child_by_field_name("parameters")
                .is_some_and(|parameters| {
                    any_node(parameters, Children::Named, |inner| {
                        inner.kind() == "decorator"
                            && any_node(inner, Children::Named, names_arguments)
                    })
                });
            if decorated
                || computed_name
                    .is_some_and(|name| any_node(name, Children::Named, names_arguments))
            {
                return std::ops::ControlFlow::Break(());
            }
            return std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Skip);
        }
        std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
    })
    .is_break()
}

#[cfg(test)]
mod alternative_tests {
    use super::*;
    #[test]
    fn literal_union_preceding_inputs_keep_root_relative_paths() {
        let alternatives = preceding_alternatives("");
        assert!(alternatives.contains(&"index.d.ts".to_owned()));
        assert!(alternatives.contains(&"package.json".to_owned()));
        assert!(
            alternatives
                .iter()
                .all(|alternative| !std::path::Path::new(alternative).is_absolute())
        );
    }
}
