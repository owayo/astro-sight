//! 同じ名前空間の拡張メソッドで、位置指定 record の従来の分解が通るか。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::PathBuf;

use tree_sitter::Node;

use super::{
    CallerFile, Index, Nesting, Operation, Product, Request, TypeName, children,
    deconstruct_signature, has_token, is_type_declaration, modifiers, name_parts, plain_name, text,
};
use crate::engine::parser;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 変更した record ごとに、同じ個数の候補が 1 つだけで出力型も合うか調べる。
pub(in super::super) fn resolve(files: &[PathBuf], index: &Index) -> HashSet<usize> {
    let mut candidates = HashMap::new();
    if !index.changes.iter().any(|change| {
        !change.product.is_nested
            && change
                .lost_deconstruction
                .as_ref()
                .is_some_and(|lost| lost.extension_outputs.is_some())
    }) {
        return HashSet::new();
    }
    for file in files {
        let Some(path) = camino::Utf8Path::from_path(file) else {
            return HashSet::new();
        };
        if LangId::from_path(path).ok() != Some(LangId::CSharp) {
            continue;
        }
        let Ok(source) = parser::read_file(path) else {
            return HashSet::new();
        };
        if memchr::memmem::find(&source, b"Deconstruct").is_none() {
            continue;
        }
        let Ok(tree) = parser::parse_source(&source, LangId::CSharp) else {
            return HashSet::new();
        };
        let Ok(relative) = path.strip_prefix(index.dir.as_str()) else {
            return HashSet::new();
        };
        let relative = crate::git_support::normalize_workspace_separators(relative.as_str());
        let root = tree.root_node();
        if root.has_error() || !collect(root, &source, &relative, index, &mut candidates) {
            return HashSet::new();
        }
    }
    candidates
        .into_iter()
        .filter_map(|(id, unique)| unique.then_some(id))
        .collect()
}

fn collect(
    root: Node<'_>,
    source: &[u8],
    file: &str,
    index: &Index,
    candidates: &mut HashMap<usize, bool>,
) -> bool {
    let mut nesting = Nesting::default();
    walk_preorder(root, Children::Named, |node, depth| {
        // 別名による競合や条件付きの宣言は確かめられない。
        if node.kind() == "preproc_if"
            || node.kind() == "using_directive" && node.child_by_field_name("name").is_some()
            || matches!(
                node.kind(),
                "namespace_declaration" | "file_scoped_namespace_declaration"
            ) && node
                .child_by_field_name("name")
                .and_then(|n| name_parts(text(n, source)))
                .is_none()
        {
            return ControlFlow::Break(());
        }
        nesting.enter(node, depth, source);
        if !is_type_declaration(node.kind()) {
            return ControlFlow::Continue(Walk::Descend);
        }
        let flags = modifiers(node, source);
        if node.kind() == "class_declaration"
            && flags.contains(&"static")
            && !children(node)
                .iter()
                .any(|n| n.kind() == "type_parameter_list")
            && let Some(body) = node.child_by_field_name("body")
        {
            let package = &nesting.path()[..nesting.package()];
            let members = children(body);
            if members.iter().any(|m| m.kind() == "preproc_if") {
                return ControlFlow::Break(());
            }
            // 同名の入れ子型が、レシーバーの型名を隠す可能性がある。
            let visible = flags.contains(&"public")
                && !flags.contains(&"partial")
                && !flags.contains(&"file")
                && !members.iter().any(|m| is_type_declaration(m.kind()));
            for &member in &members {
                if member.kind() == "method_declaration"
                    && member
                        .child_by_field_name("name")
                        .is_some_and(|name| plain_name(name, source) == "Deconstruct")
                {
                    consider(
                        member,
                        source,
                        package,
                        visible.then_some(file),
                        index,
                        candidates,
                    );
                }
            }
        }
        // 入れ子のクラスには拡張メソッドを宣言できない。
        ControlFlow::Continue(Walk::Skip)
    })
    .is_continue()
}

fn consider(
    method: Node<'_>,
    source: &[u8],
    package: &[String],
    public_owner: Option<&str>,
    index: &Index,
    candidates: &mut HashMap<usize, bool>,
) {
    let Some(parameters) = method.child_by_field_name("parameters") else {
        return;
    };
    let params = children(parameters);
    let [receiver, outputs @ ..] = params.as_slice() else {
        return;
    };
    let passing = modifiers(*receiver, source);
    if !passing.contains(&"this")
        || !modifiers(method, source).contains(&"static")
        || outputs
            .iter()
            .any(|&param| !modifiers(param, source).contains(&"out"))
    {
        return;
    }
    let Some(ty) = receiver.child_by_field_name("type") else {
        return;
    };
    let Some(name) = TypeName::read(ty, source) else {
        return;
    };
    let Some(ids) = name.parts.last().and_then(|last| index.names.get(last)) else {
        return;
    };
    // 別ファイルで同じ綴りの型名が異なる型を指すことがある。組み込み型だけを照合する。
    let comparable = passing == ["this"]
        && (ty.kind() == "identifier" || name.is_absolute && !text(ty, source).contains('<'))
        && outputs.iter().all(|param| {
            param
                .child_by_field_name("type")
                .is_some_and(|ty| ty.kind() == "predefined_type")
        });
    let signature = comparable
        .then(|| deconstruct_signature(method, outputs, source))
        .flatten();
    for &id in ids {
        let change = &index.changes[id];
        let Some(lost) = &change.lost_deconstruction else {
            continue;
        };
        let path = &change.product.path;
        if change.product.is_nested
            || outputs.len() != lost.count
            || path[..path.len() - 1] != *package
            || !refers_to(&name, path)
            || !index.namesakes(LangId::CSharp, path).is_empty()
        {
            continue;
        }
        // 別ファイルは同じプロジェクトか分からないため、競合を検出するためだけに使う。
        let valid = public_owner == Some(change.file.as_str())
            && signature.is_some()
            && signature == lost.extension_outputs;
        // 出力型の異なるオーバーロードも、型推論する分解では競合する。
        candidates
            .entry(id)
            .and_modify(|unique| *unique = false)
            .or_insert(valid);
    }
}

fn refers_to(name: &TypeName, path: &[String]) -> bool {
    name.parts == path || !name.is_absolute && name.parts.len() == 1 && path.ends_with(&name.parts)
}

pub(super) fn applies(request: &Request<'_>, product: &Product, file: &CallerFile<'_>) -> bool {
    let Operation::Deconstruct { package, .. } = request.operation else {
        return false;
    };
    if file.root.has_error()
        || request.scope[..package] != product.path[..product.path.len() - 1]
        || !refers_to(&request.name, &product.path)
    {
        return false;
    }
    // 位置パターンと直接呼び出しで名前を指定した場合、出力の型だけでは対応が分からない。
    if request.at.kind() == "recursive_pattern"
        && children(request.at).into_iter().any(|clause| {
            clause.kind() == "positional_pattern_clause"
                && children(clause)
                    .into_iter()
                    .any(|part| has_token(part, ":"))
        })
    {
        return false;
    }
    !request
        .at
        .child_by_field_name("arguments")
        .is_some_and(|args| {
            children(args)
                .iter()
                .any(|arg| arg.child_by_field_name("name").is_some())
        })
}
