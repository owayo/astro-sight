//! 明示的に指定されたコンパイラの記録を、同じ Git スナップショットにだけ適用する。

use crate::engine::bounded_read::read_input_file;
use crate::git_support::git_command_for_dir;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io::Read;
use std::path::{Component, Path};
use tree_sitter::Point;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RustTypeEvidenceScope {
    pub compiler: String,
    pub target: String,
    pub package: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "target_name"
    )]
    pub binary: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "target_name"
    )]
    pub library: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_hashes: Option<LibraryHashes>,
    pub features: Vec<String>,
    pub profile: String,
    #[serde(default)]
    pub cargo_configs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub build_inputs: BTreeMap<String, String>,
    #[serde(flatten)]
    pub settings: BTreeMap<String, serde_json::Value>,
}

// キーの省略だけを未選択とし、明示された null や空の名前を拒否する。
fn target_name<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<String>, D::Error> {
    let name = String::deserialize(value)?;
    if name.is_empty() {
        return Err(serde::de::Error::custom("empty Cargo target name"));
    }
    Ok(Some(name))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryHashes {
    old: String,
    new: String,
    cargo_lock_sha256: String,
    old_thir_sha256: String,
    new_thir_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    schema: u32,
    base_commit: String,
    worktree_sha256: String,
    scope: RustTypeEvidenceScope,
    sites: Vec<Site>,
    #[serde(default)]
    bindings: Vec<BindingSite>,
}

impl Export {
    fn check_semantic_scope(&self) -> Result<()> {
        match (&self.scope.library, &self.scope.library_hashes) {
            (Some(library), Some(hashes)) => {
                let digest =
                    |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
                ensure!(
                    self.scope.binary.is_none()
                        && rustc_identifier(library)
                        && digest(&hashes.old, 32)
                        && digest(&hashes.new, 32)
                        && digest(&hashes.cargo_lock_sha256, 64)
                        && digest(&hashes.old_thir_sha256, 64)
                        && digest(&hashes.new_thir_sha256, 64)
                        && self.sites.is_empty()
                        && self
                            .bindings
                            .iter()
                            .all(|b| b.old.role == BindingRole::DataArgument
                                && b.old
                                    .owner
                                    .split_once('[')
                                    .is_some_and(|(name, _)| name == library)
                                && b.old
                                    .ty
                                    .strip_prefix("&'{erased} ")
                                    .is_some_and(|ty| ty.split("::").all(rustc_identifier))
                                && hashes.old == hashes.new
                                && hashes.old_thir_sha256 == hashes.new_thir_sha256),
                    "inconsistent Rust library evidence"
                );
            }
            (None, None) => ensure!(
                self.bindings
                    .iter()
                    .all(|b| b.old.role != BindingRole::DataArgument),
                "Rust data arguments require library evidence"
            ),
            _ => anyhow::bail!("incomplete Rust library evidence"),
        }
        if !self.bindings.is_empty() || self.sites.iter().any(|site| site.body_verified) {
            let driver = self.scope.settings.get("semantic_driver");
            ensure!(
                driver
                    .and_then(|d| d.get("version"))
                    .and_then(|v| v.as_u64())
                    == Some(2)
                    && driver
                        .and_then(|d| d.get("matched"))
                        .and_then(|v| v.as_bool())
                        == Some(true),
                "Rust binding or body evidence requires matching compiler semantics"
            );
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    file: String,
    line: usize,
    column: usize,
    member: String,
    #[serde(default)]
    body_verified: bool,
    old: Resolution,
    new: Resolution,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingSite {
    file: String,
    line: usize,
    column: usize,
    name: String,
    old: BindingResolution,
    new: BindingResolution,
}

#[derive(Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum BindingRole {
    Binding,
    VarRef,
    DataArgument,
}

#[derive(Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct BindingResolution {
    role: BindingRole,
    owner: String,
    local: String,
    ty: String,
}

fn rustc_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn valid_binding_owner(owner: &str) -> bool {
    let Some((krate, path)) = owner.split_once("::") else {
        return false;
    };
    let Some((name, hash)) = krate.strip_suffix(']').and_then(|s| s.split_once('[')) else {
        return false;
    };
    rustc_identifier(name)
        && !hash.is_empty()
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && path.split("::").all(|part| {
            rustc_identifier(part)
                || part
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .and_then(|s| s.split_once('#'))
                    .is_some_and(|(kind, index)| {
                        rustc_identifier(kind)
                            && !index.is_empty()
                            && index.bytes().all(|b| b.is_ascii_digit())
                    })
        })
}

impl BindingResolution {
    fn valid(&self) -> bool {
        valid_binding_owner(&self.owner)
            && !self.local.is_empty()
            && self.local.bytes().all(|b| b.is_ascii_digit())
            && !self.ty.is_empty()
            && self.ty.trim() == self.ty
            && !self.ty.chars().any(char::is_control)
            && self.ty != "_"
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    UpstreamInherent,
    LocalFixedInherent,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Resolution {
    kind: Kind,
    definition: String,
    receiver: String,
    output: String,
}

impl Resolution {
    fn matches(&self, member: &str) -> bool {
        self.definition
            .rsplit_once("::")
            .is_some_and(|(_, method)| method == member)
            && !self.receiver.trim().is_empty()
            && !self.output.trim().is_empty()
            && match self.kind {
                Kind::UpstreamInherent => true,
                Kind::LocalFixedInherent => matches!(
                    self.output.as_str(),
                    "()" | "bool"
                        | "char"
                        | "i8"
                        | "i16"
                        | "i32"
                        | "i64"
                        | "i128"
                        | "isize"
                        | "u8"
                        | "u16"
                        | "u32"
                        | "u64"
                        | "u128"
                        | "usize"
                        | "f32"
                        | "f64"
                ),
            }
    }
}

#[derive(Debug, Default)]
struct FileSites {
    digest: [u8; 32],
    names: BTreeMap<(usize, usize), SiteName>,
}

#[derive(Debug)]
enum SiteName {
    Method { name: String, body_verified: bool },
    Binding(String),
    DataArgument(String),
}

#[derive(Debug)]
pub struct VerifiedRustTypeEvidence {
    scope: RustTypeEvidenceScope,
    worktree_sha256: String,
    files: BTreeMap<String, FileSites>,
}

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.eq_ignore_ascii_case(".git")
        })
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn register_site(
    files: &mut BTreeMap<String, FileSites>,
    file: String,
    line: usize,
    column: usize,
    name: SiteName,
) -> Result<()> {
    ensure!(
        valid_path(&file) && Path::new(&file).extension().is_some_and(|ext| ext == "rs"),
        "invalid Rust type evidence source path"
    );
    let names = &mut files.entry(file).or_default().names;
    ensure!(
        names.insert((line, column), name).is_none(),
        "duplicate position in Rust type evidence"
    );
    Ok(())
}

fn index_sites(
    sites: Vec<Site>,
    bindings: Vec<BindingSite>,
) -> Result<BTreeMap<String, FileSites>> {
    let mut files = BTreeMap::new();
    for site in sites {
        ensure!(
            !site.member.is_empty() && site.old == site.new && site.old.matches(&site.member),
            "inconsistent Rust method resolution in evidence"
        );
        register_site(
            &mut files,
            site.file,
            site.line,
            site.column,
            SiteName::Method {
                name: site.member,
                body_verified: site.body_verified,
            },
        )?;
    }
    for site in bindings {
        ensure!(
            rustc_identifier(&site.name)
                && site.name != "_"
                && site.old == site.new
                && site.old.valid(),
            "inconsistent Rust binding resolution in evidence"
        );
        register_site(
            &mut files,
            site.file,
            site.line,
            site.column,
            if site.old.role == BindingRole::DataArgument {
                SiteName::DataArgument(site.name)
            } else {
                SiteName::Binding(site.name)
            },
        )?;
    }
    Ok(files)
}

fn paths(dir: &Path) -> Result<BTreeSet<String>> {
    // 生成時に取得した生の Git オブジェクトと、解析が読む基準コミットを一致させる。
    let replacements = git_command_for_dir(dir)
        .current_dir(dir)
        .args(["replace", "--list"])
        .output()?;
    ensure!(
        replacements.status.success() && replacements.stdout.is_empty(),
        "Git object replacements are unsupported for Rust type evidence"
    );
    let prefix = git_command_for_dir(dir)
        .current_dir(dir)
        .args(["rev-parse", "--show-prefix"])
        .output()?;
    ensure!(
        prefix.status.success() && prefix.stdout.iter().all(|c| matches!(c, b'\r' | b'\n')),
        "Rust type evidence requires the Git worktree root"
    );
    let listed = git_command_for_dir(dir)
        .current_dir(dir)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()?;
    ensure!(
        listed.status.success(),
        "could not list the worktree files for Rust type evidence"
    );
    let mut paths = BTreeSet::new();
    for bytes in listed
        .stdout
        .split(|&byte| byte == 0)
        .filter(|s| !s.is_empty())
    {
        let path = std::str::from_utf8(bytes)?;
        ensure!(
            valid_path(path),
            "unsupported path in the Rust type evidence snapshot"
        );
        paths.insert(path.to_owned());
    }
    Ok(paths)
}

fn hex_digest(hash: Sha256) -> String {
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}").expect("writing to a string");
    }
    hex
}

fn verify_cargo_configs(dir: &Path, expected: &BTreeMap<String, String>) -> Result<()> {
    let root = dir.canonicalize()?;
    let home = super::impact::rust_cargo_config::cargo_home(
        std::env::var_os("CARGO_HOME"),
        std::env::home_dir,
    )
    .context("could not determine Cargo home for Rust type evidence")?;
    let mut found = BTreeMap::new();
    for (label, directory) in [("workspace", root.join(".cargo")), ("home", home.clone())] {
        for name in ["config", "config.toml"] {
            let path = directory.join(name);
            if path.try_exists()? {
                ensure!(
                    !crate::git_support::is_link(&directory.symlink_metadata()?)
                        && !crate::git_support::is_link(&path.symlink_metadata()?),
                    "redirected Cargo configuration for Rust type evidence"
                );
                let bytes = read_input_file(&path)
                    .context("could not read Cargo configuration for Rust type evidence")?;
                let mut hash = Sha256::new();
                hash.update(bytes);
                found.insert(format!("{label}/{name}"), hex_digest(hash));
            }
        }
    }
    for parent in root.ancestors().skip(1) {
        let directory = parent.join(".cargo");
        for name in ["config", "config.toml"] {
            let path = directory.join(name);
            if path.try_exists()? {
                ensure!(
                    home.join(name).canonicalize().ok().as_ref() == Some(&path.canonicalize()?),
                    "ancestor Cargo configuration is outside the Rust type evidence snapshot"
                );
            }
        }
    }
    ensure!(
        &found == expected,
        "Cargo configuration differs from the Rust type evidence snapshot"
    );
    Ok(())
}

fn workspace_digest(dir: &Path, sites: &mut BTreeMap<String, FileSites>) -> Result<String> {
    let root = dir.canonicalize()?;
    let mut tree = Sha256::new();
    let mut remaining = sites.len();
    for name in paths(&root)? {
        let path = root.join(&name);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            metadata.is_file() && path.canonicalize()? == path,
            "non-regular or redirected path in Rust type evidence snapshot: {name}"
        );
        let bytes = read_input_file(&path)
            .with_context(|| format!("could not read bounded snapshot input {name}"))?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        tree.update(name.as_bytes());
        tree.update([0]);
        tree.update(digest);
        if let Some(file) = sites.get_mut(&name) {
            file.digest = digest;
            remaining -= 1;
        }
    }
    ensure!(
        remaining == 0,
        "Rust type evidence names a missing source file"
    );
    Ok(hex_digest(tree))
}

fn verify_build_inputs(root: &Path, inputs: &BTreeMap<String, String>) -> Result<()> {
    let root = root.canonicalize()?;
    for (name, expected) in inputs {
        ensure!(valid_path(name), "invalid Rust build input path");
        let relative = Path::new(name);
        let mut path = root.clone();
        for part in relative.components() {
            path.push(part);
            ensure!(
                !crate::git_support::is_link(&path.symlink_metadata()?),
                "redirected Rust build input: {name}"
            );
        }
        ensure!(
            path.is_file() && path.canonicalize()? == path,
            "invalid Rust build input: {name}"
        );
        let ignored = git_command_for_dir(&root)
            .current_dir(&root)
            .args([
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
                name,
            ])
            .output()?;
        ensure!(
            ignored.status.success() && ignored.stdout.strip_suffix(&[0]) == Some(name.as_bytes()),
            "Rust build input must be an ignored file: {name}"
        );
        let mut hasher = Sha256::new();
        let file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        let mut input = file.take(length.saturating_add(1));
        let mut buffer = [0u8; 32768];
        let mut count = 0;
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            count += n as u64;
        }
        ensure!(
            count == length && hex_digest(hasher) == *expected,
            "Rust build input differs from the evidence: {name}"
        );
    }
    Ok(())
}

impl VerifiedRustTypeEvidence {
    /// 呼び出し側から渡されたファイルだけを読み、証拠の自動検出はしない。
    pub(crate) fn load(path: &Path, dir: &Path, base_commit: &str) -> Result<Self> {
        let data = read_input_file(path).context("could not read the Rust type evidence file")?;
        let export: Export =
            serde_json::from_slice(&data).context("invalid Rust type evidence file")?;
        ensure!(export.schema == 1, "unsupported Rust type evidence schema");
        ensure!(
            export.base_commit == base_commit,
            "Rust type evidence base commit differs"
        );
        ensure!(
            !export.scope.compiler.is_empty()
                && !export.scope.target.is_empty()
                && !export.scope.package.is_empty()
                && (export.scope.binary.is_some() || export.scope.library.is_some())
                && export.scope.profile == "check",
            "incomplete Rust type evidence build scope"
        );
        export.check_semantic_scope()?;
        if let Some(hashes) = &export.scope.library_hashes {
            let path = dir.join("Cargo.lock");
            match path.symlink_metadata() {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_file() && !crate::git_support::is_link(&metadata),
                        "expected a regular Cargo.lock for library evidence"
                    );
                    let bytes =
                        read_input_file(&path).context("could not read the local Cargo.lock")?;
                    ensure!(
                        hex_digest(Sha256::new_with_prefix(&bytes)) == hashes.cargo_lock_sha256,
                        "Cargo.lock differs from the resolved library lockfile"
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut files = index_sites(export.sites, export.bindings)?;
        verify_cargo_configs(dir, &export.scope.cargo_configs)?;
        verify_build_inputs(dir, &export.scope.build_inputs)?;
        ensure!(
            workspace_digest(dir, &mut files)? == export.worktree_sha256,
            "worktree differs from the Rust type evidence snapshot"
        );
        Ok(Self {
            scope: export.scope,
            worktree_sha256: export.worktree_sha256,
            files,
        })
    }

    pub(crate) fn verify_worktree(&self, dir: &Path) -> Result<()> {
        verify_cargo_configs(dir, &self.scope.cargo_configs)?;
        verify_build_inputs(dir, &self.scope.build_inputs)?;
        ensure!(
            workspace_digest(dir, &mut BTreeMap::new())? == self.worktree_sha256,
            "worktree differs from the Rust type evidence snapshot"
        );
        Ok(())
    }

    pub fn scope(&self) -> &RustTypeEvidenceScope {
        &self.scope
    }

    pub(crate) fn matches_source(&self, file: &str, source: &[u8]) -> bool {
        self.files
            .get(file)
            .is_some_and(|sites| sites.digest == <[u8; 32]>::from(Sha256::digest(source)))
    }

    fn site_at(&self, file: &str, point: Point) -> Option<&SiteName> {
        self.files
            .get(file)
            .and_then(|sites| sites.names.get(&(point.row, point.column)))
    }

    pub(crate) fn proves_method(&self, file: &str, point: Point, name: &str) -> bool {
        matches!(self.site_at(file, point), Some(SiteName::Method { name: expected, .. }) if expected == name)
    }

    pub(crate) fn proves_method_body(&self, file: &str, point: Point, name: &str) -> bool {
        matches!(self.site_at(file, point), Some(SiteName::Method { name: expected, body_verified: true }) if expected == name)
    }

    pub(crate) fn proves_library_argument(&self, file: &str, point: Point, name: &str) -> bool {
        matches!(self.site_at(file, point), Some(SiteName::DataArgument(expected)) if expected == name)
    }

    pub(crate) fn proves_binding(&self, file: &str, point: Point, name: &str) -> bool {
        matches!(self.site_at(file, point), Some(SiteName::Binding(expected)) if expected == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn method() -> Value {
        let resolution = json!({
            "kind": "local_fixed_inherent", "definition": "demo[abcd]::{impl#0}::inspect",
            "receiver": "demo::Sample", "output": "u8"
        });
        json!({ "file": "main.rs", "line": 0, "column": 4, "member": "inspect", "old": resolution, "new": resolution })
    }

    fn binding(role: &str, column: usize) -> Value {
        let resolution = json!({
            "role": role, "owner": "demo[abcd]::outer::{closure#0}::{async_fn#0}",
            "local": "0", "ty": "&'{erased} mut demo::Sample"
        });
        json!({ "file": "main.rs", "line": 0, "column": column, "name": "value", "old": resolution, "new": resolution })
    }

    fn evidence(sites: Value, bindings: Option<Value>) -> Result<VerifiedRustTypeEvidence> {
        let mut export = json!({
            "schema": 1, "base_commit": "", "worktree_sha256": "",
            "scope": { "compiler": "rustc", "target": "test", "package": "demo", "binary": "demo", "features": [], "profile": "check" },
            "sites": sites
        });
        if let Some(bindings) = bindings {
            export["bindings"] = bindings;
        }
        let export: Export = serde_json::from_value(export)?;
        Ok(VerifiedRustTypeEvidence {
            scope: export.scope,
            worktree_sha256: export.worktree_sha256,
            files: index_sites(export.sites, export.bindings)?,
        })
    }

    #[test]
    fn strong_records_require_matching_semantics_in_the_build_scope() {
        let mut data = json!({
            "schema": 1, "base_commit": "", "worktree_sha256": "",
            "scope": {"compiler": "rustc", "target": "test", "package": "demo",
                      "binary": "demo", "features": [], "profile": "check"},
            "sites": [method()]
        });
        let check = |data: &Value| -> Result<()> {
            serde_json::from_value::<Export>(data.clone())?.check_semantic_scope()
        };
        assert!(check(&data).is_ok());
        data["sites"][0]["body_verified"] = json!(true);
        assert!(check(&data).is_err());
        data["sites"] = json!([]);
        data["bindings"] = json!([binding("binding", 4)]);
        data["scope"]["semantic_driver"] = json!({"version": 2, "matched": false});
        assert!(check(&data).is_err());
        data["scope"]["semantic_driver"]["matched"] = json!(true);
        assert!(check(&data).is_ok());
        data["scope"]["semantic_driver"]["version"] = json!(1);
        assert!(check(&data).is_err());
    }

    #[test]
    fn legacy_methods_and_body_verified_methods_have_distinct_proofs() {
        let method = method();
        let point = Point::new(0, 4);
        let legacy = evidence(json!([method]), None).unwrap();
        assert!(legacy.proves_method("main.rs", point, "inspect"));
        assert!(!legacy.proves_method_body("main.rs", point, "inspect"));
        assert!(!legacy.proves_binding("main.rs", point, "inspect"));

        let mut flagged = method;
        for verified in [true, false] {
            flagged["body_verified"] = json!(verified);
            let checked = evidence(json!([flagged]), Some(json!([]))).unwrap();
            assert!(checked.proves_method("main.rs", point, "inspect"));
            assert_eq!(
                checked.proves_method_body("main.rs", point, "inspect"),
                verified
            );
            assert!(!checked.proves_method_body("main.rs", point, "other"));
            assert!(!checked.proves_method_body("main.rs", Point::new(1, 4), "inspect"));
        }
        flagged["body_verified"] = json!("true");
        assert!(evidence(json!([flagged]), None).is_err());
    }

    #[test]
    fn bindings_and_references_prove_only_exact_sites() {
        let proof = evidence(
            json!([method()]),
            Some(json!([binding("binding", 12), binding("var_ref", 24)])),
        )
        .unwrap();
        for col in [12, 24] {
            let point = Point::new(0, col);
            assert!(proof.proves_binding("main.rs", point, "value"));
            assert!(!proof.proves_binding("main.rs", point, "other"));
            assert!(!proof.proves_binding("other.rs", point, "value"));
            assert!(!proof.proves_method("main.rs", point, "value"));
            assert!(!proof.proves_method_body("main.rs", point, "value"));
        }
        assert!(!proof.proves_binding("main.rs", Point::new(1, 12), "value"));
        assert!(!proof.proves_binding("main.rs", Point::new(0, 13), "value"));
    }

    #[test]
    fn binding_evidence_rejects_changed_resolution_and_invalid_identity() {
        let site = binding("binding", 0);
        for (key, other) in [
            ("role", "var_ref"),
            ("owner", "demo[abcd]::another"),
            ("local", "1"),
            ("ty", "u16"),
        ] {
            let mut changed = site.clone();
            changed["new"][key] = json!(other);
            assert!(
                evidence(json!([]), Some(json!([changed]))).is_err(),
                "{key}"
            );
        }
        for (key, invalid) in [
            ("role", "method"),
            ("owner", ""),
            ("owner", "outer"),
            ("owner", "demo::outer"),
            ("owner", "demo[]::outer"),
            ("owner", "demo[abcd]::"),
            ("owner", "demo[abcd]::{closure#}"),
            ("local", ""),
            ("local", "-1"),
            ("local", "1.0"),
            ("ty", "  "),
            ("ty", "_"),
            ("ty", "u8\nu8"),
        ] {
            let mut changed = site.clone();
            changed["old"][key] = json!(invalid);
            changed["new"][key] = json!(invalid);
            assert!(
                evidence(json!([]), Some(json!([changed]))).is_err(),
                "{key} = {invalid:?}"
            );
        }
        for (key, invalid) in [
            ("name", json!("_")),
            ("name", json!("")),
            ("name", json!("a b")),
            ("line", json!(-1)),
            ("column", json!(1.5)),
            ("file", json!("../main.rs")),
            ("file", json!("main.py")),
        ] {
            let mut changed = site.clone();
            changed[key] = invalid;
            assert!(
                evidence(json!([]), Some(json!([changed]))).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn binding_positions_are_unique_across_both_record_types() {
        let same = binding("binding", 4);
        let other_role = binding("var_ref", 4);
        assert!(evidence(json!([method()]), Some(json!([same]))).is_err());
        assert!(evidence(json!([]), Some(json!([same, other_role]))).is_err());
        let mut other_file = same.clone();
        other_file["file"] = json!("other.rs");
        let proof = evidence(json!([method()]), Some(json!([other_file]))).unwrap();
        assert!(proof.proves_binding("other.rs", Point::new(0, 4), "value"));
    }
}
