//! 印を付けた場合の並びを読み、1 つのリポジトリで変えて、影響に出た行と印を比べる。
//!
//! `=== 名前` が場合の、`--- 種類 パス` がファイルの始まり。種類は `same` (変えない)・`before` と `after` (変える前と
//! 後)・`added`・`deleted`。`=== *` のファイルは、後の場合の全部に置く。変えた後のファイルで、行末に `hit` の印を
//! 付けた行が未解決の影響に、`low` の印を付けた行が低い確信度の影響に出る。印の無い行は、どちらにも出ない。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use super::support::*;

#[derive(Clone, Default)]
pub(super) struct File {
    pub(super) path: String,
    before: Option<String>,
    after: Option<String>,
}

#[derive(Default)]
pub(super) struct Case {
    name: String,
    pub(super) files: Vec<File>,
}

impl Case {
    /// 変えた後の行。
    pub(super) fn lines(&self) -> impl Iterator<Item = &str> {
        let files = self.files.iter();
        files
            .filter_map(|file| file.after.as_deref())
            .flat_map(str::lines)
    }
}

pub(super) fn read_cases(text: &str) -> Vec<Case> {
    let mut common: Vec<File> = Vec::new();
    let mut cases: Vec<Case> = Vec::new();
    // 書き足している版。
    let mut open = (true, true);
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("=== ") {
            if name != "*" {
                cases.push(Case {
                    name: name.to_owned(),
                    files: common.clone(),
                });
            }
            continue;
        }
        let files = cases.last_mut().map_or(&mut common, |case| &mut case.files);
        if let Some((kind, path)) = line
            .strip_prefix("--- ")
            .and_then(|rest| rest.split_once(' '))
        {
            open = match kind {
                "same" => (true, true),
                "before" | "deleted" => (true, false),
                "after" | "added" => (false, true),
                _ => panic!("unknown kind: {line}"),
            };
            if kind != "after" {
                files.retain(|file| file.path != path);
                files.push(File {
                    path: path.to_owned(),
                    ..File::default()
                });
            }
            let file = files.last_mut().unwrap();
            assert_eq!(file.path, path, "`after` must follow `before`");
            if open.0 {
                file.before = Some(String::new());
            }
            if open.1 {
                file.after = Some(String::new());
            }
            continue;
        }
        let file = files.last_mut().unwrap();
        for (is_open, text) in [(open.0, &mut file.before), (open.1, &mut file.after)] {
            if let Some(text) = text.as_mut().filter(|_| is_open) {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    assert!(cases.len() > 1);
    cases
}

/// `names` に場合の番号を付ける。署名を変えた公開の関数の影響は、別のパッケージの同じ名前にも出るので、名前を
/// 分けないとほかの場合の影響が混ざる。
pub(super) fn number_names(cases: &mut [Case], names: &[&str]) {
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    for (index, case) in cases.iter_mut().enumerate() {
        let files = case.files.iter_mut();
        for text in files.flat_map(|file| [&mut file.before, &mut file.after]) {
            let Some(text) = text else {
                continue;
            };
            let mut numbered = String::new();
            let mut rest = text.as_str();
            while !rest.is_empty() {
                let end = rest.find(|c| !is_part(c)).unwrap_or(rest.len());
                let (word, after) = rest.split_at(end);
                numbered.push_str(word);
                if names.contains(&word) {
                    write!(numbered, "{index:02}").unwrap();
                }
                let (between, after) = after.split_at(after.find(is_part).unwrap_or(after.len()));
                numbered.push_str(between);
                rest = after;
            }
            *text = numbered;
        }
    }
}

type Lines = BTreeSet<(String, usize)>;

/// 場合を並べて変えたリポジトリ。
pub(super) struct Changed {
    repo: TestRepo,
    cases: Vec<Case>,
    /// 未解決の影響に出るはずの行。
    pub(super) hits: Lines,
    /// 低い確信度の影響に出るはずの行。
    lows: Lines,
}

impl Changed {
    /// `case07/` のようなフォルダに、場合を 1 つずつ置く。
    pub(super) fn new(cases: Vec<Case>) -> Self {
        Self::placed(cases, |index, _| format!("case{index:02}/"))
    }

    pub(super) fn placed(cases: Vec<Case>, folder: impl Fn(usize, &Case) -> String) -> Self {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write(".gitattributes", "* -text\n");
        let files: Vec<(String, &File)> = cases
            .iter()
            .enumerate()
            .flat_map(|(index, case)| {
                let folder = folder(index, case);
                case.files
                    .iter()
                    .map(move |file| (format!("{folder}{}", file.path), file))
            })
            .collect();
        for (path, file) in &files {
            if let Some(text) = &file.before {
                repo.create_dir_all(Path::new(path).parent().unwrap());
                repo.write(path, text);
            }
        }
        repo.commit_all("before");
        let (mut hits, mut lows) = (Lines::new(), Lines::new());
        for (path, file) in &files {
            let Some(text) = &file.after else {
                repo.remove_file(path);
                continue;
            };
            if file.before.as_ref() != Some(text) {
                repo.create_dir_all(Path::new(path).parent().unwrap());
                repo.write(path, text);
            }
            for (row, line) in text.lines().enumerate() {
                if line.ends_with(" hit") {
                    hits.insert((path.clone(), row));
                } else if line.ends_with(" low") {
                    lows.insert((path.clone(), row));
                }
            }
        }
        Self {
            repo,
            cases,
            hits,
            lows,
        }
    }

    /// 印を付けた行だけが、`context` と `impact` に出る。
    pub(super) fn assert_impacts(&self) {
        let context = self.repo.run_json("context", &["--git"]);
        for (callers, expected) in [
            ("impacted_callers", &self.hits),
            ("low_confidence_callers", &self.lows),
        ] {
            let found = array(&context["changes"])
                .flat_map(|change| array(&change[callers]))
                .map(|caller| line_of(caller, "path", "line"))
                .collect();
            self.assert_lines(callers, &found, expected);
        }
        self.assert_exit_code();
    }

    /// `impact` の終了コードは、未解決の影響に出るはずの行があるときだけ 1 になる。
    pub(super) fn assert_exit_code(&self) {
        let output = cargo_bin()
            .args(["impact", "--git", "--dir"])
            .arg(self.repo.root())
            .output()
            .unwrap();
        let expected = i32::from(!self.hits.is_empty());
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    }

    /// `review --hook` の JSON。何も出なければ `null`。
    fn hook(&self, args: &[&str]) -> serde_json::Value {
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(self.repo.root())
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.trim().is_empty() {
            assert_eq!(output.status.code(), Some(0));
            return serde_json::Value::Null;
        }
        let json: serde_json::Value = serde_json::from_str(&stderr).expect(&stderr);
        let is_blocking = array(&json["blocking_categories"]).next().is_some();
        assert_eq!(
            output.status.code(),
            Some(i32::from(is_blocking)),
            "{stderr}"
        );
        json
    }

    /// 作業ツリーの変更と、index だけに入れた変更の、hook の JSON を調べる。
    pub(super) fn for_each_hook(&self, check: impl Fn(&serde_json::Value)) {
        check(&self.hook(&[]));
        self.repo.stage_all();
        check(&self.hook(&["--staged"]));
    }

    /// 印を付けた行だけが、hook の未解決の影響に出る。
    pub(super) fn assert_hook_impacts(&self) {
        self.for_each_hook(|json| self.assert_lines("hook", &hook_impacts(json), &self.hits));
    }

    /// 違いを、場合の名前とソースを添えて並べる。
    fn assert_lines(&self, title: &str, found: &Lines, expected: &Lines) {
        let describe = |sign: &str, (path, row): &(String, usize)| {
            let index = path
                .split('/')
                .find_map(|part| part.to_lowercase().strip_prefix("case")?.parse().ok());
            let name = &self.cases[index.unwrap_or(0)].name;
            let source = std::fs::read_to_string(self.repo.path(path)).unwrap_or_default();
            let line = source.lines().nth(*row).unwrap_or_default().trim();
            format!("{sign} [{name}] {path}:{}: {line}\n", row + 1)
        };
        let missing = expected.difference(found).map(|line| describe("-", line));
        let extra = found.difference(expected).map(|line| describe("+", line));
        let differences: String = missing.chain(extra).collect();
        assert!(differences.is_empty(), "{title}:\n{differences}");
    }
}

pub(super) fn array(value: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    value.as_array().into_iter().flatten()
}

/// `review --hook` の JSON の、未解決の影響の行。
pub(super) fn hook_impacts(json: &serde_json::Value) -> Lines {
    array(&json["impacts"])
        .flat_map(|group| array(&group["refs"]))
        .map(|place| line_of(place, "p", "ln"))
        .collect()
}

fn line_of(place: &serde_json::Value, path: &str, line: &str) -> (String, usize) {
    let path = place[path].as_str().unwrap().to_owned();
    (path, place[line].as_u64().unwrap() as usize)
}
