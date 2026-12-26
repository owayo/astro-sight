//! 明示した実装と派生型を、宣言の差分から逆にたどる。

mod syntax;

use super::NewSideSource;
use super::declaration::{DeclarationChangeInput, LazyOldSide};
use crate::engine::parser;
use crate::language::LangId;
use crate::models::impact::{DiffNewSide, FileImpact, ImpactedCaller};
use crate::models::review::{ImplementationCheck, ImplementationReason as Reason};
use camino::Utf8Path;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use syntax::Decl;

pub(super) struct Change {
    owner: String,
    file: String,
    lang: LangId,
    kind: &'static str,
    member: String,
    arity: usize,
    old: Option<usize>,
    required: bool,
}

fn short_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

impl Change {
    pub(super) fn owner_name(&self) -> &str {
        short_name(&self.owner)
    }
}

fn group(lang: LangId) -> LangId {
    if lang == LangId::Tsx {
        LangId::Typescript
    } else {
        lang
    }
}

pub(super) fn changes(input: &DeclarationChangeInput<'_>, old: &LazyOldSide) -> Vec<Change> {
    let lang = input.lang_id;
    let mut result = Vec::new();
    if input.root.has_error() || super::test_context::is_test_file_path(input.file_path) {
        return result;
    }
    let new = syntax::read(lang, input.root, input.source);
    let mut candidates = new
        .iter()
        .filter(|d| !d.extension && !d.implementation && d.methods.iter().any(|m| m.can_override))
        .peekable();
    if candidates.peek().is_none() {
        return result;
    }
    let Some((root, source, _)) = old.declarations(input) else {
        return result;
    };
    if root.has_error() {
        return result;
    }
    let before = syntax::read(lang, root, source);
    for decl in candidates {
        let mut same = before.iter().filter(|d| {
            !d.extension && !d.implementation && d.name == decl.name && d.kind == decl.kind
        });
        let Some(previous) = same.next() else {
            continue;
        };
        if same.next().is_some() {
            continue;
        }
        let mut old_methods: HashMap<&str, Vec<_>> = HashMap::new();
        for m in &previous.methods {
            old_methods.entry(&m.name).or_default().push(m);
        }
        for m in &decl.methods {
            if !m.can_override || m.flexible || !m.instance {
                continue;
            }
            let old = match old_methods
                .get(m.name.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                [] if m.required => None,
                [was]
                    if !was.flexible
                        && was.arity != m.arity
                        && !decl
                            .methods
                            .iter()
                            .any(|s| s.name == m.name && s.arity == was.arity) =>
                {
                    Some(was.arity)
                }
                [was] if !was.required && m.required => None,
                _ => continue,
            };
            result.push(Change {
                owner: decl.name.clone(),
                file: input.file_path.to_owned(),
                lang: group(lang),
                kind: decl.kind,
                member: m.name.clone(),
                arity: m.arity,
                old,
                required: m.required,
            });
        }
    }
    result
}

struct Entry {
    path: String,
    decl: Decl,
}

#[derive(Default)]
struct Index {
    entries: Vec<Entry>,
    types: HashMap<String, Vec<usize>>,
    derived: HashMap<String, Vec<usize>>,
    extensions: HashMap<String, Vec<usize>>,
}

impl Index {
    fn push(&mut self, path: &str, decl: Decl) {
        let index = self.entries.len();
        if !decl.implementation {
            let map = if decl.extension {
                &mut self.extensions
            } else {
                &mut self.types
            };
            map.entry(decl.name.clone()).or_default().push(index);
        }
        for base in &decl.bases {
            self.derived.entry(base.clone()).or_default().push(index);
        }
        self.entries.push(Entry {
            path: path.to_owned(),
            decl,
        });
    }

    fn resolve(&self, name: &str) -> Result<usize, Reason> {
        match self.types.get(name).map(Vec::as_slice) {
            None => Err(Reason::ExternalBase),
            Some([only]) => Ok(*only),
            _ => Err(Reason::AmbiguousType),
        }
    }

    fn find(&self, change: &Change, results: &mut Vec<ImplementationCheck>) {
        let mut todo = vec![change.owner.as_str()];
        let mut seen = HashSet::new();
        while let Some(parent) = todo.pop() {
            let Some(children) = self.derived.get(parent) else {
                continue;
            };
            for &index in children {
                if !seen.insert(index) {
                    continue;
                }
                let entry = &self.entries[index];
                let d = &entry.decl;
                if !d.implementation && !d.extension {
                    todo.push(&d.name);
                }
                if d.abstract_type && !d.methods.iter().any(|m| m.name == change.member) {
                    continue;
                }
                if matches!(change.lang, LangId::Python | LangId::Cpp)
                    && self.derived.contains_key(&d.name)
                    && !d.methods.iter().any(|m| m.name == change.member)
                {
                    continue;
                }
                if change.lang == LangId::Go
                    && super::removed::directory(&change.file)
                        != super::removed::directory(&entry.path)
                {
                    continue;
                }
                let Some((reason, line)) = self.judge(index, change) else {
                    continue;
                };
                results.push(ImplementationCheck {
                    file: change.file.clone(),
                    owner: change.owner_name().to_owned(),
                    member: change.member.clone(),
                    path: entry.path.clone(),
                    implementor: short_name(&d.name).to_owned(),
                    line,
                    reason,
                    added: change.old.is_none(),
                    kind: change.kind,
                });
            }
        }
    }

    fn judge(&self, start: usize, change: &Change) -> Option<(Reason, usize)> {
        let entry = &self.entries[start];
        let first = &entry.decl;
        let contract = self.resolve(&change.owner);
        if let Ok(id) = contract
            && self.entries[id].path != change.file
        {
            return None;
        }
        let mut uncertain = contract.err();
        let mut stale = None;
        let mut todo = vec![start];
        let mut seen = HashSet::new();
        while let Some(index) = todo.pop() {
            if !seen.insert(index) {
                continue;
            }
            let d = &self.entries[index].decl;
            if d.opaque {
                uncertain.get_or_insert(Reason::IncompleteBody);
            }
            if !d.extension && !d.implementation && self.resolve(&d.name).is_err() {
                uncertain.get_or_insert(Reason::AmbiguousType);
            }
            for m in d.methods.iter().filter(|m| m.name == change.member) {
                if m.required || !m.instance {
                    continue;
                }
                // TypeScript は余分な引数を使わない実装も許す。
                if m.arity == change.arity
                    || m.flexible
                    || (change.lang == LangId::Typescript && m.arity < change.arity)
                {
                    // 変更元の宣言自体は、追随した実装ではない。
                    if d.name != change.owner || d.extension || d.implementation {
                        return None;
                    }
                } else if change.old == Some(m.arity)
                    && index == start
                    && (change.required || m.overrides || change.lang == LangId::Typescript)
                {
                    stale = Some(m.line);
                }
            }
            if !d.extension {
                if let Some(extra) = self.extensions.get(&d.name) {
                    todo.extend(extra);
                }
            } else if let Ok(base) = self.resolve(&d.name) {
                todo.push(base);
            }
            if d.implementation && change.lang == LangId::Go {
                match self.resolve(&d.name) {
                    Ok(id) => todo.push(id),
                    Err(e) => {
                        uncertain.get_or_insert(e);
                    }
                }
            }
            for base in &d.bases {
                match self.resolve(base) {
                    Ok(id) => todo.push(id),
                    Err(e) => {
                        uncertain.get_or_insert(e);
                    }
                }
            }
        }
        if !change.required && stale.is_none() {
            return None;
        }
        if let Some(reason) = uncertain {
            return Some((reason, first.line));
        }
        if let Some(line) = stale {
            return Some((Reason::StaleSignature, line));
        }
        if first.abstract_type || !change.required {
            return None;
        }
        Some((Reason::Missing, first.line))
    }
}

pub(super) fn check(
    dir: &Path,
    files: &[PathBuf],
    side: DiffNewSide,
    changes: &[Change],
) -> Vec<ImplementationCheck> {
    let mut results = Vec::new();
    if changes.is_empty() {
        return results;
    }
    let new = NewSideSource::open(side, dir);
    let mut indexes: HashMap<_, Index> =
        changes.iter().map(|c| (c.lang, Index::default())).collect();
    for file in files {
        let Some(path) = file.strip_prefix(dir).ok().and_then(Path::to_str) else {
            continue;
        };
        let path = crate::git_support::normalize_workspace_separators(path);
        let utf = Utf8Path::new(&path);
        let Ok(hint) = LangId::from_path(utf) else {
            continue;
        };
        if !(indexes.contains_key(&group(hint))
            || (hint == LangId::C && indexes.contains_key(&LangId::Cpp)))
        {
            continue;
        }
        let Some(bytes) = new.read_checked(dir, &path) else {
            continue;
        };
        let Ok((tree, lang)) = parser::parse_file(utf, &bytes) else {
            continue;
        };
        let Some(index) = indexes.get_mut(&group(lang)) else {
            continue;
        };
        for decl in syntax::read(lang, tree.root_node(), &bytes) {
            index.push(&path, decl);
        }
    }
    for c in changes {
        indexes[&c.lang].find(c, &mut results);
    }
    results.sort_by(|a, b| {
        (
            &a.file,
            &a.owner,
            &a.member,
            &a.path,
            a.line,
            &a.implementor,
        )
            .cmp(&(
                &b.file,
                &b.owner,
                &b.member,
                &b.path,
                b.line,
                &b.implementor,
            ))
    });
    results
}

pub(super) fn attach(checks: &[ImplementationCheck], impact: &mut FileImpact) {
    for check in checks.iter().filter(|c| c.file == impact.path) {
        let broken = matches!(check.reason, Reason::Missing | Reason::StaleSignature);
        let callers = if broken {
            &mut impact.impacted_callers
        } else {
            &mut impact.informational_callers
        };
        callers.push(ImpactedCaller {
            path: check.path.clone(),
            name: check.implementor.clone(),
            line: check.line,
            symbols: vec![check.member.clone()],
            confidence: None,
            removed_symbols: Vec::new(),
            stale_symbols: if broken {
                vec![check.member.clone()]
            } else {
                Vec::new()
            },
        });
    }
}
