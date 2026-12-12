//! 同じ差分で追随したメソッドと、無関係な同名の呼び出しを区別する。

use super::support::*;

const BEFORE: &str = "class _Trail:\n    prefix = \"/\"\n\n    def join(self, part):\n        return self.prefix + part\n\n\ndef collect(parts):\n    trail = _Trail()\n    return [trail.join(part) for part in parts]\n";
const STRING: &str = "def label(words):\n    return \", \".join(words)\n";
const MODULE: &str =
    "import os.path\n\ndef location(root, name):\n    return os.path.join(root, name)\n";
const LOCAL: &str = "def chain(words):\n    out = []\n    def join(word):\n        out.append(word.strip())\n    for word in words:\n        join(word)\n    return out\n";

fn method_repo(owner: &str, method: &str, labels: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.create_dir_all("routes");
    repo.write("routes/__init__.py", "");
    repo.write(
        "routes/trail.py",
        BEFORE.replace("_Trail", owner).replace("join", method),
    );
    repo.write("routes/labels.py", labels);
    repo.init_git();
    repo.commit_all("initial");
    repo
}

fn updated(owner: &str, method: &str) -> String {
    BEFORE
        .replace("_Trail", owner)
        .replace("join(self, part)", "join(self, part, origin)")
        .replace(
            "return self.prefix + part",
            "return origin + self.prefix + part",
        )
        .replace("trail.join(part)", "trail.join(part, \"local\")")
        .replace("join", method)
}

fn commit_opaque_index_entry(repo: &TestRepo, path: &str, mode: &str) {
    let output = if mode == "160000" {
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo.root())
            .output()
            .unwrap()
    } else {
        repo.write("opaque-link.txt", "../outside.py");
        std::process::Command::new("git")
            .args(["hash-object", "-w", "opaque-link.txt"])
            .current_dir(repo.root())
            .output()
            .unwrap()
    };
    assert!(output.status.success(), "{output:?}");
    let oid = String::from_utf8(output.stdout).unwrap();
    repo.git([
        "update-index",
        "--add",
        "--cacheinfo",
        mode,
        oid.trim(),
        path,
    ]);
    repo.git(["commit", "-m", "opaque namespace", "-q"]);
}

fn hook(repo: &TestRepo, staged: bool) -> (Option<i32>, serde_json::Value) {
    let mut command = cargo_bin();
    command
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root());
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let json = serde_json::from_slice(&output.stderr)
        .unwrap_or_else(|error| panic!("invalid hook JSON: {error}: {output:?}"));
    (output.status.code(), json)
}

fn assert_closed(repo: &TestRepo, name: &str, staged: bool) {
    let args = if staged {
        &["--git", "--staged"][..]
    } else {
        &["--git"][..]
    };
    let review = repo.run_json("review", args);
    assert!(
        review["api_changes"]["modified"]
            .as_array()
            .unwrap()
            .iter()
            .all(|change| change["name"] != name),
        "{review}"
    );
    let (code, json) = hook(repo, staged);
    assert_eq!(code, Some(0), "{name}/{staged}: {json}");
    assert_eq!(json["blocking_categories"], serde_json::json!([]), "{json}");
}

fn assert_blocked(repo: &TestRepo, name: &str, staged: bool) {
    let args = if staged {
        &["--git", "--staged"][..]
    } else {
        &["--git"][..]
    };
    let review = repo.run_json("review", args);
    assert!(
        review["api_changes"]["modified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["name"] == name),
        "{review}"
    );
    let (code, json) = hook(repo, staged);
    assert_eq!(code, Some(1), "{name}/{staged}: {json}");
    assert!(
        json["blocking_categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|category| category == "api.mod"),
        "{json}"
    );
}

fn labels_refs(repo: &TestRepo, method: &str) -> Vec<serde_json::Value> {
    repo.run_json("refs", &["--name", method])["refs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["path"] == "routes/labels.py")
        .cloned()
        .collect()
}

fn check_positive(labels: &str, method: &str) {
    for owner in ["_Trail", "Trail"] {
        for staged in [false, true] {
            let repo = method_repo(owner, method, labels);
            let before = labels_refs(&repo, method);
            assert!(!before.is_empty());
            repo.write("routes/trail.py", updated(owner, method));
            if staged {
                repo.stage_all();
            }
            assert_closed(&repo, &format!("{owner}.{method}"), staged);
            assert_eq!(before, labels_refs(&repo, method));
        }
    }
}

#[test]
fn python_method_closure_ignores_literal_string_calls() {
    check_positive(STRING, "join");
}

#[test]
fn python_method_closure_ignores_external_module_calls() {
    check_positive(MODULE, "join");
}

#[test]
fn python_method_closure_ignores_lexical_local_function_calls() {
    check_positive(LOCAL, "join");
}

#[test]
fn python_method_closure_ignores_single_literal_list_bindings() {
    for assignment in ["rows = []", "rows: list[str] = []"] {
        let labels = format!(
            "def tidy(words):\n    {assignment}\n    for word in words:\n        rows.append(word.strip())\n    return rows\n"
        );
        check_positive(&labels, "append");
    }
}

#[test]
fn python_method_closure_combines_static_forms_without_a_name_allowlist() {
    check_positive(&format!("{STRING}\n{MODULE}\n{LOCAL}"), "join");
    check_positive(&LOCAL.replace("join", "stitch"), "stitch");
}

#[test]
fn python_method_closure_shares_static_reference_facts_across_changed_methods() {
    let local = "def chain(words):\n    def join(word):\n        return word.strip()\n    return [join(word) for word in words]\n";
    let list = "def tidy(words):\n    rows = []\n    for word in words:\n        rows.append(word.strip())\n    return rows\n";
    let labels = format!("{STRING}\n{MODULE}\n{local}\n{list}");
    let repo = method_repo("_Trail", "join", &labels);
    let before = BEFORE
        .replace(
            "\n\ndef collect",
            "\n    def append(self, part):\n        return self.prefix + part\n\n\ndef collect",
        )
        .replace("trail.join(part)", "trail.join(part) + trail.append(part)");
    repo.write("routes/trail.py", &before);
    repo.commit_all("two methods");
    let join_refs = labels_refs(&repo, "join");
    let append_refs = labels_refs(&repo, "append");
    repo.write(
        "routes/trail.py",
        before
            .replace("(self, part)", "(self, part, origin)")
            .replace("trail.join(part)", "trail.join(part, 'local')")
            .replace("trail.append(part)", "trail.append(part, 'local')"),
    );
    assert_closed(&repo, "_Trail.join", false);
    assert_eq!(join_refs, labels_refs(&repo, "join"));
    assert_eq!(append_refs, labels_refs(&repo, "append"));
}

#[test]
fn python_method_closure_keeps_unknown_and_stale_callers_blocking() {
    for labels in [
        "def relay(trail, part):\n    return trail.join(part)\n".to_owned(),
        format!(
            "{LOCAL}\nfrom routes.trail import _Trail\n\ndef relay(part):\n    trail = _Trail()\n    return trail.join(part)\n"
        ),
        "def relay(trail, part):\n    join = trail.join\n    return join(part)\n".to_owned(),
    ] {
        let repo = method_repo("_Trail", "join", &labels);
        repo.write("routes/trail.py", updated("_Trail", "join"));
        assert_blocked(&repo, "_Trail.join", false);
    }
    for arguments in ["part", "part, 'local', 'extra'"] {
        let repo = method_repo("_Trail", "join", STRING);
        repo.write(
            "routes/trail.py",
            updated("_Trail", "join").replace("part, \"local\"", arguments),
        );
        assert_blocked(&repo, "_Trail.join", false);
    }
}

#[test]
fn python_method_closure_keeps_local_module_aliases_and_custom_roots_blocking() {
    for (directory, configuration) in [("", None), ("src/", None), ("lib/", Some("pyproject.toml"))]
    {
        let repo = method_repo(
            "_Trail",
            "join",
            "import helper\n\ndef relay(part):\n    return helper.join(part)\n",
        );
        if !directory.is_empty() {
            repo.create_dir_all(directory);
        }
        repo.write(
            format!("{directory}helper.py"),
            "from routes.trail import _Trail\njoin = _Trail().join\n",
        );
        if let Some(configuration) = configuration {
            repo.write(configuration, "[tool.example]\nsource = 'lib'\n");
        }
        repo.commit_all("local module alias");
        repo.write("routes/trail.py", updated("_Trail", "join"));
        assert_blocked(&repo, "_Trail.join", false);
    }
}

#[test]
fn python_method_closure_keeps_rebound_list_receivers_blocking() {
    for labels in [
        "def tidy(values):\n    rows = []\n    rows = values\n    return rows.append('x')\n",
        "def tidy(rows):\n    rows = []\n    return rows.append('x')\n",
        "def tidy(values):\n    rows = []\n    for rows in values:\n        rows.append('x')\n",
        "def tidy(values):\n    rows = []\n    return [rows.append('x') for rows in values]\n",
        "async def tidy(values):\n    rows = []\n    return [rows.append('x') async for rows in values]\n",
        "def tidy(values):\n    rows = []\n    return [[rows.append('x') for rows in values] for value in values]\n",
        "def tidy(values):\n    global rows\n    rows = []\n    return rows.append('x')\n",
        "def outer(values):\n    rows = []\n    def tidy():\n        nonlocal rows\n        rows = []\n        return rows.append('x')\n    return tidy()\n",
        "def tidy(enabled):\n    if enabled:\n        rows = []\n    return rows.append('x')\n",
        "def tidy(values):\n    rows = []\n    exec(values)\n    return rows.append('x')\n",
    ] {
        let repo = method_repo("_Trail", "append", labels);
        repo.write("routes/trail.py", updated("_Trail", "append"));
        assert_blocked(&repo, "_Trail.append", false);
    }
}

#[test]
fn python_method_closure_keeps_comprehension_module_shadows_blocking() {
    for expression in [
        "[os.path.join('x') for os in values]",
        "[[os.path.join('x') for os in values] for item in values]",
        "[os.path.join('x') for item in values for os in values]",
        "[os.path.join('x') async for os in values]",
    ] {
        let labels =
            format!("import os.path\n\nasync def relay(values):\n    return {expression}\n");
        let repo = method_repo("_Trail", "join", &labels);
        repo.write("routes/trail.py", updated("_Trail", "join"));
        assert_blocked(&repo, "_Trail.join", false);
    }
}

#[test]
fn python_method_closure_requires_the_updated_comprehension_receiver_binding() {
    for source in [
        updated("_Trail", "join").replace("for part in parts", "for trail in parts"),
        updated("_Trail", "join")
            .replace("for part in parts", "for part in parts for trail in parts"),
        updated("_Trail", "join")
            .replace("def collect", "async def collect")
            .replace("for part in parts", "async for trail in parts"),
        updated("_Trail", "join").replace("def collect(parts)", "def collect(parts, _Trail)"),
        updated("_Trail", "join").replace(
            "return [trail.join(part, \"local\") for part in parts]",
            "return lambda part: trail.join(part, \"local\")",
        ),
    ] {
        let repo = method_repo("_Trail", "join", STRING);
        repo.write("routes/trail.py", source);
        assert_blocked(&repo, "_Trail.join", false);
    }
}

#[test]
fn python_method_closure_uses_index_binding_proofs_when_worktree_diverges() {
    let unknown = "def relay(trail, part):\n    return trail.join(part)\n";
    let valid_index = method_repo("_Trail", "join", &format!("{STRING}\n{MODULE}\n{LOCAL}"));
    valid_index.write("routes/trail.py", updated("_Trail", "join"));
    valid_index.stage_all();
    valid_index.write("routes/labels.py", unknown);
    assert_closed(&valid_index, "_Trail.join", true);
    assert_blocked(&valid_index, "_Trail.join", false);

    let invalid_index = method_repo("_Trail", "join", unknown);
    invalid_index.write("routes/trail.py", updated("_Trail", "join"));
    invalid_index.stage_all();
    invalid_index.write("routes/labels.py", STRING);
    assert_closed(&invalid_index, "_Trail.join", false);
    assert_blocked(&invalid_index, "_Trail.join", true);
}

#[test]
fn python_method_closure_keeps_dynamic_and_incomplete_source_evidence_blocking() {
    for labels in [
        format!("import os.path\nos.path = other\n{MODULE}"),
        format!("{LOCAL}\nexec(code)\n"),
        format!("#{}\n{STRING}", "x".repeat(1024 * 1024)),
        format!("{STRING}\nif:\n"),
    ] {
        let repo = method_repo("_Trail", "join", &labels);
        repo.write("routes/trail.py", updated("_Trail", "join"));
        assert_blocked(&repo, "_Trail.join", false);
    }
}

#[test]
fn python_method_closure_staged_namespace_proof_keeps_omitted_index_entries_blocking() {
    for (path, mode) in [
        ("helper.py", "120000"),
        ("helper/__init__.py", "120000"),
        ("custom.pth", "120000"),
        ("helper", "160000"),
    ] {
        let repo = method_repo(
            "_Trail",
            "join",
            "import helper\n\ndef relay(part):\n    return helper.join(part)\n",
        );
        commit_opaque_index_entry(&repo, path, mode);
        repo.write("routes/trail.py", updated("_Trail", "join"));
        repo.git(["add", "routes/trail.py"]);
        assert_blocked(&repo, "_Trail.join", true);
    }
}

#[test]
fn python_method_closure_staged_opaque_paths_preserve_other_static_proofs() {
    for (method, labels) in [
        ("join", format!("{STRING}\n{LOCAL}")),
        ("append", "def tidy(words):\n    rows = []\n    for word in words:\n        rows.append(word)\n    return rows\n".to_owned()),
    ] {
        let repo = method_repo("_Trail", method, &labels);
        commit_opaque_index_entry(&repo, "helper.py", "120000");
        repo.write("routes/trail.py", updated("_Trail", method));
        repo.git(["add", "routes/trail.py"]);
        assert_closed(&repo, &format!("_Trail.{method}"), true);
    }
}

/// Issue #729 の `stages.py`。`Joiner.step` の引数を関数に変え、同じファイルの呼び出しも直す。
const STAGES: &str = "class Loader:\n    def step(self, source: str) -> str:\n        return source\n\n\nclass Joiner:\n    def step(self, first: str, second: str) -> str:\n        return first + second\n\n\ndef build() -> str:\n    joiner = Joiner()\n    return joiner.step(\"a\", \"b\")\n";

fn stages_updated() -> String {
    format!(
        "from typing import Callable\n\n\n{}",
        STAGES
            .replace(
                "def step(self, first: str, second: str) -> str:\n        return first + second",
                "def step(\n        self, first: Callable[[], str], second: Callable[[], str]\n    ) -> str:\n        return first() + second()",
            )
            .replace(
                "joiner.step(\"a\", \"b\")",
                "joiner.step(lambda: \"a\", lambda: \"b\")",
            )
    )
}

/// `import stages` の `stages.Loader()` と、テスト関数の中で定義したクラスのインスタンスが同名の
/// メソッドを呼んでも、`Joiner.step` の変更は同じ差分で閉じる (Issue #729)。
#[test]
fn python_method_closure_resolves_module_attribute_and_function_local_receivers() {
    let (before, after) = (STAGES, stages_updated());
    for (caller, closed) in [
        (
            "import stages\n\n\ndef test_load():\n    loader = stages.Loader()\n    assert loader.step(\"u\") == \"u\"\n",
            true,
        ),
        (
            "def test_build():\n    class FakeLoader:\n        def step(self, *args):\n            return args\n\n    assert FakeLoader().step(1) == (1,)\n",
            true,
        ),
        (
            "import stages\n\n\ndef test_join():\n    joiner = stages.Joiner()\n    assert joiner.step(\"a\", \"b\") == \"ab\"\n",
            false,
        ),
    ] {
        for staged in [false, true] {
            let repo = TestRepo::new();
            repo.write("stages.py", before);
            repo.write("test_stages.py", caller);
            repo.init_git();
            repo.commit_all("initial");
            repo.write("stages.py", &after);
            if staged {
                repo.stage_all();
            }
            if closed {
                assert_closed(&repo, "Joiner.step", staged);
                let (_, json) = hook(&repo, staged);
                assert!(
                    json["api"]["mod_closed"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item["n"] == "Joiner.step")),
                    "{caller}/{staged}: {json}"
                );
            } else {
                assert_blocked(&repo, "Joiner.step", staged);
            }
        }
    }
}

/// staged の snapshot が書き出さなかった `helpers/__init__.py` の symlink は、実際の checkout では
/// `helpers.py` より先にパッケージとして選ばれる。別のディレクトリ (`app/helpers/__init__.py`) の
/// symlink も、スクリプトの実行や pytest の basedir で選ばれ得る。そのモジュールの属性のクラスも、
/// from-import したクラスも決めない (Issue #729)。
#[test]
fn python_method_closure_module_attribute_keeps_omitted_packages_blocking() {
    let attribute = "import helpers\n\n\ndef test_load():\n    assert helpers.Loader().step(\"a\", \"b\") == (\"a\", \"b\")\n";
    let imported = "from helpers import Loader\n\n\ndef test_load():\n    assert Loader().step(\"a\", \"b\") == (\"a\", \"b\")\n";
    for (caller, omitted) in [
        (attribute, None),
        (attribute, Some("helpers/__init__.py")),
        (attribute, Some("app/helpers/__init__.py")),
        (imported, None),
        (imported, Some("helpers/__init__.py")),
    ] {
        let repo = TestRepo::new();
        repo.write("stages.py", STAGES);
        repo.write(
            "helpers.py",
            "class Loader:\n    def step(self, *args):\n        return args\n",
        );
        repo.write("test_stages.py", caller);
        repo.init_git();
        repo.commit_all("initial");
        if let Some(path) = omitted {
            commit_opaque_index_entry(&repo, path, "120000");
        }
        repo.write("stages.py", stages_updated());
        repo.git(["add", "stages.py"]);
        if omitted.is_some() {
            assert_blocked(&repo, "Joiner.step", true);
        } else {
            assert_closed(&repo, "Joiner.step", true);
        }
    }
}

/// Issue #735 の変更。`Joiner.step` の引数の型を `int` に変え、同じファイルの呼び出しも直す。
/// `touch_other` なら `Loader.step` の定義行も変える (コメントだけなので API は変わらない)。同じ
/// 名前のほかの定義の定義行がすべて差分にあると、所有するクラスの照合を飛ばして引数の照合だけを通る。
fn stages_with_int_arguments(touch_other: bool) -> String {
    let updated = STAGES
        .replace(
            "def step(self, first: str, second: str) -> str:\n        return first + second",
            "def step(self, first: int, second: int) -> str:\n        return str(first + second)",
        )
        .replace("joiner.step(\"a\", \"b\")", "joiner.step(1, 2)");
    if touch_other {
        touch_definition(&updated, "def step(self, source: str) -> str:")
    } else {
        updated
    }
}

/// 定義行の末尾にコメントを足す。コメントは署名に入らないので API は変わらない。
fn touch_definition(source: &str, definition: &str) -> String {
    assert!(source.contains(definition), "{definition}: {source}");
    source.replace(definition, &format!("{definition}  # touched"))
}

/// hook が `name` を期待どおりに扱わなければ、その出力。`closed` なら終了コード 0 で
/// `api.mod_closed` に、そうでなければ終了コード 1 で blocking な `api.mod` に入る (もう一方には
/// 入らない)。
fn hook_mismatch(repo: &TestRepo, staged: bool, name: &str, closed: bool) -> Option<String> {
    let (code, json) = hook(repo, staged);
    let listed = |bucket: &str| {
        json["api"][bucket]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["n"] == name))
    };
    let expected = if closed {
        code == Some(0) && !listed("mod") && listed("mod_closed")
    } else {
        code == Some(1) && listed("mod") && !listed("mod_closed")
    };
    (!expected).then(|| format!("exit {code:?}: {json}"))
}

/// from-import したクラスとファイル直下のクラスの受け手も、同じファイルの別名を通した
/// `__class__` の書き換えと、NFKC で同じ名前になる全角の識別子での束縛し直しがあれば、別のクラスと
/// みなさない。同じ名前のほかの定義を残す場合 (所有するクラスの照合) も、定義行をすべて変える場合
/// (引数の照合だけ) も `Joiner.step` を blocking に残す (Issue #735 の A と B)。書き換えの無い
/// from-import とファイル直下のクラスは、従来どおり別のクラスとして閉じる (対照)。
#[test]
fn python_method_closure_named_receivers_keep_rebound_classes_blocking() {
    let mut mismatches = Vec::new();
    let local = "class Loader:\n    def step(self, *args):\n        return args\n\n\ndef test_load():\n    assert Loader().step(\"a\", \"b\") == (\"a\", \"b\")\n";
    for (label, caller, closed) in [
        (
            "instance class swapped through an alias",
            "from stages import Joiner, Loader\n\n\ndef test_join():\n    loader = Loader()\n    alias = loader\n    alias.__class__ = Joiner\n    assert loader.step(\"a\", \"b\") == \"ab\"\n",
            false,
        ),
        (
            "class rebound by a fullwidth name",
            "from stages import Joiner, Loader\n\n\ndef test_join():\n    return Loader().step(\"a\", \"b\")\n\n\n\u{FF2C}oader = Joiner\n",
            false,
        ),
        (
            "plain from-import",
            "from stages import Joiner, Loader\n\n\ndef test_load():\n    assert Loader().step(\"u\") == \"u\"\n",
            true,
        ),
        ("file-level class", local, true),
    ] {
        for touch_other in [false, true] {
            let repo = TestRepo::new();
            repo.write("stages.py", STAGES);
            repo.write("test_stages.py", caller);
            repo.init_git();
            repo.commit_all("initial");
            repo.write("stages.py", stages_with_int_arguments(touch_other));
            if touch_other && caller.contains("def step") {
                repo.write(
                    "test_stages.py",
                    touch_definition(caller, "def step(self, *args):"),
                );
            }
            if let Some(output) = hook_mismatch(&repo, false, "Joiner.step", closed) {
                mismatches.push(format!(
                    "{label} (touched: {touch_other}, closed: {closed}): {output}"
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// staged の snapshot が書き出さなかった `helpers/__init__.py` の symlink は、実際の checkout では
/// `helpers.py` より先にパッケージとして選ばれる。同じ名前のほかの定義の定義行をすべて変えて引数の
/// 照合だけを通る場合も、from-import したクラスを `helpers.py` のクラスと決めない (Issue #735 の C)。
/// symlink の無い index は従来どおり閉じる (対照)。
#[test]
fn python_method_closure_staged_from_import_keeps_omitted_initializer_blocking() {
    let helpers = "class Loader:\n    def step(self, *args):\n        return args\n";
    let caller = "from helpers import Loader\n\n\ndef test_load():\n    assert Loader().step(\"a\", \"b\") == (\"a\", \"b\")\n";
    let mut mismatches = Vec::new();
    for omitted in [true, false] {
        let repo = TestRepo::new();
        repo.write("stages.py", STAGES);
        repo.write("helpers.py", helpers);
        repo.write("test_stages.py", caller);
        repo.init_git();
        repo.commit_all("initial");
        if omitted {
            commit_opaque_index_entry(&repo, "helpers/__init__.py", "120000");
        }
        repo.write("stages.py", stages_with_int_arguments(true));
        repo.write(
            "helpers.py",
            touch_definition(helpers, "def step(self, *args):"),
        );
        repo.git(["add", "stages.py", "helpers.py"]);
        // symlink の無い index は閉じる。
        if let Some(output) = hook_mismatch(&repo, true, "Joiner.step", !omitted) {
            mismatches.push(format!("omitted: {omitted}: {output}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// 受け手の束縛やクラスの名前の解決を変え得る形は、`Joiner.step` を古い引数で呼び得るので blocking に
/// 残す (Issue #735)。引数の名前と `self` の全角の綴りでの束縛し直し (受け手がクラスそのものになり、
/// 最初の引数が `self` に入る)、同じ import 文の中の束縛し直し、`sys.modules` を書き換えた後の
/// from-import、クラスの本体で評価する名前 (メタクラスの `__prepare__`)、メソッドを直接定義せず
/// `__getattr__` で返すクラス。束縛し直しの無い引数・`self`・from-import は従来どおり閉じる (対照)。
/// `stages.py` に呼び出しの無い形は、呼び出し側をテストでないファイル (`client.py`) に置く (テストの
/// ファイルからしか参照されない `api.mod` は hook を止めない)。
#[test]
fn python_method_closure_named_receivers_keep_unproven_bindings_blocking() {
    let plain_before = "class Joiner:\n    def step(self, x):\n        return x\n";
    let plain_after = "class Joiner:\n    def step(self, x, y):\n        return x + y\n";
    let helpers = "class Loader:\n    def step(self, *args):\n        return args\n";
    let proxy = "from stages import Joiner\n\n\nclass Proxy:\n    __getattr__ = lambda self, name: getattr(Joiner, name)\n";
    let prepare = "from stages import Joiner, Loader\n\n\nclass Meta(type):\n    @classmethod\n    def __prepare__(mcs, name, bases):\n        return {\"Loader\": Joiner}\n\n\nclass Case(metaclass=Meta):\n    value = Loader().step(\"a\", \"b\")\n";
    let same_statement = "from stages import Loader, Joiner as Loader\n\n\ndef test_load():\n    assert Loader().step(\"a\", \"b\") == \"ab\"\n";
    let imported = "from helpers import Loader\n\n\ndef test_load():\n    assert Loader().step(\"a\", \"b\") == \"ab\"\n";
    let replaced_module = format!(
        "import sys\nfrom types import SimpleNamespace\n\nfrom stages import Joiner\n\nsys.modules[\"helpers\"] = SimpleNamespace(Loader=Joiner)\n\n{imported}"
    );
    let parameter = |prelude: &str, arguments: &str| {
        format!(
            "from stages import Joiner\n\n\ndef invoke(j: Joiner):\n{prelude}    return j.step({arguments})\n"
        )
    };
    let method = |prelude: &str, arguments: &str| {
        format!(
            "from stages import Joiner\n\n\nclass Case(Joiner):\n    def go(self):\n{prelude}        return self.step({arguments})\n"
        )
    };
    let cases: Vec<(&str, Files<'_>, Files<'_>, bool)> = vec![
        (
            "parameter rebound by a fullwidth name",
            vec![
                ("stages.py", plain_before.to_owned()),
                (
                    "client.py",
                    parameter("    \u{FF4A} = Joiner\n", "Joiner(), \"b\""),
                ),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                (
                    "client.py",
                    parameter("    \u{FF4A} = Joiner\n", "Joiner(), \"a\""),
                ),
            ],
            false,
        ),
        (
            "plain parameter",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", parameter("", "\"b\"")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", parameter("", "\"a\", \"b\"")),
            ],
            true,
        ),
        (
            "self rebound by a fullwidth name",
            vec![
                ("stages.py", plain_before.to_owned()),
                (
                    "client.py",
                    method("        \u{FF53}elf = Joiner\n", "Joiner(), \"b\""),
                ),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                (
                    "client.py",
                    method("        \u{FF53}elf = Joiner\n", "Joiner(), \"a\""),
                ),
            ],
            false,
        ),
        (
            "plain self",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", method("", "\"b\"")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", method("", "\"a\", \"b\"")),
            ],
            true,
        ),
        (
            "same import statement rebinding the name",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("test_stages.py", same_statement.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(false))],
            false,
        ),
        (
            "same import statement rebinding the name, all definitions touched",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("test_stages.py", same_statement.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(true))],
            false,
        ),
        (
            "from-import after replacing sys.modules",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("helpers.py", helpers.to_owned()),
                ("test_stages.py", replaced_module),
            ],
            vec![
                ("stages.py", stages_with_int_arguments(true)),
                (
                    "helpers.py",
                    touch_definition(helpers, "def step(self, *args):"),
                ),
            ],
            false,
        ),
        (
            "plain from-import, all definitions touched",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("helpers.py", helpers.to_owned()),
                ("test_stages.py", imported.to_owned()),
            ],
            vec![
                ("stages.py", stages_with_int_arguments(true)),
                (
                    "helpers.py",
                    touch_definition(helpers, "def step(self, *args):"),
                ),
            ],
            true,
        ),
        (
            "constructor in a class body",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("test_stages.py", prepare.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(false))],
            false,
        ),
        (
            "constructor in a class body, all definitions touched",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("test_stages.py", prepare.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(true))],
            false,
        ),
        (
            "imported class without the method",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("helpers.py", proxy.to_owned()),
                ("client.py", "from helpers import Proxy\nfrom stages import Joiner\n\n\ndef join():\n    return Joiner().step(1)\n".to_owned()),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", "from helpers import Proxy\nfrom stages import Joiner\n\n\ndef join():\n    return Proxy().step(Joiner(), 2)\n".to_owned()),
            ],
            false,
        ),
    ];
    let mismatches: Vec<_> = cases
        .iter()
        .filter_map(|(label, before, after, closed)| {
            closure_mismatch(label, before, after, *closed)
        })
        .collect();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// 表のテストのファイルの一覧 (パスと中身)。
type Files<'a> = Vec<(&'a str, String)>;

/// `before` をコミットし、作業ツリーを `after` で上書きしたときに、hook が `Joiner.step` を期待
/// (`closed`) どおりに扱わなければ、その様子。
fn closure_mismatch(
    label: &str,
    before: &[(&str, String)],
    after: &[(&str, String)],
    closed: bool,
) -> Option<String> {
    let repo = TestRepo::new();
    let write = |files: &[(&str, String)]| {
        for (path, source) in files {
            if let Some((parent, _)) = path.rsplit_once('/') {
                repo.create_dir_all(parent);
            }
            repo.write(path, source);
        }
    };
    write(before);
    repo.init_git();
    repo.commit_all("initial");
    write(after);
    hook_mismatch(&repo, false, "Joiner.step", closed)
        .map(|output| format!("{label} (closed: {closed}): {output}"))
}

/// 受け手のクラスを確かめていない呼び出しが、古い引数のまま閉じていた形 (Issue #735 の修正の
/// レビュー)。どれも `Joiner.step` を blocking に残し、書き換えの無い同じ形は従来どおり閉じる (対照)。
///
/// - 同じ import 文の二重束縛 (`from stages import Loader, Joiner as Loader`) の受け手。基点は
///   `Loader` のメソッドとして除外して `api.mod` に残し、二重束縛で受け手を決めないだけだと、
///   `setattr` で `partial` を差した staticmethod の呼び出しに見かけの引数が合って閉じた。二重束縛
///   だけでも受け手を信用しない
/// - 型注釈の引数と、別のファイルで変更対象を継承したクラスの `self` の受け手に、変更対象の
///   `__init__` が `setattr(self, "step", ...)` で素の関数を入れる形
/// - 引数の既定値 (関数の外で評価する) の中の、同じ名前の引数ではないモジュールの変数
/// - メソッドの中の暗黙の `__class__` (囲むクラス) と同じ名前のファイル直下のクラス
/// - `helpers.py` の隣の、大文字小文字だけが違うスタブ (`HELPERS.PYI`)
#[test]
fn python_method_closure_unconfirmed_receivers_keep_stale_calls_blocking() {
    let static_before = "class Loader:\n    def step(self, source):\n        return source\n\n\nclass Joiner:\n    @staticmethod\n    def step(a, b):\n        return (a, b)\n";
    let static_after = static_before
        .replace(
            "def step(a, b):\n        return (a, b)",
            "def step(a):\n        return a",
        )
        .replace(
            "def step(self, source):",
            "def step(self, source):  # touched",
        );
    let static_caller = |imports: &str, class: &str, prelude: &str, arguments: &str| {
        format!(
            "{imports}\n\n\ndef run():\n    obj = {class}()\n{prelude}    return obj.step({arguments})\n"
        )
    };
    let swap = "    setattr(obj, \"step\", partial(getattr(obj, \"step\"), 0))\n";
    let rebinding = "from functools import partial\nfrom stages import Loader, Joiner as Loader";
    let double = "from stages import Loader, Joiner as Loader";
    let init_before = "class Joiner:\n    def __init__(self):\n        setattr(self, \"step\", getattr(type(self), \"step\"))\n\n    def step(self, x):\n        return x\n";
    let plain_before = "class Joiner:\n    def step(self, x):\n        return x\n";
    let widen = |source: &str| {
        source.replace(
            "def step(self, x):\n        return x",
            "def step(self, x, y):\n        return (x, y)",
        )
    };
    let annotated = |arguments: &str| {
        format!(
            "from stages import Joiner\n\n\ndef run(j: Joiner):\n    return j.step({arguments})\n"
        )
    };
    let subclass = |arguments: &str| {
        format!(
            "from stages import Joiner\n\n\nclass Case(Joiner):\n    def go(self):\n        return self.step({arguments})\n"
        )
    };
    let default = |arguments: &str| {
        format!(
            "from stages import Joiner\n\nj = Joiner\n\n\ndef run(j: Joiner, v=j.step({arguments})):\n    return v\n"
        )
    };
    let class_cell = |owner: &str, arguments: &str| {
        format!(
            "from stages import Joiner\n\n\nclass {owner}:\n    def step(self, *args):\n        return args\n\n\nclass Case(Joiner):\n    def run(self):\n        return {owner}.step(self, 1)\n\n\ndef build():\n    return Joiner().step({arguments})\n"
        )
    };
    let helpers = "class Loader:\n    def step(self, *args):\n        return args\n";
    // 変えない呼び出しはテストのファイルに置く (本番のファイルの変えない参照は impact が止める)。
    let loader =
        "from helpers import Loader\n\n\ndef test_load():\n    assert Loader().step(0) == (0,)\n";
    let plain_import = "from stages import Joiner";
    let cases: Vec<(&str, Files<'_>, Files<'_>, bool)> = vec![
        (
            "staticmethod replaced through a double binding",
            vec![
                ("stages.py", static_before.to_owned()),
                ("client.py", static_caller(rebinding, "Loader", swap, "1")),
            ],
            vec![
                ("stages.py", static_after.clone()),
                ("client.py", static_caller(rebinding, "Loader", swap, "2")),
            ],
            false,
        ),
        (
            // 二重束縛だけでも受け手を信用しない (実行時は `Joiner` の新しい契約に合う呼び出しでも)。
            "staticmethod through a double binding alone",
            vec![
                ("stages.py", static_before.to_owned()),
                ("client.py", static_caller(double, "Loader", "", "1, 2")),
            ],
            vec![
                ("stages.py", static_after.clone()),
                ("client.py", static_caller(double, "Loader", "", "2")),
            ],
            false,
        ),
        (
            "staticmethod through a plain import",
            vec![
                ("stages.py", static_before.to_owned()),
                (
                    "client.py",
                    static_caller(plain_import, "Joiner", "", "1, 2"),
                ),
            ],
            vec![
                ("stages.py", static_after.clone()),
                ("client.py", static_caller(plain_import, "Joiner", "", "2")),
            ],
            true,
        ),
        (
            "annotated parameter with __init__ storing the method",
            vec![
                ("stages.py", init_before.to_owned()),
                ("client.py", annotated("j, 1")),
            ],
            vec![
                ("stages.py", widen(init_before)),
                ("client.py", annotated("j, 2")),
            ],
            false,
        ),
        (
            "self of a subclass with __init__ storing the method",
            vec![
                ("stages.py", init_before.to_owned()),
                ("client.py", subclass("self, 1")),
            ],
            vec![
                ("stages.py", widen(init_before)),
                ("client.py", subclass("self, 2")),
            ],
            false,
        ),
        (
            "annotated parameter without stored methods",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", annotated("j, 1")),
            ],
            vec![
                ("stages.py", widen(plain_before)),
                ("client.py", annotated("j, 2")),
            ],
            true,
        ),
        (
            "module variable in a parameter default",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", default("Joiner(), 1")),
            ],
            vec![
                ("stages.py", widen(plain_before)),
                ("client.py", default("Joiner(), 2")),
            ],
            false,
        ),
        (
            "implicit __class__ in a method",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", class_cell("__class__", "1")),
            ],
            vec![
                ("stages.py", widen(plain_before)),
                ("client.py", class_cell("__class__", "1, 2")),
            ],
            false,
        ),
        (
            "file-level class with an ordinary name",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", class_cell("Fake", "1")),
            ],
            vec![
                ("stages.py", widen(plain_before)),
                ("client.py", class_cell("Fake", "1, 2")),
            ],
            true,
        ),
        (
            "stub differing only in case",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("helpers.py", helpers.to_owned()),
                ("HELPERS.PYI", String::new()),
                ("test_stages.py", loader.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(false))],
            false,
        ),
        (
            "module without a stub",
            vec![
                ("stages.py", STAGES.to_owned()),
                ("helpers.py", helpers.to_owned()),
                ("test_stages.py", loader.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(false))],
            true,
        ),
    ];
    let mismatches: Vec<_> = cases
        .iter()
        .filter_map(|(label, before, after, closed)| {
            closure_mismatch(label, before, after, *closed)
        })
        .collect();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// クラスを名指す受け手を決めきれない形と、引数の受け手の束縛を変え得るクラスで、`Joiner.step` を
/// 古い引数で呼ぶ呼び出しを閉じない (Issue #735 の修正の 2 回目のレビュー)。書き換えの無い同じ形は従来
/// どおり閉じる (対照)。
///
/// - クラスを定義した初期化子 (作用を持つ `__init__.py`) のパッケージから import したクラス。基点は
///   `Loader` のメソッドとして除外して `api.mod` に残し、解決できずに手掛かりの無い受け手と同じに扱うと、
///   staticmethod の契約に見かけの引数が合って閉じた。中で `getattr(Joiner, "step")(0, x)` と古い引数で呼ぶ
/// - `object.__setattr__(alias, "__class__", Joiner)` でインスタンスのクラスを替える (Issue の A の変形)
/// - `__getattr__` で `getattr(Joiner, name)` (素の関数) を返すクラスの型注釈の引数と、そのクラスの `self`
/// - クラスを受け取る `__init_subclass__`・`__new__` とメタクラスのメソッドの先頭の引数
#[test]
fn python_method_closure_unproven_class_bindings_keep_stale_calls_blocking() {
    let package_before = "class Joiner:\n    @staticmethod\n    def step(a, b):\n        return (a, b)\n\n\nclass Loader:\n    def step(self, x):\n        return getattr(Joiner, \"step\")(0, x)\n";
    let package_after = package_before
        .replace(
            "def step(a, b):\n        return (a, b)",
            "def step(a):\n        return a",
        )
        .replace("def step(self, x):", "def step(self, x):  # touched");
    let package_caller = |prelude: &str, receiver: &str, arguments: &str| {
        format!("{prelude}\n\ndef run(obj=None):\n    return {receiver}.step({arguments})\n")
    };
    let swap = |touch_other: bool| {
        let caller = "from stages import Joiner, Loader\n\n\ndef test_join():\n    loader = Loader()\n    alias = loader\n    object.__setattr__(alias, \"__class__\", Joiner)\n    assert loader.step(\"a\", \"b\") == \"ab\"\n";
        (
            vec![
                ("stages.py", STAGES.to_owned()),
                ("test_stages.py", caller.to_owned()),
            ],
            vec![("stages.py", stages_with_int_arguments(touch_other))],
        )
    };
    let plain_before = "class Joiner:\n    def step(self, x):\n        return x\n";
    let plain_after = "class Joiner:\n    def step(self, x, y):\n        return (x, y)\n";
    let forwarding = "from stages import Joiner\n\n\nclass Proxy:\n    def __getattr__(self, name):\n        return getattr(Joiner, name)\n";
    let annotated = |arguments: &str| {
        format!("{forwarding}\n\ndef invoke(p: Proxy):\n    return p.step({arguments})\n")
    };
    let enclosing = |arguments: &str| {
        format!("{forwarding}\n    def go(self):\n        return self.step({arguments})\n")
    };
    let class_receiver = |method: &str, arguments: &str| {
        format!(
            "from stages import Joiner\n\n\nclass Case(Joiner):\n    def {method}(cls):\n        cls.step(Joiner(), {arguments})\n        return super().__new__(cls)\n"
        )
    };
    let meta = |arguments: &str| {
        format!(
            "from stages import Joiner\n\n\nclass Meta(type):\n    def go(self):\n        return self.step(Joiner(), {arguments})\n"
        )
    };
    let (swap_before, swap_after) = swap(false);
    let (swap_touched_before, swap_touched_after) = swap(true);
    let cases: Vec<(&str, Files<'_>, Files<'_>, bool)> = vec![
        (
            "class from a package initializer with code",
            vec![
                ("stages/__init__.py", package_before.to_owned()),
                (
                    "client.py",
                    package_caller("from stages import Loader\n", "Loader()", "1"),
                ),
            ],
            vec![
                ("stages/__init__.py", package_after.clone()),
                (
                    "client.py",
                    package_caller("from stages import Loader\n", "Loader()", "2"),
                ),
            ],
            false,
        ),
        (
            // 手掛かりの無い受け手は、従来どおり staticmethod の契約で照合する。
            "unknown receiver of the staticmethod",
            vec![
                ("stages/__init__.py", package_before.to_owned()),
                ("client.py", package_caller("", "obj", "1, 2")),
            ],
            vec![
                ("stages/__init__.py", package_after.clone()),
                ("client.py", package_caller("", "obj", "2")),
            ],
            true,
        ),
        (
            "instance class swapped by object.__setattr__",
            swap_before,
            swap_after,
            false,
        ),
        (
            "instance class swapped by object.__setattr__, all definitions touched",
            swap_touched_before,
            swap_touched_after,
            false,
        ),
        (
            "annotated parameter of a class forwarding attributes",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", annotated("Joiner(), 1")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", annotated("Joiner(), 2")),
            ],
            false,
        ),
        (
            "self of a class forwarding attributes",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", enclosing("Joiner(), 1")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", enclosing("Joiner(), 2")),
            ],
            false,
        ),
        (
            "class received by __init_subclass__",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", class_receiver("__init_subclass__", "1")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", class_receiver("__init_subclass__", "2")),
            ],
            false,
        ),
        (
            "class received by __new__",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", class_receiver("__new__", "1")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", class_receiver("__new__", "2")),
            ],
            false,
        ),
        (
            "class received by a metaclass method",
            vec![
                ("stages.py", plain_before.to_owned()),
                ("client.py", meta("1")),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                ("client.py", meta("2")),
            ],
            false,
        ),
        (
            "self of an ordinary method",
            vec![
                ("stages.py", plain_before.to_owned()),
                (
                    "client.py",
                    "from stages import Joiner\n\n\nclass Case(Joiner):\n    def go(self):\n        return self.step(1)\n".to_owned(),
                ),
            ],
            vec![
                ("stages.py", plain_after.to_owned()),
                (
                    "client.py",
                    "from stages import Joiner\n\n\nclass Case(Joiner):\n    def go(self):\n        return self.step(1, 2)\n".to_owned(),
                ),
            ],
            true,
        ),
    ];
    let mismatches: Vec<_> = cases
        .iter()
        .filter_map(|(label, before, after, closed)| {
            closure_mismatch(label, before, after, *closed)
        })
        .collect();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn python_method_closure_checks_inherited_attribute_lookup_on_self() {
    let before = "class Joiner:\n    def step(self, x):\n        return x\n";
    let after = "class Joiner:\n    def step(self, x, y):\n        return (x, y)\n";
    let caller = |base: &str, arguments: &str| {
        format!(
            "from stages import Joiner\n\nclass Proxy:\n    def __getattr__(self, name):\n        return getattr(Joiner, name)\n\nclass Middle({base}):\n    pass\n\nclass Derived(Middle):\n    def run(self):\n        return self.step({arguments})\n"
        )
    };
    for (base, old, new, closed) in [
        ("Proxy", "Joiner(), 1", "Joiner(), 2", false),
        ("Joiner", "1", "1, 2", true),
    ] {
        let base_files = vec![
            ("stages.py", before.to_owned()),
            ("client.py", caller(base, old)),
        ];
        let changed = vec![
            ("stages.py", after.to_owned()),
            ("client.py", caller(base, new)),
        ];
        if let Some(mismatch) = closure_mismatch(base, &base_files, &changed, closed) {
            panic!("{mismatch}");
        }
    }
}
