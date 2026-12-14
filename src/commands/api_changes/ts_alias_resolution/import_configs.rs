//! 共変更の import 候補には、参照元から最も近いプロジェクトの設定を使う。

use super::{ConfigFs, ConfigLoader, Effective, PROJECT_CONFIG_NAMES, passes_without_links};
use crate::commands::api_changes::ts_module_paths::{
    RESOLVED_EXTENSIONS, file_candidates, normalize_lexically,
};
use crate::git_support::normalize_workspace_separators;
use crate::language::LangId;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(in crate::commands) struct TsImportConfigs {
    root: PathBuf,
    loader: ConfigLoader,
    nearest: HashMap<(PathBuf, bool), Option<PathBuf>>,
    projects: HashMap<PathBuf, Option<Effective>>,
}

impl TsImportConfigs {
    pub(in crate::commands) fn new(dir: &str) -> Option<Self> {
        let root = Path::new(dir).canonicalize().ok()?;
        let fs = ConfigFs::Snapshot {
            view: crate::git_support::tree_view(&root),
            root: root.clone(),
        };
        Some(Self {
            root,
            loader: ConfigLoader {
                fs,
                ..Default::default()
            },
            nearest: HashMap::new(),
            projects: HashMap::new(),
        })
    }

    /// 設定が無いときは空。読めない設定や探索範囲外の置換先は None。
    pub(in crate::commands) fn candidates(
        &mut self,
        from: &str,
        lang: LangId,
        spec: &str,
    ) -> Option<Vec<String>> {
        if spec.is_empty()
            || spec.starts_with('/')
            || spec.split('/').any(|s| matches!(s, "." | ".."))
        {
            return Some(Vec::new());
        }
        let parent = Path::new(from).parent()?;
        let js = lang == LangId::Javascript;
        let key = (parent.to_path_buf(), js);
        if !self.nearest.contains_key(&key) {
            let config = self.nearest_config(parent, js)?;
            self.nearest.insert(key.clone(), config);
        }
        let Some(config) = &self.nearest[&key] else {
            return Some(Vec::new());
        };
        let project = self.projects.entry(config.clone()).or_insert_with(|| {
            self.loader
                .chain(config, &self.root, 0, &mut Vec::new())?
                .effective(config.parent()?)
        });
        let mut candidates = HashSet::new();
        for target in project.as_ref()?.substitutions(spec)? {
            let path = normalize_lexically(&target.path)?;
            let inner = path.strip_prefix(&self.root).ok()?;
            if inner
                .components()
                .any(|p| p.as_os_str().eq_ignore_ascii_case(".git"))
            {
                return None;
            }
            passes_without_links(&self.root, inner)?;
            if !target.directory_only && !inner.as_os_str().is_empty() {
                candidates.extend(file_candidates(inner));
            }
            if self.loader.fs.is_regular_file(&path.join("package.json"))? {
                return None;
            }
            for ext in RESOLVED_EXTENSIONS {
                candidates.insert(inner.join(format!("index{ext}")));
            }
        }
        candidates
            .into_iter()
            .map(|p| Some(normalize_workspace_separators(p.to_str()?)))
            .collect()
    }

    fn nearest_config(&self, parent: &Path, js: bool) -> Option<Option<PathBuf>> {
        passes_without_links(&self.root, parent)?;
        let mut names = PROJECT_CONFIG_NAMES;
        if js {
            names.reverse();
        }
        for ancestor in parent.ancestors() {
            for name in names {
                let config = self.root.join(ancestor).join(name);
                if self.loader.fs.is_regular_file(&config)? {
                    return Some(Some(config));
                }
            }
        }
        Some(None)
    }
}
