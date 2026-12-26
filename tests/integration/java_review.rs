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

#[test]
fn java_override_resolution_keeps_custom_annotations_and_plain_methods() {
    let other = "package meta;\npublic @interface Override {}";
    let local = "package demo;\n@interface Override {}";
    for (annotation, imports, declaration, blocks) in [
        ("@meta.Override", "", other, true),
        ("@Override", "import meta.Override;", other, true),
        ("@Override", "", local, true),
        ("", "", other, true),
        ("@Override", "", other, false),
        ("@java.lang.Override", "", local, false),
        ("@Override", "import java.lang.Override;", local, false),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        // パッケージ限定の型は、型名とファイル名が一致するとは限らない。
        let file = if declaration == other {
            "Override.java"
        } else {
            "Markers.java"
        };
        repo.write(file, format!("{declaration}\n"));
        let inherited = if blocks {
            ""
        } else {
            "public int work(int x) { return x; } public int work(int x, int y) { return y; }"
        };
        repo.write(
            "Base.java",
            format!("package demo; class Base {{ {inherited} }}\n"),
        );
        let (modifier, receiver) = if matches!(annotation, "@meta.Override" | "") {
            ("static ", "Service")
        } else {
            ("", "s")
        };
        repo.write(
            "Main.java",
            format!("package demo;\nclass Main {{\n    int run(Service s) {{ return {receiver}.work(1); }}\n}}\n"),
        );
        let service = |params: &str| {
            repo.write("Service.java", format!(
                "package demo;\n{imports}\npublic class Service extends Base {{\n    {annotation} public {modifier}int work({params}) {{ return x; }}\n}}\n"
            ));
        };
        service("int x");
        repo.commit_all("base");
        service("int x, int y");
        let context = repo.run_json("context", &["--git"]);
        let callers = &context["changes"][0]["impacted_callers"];
        assert_eq!(
            callers.as_array().is_some_and(|sites| {
                sites.iter().any(|site| {
                    site["path"] == "Main.java"
                        && site["name"] == "run"
                        && site["symbols"][0] == "work"
                })
            }),
            blocks,
            "{annotation} {imports} {declaration}: {context}"
        );
        let review = hook(&repo, i32::from(blocks));
        assert_eq!(
            review["api"]["mod"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["n"] == "Service.work")),
            blocks,
            "{annotation} {imports} {declaration}: {review}"
        );
    }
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
            "public enum Size\n    implements java.io.Serializable",
            "public enum Size",
        ),
        (
            "Item",
            "public record Item(int id)\n    implements java.io.Serializable",
            "public record Item(int id)",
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
    repo.write(
        "shop/Card.java",
        "package shop.model;\npublic class Card implements java.io.Serializable {}\n",
    );
    repo.write("blog/Cross.java", "package blog.ui;\nimport shop.model.Card;\nclass Cross {\n    Object card = new Card();\n}\n");
    repo.write("Mixed.java", "package ui;\nimport blog.model.Card;\nclass Mixed {\n    Object a = new Card();\n    Object b = new shop.model.Card();\n    Object c = new blog.model.Card();\n}\n");
    repo.write(
        "Unknown.java",
        "package ui;\nimport blog.model.*;\nimport shop.model.*;\nclass Unknown { Card value; }\n",
    );
    repo.commit_all("base");
    repo.write(
        "shop/Card.java",
        "package shop.model;\npublic class Card {}\n",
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

#[test]
fn java_constructor_removal_only_reaches_matching_calls() {
    let repo = TestRepo::new();
    repo.init_git();
    let launch = |args: &str| {
        repo.write("Launcher.java",format!("package ui;\nclass Launcher {{\n    ReportScreen open() {{\n        return new ReportScreen({args});\n    }}\n}}\n"));
    };
    launch("5L");
    repo.write("ReportScreen.java", "package ui;\npublic class ReportScreen {\n    private final Long id;\n    public ReportScreen() {\n        this(null);\n    }\n    public ReportScreen(Long id) {\n        this.id = id;\n    }\n}\n");
    repo.commit_all("base");
    repo.write("ReportScreen.java", "package ui;\npublic class ReportScreen {\n    private final Long id;\n    public ReportScreen() {\n        this.id = null;\n    }\n}\n");
    let result = hook(&repo, 1);
    assert_eq!(
        result["api"]["rm"][0]["n"], "ReportScreen.ReportScreen",
        "{result}"
    );
    assert_eq!(
        result["impacts"][0]["refs"][0]["p"], "Launcher.java",
        "{result}"
    );
    assert_eq!(result["impacts"][0]["refs"][0]["ln"], 3, "{result}");
    launch("");
    hook(&repo, 0);
}

#[test]
fn java_constructor_change_reaches_delegation_and_subclass() {
    let repo = TestRepo::new();
    repo.init_git();
    let card = |param: &str, args: &str| {
        repo.write("Card.java",format!("public class Card {{\n    public Card() {{\n        this({args});\n    }}\n    public Card({param}) {{}}\n}}\n"));
    };
    let sub = |args: &str| {
        repo.write(
            "Sub.java",
            format!(
                "class Sub extends Card {{\n    Sub() {{\n        super({args});\n    }}\n}}\n"
            ),
        );
    };
    card("long id", "1");
    sub("2");
    repo.commit_all("base");
    card("long id, int rank", "1");
    let result = hook(&repo, 1);
    assert_eq!(result["api"]["mod"][0]["n"], "Card.Card", "{result}");
    for path in ["Card.java", "Sub.java"] {
        assert!(
            result["impacts"][0]["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|site| site["p"] == path && site["ln"] == 2),
            "{result}"
        );
    }
    card("long id, int rank", "1, 0");
    sub("2, 0");
    hook(&repo, 0);
}

#[test]
fn java_constructor_private_and_body_changes_do_not_reach_callers() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "Card.java",
        "public class Card {\n    private Card(int n) {}\n    public Card() {}\n}\n",
    );
    repo.write(
        "User.java",
        "class User {\n    Card card = new Card();\n}\n",
    );
    repo.commit_all("base");
    repo.write(
        "Card.java",
        "public class Card {\n    public Card() { System.out.println(1); }\n}\n",
    );
    hook(&repo, 0);
}

#[test]
fn java_constructor_varargs_and_method_references_are_not_proven_safe() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "Card.java",
        "public class Card {\n    public Card() {}\n    public Card(int n, String... tags) {}\n}\n",
    );
    repo.write("User.java","class User {\n    Card card = new Card(1, \"a\", \"b\");\n    java.util.function.IntFunction<Card> make = Card::new;\n}\n");
    repo.commit_all("base");
    repo.write(
        "Card.java",
        "public class Card {\n    public Card() {}\n}\n",
    );
    let result = hook(&repo, 1);
    assert_eq!(result["api"]["rm"][0]["n"], "Card.Card", "{result}");
    assert_eq!(
        result["impacts"][0]["refs"].as_array().unwrap().len(),
        2,
        "{result}"
    );
}

#[test]
fn java_constructor_removal_keeps_implicit_super_calls() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "Card.java",
        "public class Card {\n    public Card() {}\n    public Card(int n) {}\n}\n",
    );
    repo.write("Sub.java","class Sub extends Card {}\nclass Other extends Card {\n    Other() {}\n}\nclass Fixed extends Card {\n    Fixed() { super(1); }\n}\n");
    repo.commit_all("base");
    repo.write(
        "Card.java",
        "public class Card {\n    public Card(int n) {}\n}\n",
    );
    let result = hook(&repo, 1);
    assert_eq!(result["api"]["rm"][0]["n"], "Card.Card", "{result}");
    let sites = result["impacts"][0]["refs"].as_array().unwrap();
    assert_eq!(
        sites
            .iter()
            .map(|s| s["ln"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [0, 2],
        "{result}"
    );
}

#[test]
fn java_modified_method_distinguishes_declared_receivers() {
    for (instance, extra, exit) in [
        (false, "", 0),
        (true, "", 0),
        (false, "Cache.put(\"x\");", 1),
        (true, "Cache c = new Cache(); c.put(\"x\");", 1),
        (true, "Cache jobs = new Cache(); jobs.put(\"x\");", 1),
        (
            true,
            "Object o = params.get(\"key\"); if (!(o instanceof Cache jobs)) return; jobs.put(\"x\");",
            1,
        ),
        (
            false,
            "var other = new HashMap<String, String>(); other.put(\"k\", \"v\");",
            1,
        ),
        (false, "getMap().put(\"k\", \"v\");", 1),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        let change = |more: &str, ttl: &str| {
            let modifier = if instance { "" } else { "static " };
            let recv = if instance {
                "Cache c = new Cache(); c"
            } else {
                "Cache"
            };
            repo.write("Cache.java",format!("package demo;\npublic class Cache {{\n    public {modifier}boolean put(String key{more}) {{ return !key.isEmpty(); }}\n}}\n"));
            repo.write("App.java",format!("package demo;\nclass App {{\n    void go() {{\n        {recv}.put(\"user\"{ttl});\n    }}\n}}\n"));
        };
        change("", "");
        repo.write("Worker.java",format!("package demo;\nimport java.util.HashMap;\nimport java.util.Map;\nclass Worker {{\n    Map<String, String> jobs = new HashMap<>();\n    Map<String,String> getMap() {{return jobs;}}\n    void run(Map<String, String> params) {{\n        Map<String, String> map = new HashMap<>();\n        map.put(\"job\", \"done\");\n        params.put(\"job\", \"done\");\n        jobs.put(\"job\", \"done\");\n        this.jobs.put(\"job\", \"done\");\n        {extra}\n    }}\n}}\n"));
        repo.commit_all("base");
        change(", int ttl", ", 60");
        let result = hook(&repo, exit);
        let key = if exit == 0 { "mod_closed" } else { "mod" };
        assert_eq!(result["api"][key][0]["n"], "Cache.put", "{result}");
    }
}

#[test]
fn java_modified_static_method_keeps_possible_inherited_calls() {
    for (parent, decl, exit) in [
        ("", "static void put(String key) {}", 0),
        (" extends Cache", "", 1),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write(
            "Other.java",
            format!("package demo;\nclass Other{parent} {{\n    {decl}\n}}\n"),
        );
        repo.write(
            "Worker.java",
            "package demo;\nclass Worker {\n    void run() { Other.put(\"job\"); }\n}\n",
        );
        repo.write(
            "Cache.java",
            "package demo;\npublic class Cache {\n    public static void put(String key) {}\n}\n",
        );
        repo.write(
            "App.java",
            "package demo;\nclass App {\n    public static void main(String[] args) { Cache.put(\"user\"); }\n}\n",
        );
        repo.commit_all("base");
        repo.write("Cache.java","package demo;\npublic class Cache {\n    public static void put(String key, int ttl) {}\n}\n");
        repo.write(
            "App.java",
            "package demo;\nclass App {\n    public static void main(String[] args) { Cache.put(\"user\", 60); }\n}\n",
        );
        let result = hook(&repo, exit);
        let key = if exit == 0 { "mod_closed" } else { "mod" };
        assert_eq!(result["api"][key][0]["n"], "Cache.put", "{result}");
    }
}
