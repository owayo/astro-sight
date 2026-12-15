use super::support::{TestRepo, cargo_bin};
use serde_json::Value;

fn hook(repo: &TestRepo, exit: i32) -> Value {
    let out = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    if out.stderr.is_empty() {
        assert_eq!(exit, 0);
        return Value::Null;
    }
    serde_json::from_slice(&out.stderr).unwrap()
}

fn type_clients() -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("View.java", "package ui;\nimport model.*;\nclass View {\n    Card card;\n    Readable reader;\n    Size size;\n    Item item;\n}\n");
    repo
}

#[test]
fn java_annotations_alone_do_not_change_the_type() {
    let repo = type_clients();
    let write = |annotation: &str| {
        for (name, header) in [
            ("Card", "class Card"),
            ("Readable", "interface Readable"),
            ("Size", "enum Size"),
            ("Item", "record Item(int id)"),
        ] {
            repo.write(
                format!("{name}.java"),
                format!("package model;\n{annotation}public {header} {{}}\n"),
            );
        }
    };
    write("");
    repo.commit_all("base");
    write("@Deprecated\n@SuppressWarnings(\n    {\"serial\", \"private\"})\n");
    hook(&repo, 0);
    repo.commit_all("annotate");
    write("");
    hook(&repo, 0);
}

#[test]
fn java_type_change_after_annotation_reaches_clients() {
    let repo = type_clients();
    let cases = [
        ("Card", "public class Card", "class Card"),
        (
            "Readable",
            "public interface Readable<T>\n    extends Base",
            "public interface Readable<T>\n    extends Other",
        ),
        (
            "Size",
            "public enum Size",
            "public enum Size\n    implements java.io.Serializable",
        ),
        (
            "Item",
            "public record Item(int id)",
            "public record Item(long id)",
        ),
    ];
    let write = |name: &str, header: &str| {
        repo.write(
            format!("{name}.java"),
            format!("package model;\n@Deprecated\n{header} {{}}\n"),
        );
    };
    for (name, old, _) in cases {
        write(name, old);
    }
    repo.commit_all("base");
    for (name, _, new) in cases {
        write(name, new);
    }

    let review = repo.run_json("review", &["--git"]);
    let result = hook(&repo, 1);
    for (name, old, new) in cases {
        let change = review["api_changes"]["modified"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("{review}"));
        assert_eq!(change["old_signature"], old.replace("\n    ", " "));
        assert_eq!(change["new_signature"], new.replace("\n    ", " "));
        assert!(
            result["api"]["mod"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == name),
            "{result}"
        );
        assert!(
            result["impacts"].as_array().unwrap().iter().any(|c| {
                c["src"] == format!("{name}.java") && c["refs"][0]["p"] == "View.java"
            }),
            "{result}"
        );
    }
}

#[test]
fn java_removed_method_distinguishes_unrelated_calls_and_definitions() {
    let unrelated = "void go() { rename(1); }\n    private void rename(int id) {}";
    let definition = "private void rename(int id) {}";
    for (first, second, exit) in [
        (unrelated, "class Second {}", 0),
        (
            unrelated,
            "class Second { void go() { rename(2); } private void rename(int id) {} }",
            0,
        ),
        (
            definition,
            "class Second { private void rename(int id) {} }",
            0,
        ),
        (
            unrelated,
            "class Second { void go() { new api.Service().rename(1, \"x\"); } private void rename(int id) {} }",
            1,
        ),
        (
            unrelated,
            "class Second extends api.Service { void go() { rename(1, \"x\"); } private void rename(int id) {} }",
            1,
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write("Service.java", "package api;\npublic class Service {\n    public void rename(int id, String name) {}\n    public void save(int id) {}\n}\n");
        let client = |call: &str| {
            repo.write("Client.java", format!("package api;\nclass Client {{\n    void go(Service s) {{\n        s.{call};\n    }}\n}}\n"));
        };
        client("rename(1, \"x\")");
        repo.write(
            "First.java",
            format!("package jobs;\nclass First {{\n    {first}\n}}\n"),
        );
        repo.write("Second.java", format!("package jobs;\n{second}\n"));
        repo.commit_all("initial");
        repo.write(
            "Service.java",
            "package api;\npublic class Service {\n    public void save(int id) {}\n}\n",
        );
        client("save(1)");
        let result = hook(&repo, exit);
        let key = if exit == 0 { "rm_dead" } else { "rm" };
        assert_eq!(result["api"][key][0]["n"], "Service.rename", "{result}");
    }
}

#[test]
fn java_type_impact_resolves_each_use_against_its_package() {
    let repo = TestRepo::new();
    repo.init_git();
    for app in ["blog", "shop"] {
        repo.create_dir_all(app);
        repo.write(
            format!("{app}/Card.java"),
            format!("package {app}.model;\npublic class Card {{}}\n"),
        );
        repo.write(format!("{app}/View.java"), format!("package {app}.ui;\nimport {app}.model.Card;\nclass View {{\n    Object card = new Card();\n}}\n"));
        repo.write(
            format!("{app}/Local.java"),
            format!("package {app}.model;\nclass Local {{\n    Object card = new Card();\n}}\n"),
        );
        repo.write(format!("{app}/Star.java"), format!("package {app}.ui;\nimport {app}.model.*;\nclass Star {{\n    Object card = new Card();\n}}\n"));
    }
    repo.write("blog/Cross.java", "package blog.ui;\nimport shop.model.Card;\nclass Cross {\n    Object card = new Card();\n}\n");
    repo.write("Mixed.java", "package ui;\nimport blog.model.Card;\nclass Mixed {\n    Object a = new Card();\n    Object b = new shop.model.Card();\n    Object c = new blog.model.Card();\n}\n");
    repo.write(
        "Unknown.java",
        "package ui;\nimport blog.model.*;\nimport shop.model.*;\nclass Unknown { Card value; }\n",
    );
    repo.commit_all("base");
    repo.write(
        "shop/Card.java",
        "package shop.model;\npublic class Card implements java.io.Serializable {}\n",
    );
    let result = hook(&repo, 1);
    let sites = |key: &str| {
        let mut hits = result[key][0]["refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["p"].as_str().unwrap(), r["ln"].as_u64().unwrap()))
            .collect::<Vec<_>>();
        hits.sort_unstable();
        hits
    };
    assert_eq!(
        sites("impacts"),
        [
            ("Mixed.java", 4),
            ("Unknown.java", 3),
            ("blog/Cross.java", 3),
            ("shop/Local.java", 2),
            ("shop/Star.java", 3),
            ("shop/View.java", 3)
        ],
        "{result}"
    );
    assert_eq!(
        sites("impact_info"),
        [("blog/Cross.java", 1), ("shop/View.java", 1)],
        "{result}"
    );
}
