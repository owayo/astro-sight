//! index とコミットの raw tree を、解析用の一時ディレクトリへ展開する。

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::Result;

use crate::error::{AstroError, ErrorCode};
use crate::git_support::{INDEX_SNAPSHOT_MARKER, git_command_for_dir, isolated_git_command};
use crate::models::truncation::TruncationInfo;

/// 書き出す通常ファイルの件数と合計バイト数の上限。超えたら作らずに縮退する
/// (`PreparedSnapshot::OverBudget`)。tree の通常ファイルを全部書くので、全件で数える。
const MAX_FILES: usize = 50_000;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// 並列 checkout の worker 数の上限。高負荷時にコア数まで増やしても速くならなかった
/// (1 万ファイルで workers=8 と自動がともに 3.6 秒、逐次は 6.7 秒)。
const MAX_CHECKOUT_WORKERS: usize = 8;

/// checkout で作業ツリー用の変換を止め、raw blob と同じバイト列を書かせる属性。
/// `$GIT_DIR/info/attributes` は最優先なので、tree 内の `.gitattributes` やマクロ属性より強い。
/// `working-tree-encoding` は true / false を受け付けない (git が die する) ため `!` で未指定に戻す。
const RAW_CHECKOUT_ATTRIBUTES: &str = "* -text -eol -crlf -filter -ident !working-tree-encoding\n";

fn failure(message: impl Into<String>) -> anyhow::Error {
    AstroError::new(ErrorCode::InvalidRequest, message).into()
}

fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut child = git_command_for_dir(dir)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| failure("Cannot read the staged snapshot command"))?;
    let bytes = crate::commands::common::read_bytes_limited_and_drain(
        stdout,
        64 * 1024 * 1024,
        "staged snapshot metadata",
    );
    if !child.wait()?.success() {
        return Err(failure("Cannot obtain the staged analysis snapshot"));
    }
    bytes
}

fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(dir, args)?)?
        .trim_end_matches('\n')
        .to_owned())
}

fn safe_path(path: &str) -> bool {
    crate::engine::impact::is_safe_diff_path(path)
        && path
            .split('/')
            .all(|part| !part.eq_ignore_ascii_case(".git"))
}

/// tree のパス (生バイト列) を一時ディレクトリ内の相対パスへ変換する。
///
/// 解析対象かどうかで絞らない。非 UTF-8 のパスも Unix では生バイト列のまま書き出し、
/// 作業ツリーと同じ状態にする (扱えるかは解析側が決める)。`..`・`.git`・絶対パスは
/// 書き出し先を一時ディレクトリの外へ出し得るので拒否する。
fn tree_path(raw: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(raw))
    };
    // Windows などは非 UTF-8 のパスを表現できない。黙って省かず失敗させる。
    #[cfg(not(unix))]
    let path = PathBuf::from(
        std::str::from_utf8(raw).map_err(|_| failure("Non-UTF-8 staged source path"))?,
    );
    let normal = path.components().all(|component| {
        matches!(component, Component::Normal(part) if !part.eq_ignore_ascii_case(".git"))
    });
    if raw.is_empty() || !normal || !path.to_str().is_none_or(safe_path) {
        return Err(failure("Unsafe staged snapshot path"));
    }
    Ok(path)
}

/// checkout-index の stdin へ渡す生バイト列。
#[cfg(unix)]
fn tree_path_bytes(path: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes()
}

#[cfg(not(unix))]
fn tree_path_bytes(path: &Path) -> &[u8] {
    // `tree_path` は UTF-8 のパスしか作らない。
    path.to_str().unwrap_or_default().as_bytes()
}

/// `ls-tree -r -l -z` から読んだ書き出し対象。
#[derive(Default)]
struct TreeManifest {
    /// 通常ファイル (100644 / 100755)。
    files: Vec<(PathBuf, u64)>,
    /// サブモジュールは親 index にコードを持たないため、空ディレクトリだけを作る。
    gitlinks: Vec<PathBuf>,
    symlinks: Vec<PathBuf>,
    total_bytes: u64,
}

fn read_manifest(listing: &[u8]) -> Result<TreeManifest> {
    let mut manifest = TreeManifest::default();
    for raw in listing.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
        let tab = raw
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| failure("Invalid staged tree entry"))?;
        let metadata = std::str::from_utf8(&raw[..tab])
            .map_err(|_| failure("Invalid staged tree metadata"))?;
        let path = tree_path(&raw[tab + 1..])?;
        let fields: Vec<_> = metadata.split_whitespace().collect();
        let [mode, kind, _oid, size] = fields.as_slice() else {
            return Err(failure("Invalid staged tree metadata"));
        };
        match (*mode, *kind) {
            ("160000", "commit") => manifest.gitlinks.push(path),
            // 共通 walker はリンクを辿らない。外部・dangling を含め展開しない。
            ("120000", "blob") => manifest.symlinks.push(path),
            ("100644" | "100755", "blob") => {
                let size: u64 = size.parse()?;
                manifest.total_bytes = manifest
                    .total_bytes
                    .checked_add(size)
                    .ok_or_else(|| failure("Staged snapshot size overflow"))?;
                manifest.files.push((path, size));
            }
            _ => return Err(failure("Unsupported staged tree entry")),
        }
    }
    Ok(manifest)
}

/// symlink の先を、同じ tree の中で要素を 1 つずつ辿って分類する。`..` を先に畳まない (途中の
/// 要素が symlink なら、実際に開くのは別の場所)。途中に symlink・gitlink・ファイルがある、tree の外へ
/// 出る、tree に無い、読めない名前なら不明。
fn classify_link(
    link: &str,
    target: &[u8],
    files: &BTreeSet<String>,
    directories: &BTreeSet<String>,
    links: &BTreeSet<String>,
) -> crate::git_support::LinkTarget {
    use crate::git_support::LinkTarget;
    let Ok(target) = std::str::from_utf8(target) else {
        return LinkTarget::Unknown;
    };
    if target.is_empty() || target.starts_with('/') || target.contains(['\\', ':', '\0']) {
        return LinkTarget::Unknown;
    }
    let mut current: Vec<&str> = link.split('/').collect();
    current.pop();
    let mut at_file = false;
    for part in target.split('/') {
        if at_file {
            // ファイルの下の要素 (`file/..`・`file/x`・`file/`) は開けない。
            return LinkTarget::Unknown;
        }
        match part {
            "" | "." => {}
            ".." => {
                if current.pop().is_none() {
                    return LinkTarget::Unknown;
                }
            }
            name => {
                current.push(name);
                let path = current.join("/");
                if links.contains(&path) {
                    return LinkTarget::Unknown;
                }
                if files.contains(&path) {
                    at_file = true;
                } else if !directories.contains(&path) {
                    return LinkTarget::Unknown;
                }
            }
        }
    }
    if at_file {
        LinkTarget::RegularFile
    } else {
        LinkTarget::Directory
    }
}

/// 書き出さなかった symlink と gitlink の記録 (Issue #376)。symlink の先は tree の blob から読む。
/// UTF-8 でない名前があれば、分類も記録も確かめられないので `complete` を偽にする。
fn omission_record(
    root: &Path,
    tree: &str,
    manifest: &TreeManifest,
) -> crate::git_support::OmissionRecord {
    use crate::git_support::{
        LinkTarget, OmissionRecord, OmittedEntry, SNAPSHOT_OMISSIONS_VERSION,
    };
    let mut complete = true;
    let mut names = |paths: &mut dyn Iterator<Item = &PathBuf>| -> BTreeSet<String> {
        paths
            .filter_map(|path| {
                let name = path.to_str().map(str::to_owned);
                complete &= name.is_some();
                name
            })
            .collect()
    };
    let symlinks = names(&mut manifest.symlinks.iter());
    let gitlinks = names(&mut manifest.gitlinks.iter());
    let mut entries = Vec::new();
    if !symlinks.is_empty() {
        // symlink の先の分類にだけ、tree の全ての名前が要る。
        let files = names(&mut manifest.files.iter().map(|(path, _)| path));
        // tree のディレクトリは、その下に要素があるものだけ。gitlink の中は辿れない。
        let mut directories = BTreeSet::new();
        for path in files.iter().chain(&symlinks).chain(&gitlinks) {
            let mut parts: Vec<&str> = path.split('/').collect();
            parts.pop();
            while !parts.is_empty() {
                directories.insert(parts.join("/"));
                parts.pop();
            }
        }
        let links: BTreeSet<String> = symlinks.union(&gitlinks).cloned().collect();
        let blobs = root
            .to_str()
            .map(|root| crate::commands::git_input::GitBlobBatch::new(root, tree));
        complete &= blobs.is_some();
        for link in &symlinks {
            let target = blobs
                .as_ref()
                .and_then(|blobs| blobs.read_limited(link, 4096))
                .map_or(LinkTarget::Unknown, |target| {
                    classify_link(link, &target, &files, &directories, &links)
                });
            entries.push(OmittedEntry::symlink(link.clone(), target));
        }
    }
    entries.extend(gitlinks.iter().cloned().map(OmittedEntry::gitlink));
    OmissionRecord {
        version: SNAPSHOT_OMISSIONS_VERSION,
        tree: tree.to_owned(),
        complete,
        entries,
    }
}

/// [`omission_record`] を snapshot の `.git` の下に書く。書けなければ記録が無いままで、読む側は
/// snapshot を実際の checkout と同じとはみなさない。
fn write_omission_record(root: &Path, tree: &str, manifest: &TreeManifest) {
    let record = omission_record(root, tree, manifest);
    if let Ok(bytes) = serde_json::to_vec(&record) {
        let _ = fs::write(
            root.join(".git")
                .join(crate::git_support::SNAPSHOT_OMISSIONS),
            bytes,
        );
    }
}

/// 親ディレクトリと gitlink の空ディレクトリを、浅い順に 1 つずつ作る。symlink は書き出さないが、
/// その親のディレクトリは作り、実際の checkout と同じディレクトリが見えるようにする。
///
/// 同じ論理パスは 1 度しか作らないので、既にあれば別の論理パスが FS 上で同じ実体になった
/// (大文字小文字や Unicode 正規化の別名) ことになる。同じディレクトリへ黙って混ぜると、
/// 解析が見るパスと diff のパスが食い違うため失敗させる。ファイル同士やファイルと
/// ディレクトリの衝突は、上書きしない checkout-index が非 0 で終わることで検出する。
fn create_directories(root: &Path, manifest: &TreeManifest) -> Result<()> {
    let mut directories = BTreeSet::new();
    let parents = manifest
        .files
        .iter()
        .map(|(path, _)| path)
        .chain(&manifest.symlinks)
        .filter_map(|path| path.parent());
    for directory in parents.chain(manifest.gitlinks.iter().map(PathBuf::as_path)) {
        for ancestor in directory.ancestors() {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            directories.insert((ancestor.components().count(), ancestor.to_path_buf()));
        }
    }
    for (_, directory) in directories {
        match fs::create_dir(root.join(&directory)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(failure("Staged directory paths collide on this filesystem"));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// 通常ファイルを `git checkout-index` で書き出す。
///
/// 1 ファイルずつ `cat-file` に `<tree>:<path>` を問い合わせて書く旧実装は、パス解決と
/// 往復の待ちで 1 万ファイルに 30 秒以上かかっていた。checkout-index は並列に書けるうえ、
/// 上書きしないので衝突も検出できる。変換は `RAW_CHECKOUT_ATTRIBUTES` と `-c` で止める。
fn checkout_files(root: &Path, files: &[(PathBuf, u64)]) -> Result<()> {
    let git_dir = root.join(".git");
    fs::create_dir_all(git_dir.join("info"))?;
    fs::write(
        git_dir.join("info").join("attributes"),
        RAW_CHECKOUT_ATTRIBUTES,
    )?;
    // パス一覧はファイル経由で stdin に渡す (パイプへの書き込みと子の終了待ちで詰まらせない)。
    let list = git_dir.join("astro-sight-checkout-paths");
    let mut writer = std::io::BufWriter::new(fs::File::create(&list)?);
    for (path, _) in files {
        writer.write_all(tree_path_bytes(path))?;
        writer.write_all(b"\0")?;
    }
    writer.into_inner().map_err(|error| error.into_error())?;
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAX_CHECKOUT_WORKERS);
    let status = isolated_git_command()
        .args(["-c", "core.autocrlf=false", "-c", "core.eol=lf"])
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.sparseCheckout=false",
        ])
        .arg("-c")
        .arg(format!("checkout.workers={workers}"))
        .args(["checkout-index", "--stdin", "-z"])
        .current_dir(root)
        .stdin(fs::File::open(&list)?)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    fs::remove_file(&list)?;
    if !status.success() {
        return Err(failure("Staged file paths collide or cannot be written"));
    }
    Ok(())
}

fn diff_contract(diff: &str) -> String {
    diff.lines()
        .filter(|line| !line.starts_with("index "))
        .map(|line| {
            if line.starts_with("@@ ") {
                line.find(" @@").map_or(line, |end| &line[..end + 3])
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn verify_snapshot_diff(
    analysis_dir: &Path,
    base: &str,
    expected_diff: &str,
    staged: bool,
    extension_proof: &crate::commands::git_input::TsExtensionProof,
) -> Result<()> {
    let analysis_text = analysis_dir
        .to_str()
        .ok_or_else(|| failure("Non-UTF-8 staged analysis path"))?;
    if diff_contract(
        &crate::commands::git_input::run_git_diff_with_extension_proof(
            analysis_text,
            base,
            staged,
            &mut Vec::new(),
            Some(extension_proof),
        )?
        .0,
    ) != diff_contract(expected_diff)
    {
        return Err(AstroError::new(
            ErrorCode::ReviewInputChanged,
            "Staged input changed while creating the analysis snapshot",
        )
        .into());
    }
    Ok(())
}

/// 上限を超えたかの判定に使う予算。テストは小さい値を渡して縮退経路を確かめる。
#[derive(Clone, Copy)]
pub(super) struct SnapshotBudget {
    pub files: usize,
    pub bytes: u64,
}

impl SnapshotBudget {
    pub(super) const DEFAULT: Self = Self {
        files: MAX_FILES,
        bytes: MAX_TOTAL_BYTES,
    };
}

pub(super) enum PreparedSnapshot {
    Ready(IndexSnapshot),
    /// 完全展開の上限を超えた。API 比較用に固定した index と在庫を残す。
    OverBudget(OverBudget),
}

/// 上限を超えた tree の実測値と、超えた上限。
pub(super) struct OverBudget {
    pub files: usize,
    pub bytes: u64,
    pub budget: SnapshotBudget,
    temporary: tempfile::TempDir,
    prefix: PathBuf,
    manifest: TreeManifest,
    tree: String,
    extension_proof: crate::commands::git_input::TsExtensionProof,
}

/// 宣言の公開範囲・型・参照を決める入力。拡張子の無いスクリプトと設定も残す。
pub(in crate::commands) fn api_context_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return true;
    };
    let Some(path) = camino::Utf8Path::from_path(path) else {
        return true;
    };
    path.file_name() == Some("CMakeLists.txt")
        || crate::language::LangId::from_path(path).is_ok()
        || crate::engine::refs::is_unanalyzable_source_ext(ext)
        || matches!(
            ext.to_ascii_lowercase().as_str(),
            "json"
                | "jsonc"
                | "toml"
                | "xml"
                | "yaml"
                | "yml"
                | "bazel"
                | "gradle"
                | "properties"
                | "lockfile"
                | "lock"
                | "lockb"
                | "cfg"
                | "pth"
        )
}

impl OverBudget {
    /// 完全な index を持つ一時リポジトリから、API 差分が読むパスだけを書き出す。
    pub(super) fn changed_sources<'a>(
        self,
        dir: &str,
        base: &str,
        expected_diff: &str,
        files: impl Iterator<Item = &'a crate::models::impact::DiffFile>,
    ) -> Result<IndexSnapshot> {
        let root = self.temporary.path();
        let mut paths = BTreeSet::new();
        for path in files.flat_map(|f| [&f.old_path, &f.new_path]) {
            if path == "/dev/null" {
                continue;
            }
            if !safe_path(path) {
                return Err(failure("Unsafe staged API source path"));
            }
            let path = self.prefix.join(path);
            paths.insert(path.clone());
            for ancestor in path.parent().into_iter().flat_map(Path::ancestors) {
                paths.insert(ancestor.join(".gitattributes"));
            }
        }
        let mut manifest = TreeManifest::default();
        for (path, size) in &self.manifest.files {
            if paths.contains(path) || api_context_file(path) {
                manifest.total_bytes += size;
                if manifest.files.len() >= self.budget.files
                    || manifest.total_bytes > self.budget.bytes
                {
                    return Err(failure(
                        "Staged API sources exceed the analysis snapshot limit",
                    ));
                }
                manifest.files.push((path.clone(), *size));
            }
        }
        fs::write(
            root.join(".git")
                .join(crate::git_support::API_SNAPSHOT_MARKER),
            &self.tree,
        )?;
        write_omission_record(root, &self.tree, &self.manifest);
        manifest.gitlinks = self.manifest.gitlinks;
        manifest.symlinks = self.manifest.symlinks;
        create_directories(root, &manifest)?;
        checkout_files(root, &manifest.files)?;
        crate::git_support::forget_tree_views();
        let analysis_dir = root.join(self.prefix);
        fs::create_dir_all(&analysis_dir)?;
        verify_snapshot_diff(
            &analysis_dir,
            base,
            expected_diff,
            true,
            &self.extension_proof,
        )?;
        let attributes = crate::engine::gitattributes::register_snapshot(root, Path::new(dir));
        Ok(IndexSnapshot {
            _temporary: self.temporary,
            analysis_dir,
            _attributes: attributes,
        })
    }

    pub(super) fn truncation(&self, working_tree_matches_index: bool) -> TruncationInfo {
        TruncationInfo::staged_snapshot_unavailable(
            self.files,
            self.bytes,
            self.budget.files,
            self.budget.bytes,
            working_tree_matches_index,
        )
    }
}

pub(crate) struct IndexSnapshot {
    _temporary: tempfile::TempDir,
    analysis_dir: PathBuf,
    /// 生成物の判定の属性を、スナップショットの `.gitattributes` (index の内容) と元のリポジトリの
    /// info・利用者の属性ファイルから引くための登録 (一時リポジトリの info は書き出し用の属性)。
    _attributes: crate::engine::gitattributes::SnapshotRegistration,
}

impl Drop for IndexSnapshot {
    /// 一時ディレクトリを消す前に、その中の見え方 ([`crate::git_support::tree_view`]) を忘れる。
    fn drop(&mut self) {
        crate::git_support::forget_tree_views();
    }
}

/// スナップショットの作成に要る、元のリポジトリの値。
#[cfg_attr(test, derive(Debug, PartialEq))]
struct OriginalRepository {
    index: String,
    shared_index: String,
    object_format: String,
    /// `dir` のリポジトリのルートからの相対パス (両方を canonicalize してから求める)。
    prefix: PathBuf,
    objects: String,
    common: String,
}

impl OriginalRepository {
    /// rev-parse の 6 項目を、ふつうは 2 回の起動で読む ([`Self::read_batched`])。読めなければ
    /// 1 項目ずつ読む従来の手順 ([`Self::read_one_by_one`]) をやり直すので、失敗したときのエラーは
    /// 従来と同じになる。
    fn read(original: &Path) -> Result<Self> {
        match Self::read_batched(original) {
            Some(repository) => Ok(repository),
            None => Self::read_one_by_one(original),
        }
    }

    /// 必ず 1 行を出す 5 項目を 1 回の rev-parse で読み、`--shared-index-path` だけを別に読む。
    ///
    /// `--shared-index-path` は split index でないとき改行も出さないので、一緒に読むと行数が変わり、
    /// パスに改行が入った場合と区別できない。残りの 5 項目は改行で終わるレコードがちょうど 5 個で
    /// あることを確かめてから使う (パスに改行が入っていれば個数が合わず、従来の手順に戻る)。
    fn read_batched(original: &Path) -> Option<Self> {
        let output = String::from_utf8(
            git_bytes(
                original,
                &[
                    "rev-parse",
                    "--git-path",
                    "index",
                    "--show-object-format",
                    "--show-toplevel",
                    "--git-path",
                    "objects",
                    "--git-common-dir",
                ],
            )
            .ok()?,
        )
        .ok()?;
        let records: Vec<&str> = output.strip_suffix('\n')?.split('\n').collect();
        let [index, object_format, toplevel, objects, common] = records[..] else {
            return None;
        };
        if !matches!(object_format, "sha1" | "sha256") {
            return None;
        }
        let shared_index = git_text(original, &["rev-parse", "--shared-index-path"]).ok()?;
        let original_root = fs::canonicalize(toplevel).ok()?;
        let prefix = fs::canonicalize(original)
            .ok()?
            .strip_prefix(&original_root)
            .ok()?
            .to_path_buf();
        Some(Self {
            index: index.to_owned(),
            shared_index,
            object_format: object_format.to_owned(),
            prefix,
            objects: objects.to_owned(),
            common: common.to_owned(),
        })
    }

    fn read_one_by_one(original: &Path) -> Result<Self> {
        let index = git_text(original, &["rev-parse", "--git-path", "index"])?;
        let shared_index = git_text(original, &["rev-parse", "--shared-index-path"])?;
        let object_format = git_text(original, &["rev-parse", "--show-object-format"])?;
        if !matches!(object_format.as_str(), "sha1" | "sha256") {
            return Err(failure("Unsupported Git object format"));
        }
        let original_root =
            fs::canonicalize(git_text(original, &["rev-parse", "--show-toplevel"])?)?;
        let canonical_dir = fs::canonicalize(original)?;
        let prefix = canonical_dir.strip_prefix(&original_root)?.to_path_buf();
        let objects = git_text(original, &["rev-parse", "--git-path", "objects"])?;
        let common = git_text(original, &["rev-parse", "--git-common-dir"])?;
        Ok(Self {
            index,
            shared_index,
            object_format,
            prefix,
            objects,
            common,
        })
    }
}

impl IndexSnapshot {
    /// 呼び出し元で Git 差分の基点を持たない、index 内の名前解決用の写し。
    pub(crate) fn for_bindings(dir: &str) -> Option<Self> {
        let base = git_text(Path::new(dir), &["rev-parse", "--verify", "HEAD"]).ok()?;
        let diff = super::git_input::run_git_diff(dir, &base, true).ok()?;
        match Self::prepare(dir, &base, &diff, SnapshotBudget::DEFAULT).ok()? {
            PreparedSnapshot::Ready(snapshot) => Some(snapshot),
            PreparedSnapshot::OverBudget(_) => None,
        }
    }

    pub(super) fn prepare(
        dir: &str,
        base: &str,
        expected_diff: &str,
        budget: SnapshotBudget,
    ) -> Result<PreparedSnapshot> {
        // 拡張子の候補がある場合だけ元の場所で再確認し、TEMP の祖先を証拠にしない。
        let extension_proof =
            if crate::commands::git_input::has_ts_extension_candidates(expected_diff) {
                let (current_diff, extension_proof) =
                    crate::commands::git_input::run_git_diff_with_extension_proof(
                        dir,
                        base,
                        true,
                        &mut Vec::new(),
                        None,
                    )?;
                if diff_contract(&current_diff) != diff_contract(expected_diff) {
                    return Err(AstroError::new(
                        ErrorCode::ReviewInputChanged,
                        "Staged input changed before creating the analysis snapshot",
                    )
                    .into());
                }
                extension_proof
            } else {
                crate::commands::git_input::TsExtensionProof::default()
            };
        let original = Path::new(dir);
        // hook の index は読むだけにし、tree の作成は一時 index で行う。
        let OriginalRepository {
            index,
            shared_index,
            object_format,
            prefix,
            objects,
            common,
        } = OriginalRepository::read(original)?;
        let absolute = |path: &str| {
            let path = Path::new(path);
            fs::canonicalize(if path.is_absolute() {
                path.to_path_buf()
            } else {
                original.join(path)
            })
        };
        let object_paths = [absolute(&objects)?, absolute(&common)?.join("objects")];
        let temporary = tempfile::Builder::new()
            .prefix("astro-sight-index-")
            .tempdir()?;
        let root = temporary.path();
        let init = isolated_git_command()
            .args(["init", "--quiet", "--template="])
            .arg(format!("--object-format={object_format}"))
            .arg(root)
            .output()?;
        if !init.status.success() {
            return Err(failure("Cannot initialize the staged analysis snapshot"));
        }
        fs::write(root.join(".git").join(INDEX_SNAPSHOT_MARKER), "")?;
        let mut alternates = String::new();
        for path in object_paths {
            let text = path
                .to_str()
                .ok_or_else(|| failure("Non-UTF-8 Git object directory"))?;
            if text.contains(['\n', '\r']) {
                return Err(failure("Unsupported Git object directory"));
            }
            alternates.push_str(text);
            alternates.push('\n');
        }
        fs::write(root.join(".git/objects/info/alternates"), alternates)?;
        let index = Path::new(&index);
        let index = if index.is_absolute() {
            index.to_path_buf()
        } else {
            original.join(index)
        };
        fs::copy(index, root.join(".git/index"))?;
        if !shared_index.is_empty() {
            let shared = Path::new(&shared_index);
            let shared = if shared.is_absolute() {
                shared.to_path_buf()
            } else {
                original.join(shared)
            };
            let name = shared
                .file_name()
                .ok_or_else(|| failure("Invalid shared index path"))?;
            fs::copy(&shared, root.join(".git").join(name))?;
        }
        let tree = git_text(root, &["write-tree"])?;
        if !matches!(tree.len(), 40 | 64) || !tree.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(failure("Invalid staged tree identifier"));
        }
        fs::write(root.join(".git").join(INDEX_SNAPSHOT_MARKER), &tree)?;
        // 独立した一時リポジトリなので、元の index / refs / worktree 登録は変えない。
        git_bytes(root, &["update-ref", "HEAD", base])?;
        git_bytes(root, &["read-tree", &tree])?;
        // 解析が読むファイルを先回りして選ばない。許可リストで絞ると、`.vue` や
        // `AndroidManifest.xml`・`jsconfig.json` が無いまま解析して unstaged と結果が食い違った。
        let manifest = read_manifest(&git_bytes(root, &["ls-tree", "-r", "-l", "-z", &tree])?)?;
        if manifest.files.len() > budget.files || manifest.total_bytes > budget.bytes {
            return Ok(PreparedSnapshot::OverBudget(OverBudget {
                files: manifest.files.len(),
                bytes: manifest.total_bytes,
                budget,
                temporary,
                prefix,
                manifest,
                tree,
                extension_proof,
            }));
        }
        create_directories(root, &manifest)?;
        checkout_files(root, &manifest.files)?;
        write_omission_record(root, &tree, &manifest);
        crate::git_support::forget_tree_views();
        let analysis_dir = root.join(prefix);
        fs::create_dir_all(&analysis_dir)?;
        verify_snapshot_diff(&analysis_dir, base, expected_diff, false, &extension_proof)?;
        let attributes =
            crate::engine::gitattributes::register_snapshot(root, std::path::Path::new(dir));
        Ok(PreparedSnapshot::Ready(Self {
            _temporary: temporary,
            analysis_dir,
            _attributes: attributes,
        }))
    }

    pub(crate) fn dir(&self) -> Result<&str> {
        self.analysis_dir
            .to_str()
            .ok_or_else(|| failure("Non-UTF-8 staged analysis path"))
    }
}

/// コミットの raw tree を、元の index を変更せず展開する。
pub(in crate::commands) fn prepare_commit_snapshot(
    original: &Path,
    revision: &str,
) -> Result<(
    IndexSnapshot,
    String,
    Vec<crate::models::metrics::MetricsDiagnostic>,
)> {
    prepare_commit_snapshot_with_budget(original, revision, SnapshotBudget::DEFAULT)
}

fn prepare_commit_snapshot_with_budget(
    original: &Path,
    revision: &str,
    budget: SnapshotBudget,
) -> Result<(
    IndexSnapshot,
    String,
    Vec<crate::models::metrics::MetricsDiagnostic>,
)> {
    crate::git_support::validate_git_revision(revision, "metrics --base")?;
    let commit = git_text(
        original,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?;
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(failure("Invalid metrics baseline commit"));
    }
    let repository = OriginalRepository::read(original)?;
    let temporary = tempfile::Builder::new()
        .prefix("astro-sight-baseline-")
        .tempdir()?;
    let root = temporary.path();
    let initialized = isolated_git_command()
        .args(["init", "--quiet", "--template="])
        .arg(format!("--object-format={}", repository.object_format))
        .arg(root)
        .output()?;
    if !initialized.status.success() {
        return Err(failure("Cannot initialize metrics baseline snapshot"));
    }
    let mut objects = BTreeSet::new();
    for path in [
        PathBuf::from(&repository.objects),
        PathBuf::from(&repository.common).join("objects"),
    ] {
        let path = fs::canonicalize(if path.is_absolute() {
            path
        } else {
            original.join(path)
        })?;
        let path = path
            .to_str()
            .ok_or_else(|| failure("Non-UTF-8 Git object directory"))?
            .to_string();
        if path.contains(['\n', '\r']) {
            return Err(failure("Unsupported Git object directory"));
        }
        objects.insert(path);
    }
    fs::write(
        root.join(".git/objects/info/alternates"),
        objects
            .into_iter()
            .map(|p| format!("{p}\n"))
            .collect::<String>(),
    )?;
    let tree = git_text(root, &["rev-parse", &format!("{commit}^{{tree}}")])?;
    fs::write(root.join(".git").join(INDEX_SNAPSHOT_MARKER), &tree)?;
    git_bytes(root, &["update-ref", "HEAD", &commit])?;
    git_bytes(root, &["read-tree", &tree])?;
    let manifest = read_manifest(&git_bytes(root, &["ls-tree", "-r", "-l", "-z", &tree])?)?;
    if manifest.files.len() > budget.files || manifest.total_bytes > budget.bytes {
        return Err(failure(format!(
            "Metrics baseline snapshot exceeds budget: {} files / {} bytes; limits: {} files / {} bytes",
            manifest.files.len(),
            manifest.total_bytes,
            budget.files,
            budget.bytes
        )));
    }
    let mut omissions = Vec::new();
    for (paths, reason) in [
        (&manifest.gitlinks, "baseline_submodule_omitted"),
        (&manifest.symlinks, "baseline_symlink_omitted"),
    ] {
        for path in paths {
            let Ok(relative) = path.strip_prefix(&repository.prefix) else {
                continue;
            };
            if reason == "baseline_symlink_omitted"
                && crate::language::LangId::from_path(
                    camino::Utf8Path::from_path(relative).unwrap_or(camino::Utf8Path::new("")),
                )
                .is_err()
                && !relative
                    .extension()
                    .is_some_and(|e| e == "json" || e == "toml")
            {
                continue;
            }
            omissions.push(crate::models::metrics::MetricsDiagnostic {
                path: crate::git_support::normalize_workspace_separators(
                    &relative.to_string_lossy(),
                ),
                line: None,
                reason: reason.into(),
                message: "This tree entry is not expanded in the baseline snapshot".into(),
            });
        }
    }
    omissions.sort_by(|a, b| a.path.cmp(&b.path).then(a.reason.cmp(&b.reason)));
    create_directories(root, &manifest)?;
    checkout_files(root, &manifest.files)?;
    write_omission_record(root, &tree, &manifest);
    crate::git_support::forget_tree_views();
    let analysis_dir = root.join(repository.prefix);
    fs::create_dir_all(&analysis_dir)?;
    let attributes = crate::engine::gitattributes::register_snapshot(root, original);
    Ok((
        IndexSnapshot {
            _temporary: temporary,
            analysis_dir,
            _attributes: attributes,
        },
        commit,
        omissions,
    ))
}

/// 明示 diff の hunk を、offset の移動を許さず new 側のソースと照合する。
pub(super) fn verify_explicit_new_side(
    dir: &str,
    analysis: &crate::engine::diff::DiffAnalysis<'_>,
) -> Result<()> {
    for file in analysis.files() {
        let path = if file.new_path == "/dev/null" {
            &file.old_path
        } else {
            &file.new_path
        };
        if !safe_path(path) {
            return Err(failure("Unsafe explicit diff path"));
        }
        let full = Path::new(dir).join(path);
        let utf8 = camino::Utf8Path::new(
            full.to_str()
                .ok_or_else(|| failure("Non-UTF-8 analysis path"))?,
        );
        let known = crate::language::LangId::from_path(camino::Utf8Path::new(path)).is_ok();
        if file.new_path == "/dev/null" {
            if known && full.try_exists()? {
                return Err(failure(format!(
                    "Explicit diff deletes a source file that still exists: {path}"
                )));
            }
            continue;
        }
        let source = match crate::engine::parser::read_file(utf8) {
            Ok(source) => source,
            Err(_) if !known => continue,
            Err(_) => {
                return Err(failure(format!(
                    "Cannot verify explicit diff source: {path}"
                )));
            }
        };
        if crate::engine::parser::detect_lang(utf8, &source).is_err() {
            continue;
        }
        if !file.hunks.is_empty()
            && crate::engine::diff::reconstruct_old_source(
                &analysis.sections().get(path),
                path,
                &source,
            )
            .is_none()
        {
            return Err(failure(format!(
                "Explicit diff does not match the source at its declared line offsets: {path}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::tests::common::init_git_repo_for_test;
    use std::process::Command;

    fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn write(repo: &Path, path: &str, content: &[u8]) {
        let full = repo.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, content).expect("write");
    }

    fn commit_all(repo: &Path, message: &str) {
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", message]);
    }

    fn head(repo: &Path) -> String {
        String::from_utf8(git(repo, &["rev-parse", "HEAD"]))
            .expect("utf-8")
            .trim()
            .to_owned()
    }

    fn prepare_staged(repo: &Path, budget: SnapshotBudget) -> Result<PreparedSnapshot> {
        let dir = repo.to_str().expect("utf-8");
        let base = head(repo);
        let diff = crate::commands::git_input::run_git_diff(dir, &base, true)?;
        IndexSnapshot::prepare(dir, &base, &diff, budget)
    }

    fn ready(prepared: Result<PreparedSnapshot>) -> IndexSnapshot {
        match prepared.expect("snapshot") {
            PreparedSnapshot::Ready(snapshot) => snapshot,
            PreparedSnapshot::OverBudget(_) => panic!("small staged tree must be materialized"),
        }
    }

    /// snapshot は書き出さなかった symlink と gitlink を、先の分類つきで記録し、`tree_view` で読める。
    /// symlink だけを含むディレクトリも作る (Issue #376)。
    #[test]
    fn omitted_links_are_recorded_with_their_targets() {
        use crate::git_support::{LinkTarget, OmittedKind, TreeView};
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        write(repo, "AGENTS.md", b"agents\n");
        write(repo, "src/lib.rs", b"pub mod right;\n");
        write(repo, "src/right/shared.rs", b"pub fn call() {}\n");
        commit_all(repo, "base");
        let targets = tempfile::tempdir().expect("tempdir");
        let link = |path: &str, target: &str| {
            let file = targets.path().join("target");
            fs::write(&file, target).expect("write");
            let blob = String::from_utf8(git(
                repo,
                &["hash-object", "-w", file.to_str().expect("utf-8")],
            ))
            .expect("utf-8");
            git(
                repo,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("120000,{},{path}", blob.trim()),
                ],
            );
        };
        link("CLAUDE.md", "AGENTS.md");
        link("src/left/shared.rs", "../right/shared.rs");
        link("docs", "src");
        link("dangling.rs", "missing.rs");
        link("through.rs", "docs/lib.rs");
        link("escape.rs", "../outside.rs");
        link("under_file.rs", "AGENTS.md/x");
        // `..` を先に畳まない: 途中の symlink・gitlink・ファイルの下へ出入りする先は不明。
        link("via_link.rs", "docs/../AGENTS.md");
        link("via_gitlink.rs", "vendor/sub/../../AGENTS.md");
        link("via_file.rs", "AGENTS.md/../AGENTS.md");
        link("trailing.rs", "AGENTS.md/");
        // 対照: 実在するディレクトリを通る `..` は辿る。
        link("parent.md", "src/../AGENTS.md");
        git(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},vendor/sub", head(repo)),
            ],
        );
        let snapshot = ready(prepare_staged(repo, SnapshotBudget::DEFAULT));
        let analysis = Path::new(snapshot.dir().expect("utf-8"));
        assert!(analysis.join("src/left").is_dir());
        assert!(!analysis.join("src/left/shared.rs").exists());
        let link = |target| OmittedKind::Symlink(target);
        let view = crate::git_support::tree_view(analysis);
        assert!(matches!(*view, TreeView::Snapshot(_)));
        assert_eq!(
            view.omitted().map(<[_]>::to_vec),
            Some(vec![
                (PathBuf::from("CLAUDE.md"), link(LinkTarget::RegularFile)),
                (PathBuf::from("dangling.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("docs"), link(LinkTarget::Directory)),
                (PathBuf::from("escape.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("parent.md"), link(LinkTarget::RegularFile)),
                (
                    PathBuf::from("src/left/shared.rs"),
                    link(LinkTarget::RegularFile)
                ),
                (PathBuf::from("through.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("trailing.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("under_file.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("via_file.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("via_gitlink.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("via_link.rs"), link(LinkTarget::Unknown)),
                (PathBuf::from("vendor/sub"), OmittedKind::Gitlink),
            ])
        );
    }

    /// snapshot を作る・捨てるたびに `tree_view` の結果を忘れ、同じパスで作り直した snapshot の記録を
    /// 読み直す (Issue #376)。別の snapshot の形のディレクトリで、記録を書き換えて確かめる。
    #[test]
    fn creating_and_dropping_snapshots_forgets_tree_views() {
        use crate::git_support::{OmittedKind, fake_snapshot_record, tree_view};
        let observed = tempfile::tempdir().expect("tempdir");
        let omitted = || tree_view(observed.path()).omitted().map(<[_]>::to_vec);
        fake_snapshot_record(observed.path(), "");
        assert_eq!(omitted(), Some(Vec::new()));
        let repo = tempfile::tempdir().expect("tempdir");
        init_git_repo_for_test(repo.path());
        write(repo.path(), "a.rs", b"pub fn a() {}\n");
        commit_all(repo.path(), "base");
        write(repo.path(), "a.rs", b"pub fn b() {}\n");
        git(repo.path(), &["add", "a.rs"]);
        fake_snapshot_record(
            observed.path(),
            "{\"path\":\"vendor/sub\",\"kind\":\"gitlink\"}",
        );
        let snapshot = ready(prepare_staged(repo.path(), SnapshotBudget::DEFAULT));
        assert_eq!(
            omitted(),
            Some(vec![(PathBuf::from("vendor/sub"), OmittedKind::Gitlink)])
        );
        fake_snapshot_record(observed.path(), "");
        drop(snapshot);
        assert_eq!(omitted(), Some(Vec::new()));
    }

    #[test]
    fn metrics_commit_snapshot_budget_excess_is_an_error() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(
            repo.path(),
            &["config", "user.email", "astro-sight@example.com"],
        );
        git(repo.path(), &["config", "user.name", "astro-sight"]);
        write(repo.path(), "a.py", b"x = 1\n");
        commit_all(repo.path(), "baseline");
        let before = git(repo.path(), &["status", "--porcelain=v1", "-z"]);
        let error = prepare_commit_snapshot_with_budget(
            repo.path(),
            "HEAD",
            SnapshotBudget { files: 0, bytes: 0 },
        );
        let Err(error) = error else {
            panic!("snapshot budget must fail explicitly");
        };
        assert!(error.to_string().contains("exceeds budget"));
        assert_eq!(
            before,
            git(repo.path(), &["status", "--porcelain=v1", "-z"])
        );
    }

    /// 元のリポジトリの値を 2 回の rev-parse で読んでも、1 項目ずつ読んだ場合と同じになる。
    /// サブディレクトリ・linked worktree (index と objects の場所が別)・split index
    /// (`--shared-index-path` が出力を持つ) で比べる。
    #[test]
    fn original_repository_reads_the_same_values_in_two_rev_parse_calls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir");
        init_git_repo_for_test(&repo);
        write(&repo, "app/src/lib.rs", b"pub fn a() {}\n");
        commit_all(&repo, "base");
        let linked = dir.path().join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().expect("utf-8"),
            ],
        );
        let split = dir.path().join("split");
        fs::create_dir_all(&split).expect("mkdir");
        init_git_repo_for_test(&split);
        write(&split, "lib.rs", b"pub fn s() {}\n");
        commit_all(&split, "base");
        git(&split, &["update-index", "--split-index"]);

        for target in [
            repo.clone(),
            repo.join("app/src"),
            linked.join("app"),
            split.clone(),
        ] {
            let batched = OriginalRepository::read_batched(&target).expect("batched read");
            let one_by_one = OriginalRepository::read_one_by_one(&target).expect("one by one");
            assert_eq!(batched, one_by_one, "{}", target.display());
        }
        let split_values = OriginalRepository::read_batched(&split).expect("split");
        assert!(
            !split_values.shared_index.is_empty(),
            "前提: split index では shared index のパスが出る"
        );
    }

    /// tree の通常ファイルは、解析対象の言語かどうかに関わらず index の raw blob のまま全部書き出す。
    /// 許可リストで絞っていたころは `.vue` / `AndroidManifest.xml` / `jsconfig.json` などが無く、
    /// staged と unstaged の結果が食い違った。作業ツリー用の変換 (eol / ident /
    /// working-tree-encoding) は掛けず、symlink は書かず、gitlink は空ディレクトリにする。
    #[test]
    fn every_regular_file_is_materialized_as_the_raw_index_blob() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        write(
            repo,
            ".gitattributes",
            b"*.txt text eol=crlf\n*.c ident\n*.utf16 working-tree-encoding=UTF-16\n",
        );
        write(repo, "src/app.ts", b"export const a = 1;\n");
        // 非 UTF-8 のパスは差分入力では拒否する。基準側に置き、生パスの展開だけを確かめる。
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStringExt;
            fs::write(
                repo.join(std::ffi::OsString::from_vec(b"raw-\xff.txt".to_vec())),
                b"raw\n",
            )
            .expect("write non-UTF-8 name");
        }
        commit_all(repo, "base");
        let base = head(repo);
        let files: &[(&str, &[u8])] = &[
            ("src/app.ts", b"export const a = 2;\n"),
            (
                "src/App.vue",
                b"<script>import { a } from './app';</script>\n",
            ),
            (
                "app/src/main/AndroidManifest.xml",
                b"<manifest><activity android:name=\".MainActivity\"/></manifest>\n",
            ),
            (
                "jsconfig.json",
                b"{\"compilerOptions\":{\"paths\":{\"@/*\":[\"src/*\"]}}}\n",
            ),
            ("settings.gradle", b"include ':app'\n"),
            (".cargo/config.toml", b"[build]\n"),
            ("bin/tool", b"#!/bin/sh\necho tool\n"),
            ("assets/logo.png", b"\x89PNG\r\n\x1a\n\x00\x00binary"),
            ("notes/lines.txt", b"one\ntwo\n"),
            ("native/ident.c", b"/* $Id$ */\nint x;\n"),
            // UTF-16 (BOM 付き) で書くと、add で UTF-8 の blob になる。
            ("text/data.utf16", b"\xff\xfep\x00l\x00\n\x00"),
        ];
        for (path, content) in files {
            write(repo, path, content);
        }
        write(repo, "scripts/run.sh", b"#!/bin/sh\necho run\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                repo.join("scripts/run.sh"),
                fs::Permissions::from_mode(0o755),
            )
            .expect("chmod");
            std::os::unix::fs::symlink("src/app.ts", repo.join("link")).expect("symlink");
        }
        git(repo, &["add", "-A"]);
        git(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{base},vendor/module"),
            ],
        );
        // 作業ツリーだけの編集はスナップショットに入れない。
        write(repo, "src/app.ts", b"export const a = 3;\n");
        write(repo, "notes/lines.txt", b"worktree only\n");
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStringExt;
            fs::write(
                repo.join(std::ffi::OsString::from_vec(b"raw-\xff.txt".to_vec())),
                b"worktree only\n",
            )
            .expect("write non-UTF-8 worktree file");
        }

        let snapshot = ready(prepare_staged(repo, SnapshotBudget::DEFAULT));
        let root = Path::new(snapshot.dir().expect("utf-8"));
        let mut paths: Vec<&str> = files.iter().map(|(path, _)| *path).collect();
        paths.extend([".gitattributes", "scripts/run.sh"]);
        for path in paths {
            let blob = git(repo, &["cat-file", "blob", &format!(":{path}")]);
            assert_eq!(fs::read(root.join(path)).expect(path), blob, "{path}");
        }
        assert_eq!(
            fs::read(root.join("notes/lines.txt")).expect("lines"),
            b"one\ntwo\n",
            "CRLF への変換も作業ツリーの編集も入れない"
        );
        assert!(
            root.join("vendor/module").is_dir(),
            "gitlink は空ディレクトリ"
        );
        assert_eq!(
            fs::read_dir(root.join("vendor/module"))
                .expect("gitlink dir")
                .count(),
            0
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(
                fs::symlink_metadata(root.join("link")).is_err(),
                "symlink は書き出さない"
            );
            let mode = fs::metadata(root.join("scripts/run.sh"))
                .expect("run.sh")
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "100755 は実行可能のまま");
            let mode = fs::metadata(root.join("src/app.ts"))
                .expect("app.ts")
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0);
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStringExt;
            assert_eq!(
                fs::read(root.join(std::ffi::OsString::from_vec(b"raw-\xff.txt".to_vec())))
                    .expect("non-UTF-8 name"),
                b"raw\n"
            );
        }
    }

    /// 上限は書き出す前に、tree の通常ファイル全体の件数と合計バイト数で判定する。
    /// 超えたらエラーにせず、実測値と上限を持って `OverBudget` を返す (境界は上限ちょうどまで可)。
    #[test]
    fn over_budget_is_decided_from_every_regular_file_before_writing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        write(repo, "a.py", b"def a():\n    return 1\n");
        write(repo, "image.png", b"0123456789");
        commit_all(repo, "base");
        write(repo, "a.py", b"def a():\n    return 2\n");
        git(repo, &["add", "-A"]);
        let files = 2;
        let bytes: u64 = 22 + 10;

        for budget in [
            SnapshotBudget {
                files: files - 1,
                bytes: u64::MAX,
            },
            SnapshotBudget {
                files: usize::MAX,
                bytes: bytes - 1,
            },
        ] {
            match prepare_staged(repo, budget).expect("over budget is not an error") {
                PreparedSnapshot::OverBudget(over) => {
                    assert_eq!((over.files, over.bytes), (files, bytes));
                    let notice = over.truncation(true);
                    assert_eq!(
                        notice.reason,
                        crate::models::truncation::TruncationReason::StagedSnapshotUnavailable
                    );
                    assert!(
                        notice
                            .message
                            .contains(&format!("{files} files / {bytes} bytes")),
                        "{}",
                        notice.message
                    );
                }
                PreparedSnapshot::Ready(_) => panic!("budget {} / {}", budget.files, budget.bytes),
            }
        }
        // 対照: 上限ちょうどなら作る。
        ready(prepare_staged(repo, SnapshotBudget { files, bytes }));
    }

    /// 大文字小文字だけが違うパスは、大文字小文字を区別しない FS では同じ実体になる。
    /// 黙って同じディレクトリ・ファイルへ混ぜず失敗させる。区別する FS では両方を書く。
    #[test]
    fn case_aliased_paths_fail_instead_of_being_merged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let probe = dir.path().join("probe");
        fs::write(&probe, "").expect("probe");
        let case_insensitive = dir.path().join("PROBE").exists();

        for aliases in [["dir/x.txt", "DIR/y.txt"], ["a.txt", "A.txt"]] {
            let repo_dir = tempfile::tempdir().expect("tempdir");
            let repo = repo_dir.path();
            init_git_repo_for_test(repo);
            write(repo, "seed.txt", b"seed\n");
            commit_all(repo, "base");
            let blob = String::from_utf8(git(repo, &["hash-object", "-w", "seed.txt"]))
                .expect("utf-8")
                .trim()
                .to_owned();
            for path in aliases {
                git(
                    repo,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("100644,{blob},{path}"),
                    ],
                );
            }
            let result = prepare_staged(repo, SnapshotBudget::DEFAULT);
            if case_insensitive {
                let error = result.err().expect("aliases must not be merged");
                assert!(error.to_string().contains("collide"), "{error}");
            } else {
                let snapshot = ready(result);
                for path in aliases {
                    assert!(
                        Path::new(snapshot.dir().expect("utf-8"))
                            .join(path)
                            .is_file()
                    );
                }
            }
        }
    }
}
