use anyhow::{Result, anyhow};

use crate::error::{AstroError, ErrorCode};
use crate::models::skip::SkipInfo;
use crate::models::truncation::{TruncationInfo, TruncationReason};

use super::common::{
    MAX_INPUT_SIZE, read_bytes_limited_and_drain, read_file_to_string_limited,
    read_paths_file_limited,
};
mod ts_extensions;
pub(crate) use ts_extensions::index_module_paths;

pub use crate::git_support::DEFAULT_BLAME_BASE;
pub(crate) use crate::git_support::validate_git_revision;
pub(in crate::commands) use ts_extensions::{
    ProvenPairs as TsExtensionProof, has_candidates as has_ts_extension_candidates,
};

/// `resolve_blame_source_files` の結果。起点ファイルが解決できたか、
/// git 管理外 (かつ明示 `--paths` / `--paths-file` 無し) で skip かを型で表す。
pub enum BlameSourceResolution {
    Files(Vec<String>),
    Skipped(SkipInfo),
}

pub fn resolve_blame_source_files(
    dir: &str,
    git: bool,
    base: Option<&str>,
    paths: Option<&str>,
    paths_file: Option<&str>,
    user_exclude_globs: &[String],
) -> Result<BlameSourceResolution> {
    use std::collections::BTreeSet;

    let mut set: BTreeSet<String> = BTreeSet::new();

    if let Some(file_path) = paths_file {
        for path in read_paths_file_limited(file_path, MAX_INPUT_SIZE)? {
            set.insert(path);
        }
    }
    if let Some(s) = paths {
        for p in s.split(',') {
            let p = p.trim();
            if !p.is_empty() {
                set.insert(p.to_string());
            }
        }
    }
    if git {
        // git 管理外: 明示 --paths/--paths-file があればそれで続行、
        // 無ければ graceful skip (既存の明示優先の優先順位を維持)。
        if !is_git_work_tree(dir)? {
            if set.is_empty() {
                return Ok(BlameSourceResolution::Skipped(
                    SkipInfo::not_git_repository(),
                ));
            }
            return Ok(BlameSourceResolution::Files(set.into_iter().collect()));
        }
        let base_rev = base.unwrap_or(DEFAULT_BLAME_BASE);
        validate_git_revision(base_rev, "base")?;
        // core.quotepath=off: 非 ASCII ファイル名の 8 進クォート (`"\346..."`) を無効化し、
        // 後段のパス照合・blame pathspec が生の UTF-8 名で一致するようにする。
        //
        // revision は `<base>` 単独で渡す (`<base> HEAD` ではない)。2 revision 形式は
        // コミット間の差分しか見ないため、**未コミットの作業ツリー変更が起点に入らない**。
        // context / impact / review / dead-code は `run_git_diff` が `git diff <base>` を
        // 使っており、cochange だけ意味が違うと同じ `--git` でも解析対象がずれる。
        // --relative: 出力パスを `dir` 相対に揃える。git diff は既定でリポジトリルート
        // 相対を返すため、`--dir` がサブディレクトリだと `is_contained_relative` /
        // blame pathspec (cwd 相対) と基準がずれる (パス基準統一、Issue
        // 2026-08-05-moved-name-only-match-and-path-mismatch)。`--dir` = リポジトリルート
        // なら prefix が空で従来と同一出力。
        // `--name-only` の出力は現行の git では色・外部 diff の影響を受けないが、
        // 出力を解析する git diff 呼び出しの引数は 1 箇所の定義に揃えておく。
        let output = crate::git_support::git_command_for_dir(dir)
            .args([
                "-c",
                "core.quotepath=off",
                "diff",
                "--relative",
                "--name-only",
            ])
            .args(crate::git_support::GIT_DIFF_PARSEABLE_OUTPUT_ARGS)
            .arg(base_rev)
            .current_dir(dir)
            .output()
            .map_err(|e| {
                anyhow::Error::from(crate::error::AstroError::new(
                    crate::error::ErrorCode::IoError,
                    format!("failed to run git diff: {e}"),
                ))
            })?;
        if !output.status.success() {
            // `--base` を省略し、HEAD がまだコミットを指していない (unborn) なら比較の基点が
            // 無い。git 管理外と同じく、明示の起点があればそれだけで続行し、無ければ skip する
            // (明示の起点を skip で捨てると、その検証まで飛ばしてしまう)。
            if base.is_none() && head_is_unborn(dir) {
                if set.is_empty() {
                    return Ok(BlameSourceResolution::Skipped(SkipInfo::unborn_head()));
                }
                return Ok(BlameSourceResolution::Files(set.into_iter().collect()));
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(crate::error::AstroError::new(
                crate::error::ErrorCode::IoError,
                format!("git diff failed: {stderr}"),
            ));
        }
        // `--git` 経由は自動収集なので生成物・ロック類を除外する。
        // 明示指定の `--paths` / `--paths-file` には適用しない。
        let matcher = crate::engine::cochange::CoChangeExclude::build(user_exclude_globs)?;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let p = line.trim();
            if p.is_empty() {
                continue;
            }
            if matcher.is_match(p) {
                continue;
            }
            set.insert(p.to_string());
        }
    }

    if set.is_empty() && !git {
        // 起点の指定手段が 1 つも無い = 利用者の入力エラー。
        anyhow::bail!(crate::error::AstroError::new(
            crate::error::ErrorCode::InvalidRequest,
            "blame mode requires source files: pass --git, --paths, or --paths-file".to_string(),
        ));
    }
    // `--git` があって空になるのは「差分が無い」か「差分が全て除外 glob (vendor/dist/
    // ロック等) に該当した」ケース。どちらも入力エラーではなく解析対象なしなので、
    // exit 1 ではなく空結果 (entries: [], commits_analyzed: 0) に倒す。
    // 生成物だけを触ったコミットで review / cochange 全体が落ちるのを防ぐ。
    Ok(BlameSourceResolution::Files(set.into_iter().collect()))
}

/// `git show <rev>:<path>` で blob を取得する単一のチョークポイント。
///
/// revision と path は必ず `validate_git_revision` を通してから git に渡すため、
/// 呼び出し側が検証を書き忘れてオプション誤認識 (`-` 始まり) を通すことがない。
///
/// 次のいずれも `None` に畳む: 検証失敗 / git 実行失敗 / 当該リビジョンに
/// ファイルが存在しない。呼び出し側はどのケースでも「旧側を確認できなかった」
/// として保守側 (API 差分を抑制しない = blocking 維持) に倒すため、区別しない。
///
/// `path` は `dir` 相対で受け取る (astro-sight の内部パス規約)。`git show <rev>:<path>` は
/// 既定でリポジトリルート相対に解決するため、`<rev>:./<path>` 形式で cwd (= `dir`) 基準に
/// 明示する。`--dir` がリポジトリルートなら `./` の有無で結果は変わらず、サブディレクトリ
/// でも prefix を別途解決せずに正しい blob を引ける。
pub(crate) fn git_show_blob(dir: &str, rev: &str, path: &str) -> Option<Vec<u8>> {
    validate_git_revision(rev, "git revision").ok()?;
    validate_git_revision(path, "diff file path").ok()?;
    let output = crate::git_support::git_command_for_dir(dir)
        .args(["show", &format!("{rev}:{}", cwd_relative_git_path(path))])
        .current_dir(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

/// `git show <rev>:./<path>` と同じ blob を、1 プロセス常駐させた `git cat-file --batch` で順に読む。
///
/// 変更ファイルごとに旧版 (API 差分の前処理) や index の内容 (`--git --staged` の影響分析) を読む
/// 経路で [`git_show_blob`] (1 ファイル 1 プロセス) を使うと、diff の規模に比例してプロセス起動が
/// 積み上がる (実測: 本体だけを変えた 200 ファイルの diff で API 差分フェーズが 7.4 秒、3000 ファイルの
/// staged diff の影響分析が 8.7 秒 → 72.7 秒。いずれもほぼ全てが `git show` の起動)。
///
/// 検証 (`validate_git_revision`)・パス解決 (`cwd_relative_git_path`)・「取れなければ `None`」の
/// 意味は [`git_show_blob`] と同一。`git show` は blob に textconv を適用しないので出力も一致する。
/// 子プロセスは最初の読み出しまで起動しない (1 ファイルも読まない diff で起動コストを払わない)。
/// 起動できない・応答の形式が崩れた場合は以降 [`git_show_blob`] へ倒す (遅くなるだけで結果は同じ)。
///
/// 読み出しは `&self` で行う (子プロセスの状態は内部可変)。API 差分の検出では base 側を読む
/// 経路が互換判定器・Rust の公開面判定などに散らばっており、1 本の読み手を共有参照で配るため。
/// 共有は単一スレッドに限る (`RefCell` なので `Sync` ではない)。常駐プロセスは ref や index を
/// 起動時点で読み込みうるので、寿命は 1 回の検出 (コマンド 1 回) に閉じ、プロセス全体では共有しない。
pub(crate) struct GitBlobBatch {
    dir: String,
    rev: String,
    state: std::cell::RefCell<BatchState>,
}

enum BatchState {
    NotStarted,
    Running(CatFileBatch),
    /// 起動できなかった / 応答の同期が崩れた。以降は単発の `git show` で読む。
    Unavailable,
}

impl GitBlobBatch {
    pub(crate) fn new(dir: &str, rev: &str) -> Self {
        Self {
            dir: dir.to_string(),
            rev: rev.to_string(),
            state: std::cell::RefCell::new(BatchState::NotStarted),
        }
    }

    /// index (stage 0) の内容を読む (revision `:0`)。
    ///
    /// `--git --staged` の diff は「base と index」の差分なので、hunk の new 側行番号は
    /// 作業ツリーではなく index の内容を指す。
    pub(crate) fn index(dir: &str) -> Self {
        Self::new(dir, ":0")
    }

    /// 読み出す revision (`:0` は index)。
    pub(crate) fn rev(&self) -> &str {
        &self.rev
    }

    /// blob の取得元と同じ場所・revision で、通常ファイルの mode を確認する。
    pub(crate) fn is_regular_file(&self, path: &str) -> bool {
        matches!(self.tree_mode(path), Some(0o100644 | 0o100755))
    }

    /// 指定した tree エントリの mode。存在しなければ 0、読み出せなければ None。
    pub(crate) fn tree_mode(&self, path: &str) -> Option<u32> {
        use std::process::Stdio;

        validate_git_revision(&self.rev, "git revision").ok()?;
        validate_git_revision(path, "diff file path").ok()?;
        let mut child = crate::git_support::git_command_for_dir(&self.dir)
            .args([
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                "--format=%(objectmode)",
            ])
            .args([&self.rev, "--", path])
            .current_dir(&self.dir)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mode = read_bytes_limited_and_drain(child.stdout.take()?, 32, "git file mode");
        if !child.wait().ok()?.success() {
            return None;
        }
        let bytes = mode.ok()?;
        if bytes.is_empty() {
            return Some(0);
        }
        u32::from_str_radix(std::str::from_utf8(bytes.strip_suffix(&[0])?).ok()?, 8).ok()
    }

    /// 常駐プロセスで読めている (単発の `git show` へ落ちていない) か。テストで経路を確かめる。
    #[cfg(test)]
    pub(crate) fn is_batch_running(&self) -> bool {
        matches!(*self.state.borrow(), BatchState::Running(_))
    }

    /// `git show <rev>:./<path>` と同じ内容を返す。
    pub(crate) fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.read_limited(path, usize::MAX)
    }

    /// [`Self::read`] に上限を付けたもの。`max_bytes` を超える blob は内容を確保せずに
    /// 読み捨てて `None` を返す。
    pub(crate) fn read_limited(&self, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let (dir, rev) = (self.dir.as_str(), self.rev.as_str());
        validate_git_revision(rev, "git revision").ok()?;
        validate_git_revision(path, "diff file path").ok()?;
        // 要求は 1 行 1 件で、cat-file は要求行末の CR も区切りとして落とす (`a<CR>` を要求すると
        // 別ファイル `a` の内容が返る)。改行・CR を含む値は要求に表せないので単発の git show で読む。
        if [rev, path].iter().any(|s| s.contains(['\n', '\r'])) {
            return show_blob_limited(dir, rev, path, max_bytes);
        }
        // 借用は 1 要求の間だけ。要求の途中で他の読み出しを呼ぶ経路は無い (再入しない)。
        let mut state = self.state.borrow_mut();
        if matches!(*state, BatchState::NotStarted) {
            *state = CatFileBatch::spawn(dir).map_or(BatchState::Unavailable, BatchState::Running);
        }
        let BatchState::Running(batch) = &mut *state else {
            drop(state);
            return show_blob_limited(dir, rev, path, max_bytes);
        };
        let spec = format!("{rev}:{}", cwd_relative_git_path(path));
        match batch.read_blob(&spec, max_bytes) {
            Ok(blob) => blob,
            Err(_) => {
                // 同期が崩れた子は drop で kill して回収し、以降は単発で読む。
                *state = BatchState::Unavailable;
                drop(state);
                show_blob_limited(dir, rev, path, max_bytes)
            }
        }
    }
}

impl std::fmt::Debug for GitBlobBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitBlobBatch")
            .field("dir", &self.dir)
            .field("rev", &self.rev)
            .finish_non_exhaustive()
    }
}

/// 上限付きの [`git_show_blob`] ([`GitBlobBatch`] のフォールバック)。
fn show_blob_limited(dir: &str, rev: &str, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
    git_show_blob(dir, rev, path).filter(|blob| blob.len() <= max_bytes)
}

/// 常駐 `git cat-file --batch` の子プロセス 1 本。
///
/// 1 要求を書いて flush → その応答を最後まで読む、を繰り返すので pipe の詰まりは起きず、
/// cat-file はオブジェクトごとに出力を flush するので同時に保持する内容は 1 オブジェクト分で済む。
struct CatFileBatch {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    /// 応答の途中で異常が起きた (以降の応答をどの要求に対応付けてよいか分からない)。
    broken: bool,
}

impl CatFileBatch {
    /// `dir` を cwd に起動する。起動できなければ `None`。
    fn spawn(dir: &str) -> Option<Self> {
        let mut child = crate::git_support::git_command_for_dir(dir)
            .args(["cat-file", "--batch"])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => Some(Self {
                child,
                stdin: Some(stdin),
                stdout: std::io::BufReader::new(stdout),
                broken: false,
            }),
            _ => {
                // パイプを取れなかった子は kill してから回収する (stdin が開いたままだと
                // cat-file が入力を待ち続けて wait が返らない)。
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        }
    }

    /// `spec` (`<rev>:<path>`) の blob を読む。
    ///
    /// `Ok(None)` は「存在しない / blob ではない / `max_bytes` 超過」(内容は読み捨て済み)、
    /// `Err` はプロトコル異常で、以降この子プロセスは使えない。
    fn read_blob(&mut self, spec: &str, max_bytes: usize) -> std::io::Result<Option<Vec<u8>>> {
        if self.broken {
            return Err(std::io::Error::other("cat-file batch is out of sync"));
        }
        let result = self.request(spec, max_bytes);
        if result.is_err() {
            self.broken = true;
        }
        result
    }

    /// 応答は `<oid> SP <type> SP <size> LF <contents> LF`、見つからなければ
    /// `<object> SP missing LF` / `<object> SP ambiguous LF`。オブジェクトを持たない gitlink
    /// (サブモジュール) は `<oid> SP submodule LF` で内容が続かず、プロセスもそのまま続く。
    fn request(&mut self, spec: &str, max_bytes: usize) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::{BufRead, Read, Write};
        let invalid =
            |msg: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_string());
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| invalid("cat-file stdin is closed"))?;
        stdin.write_all(spec.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;

        let mut header = Vec::new();
        self.stdout.read_until(b'\n', &mut header)?;
        if header.pop() != Some(b'\n') {
            return Err(invalid("truncated cat-file header"));
        }
        let header =
            std::str::from_utf8(&header).map_err(|_| invalid("non-UTF-8 cat-file header"))?;
        // 成功時は object 名を含まない 3 語 (spec は必ず `:` を含むので oid と取り違えない)。
        // object 名は空白を含みうるので、内容を持たない応答は末尾の語で判定する。
        let fields: Vec<&str> = header.split(' ').collect();
        let (object_type, size) = match fields.as_slice() {
            [oid, object_type, size]
                if !oid.is_empty() && oid.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                let size: usize = size
                    .parse()
                    .map_err(|_| invalid("malformed cat-file size"))?;
                (*object_type, size)
            }
            // submodule を異常扱いにすると、サブモジュールのポインタ更新を含む diff で読み手を
            // 捨てて以降すべて単発の `git show` に戻ってしまう。
            _ if [" missing", " ambiguous", " submodule"]
                .iter()
                .any(|suffix| header.ends_with(suffix)) =>
            {
                return Ok(None);
            }
            _ => return Err(invalid("malformed cat-file header")),
        };
        // 内容と末尾の LF は必ず読み切る (読み残すと次の応答とずれる)。
        let contents = if object_type != "blob" || size > max_bytes {
            let skipped = std::io::copy(
                &mut (&mut self.stdout).take(size as u64),
                &mut std::io::sink(),
            )?;
            if skipped != size as u64 {
                return Err(invalid("truncated cat-file contents"));
            }
            None
        } else {
            let mut contents = vec![0u8; size];
            self.stdout.read_exact(&mut contents)?;
            Some(contents)
        };
        let mut terminator = [0u8; 1];
        self.stdout.read_exact(&mut terminator)?;
        if terminator != *b"\n" {
            return Err(invalid("missing cat-file record terminator"));
        }
        Ok(contents)
    }
}

impl Drop for CatFileBatch {
    fn drop(&mut self) {
        // stdin を閉じると cat-file は EOF で終了する。応答の途中で止めた子は kill し、
        // 残りの出力を読み捨ててから回収する (書き込み待ちの子を wait で待ち続けない)。
        drop(self.stdin.take());
        if self.broken {
            let _ = self.child.kill();
        }
        let _ = std::io::copy(&mut self.stdout, &mut std::io::sink());
        let _ = self.child.wait();
    }
}

/// `git show <rev>:<path>` の `<path>` を cwd 基準に明示した形へ正規化する。
///
/// 既に `./` / `../` で始まるものと絶対パスはそのまま返す (二重の `./` を作らない。
/// 絶対パスは元から tree に存在せず `None` に倒れるため挙動を変えない)。
fn cwd_relative_git_path(path: &str) -> std::borrow::Cow<'_, str> {
    if path.starts_with('/') || path.starts_with("./") || path.starts_with("../") {
        return std::borrow::Cow::Borrowed(path);
    }
    std::borrow::Cow::Owned(format!("./{path}"))
}

/// `--git` 入力解決の結果。diff が取れたか、git 管理外で skip かを型で表す。
///
/// `Diff` は合成時に対象外にした未追跡ファイルの `truncations` を同時に運ぶ。out-param に
/// せず値で返すのは、伝播を忘れたら型エラーになるようにするため (打ち切りの黙殺を防ぐ)。
pub(crate) enum GitDiffInput {
    Diff {
        diff: String,
        truncations: Vec<TruncationInfo>,
        /// 差分取得時に確定した旧側のコミット。後続解析で ref を再解決しない。
        base_commit: String,
        /// `dir` で `git rev-parse --show-prefix` を実行した出力から、終端の改行を除いたバイト列。
        /// 差分の取得と同じ rev-parse で取れたときだけ `Some`。同じ `dir` で prefix を使う後段
        /// (review の cochange の Scope) が、git を起動し直さずに使う。
        workspace_prefix: Option<Vec<u8>>,
    },
    Skipped(SkipInfo),
}

/// `dir` が git worktree 内かを `git rev-parse --is-inside-work-tree` で判定する。
///
/// 管理外 (`not a git repository`) / worktree 外 (`is-inside-work-tree=false`) は
/// `Ok(false)` (skip 対象)、壊れた repo / 権限不足 / git 実行不能などの本物の異常は
/// `Err` (従来どおり `exit 1`)。`git diff` の stderr 解析ではなく事前判定にすることで
/// worktree / submodule / bare repo に堅牢。`LC_ALL=C` で stderr 文言のロケール依存を
/// 排除し `"not a git repository"` のマッチを安定させる。
pub(crate) fn is_git_work_tree(dir: &str) -> Result<bool> {
    let output = crate::git_support::git_command_for_dir(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| {
            AstroError::new(ErrorCode::InvalidRequest, format!("Failed to run git: {e}"))
        })?;

    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim() == "true");
    }

    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if stderr.contains("not a git repository") {
        return Ok(false);
    }

    // 壊れた repo / 権限など本物の異常は従来どおりエラー (fail-closed)。
    Err(AstroError::new(
        ErrorCode::InvalidRequest,
        format!(
            "git rev-parse failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .into())
}

/// 経路A (context / impact / review / dead-code) の git diff 入力解決。
///
/// git worktree 内なら diff を取得し `Diff`、管理外なら `Skipped` を返す。
/// `base` 検証を worktree 判定より前に置くのは意図的: base が不正なら git 管理外
/// でも `exit 1` にする (入力契約違反を skip より優先)。
///
/// `base` は `--base` の指定そのもので、省略なら `None` (既定の HEAD を使う)。省略していて
/// HEAD がまだコミットを指していない (unborn) ときだけ、比較の基点が無いので git 管理外と
/// 同じく `Skipped` にする。base を明示した場合 (`--base HEAD` を含む) は skip せず、コミットに
/// 解決できなければ従来どおりエラー。壊れた HEAD もエラー。成功経路では unborn の判定に git を
/// 起動しない。
///
/// worktree の判定・base のコミットの解決・prefix の取得は 1 回の rev-parse で済ませる
/// ([`probe_workspace`])。出力が想定の形でなければ、従来の別々の問い合わせに戻す。
pub(crate) fn resolve_git_diff(
    dir: &str,
    base: Option<&str>,
    staged: bool,
) -> Result<GitDiffInput> {
    let revision = base.unwrap_or(crate::git_support::DEFAULT_GIT_BASE);
    validate_git_revision(revision, "--base")?;

    let (resolved, workspace_prefix) = match probe_workspace(dir, revision)? {
        WorkspaceProbe::OutsideWorkTree => {
            return Ok(GitDiffInput::Skipped(SkipInfo::not_git_repository()));
        }
        WorkspaceProbe::Inside { commit, prefix } => (
            commit.map_or(CommitRevision::Unresolved, CommitRevision::Resolved),
            Some(prefix),
        ),
        WorkspaceProbe::Unrecognized => {
            if !is_git_work_tree(dir)? {
                return Ok(GitDiffInput::Skipped(SkipInfo::not_git_repository()));
            }
            (try_resolve_commit_revision(dir, revision)?, None)
        }
    };
    let base_commit = match resolved {
        CommitRevision::Resolved(commit) => commit,
        CommitRevision::Unresolved if base.is_none() && head_is_unborn(dir) => {
            return Ok(GitDiffInput::Skipped(SkipInfo::unborn_head()));
        }
        CommitRevision::Unresolved => {
            return Err(AstroError::new(
                ErrorCode::InvalidRequest,
                format!("--base does not resolve to a commit: {revision}"),
            )
            .into());
        }
    };
    let mut truncations = Vec::new();
    let diff = run_git_diff_collecting_truncations(dir, &base_commit, staged, &mut truncations)?;
    Ok(GitDiffInput::Diff {
        diff,
        truncations,
        base_commit,
        workspace_prefix,
    })
}

/// `<revision>^{commit}` を解決した結果。git を起動できなかった場合は `Err` で、ここには来ない。
enum CommitRevision {
    Resolved(String),
    /// git は動いたが、コミットに解決できなかった。
    Unresolved,
}

/// [`probe_workspace`] の結果。
enum WorkspaceProbe {
    /// worktree の外 (`.git` の中・bare リポジトリ・git 管理外)。
    OutsideWorkTree,
    Inside {
        /// `<revision>^{commit}` を解決したコミット。解決できなければ `None`。
        commit: Option<String>,
        /// `--show-prefix` の出力から終端の改行を除いたバイト列。
        prefix: Vec<u8>,
    },
    /// 出力が想定の形でない。呼び出し側は [`is_git_work_tree`] と [`try_resolve_commit_revision`]
    /// を別々に呼ぶ従来の経路に戻す。
    Unrecognized,
}

/// worktree の判定・`<revision>^{commit}` の解決・prefix の取得を 1 回の
/// `git rev-parse --is-inside-work-tree --show-prefix --verify --quiet <revision>^{commit}` で済ませる。
///
/// 3 つを別々に起動していた間は、`impact` / `context` の `--git` だけで rev-parse を 2 回、review では
/// cochange の prefix にもう 1 回起動していた (Windows では 1 回が数十 ms)。rev-parse は引数の順に
/// 出力するので、1 行目が worktree の判定 (`true` / `false`)、次が prefix (リポジトリのルートでは空行)、
/// 成功時の最後の行がコミットになる。base を解決できなければ `--quiet` で何も足さずに終了コード 1 で
/// 終わり、それまでの 2 行は出る。git 管理外・壊れたリポジトリでは何も出さずに失敗する。
///
/// 判定とエラーの分類は [`is_git_work_tree`] と [`try_resolve_commit_revision`] を続けて呼んだ場合と
/// 同じにする: `false` なら base の結果に関わらず worktree の外。何も出さずに失敗したら stderr で
/// git 管理外とそれ以外のエラーを分ける。`true` で解決できなければ未解決 (unborn かどうかは呼び出し側が
/// 従来どおり [`head_is_unborn`] で確かめる)。prefix は行に分けずに、先頭の判定と末尾のコミットの間を
/// バイト列のまま切り出す (UTF-8 への変換は使う側が従来どおりに行う)。形が合わなければ
/// [`WorkspaceProbe::Unrecognized`]。
fn probe_workspace(dir: &str, revision: &str) -> Result<WorkspaceProbe> {
    let commit_expr = format!("{revision}^{{commit}}");
    let output = crate::git_support::git_command_for_dir(dir)
        .args([
            "rev-parse",
            "--is-inside-work-tree",
            "--show-prefix",
            "--verify",
            "--quiet",
            &commit_expr,
        ])
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| {
            AstroError::new(ErrorCode::InvalidRequest, format!("Failed to run git: {e}"))
        })?;
    let stdout = output.stdout.as_slice();
    if stdout.is_empty() {
        if output.status.success() {
            return Ok(WorkspaceProbe::Unrecognized);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.to_ascii_lowercase().contains("not a git repository") {
            return Ok(WorkspaceProbe::OutsideWorkTree);
        }
        // 壊れた repo / 権限など本物の異常は従来どおりエラー (fail-closed)。
        return Err(AstroError::new(
            ErrorCode::InvalidRequest,
            format!("git rev-parse failed: {stderr}"),
        )
        .into());
    }
    if stdout.starts_with(b"false\n") {
        return Ok(WorkspaceProbe::OutsideWorkTree);
    }
    let Some(rest) = stdout
        .strip_prefix(b"true\n")
        .and_then(|rest| rest.strip_suffix(b"\n"))
    else {
        return Ok(WorkspaceProbe::Unrecognized);
    };
    if !output.status.success() {
        return Ok(if rest.contains(&b'\n') {
            WorkspaceProbe::Unrecognized
        } else {
            WorkspaceProbe::Inside {
                commit: None,
                prefix: rest.to_vec(),
            }
        });
    }
    let Some(split) = rest.iter().rposition(|&b| b == b'\n') else {
        return Ok(WorkspaceProbe::Unrecognized);
    };
    let (prefix, commit) = (&rest[..split], &rest[split + 1..]);
    if !matches!(commit.len(), 40 | 64) || !commit.iter().all(u8::is_ascii_hexdigit) {
        return Ok(WorkspaceProbe::Unrecognized);
    }
    Ok(WorkspaceProbe::Inside {
        commit: Some(String::from_utf8_lossy(commit).into_owned()),
        prefix: prefix.to_vec(),
    })
}

/// 変動する ref を一度だけ解決する。rev-list / show / diff が別々の HEAD を
/// 見ないよう、呼び出し側は返されたコミット ID を全段階へ渡す。
fn try_resolve_commit_revision(dir: &str, revision: &str) -> Result<CommitRevision> {
    let commit_expr = format!("{revision}^{{commit}}");
    let output = crate::git_support::git_command_for_dir(dir)
        .args(["rev-parse", "--verify", "--quiet", &commit_expr])
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| {
            AstroError::new(ErrorCode::InvalidRequest, format!("Failed to run git: {e}"))
        })?;
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success()
        || !matches!(commit.len(), 40 | 64)
        || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok(CommitRevision::Unresolved);
    }
    Ok(CommitRevision::Resolved(commit))
}

/// HEAD がまだコミットの無いブランチ (unborn) を指しているか。
///
/// `git init` の直後や `git checkout --orphan` の直後は、HEAD が指すブランチの ref がまだ無い。
/// rev-parse の失敗を一律に unborn とみなすと、壊れた HEAD まで黙って skip するので、
/// 次をすべて満たすときだけ真にする。どれかの git が失敗したら偽 (呼び出し側は元のエラーを返す)。
/// - `git symbolic-ref --no-recurse HEAD` が `refs/heads/` の名前を返す。detached HEAD は対象外で、
///   symref の連鎖はたどらず直接の参照先だけを見る
/// - その名前が `git check-ref-format` を通る
/// - `git show-ref --exists` が「ref が無い」(終了コード 2) を返す。存在しないオブジェクトを指す
///   ref は 0、内容の壊れた ref は 1 になるので unborn と区別できる。`--exists` は git 2.43 以降で、
///   それより前の git では偽になる (従来どおりエラー)
///
/// `.git/HEAD` や ref のファイルを直接読まず git に問い合わせるので、reftable や linked worktree
/// でも同じ判定になる。
fn head_is_unborn(dir: &str) -> bool {
    use std::ffi::OsStr;

    let run = |args: &[&OsStr]| {
        crate::git_support::git_command_for_dir(dir)
            .args(args)
            .current_dir(dir)
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .ok()
    };
    let Some(head) = run(&["symbolic-ref", "--quiet", "--no-recurse", "HEAD"].map(OsStr::new))
    else {
        return false;
    };
    if !head.status.success() {
        return false;
    }
    // ref 名には空白を含めうるので trim しない。出力の終端の改行だけを除く。
    let Some(name) = head.stdout.strip_suffix(b"\n") else {
        return false;
    };
    let name = name.strip_suffix(b"\r").unwrap_or(name);
    if !name.starts_with(b"refs/heads/") {
        return false;
    }
    let Some(reference) = git_ref_name_arg(name) else {
        return false;
    };
    if !run(&[OsStr::new("check-ref-format"), &reference]).is_some_and(|out| out.status.success()) {
        return false;
    }
    run(&[OsStr::new("show-ref"), OsStr::new("--exists"), &reference])
        .is_some_and(|out| out.status.code() == Some(2))
}

/// git が出力した ref 名を、そのまま git の引数に戻せる形にする。Unix の ref 名は UTF-8 とは
/// 限らない (`refs/heads/topic-\xff` も有効な名前) ので、バイト列のまま渡す。
#[cfg(unix)]
fn git_ref_name_arg(name: &[u8]) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt;
    Some(std::ffi::OsStr::from_bytes(name).to_os_string())
}

/// Windows のコマンド引数は Unicode なので、UTF-8 として読める名前だけを扱う。
#[cfg(not(unix))]
fn git_ref_name_arg(name: &[u8]) -> Option<std::ffi::OsString> {
    std::str::from_utf8(name).ok().map(std::ffi::OsString::from)
}

/// 経路A (context / impact / review / dead-code) の diff 入力ソースを **解決のみ** 行う。
/// 優先順は inline (`--diff`) → `--diff-file` → `--git`。どれも指定されなければ `NotRequested`
/// を返し、stdin 読み取り / 全体走査への振り分けは各 handler の責務として残す
/// (context/review=stdin、impact=該当なし、dead-code=全体走査)。
/// `--diff-file` は 100MB 上限 (`read_file_to_string_limited`) 付きで読む。
pub(crate) enum DiffSourceResolution {
    Diff {
        diff: String,
        /// `--git` 経路で合成対象外にした未追跡ファイルの打ち切り情報。
        /// inline (`--diff`) / `--diff-file` は明示範囲を尊重するため常に空。
        truncations: Vec<TruncationInfo>,
        /// `--git` 入力だけ Some。明示 diff の既存 base 解決規則は維持する。
        base_commit: Option<String>,
        /// `--git` 入力で、差分の取得と同じ rev-parse で取れた `dir` の prefix
        /// ([`GitDiffInput::Diff`] の同名フィールド)。
        workspace_prefix: Option<Vec<u8>>,
    },
    Skipped(SkipInfo),
    NotRequested,
}

pub(crate) fn resolve_diff_source(
    dir: &str,
    inline: Option<&str>,
    file: Option<&str>,
    git: bool,
    base: Option<&str>,
    staged: bool,
) -> Result<DiffSourceResolution> {
    if let Some(d) = inline {
        Ok(DiffSourceResolution::Diff {
            diff: d.to_string(),
            truncations: Vec::new(),
            base_commit: None,
            workspace_prefix: None,
        })
    } else if let Some(df) = file {
        Ok(DiffSourceResolution::Diff {
            diff: read_file_to_string_limited(df, MAX_INPUT_SIZE)?,
            truncations: Vec::new(),
            base_commit: None,
            workspace_prefix: None,
        })
    } else if git {
        match resolve_git_diff(dir, base, staged)? {
            GitDiffInput::Diff {
                diff,
                truncations,
                base_commit,
                workspace_prefix,
            } => Ok(DiffSourceResolution::Diff {
                diff,
                truncations,
                base_commit: Some(base_commit),
                workspace_prefix,
            }),
            GitDiffInput::Skipped(skip) => Ok(DiffSourceResolution::Skipped(skip)),
        }
    } else {
        Ok(DiffSourceResolution::NotRequested)
    }
}

/// `resolve_diff_source` が返す diff の new 側がどこにあるか。
///
/// 優先順位は `resolve_diff_source` と同じ (inline → `--diff-file` → `--git`) で、
/// `--git --staged` の diff (`git diff --cached <base>`) のときだけ new 側が index になる。
/// それ以外 (作業ツリーとの diff・利用者が渡した diff) は作業ツリー。
pub(crate) fn diff_new_side(
    inline: Option<&str>,
    file: Option<&str>,
    git: bool,
    staged: bool,
) -> crate::models::impact::DiffNewSide {
    use crate::models::impact::DiffNewSide;
    if inline.is_none() && file.is_none() && git && staged {
        DiffNewSide::Index
    } else {
        DiffNewSide::WorkingTree
    }
}

/// 未追跡合成の打ち切り情報を捨てて diff だけ返す従来インタフェース。
/// 打ち切りを結果に載せる必要がない呼び出し元 (cochange の blame source 解決など) 用。
pub fn run_git_diff(dir: &str, base: &str, staged: bool) -> Result<String> {
    run_git_diff_collecting_truncations(dir, base, staged, &mut Vec::new())
}

/// review が再試行できる short read。元の AstroError の分類と表示を context 内に保つ。
#[derive(Debug)]
pub(crate) struct GitDiffShortRead(String);

impl std::fmt::Display for GitDiffShortRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn run_git_diff_collecting_truncations(
    dir: &str,
    base: &str,
    staged: bool,
    truncations: &mut Vec<TruncationInfo>,
) -> Result<String> {
    run_git_diff_with_extension_proof(dir, base, staged, truncations, None).map(|(diff, _)| diff)
}

pub(in crate::commands) fn run_git_diff_with_extension_proof(
    dir: &str,
    base: &str,
    staged: bool,
    truncations: &mut Vec<TruncationInfo>,
    replay: Option<&TsExtensionProof>,
) -> Result<(String, TsExtensionProof)> {
    let target = if staged {
        DiffTarget::Index
    } else {
        DiffTarget::Worktree
    };
    read_git_diff(dir, base, target, truncations, replay)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffTarget {
    Index,
    Worktree,
    StagedReviewCheck,
}

/// staged review の前後で作業ツリーの変化だけを調べる。未追跡は index の解析入力には含まれない。
pub(super) fn worktree_for_staged_review(dir: &str, base: &str) -> Result<String> {
    read_git_diff(
        dir,
        base,
        DiffTarget::StagedReviewCheck,
        &mut Vec::new(),
        None,
    )
    .map(|(diff, _)| diff)
}

fn read_git_diff(
    dir: &str,
    base: &str,
    target: DiffTarget,
    truncations: &mut Vec<TruncationInfo>,
    replay: Option<&TsExtensionProof>,
) -> Result<(String, TsExtensionProof)> {
    let staged = target == DiffTarget::Index;
    validate_git_revision(base, "--base")?;
    // git config `diff.renames` がユーザー環境で無効化されていても rename を検出できるよう、
    // 明示的に `--find-renames` を指定する。ファイル rename が api.rm/api.add の誤発報源に
    // なるため、astro-sight 側で強制しておく。
    // core.quotepath=off: 非 ASCII ファイル名が 8 進クォート (`--- "a/\346..."`) で出力されると
    // parse_unified_diff がヘッダを認識できず、hunk が直前ファイルへ誤帰属する。
    // --relative: diff ヘッダのパスを `dir` 相対に揃える。astro-sight の内部パス規約は
    // 一貫して `dir` 相対 (参照 index / `Path::new(dir).join(..)` のファイル読み込み /
    // `git ls-files` 由来の未追跡パス / JSON 出力) だが、git diff だけが既定で
    // リポジトリルート相対を返すため、`--dir` がサブディレクトリのとき同一レコード内で
    // 基準が混ざる (`api.moved` の `from` = ルート相対 / `to` = dir 相対で `to` が実在しない
    // パスになる。Issue 2026-08-05-moved-name-only-match-and-path-mismatch)。
    // `--dir` = リポジトリルートなら prefix が空なので従来と完全に同一の出力になる。
    // 利用者の git 設定 (接頭辞 / 外部 diff / 色 / textconv) で出力形式が変わらないよう固定する
    // (`GIT_DIFF_PARSEABLE_OUTPUT_ARGS` の doc 参照)。
    let mut args = vec![
        "-c".to_string(),
        "core.quotepath=off".to_string(),
        "diff".to_string(),
        "--relative".to_string(),
        "--find-renames".to_string(),
    ];
    args.extend(
        crate::git_support::GIT_DIFF_PARSEABLE_OUTPUT_ARGS
            .iter()
            .map(|arg| arg.to_string()),
    );
    let snapshot_tree = crate::git_support::index_snapshot_tree(dir);
    if staged && snapshot_tree.is_none() {
        args.push("--cached".to_string());
    }
    args.push(base.to_string());
    if let Some(tree) = snapshot_tree {
        args.push(tree);
    }

    let mut child = crate::git_support::git_command_for_dir(dir)
        .args(&args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            AstroError::new(ErrorCode::InvalidRequest, format!("Failed to run git: {e}"))
        })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Failed to capture git diff stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Failed to capture git diff stderr"))?;

    let stdout_handle = std::thread::spawn(move || {
        // 子プロセスのパイプは上限超過後も読み捨てて、wait() の詰まりを防ぐ。
        read_bytes_limited_and_drain(stdout, MAX_INPUT_SIZE, "git diff output")
    });
    let stderr_handle = std::thread::spawn(move || {
        read_bytes_limited_and_drain(stderr, MAX_INPUT_SIZE, "git diff stderr")
    });

    let status = child.wait()?;
    let stdout_bytes = stdout_handle
        .join()
        .map_err(|_| anyhow!("Failed to join git diff stdout reader"))??;
    let stderr_bytes = stderr_handle
        .join()
        .map_err(|_| anyhow!("Failed to join git diff stderr reader"))??;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let error: anyhow::Error = AstroError::new(
            ErrorCode::InvalidRequest,
            format!("git diff failed: {stderr}"),
        )
        .into();
        return Err(
            if stderr
                .lines()
                .any(|line| line.starts_with("error: short read while indexing "))
            {
                let marker = GitDiffShortRead(error.to_string());
                error.context(marker)
            } else {
                error
            },
        );
    }

    let mut diff = String::from_utf8(stdout_bytes).map_err(|e| {
        AstroError::new(
            ErrorCode::InvalidRequest,
            format!("git diff output is not valid UTF-8: {e}"),
        )
    })?;

    // unstaged (`--git`、非 `--staged`) では未追跡の新規ソースファイルを「全行追加の
    // 新規ファイル」として diff に合成する。git diff は仕様上 untracked を出力しないため、
    // これを入れないと「同一作業で作成した未追跡 sibling への参照」が impact/context/review で
    // 「diff 外の未解決影響」と誤報される (ファイル分割リファクタで高頻度)。
    // staged / `--diff` / `--diff-file` 経路は対象外 (それぞれ明示された範囲を尊重する)。
    if !staged {
        let untracked = collect_untracked_source_files(dir, target, truncations)?;
        append_untracked_added_diffs(&mut diff, &untracked, truncations);
    }
    let proof = ts_extensions::normalize(dir, base, staged, &mut diff, replay, truncations);
    Ok((diff, proof))
}

/// unstaged 解析用に未追跡の新規ソースファイルを diff に合成する (rename-aware)。
/// git diff の生成責務に閉じることで、これを経由する context / impact / review / dead-code が
/// 同一の変更範囲を見る。
/// - `git ls-files --others --exclude-standard -z` で .gitignore 除外済みの未追跡を列挙
/// - diff 内の削除ファイルと未追跡を high-confidence な rename と判定できれば、削除 block を
///   除去して `Modified{old_path,new_path}` diff に正規化する (A1)。これにより commit 済み
///   rename (git --find-renames で Modified 処理) と未コミット rename の api_changes が一致する。
/// - 残りの未追跡は従来通り「全行追加の新規ファイル」として合成する
/// - 100MB 上限 (MAX_INPUT_SIZE) を超えたら打ち切り (既存 git diff と合算)
fn append_untracked_added_diffs(
    diff: &mut String,
    untracked: &[UntrackedSourceFile],
    truncations: &mut Vec<TruncationInfo>,
) {
    if untracked.is_empty() {
        return;
    }

    // rename 検出: diff 内の削除候補と未追跡を high-confidence pair に対応付ける。
    let deleted = collect_deleted_rename_candidates(diff);
    let pairs = pair_untracked_renames(&deleted, untracked);

    // 採用 pair をサイズ予測し、上限内のみ反映する。上限超過 pair は削除 block も Modified も
    // 触らず元の Deleted+Added を残す (削除 block 除去後に Modified 合成途中で打ち切ると
    // api.rm が消える fail-open になるため、予測してから一括反映する)。synth=None は内容同一
    // rename で、削除 block 除去のみ行い Modified を合成しない (commit 済みの hunkless 100%
    // rename と一致させ dead-code / cochange の乖離を防ぐ)。
    // 取り込み上限超過の未追跡は rename 相手としてだけ使い、中身 (Modified diff) は合成しない。
    let oversized_untracked: std::collections::HashSet<&str> = untracked
        .iter()
        .filter(|u| u.oversized)
        .map(|u| u.rel_path.as_str())
        .collect();
    let mut projected = diff.len();
    let mut planned: Vec<(&UntrackedRenamePair, Option<String>)> = Vec::new();
    for pair in &pairs {
        // 上限超過ファイルへの rename は削除 block 除去のみ (synth=None) にして
        // 「rename は認識するが中身は見ない」挙動にする。除外して deleted を残すと
        // 旧ファイルの全 exported symbol が api.rm / rm_dead に流れ込む。
        let synth = if oversized_untracked.contains(pair.new_path.as_str()) {
            None
        } else {
            synthesize_modified_file_diff(
                &pair.old_path,
                &pair.new_path,
                &pair.old_source,
                &pair.new_source,
            )
        };
        let synth_len = synth.as_ref().map_or(0, String::len);
        let next = projected
            .saturating_sub(pair.block_text.len())
            .saturating_add(synth_len);
        if next > MAX_INPUT_SIZE {
            continue;
        }
        projected = next;
        planned.push((pair, synth));
    }

    // 採用 pair の削除 block を除去し、内容差分ありの場合のみ Modified diff を追加する。
    // block_text の find が成功した時だけ処理し、失敗時は Deleted を残す (Deleted と Modified の
    // 二重入力を避ける fail-closed)。
    let paired_untracked: std::collections::HashSet<&str> =
        planned.iter().map(|(p, _)| p.new_path.as_str()).collect();
    for (pair, synth) in &planned {
        if let Some(pos) = diff.find(&pair.block_text) {
            diff.replace_range(pos..pos + pair.block_text.len(), "");
            match synth {
                Some(s) => diff.push_str(s),
                // 内容が同じ rename は、commit 済みの rename (`git diff -M`) と同じく hunk の無い
                // rename の見出しにする (`parse_hunkless_renames` が拾う。Issue #287)。中身を
                // 読まなかった上限超過のファイルは、同じ内容と言えないので見出しも出さない。
                None if !oversized_untracked.contains(pair.new_path.as_str()) => {
                    diff.push_str(&hunkless_rename_header(&pair.old_path, &pair.new_path));
                }
                None => {}
            }
        }
    }

    append_unpaired_untracked_diffs(
        diff,
        untracked,
        &paired_untracked,
        MAX_INPUT_SIZE,
        truncations,
    );
}

fn append_unpaired_untracked_diffs(
    diff: &mut String,
    untracked: &[UntrackedSourceFile],
    paired_untracked: &std::collections::HashSet<&str>,
    limit: usize,
    truncations: &mut Vec<TruncationInfo>,
) {
    // rename 済みと個別上限で申告済みのファイルは、残りの件数にも含めない。
    let mut additions = untracked
        .iter()
        .filter(|u| !u.oversized && !paired_untracked.contains(u.rel_path.as_str()));
    while let Some(u) = additions.next() {
        let synth = synthesize_added_file_diff(&u.rel_path, &u.content);
        let total = diff.len().saturating_add(synth.len());
        if total <= limit {
            diff.push_str(&synth);
            continue;
        }

        // 上限を超えたファイル以降は合成せず、拡張子ごとに件数と先頭 3 件を残す。
        let mut omitted = std::collections::BTreeMap::<String, (usize, Vec<String>)>::new();
        for file in std::iter::once(u).chain(additions) {
            let ext = camino::Utf8Path::new(&file.rel_path)
                .extension()
                .unwrap_or_default()
                .to_lowercase();
            let (count, examples) = omitted.entry(ext).or_default();
            *count += 1;
            if examples.len() < 3 {
                examples.push(file.rel_path.clone());
            }
        }
        for (extension, (count, examples)) in omitted {
            truncations.push(TruncationInfo::untracked_diff_size_limit(
                extension, count, examples, total, limit,
            ));
        }
        break;
    }
}

/// 未追跡な新規ソースファイル (rename 先候補)。
struct UntrackedSourceFile {
    rel_path: String,
    content: String,
    /// 取り込み上限 (`MAX_UNTRACKED_FILE_SIZE` / `MAX_UNTRACKED_FILE_LINES`) 超過。
    ///
    /// 合成 diff には**中身を一切入れない**が、rename ペアリングの相手としては残す。
    /// 除外して deleted 側だけを残すと「巨大ファイルを rename しただけ」で旧ファイルの
    /// 全 exported symbol が api.rm / rm_dead に流れ込む (実測 5,001 シンボル / 135KB の
    /// hook 出力)。ペア成立時は削除 block の除去だけ行い Modified も合成しないため
    /// 「rename は認識するが中身は見ない」挙動になる。
    oversized: bool,
}

/// 未追跡ファイル 1 個あたりの取り込みサイズ上限。
///
/// これを超える未追跡ファイルは合成 diff に含めない。手書きソースで単一ファイルが
/// 256KB / 5,000 行を超えるのは稀で、超えるものは大半が生成物 (コード生成器の出力 /
/// 巨大 fixture / ダンプ) である。生成物の全 exported symbol が api.add 候補になると
/// `detect_api_changes` の Phase 0 が数万 name を ApiRefIndex に渡し、review が数十分
/// かかって Stop hook がタイムアウトする (実測: 未追跡 22,000 `pub fn` で 1.75 秒 →
/// 10 分超。Issue 2026-08-04-review-git-untracked-huge-file-blowup)。
///
/// tracked ファイルには適用しない: commit / add 済みは意図的にレビュー対象に入れたものと
/// 見なせる。未追跡は「まだ add していない」= コミット対象か不明で、巨大なら生成物の
/// 可能性が高い。`append_untracked_added_diffs` 自体が既に「unstaged のみ / staged や
/// `--diff-file` は対象外」という非対称を持っており、その延長にある。
pub(crate) const MAX_UNTRACKED_FILE_SIZE: usize = 256 * 1024;
/// 未追跡ファイル 1 個あたりの取り込み行数上限 (`MAX_UNTRACKED_FILE_SIZE` と OR 条件)。
/// 1 行が短い生成コードはサイズ上限に達しないまま数万シンボルを持ちうるため、行数でも切る。
pub(crate) const MAX_UNTRACKED_FILE_LINES: usize = 5_000;

/// 言語を判定できる未追跡の通常ファイルを読み込む。
///
/// 取り込み上限 (`MAX_UNTRACKED_FILE_SIZE` / `MAX_UNTRACKED_FILE_LINES`) を超えたファイルは
/// `truncations` に理由付きで記録する (No silent caps: 解析対象から外したことを出力に残す)。
fn collect_untracked_source_files(
    dir: &str,
    target: DiffTarget,
    truncations: &mut Vec<TruncationInfo>,
) -> Result<Vec<UntrackedSourceFile>> {
    let untracked = list_untracked_files(dir, truncations)?;
    let mut out = Vec::new();
    for rel_path in untracked {
        // パスにNUL/改行を含むものは合成 diff を壊すため除外 (ls-files -z 由来では稀)。
        // TAB も除外する: diff ヘッダの解析は最初の TAB 以降を落とす (git が空白入りパスの
        // 行末に付ける TAB の除去、`strip_header_path`) ため、TAB 入りのパスは別名に化ける。
        // 追跡済みファイルでも TAB 入りのパスは git が C 形式でクォートし解析対象外になるので、
        // 未追跡の合成だけを通すと扱いが食い違う。
        if rel_path.contains('\n') || rel_path.contains('\r') || rel_path.contains('\t') {
            continue;
        }
        // 言語判定できないファイル (バイナリ / 非ソース) は impact 解析対象外なので含めない。
        let utf8_path = camino::Utf8Path::new(&rel_path);
        if crate::language::LangId::from_path(utf8_path).is_err() {
            continue;
        }
        let content = match read_untracked_source_file(dir, &rel_path, truncations) {
            Ok(Some(content)) if !content.is_empty() => content,
            Ok(_) => continue,
            // index の内容は未追跡に依存しない。変化の照合には従来どおり読めたものだけを使う。
            Err(_) if target == DiffTarget::StagedReviewCheck => continue,
            Err(e) => {
                anyhow::bail!(AstroError::new(
                    ErrorCode::IoError,
                    format!("failed to read untracked source {rel_path}: {e}"),
                ));
            }
        };
        // 取り込み上限超過は「解析対象から外した」ことを記録する。リストからは落とさず
        // `oversized` で印を付けるだけにするのは、rename ペアリングの相手として残すため
        // (詳細は `UntrackedSourceFile::oversized`)。
        let size = content.len();
        let mut oversized = size > MAX_UNTRACKED_FILE_SIZE;
        if oversized {
            truncations.push(TruncationInfo::untracked_file_too_large(
                &rel_path,
                "size",
                size,
                MAX_UNTRACKED_FILE_SIZE,
            ));
        }
        // 1 行が短い生成コードはサイズ上限に達しないまま数万シンボルを持つため行数でも切る。
        // サイズ超過で既に報告済みなら二重報告しない。
        if !oversized {
            let lines = content.lines().count();
            if lines > MAX_UNTRACKED_FILE_LINES {
                truncations.push(TruncationInfo::untracked_file_too_large(
                    &rel_path,
                    "lines",
                    lines,
                    MAX_UNTRACKED_FILE_LINES,
                ));
                oversized = true;
            }
        }
        out.push(UntrackedSourceFile {
            rel_path,
            content,
            oversized,
        });
    }
    Ok(out)
}

fn read_untracked_source_file(
    dir: &str,
    rel_path: &str,
    truncations: &mut Vec<TruncationInfo>,
) -> Result<Option<String>> {
    let full = std::path::Path::new(dir).join(rel_path);
    let meta = std::fs::symlink_metadata(&full)?;
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    // 読み込み上限を超えたものは rename の候補にも使わない。
    if meta.len() > MAX_INPUT_SIZE as u64 {
        truncations.push(TruncationInfo::untracked_file_too_large(
            rel_path,
            "size",
            usize::try_from(meta.len()).unwrap_or(usize::MAX),
            MAX_UNTRACKED_FILE_SIZE,
        ));
        return Ok(None);
    }
    let file = std::fs::File::open(full)?;
    let bytes = super::common::read_bytes_limited(file, MAX_INPUT_SIZE, rel_path)?;
    Ok(Some(String::from_utf8(bytes)?))
}

/// rename ペア検出用の削除ファイル候補。元 diff 内の block 原文を保持し、ペア成立時に
/// その block を diff から除去する。
struct DeletedRenameCandidate {
    old_path: String,
    old_source: Vec<u8>,
    block_text: String,
}

/// diff を `diff --git` 行単位の file block に分割する (各 block は次の `diff --git` または
/// 末尾までの原文)。
fn split_into_file_blocks(diff: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            blocks.push(std::mem::take(&mut current));
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

/// diff 内の削除ファイル (new_path == /dev/null) を候補として収集する。各 block を
/// parse_unified_diff にかけ、削除ファイルの旧ソース (deleted_old_source) を得る。
fn collect_deleted_rename_candidates(diff: &str) -> Vec<DeletedRenameCandidate> {
    let mut out = Vec::new();
    for block in split_into_file_blocks(diff) {
        let files = crate::engine::diff::parse_unified_diff(&block);
        // 1 block = 1 ファイル diff が前提。複数や 0 件の異常 block は安全側で skip。
        if files.len() != 1 {
            continue;
        }
        let df = &files[0];
        if df.new_path == "/dev/null"
            && let Some(src) = &df.deleted_old_source
            && !src.is_empty()
        {
            out.push(DeletedRenameCandidate {
                old_path: df.old_path.clone(),
                old_source: src.clone(),
                block_text: block,
            });
        }
    }
    out
}

/// high-confidence rename ペア。
struct UntrackedRenamePair {
    old_path: String,
    new_path: String,
    old_source: Vec<u8>,
    new_source: String,
    block_text: String,
}

/// 削除候補と未追跡を内容類似度でペアリングする。構造 gate (同一言語・サイズ比・exported
/// symbol 集合一致) を通る (deleted, untracked) エッジのうち、**両端とも degree 1** の
/// 一意対応のみ採用する (ambiguous は fail-closed で pair しない)。
///
/// exported symbol の抽出 (tree-sitter parse) は per-file の `RenameFacts` として
/// D+U 回だけ事前計算する。旧実装は D×U の全組合せで gate 内フルパースしており、
/// ディレクトリ移動 (D=U=200) で数万回の再パースが起きていた。edges 列挙は facts の
/// 比較のみで、出力 (採用ペア) は旧実装と完全一致する。
fn pair_untracked_renames(
    deleted: &[DeletedRenameCandidate],
    untracked: &[UntrackedSourceFile],
) -> Vec<UntrackedRenamePair> {
    // Phase 1: per-file facts を 1 回ずつ計算する。相手側集合に同じ言語が無い
    // ファイルは言語 gate で必ず落ちるため、exported symbol の parse 自体を省く。
    // (言語は高々十数種なので Vec + 線形 contains で十分)
    let mut d_langs: Vec<crate::language::LangId> = deleted
        .iter()
        .filter_map(|d| crate::language::LangId::from_path(camino::Utf8Path::new(&d.old_path)).ok())
        .collect();
    d_langs.dedup();
    let mut u_langs: Vec<crate::language::LangId> = untracked
        .iter()
        .filter_map(|u| crate::language::LangId::from_path(camino::Utf8Path::new(&u.rel_path)).ok())
        .collect();
    u_langs.dedup();
    let d_facts: Vec<Option<RenameFacts>> = deleted
        .iter()
        .map(|d| rename_facts(&d.old_path, &d.old_source, &u_langs))
        .collect();
    let u_facts: Vec<Option<RenameFacts>> = untracked
        .iter()
        .map(|u| rename_facts(&u.rel_path, u.content.as_bytes(), &d_langs))
        .collect();

    // Phase 2: 構造 gate を通るエッジを facts の比較だけで収集。
    let mut edges: Vec<(usize, usize)> = Vec::new();
    for (di, df) in d_facts.iter().enumerate() {
        let Some(df) = df else { continue };
        for (ui, uf) in u_facts.iter().enumerate() {
            let Some(uf) = uf else { continue };
            if rename_facts_gate_passes(df, uf) {
                edges.push((di, ui));
            }
        }
    }
    // 両端の degree を数え、1:1 対応のエッジのみ採用 (ambiguous は fail-closed で除外)。
    let mut d_degree = vec![0usize; deleted.len()];
    let mut u_degree = vec![0usize; untracked.len()];
    for &(di, ui) in &edges {
        d_degree[di] += 1;
        u_degree[ui] += 1;
    }
    let mut pairs = Vec::new();
    for &(di, ui) in &edges {
        if d_degree[di] == 1 && u_degree[ui] == 1 {
            let d = &deleted[di];
            let u = &untracked[ui];
            pairs.push(UntrackedRenamePair {
                old_path: d.old_path.clone(),
                new_path: u.rel_path.clone(),
                old_source: d.old_source.clone(),
                new_source: u.content.clone(),
                block_text: d.block_text.clone(),
            });
        }
    }
    pairs
}

/// rename gate 用の per-file facts。exported symbol の抽出はファイルごとに 1 回だけ行う。
struct RenameFacts {
    lang: crate::language::LangId,
    size: usize,
    exports: Option<Vec<(String, String, String)>>,
}

/// per-file の rename gate facts を計算する。言語判定できないファイルは gate 候補外
/// なので `None`。相手側集合 (`peer_langs`) に同じ言語が無ければ言語 gate で必ず
/// 落ちるため、exported symbol の parse を省略する (その場合 exports は参照されない)。
fn rename_facts(
    path: &str,
    source: &[u8],
    peer_langs: &[crate::language::LangId],
) -> Option<RenameFacts> {
    let lang = crate::language::LangId::from_path(camino::Utf8Path::new(path)).ok()?;
    let exports = if peer_langs.contains(&lang) {
        crate::commands::api_changes::extract_exported_symbols_from_source(path, source)
    } else {
        None
    };
    Some(RenameFacts {
        lang,
        size: source.len(),
        exports,
    })
}

/// 削除候補と未追跡が high-confidence rename pair か判定する構造 gate。
/// - 同一言語 (拡張子由来)
/// - サイズ比 2 倍以内
/// - exported symbol 集合 ((name,kind,signature)) が一致し非空
fn rename_facts_gate_passes(d: &RenameFacts, u: &RenameFacts) -> bool {
    if d.lang != u.lang {
        return false;
    }
    if !size_ratio_ok(d.size, u.size) {
        return false;
    }
    exported_symbols_match(&d.exports, &u.exports)
}

/// 2 ファイルのサイズ比が 2 倍以内か (どちらも非空)。
fn size_ratio_ok(a: usize, b: usize) -> bool {
    if a == 0 || b == 0 {
        return false;
    }
    let (min, max) = if a < b { (a, b) } else { (b, a) };
    max <= min.saturating_mul(2)
}

/// exported symbol 集合 ((name,kind,signature)) が完全一致し非空か。内容ほぼ同一の rename を
/// 高信頼で検出する。signature が変わると集合が一致せず gate を通らない (fail-closed:
/// pair しないと Deleted+Added のまま = api.rm が残る保守側に倒れる)。
fn exported_symbols_match(
    a: &Option<Vec<(String, String, String)>>,
    b: &Option<Vec<(String, String, String)>>,
) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return false;
    }
    let sa: std::collections::HashSet<&(String, String, String)> = a.iter().collect();
    let sb: std::collections::HashSet<&(String, String, String)> = b.iter().collect();
    // 重複シンボル (multiset、overload 等で同名同 signature が複数) は high-confidence rename の
    // 根拠として曖昧なので落とす (set 化で要素数が減る = 重複あり)。
    if sa.len() != a.len() || sb.len() != b.len() {
        return false;
    }
    sa == sb
}

/// rename を `Modified{old_path,new_path}` diff として合成する。共通 prefix/suffix を
/// context、中間を `-`/`+` にした 1 hunk を作る (full replacement を避けて impact の過剰
/// 検出を抑える)。内容同一 (100% rename) は commit 済みの hunkless rename (git -M) と同様、
/// 解析対象 hunk を作らず `None` を返す。削除 block は呼び出し側で除去済みなので、Modified を
/// 合成しないことで api_changes だけでなく dead-code / cochange も commit 済みと一致する。
/// 内容が同じ rename の、hunk の無い見出し (`git diff -M` の 100% の rename と同じ形)。
fn hunkless_rename_header(old_path: &str, new_path: &str) -> String {
    format!(
        "diff --git a/{old_path} b/{new_path}\nsimilarity index 100%\nrename from {old_path}\nrename to {new_path}\n"
    )
}

fn synthesize_modified_file_diff(
    old_path: &str,
    new_path: &str,
    old_source: &[u8],
    new_source: &str,
) -> Option<String> {
    let old_text = String::from_utf8_lossy(old_source);
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_source.lines().collect();

    if old_lines == new_lines {
        return None;
    }

    let mut out = String::new();
    out.push_str(&format!("diff --git a/{old_path} b/{new_path}\n"));
    out.push_str(&format!("rename from {old_path}\n"));
    out.push_str(&format!("rename to {new_path}\n"));
    out.push_str(&format!("--- a/{old_path}\n"));
    out.push_str(&format!("+++ b/{new_path}\n"));
    out.push_str(&simple_line_diff_hunk(&old_lines, &new_lines));
    Some(out)
}

/// 共通 prefix/suffix を context、中間を `-`/`+` にした 1 hunk を生成する (簡易 line diff)。
/// 内容同一なら全行 context (変更なし) となる。
fn simple_line_diff_hunk(old_lines: &[&str], new_lines: &[&str]) -> String {
    let total_old = old_lines.len();
    let total_new = new_lines.len();
    let mut prefix = 0;
    while prefix < total_old && prefix < total_new && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < total_old - prefix
        && suffix < total_new - prefix
        && old_lines[total_old - 1 - suffix] == new_lines[total_new - 1 - suffix]
    {
        suffix += 1;
    }
    let mut body = String::new();
    body.push_str(&format!("@@ -1,{total_old} +1,{total_new} @@\n"));
    for line in old_lines.iter().take(prefix) {
        body.push(' ');
        body.push_str(line);
        body.push('\n');
    }
    for line in old_lines.iter().take(total_old - suffix).skip(prefix) {
        body.push('-');
        body.push_str(line);
        body.push('\n');
    }
    for line in new_lines.iter().take(total_new - suffix).skip(prefix) {
        body.push('+');
        body.push_str(line);
        body.push('\n');
    }
    for line in new_lines.iter().skip(total_new - suffix) {
        body.push(' ');
        body.push_str(line);
        body.push('\n');
    }
    body
}

/// `git ls-files --others --exclude-standard -z` で未追跡ファイル (gitignore 除外済み) を列挙する。
/// `-z` で NUL 区切り・クォートなしにし、空白/非 ASCII を含むパスも正しく扱う。
/// stdout を NUL 区切りの byte slice 単位で UTF-8 検証し、非 UTF-8 パスは要素ごとに skip する
/// (from_utf8_lossy の置換文字混入を避ける)。
fn list_untracked_files(dir: &str, truncations: &mut Vec<TruncationInfo>) -> Result<Vec<String>> {
    let output = crate::git_support::git_command_for_dir(dir)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .output()
        .map_err(|e| {
            AstroError::new(
                ErrorCode::IoError,
                format!("failed to run git ls-files --others in {dir}: {e}"),
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(AstroError::new(
            ErrorCode::IoError,
            format!(
                "git ls-files --others failed in {dir} ({}): {}",
                output.status,
                stderr.trim()
            ),
        ));
    }
    // Git は .gitignore を読めなくても成功し、除外対象まで列挙する。判定できない一覧は使わない。
    if has_gitignore_access_warning(&output.stderr) {
        truncations.push(TruncationInfo::new(
            None,
            TruncationReason::SourceAnalysisFailed,
            "git ls-files could not read .gitignore, so all untracked files were omitted from the diff"
                .to_string(),
        ));
        return Ok(Vec::new());
    }
    Ok(output
        .stdout
        .split(|&b| b == 0)
        .filter(|seg| !seg.is_empty())
        .filter_map(|seg| std::str::from_utf8(seg).ok())
        .map(|s| s.to_string())
        .collect())
}

fn has_gitignore_access_warning(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).lines().any(|line| {
        line.strip_prefix("warning: unable to access '")
            .and_then(|rest| rest.rsplit_once("': "))
            .is_some_and(|(path, _)| path == ".gitignore" || path.ends_with("/.gitignore"))
    })
}

/// 1 ファイル分の「全行追加の新規ファイル」unified diff を生成する。
/// `parse_unified_diff` は `--- /dev/null` + `+++ b/<path>` + `@@ -0,0 +1,N @@` を新規ファイルと
/// 認識する。`diff --git` / `new file mode` 行はパーサが無視するが、実際の git 出力に合わせて付ける。
fn synthesize_added_file_diff(rel_path: &str, content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = String::new();
    out.push_str(&format!("diff --git a/{rel_path} b/{rel_path}\n"));
    out.push_str("new file mode 100644\n");
    out.push_str("--- /dev/null\n");
    out.push_str(&format!("+++ b/{rel_path}\n"));
    out.push_str(&format!("@@ -0,0 +1,{} @@\n", lines.len()));
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untracked_enumeration_failure_is_not_an_empty_diff() {
        let dir = tempfile::tempdir().unwrap();
        // 壊れた gitfile で git 自身の失敗、存在しない作業ディレクトリで起動失敗を起こす。
        std::fs::write(dir.path().join(".git"), "invalid gitfile\n").unwrap();
        for root in [dir.path().to_path_buf(), dir.path().join("missing")] {
            let result = collect_untracked_source_files(
                root.to_str().unwrap(),
                DiffTarget::Worktree,
                &mut Vec::new(),
            );
            let error = result.err().expect("未追跡の列挙失敗を伝播する");
            let error = error.downcast_ref::<AstroError>().unwrap();
            assert_eq!(error.code, ErrorCode::IoError);
            assert!(error.message.contains("git ls-files"), "{error}");
            assert!(error.message.contains(root.to_str().unwrap()), "{error}");
        }
    }

    #[test]
    fn unpaired_untracked_files_report_diff_size_limit() {
        let source = |path: &str, content: &str| UntrackedSourceFile {
            rel_path: path.to_owned(),
            content: content.to_owned(),
            oversized: false,
        };
        let untracked = [
            source("early.rs", "fn early() {}"),
            source("overflow.rs", "pub fn overflow() -> u32 { 1 }"),
            source("paired.rs", "fn moved() {}"),
            UntrackedSourceFile {
                oversized: true,
                ..source("huge.rs", "")
            },
            source("z.rs", "fn z() {}"),
        ];
        let paired = std::collections::HashSet::from(["paired.rs"]);
        let individual = TruncationInfo::untracked_file_too_large("huge.rs", "lines", 5001, 5000);
        let tracked = "diff --git a/base.rs b/base.rs\n";
        let added = |i: usize| {
            let file = &untracked[i];
            synthesize_added_file_diff(&file.rel_path, &file.content)
        };
        let first = format!("{tracked}{}", added(0));
        let second = format!("{first}{}", added(1));
        let full = format!("{second}{}", added(4));
        for limit in [full.len(), full.len() + 1] {
            let mut diff = tracked.to_owned();
            let mut truncations = vec![individual.clone()];
            append_unpaired_untracked_diffs(
                &mut diff,
                &untracked,
                &paired,
                limit,
                &mut truncations,
            );
            assert_eq!(diff, full);
            assert_eq!(truncations.as_slice(), std::slice::from_ref(&individual));
        }

        let mut diff = tracked.to_owned();
        let mut truncations = Vec::new();
        append_unpaired_untracked_diffs(
            &mut diff,
            &untracked,
            &paired,
            full.len() - 1,
            &mut truncations,
        );
        assert_eq!(diff, second);
        assert_eq!(truncations.len(), 1, "{truncations:?}");
        let detail = truncations[0].detail.as_ref().unwrap();
        assert_eq!(detail.count, 1);
        assert_eq!(detail.examples, ["z.rs"]);

        let mut diff = tracked.to_owned();
        let mut truncations = vec![individual.clone()];
        let limit = second.len() - 1;
        append_unpaired_untracked_diffs(&mut diff, &untracked, &paired, limit, &mut truncations);
        assert_eq!(diff, first);
        assert_eq!(truncations.len(), 2, "{truncations:?}");
        assert_eq!(truncations[0], individual);
        let report = serde_json::to_value(&truncations[1]).unwrap();
        assert_eq!(report["reason"], "untracked_diff_size_limit");
        assert!(truncations[1].message.contains(&second.len().to_string()));
        assert!(truncations[1].message.contains(&limit.to_string()));
        assert_eq!(report["detail"]["count"], 2);
        assert_eq!(
            report["detail"]["examples"],
            serde_json::json!(["overflow.rs", "z.rs"])
        );
    }

    #[test]
    fn untracked_diff_size_limit_groups_extensions() {
        let untracked = ["a.rs", "b.py", "c.RS", "d.rs", "e.rs"].map(|path| UntrackedSourceFile {
            rel_path: path.to_owned(),
            content: "x\n".to_owned(),
            oversized: false,
        });
        let mut diff = String::new();
        let mut truncations = Vec::new();
        append_unpaired_untracked_diffs(
            &mut diff,
            &untracked,
            &Default::default(),
            1,
            &mut truncations,
        );
        assert!(diff.is_empty());
        let reports = serde_json::to_value(&truncations).unwrap();
        assert_eq!(reports.as_array().unwrap().len(), 2);
        assert_eq!(
            reports[0]["detail"],
            serde_json::json!({"extension":"py", "count":1, "examples":["b.py"]})
        );
        assert_eq!(
            reports[1]["detail"],
            serde_json::json!({"extension":"rs", "count":4, "examples":["a.rs","c.RS","d.rs"]})
        );
    }

    #[test]
    fn split_into_file_blocks_splits_by_diff_git_header() {
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\n+d\n";
        let blocks = split_into_file_blocks(diff);
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].starts_with("diff --git a/x"));
        assert!(blocks[1].starts_with("diff --git a/y"));
    }

    #[test]
    fn size_ratio_ok_within_and_beyond_limits() {
        assert!(size_ratio_ok(100, 150));
        assert!(size_ratio_ok(100, 200));
        assert!(!size_ratio_ok(100, 201));
        assert!(!size_ratio_ok(0, 100));
        assert!(!size_ratio_ok(100, 0));
    }

    #[test]
    fn exported_symbols_match_requires_nonempty_set_equality() {
        let a = Some(vec![(
            "foo".to_string(),
            "function".to_string(),
            "sig1".to_string(),
        )]);
        let b = Some(vec![(
            "foo".to_string(),
            "function".to_string(),
            "sig1".to_string(),
        )]);
        assert!(exported_symbols_match(&a, &b));
        let c = Some(vec![(
            "foo".to_string(),
            "function".to_string(),
            "sig2".to_string(),
        )]);
        assert!(!exported_symbols_match(&a, &c), "signature 違いは不一致");
        let empty: Option<Vec<(String, String, String)>> = Some(vec![]);
        assert!(
            !exported_symbols_match(&empty, &empty),
            "空集合同士は弱証拠で不一致"
        );
        assert!(!exported_symbols_match(&None, &b), "None は不一致");
    }

    #[test]
    fn gitignore_access_warning_distinguishes_other_git_diagnostics() {
        assert!(has_gitignore_access_warning(
            b"warning: unable to access '.gitignore': Permission denied\n"
        ));
        assert!(has_gitignore_access_warning(
            b"trace: git ls-files\nwarning: unable to access 'pkg/.gitignore': Permission denied\r\n"
        ));
        assert!(!has_gitignore_access_warning(
            b"trace: warning: unable to access '.gitignore': Permission denied\n\
              warning: unable to access 'pkg/other.gitignore': Permission denied\n"
        ));
    }

    #[test]
    fn simple_line_diff_hunk_identical_content_is_all_context() {
        let lines = vec!["fn foo() {", "    1", "}"];
        let hunk = simple_line_diff_hunk(&lines, &lines);
        assert!(hunk.contains("@@ -1,3 +1,3 @@"));
        assert!(!hunk.contains("\n-"), "内容同一なら削除行なし");
        assert!(!hunk.contains("\n+"), "内容同一なら追加行なし");
    }

    #[test]
    fn simple_line_diff_hunk_change_emits_add_remove_with_context() {
        let old = vec!["fn foo() {", "    1", "}"];
        let new = vec!["fn foo() {", "    2", "}"];
        let hunk = simple_line_diff_hunk(&old, &new);
        assert!(hunk.contains("\n-    1\n"));
        assert!(hunk.contains("\n+    2\n"));
        assert!(hunk.contains("\n fn foo() {\n"), "共通 prefix は context");
        assert!(hunk.contains("\n }\n"), "共通 suffix は context");
    }

    #[test]
    fn pair_untracked_renames_identical_rust_pairs() {
        let src = "pub fn foo(name: &str) -> String {\n    name.to_uppercase()\n}\n";
        let deleted = vec![DeletedRenameCandidate {
            old_path: "src/a.rs".to_string(),
            old_source: src.as_bytes().to_vec(),
            block_text: String::new(),
        }];
        let untracked = vec![UntrackedSourceFile {
            rel_path: "src/b.rs".to_string(),
            content: src.to_string(),
            oversized: false,
        }];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].old_path, "src/a.rs");
        assert_eq!(pairs[0].new_path, "src/b.rs");
    }

    #[test]
    fn pair_untracked_renames_signature_change_not_paired() {
        let old_src = "pub fn foo(name: &str) -> String {\n    name.to_uppercase()\n}\n";
        let new_src = "pub fn foo(name: &str, x: u32) -> String {\n    name.to_uppercase()\n}\n";
        let deleted = vec![DeletedRenameCandidate {
            old_path: "src/a.rs".to_string(),
            old_source: old_src.as_bytes().to_vec(),
            block_text: String::new(),
        }];
        let untracked = vec![UntrackedSourceFile {
            rel_path: "src/b.rs".to_string(),
            content: new_src.to_string(),
            oversized: false,
        }];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert!(
            pairs.is_empty(),
            "signature 違いは pair しない (fail-closed)"
        );
    }

    #[test]
    fn pair_untracked_renames_python_signature_change_not_paired() {
        let old_src = "def foo(name):\n    return name.upper()\n";
        let new_src = "def foo(name, extra):\n    return name.upper()\n";
        let deleted = vec![DeletedRenameCandidate {
            old_path: "src/a.py".to_string(),
            old_source: old_src.as_bytes().to_vec(),
            block_text: String::new(),
        }];
        let untracked = vec![UntrackedSourceFile {
            rel_path: "src/b.py".to_string(),
            content: new_src.to_string(),
            oversized: false,
        }];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert!(pairs.is_empty(), "Python signature 違いも pair しない");
    }

    #[test]
    fn pair_untracked_renames_different_language_not_paired() {
        let deleted = vec![DeletedRenameCandidate {
            old_path: "src/a.rs".to_string(),
            old_source: b"pub fn foo() {}\n".to_vec(),
            block_text: String::new(),
        }];
        let untracked = vec![UntrackedSourceFile {
            rel_path: "src/b.py".to_string(),
            content: "def foo():\n    pass\n".to_string(),
            oversized: false,
        }];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert!(pairs.is_empty(), "異言語は pair しない");
    }

    #[test]
    fn pair_untracked_renames_ambiguous_candidates_not_paired() {
        // 1 deleted に同一シンボルの 2 untracked がマッチ → degree>1 → fail-closed
        let src = "pub fn foo(name: &str) -> String {\n    name.to_uppercase()\n}\n";
        let deleted = vec![DeletedRenameCandidate {
            old_path: "src/a.rs".to_string(),
            old_source: src.as_bytes().to_vec(),
            block_text: String::new(),
        }];
        let untracked = vec![
            UntrackedSourceFile {
                rel_path: "src/b.rs".to_string(),
                content: src.to_string(),
                oversized: false,
            },
            UntrackedSourceFile {
                rel_path: "src/c.rs".to_string(),
                content: src.to_string(),
                oversized: false,
            },
        ];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert!(
            pairs.is_empty(),
            "ambiguous (複数候補) は pair しない (fail-closed)"
        );
    }

    #[test]
    fn synthesize_modified_file_diff_identical_content_returns_none() {
        // 内容同一 (100% rename) は hunkless = None。commit 済みの git -M と一致し、
        // dead-code / cochange の乖離を防ぐ。
        let src = b"pub fn foo() {}\n";
        let result = synthesize_modified_file_diff("a.rs", "b.rs", src, "pub fn foo() {}\n");
        assert!(result.is_none());
    }

    #[test]
    fn synthesize_modified_file_diff_changed_content_returns_some_hunk() {
        let old = b"pub fn foo() {\n    1\n}\n";
        let diff = synthesize_modified_file_diff("a.rs", "b.rs", old, "pub fn foo() {\n    2\n}\n")
            .expect("内容差分ありは Some");
        assert!(diff.contains("--- a/a.rs"));
        assert!(diff.contains("+++ b/b.rs"));
        assert!(diff.contains("\n-    1\n"));
        assert!(diff.contains("\n+    2\n"));
    }

    #[test]
    fn exported_symbols_match_rejects_duplicate_symbols() {
        // overload 等で同名同 signature が複数 → 曖昧として落とす (high-confidence にしない)。
        let dup = Some(vec![
            ("foo".to_string(), "function".to_string(), "sig".to_string()),
            ("foo".to_string(), "function".to_string(), "sig".to_string()),
        ]);
        assert!(!exported_symbols_match(&dup, &dup));
    }

    /// facts 事前計算方式 (O(D+U) parse) でも degree 1:1 とサイズ比 gate の出力は
    /// 旧 O(D×U) parse 実装と一致する (Issue 2026-07-10-untracked-rename-gate-quadratic-parse)。
    /// 同一 exports の deleted 2 × untracked 1 は ambiguous (degree>1) で pair しない。
    #[test]
    fn pair_untracked_renames_ambiguous_degree_not_paired() {
        let src = "pub fn foo(name: &str) -> String {\n    name.to_uppercase()\n}\n";
        let deleted = vec![
            DeletedRenameCandidate {
                old_path: "src/a1.rs".to_string(),
                old_source: src.as_bytes().to_vec(),
                block_text: String::new(),
            },
            DeletedRenameCandidate {
                old_path: "src/a2.rs".to_string(),
                old_source: src.as_bytes().to_vec(),
                block_text: String::new(),
            },
        ];
        let untracked = vec![UntrackedSourceFile {
            rel_path: "src/b.rs".to_string(),
            content: src.to_string(),
            oversized: false,
        }];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert!(pairs.is_empty(), "degree>1 は fail-closed で pair しない");
    }

    /// 相手側に同一言語が無いファイルは言語 gate で落ちる (facts の exports parse は
    /// 省略されるが結果は不変)。
    #[test]
    fn pair_untracked_renames_language_mismatch_not_paired() {
        let rust_src = "pub fn foo() -> bool {\n    true\n}\n";
        let py_src = "def foo():\n    return True\n";
        let deleted = vec![DeletedRenameCandidate {
            old_path: "src/a.rs".to_string(),
            old_source: rust_src.as_bytes().to_vec(),
            block_text: String::new(),
        }];
        let untracked = vec![UntrackedSourceFile {
            rel_path: "src/b.py".to_string(),
            content: py_src.to_string(),
            oversized: false,
        }];
        let pairs = pair_untracked_renames(&deleted, &untracked);
        assert!(pairs.is_empty(), "言語不一致は pair しない");
    }
}
