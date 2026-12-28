//! 型の見出しの変更の判定。
//!
//! 書き方だけの変更と、使う側を壊さない変更を分ける。主コンストラクターの引数だけの変更は、作る所を 1 つずつ
//! 確かめ、引数の合わない呼び出しが残っていなければ、直し終えたとする。型の名前だけを使う所は直さなくてよい。

use std::path::{Path, PathBuf};

use super::super::kotlin_signature;
use super::super::ref_index::{
    DiffFileLookup, changed_lines_for_ref_path, parsed_ref_file_shared, ref_name_node,
};
use super::super::signature::is_type_symbol;
use super::*;
use crate::engine::impact::constructors::ConstructorCheck;
use crate::engine::impact::java_constructors::{Arity, visit_calls};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::type_contract::{self, HeaderChange};
use crate::language::LangId;
use crate::models::reference::{RefKind, SymbolReference};
use crate::models::symbol::SymbolKind;

/// 新旧の構文木の根とソース。
type Side<'a> = (tree_sitter::Node<'a>, &'a [u8]);

fn is_type_kind(kind: &str, lang: LangId) -> bool {
    let kind = match kind {
        "class" => SymbolKind::Class,
        "enum" => SymbolKind::Enum,
        "interface" => SymbolKind::Interface,
        "struct" => SymbolKind::Struct,
        "trait" => SymbolKind::Trait,
        "type" => SymbolKind::Type,
        "union" => SymbolKind::Union,
        "constant" => SymbolKind::Constant,
        "variable" => SymbolKind::Variable,
        _ => return false,
    };
    is_type_symbol(kind, lang)
}

/// 引数の並びを変えた型を、作る所。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Constructions {
    /// 変える前に書けた呼び出しは、変えた後も同じ意味になる。
    Unchanged,
    /// 合わなくなった呼び出しは、残っていない。
    Updated,
    /// 合わない呼び出しか、確かめられない使い方が残っている。
    Unresolved,
}

impl ChangedSignatureFiles<'_> {
    /// 型の見出しの変更か。見出しを比べられないか、型を使うすべての所に響く変更なら `None`。
    pub(super) fn type_header_decision(
        &self,
        inputs: &DetectionInputs<'_>,
        state: &mut DetectionState<'_>,
        candidate: &SignatureCandidate<'_>,
    ) -> Option<SignatureDecision> {
        let lang = self
            .lang_id
            .filter(|lang| is_type_kind(candidate.kind, *lang))?;
        let site = self.compatible_site(inputs, candidate);
        let mut sources = SignatureSourceCache::for_inputs(inputs);
        let pair = sources.get(&site)?;
        let (old_tree, new_tree) = pair.parse_pair(lang)?;
        let (old, new): (Side<'_>, Side<'_>) = (
            (old_tree.root_node(), &pair.old),
            (new_tree.root_node(), &pair.new),
        );
        let name = bare_name(candidate.name);
        let before = type_contract::unique_header(lang, old.0, old.1, name)?;
        let after = type_contract::unique_header(lang, new.0, new.1, name)?;
        match before.compare(&after) {
            HeaderChange::Same => Some(SignatureDecision::Omit),
            HeaderChange::Compatible => Some(SignatureDecision::Compatible(
                site.compatible("type_header_compatible"),
            )),
            HeaderChange::Breaking => None,
            // 読み比べられない見出しは、先頭の行が変わったときだけ、変わったとする。
            HeaderChange::Unknown => {
                (!before.changes_first_line(&after)).then_some(SignatureDecision::Omit)
            }
            HeaderChange::Constructor => {
                let proven = kotlin_signature::detect(
                    &site,
                    &mut SignatureSourceCache::for_inputs(inputs),
                    inputs.diff_files,
                    inputs.ref_index,
                );
                // `data class` は、`copy` と `componentN` も引数から作られる。
                let is_data = match proven {
                    Some(kotlin_signature::Detection::Compatible(compatible)) => {
                        return Some(SignatureDecision::Compatible(compatible));
                    }
                    Some(kotlin_signature::Detection::Unverified) => true,
                    None => false,
                };
                let refs = inputs.ref_index.refs_for(name)?;
                let constructions =
                    self.constructions(inputs, state.closure_caches, (lang, name), old, new, refs);
                Some(match constructions {
                    Constructions::Unchanged if !is_data => {
                        SignatureDecision::Compatible(site.compatible("type_header_compatible"))
                    }
                    Constructions::Updated if !is_data || before.appends_parameters(&after) => {
                        SignatureDecision::ClosedInDiff
                    }
                    _ if is_data => SignatureDecision::Unverified(ApiModificationUnverified {
                        reason: ApiModificationUnverifiedReason::CompatibilityUnverified,
                        first_unproven: None,
                    }),
                    _ => SignatureDecision::Blocking(None),
                })
            }
        }
    }

    /// 型 `name` を作る所が、変えた後の引数に合うか。
    fn constructions(
        &self,
        inputs: &DetectionInputs<'_>,
        caches: &mut ApiClosureCaches,
        (lang, name): (LangId, &str),
        old: Side<'_>,
        new: Side<'_>,
        refs: &[SymbolReference],
    ) -> Constructions {
        let mut paths: Vec<&str> = refs.iter().map(|one| one.path.as_str()).collect();
        paths.sort_unstable();
        paths.dedup();
        let callers: Vec<PathBuf> = paths
            .iter()
            .map(|path| Path::new(inputs.dir).join(path))
            .collect();
        let target = (lang, self.new_path, name);
        let check = ConstructorCheck::new(Path::new(inputs.dir), target, old, new, &callers);
        let arities = (lang == LangId::Java)
            .then(|| record_arities(old, name).zip(record_arities(new, name)))
            .flatten();
        let resolved = match (&check, &arities) {
            (None, None) if matches!(lang, LangId::CSharp | LangId::Kotlin) => {
                Constructions::Unchanged
            }
            // 引数の並びを読み比べられない。
            (None, None) => return Constructions::Unresolved,
            _ => Constructions::Updated,
        };
        let mut diff_files = DiffFileLookup::new(inputs.diff_files, inputs.dir, caches);
        for path in paths {
            let changed =
                changed_lines_for_ref_path(inputs.dir, inputs.base, path, &mut diff_files, caches);
            let is_updated = |from: usize, to: usize| {
                let changed = changed.as_ref();
                changed.is_some_and(|changed| (from..=to).any(|row| changed.contains(&row)))
            };
            let Some(file) = parsed_ref_file_shared(inputs.dir, path, caches) else {
                return Constructions::Unresolved;
            };
            let root = file.tree.root_node();
            // 名前を参照としてだけ持つ所 (`::Rate`) と、成分を並べるパターンは、引数を確かめられない。
            let own = refs.iter().filter(|one| one.path == path);
            for one in own.filter(|one| one.kind != Some(RefKind::Definition)) {
                let node = ref_name_node(&file, name, one.line, one.column);
                let is_foreign = file.lang_id != lang;
                if node.is_none_or(|node| names_constructor(node, is_foreign, check.as_ref()))
                    && !is_updated(one.line, one.line)
                {
                    return Constructions::Unresolved;
                }
            }
            if let Some(check) = &check {
                let broken = check.broken_calls(root, &file.source, file.lang_id, path);
                if broken
                    .into_iter()
                    .any(|(from, to, is_rejected)| is_rejected || !is_updated(from, to))
                {
                    return Constructions::Unresolved;
                }
            }
            if let Some((before, after)) = &arities {
                let mut is_broken = false;
                let is_complete = visit_calls(root, &file.source, |call| {
                    if call.owner != name {
                        return;
                    }
                    let takes =
                        |arities: &[Arity], count| arities.iter().any(|arity| arity.accepts(count));
                    is_broken |= match call.count {
                        Some(count) => {
                            !takes(after, count)
                                || takes(before, count) && !is_updated(call.line, call.line)
                        }
                        None => true,
                    };
                });
                if !is_complete || is_broken {
                    return Constructions::Unresolved;
                }
            }
        }
        resolved
    }
}

/// 型の名前 `node` が、引数を渡さずにコンストラクターを指すか、成分を並べて受けるか。`is_foreign` は、引数を
/// 読み比べない別の言語のファイルか (Kotlin のクラスを作る Java)。
fn names_constructor(
    node: tree_sitter::Node<'_>,
    is_foreign: bool,
    check: Option<&ConstructorCheck>,
) -> bool {
    let mut outer = node.parent();
    for _ in 0..3 {
        let Some(one) = outer else {
            return false;
        };
        match one.kind() {
            "callable_reference" | "record_pattern" => return true,
            "object_creation_expression" | "superclass" => return is_foreign,
            "recursive_pattern" => {
                let mut cursor = one.walk();
                return one
                    .named_children(&mut cursor)
                    .find(|part| part.kind() == "positional_pattern_clause")
                    .is_some_and(|clause| {
                        is_foreign
                            || one.has_error()
                            || one.child_by_field_name("type") != Some(node)
                            || !check.is_some_and(|check| check.preserves_pattern(clause))
                    });
            }
            _ => outer = one.parent(),
        }
    }
    false
}

/// Java の `record` の、作れる引数の数。`record` でなければ `None`。
fn record_arities((root, source): Side<'_>, name: &str) -> Option<Vec<Arity>> {
    let mut found = None;
    let _: std::ops::ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        let is_target = node.kind() == "record_declaration"
            && node
                .child_by_field_name("name")
                .is_some_and(|own| own.utf8_text(source) == Ok(name));
        if !is_target {
            return std::ops::ControlFlow::Continue(Walk::Descend);
        }
        let body = node.child_by_field_name("body");
        let members = body.into_iter().flat_map(|body| {
            let mut cursor = body.walk();
            body.named_children(&mut cursor).collect::<Vec<_>>()
        });
        let own = Arity::from_declaration(node);
        let written = members
            .filter(|member| member.kind() == "constructor_declaration")
            .map(Arity::from_declaration);
        found = std::iter::once(own).chain(written).collect();
        std::ops::ControlFlow::Break(())
    });
    found
}
