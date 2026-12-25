//! 消した宣言の名前が残ったファイルの集約。

use std::collections::HashSet;

use tree_sitter::{Node, Point};

use super::ImpactCollector;
use crate::engine::impact::removed::SourceFile;
use crate::engine::lexical_binding::LexicalBinding;
use crate::engine::refs::RefVisitEvent;
use crate::language::LangId;

impl ImpactCollector<'_> {
    /// 綴りの現れる名前 `present` から、このファイルで読む名前を決める。
    pub(super) fn find_removed_names(&mut self, present: &HashSet<usize>, source: &[u8]) {
        let Some(lang) = self.ref_lang.filter(|_| !self.removals.is_empty()) else {
            return;
        };
        let names = self.changed_names;
        self.removed_names = self.removals.wanted(lang, self.path_str, source, |name| {
            names
                .get(name)
                .is_some_and(|symbol| present.contains(symbol))
        });
        self.removed_uses
            .extend(self.removed_names.without_reading(self.path_str));
    }

    /// 参照の走査で分かる、ローカルの束縛と、節の無い名前の位置を覚える。
    pub(super) fn see_removed_name(&mut self, event: &RefVisitEvent<'_>) {
        if self.removed_names.is_empty() || event.is_def {
            return;
        }
        let name = &self.all_symbol_names[event.sym_ix as usize];
        if !self.removed_names.contains(name) {
            return;
        }
        let at = Point::new(event.line, event.column);
        if event.node.is_none() {
            self.removed_seen.in_text.push((name.clone(), at));
        } else if event.lexical_binding != LexicalBinding::Unknown {
            self.removed_seen.bound.insert(at);
        }
    }

    pub(super) fn collect_removed_uses(&mut self, root: Node<'_>, source: &[u8], lang: LangId) {
        if self.removed_names.is_empty() {
            return;
        }
        let file = SourceFile {
            path: self.path_str,
            lang,
            root,
            source,
        };
        self.removed_uses.extend(self.removals.read(
            &self.removed_names,
            &file,
            &self.removed_seen,
        ));
    }
}
