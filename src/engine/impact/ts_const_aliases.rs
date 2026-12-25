//! named import の別名が指す値を読む位置を、元の公開シンボルの caller に加える。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::js_scope::{
    Namespace, find_binding_in_scope, is_scope_node, visit_import_bindings,
};
use crate::engine::js_string::decoded;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

#[derive(Clone, Copy)]
pub(super) struct Binding<T> {
    pub(super) target: T,
    pub(super) type_only: bool,
}

fn has_type_keyword(node: Node<'_>) -> bool {
    node.children(&mut node.walk())
        .any(|child| child.kind() == "type")
}

pub(super) fn import_name<'a>(node: Node<'_>, source: &'a [u8]) -> Option<Cow<'a, str>> {
    let raw = node.utf8_text(source).ok()?;
    match node.kind() {
        "identifier" => decoded(raw),
        "string" => decoded(crate::engine::js_string::quoted_contents(raw)?),
        _ => None,
    }
}

pub(super) fn module_imports<'s>(
    root: Node<'_>,
    source: &'s [u8],
    mut visit: impl FnMut(&str, Cow<'s, str>, Option<Cow<'s, str>>, bool, bool),
) {
    for statement in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "import_statement")
    {
        let Some(module) = statement
            .child_by_field_name("source")
            .and_then(|s| import_name(s, source))
        else {
            continue;
        };
        let type_only = has_type_keyword(statement);
        let _ = walk_preorder(statement, Children::Named, |node, _| {
            let spec = match node.kind() {
                "import_specifier" => node.child_by_field_name("name").and_then(|name| {
                    Some((
                        node.child_by_field_name("alias").unwrap_or(name),
                        Some(import_name(name, source)?),
                    ))
                }),
                "namespace_import" => node
                    .named_children(&mut node.walk())
                    .find(|n| n.kind() == "identifier")
                    .map(|n| (n, None)),
                "import_clause" => node
                    .named_children(&mut node.walk())
                    .find(|n| n.kind() == "identifier")
                    .map(|n| (n, Some(Cow::Borrowed("default")))),
                _ => None,
            };
            if let Some((name, exported)) = spec
                && let Some(local) = import_name(name, source)
            {
                visit(
                    &module,
                    local,
                    exported,
                    type_only || has_type_keyword(node),
                    node.kind() == "import_specifier",
                );
            }
            ControlFlow::<(), Walk>::Continue(Walk::Descend)
        });
    }
}

fn imports<'a, T: Copy>(
    root: Node<'_>,
    source: &'a [u8],
    mut resolve: impl FnMut(&str, &str) -> Option<T>,
) -> HashMap<Cow<'a, str>, Binding<T>> {
    let mut names = HashSet::new();
    let mut duplicates = HashSet::new();
    let mut result = HashMap::new();
    for stmt in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "import_statement")
    {
        visit_import_bindings(stmt, source, |name| {
            if let Some(name) = decoded(name)
                && !names.insert(name.to_string())
            {
                duplicates.insert(name.into_owned());
            }
            false
        });
    }
    module_imports(root, source, |module, local, exported, type_only, named| {
        if let Some(imported) = exported
            && named
            && let Some(target) = resolve(module, &imported)
        {
            result.insert(local, Binding { target, type_only });
        }
    });
    result.retain(|name, _| !duplicates.contains(name.as_ref()));
    result
}

struct Scope<'tree, T> {
    depth: usize,
    node: Node<'tree>,
    /// このスコープの中で受けた名前。
    bindings: HashMap<String, Binding<T>>,
    /// 名前ごとの、受けた所。
    owners: HashMap<String, Owner>,
}

/// 名前を受けた所。
#[derive(Clone, Copy)]
enum Owner {
    /// ファイル直下。
    Root,
    /// この番号のスコープ。
    Scope(usize),
    /// 別のものを指す。
    Hidden,
}

// 同じスコープ・名前への参照は、その親スコープまで含む解決結果を共用する。
fn owner<T>(
    scopes: &mut [Scope<'_, T>],
    source: &[u8],
    name: &str,
    escaped: Option<&HashSet<&str>>,
) -> Owner {
    let mut from = scopes.len();
    let mut value = Owner::Root;
    for (i, scope) in scopes.iter().enumerate().rev() {
        if let Some(&previous) = scope.owners.get(name) {
            value = previous;
            break;
        }
        from = i;
        if scope.bindings.contains_key(name) {
            value = Owner::Scope(i);
            break;
        }
        if std::iter::once(name)
            .chain(escaped.into_iter().flatten().copied())
            .any(|spelling| {
                find_binding_in_scope(scope.node, source, spelling, Namespace::Value).is_some()
                    || (matches!(
                        scope.node.kind(),
                        "class"
                            | "class_declaration"
                            | "abstract_class_declaration"
                            | "internal_module"
                    ) && scope
                        .node
                        .child_by_field_name("name")
                        .is_some_and(|n| n.utf8_text(source).ok() == Some(spelling)))
            })
        {
            value = Owner::Hidden;
            break;
        }
    }
    for scope in &mut scopes[from..] {
        scope.owners.insert(name.to_owned(), value);
    }
    value
}

pub(super) fn visit<'tree, T: Copy>(
    root: Node<'tree>,
    source: &[u8],
    resolve: impl FnMut(&str, &str) -> Option<T>,
    mut read: impl FnMut(Node<'tree>, T),
) {
    if root.has_error() {
        return;
    }
    let bindings = imports(root, source, resolve);
    visit_bindings(root, source, &bindings, |node, _, _, binding| {
        read(node, *binding)
    });
}

pub(super) fn visit_bindings<'tree, T>(
    root: Node<'tree>,
    source: &[u8],
    bindings: &HashMap<Cow<'_, str>, Binding<T>>,
    read: impl FnMut(Node<'tree>, &[Node<'tree>], bool, &T),
) {
    visit_scoped_bindings(root, source, bindings, |_| Vec::new(), read);
}

/// [`visit_bindings`] に、関数の中などで受けた名前を加える。`declare` は、宣言子が受けた名前を返す。
pub(super) fn visit_scoped_bindings<'tree, T>(
    root: Node<'tree>,
    source: &[u8],
    bindings: &HashMap<Cow<'_, str>, Binding<T>>,
    mut declare: impl FnMut(Node<'tree>) -> Vec<(String, Binding<T>)>,
    mut read: impl FnMut(Node<'tree>, &[Node<'tree>], bool, &T),
) {
    // 字句解決はソースの綴りを見るので、escape された同名の束縛も照合する。
    let mut escaped: HashMap<String, HashSet<&str>> = HashMap::new();
    if memchr::memmem::find(source, br"\u").is_some() {
        let _ = walk_preorder(root, Children::Named, |node, _| {
            if matches!(
                node.kind(),
                "identifier" | "type_identifier" | "shorthand_property_identifier_pattern"
            ) && let Ok(raw) = node.utf8_text(source)
                && raw.contains('\\')
                && let Some(name) = decoded(raw)
                && bindings.contains_key(name.as_ref())
            {
                escaped.entry(name.into_owned()).or_default().insert(raw);
            }
            ControlFlow::<(), Walk>::Continue(Walk::Descend)
        });
    }
    let mut scopes = Vec::<Scope<'_, T>>::new();
    let mut scoped = HashSet::new();
    let mut type_query_depth = None;
    let mut ancestors = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while scopes.last().is_some_and(|scope| scope.depth >= depth) {
            scopes.pop();
        }
        if type_query_depth.is_some_and(|start| start >= depth) {
            type_query_depth = None;
        }
        let kind = node.kind();
        if matches!(
            kind,
            "import_statement" | "export_clause" | "namespace_export" | "with_statement"
        ) {
            return ControlFlow::Continue(Walk::Skip);
        }
        if depth > 0
            && (is_scope_node(kind)
                || matches!(
                    kind,
                    "class"
                        | "class_declaration"
                        | "abstract_class_declaration"
                        | "internal_module"
                        | "function_signature"
                        | "method_signature"
                        | "abstract_method_signature"
                        | "function_type"
                        | "constructor_type"
                        | "construct_signature"
                        | "call_signature"
                ))
        {
            scopes.push(Scope {
                depth,
                node,
                bindings: HashMap::new(),
                owners: HashMap::new(),
            });
        }
        if kind == "variable_declarator"
            && let Some(scope) = scopes.last_mut()
        {
            let declared = declare(node);
            scoped.extend(declared.iter().map(|(name, _)| name.clone()));
            scope.bindings.extend(declared);
        }
        if kind == "type_query" {
            type_query_depth = Some(depth);
        }
        if matches!(
            kind,
            "identifier" | "shorthand_property_identifier" | "import"
        ) && let Ok(text) = node.utf8_text(source)
            && let Some(name) = decoded(text)
            && (bindings.contains_key(name.as_ref()) || scoped.contains(name.as_ref()))
            && !crate::engine::js_occurrence::is_intrinsic_jsx_name(
                node,
                ancestors.last().copied(),
                source,
            )
            && !ancestors.last().is_some_and(|parent| binds(*parent, node))
        {
            let binding = match owner(&mut scopes, source, &name, escaped.get(name.as_ref())) {
                Owner::Root => bindings.get(name.as_ref()),
                Owner::Scope(index) => scopes[index].bindings.get(name.as_ref()),
                Owner::Hidden => None,
            };
            if let Some(binding) =
                binding.filter(|binding| !binding.type_only || type_query_depth.is_some())
            {
                read(
                    node,
                    &ancestors,
                    type_query_depth.is_some(),
                    &binding.target,
                );
            }
        }
        ancestors.push(node);
        ControlFlow::<(), Walk>::Continue(Walk::Descend)
    });
}

/// `parent` の中の `node` が、値を読む所ではなく、受ける名前か。
fn binds(parent: Node<'_>, node: Node<'_>) -> bool {
    let is_field = |name| {
        parent
            .child_by_field_name(name)
            .is_some_and(|field| field.id() == node.id())
    };
    match parent.kind() {
        "variable_declarator" => is_field("name"),
        "pair_pattern" => is_field("value"),
        "assignment_pattern" => is_field("left"),
        "array_pattern" | "rest_pattern" => true,
        _ => false,
    }
}
