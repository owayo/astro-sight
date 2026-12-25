//! Go: 別のパッケージの同じ名前の関数と、同じ名前のメソッド。
//!
//! 別のパッケージの関数は、import した名前で修飾して呼ぶ。修飾が変えたパッケージの import を指さなければ、変えた
//! 関数の呼び出しではない。

use std::path::Path;
use std::rc::Rc;

use tree_sitter::Point;

use super::other_types::{OtherTypes, is_foreign, members_of, site};
use super::{ApiClosureCaches, parsed_ref_file_shared};
use crate::engine::go_scope::{GoFile, GoName, import_path, package_name};
use crate::models::reference::{RefKind, SymbolReference};

/// 変えたか消した、型に属さない関数。
pub(super) struct GoFunction<'a> {
    dir: &'a str,
    name: &'a str,
    directory: &'a str,
    package: Option<String>,
    import_path: Option<String>,
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn go_file(dir: &str, path: &str, name: &str, caches: &mut ApiClosureCaches) -> Option<Rc<GoFile>> {
    let key = (path.to_owned(), name.to_owned());
    if let Some(known) = caches.go_files.get(&key) {
        return known.clone();
    }
    let file = parsed_ref_file_shared(dir, path, caches).map(|file| {
        Rc::new(GoFile::read(file.tree.root_node(), &file.source, |other| {
            other == name
        }))
    });
    caches.go_files.insert(key, file.clone());
    file
}

impl<'a> GoFunction<'a> {
    /// `path` のファイルに宣言した関数 `name`。
    pub(super) fn new(
        dir: &'a str,
        path: &'a str,
        name: &'a str,
        caches: &mut ApiClosureCaches,
    ) -> Self {
        let directory = directory(path);
        let package = parsed_ref_file_shared(dir, path, caches)
            .and_then(|file| package_name(file.tree.root_node(), &file.source));
        Self {
            dir,
            name,
            directory,
            package,
            import_path: import_path(Path::new(dir), directory),
        }
    }

    /// `reference` が、この関数を指さないと言えるか。
    pub(super) fn excludes(
        &self,
        reference: &SymbolReference,
        caches: &mut ApiClosureCaches,
    ) -> bool {
        if is_foreign(self.dir, reference, crate::language::LangId::Go, caches) {
            return true;
        }
        let is_near = directory(&reference.path).eq_ignore_ascii_case(self.directory);
        if reference.kind == Some(RefKind::Definition) && !is_near {
            return true;
        }
        let Some(file) = go_file(self.dir, &reference.path, self.name, caches) else {
            return false;
        };
        let at = Point::new(reference.line, reference.column);
        let is_inside = is_near && file.package == self.package;
        let path = self.import_path.as_deref();
        match file.name_at(at) {
            Some(GoName::InterfaceMethod | GoName::Key | GoName::Unrelated) => true,
            Some(GoName::Bare) => !is_near && !file.has_dot_import(path),
            // 自分のパッケージの関数は、修飾して呼べない。
            Some(GoName::Selected) if is_inside => true,
            Some(GoName::Selected) => {
                path.is_some_and(|path| !file.selects_from(at, path, self.package.as_deref()))
            }
            None => false,
        }
    }

    /// `references` のうち、この関数を指さないものと、変えた後の宣言 `target` に引数の合わない呼び出し。
    ///
    /// 同じ名前の宣言のどれかが、この関数と同じパッケージの関数かもしれなければ `None`。
    pub(super) fn resolve<'r>(
        &self,
        target: &SymbolReference,
        references: impl Iterator<Item = &'r SymbolReference>,
        caches: &mut ApiClosureCaches,
    ) -> Option<OtherTypes> {
        let changed = members_of(self.dir, &target.path, self.name, caches);
        let changed = changed.and_then(|members| {
            let at = Point::new(target.line, target.column);
            members.declared.get(&at).cloned()
        });
        let mut found = OtherTypes::default();
        for reference in references {
            if self.excludes(reference, caches) {
                found.calls.insert(site(reference));
                continue;
            }
            if reference.kind == Some(RefKind::Definition) {
                return None;
            }
            let at = Point::new(reference.line, reference.column);
            let members = members_of(self.dir, &reference.path, self.name, caches);
            let called = members.as_ref().and_then(|members| members.called.get(&at));
            let is_rejected = changed
                .as_ref()
                .zip(called)
                .is_some_and(|(changed, called)| changed.rejects(called));
            if is_rejected {
                found.rejected.insert(site(reference));
            }
        }
        Some(found)
    }
}
