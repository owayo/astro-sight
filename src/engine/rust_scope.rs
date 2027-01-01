//! impact 用の Rust 値束縛の証明。関数以外への名前解決は断定しない。

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use super::lexical_binding::LexicalBinding;
use super::refs::is_rust_shadowable_value_identifier_under;

const PATTERN_WRAPPERS: &[&str] = &[
    "tuple_pattern",
    "slice_pattern",
    "reference_pattern",
    "ref_pattern",
    "mut_pattern",
    "captured_pattern",
    "or_pattern",
];
const ITEM_BOUNDARIES: &[&str] = &[
    "impl_item",
    "trait_item",
    "mod_item",
    "const_item",
    "static_item",
    "const_block",
];
const OPAQUE_SCOPES: &[&str] = &[
    "for_expression",
    "match_expression",
    "match_arm",
    "let_condition",
    "let_chain",
];

/// 束縛を確かめる識別子の祖先のたどり方。tree-sitter の `Node::parent` は木の根から子を探して下り直すので、
/// 部分木の全ての識別子を確かめる走査は、持っている祖先の列でたどる (たどる先は同じ)。
#[derive(Clone, Copy)]
enum Ancestry<'a, 'tree> {
    /// `Node::parent` でたどる。
    Tree,
    /// `node` の祖先の列 (外側から親まで)。列の外は `Node::parent` でたどる。
    Path {
        node: Node<'tree>,
        ancestors: &'a [Node<'tree>],
    },
}

/// クロージャの引数と for のパターンの束縛の、本体での出現を束縛と証明する位置。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClosureUse {
    /// データとして使う位置 ([`data_position`]) だけ。impact の規則で、関数を渡されたクロージャの引数の
    /// 呼び出しなどを、型の推論で変化の届き得る影響先に残す (Issue #585・#700)。
    Data,
    /// どの位置も (呼び出しの関数の位置も)。名前がどの束縛を指すかだけを問う (Issue #698)。
    Any,
}

impl<'tree> Ancestry<'_, 'tree> {
    fn parent(self, child: Node<'tree>) -> Option<Node<'tree>> {
        if let Self::Path { node, ancestors } = self {
            let position = if child.id() == node.id() {
                Some(ancestors.len())
            } else {
                ancestors
                    .iter()
                    .rposition(|ancestor| ancestor.id() == child.id())
            };
            if let Some(position) = position.filter(|&position| position > 0) {
                return Some(ancestors[position - 1]);
            }
        }
        child.parent()
    }
}

#[derive(Default)]
struct BlockFacts {
    /// 宣言順の開始位置。参照ごとに前方の文を走査しない。
    lets: HashMap<String, Vec<LetBinding>>,
    functions: HashSet<String>,
    named_imports: HashSet<String>,
    barrier: bool,
    non_expression_macro_barrier: bool,
    // 呼び出し位置で新しい let を生成し得る文。既に終わった文は後の let を隠さない。
    dynamic_statements: Vec<usize>,
    has_dynamic_pattern: bool,
}

struct LetBinding {
    start: usize,
    declaration: usize,
    proven: bool,
    immutable_closure: bool,
    /// 単純な let mut から、同名のトークンを文マクロに渡すまで。
    mutable_until: Option<usize>,
    /// 初期化子が束縛と同じ名前のフィールドを読む (`let limit = h.limit;`)。フィールドに同じ名前の関数を
    /// 入れておけば (`Holder { limit }`)、束縛の呼び出しはその関数に着く (Issue #707)。
    field_carried: bool,
}

pub(crate) struct RustScopeIndex {
    blocks: HashMap<usize, BlockFacts>,
    parameters: HashMap<usize, HashSet<String>>,
    assignment_names: HashMap<usize, HashSet<String>>,
    /// 関数ごとの、同じ名前のフィールドを読む右辺を代入した名前 (`limit = h.limit;`)。呼び出しの位置だけを
    /// 確かめない ([`LetBinding::field_carried`] と同じ理由)。
    field_assigned_names: HashMap<usize, HashSet<String>>,
    for_pattern_names: HashMap<usize, HashSet<String>>,
    scoped_patterns: HashMap<usize, HashSet<String>>,
    closure_patterns: HashSet<usize>,
    /// 確かめられた for のパターンの束縛の位置。関数の項目はパターンに書けないので、関数を指さない (Issue #700)。
    for_patterns: HashSet<usize>,
    pattern_positions: HashSet<usize>,
    unknown_positions: HashSet<usize>,
    /// 非修飾の同名引数から値を移した let と、その左辺の ID。
    rebound_parameters: HashSet<usize>,
}

impl RustScopeIndex {
    /// 可視性の変更時に、非修飾名の由来になり得るローカルな宣言があるか。
    /// パターンは定数名とも競合するので、import の到達性は呼び出し側で別に確認する。
    pub(crate) fn has_lexical_name(&self, name: &str, site: Node<'_>, scopes: &[Node<'_>]) -> bool {
        let normalized = binding_name(name);
        let name = normalized.as_ref();
        if self.pattern_positions.contains(&site.id())
            || self.unknown_positions.contains(&site.id())
        {
            return true;
        }
        for &scope in scopes.iter().rev() {
            let names = match scope.kind() {
                "function_item" => {
                    return self
                        .parameters
                        .get(&scope.id())
                        .is_some_and(|p| p.contains(name));
                }
                "block" => {
                    if self
                        .blocks
                        .get(&scope.id())
                        .and_then(|b| b.lets.get(name))
                        .and_then(|b| b.first())
                        .is_some_and(|binding| binding.start <= site.start_byte())
                    {
                        return true;
                    }
                    continue;
                }
                "for_expression"
                    if field_contains(scope, "pattern", site)
                        || field_contains(scope, "body", site) =>
                {
                    self.for_pattern_names.get(&scope.id())
                }
                "closure_expression" => self.scoped_patterns.get(&scope.id()),
                "let_condition" if field_contains(scope, "pattern", site) => {
                    self.scoped_patterns.get(&scope.id())
                }
                "if_expression" | "while_expression"
                    if field_contains(scope, "consequence", site)
                        || field_contains(scope, "body", site) =>
                {
                    scope
                        .child_by_field_name("condition")
                        .and_then(|n| self.scoped_patterns.get(&n.id()))
                }
                kind if ITEM_BOUNDARIES.contains(&kind) => return false,
                _ => continue,
            };
            if names.is_some_and(|names| names.contains(name)) {
                return true;
            }
        }
        false
    }

    pub(crate) fn blocks_without_imports(&self, path: &[Node<'_>]) -> bool {
        path.iter()
            .filter_map(|node| self.blocks.get(&node.id()))
            .all(|block| !block.barrier && block.named_imports.is_empty())
    }
    /// walk の途中から呼ばれても、解析エラーと巻き上げ宣言を木全体で確認する。
    pub(crate) fn build(root: Node<'_>, source: &[u8]) -> Option<Self> {
        Self::with_data_initializers(root, source, &HashSet::new())
    }

    pub(crate) fn with_data_initializers(
        mut root: Node<'_>,
        source: &[u8],
        data: &HashSet<usize>,
    ) -> Option<Self> {
        while let Some(parent) = root.parent() {
            root = parent;
        }
        if root.has_error() {
            return None;
        }
        let mut index = Self {
            blocks: HashMap::new(),
            parameters: HashMap::new(),
            assignment_names: HashMap::new(),
            field_assigned_names: HashMap::new(),
            for_pattern_names: HashMap::new(),
            scoped_patterns: HashMap::new(),
            closure_patterns: HashSet::new(),
            for_patterns: HashSet::new(),
            pattern_positions: HashSet::new(),
            unknown_positions: HashSet::new(),
            rebound_parameters: HashSet::new(),
        };
        let mut function_bodies = HashMap::new();
        let mut cursor = root.walk();
        loop {
            let node = cursor.node();
            if node.is_missing() {
                return None;
            }
            match node.kind() {
                "closure_expression" => {
                    if let Some(params) = node.child_by_field_name("parameters") {
                        let mut names = HashSet::new();
                        let mut cursor = params.walk();
                        let mut known = true;
                        for param in params.named_children(&mut cursor) {
                            let pattern = param.child_by_field_name("pattern").unwrap_or(param);
                            if matches!(param.kind(), "attribute_item" | "macro_invocation")
                                || subtree_names(pattern, source).1
                            {
                                known = false;
                                break;
                            }
                            for target in pattern_targets(pattern) {
                                if let Ok(name) = target.utf8_text(source) {
                                    names.insert(binding_name(name).into_owned());
                                    index.closure_patterns.insert(target.id());
                                }
                            }
                        }
                        if known {
                            index.scoped_patterns.insert(node.id(), names);
                        }
                    }
                }
                "match_arm" | "let_condition" => {
                    if let Some(pattern) = node.child_by_field_name("pattern") {
                        let (names, opaque) = subtree_names(pattern, source);
                        if !opaque && names.iter().all(|name| name.is_ascii()) {
                            index.scoped_patterns.insert(node.id(), names);
                        }
                    }
                }
                // let chain (`if let P = v && cond && let Q = w`) の束縛は、鎖の後ろの条件と本体に届く。どの let の
                // パターンも確かめられるときだけ、鎖が束縛し得る名前の和を持つ。本体の名前が鎖の束縛か
                // (`has_lexical_name`) と、鎖のどの let も束縛しない名前を鎖の値と式から外側へ解決するとき
                // (`resolve_inner`) に使う。
                "let_chain" => {
                    let mut names = HashSet::new();
                    let mut known = true;
                    let mut children = node.walk();
                    for condition in node
                        .named_children(&mut children)
                        .filter(|child| child.kind() == "let_condition")
                    {
                        let Some(pattern) = condition.child_by_field_name("pattern") else {
                            known = false;
                            break;
                        };
                        let (bound, opaque) = subtree_names(pattern, source);
                        if opaque || !bound.iter().all(|name| name.is_ascii()) {
                            known = false;
                            break;
                        }
                        names.extend(bound);
                    }
                    if known {
                        index.scoped_patterns.insert(node.id(), names);
                    }
                }
                "assignment_expression" => {
                    if let (Some(left), Some(right)) = (
                        node.child_by_field_name("left"),
                        node.child_by_field_name("right"),
                    ) {
                        // tuple/field を含む代入も、同名依存があれば束縛を証明しない。右辺のフィールドの
                        // 名前は外側の名前を指さないので、呼び出しの位置だけを確かめない (Issue #707)。
                        let left_names = subtree_names(left, source).0;
                        let right = value_names(right, source);
                        let (names, carried): (HashSet<_>, HashSet<_>) = (
                            left_names
                                .iter()
                                .filter(|name| right.names.contains(*name))
                                .cloned()
                                .collect(),
                            left_names
                                .iter()
                                .filter(|name| right.fields.contains(*name))
                                .cloned()
                                .collect(),
                        );
                        if (!names.is_empty() || !carried.is_empty())
                            && let Some(function) = enclosing_function(node)
                        {
                            index
                                .assignment_names
                                .entry(function.id())
                                .or_default()
                                .extend(names);
                            index
                                .field_assigned_names
                                .entry(function.id())
                                .or_default()
                                .extend(carried);
                        }
                    }
                }
                "block" => {
                    let facts = index.block_facts(node, source, data);
                    index.blocks.insert(node.id(), facts);
                    if let Some(function) = function_bodies.remove(&node.id()) {
                        index.record_parameter_rebindings(function, node, source);
                    }
                }
                "for_expression" => {
                    if let Some(pattern) = node.child_by_field_name("pattern") {
                        let (names, has_macro) = subtree_names(pattern, source);
                        if !has_macro && names.iter().all(|name| name.is_ascii()) {
                            index
                                .for_patterns
                                .extend(pattern_targets(pattern).iter().map(Node::id));
                            index.for_pattern_names.insert(node.id(), names);
                        }
                    }
                }
                "function_item" => {
                    if let Some(body) = node.child_by_field_name("body") {
                        function_bodies.insert(body.id(), node);
                    }
                    let mut names = HashSet::new();
                    if let Some(parameters) = node.child_by_field_name("parameters") {
                        let mut cursor = parameters.walk();
                        let mut attributed = false;
                        for parameter in parameters.named_children(&mut cursor) {
                            match parameter.kind() {
                                "attribute_item" => attributed = true,
                                "line_comment" | "block_comment" => {}
                                _ => {
                                    if !attributed
                                        && parameter.kind() == "parameter"
                                        && let Some(pattern) =
                                            parameter.child_by_field_name("pattern")
                                    {
                                        for target in pattern_targets(pattern) {
                                            if let Ok(name) = target.utf8_text(source) {
                                                names.insert(binding_name(name).into_owned());
                                                index.pattern_positions.insert(target.id());
                                            }
                                        }
                                    }
                                    attributed = false;
                                }
                            }
                        }
                    }
                    index.parameters.insert(node.id(), names);
                }
                _ => {}
            }
            if cursor.goto_first_child() {
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return Some(index);
                }
            }
        }
    }

    fn record_parameter_rebindings(&mut self, function: Node<'_>, body: Node<'_>, source: &[u8]) {
        let Some(parameters) = function.child_by_field_name("parameters") else {
            return;
        };
        let mut data_names = HashSet::new();
        for parameter in parameters.named_children(&mut parameters.walk()) {
            if parameter
                .child_by_field_name("type")
                .is_some_and(|ty| prelude_data_type(ty, source))
                && let Some(pattern) = parameter.child_by_field_name("pattern")
                && pattern.kind() == "identifier"
                && let Ok(name) = pattern.utf8_text(source)
            {
                data_names.insert(binding_name(name));
            }
        }
        if data_names.is_empty() {
            return;
        }
        for statement in body.named_children(&mut body.walk()) {
            if statement.kind() != "let_declaration" {
                continue;
            }
            let (Some(pattern), Some(value)) = (
                statement.child_by_field_name("pattern"),
                statement.child_by_field_name("value"),
            ) else {
                continue;
            };
            if pattern.kind() != "identifier" || value.kind() != "identifier" {
                continue;
            }
            let (Ok(left), Ok(right)) = (pattern.utf8_text(source), value.utf8_text(source)) else {
                continue;
            };
            let name = binding_name(right);
            if name == binding_name(left)
                && data_names.contains(&name)
                && self.receiver_binding(&name, value, &[function, body]) == Some(function.id())
            {
                self.rebound_parameters
                    .extend([statement.id(), pattern.id()]);
            }
        }
    }

    fn block_facts(&mut self, block: Node<'_>, source: &[u8], data: &HashSet<usize>) -> BlockFacts {
        let mut facts = BlockFacts::default();
        let mut cursor = block.walk();
        let mut attributed = false;
        let mut has_mutable = false;
        for statement in block.named_children(&mut cursor) {
            if statement.kind() == "attribute_item" {
                attributed = true;
                continue;
            }
            if matches!(statement.kind(), "line_comment" | "block_comment") {
                continue;
            }
            // item/use は block 全体へ巻き上がる。文マクロも未知の再束縛を生成し得る。
            let invocation = if statement.kind() == "macro_invocation" {
                Some(statement)
            } else if statement.kind() == "expression_statement" {
                statement
                    .named_child(0)
                    .filter(|child| child.kind() == "macro_invocation")
            } else {
                None
            };
            if !attributed
                && statement.kind() == "function_item"
                && let Some(name) = statement
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
            {
                facts.functions.insert(binding_name(name).into_owned());
            }
            if attributed || invocation.is_some() {
                facts.dynamic_statements.push(statement.start_byte());
            }
            facts.has_dynamic_pattern |= attributed;
            if has_mutable && let Some(invocation) = invocation {
                visit_names(invocation, source, |_, name| {
                    if let Some(binding) =
                        facts.lets.get_mut(&name).and_then(|list| list.last_mut())
                        && let Some(end) = &mut binding.mutable_until
                    {
                        *end = (*end).min(statement.start_byte());
                    }
                });
            }
            if !attributed
                && statement.kind() == "use_declaration"
                && let Some(path) = statement.child_by_field_name("argument")
                && let Some(name) = match path.kind() {
                    "identifier" => Some(path),
                    "scoped_identifier" => path.child_by_field_name("name"),
                    "use_as_clause" => path.child_by_field_name("alias"),
                    _ => None,
                }
                && let Ok(name) = name.utf8_text(source)
            {
                facts.named_imports.insert(
                    crate::language::normalize_identifier(crate::language::LangId::Rust, name)
                        .into_owned(),
                );
                continue;
            }
            if statement.kind().ends_with("_item")
                || matches!(
                    statement.kind(),
                    "use_declaration" | "macro_definition" | "macro_invocation"
                )
                || (statement.kind() == "expression_statement"
                    && statement
                        .named_child(0)
                        .is_some_and(|child| child.kind() == "macro_invocation"))
            {
                facts.barrier = true;
                if attributed
                    || !invocation
                        .is_some_and(|node| is_value_expression_macro_invocation(node, source))
                {
                    facts.non_expression_macro_barrier = true;
                }
            }
            if statement.kind() == "let_declaration"
                && let Some(pattern) = statement.child_by_field_name("pattern")
            {
                let (_, pattern_has_macro) = subtree_names(pattern, source);
                if attributed || pattern_has_macro {
                    facts.has_dynamic_pattern = true;
                    facts.barrier = true;
                    facts.non_expression_macro_barrier = true;
                    if pattern_has_macro && !attributed {
                        facts.dynamic_statements.push(statement.start_byte());
                    }
                }
                // 複数の束縛があっても初期化子は一度だけ走査する。
                let value = statement
                    .child_by_field_name("value")
                    .filter(|value| !data.contains(&value.id()));
                let rhs = value
                    .map(|value| value_names(value, source))
                    .unwrap_or_default();
                let simple = pattern.kind() == "identifier" && !rhs.has_macro;
                let mutable = simple
                    && statement
                        .named_children(&mut statement.walk())
                        .any(|n| n.kind() == "mutable_specifier");
                let immutable_closure =
                    simple && !mutable && value.is_some_and(|v| parameter_only_closure(v, source));
                has_mutable |= mutable;
                for target in pattern_targets(pattern) {
                    if let Ok(name) = target.utf8_text(source) {
                        let name = binding_name(name);
                        let proven = !attributed && !rhs.names.contains(name.as_ref());
                        let field_carried = rhs.fields.contains(name.as_ref());
                        facts
                            .lets
                            .entry(name.into_owned())
                            .or_default()
                            .push(LetBinding {
                                start: statement.end_byte(),
                                declaration: statement.id(),
                                proven,
                                immutable_closure,
                                mutable_until: (mutable && proven && !field_carried)
                                    .then_some(block.end_byte()),
                                field_carried,
                            });
                        if proven {
                            self.pattern_positions.insert(target.id());
                        } else {
                            self.unknown_positions.insert(target.id());
                        }
                    }
                }
            }
            attributed = false;
        }
        facts
    }

    /// レシーバーの値を導入した let または関数引数の宣言を、走査中の祖先列から引く。
    pub(crate) fn receiver_binding(
        &self,
        name: &str,
        site: Node<'_>,
        ancestors: &[Node<'_>],
    ) -> Option<usize> {
        let normalized = binding_name(name);
        let name = normalized.as_ref();
        for &scope in ancestors.iter().rev() {
            match scope.kind() {
                "block" => {
                    let facts = self.blocks.get(&scope.id())?;
                    if facts.named_imports.contains(name) || facts.functions.contains(name) {
                        return None;
                    }
                    let binding = facts.lets.get(name).and_then(|lets| {
                        let end =
                            lets.partition_point(|binding| binding.start <= site.start_byte());
                        lets[..end].last()
                    });
                    let n = facts
                        .dynamic_statements
                        .partition_point(|&start| start < site.start_byte());
                    if n > 0 && binding.is_none_or(|b| facts.dynamic_statements[n - 1] >= b.start) {
                        return None;
                    }
                    if let Some(binding) = binding {
                        return Some(binding.declaration);
                    }
                    if facts.non_expression_macro_barrier {
                        return None;
                    }
                }
                "function_item" => {
                    return self
                        .parameters
                        .get(&scope.id())?
                        .contains(name)
                        .then_some(scope.id());
                }
                // for の反復の対象には for のパターンの束縛が届かない (Issue #686)。
                "for_expression" if field_contains(scope, "value", site) => {}
                "for_expression" if !self.for_pattern_names.get(&scope.id())?.contains(name) => {}
                "closure_expression" | "match_arm" | "let_condition"
                    if !self.scoped_patterns.get(&scope.id())?.contains(name) => {}
                "if_expression" | "while_expression"
                    if scope.child_by_field_name("condition").is_some_and(|cond| {
                        matches!(cond.kind(), "let_condition" | "let_chain")
                    }) =>
                {
                    return None;
                }
                "let_declaration" if field_contains(scope, "alternative", site) => return None,
                kind if ITEM_BOUNDARIES.contains(&kind)
                    || matches!(
                        kind,
                        "for_expression"
                            | "closure_expression"
                            | "match_arm"
                            | "let_condition"
                            | "match_guard"
                            | "let_chain"
                    ) =>
                {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub(crate) fn resolve(&self, node: Node<'_>, source: &[u8]) -> LexicalBinding {
        self.resolve_inner(node, source, false, Ancestry::Tree, ClosureUse::Data)
    }

    pub(crate) fn impact_binding(&self, node: Node<'_>, source: &[u8]) -> LexicalBinding {
        self.impact_binding_in(node, source, Ancestry::Tree, ClosureUse::Data)
    }

    /// 標準マクロの写しで、通常の局所束縛と証明でき、初期値も不変のクロージャと分かる呼び出し。
    /// 変更した関数を別名で受け取った変数は、名前の束縛だけでは除外できない。
    pub(crate) fn is_immutable_closure_call(&self, node: Node<'_>, source: &[u8]) -> bool {
        self.resolve_inner(node, source, true, Ancestry::Tree, ClosureUse::Data)
            == LexicalBinding::RustCapturedClosure
            && self.resolve(node, source) == LexicalBinding::RustValueBinding
    }

    /// 識別子 `node` がどの束縛を指すか (Issue #698)。[`Self::impact_binding`] と同じ規則で、クロージャの引数の
    /// 本体での出現と、局所の束縛の呼び出し (`f()`) も、位置によらず局所の束縛と証明する。impact の規則は、
    /// 型の推論で変化の届き得る位置を影響先に残すために、それらを値の束縛と証明しない。走査中の祖先の列
    /// `ancestors` (外側から `node` の親まで) でたどる (`Node::parent` は木の根から下り直すので、部分木の全ての
    /// 識別子を確かめるときは列でたどる。たどる先は同じ)。
    pub(crate) fn value_binding_along<'tree>(
        &self,
        node: Node<'tree>,
        ancestors: &[Node<'tree>],
        source: &[u8],
    ) -> LexicalBinding {
        self.impact_binding_in(
            node,
            source,
            Ancestry::Path { node, ancestors },
            ClosureUse::Any,
        )
    }

    fn impact_binding_in<'tree>(
        &self,
        node: Node<'tree>,
        source: &[u8],
        ancestry: Ancestry<'_, 'tree>,
        closures: ClosureUse,
    ) -> LexicalBinding {
        let binding = self.resolve_inner(node, source, false, ancestry, closures);
        if binding == LexicalBinding::RustValueBinding {
            return binding;
        }
        let scoped = self.resolve_inner(node, source, true, ancestry, closures);
        match scoped {
            LexicalBinding::RustValueBinding => LexicalBinding::RustScopedValue,
            LexicalBinding::RustCapturedClosure | LexicalBinding::RustReboundParameter => scoped,
            // 字句スコープでだけ確かめられる位置 (クロージャの中の捕捉など) でも、標準のマクロの検査の要る束縛を
            // 落とさない (Issue #700)。
            LexicalBinding::RustMacroValueBinding if binding == LexicalBinding::Unknown => {
                LexicalBinding::RustScopedMacroValue
            }
            _ => binding,
        }
    }

    /// 部分木 `root` で、[`Self::impact_binding`] が値の束縛と証明し得る名前 (正規化した名前)。証明の元は、
    /// 関数の引数、ブロックの `let` と入れ子の fn、確かめられたクロージャの引数だけ (パターンの位置もこの
    /// どれかの束縛) で、出現から内側の関数までの祖先は `root` の中にある。ほかの名前の出現は、確かめるまでも
    /// なく値の束縛にならない。
    pub(crate) fn provable_names(&self, root: Node<'_>) -> HashSet<&str> {
        use super::tree_walk::{Children, Walk, walk_preorder};
        use std::ops::ControlFlow;

        let mut names = HashSet::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            let id = node.id();
            if let Some(facts) = self.blocks.get(&id) {
                names.extend(facts.lets.keys().map(String::as_str));
                names.extend(facts.functions.iter().map(String::as_str));
            }
            if let Some(parameters) = self.parameters.get(&id) {
                names.extend(parameters.iter().map(String::as_str));
            }
            if node.kind() == "closure_expression"
                && let Some(patterns) = self.scoped_patterns.get(&id)
            {
                names.extend(patterns.iter().map(String::as_str));
            }
            ControlFlow::Continue(Walk::Descend)
        });
        names
    }

    fn resolve_inner<'tree>(
        &self,
        node: Node<'tree>,
        source: &[u8],
        scoped: bool,
        ancestry: Ancestry<'_, 'tree>,
        closures: ClosureUse,
    ) -> LexicalBinding {
        let mut rebound_parameter = scoped && self.rebound_parameters.contains(&node.id());
        if self.unknown_positions.contains(&node.id()) && !rebound_parameter {
            return LexicalBinding::Unknown;
        }
        let pattern_position = rebound_parameter
            || self.pattern_positions.contains(&node.id())
            || (scoped
                && (self.closure_patterns.contains(&node.id())
                    || self.for_patterns.contains(&node.id())));
        let node_parent = ancestry.parent(node);
        if !pattern_position && !is_rust_shadowable_value_identifier_under(node, node_parent) {
            return LexicalBinding::Unknown;
        }
        let typed_let_pattern = pattern_position
            && node_parent.is_some_and(|statement| {
                statement.kind() == "let_declaration"
                    && statement.child_by_field_name("type").is_some()
                    && statement.child_by_field_name("pattern") == Some(node)
            });
        let Ok(name) = node.utf8_text(source) else {
            return LexicalBinding::Unknown;
        };
        let normalized = binding_name(name);
        let name = normalized.as_ref();
        let called = node_parent.is_some_and(|p| p.child_by_field_name("function") == Some(node));
        // 局所の束縛の呼び出しは、捕捉した呼び出し先を確かめる (名前の束縛だけを問うときは確かめない)。
        let direct_call = scoped && closures == ClosureUse::Data && called;
        let mut immutable_closure = false;
        // データとして使う位置かは、impact の規則で字句スコープを確かめるときだけ問う。
        let data =
            scoped && closures == ClosureUse::Data && data_position(node, node_parent, ancestry);
        let unbound = |scope: Node<'_>| {
            scoped
                && name.is_ascii()
                && self
                    .scoped_patterns
                    .get(&scope.id())
                    .is_some_and(|names| !names.contains(name))
        };
        let macro_argument = is_lone_expression_macro_argument(node, source, ancestry);
        let mut requires_macro_validation = macro_argument;
        let mut proven = pattern_position;
        let mut child = node;
        while let Some(parent) = ancestry.parent(child) {
            // for のパターンが束縛する名前の本体での出現は、クロージャの引数と同じ規則で、その束縛と証明する
            // (Issue #700)。
            if scoped
                && !proven
                && parent.kind() == "for_expression"
                && (data || closures == ClosureUse::Any)
                && field_contains(parent, "body", node)
                && self
                    .for_pattern_names
                    .get(&parent.id())
                    .is_some_and(|names| names.contains(name))
            {
                proven = true;
            }
            // match の値には arm の束縛が届かない。for の反復の対象 (`value`) にも for のパターンの束縛が届かない
            // (Issue #686)。for の本体は同名の束縛が無い場合だけ通す。let chain は、字句スコープで確かめるとき、
            // 鎖のどの let も束縛しない名前だけ通す。
            let opaque_scope = OPAQUE_SCOPES.contains(&parent.kind())
                && !(parent.kind() == "match_expression" && field_contains(parent, "value", node))
                && !(parent.kind() == "for_expression" && field_contains(parent, "value", node))
                && !(parent.kind() == "match_expression" && scoped)
                && !(parent.kind() == "match_arm"
                    && unbound(parent)
                    && field_contains(parent, "value", node))
                && !(parent.kind() == "let_condition"
                    && scoped
                    && field_contains(parent, "value", node))
                && !(parent.kind() == "let_chain" && unbound(parent))
                && !(parent.kind() == "for_expression"
                    && name.is_ascii()
                    && field_contains(parent, "body", node)
                    && self
                        .for_pattern_names
                        .get(&parent.id())
                        .is_some_and(|names| !names.contains(name)));
            // 内側のブロックで確定した let は、外側のパターン束縛に影響されない。
            if (!proven && opaque_scope)
                || ITEM_BOUNDARIES.contains(&parent.kind())
                || matches!(
                    parent.kind(),
                    "attribute_item"
                        | "type_arguments"
                        | "type_binding"
                        | "scoped_identifier"
                        | "scoped_type_identifier"
                )
                || field_contains(parent, "type", node)
                || field_contains(parent, "return_type", node)
                || (parent.kind() == "token_tree"
                    && !(macro_argument
                        && node_parent.is_some_and(|direct| direct.id() == parent.id())))
            {
                return LexicalBinding::Unknown;
            }
            match parent.kind() {
                "if_expression" | "while_expression"
                    if !proven
                        && parent
                            .child_by_field_name("condition")
                            .is_some_and(|condition| {
                                matches!(condition.kind(), "let_condition" | "let_chain")
                                    && !unbound(condition)
                            }) =>
                {
                    return LexicalBinding::Unknown;
                }
                "let_declaration" if field_contains(parent, "alternative", node) => {
                    return LexicalBinding::Unknown;
                }
                "closure_expression" => {
                    if scoped && let Some(names) = self.scoped_patterns.get(&parent.id()) {
                        if names.contains(name) && field_contains(parent, "body", node) {
                            if !proven && !data && closures == ClosureUse::Data {
                                return LexicalBinding::Unknown;
                            }
                            proven = true;
                        } else if !proven && !field_contains(parent, "body", node) {
                            return LexicalBinding::Unknown;
                        }
                    } else if parent
                        .child_by_field_name("parameters")
                        .is_some_and(|parameters| parameters.named_child_count() != 0)
                    {
                        return LexicalBinding::Unknown;
                    }
                }
                "block" => {
                    let Some(facts) = self.blocks.get(&parent.id()) else {
                        return LexicalBinding::Unknown;
                    };
                    // 型付き let の宣言位置は、別の文の巻き上げやマクロに左右されない。
                    let latest = facts.lets.get(name).and_then(|bindings| {
                        let end =
                            bindings.partition_point(|binding| binding.start <= node.start_byte());
                        end.checked_sub(1).map(|i| &bindings[i])
                    });
                    if scoped
                        && !proven
                        && !requires_macro_validation
                        && latest.is_none()
                        && facts.functions.contains(name)
                        && facts
                            .dynamic_statements
                            .first()
                            .is_none_or(|&pos| pos >= node.start_byte())
                    {
                        return LexicalBinding::RustValueBinding;
                    }
                    // 束縛と利用の間の文マクロ・属性は、隠れた再束縛を生成できる。
                    let after_binding = latest.is_some_and(|binding| {
                        let end = facts
                            .dynamic_statements
                            .partition_point(|&start| start < node.start_byte());
                        // 同じブロックの item は let より先に見える。文マクロを越える場合は
                        // データの更新だけを認め、呼び出しや関数値を運ぶ位置は残す。
                        end == 0
                            || facts.dynamic_statements[end - 1] < binding.start
                            || (data
                                && !facts.has_dynamic_pattern
                                && binding
                                    .mutable_until
                                    .is_some_and(|end| node.start_byte() < end)
                                && direct_update(node, node_parent, ancestry))
                    });
                    // 名前を明示した use が巻き上げるのは、その import が束縛する名前だけ。
                    let import_barrier = !facts.named_imports.is_empty()
                        && (!scoped || !name.is_ascii() || facts.named_imports.contains(name));
                    if (facts.barrier || import_barrier)
                        && !typed_let_pattern
                        && !(scoped && (proven || after_binding))
                    {
                        if facts.non_expression_macro_barrier || import_barrier {
                            return LexicalBinding::Unknown;
                        }
                        requires_macro_validation = true;
                    }
                    if let Some(binding) = latest
                        && !(scoped && proven)
                    {
                        // 同じ名前のフィールドから読んだ束縛は、フィールドに入れた同じ名前の関数を持ち得る
                        // ので、呼び出しの位置では確かめない (Issue #707)。
                        if called && binding.field_carried {
                            return LexicalBinding::Unknown;
                        }
                        if !binding.proven {
                            if !scoped || !self.rebound_parameters.contains(&binding.declaration) {
                                return LexicalBinding::Unknown;
                            }
                            rebound_parameter = true;
                        }
                        immutable_closure = binding.immutable_closure;
                        proven = true;
                    }
                }
                "function_item" => {
                    // ネストした item から外側のローカルへは進まない。
                    if self
                        .assignment_names
                        .get(&parent.id())
                        .is_some_and(|names| names.contains(name))
                        || (called
                            && self
                                .field_assigned_names
                                .get(&parent.id())
                                .is_some_and(|names| names.contains(name)))
                    {
                        return LexicalBinding::Unknown;
                    }
                    // 直接束縛された不変のクロージャ以外は、捕捉した呼び出し先を断定しない。
                    if direct_call && proven {
                        return if immutable_closure && !requires_macro_validation {
                            LexicalBinding::RustCapturedClosure
                        } else {
                            LexicalBinding::Unknown
                        };
                    }
                    if rebound_parameter {
                        return if proven && !requires_macro_validation {
                            LexicalBinding::RustReboundParameter
                        } else {
                            LexicalBinding::Unknown
                        };
                    }
                    if field_contains(parent, "body", node)
                        && self
                            .parameters
                            .get(&parent.id())
                            .is_some_and(|names| names.contains(name))
                    {
                        proven = true;
                    }
                    return if proven && requires_macro_validation {
                        LexicalBinding::RustMacroValueBinding
                    } else if proven {
                        LexicalBinding::RustValueBinding
                    } else {
                        LexicalBinding::Unknown
                    };
                }
                _ => {}
            }
            child = parent;
        }
        LexicalBinding::Unknown
    }
}

pub(crate) fn is_value_expression_macro(name: &str) -> bool {
    matches!(
        name,
        "print"
            | "println"
            | "eprint"
            | "eprintln"
            | "format"
            | "format_args"
            | "write"
            | "writeln"
            | "panic"
            | "unreachable"
            | "todo"
            | "unimplemented"
            | "assert"
            | "assert_eq"
            | "assert_ne"
            | "debug_assert"
            | "debug_assert_eq"
            | "debug_assert_ne"
            | "dbg"
            | "vec"
    )
}

fn is_value_expression_macro_invocation(node: Node<'_>, source: &[u8]) -> bool {
    node.child_by_field_name("macro").is_some_and(|name| {
        name.kind() == "identifier" && name.utf8_text(source).is_ok_and(is_value_expression_macro)
    })
}

/// 全引数が単独の識別子かリテラルの場合だけ扱う。型引数・パターン・名前付き引数を
/// token tree のカンマだけで式と誤認しない。入れ子や呼び出しは従来の候補へ残す。
fn is_lone_expression_macro_argument<'tree>(
    node: Node<'tree>,
    source: &[u8],
    ancestry: Ancestry<'_, 'tree>,
) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let Some(tokens) = ancestry
        .parent(node)
        .filter(|parent| parent.kind() == "token_tree")
    else {
        return false;
    };
    let Some(invocation) = ancestry
        .parent(tokens)
        .filter(|parent| parent.kind() == "macro_invocation")
    else {
        return false;
    };
    if !is_value_expression_macro_invocation(invocation, source) {
        return false;
    }
    let is_vec = invocation
        .child_by_field_name("macro")
        .and_then(|name| name.utf8_text(source).ok())
        == Some("vec");
    let mut expect_value = true;
    let mut found = false;
    let mut cursor = tokens.walk();
    for child in tokens.children(&mut cursor) {
        if matches!(child.kind(), "line_comment" | "block_comment")
            || child.start_byte() == tokens.start_byte()
            || child.end_byte() == tokens.end_byte()
        {
            continue;
        }
        if expect_value {
            if child.kind() != "identifier"
                && !matches!(
                    child.kind(),
                    "string_literal"
                        | "raw_string_literal"
                        | "integer_literal"
                        | "float_literal"
                        | "boolean_literal"
                        | "char_literal"
                )
            {
                return false;
            }
            found |= child.id() == node.id();
        } else if child.kind() != "," && !(is_vec && child.kind() == ";") {
            return false;
        }
        expect_value = !expect_value;
    }
    found
}

fn field_contains(parent: Node<'_>, field: &str, node: Node<'_>) -> bool {
    parent.child_by_field_name(field).is_some_and(|field| {
        field.start_byte() <= node.start_byte() && node.end_byte() <= field.end_byte()
    })
}

/// 識別子 `node` (親は `parent`) の値をデータとして使う位置か。クロージャの引数と for のパターンの束縛の本体での
/// 出現を、impact の規則でその束縛と証明する位置 (Issue #585・#700)。
///
/// 束縛の値は、渡された関数や、関数を入れた入れ物 (配列・タプル・構造体) でもあり得る。値の一部や参照を取り出す
/// だけの式 (フィールドの参照 `x.f`・`x.0`、添字の基 `x[i]`、参照外し `*x`、参照 `&x`、括弧) は値を運ぶので
/// (`x[0]()` は入れ物の中の関数を呼ぶ)、それを越えた先の使い方で決める。`?` は `Err` の側をクロージャの外へ
/// 返すので、運ぶだけの式に数えない。データとして使うのは、運んだ値を次が消費するか置き換える位置だけ:
///
/// - メソッド呼び出しのレシーバー (`x.len()`・`x.f.len()`・`x.parse::<T>()`。#585)。
/// - 二項演算・複合代入の値 (`x + 1`・`x.kind == 1`・`n += x.kind`) と、単項の `!`・`-` の値。
/// - 代入の左辺 (`x = v`・`x.f = v`・`*x = v`)。値を置き換える場所で、関数として呼ばない。
/// - `if`・`while` の条件。条件は `bool` に限る。
///
/// 呼び出しの関数・引数・初期化子・戻り値・添字・代入の右辺・キャスト・`?` などは、関数 (やその参照) を運び得る
/// ので数えない。次は #585 と同じく、変化の届き得る位置でも影響に残さない: 値をそのまま返すメソッド
/// (`x.f.clone()()`)、変化した関数から型を推論した関数ポインタの比較とその置き場への代入、利用者の演算子の実装。
/// 関数の項目の名前そのものを問う collector の `rust_not_function_position` とは別の規則で、こちらは同じ名前の
/// 束縛の値の使い方を問うので、演算子の右辺やメソッドのレシーバーも数える。
fn data_position<'tree>(
    node: Node<'tree>,
    parent: Option<Node<'tree>>,
    ancestry: Ancestry<'_, 'tree>,
) -> bool {
    // 式 `expr` が呼び出しの関数か (`expr()`・`expr::<T>()`)。
    let called = |expr: Node<'tree>| {
        let callee = ancestry
            .parent(expr)
            .filter(|generic| {
                generic.kind() == "generic_function"
                    && generic.child_by_field_name("function") == Some(expr)
            })
            .unwrap_or(expr);
        ancestry.parent(callee).is_some_and(|call| {
            call.kind() == "call_expression" && call.child_by_field_name("function") == Some(callee)
        })
    };
    let mut value = node;
    let mut parent = parent;
    while let Some(outer) = parent {
        match outer.kind() {
            "field_expression" if outer.child_by_field_name("value") == Some(value) => {
                // `x.len()` は x をレシーバーにするメソッド呼び出し。`x.0()` はフィールドの値を呼ぶ。
                if outer
                    .child_by_field_name("field")
                    .is_some_and(|field| field.kind() == "field_identifier")
                    && called(outer)
                {
                    return true;
                }
            }
            "index_expression" if outer.named_child(0) == Some(value) => {}
            "unary_expression" => match outer.child(0).map(|operator| operator.kind()) {
                Some("*") => {}
                Some("!" | "-") => return true,
                _ => return false,
            },
            "reference_expression" | "parenthesized_expression" => {}
            "binary_expression" | "compound_assignment_expr" => return true,
            "assignment_expression" => return outer.child_by_field_name("left") == Some(value),
            "if_expression" | "while_expression" => {
                return outer.child_by_field_name("condition") == Some(value);
            }
            _ => return false,
        }
        value = outer;
        parent = ancestry.parent(outer);
    }
    false
}

/// 直接の代入先と、戻り値を使わないメソッド呼び出しのレシーバーだけ。
fn direct_update<'tree>(
    node: Node<'tree>,
    parent: Option<Node<'tree>>,
    ancestry: Ancestry<'_, 'tree>,
) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    match parent.kind() {
        "assignment_expression" => parent.child_by_field_name("left") == Some(node),
        "field_expression" if parent.child_by_field_name("value") == Some(node) => {
            ancestry.parent(parent).is_some_and(|call| {
                call.kind() == "call_expression"
                    && call.child_by_field_name("function") == Some(parent)
                    && ancestry
                        .parent(call)
                        .is_some_and(|statement| statement.kind() == "expression_statement")
            })
        }
        _ => false,
    }
}

fn binding_name(name: &str) -> std::borrow::Cow<'_, str> {
    crate::language::normalize_identifier(crate::language::LangId::Rust, name)
}

fn prelude_data_type(ty: Node<'_>, source: &[u8]) -> bool {
    match ty.kind() {
        "primitive_type" => true,
        "type_identifier" => ty.utf8_text(source) == Ok("String"),
        "generic_type" => {
            ty.child_by_field_name("type").is_some_and(|name| {
                name.kind() == "type_identifier" && name.utf8_text(source) == Ok("Vec")
            }) && ty
                .child_by_field_name("type_arguments")
                .is_some_and(|args| {
                    args.named_child_count() == 1
                        && args
                            .named_child(0)
                            .is_some_and(|item| item.kind() == "primitive_type")
                })
        }
        _ => false,
    }
}

/// 外部の関数値や別名を本体で呼ぶ可能性があれば、捕捉した呼び出しを候補に残す。
fn parameter_only_closure(value: Node<'_>, source: &[u8]) -> bool {
    if value.kind() != "closure_expression" {
        return false;
    }
    let (Some(params), Some(body)) = (
        value.child_by_field_name("parameters"),
        value.child_by_field_name("body"),
    ) else {
        return false;
    };
    let mut names = HashSet::new();
    for param in params.named_children(&mut params.walk()) {
        let Some(pattern) = param.child_by_field_name("pattern") else {
            return false;
        };
        if param
            .child_by_field_name("type")
            .is_none_or(|ty| ty.kind() != "primitive_type")
        {
            return false;
        }
        let Ok(name) = pattern.utf8_text(source) else {
            return false;
        };
        if pattern.kind() != "identifier" {
            return false;
        }
        names.insert(binding_name(name));
    }
    !super::tree_walk::any_node(body, super::tree_walk::Children::Named, |node| {
        match node.kind() {
            "identifier" => !node
                .utf8_text(source)
                .is_ok_and(|name| names.contains(&binding_name(name))),
            "block"
            | "parenthesized_expression"
            | "unary_expression"
            | "binary_expression"
            | "boolean_literal"
            | "integer_literal"
            | "float_literal"
            | "char_literal"
            | "line_comment"
            | "block_comment" => false,
            _ => true,
        }
    })
}

/// 修飾名の末尾や token_tree 内も含め、見えている同名依存は保守的に残す。
fn subtree_names(root: Node<'_>, source: &[u8]) -> (HashSet<String>, bool) {
    let mut names = HashSet::new();
    let has_macro = visit_names(root, source, |_, name| {
        names.insert(name);
    });
    (names, has_macro)
}

/// let の初期化子・代入の右辺の名前 (Issue #707)。
#[derive(Default)]
struct ValueNames {
    /// 外側の束縛や項目を指し得る名前 ([`subtree_names`] と同じく、修飾名の末尾や token_tree の中も含む)。
    /// 省略形のフィールド (`Data { limit }`) は同じ名前の値を読むので、ここに入る。
    names: HashSet<String>,
    /// フィールドの名前 (`self.limit[i]` の `limit`、メソッドの呼び出し `self.limit()` の `limit`、
    /// `Data { limit: 1 }` の `limit`)。外側の束縛や項目を指さない。
    fields: HashSet<String>,
    /// マクロの呼び出し・token tree・属性があるか。
    has_macro: bool,
}

fn value_names(root: Node<'_>, source: &[u8]) -> ValueNames {
    let mut names = HashSet::new();
    let mut fields = HashSet::new();
    let has_macro = visit_names(root, source, |node, name| {
        if node.kind() == "field_identifier" {
            fields.insert(name);
        } else {
            names.insert(name);
        }
    });
    ValueNames {
        names,
        fields,
        has_macro,
    }
}

/// `root` の下の識別子ごとに、正規化した名前 (と、`r#` を外した綴りが違えばその綴り) を `visit` に渡し、
/// マクロの呼び出し・token tree・属性があるかを返す。
fn visit_names(root: Node<'_>, source: &[u8], mut visit: impl FnMut(Node<'_>, String)) -> bool {
    let mut has_macro = false;
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        has_macro |= matches!(
            node.kind(),
            "macro_invocation" | "token_tree" | "attribute_item"
        );
        if node.kind().contains("identifier")
            && let Ok(name) = node.utf8_text(source)
        {
            let normalized = binding_name(name);
            let spelling = name.strip_prefix("r#").unwrap_or(name);
            // ASCII に限るパターン証明には元の綴りも必要。
            if normalized != spelling {
                visit(node, spelling.to_owned());
            }
            visit(node, normalized.into_owned());
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return has_macro;
            }
        }
    }
}

/// `node` を囲む関数の項目。ほかの項目の境界 (impl・mod・const など) を越えては探さない。
fn enclosing_function(node: Node<'_>) -> Option<Node<'_>> {
    let mut enclosing = node.parent();
    while let Some(parent) = enclosing {
        if parent.kind() == "function_item" {
            return Some(parent);
        }
        if ITEM_BOUNDARIES.contains(&parent.kind()) {
            return None;
        }
        enclosing = parent.parent();
    }
    None
}

fn pattern_targets(node: Node<'_>) -> Vec<Node<'_>> {
    let mut pending = vec![node];
    let mut out = Vec::new();
    while let Some(node) = pending.pop() {
        match node.kind() {
            "identifier" | "shorthand_field_identifier" => out.push(node),
            "tuple_struct_pattern" | "struct_pattern" => {
                let type_node = node.child_by_field_name("type");
                let mut cursor = node.walk();
                pending.extend(
                    node.named_children(&mut cursor)
                        .filter(|child| type_node.is_none_or(|ty| ty.id() != child.id())),
                );
            }
            "field_pattern" => {
                if let Some(pattern) = node.child_by_field_name("pattern") {
                    pending.push(pattern);
                } else if let Some(name) = node.child_by_field_name("name")
                    && name.kind() == "shorthand_field_identifier"
                {
                    out.push(name);
                }
            }
            kind if PATTERN_WRAPPERS.contains(&kind) => {
                let mut cursor = node.walk();
                pending.extend(node.named_children(&mut cursor));
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::parser, language::LangId};

    fn resolve_last(source: &str) -> LexicalBinding {
        let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        let start = source.rfind("comments").unwrap();
        let node = tree
            .root_node()
            .descendant_for_byte_range(start, start + "comments".len())
            .unwrap();
        RustScopeIndex::build(node, source.as_bytes())
            .unwrap()
            .resolve(node, source.as_bytes())
    }

    #[test]
    fn captured_closure_call_requires_an_unambiguous_immutable_initializer() {
        let resolve = |source: &str, name: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let start = source.rfind(name).unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + name.len())
                .unwrap();
            let index = RustScopeIndex::build(node, source.as_bytes()).unwrap();
            index.impact_binding(node, source.as_bytes())
        };
        assert_eq!(
            resolve(
                "fn f() { let cb = |x: i32| x + 1; xs.map(|n| cb(n)); }",
                "cb"
            ),
            LexicalBinding::RustCapturedClosure,
        );
        assert_eq!(
            resolve("fn f() { let K = |x: i32| x; xs.map(|K| K(1)); }", "K"),
            LexicalBinding::Unknown,
        );
        for source in [
            "fn f() { let cb = |x| x; xs.map(|n| cb(n)); }",
            "fn f() { let cb = |x: i32| x; xs.map(|cb| cb(1)); }",
            "fn f(alias: fn(u8)) { let cb = |x: i32| x; let cb = alias; xs.map(|n| cb(n)); }",
            "fn f() { let cb = |x: i32| hidden!(x); xs.map(|n| cb(n)); }",
            "fn f() { let cb = |x: i32| alias(x); xs.map(|n| cb(n)); }",
            "fn f() { let cb = |x: i32| { let y = alias(x); y }; xs.map(|n| cb(n)); }",
            "fn f() { let cb = |x: i32| alias; xs.map(|n| cb(n)); }",
            "fn f() { let cb = |x: i32| x; let pat!(cb) = callback; xs.map(|n| cb(n)); }",
            "fn f() { let mut cb: fn(u8) -> u8 = |x: u8| x; cb = alias; xs.map(|n| cb(n)); }",
            "fn f() { #[cfg(feature=\"alt\")] let cb = |x: i32| x; xs.map(|n| cb(n)); }",
        ] {
            assert_eq!(resolve(source, "cb"), LexicalBinding::Unknown, "{source}");
        }
    }

    #[test]
    fn rust_scope_proves_parameters_patterns_and_captured_values() {
        for prefix in ["", "use crate::api::comments;", "use crate::api::*;"] {
            for source in [
                "fn f() { let comments = vec![1]; comments.len(); }",
                "fn f() { let mut comments = 1; comments = value; comments; }",
                "fn other() { let comments; comments = crate::api::comments; } fn f() { let comments = 1; comments; }",
                "fn f(comments: Vec<u8>) { comments.len(); }",
                "fn f((comments, _): (u8,u8)) { comments; }",
                "fn f() { let (comments, _) = pair; comments; }",
                "fn f() { let [comments, ..] = pair; comments; }",
                "fn f() { let mut comments = 1; comments; }",
                "fn f() { let &comments = value; comments; }",
                "fn f() { let Some(comments) = value else { return; }; comments; }",
                "fn f() { let Data { comments, .. } = value; comments; }",
                "fn f() { let Data { x: comments } = value; comments; }",
                "fn f() { let comments = 1; { { comments; } } }",
                "fn f() { let comments = 1; if ready { comments; } }",
                "fn f() { let comments = 1; let capture = || comments; }",
                "fn f(comments: u8) { let capture = || comments; }",
                "fn f() { let comments = 1; let capture = async move { comments }; }",
                "fn f() { let comments = 1; Data { comments }; }",
                "fn outer() { let value = 1; fn inner() { let comments = vec![1]; comments.len(); } }",
                "fn f() { let comments = 1; }",
                "fn f(comments: u8) {}",
                "fn f() { let Data { comments } = value; }",
                // 初期化子のフィールドの名前は外側の名前を指さない (Issue #707)。
                "fn f(data: Data, i: usize) { let comments = data.comments[i]; comments; }",
                "fn f(data: Data) { let comments = data.comments.len(); comments; }",
                "fn f(data: Data) { let comments = data.comments(); comments; }",
                "fn f(data: Data) { let comments = data.comments::<u8>(); comments; }",
                "fn f(data: Data) { let comments: usize = data.comments[0]; comments; }",
                "fn f() { let comments = Data { comments: 1 }; comments; }",
                "fn f(data: Data) { let comments = match data { Data { comments: c } => c }; comments; }",
                // 代入の右辺のフィールドの名前も外側の名前を指さない。
                "fn f(data: Data, n: usize) { let mut comments = 0; for i in 0..n { comments = data.comments[i]; } comments; }",
                // 同じ名前のフィールドから読んだ束縛も、呼び出しでなければ値として使う。
                "fn f(h: Holder) { let comments = h.comments; comments + 1; }",
                // 別の名前のフィールドから読んだ束縛・代入は、呼び出しでも束縛の値を呼ぶ。
                "fn f(h: Holder) { let comments = h.other; comments(7); }",
                "fn f(h: Holder) { let mut comments = h.first; comments = h.other; comments(7); }",
            ] {
                let source = format!("{prefix}\n{source}");
                assert_eq!(
                    resolve_last(&source),
                    LexicalBinding::RustValueBinding,
                    "{source}"
                );
            }
        }
    }

    #[test]
    fn rust_scope_resolves_match_values_without_entering_arm_bindings() {
        for source in [
            "fn f(mut comments: impl FnMut() -> u8) { match comments() { 0 => {}, _ => {} } }",
            "fn f() { let comments = || 1; match comments() { 0 => {}, _ => {} } }",
        ] {
            assert_eq!(
                resolve_last(source),
                LexicalBinding::RustValueBinding,
                "{source}"
            );
        }
        for source in [
            "fn f() { match comments() { 0 => {}, _ => {} } }",
            "fn f(comments: fn()) { match value { Some(comments) => comments(), _ => {} } }",
            "fn f(comments: fn()) { match value { Some(other) => comments(), _ => {} } }",
        ] {
            assert_eq!(resolve_last(source), LexicalBinding::Unknown, "{source}");
        }
    }

    /// クロージャの引数の本体での出現は、名前がどの束縛を指すかだけを問う形 (`value_binding_along`) では、位置に
    /// よらず引数を指す。impact の規則 (`impact_binding`) は、データとして使う位置 (引数の値やその一部を
    /// メソッド呼び出しのレシーバー・演算子・代入の左辺・条件に使う位置) でだけ引数と証明する (Issue #698・#700)。
    #[test]
    fn value_bindings_prove_closure_parameters_in_any_position() {
        let resolve = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let start = source.rfind("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + "comments".len())
                .unwrap();
            let index = RustScopeIndex::build(node, source.as_bytes()).unwrap();
            let mut ancestors = Vec::new();
            let mut parent = node.parent();
            while let Some(ancestor) = parent {
                ancestors.push(ancestor);
                parent = ancestor.parent();
            }
            ancestors.reverse();
            (
                index.impact_binding(node, source.as_bytes()),
                index.value_binding_along(node, &ancestors, source.as_bytes()),
            )
        };
        // データとして使わない位置: 名前の束縛だけを問うときだけ引数と証明する。
        for source in [
            "fn f(v: &[u8]) { v.iter().map(|comments| *comments); }",
            "fn f(v: &[u8]) { v.iter().map(|&comments| comments); }",
            "fn f(v: &[(u8, u8)]) { v.iter().map(|(comments, _)| *comments); }",
            "fn f(v: &[u8]) { v.iter().map(|comments: &u8| consume(comments)); }",
            "fn f(v: &[fn() -> u8]) { v.iter().map(|comments| comments()); }",
            "fn f(v: &[u8]) { v.iter().map(|comments| v.iter().map(move |x| consume((x, comments)))); }",
            // 値の一部を取り出すだけの式は、その先の使い方で決める (入れ物の中の関数を運び得る)。
            "fn f(v: &[(u8, u8)]) { v.iter().map(|comments| comments.0); }",
            "fn f(v: &[[u8; 2]]) { v.iter().map(|comments| comments[0]); }",
            "fn f(v: &[[fn() -> u8; 1]]) { v.iter().map(|comments| comments[0]()); }",
            "fn f(v: &[(fn() -> u8,)]) { v.iter().map(|comments| (comments.0)()); }",
            "fn f(v: &[(fn() -> u8,)]) { v.iter().map(|comments| comments.0()); }",
            // `?` は `Err` の側をクロージャの外へ返す。
            "fn f(v: &[Option<u8>]) { v.iter().map(|&comments| Some(comments?.count_ones())); }",
        ] {
            assert_eq!(
                resolve(source),
                (LexicalBinding::Unknown, LexicalBinding::RustScopedValue),
                "{source}"
            );
        }
        // 局所の束縛の呼び出し: impact は捕捉した呼び出し先を確かめ、名前の束縛だけを問うときは束縛を指すとする。
        assert_eq!(
            resolve("fn f() { let comments = |x: u8| x; xs.map(|n| comments(n)); }"),
            (
                LexicalBinding::RustCapturedClosure,
                LexicalBinding::RustScopedValue
            ),
        );
        // データとして使う位置: どちらも証明する。
        for source in [
            "fn f(v: &[u8]) { v.iter().map(|comments| comments.count_ones()); }",
            "fn f(v: &[u8]) { v.iter().map(|&comments| comments + 1); }",
            "fn f(v: &[Item]) { v.iter().filter(|comments| comments.kind == 1); }",
            "fn f(v: &[(u8, u8)]) { v.iter().map(|comments| comments.0 + 1); }",
            "fn f(v: &[[u8; 2]]) { v.iter().map(|comments| comments[0] > 0); }",
            "fn f(v: &[Item]) { v.iter().map(|comments| comments.name.len()); }",
            "fn f(v: &[Item]) { v.iter().filter(|comments| !comments.hidden); }",
            "fn f(v: &[Item]) { v.iter().map(|comments| if comments.hidden { 0 } else { 1 }); }",
            "fn f(v: &[(u8, u8)]) { v.iter().map(|comments| (comments.0) + 1); }",
            "fn f(v: &[(u8, u8)]) { v.iter().filter(|comments| &comments.0 == &1); }",
            "fn f(v: &mut [u8]) { v.iter_mut().for_each(|comments| *comments = 0); }",
            "fn f(v: &mut [u8]) { v.iter_mut().for_each(|comments| *comments += 1); }",
            "fn f(v: &[u8]) { v.iter().map(|mut comments| { comments = 0; }); }",
        ] {
            assert_eq!(
                resolve(source),
                (
                    LexicalBinding::RustScopedValue,
                    LexicalBinding::RustScopedValue
                ),
                "{source}"
            );
        }
        // 束縛を確かめられない引数 (マクロのパターン)、引数でない名前、マクロの引数の中は、どちらも証明しない
        // (属性の付いた引数は、tree-sitter が構文の誤りにする。`rust_scope_rejects_errors_and_does_not_reuse_another_walk`)。
        for source in [
            "fn f(v: &[u8]) { v.iter().map(|bind!(comments)| *comments); }",
            "fn f(v: &[u8]) { v.iter().map(|x| comments(*x)); }",
            "fn f(v: &[u8]) { v.iter().map(|comments| hidden!(comments)); }",
        ] {
            assert_eq!(
                resolve(source),
                (LexicalBinding::Unknown, LexicalBinding::Unknown),
                "{source}"
            );
        }
    }

    /// let chain の値・式・本体の名前は、鎖のどの let も束縛しなければ、字句スコープで外側の束縛に解決する。
    /// 鎖が束縛する名前と、確かめられないパターンを含む鎖は証明しない (Issue #682)。
    #[test]
    fn rust_scope_resolves_let_chain_values_without_entering_chain_bindings() {
        let resolve = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let start = source.rfind("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + "comments".len())
                .unwrap();
            let index = RustScopeIndex::build(node, source.as_bytes()).unwrap();
            (
                index.resolve(node, source.as_bytes()),
                index.impact_binding(node, source.as_bytes()),
            )
        };
        for source in [
            "fn f(value: Option<u8>) { let comments = value; if let Some(x) = comments && x > 0 {} }",
            "fn f(value: Option<u8>, ready: bool) { let comments = value; if ready && let Some(x) = comments {} }",
            "fn f(value: Option<u8>) { let comments = 1; if let Some(x) = value && x > comments {} }",
            "fn f(value: Option<u8>) { let comments = 1; if let Some(x) = value && x > 0 { consume(comments); } }",
            "fn f() { let comments = 1; while let Some(x) = next() && x < comments {} }",
        ] {
            assert_eq!(
                resolve(source),
                (LexicalBinding::Unknown, LexicalBinding::RustScopedValue),
                "{source}"
            );
        }
        for source in [
            "fn f(value: Option<u8>) { let comments = 1; if let Some(comments) = value && comments > 0 {} }",
            "fn f(value: Option<u8>) { let comments = 1; if let Some(comments) = value && ready { consume(comments); } }",
            "fn f(value: Option<u8>) { let comments = 1; if ready && let Some(x) = value && let Some(comments) = x.next() && comments > 0 {} }",
            "fn f(value: Option<u8>) { let comments = 1; if let bind!() = value && ready { consume(comments); } }",
            "fn f(value: Option<u8>) { if let Some(x) = value && x > comments {} }",
        ] {
            assert_eq!(
                resolve(source),
                (LexicalBinding::Unknown, LexicalBinding::Unknown),
                "{source}"
            );
        }
    }

    #[test]
    fn rust_scope_proves_inner_let_inside_pattern_control_flow() {
        for source in [
            "fn f() { while let Some(offset) = next() { let comments = offset + 1; comments; } }",
            "fn f() { if let Some(offset) = next() { let comments = offset + 1; comments; } }",
            "fn f() { for offset in values { let comments = offset + 1; comments; } }",
            "fn f() { match value { Some(offset) => { let comments = offset + 1; comments; }, _ => {} } }",
        ] {
            assert_eq!(
                resolve_last(source),
                LexicalBinding::RustValueBinding,
                "{source}"
            );
        }

        let source = "fn f(values: &[u32]) -> Option<usize> { let mut cursor = 0; while let Some(offset) = values[cursor..].iter().position(|v| *v == 0) { let comments = cursor + offset; if comments > 2 { return Some(comments); } cursor = comments + 1; } None }";
        let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        assert!(!tree.root_node().has_error());
        let index = RustScopeIndex::build(tree.root_node(), source.as_bytes()).unwrap();
        let positions: Vec<_> = source.match_indices("comments").collect();
        assert_eq!(positions.len(), 4);
        for (start, _) in positions {
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + "comments".len())
                .unwrap();
            assert_eq!(
                index.resolve(node, source.as_bytes()),
                LexicalBinding::RustValueBinding,
                "position {start}: {source}"
            );
        }
    }

    #[test]
    fn rust_scope_proves_outer_binding_in_unrelated_for_pattern_body() {
        for source in [
            "fn f() { let comments = 1; for value in values { comments(); } }",
            "fn f() { let comments = 1; for (index, value) in values { consume(comments); } }",
            "fn f(comments: String) { for value in values { consume(&comments); } }",
            "fn f() { let comments = 1; for value in values { for next in rest { consume(comments); } } }",
            "fn f() { let comments = 1; for Some(value) in values { consume(comments); } }",
        ] {
            assert_eq!(
                resolve_last(source),
                LexicalBinding::RustValueBinding,
                "{source}"
            );
        }
        for source in [
            "fn f() { let comments = 1; for comments in values { comments(); } }",
            "fn f() { let comments = 1; for (value, comments) in values { comments(); } }",
            "fn f() { let comments = 1; for (value, r#comments) in values { comments(); } }",
            "fn f() { let comments = 1; for bind!() in values { comments(); } }",
            "fn f() { let comments = 1; for K in values { comments(); } }",
            "fn f() { let comments = 1; for value in values { let capture = |arg| comments(); } }",
            "fn f() { let comments = 1; for value in values { unknown!(); comments(); } }",
            "fn f() { let comments = 1; for value in values { use crate::api::comments; comments(); } }",
        ] {
            assert_eq!(resolve_last(source), LexicalBinding::Unknown, "{source}");
        }
    }

    /// for の反復の対象には、for のパターンの束縛が届かない。match の値と同じく外側の束縛に解決し、
    /// パターンが同じ名前を束縛していても反復の対象はその束縛を指さない (Issue #686)。
    #[test]
    fn rust_scope_resolves_for_iterables_without_entering_pattern_bindings() {
        for source in [
            "fn f(comments: Vec<u8>) { for value in comments { consume(value); } }",
            "fn f() { let comments = 1; for value in comments() { consume(value); } }",
            "fn f(comments: Vec<u8>) { for comments in comments {} }",
            "fn f(comments: Vec<u8>) { for value in values { for next in comments {} } }",
        ] {
            assert_eq!(
                resolve_last(source),
                LexicalBinding::RustValueBinding,
                "{source}"
            );
        }
        for source in [
            "fn f() { for value in comments() { consume(value); } }",
            "fn f() { for comments in comments() {} }",
            "fn f(comments: Vec<u8>) { for comments in values { for value in comments {} } }",
        ] {
            assert_eq!(resolve_last(source), LexicalBinding::Unknown, "{source}");
        }

        // レシーバーの値の宣言も、反復の対象からはパターンを越えて外側に引く。対照の本体では、
        // パターンの束縛が名前を隠す。
        for (source, outer) in [
            (
                "fn f(comments: Vec<u8>) { for comments in comments.chunks(2) {} }",
                true,
            ),
            (
                "fn f(comments: Vec<u8>) { for comments in values { comments.len(); } }",
                false,
            ),
        ] {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let start = source.rfind("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + "comments".len())
                .unwrap();
            let mut ancestors = Vec::new();
            let mut current = node.parent();
            while let Some(parent) = current {
                ancestors.push(parent);
                current = parent.parent();
            }
            ancestors.reverse();
            let function = ancestors
                .iter()
                .find(|ancestor| ancestor.kind() == "function_item")
                .unwrap()
                .id();
            let index = RustScopeIndex::build(node, source.as_bytes()).unwrap();
            assert_eq!(
                index.receiver_binding("comments", node, &ancestors),
                outer.then_some(function),
                "{source}"
            );
        }
    }

    /// for のパターンの束縛は、クロージャの引数と同じ規則で証明する (Issue #700)。パターンの位置そのものは関数を
    /// 指さない (関数の項目はパターンに書けない)。本体での出現は、名前がどの束縛を指すかだけを問う形
    /// (`value_binding_along`) では位置によらず、impact の規則 (`impact_binding`) ではデータとして使う位置でだけ、
    /// その束縛と証明する。
    #[test]
    fn rust_scope_proves_for_pattern_bindings_like_closure_parameters() {
        let resolve = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let start = source.rfind("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + "comments".len())
                .unwrap();
            let index = RustScopeIndex::build(node, source.as_bytes()).unwrap();
            let mut ancestors = Vec::new();
            let mut parent = node.parent();
            while let Some(ancestor) = parent {
                ancestors.push(ancestor);
                parent = ancestor.parent();
            }
            ancestors.reverse();
            (
                index.impact_binding(node, source.as_bytes()),
                index.value_binding_along(node, &ancestors, source.as_bytes()),
            )
        };
        // パターンの位置と、データとして使う位置: どちらも証明する。
        for source in [
            "fn f(v: &[u8]) { for comments in v {} }",
            "fn f(v: &[(u8, u8)]) { for (value, comments) in v {} }",
            "fn f(v: &[Item]) { for Item { comments, .. } in v {} }",
            "fn f(v: &[u8]) { for comments in v { comments.count_ones(); } }",
            "fn f(v: &[&str]) { for comments in v { comments.parse::<u8>(); } }",
            "fn f(v: &[Item]) { let mut n = 0; for comments in v { n += comments.kind; } }",
            "fn f(v: &[(u8, u8)]) { for comments in v { if comments.0 > 0 {} } }",
            "fn f(v: &mut [[u8; 2]]) { for comments in v.iter_mut() { comments[0] += 1; } }",
            "fn f(v: &mut [Item]) { for comments in v.iter_mut() { comments.name = String::new(); } }",
            "fn f(v: &[Item]) { for comments in v { if comments.hidden { break; } } }",
            "fn f(v: &[Item]) { for comments in v { while comments.busy {} } }",
            "fn f(v: &mut [u8], w: &[u8]) { for (name, comments) in w.iter().zip(v) { *comments = *name; } }",
            "fn f(v: &[u8]) { for comments in v { if *v.first().unwrap() > 0 { consume(comments + 1); } } }",
            "fn f(v: &[u8]) { for comments in v { v.iter().map(|x| x + comments.count_ones()); } }",
        ] {
            assert_eq!(
                resolve(source),
                (
                    LexicalBinding::RustScopedValue,
                    LexicalBinding::RustScopedValue
                ),
                "{source}"
            );
        }
        // データとして使わない位置 (呼び出しの関数・引数・初期化子・添字・代入の右辺。値の一部や参照を取り出す
        // 式は、その先の使い方で決める): 名前の束縛だけを問うときだけ証明する。
        for source in [
            "fn f(v: &[fn() -> u8]) { for comments in v { comments(); } }",
            "fn f(v: &[u8]) { for comments in v { consume(comments); } }",
            "fn f(v: &[&u8]) { for comments in v { consume(*comments); } }",
            "fn f(v: &[u8]) { for comments in v { consume(&comments); } }",
            "fn f(v: Vec<usize>, w: &[u8]) { for comments in v { if w[comments] > 0 {} } }",
            "fn f(v: &[u8]) { let mut last = &0; for comments in v { last = comments; } }",
            "fn f(v: &[(u8, u8)]) { for comments in v { consume(comments.0); } }",
            "fn f(v: &[Item]) { for comments in v { consume(comments.name); } }",
            "fn f(v: &[[fn() -> u8; 1]]) { for comments in v { comments[0](); } }",
            "fn f(v: &[(fn() -> u8, u8)]) { for comments in v { let call = comments.0; } }",
        ] {
            assert_eq!(
                resolve(source),
                (LexicalBinding::Unknown, LexicalBinding::RustScopedValue),
                "{source}"
            );
        }
        // 束縛を確かめられないパターン、パターンが束縛しない名前、束縛と使用の間の文のマクロは、どちらも証明
        // しない。
        for source in [
            "fn f(v: &[u8]) { for bind!(comments) in v { comments.count_ones(); } }",
            "fn f(v: &[u8]) { for value in v { comments.count_ones(); } }",
            "fn f(v: &[u8]) { for comments in v { hidden!(); comments.count_ones(); } }",
        ] {
            assert_eq!(
                resolve(source),
                (LexicalBinding::Unknown, LexicalBinding::Unknown),
                "{source}"
            );
        }
    }

    /// 文の位置の標準のマクロの後の、クロージャの中の捕捉も、クロージャの外の使用と同じく、マクロの検査の要る
    /// 束縛として返す (Issue #700)。字句スコープでだけ確かめた束縛なので、impact 側が写しで確かめ直す形で返す。
    #[test]
    fn rust_scope_keeps_macro_value_bindings_captured_by_closures() {
        let resolve = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let start = source.rfind("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + "comments".len())
                .unwrap();
            let index = RustScopeIndex::build(node, source.as_bytes()).unwrap();
            index.impact_binding(node, source.as_bytes())
        };
        for (source, expected) in [
            (
                "fn f(raw: Vec<u8>) { let comments = raw; debug_assert_eq!(comments.len(), 2); consume(&comments); }",
                LexicalBinding::RustMacroValueBinding,
            ),
            (
                "fn f(raw: Vec<u8>, old: Option<u8>) { let comments = raw; debug_assert_eq!(comments.len(), 2); old.map(|old| len(&comments)); }",
                LexicalBinding::RustScopedMacroValue,
            ),
            (
                "fn f(raw: Vec<u8>, old: Option<u8>) { let comments = raw; old.map(|old| len(&comments)); }",
                LexicalBinding::RustScopedValue,
            ),
            (
                "fn f(raw: Vec<u8>, old: Option<u8>) { let comments = raw; hidden!(); old.map(|old| len(&comments)); }",
                LexicalBinding::Unknown,
            ),
        ] {
            assert_eq!(resolve(source), expected, "{source}");
        }
    }

    #[test]
    fn rust_scope_inner_let_keeps_opaque_bindings_and_barriers_unknown() {
        for source in [
            "fn f() { while let Some(comments) = next() { comments(); } }",
            "fn f() { if let Some(comments) = next() { comments(); } }",
            "fn f() { for comments in values { comments(); } }",
            "fn f() { match value { Some(comments) => comments(), _ => () } }",
            "fn f() { while let Some(offset) = next() { let comments = comments(); } }",
            "fn f() { while let Some(offset) = next() { let comments = 1; let comments = crate::api::comments; comments(); } }",
            "fn f() { while let Some(offset) = next() { let mut comments = || 1; comments = crate::api::comments; comments(); } }",
            "fn f() { while let Some(offset) = next() { let comments = 1; create_binding!(); comments(); } }",
            "fn f() { while let Some(offset) = next() { #[cfg(feature=\"x\")] let comments = 1; comments(); } }",
            "fn f() { while let Some(offset) = next() { let comments = 1; fn inner() { comments(); } } }",
            "fn comments(n: u8) {} #[cfg(test)] mod tests { use super::*; #[test] fn invokes() { comments(1); } }",
        ] {
            assert_eq!(resolve_last(source), LexicalBinding::Unknown, "{source}");
        }
        assert_eq!(
            resolve_last(
                "fn f() { while let Some(offset) = next() { let comments = offset; dbg!(comments); } }"
            ),
            LexicalBinding::RustMacroValueBinding
        );
    }

    #[test]
    fn rust_scope_keeps_order_boundaries_attributes_and_unknown_scopes() {
        for source in [
            "fn f() { let comments = comments(); }",
            "fn f() { let comments; comments = crate::api::comments; comments(); }",
            "fn f() { let mut comments = || 1; comments = crate::api::comments; comments(); }",
            "fn f(mut comments: fn()) { comments = crate::api::comments; comments(); }",
            "fn f() { let comments; (comments,) = (crate::api::comments,); comments(); }",
            "fn f() { let comments; comments = crate::api::r#comments; comments(); }",
            "fn f() { let r#comments; r#comments = crate::api::comments; comments(); }",
            "fn f() { let comments; comments = identity!(crate::api::comments); comments(); }",
            "fn f() { let comments; let capture = || { comments = crate::api::comments; }; comments(); }",
            "fn f() { let comments = 1; object.comments = crate::api::comments; comments(); }",
            "fn f() { let comments = || comments(); }",
            "fn f() { comments(); let value = 1; }",
            "fn f() { { let comments = 1; } comments(); }",
            "fn f() { let Some(comments) = value else { comments(); return; }; }",
            "fn f() { let comments = 1; fn inner() { comments(); } }",
            "fn f() { let comments = 1; let value = const { comments() }; }",
            "fn f() { let comments = 1; const VALUE: u8 = comments(); }",
            "fn f() { let comments = 1; static VALUE: u8 = comments(); }",
            "fn f() { let comments = 1; mod inner { fn f() { comments(); } } }",
            "fn f() { let comments = 1; impl Data { fn f() { comments(); } } }",
            "fn f() { let comments = 1; { use crate::api::comments; comments(); } }",
            "fn f() { let comments = 1; { use crate::api::*; comments(); } }",
            "fn f() { let comments = 1; comments(); fn comments() {} }",
            "fn f() { let comments = 1; { comments(); fn unrelated() {} } }",
            "fn f() { #[cfg(feature=\"x\")] let comments = 1; comments(); }",
            "fn f(#[cfg(feature=\"x\")] comments: u8) { comments(); }",
            "fn f(#[cfg(feature=\"x\")] /* note */ comments: u8) { comments(); }",
            "fn f() { let comments = 1; create_binding!(); comments(); }",
            "fn f() { let comments = 1; comments!(); }",
            "fn f() { let comments = 1; crate::api::comments(); }",
            "fn f() { let comments = 1; self::comments(); }",
            "fn f() { let comments = 1; object.comments(); }",
            "fn f() { let comments = 1; let value: comments = input; }",
            "fn f() { let comments = 1; let value: [u8; comments] = input; }",
            "fn f(comments: u8) -> [u8; comments] { value }",
            "fn f() { let comments = 1; match value { _ => comments() }; }",
            "fn f() { let comments = 1; if let Some(x) = value { comments(); } }",
            "fn f() { let comments = 1; while let Some(x) = value { comments(); } }",
            "fn f() { let comments = 1; if ready && let Some(x) = value { comments(); } }",
            "fn f() { let comments = 1; let capture = |x| comments(); }",
            "fn f() { let comments = 1; let Data { comments: other } = value; }",
            "fn f() { let comments = 1; let comments(_) = value; }",
            "fn f() { let comments = crate::api::comments; comments(); }",
            "fn f() { let comments = 1; let comments = crate::api::comments; comments(); }",
            "fn f(comments: usize) { let comments = crate::api::comments; comments(); }",
            "fn f() { let comments = 1; let comments = comments; comments; }",
            "fn f() { let comments = || crate::api::comments(); comments(); }",
            "fn f() { let comments = identity!(crate::api::comments); comments(); }",
            "fn f() { let comments = 1; #[cfg(feature=\"x\")] let comments = crate::api::comments; comments(); }",
            "fn f() { let comments = 1; let pattern!() = value; comments(); }",
            "fn f() { let comments = crate::api::r#comments; comments(); }",
            "fn f() { let r#comments = crate::api::comments; comments(); }",
            // 省略形のフィールド・フィールドの値・引数・添字は、同じ名前の外側の値を読む (Issue #707)。
            // 呼び出しでない使用で確かめる (呼び出しは、フィールドから読んだ束縛としても確かめない)。
            "fn f() { let comments = Data { comments }; comments; }",
            "fn f() { let comments = Data { comments: comments }; comments; }",
            "fn f() { let comments = data.get(comments); comments; }",
            "fn f() { let comments = data.comments(comments); comments; }",
            "fn f() { let comments = data[comments]; comments; }",
            "fn f() { let comments = comments; comments; }",
            "fn f() { let comments = offset_of!(Data, comments); comments; }",
            // 同じ名前のフィールドから読んだ束縛の呼び出しは、フィールドに入れた同じ名前の関数に着き得る
            // (`Holder { comments }`)。
            "fn f(h: Holder) { let comments = h.comments; comments(7); }",
            "fn f(h: Holder) { let comments = h.comments.clone(); comments::<u8>(); }",
            "fn f(h: Holder) { let comments = h.comments; xs.map(|n| comments(n)); }",
            "fn f(h: Holder) { let mut comments = || 1; comments = h.comments; comments(); }",
            "fn f(mut comments: fn(), h: Holder) { comments = h.comments; comments(); }",
        ] {
            assert_eq!(resolve_last(source), LexicalBinding::Unknown, "{source}");
        }
    }

    #[test]
    fn rust_scope_macro_arguments_require_project_validation_and_simple_values() {
        for source in [
            "fn f() { let comments = 1; println!(\"{}\", comments); }",
            "fn f(comments: u8) { dbg!(comments); }",
            "fn f() { let comments = 1; let s = format!(\"{}\", comments); }",
            "fn f() { let comments = 1; vec![comments; 3]; }",
        ] {
            assert_eq!(
                resolve_last(source),
                LexicalBinding::RustMacroValueBinding,
                "{source}"
            );
        }
        for source in [
            "fn f() { let comments = 1; println!(\"{}\", (comments)); }",
            "fn f() { let comments = 1; println!(\"{}\", comments()); }",
            "fn f() { let comments = 1; println!(\"{}\", object.comments); }",
            "fn f() { let comments = 1; println!(\"{}\", crate::api::comments); }",
            "fn f() { let comments = 1; println!(\"{}\", f::<A, comments, B>()); }",
            "fn f() { let comments = 1; custom!(comments); }",
            "fn f() { let comments = 1; std::println!(\"{}\", comments); }",
        ] {
            assert_eq!(resolve_last(source), LexicalBinding::Unknown, "{source}");
        }
    }

    #[test]
    fn rust_scope_rejects_errors_and_does_not_reuse_another_walk() {
        for source in [
            "fn f() { let comments = 1; comments( }",
            "fn f() { let comments = 1; comments; } fn broken( {}",
            "fn f() { let comments = 1 comments; }",
            "fn f() { let closure = |#[cfg(feature=\"x\")] comments: u8| comments; }",
        ] {
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            let start = source.find("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + 8)
                .unwrap();
            assert!(
                RustScopeIndex::build(node, source.as_bytes()).is_none(),
                "{source}"
            );
        }
        let mut buffer = Vec::with_capacity(256);
        for source in [
            "fn f() { let comments = 1; comments; }",
            "fn f() { let comments = 1; bind!(); comments; }",
            "fn f() { let comments = 1; comments; }",
        ] {
            buffer.clear();
            buffer.extend_from_slice(source.as_bytes());
            buffer.resize(128, b' ');
            let tree = parser::parse_source(&buffer, LangId::Rust).unwrap();
            let start = source.rfind("comments").unwrap();
            let node = tree
                .root_node()
                .descendant_for_byte_range(start, start + 8)
                .unwrap();
            let resolved = RustScopeIndex::build(node, &buffer)
                .unwrap()
                .resolve(node, &buffer);
            assert_eq!(
                resolved == LexicalBinding::RustValueBinding,
                !source.contains("bind!")
            );
        }
    }

    #[test]
    fn rust_scope_node_tables_and_fields_exist_in_the_grammar() {
        let language = LangId::Rust.ts_language();
        for kind in PATTERN_WRAPPERS
            .iter()
            .chain(ITEM_BOUNDARIES)
            .chain(OPAQUE_SCOPES)
            .copied()
            .chain([
                "identifier",
                "shorthand_field_identifier",
                "tuple_struct_pattern",
                "struct_pattern",
                "field_pattern",
                "block",
                "function_item",
                "parameter",
                "attribute_item",
                "line_comment",
                "block_comment",
                "use_declaration",
                "macro_definition",
                "macro_invocation",
                "expression_statement",
                "let_declaration",
                "assignment_expression",
                "mutable_specifier",
                "primitive_type",
                "parenthesized_expression",
                "unary_expression",
                "binary_expression",
                "token_tree",
                "type_arguments",
                "type_binding",
                "scoped_identifier",
                "scoped_type_identifier",
                "if_expression",
                "while_expression",
                "closure_expression",
                "string_literal",
                "raw_string_literal",
                "integer_literal",
                "float_literal",
                "boolean_literal",
                "char_literal",
            ])
        {
            tree_sitter::Query::new(&language, &format!("({kind}) @node"))
                .unwrap_or_else(|error| panic!("{kind}: {error}"));
        }
        for query in [
            "(let_declaration pattern: (_) value: (_) alternative: (block))",
            "(assignment_expression left: (_) right: (_))",
            "(function_item parameters: (_) return_type: (_) body: (_))",
            "(parameter pattern: (_) type: (_))",
            "(closure_expression parameters: (_) body: (_))",
            "(if_expression condition: (_))",
            "(while_expression condition: (_))",
            "(struct_pattern type: (_))",
            "(tuple_struct_pattern type: (_))",
            "(field_pattern name: (_) pattern: (_))",
        ] {
            tree_sitter::Query::new(&language, query)
                .unwrap_or_else(|error| panic!("{query}: {error}"));
        }
    }
}
