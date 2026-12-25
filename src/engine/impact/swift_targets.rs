//! SwiftPM のターゲット。ファイルの置き場所から、2 つのファイルが別のモジュールになるかを決める。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use super::NewSideSource;
use super::removed::{Relation, directory};

/// ターゲットのフォルダ (`Sources/Shop`)。
pub(super) fn target(path: &str) -> Option<&str> {
    let mut start = 0;
    let mut found = None;
    let mut pieces = path.split('/').peekable();
    while let Some(piece) = pieces.next() {
        let end = start + piece.len();
        if matches!(piece, "Sources" | "Tests")
            && let Some(name) = pieces.peek()
        {
            let target = end + 1 + name.len();
            found = (target < path.len()).then(|| &path[..target]);
        }
        start = end + 1;
    }
    found
}

/// 2 つのファイルが、同じモジュールになると言えるか。同じフォルダのファイルは、1 つのターゲットに入る。
pub(super) fn share_a_target(a: &str, b: &str) -> bool {
    directory(a) == directory(b) || target(a).is_some() && target(a) == target(b)
}

/// 2 つのファイルのモジュールの関係。`keeps_folders` は、`Package.swift` のパスから、ターゲットを決まった
/// 置き場所に置くパッケージかを答える。
fn relation(a: &str, b: &str, keeps_folders: impl Fn(&str) -> bool) -> Relation {
    if share_a_target(a, b) {
        return Relation::Same;
    }
    match (target(a), target(b)) {
        (Some(a), Some(b)) if keeps_folders(&manifest(a)) && keeps_folders(&manifest(b)) => {
            Relation::Separate
        }
        _ => Relation::Unknown,
    }
}

/// `target` のフォルダを持つパッケージの `Package.swift`。
fn manifest(target: &str) -> String {
    let root = directory(directory(target));
    if root.is_empty() {
        "Package.swift".to_owned()
    } else {
        format!("{root}/Package.swift")
    }
}

/// ターゲットの分かれ方。`Package.swift` を、要る分だけ読む。
pub(super) struct Targets<'a> {
    dir: &'a Path,
    new_side: &'a NewSideSource,
    known: RefCell<HashMap<String, bool>>,
}

impl<'a> Targets<'a> {
    pub(super) fn new(dir: &'a Path, new_side: &'a NewSideSource) -> Self {
        Self {
            dir,
            new_side,
            known: RefCell::default(),
        }
    }

    pub(super) fn relation(&self, a: &str, b: &str) -> Relation {
        relation(a, b, |manifest| self.keeps_folders(manifest))
    }

    /// `paths` のファイルのパッケージを読み終え、スレッドの間で共有できる形にする。
    pub(super) fn read_all(self, paths: impl Iterator<Item = String>) -> ReadTargets {
        for path in paths {
            if let Some(target) = target(&path) {
                self.keeps_folders(&manifest(target));
            }
        }
        ReadTargets(self.known.into_inner())
    }

    fn keeps_folders(&self, manifest: &str) -> bool {
        if let Some(known) = self.known.borrow().get(manifest) {
            return *known;
        }
        let source = self.new_side.read_checked(self.dir, manifest);
        let keeps = source.is_some_and(|source| keeps_target_folders(&source));
        self.known.borrow_mut().insert(manifest.to_owned(), keeps);
        keeps
    }
}

/// `Package.swift` を読み終えた [`Targets`]。
#[derive(Default)]
pub(super) struct ReadTargets(HashMap<String, bool>);

impl ReadTargets {
    pub(super) fn relation(&self, a: &str, b: &str) -> Relation {
        relation(a, b, |manifest| self.0.get(manifest) == Some(&true))
    }
}

/// `Package.swift` が、ターゲットの置き場所を `path:` で変えていないか。`.package(path: "../Core")` は、別の
/// パッケージの場所を書いたもの。
fn keeps_target_folders(manifest: &[u8]) -> bool {
    memchr::memmem::find_iter(manifest, b"path:").all(|at| {
        let mut closed = 0;
        for (index, byte) in manifest[..at].iter().enumerate().rev() {
            match byte {
                b')' => closed += 1,
                b'(' if closed > 0 => closed -= 1,
                b'(' => {
                    let call = manifest[..index].trim_ascii_end();
                    return call.ends_with(b".package") || call.ends_with(b".binaryTarget");
                }
                _ => {}
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_of_targets_move_the_folders() {
        for (manifest, expected) in [
            (
                r#"Package(name: "Shop", targets: [.target(name: "Rates")])"#,
                true,
            ),
            (
                r#"Package(dependencies: [.package(path: "../Core"), .package(name: "Kit", path: "../Kit")], targets: [.target(name: "Rates", dependencies: [.product(name: "Core", package: "Core")])])"#,
                true,
            ),
            (
                r#"Package(targets: [.binaryTarget(name: "Lib", path: "Lib.zip")])"#,
                true,
            ),
            (
                r#"Package(targets: [.target(name: "Rates", path: "Rates")])"#,
                false,
            ),
            (
                r#"Package(targets: [.target(name: "Rates", dependencies: [.product(name: "Core", package: "Core")], path: "Rates")])"#,
                false,
            ),
            (r#"let path: String = "Rates""#, false),
        ] {
            assert_eq!(
                keeps_target_folders(manifest.as_bytes()),
                expected,
                "{manifest}"
            );
        }
    }
}
