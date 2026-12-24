//! 依存でつながらない別の package の参照が、変更元の非公開の宣言を名指せないことを確かめる (関数は
//! Issue #833、定数・static・型・trait は Issue #845)。
//!
//! 非公開の宣言は、変更元のファイルをコンパイルするクレートの中でしか名指せない。変更元と参照元がそれぞれ
//! 自分の package でだけコンパイルされ、参照元から変更元へ依存でたどり着けなければ、変更元が外部の子
//! モジュールを持っていても、参照元の名前は変更した宣言に着かない。
//!
//! ここで要るのは、ファイルがどの package でコンパイルされるかだけで、参照元のモジュールの中の名前の解決には
//! 立ち入らない。そこで `include!` は、[`RustPathOwnerProjectProof::unrelocated`] のように元のディレクトリごと
//! 保留せず、取り込み先のファイルだけを数える。

use super::*;
use crate::engine::impact::rust_private_items::{self, PrivateItem};

/// 変更した宣言を名指せない package のファイルのトークンが、名指せるクレートに入り得るか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine::impact) enum ReaderTokens {
    /// 入らない。マクロが何に展開しても、変更した宣言を指さない。
    Stay,
    /// ライブラリが公開するマクロを通して入り得る。
    MayTravel,
}

/// 変更元のファイルで変えた、クレートの外へ公開しない宣言。
#[derive(Clone, Copy)]
pub(in crate::engine::impact) enum PrivateDeclaration<'a> {
    /// 変えた関数の全部。`restricted` は、`pub(crate)` のように変更元のモジュールの外からも名指せるものが
    /// あるか。
    Functions {
        names: &'a HashSet<String>,
        restricted: bool,
    },
    /// 変えた定数・static・型・trait の 1 つ。`updated` は、差分で直したとみなすファイル (root 相対) か。
    Item {
        name: &'a str,
        item: &'a PrivateItem,
        updated: &'a dyn Fn(&Path) -> bool,
    },
}

impl RustPathOwnerProjectProof {
    /// 参照元 `reader` が、変更元 `source` のクレートの外へ公開しない宣言 `declaration` を名指せない別の
    /// package にあれば、そのトークンの行き先。差分の旧新で `mod`・`use`・属性・`include!` の並びが同じこと
    /// ([`Self::private_call_project`]) は、呼び出し側が確かめる。
    pub(in crate::engine::impact) fn separate_packages(
        &self,
        source: &Path,
        declaration: PrivateDeclaration<'_>,
        reader: &Path,
    ) -> Option<ReaderTokens> {
        let owner = self.enclosing_package(source)?;
        let referrer = self.enclosing_package(reader)?;
        let separate = owner != referrer
            // proc-macro のクレートのコードは、使う側のクレートで展開される。
            && self.is_proc_macro_package(referrer) == Some(false)
            && self.package_reaches(referrer, owner) == Some(false)
            && self.macro_free()
            && self.uses_visible(source, declaration, owner)
            && self.compiled_in_place(reader);
        separate.then(|| {
            if self.tokens_stay(owner, referrer, reader) {
                ReaderTokens::Stay
            } else {
                ReaderTokens::MayTravel
            }
        })
    }

    /// `referrer` のファイル `reader` のトークンが、`owner` の宣言を名指せるクレートに入らないか。木の中に
    /// `macro_rules!` と proc-macro が無くても、木の外のマクロは受け取ったトークンで公開のマクロを作れる。それを
    /// 使えるのは `referrer` のライブラリに依存する package だけで、`owner` にもたどり着けるものが無ければ、
    /// `owner` の公開の別名 (`pub use COUNT as count;`) にも着かない。
    fn tokens_stay(&self, owner: &Path, referrer: &Path, reader: &Path) -> bool {
        let no_common_user = || {
            let owner = self.package_identity(owner)?;
            let referrer = self.package_identity(referrer)?;
            Some(self.tree_packages.get()?.iter().all(|package| {
                self.reachable_packages(package).is_some_and(|reached| {
                    !reached.packages.contains(&owner) || !reached.packages.contains(&referrer)
                })
            }))
        };
        self.outside_library(referrer, reader) == Some(true) || no_common_user() == Some(true)
    }

    /// `reader` が、`package` のライブラリのモジュールに入らないか (決められなければ `None`)。置き場を変える
    /// 取り込みは [`Self::compiled_in_place`] で除いてあるので、ライブラリのモジュールは `src` の下にあり、
    /// `src/lib.rs` が名前を書いた `mod` からだけ読まれる。
    fn outside_library(&self, package: &Path, reader: &Path) -> Option<bool> {
        let src = package.join("src");
        let library = src.join("lib.rs");
        let manifest = self.alias_cache.manifest(&self.root, package)?;
        if !library_at_default_root(&manifest) {
            return None;
        }
        if !checked_is_file(&self.root, &library)? {
            return Some(manifest.get("lib").is_none());
        }
        let Ok(module) = reader.strip_prefix(&src) else {
            return Some(true);
        };
        let module = module.components().next()?.as_os_str().to_str()?;
        let module = module.strip_suffix(".rs").unwrap_or(module);
        if reader == library || module.is_empty() || !module.is_ascii() {
            return None;
        }
        // 大文字と小文字を区別しないファイルシステムでは、`mod bin;` が `Bin` を読む。
        let module = module.to_ascii_lowercase();
        let source = read_input_file(&self.root.join(&library))?.to_ascii_lowercase();
        let word = |index: Option<usize>| {
            index
                .and_then(|index| source.get(index))
                .is_some_and(|byte| {
                    byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii()
                })
        };
        Some(
            !memchr::memmem::find_iter(&source, module.as_bytes())
                .any(|start| !word(start.checked_sub(1)) && !word(Some(start + module.len()))),
        )
    }

    /// `file` を含む一番近い package のディレクトリ (root 相対)。入れ子の package では外側の通常の `mod` から
    /// 内側のソースに到達し得るので、外側にも package があれば決めない。
    pub(in crate::engine::impact) fn enclosing_package<'p>(
        &self,
        file: &'p Path,
    ) -> Option<&'p Path> {
        let package = file
            .ancestors()
            .find(|ancestor| self.root.join(ancestor).join("Cargo.toml").is_file())?;
        self.alias_cache
            .manifest(&self.root, package)?
            .get("package")?;
        for ancestor in package.ancestors().skip(1) {
            if self.root.join(ancestor).join("Cargo.toml").exists() {
                let outer = self.alias_cache.manifest(&self.root, ancestor)?;
                if outer.get("package").is_some() || outer.get("project").is_some() {
                    return None;
                }
            }
        }
        Some(package)
    }

    /// 変更元 `source` を読むのが自分の置き場だけで、`owner` の中で宣言 `declaration` を使う所が、どれも使う
    /// ファイルの中身から見えるか。見えない使い方は、直し忘れても低確信度か情報扱いにしか出ない (か、どこにも
    /// 出ない)。別の package の参照まで外すと、壊れる所があるのに未解決が無くなる。見えないのは次の形。
    ///
    /// - 変更元か使う側を `include!` で取り込むモジュールの中の、裸の名前
    /// - 型・trait の名前を `use` にしか書かず、列挙子や trait の項目だけを使うファイル
    fn uses_visible(
        &self,
        source: &Path,
        declaration: PrivateDeclaration<'_>,
        owner: &Path,
    ) -> bool {
        let (item, restricted) = match declaration {
            PrivateDeclaration::Functions { restricted, .. } => (None, restricted),
            PrivateDeclaration::Item { name, item, .. } => (Some(name.to_owned()), item.restricted),
        };
        let key = (source.to_owned(), item);
        if let Some(&found) = self
            .visible_uses
            .lock()
            .expect("visible use cache poisoned")
            .get(&key)
        {
            return found;
        }
        let found = (|| {
            if !self.compiled_in_place(source) {
                return None;
            }
            let inventory = self.included_sources()?;
            let changed = self.root.join(source).canonicalize().ok()?;
            // 名指せるのは変更元のモジュールの部分木か、`pub(crate)` などなら package のどのファイルも。
            let scope = if restricted {
                self.root.join(owner).canonicalize().ok()?
            } else {
                include_inventory::module_directory(&changed)?
            };
            // 別の場所からも読まれるファイルは、部分木に入り得る。
            let can_use =
                |file: &Path| file == changed || file.starts_with(&scope) || self.relocated(file);
            match declaration {
                PrivateDeclaration::Functions { names, .. } => {
                    Some(inventory.is_none_or(|inventory| !inventory.hides_calls(names, can_use)))
                }
                PrivateDeclaration::Item {
                    name,
                    item,
                    updated,
                } => Some(
                    inventory.is_none_or(|inventory| !inventory.hides_item(name, item, can_use))
                        && (item.members.is_empty()
                            || !self.uses_only_members(&changed, &scope, updated, |contents| {
                                rust_private_items::uses_only_members(contents, name, item)
                            })?),
                ),
            }
        })()
        .unwrap_or(false);
        self.visible_uses
            .lock()
            .expect("visible use cache poisoned")
            .insert(key, found);
        found
    }

    /// 宣言を使えるファイル (`scope` の下と、別の場所からも読まれるもの) に、`only_members` を満たすものが
    /// あるか。変更元 `changed` と、差分で直したファイルは除く。
    fn uses_only_members(
        &self,
        changed: &Path,
        scope: &Path,
        updated: &dyn Fn(&Path) -> bool,
        only_members: impl Fn(&[u8]) -> bool,
    ) -> Option<bool> {
        let root = self.root.canonicalize().ok()?;
        let mut pending = self.source_placements.get()?.clone();
        pending.push(scope.to_owned());
        let mut seen = HashSet::new();
        while let Some(path) = pending.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            if path.is_dir() {
                for entry in std::fs::read_dir(&path).ok()? {
                    let path = entry.ok()?.path();
                    if path.is_dir() {
                        if !under_root_git_or_target(path.strip_prefix(&root).ok()?) {
                            pending.push(path);
                        }
                    } else if path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
                    {
                        pending.push(path);
                    }
                }
            } else if path.is_file()
                && path != changed
                && !updated(path.strip_prefix(&root).ok()?)
                && only_members(&read_input_file(&path)?)
            {
                return Some(true);
            }
        }
        Some(false)
    }

    /// `file` を読むのが、自分の package の通常の置き場だけか。`include!` の取り込み先になるファイルは、
    /// 同じ package の中の取り込みでも偽にする。
    pub(super) fn compiled_in_place(&self, file: &Path) -> bool {
        self.included_sources().is_some_and(|inventory| {
            self.root.join(file).canonicalize().is_ok_and(|absolute| {
                !self.relocated(&absolute)
                    && inventory.is_none_or(|inventory| !inventory.targets.contains(&absolute))
            })
        })
    }

    /// 中身ごと確かめた `include!` の一覧 (`include!` が 1 つも無ければ内側が `None`)。配置を決められないか、
    /// 確かめられない取り込みがあれば外側が `None`。
    fn included_sources(&self) -> Option<Option<&IncludeInventory>> {
        self.static_layout(true)?;
        if self.static_layout(false).is_some() {
            return Some(None);
        }
        self.verified_includes().map(Some)
    }

    /// `file` (正規化したパス) を、`#[path]` か別の package の Cargo の target が読むか。
    fn relocated(&self, file: &Path) -> bool {
        self.source_placements
            .get()
            .is_none_or(|placements| placements.iter().any(|path| file.starts_with(path)))
    }

    /// `directory` (root 相対) で動く Cargo が読む設定が、依存の取得元を変えないか。index の写しでは、
    /// 一時ディレクトリの祖先ではなく、写しの中の設定と元の checkout の祖先・`$CARGO_HOME` から決める。
    pub(super) fn keeps_dependency_sources(&self, directory: &Path) -> bool {
        if crate::git_support::is_inside_index_snapshot(&self.root) {
            return self.layout_cargo_settings_known();
        }
        self.cargo_configs
            .keeps_dependency_sources(&self.root.join(directory))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: &str = "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    const TALLY: &str = "[package]\nname = \"tally\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";

    /// 依存の無い 2 つの package に `extra` を足すか置き換えた木で、`reader` が `source` の非公開の `count` を
    /// 名指せない別の package にあるか。
    fn separate(extra: &[(&str, &str)], source: &str, reader: &str) -> bool {
        separation(extra, source, false, reader).is_some()
    }

    /// [`separate`] の、`reader` のトークンの行き先。`restricted` は `count` が `pub(crate)` か。
    fn separation(
        extra: &[(&str, &str)],
        source: &str,
        restricted: bool,
        reader: &str,
    ) -> Option<ReaderTokens> {
        let (_directory, project) = workspace(extra);
        project.separate_packages(
            Path::new(source),
            PrivateDeclaration::Functions {
                names: &HashSet::from(["count".to_owned()]),
                restricted,
            },
            Path::new(reader),
        )
    }

    /// 依存の無い 2 つの package (`shop` と `tally`) に `extra` を足すか置き換えた木。
    fn workspace(extra: &[(&str, &str)]) -> (tempfile::TempDir, RustPathOwnerProjectProof) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"shop\", \"tally\"]\nresolver = \"3\"\n",
            ),
            ("shop/Cargo.toml", SHOP),
            ("tally/Cargo.toml", TALLY),
            (
                "shop/src/main.rs",
                "mod prices;\nmod stock;\nfn main() {}\n",
            ),
            ("shop/src/prices.rs", "include!(\"prices_table.rs\");\n"),
            (
                "shop/src/prices_table.rs",
                "const PRICES: [u32; 1] = [120];\n",
            ),
            ("shop/src/stock.rs", "mod detail;\nfn count(_: u8) {}\n"),
            (
                "shop/src/stock/detail.rs",
                "pub fn size() { super::count(1); }\n",
            ),
            ("tally/src/main.rs", "fn main() {}\n"),
        ];
        for (path, content) in files.iter().chain(extra) {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let project = RustPathOwnerProjectProof::new(&root, true, true, true, &[], "");
        (directory, project)
    }

    /// 列挙子や trait の項目だけを使うファイルが、宣言を使える範囲にあれば決めない。範囲はモジュールの部分木で、
    /// `pub(crate)` なら package の全体。差分で直したファイルは数えない。取り込んだ中身の名前も同じ範囲で見る。
    #[test]
    fn items_with_hidden_uses_are_not_separate_packages() {
        let detail = "shop/src/stock/detail.rs";
        let prices = "shop/src/prices.rs";
        let named = "pub fn size() { super::rank(super::Kind::Small); }\n";
        let variants = "use super::Kind::*;\npub fn size() { super::rank(Small); }\n";
        let method = "use super::Shape as _;\npub fn size() { super::line().area(); }\n";
        let sibling = "use crate::stock::Kind::*;\npub fn size() { crate::stock::rank(Small); }\n";
        // どの形も、列挙型 `Kind` か trait `Shape` の片方だけを使う。
        for (name, visibility, files, updated, expected) in [
            ("named", "", vec![(detail, named)], "", true),
            ("variants", "", vec![(detail, variants)], "", false),
            ("methods", "", vec![(detail, method)], "", false),
            ("updated", "", vec![(detail, variants)], detail, true),
            ("outside the subtree", "", vec![(prices, sibling)], "", true),
            (
                "crate-visible",
                "pub(crate) ",
                vec![(prices, sibling)],
                "",
                false,
            ),
            (
                "included type",
                "",
                vec![
                    (detail, "include!(\"uses.rs\");\n"),
                    ("shop/src/stock/uses.rs", "fn size(_: Kind) {}\n"),
                ],
                "",
                false,
            ),
            (
                "included variant",
                "",
                vec![
                    (detail, "include!(\"uses.rs\");\n"),
                    ("shop/src/stock/uses.rs", "fn size() { rank(Small); }\n"),
                ],
                "",
                false,
            ),
            (
                "included table",
                "",
                vec![
                    (detail, "include!(\"uses.rs\");\n"),
                    ("shop/src/stock/uses.rs", "const SIZES: [u8; 1] = [1];\n"),
                ],
                "",
                true,
            ),
        ] {
            let stock = format!(
                "mod detail;\n{visibility}enum Kind {{ Small }}\n{visibility}trait Shape {{ fn area(&self); }}\n"
            );
            let mut extra = vec![("shop/src/stock.rs", stock.as_str()), (detail, "")];
            extra.extend(files);
            let (_directory, project) = workspace(&extra);
            let items = rust_private_items::items(&stock);
            let separate = |declared: &str| {
                project
                    .separate_packages(
                        Path::new("shop/src/stock.rs"),
                        PrivateDeclaration::Item {
                            name: declared,
                            item: &items[declared],
                            updated: &|file| file == Path::new(updated),
                        },
                        Path::new("tally/src/main.rs"),
                    )
                    .is_some()
            };
            // 見えない使い方のある宣言だけを決めない。
            let (used, other) = if name == "methods" {
                ("Shape", "Kind")
            } else {
                ("Kind", "Shape")
            };
            assert_eq!(separate(used), expected, "{name}");
            assert!(separate(other), "{name}");
        }
    }

    /// `include!` は取り込み先のファイルだけを別の置き場に数える。変更元・参照元が自分の package の中の
    /// どこにあっても (crate root・`src/bin`・自分の package を指す target) 判定は変わらない。
    #[test]
    fn verified_includes_do_not_join_separate_packages() {
        let stock = "shop/src/stock.rs";
        let reader = "tally/src/main.rs";
        let target = format!("{SHOP}\n[[bin]]\nname = \"shop\"\npath = \"src/main.rs\"\n");
        for (name, extra, source, reader) in [
            ("base", vec![], stock, reader),
            (
                "nested tables",
                vec![
                    ("shop/src/prices.rs", "include!(\"table.in\");\n"),
                    ("shop/src/table.in", "include!(\"prices_table.rs\");\n"),
                ],
                stock,
                reader,
            ),
            (
                "crate root",
                vec![(
                    "shop/src/main.rs",
                    "mod prices;\nmod stock;\nfn count(_: u8) {}\nfn main() {}\n",
                )],
                "shop/src/main.rs",
                reader,
            ),
            (
                "own target",
                vec![("shop/Cargo.toml", target.as_str())],
                stock,
                reader,
            ),
            (
                "binary",
                vec![("tally/src/bin/tool.rs", "fn main() {}\n")],
                stock,
                "tally/src/bin/tool.rs",
            ),
            (
                "beside an including reader",
                vec![
                    ("tally/src/main.rs", "mod rows;\nfn main() {}\n"),
                    ("tally/src/rows.rs", "include!(\"rows_table.rs\");\n"),
                    ("tally/src/rows_table.rs", "const ROWS: u8 = 1;\n"),
                ],
                stock,
                reader,
            ),
        ] {
            assert!(separate(&extra, source, reader), "{name}");
        }
    }

    /// `pub(crate)` の関数は、変更元のモジュールの外で取り込んだ中身からも裸の名前で呼べる。
    #[test]
    fn restricted_functions_check_includes_in_the_whole_package() {
        let table = vec![];
        let calls = vec![
            (
                "shop/src/prices.rs",
                "use crate::stock::count;\ninclude!(\"prices_table.rs\");\n",
            ),
            ("shop/src/prices_table.rs", "fn call() { count(1); }\n"),
        ];
        for (extra, restricted, expected) in [
            (&table, false, true),
            (&table, true, true),
            (&calls, false, true),
            (&calls, true, false),
        ] {
            assert_eq!(
                separation(extra, "shop/src/stock.rs", restricted, "tally/src/main.rs").is_some(),
                expected,
                "{extra:?} {restricted}"
            );
        }
    }

    /// 参照元のトークンが変更した関数を名指せるクレートに入り得るのは、ライブラリのモジュールのトークンで、
    /// 変更元かそれに依存する package が、そのライブラリにも依存し得るとき。
    #[test]
    fn library_tokens_may_travel_through_dependents() {
        use ReaderTokens::{MayTravel, Stay};
        let members = "[workspace]\nmembers = [\"shop\", \"tally\", \"third\"]\nresolver = \"3\"\n";
        let third = |dependencies: &str| {
            format!(
                "[package]\nname = \"third\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{dependencies}"
            )
        };
        let shop = |dependencies: &str| format!("{SHOP}\n{dependencies}");
        let on_shop = "shop = { path = \"../shop\" }\n";
        let on_tally = "tally = { path = \"../tally\" }\n";
        let both = format!("{on_shop}{on_tally}");
        let library = "tally/src/lib.rs";
        for (name, owner, user, reader, expected) in [
            ("no dependents", shop(""), third(""), library, Stay),
            (
                "the owner",
                shop(&format!("[dependencies]\n{on_tally}")),
                third(""),
                library,
                MayTravel,
            ),
            (
                "tests of the owner",
                shop(&format!("[dev-dependencies]\n{on_tally}")),
                third(""),
                library,
                MayTravel,
            ),
            (
                "the owner through another package",
                shop("[dependencies]\nthird = { path = \"../third\" }\n"),
                third(on_tally),
                library,
                MayTravel,
            ),
            // 変更元の公開の別名は、両方に依存する package が名指せる。
            ("a user of both", shop(""), third(&both), library, MayTravel),
            (
                "a user of the reader",
                shop(""),
                third(on_tally),
                library,
                Stay,
            ),
            (
                "a user of the owner",
                shop(""),
                third(on_shop),
                library,
                Stay,
            ),
            // git の依存は、その先の manifest が木へ戻り得るので決めない。
            (
                "unknown dependencies",
                shop("[dependencies]\nhelper = { git = \"https://example.com/helper\" }\n"),
                third(""),
                library,
                MayTravel,
            ),
        ] {
            let extra = [
                ("Cargo.toml", members),
                ("third/Cargo.toml", user.as_str()),
                ("third/src/lib.rs", ""),
                ("tally/src/lib.rs", ""),
                ("shop/Cargo.toml", owner.as_str()),
            ];
            assert_eq!(
                separation(&extra, "shop/src/stock.rs", false, reader),
                Some(expected),
                "{name}"
            );
        }
        // ライブラリのモジュールに入らないファイルのトークンは、依存されていても外へ出ない。
        let owner = shop(&format!("[dependencies]\n{on_tally}"));
        let named = format!("{TALLY}\n[lib]\nname = \"tally_core\"\npath = \"src/lib.rs\"\n");
        let moved = format!("{TALLY}\n[lib]\npath = \"core/lib.rs\"\n");
        for (manifest, library, reader, expected) in [
            (TALLY, None, "tally/src/main.rs", Stay),
            (TALLY, Some("mod rows;\n"), "tally/src/main.rs", Stay),
            (TALLY, Some("mod rows;\n"), "tally/src/bin/tool.rs", Stay),
            (TALLY, Some("mod rows;\n"), "tally/src/cli/args.rs", Stay),
            (TALLY, Some("mod rows;\n"), "tally/examples/demo.rs", Stay),
            (
                named.as_str(),
                Some("mod rows;\n"),
                "tally/src/main.rs",
                Stay,
            ),
            (TALLY, Some("mod cabin;\n"), "tally/src/bin/tool.rs", Stay),
            (TALLY, Some("mod rows;\n"), "tally/src/rows.rs", MayTravel),
            (
                TALLY,
                Some("mod rows;\n"),
                "tally/src/rows/inner.rs",
                MayTravel,
            ),
            (
                TALLY,
                Some("helper::cfg_if! { if #[cfg(all())] { mod bin; } }\n"),
                "tally/src/bin/tool.rs",
                MayTravel,
            ),
            (moved.as_str(), None, "tally/src/main.rs", MayTravel),
        ] {
            let mut extra = vec![
                ("shop/Cargo.toml", owner.as_str()),
                ("tally/Cargo.toml", manifest),
                ("tally/core/lib.rs", ""),
                (reader, "\n"),
            ];
            extra.extend(library.map(|source| ("tally/src/lib.rs", source)));
            assert_eq!(
                separation(&extra, "shop/src/stock.rs", false, reader),
                Some(expected),
                "{manifest} {library:?} {reader}"
            );
        }
    }

    /// 同じ package、依存、別の package のファイルを読む構成、中身の分からない取り込み、木の中のマクロの定義は
    /// 決めない。
    #[test]
    fn shared_or_unknown_sources_are_not_separate_packages() {
        let stock = "shop/src/stock.rs";
        let main = "tally/src/main.rs";
        let depends = format!("{TALLY}\n[dependencies]\nshop = {{ path = \"../shop\" }}\n");
        let macros = format!("{TALLY}\n[lib]\nproc-macro = true\n");
        let foreign =
            format!("{SHOP}\n[[bin]]\nname = \"tool\"\npath = \"../tally/tools/tool.rs\"\n");
        let mounted = "#[path = \"../../tally/src/part.rs\"]\nmod part;\nmod prices;\nmod stock;\nfn main() {}\n";
        for (name, extra, reader) in [
            ("same package", vec![], "shop/src/prices.rs"),
            (
                "dependency",
                vec![("tally/Cargo.toml", depends.as_str())],
                main,
            ),
            (
                "proc-macro",
                vec![
                    ("tally/Cargo.toml", macros.as_str()),
                    ("tally/src/lib.rs", ""),
                ],
                "tally/src/lib.rs",
            ),
            (
                "included reader",
                vec![(
                    "shop/src/prices.rs",
                    "include!(\"../../tally/src/main.rs\");\n",
                )],
                main,
            ),
            (
                "included source",
                vec![
                    ("shop/src/stock.rs", "fn count(_: u8) {}\n"),
                    ("shop/src/prices.rs", "include!(\"stock.rs\");\n"),
                ],
                main,
            ),
            (
                "child of a mounted file",
                vec![
                    ("shop/src/main.rs", mounted),
                    ("tally/src/part.rs", "mod inner;\n"),
                    ("tally/src/inner.rs", ""),
                ],
                "tally/src/inner.rs",
            ),
            (
                "target of another package",
                vec![
                    ("shop/Cargo.toml", foreign.as_str()),
                    ("tally/tools/tool.rs", "fn main() {}\n"),
                ],
                "tally/tools/tool.rs",
            ),
            (
                "generated include",
                vec![(
                    "shop/src/prices.rs",
                    "include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\"));\n",
                )],
                main,
            ),
            (
                "macro definition",
                vec![("shop/src/prices.rs", "macro_rules! noop { () => {}; }\n")],
                main,
            ),
            (
                "calls behind an include",
                vec![
                    ("shop/src/stock/detail.rs", "include!(\"calls.rs\");\n"),
                    ("shop/src/stock/calls.rs", "fn call() { count(1); }\n"),
                ],
                main,
            ),
            (
                "nested package",
                vec![
                    ("tally/inner/Cargo.toml", SHOP),
                    ("tally/inner/src/lib.rs", ""),
                ],
                "tally/inner/src/lib.rs",
            ),
        ] {
            assert!(!separate(&extra, stock, reader), "{name}");
        }
    }
}
