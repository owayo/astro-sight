//! 関数を入れたフィールド・変数と、本体を持たない関数の呼び出し。

use super::support::*;

fn status(repo: &TestRepo, command: &str) -> std::process::Output {
    let mut cmd = cargo_bin();
    cmd.args([command, "--git", "--dir"]).arg(repo.root());
    if command == "review" {
        cmd.arg("--hook");
    }
    cmd.output().unwrap()
}

fn assert_change(path: &str, before: &str, after: &str, client: &str, usage: &str, fixed: &str) {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("package.json", "{\"type\":\"module\"}\n");
    repo.write("go.mod", "module example.com/x\n");
    if let Some((dir, _)) = path.rsplit_once('/') {
        repo.create_dir_all(dir);
    }
    repo.write(path, before);
    repo.write(client, usage);
    repo.commit_all("base");
    repo.write(path, after);
    for command in ["impact", "review"] {
        let stale = status(&repo, command);
        assert_eq!(stale.status.code(), Some(1), "{path} {command}: {stale:?}");
    }
    let context = repo.run_json("context", &["--git"]);
    let calls = &context["changes"][0]["impacted_callers"];
    assert!(
        calls
            .as_array()
            .unwrap()
            .iter()
            .any(|call| call["path"] == client && call["line"] == 2),
        "{context}"
    );
    repo.write(client, fixed);
    for command in ["impact", "review"] {
        let result = status(&repo, command);
        if path.ends_with(".py") && command == "review" {
            // Python の lambda は式本体も API に含む。呼び出しの指摘だけが消える。
            let hook: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
            assert_eq!(hook["api"]["mod"][0]["n"], "convert", "{hook}");
            assert!(hook.get("impacts").is_none(), "{hook}");
            continue;
        }
        assert_eq!(
            result.status.code(),
            Some(0),
            "{path} {command}: {result:?}"
        );
    }
}

#[test]
fn class_function_fields() {
    for (path, client, field, changed, call, fixed) in [
        (
            "timer.js",
            "main.js",
            "onTick = (step) => step;",
            "onTick = (step, scale) => step * scale.factor;",
            "new Timer().onTick(1)",
            "new Timer().onTick(1, { factor: 2 })",
        ),
        (
            "timer.ts",
            "main.ts",
            "onTick = (v: number) => v;",
            "onTick = (v: number, w: number) => v * w;",
            "new Timer().onTick(1)",
            "new Timer().onTick(1, 2)",
        ),
        (
            "timer.ts",
            "main.ts",
            "static make = function (v: number) { return v; };",
            "static make = function (v: number, w: number) { return v * w; };",
            "Timer.make(1)",
            "Timer.make(1, 2)",
        ),
    ] {
        let class = |s: &str| format!("export class Timer {{\n  {s}\n}}\n");
        let module = if path.ends_with(".js") {
            "./timer.js"
        } else {
            "./timer"
        };
        let use_it =
            |s: &str| format!("import {{ Timer }} from '{module}';\n\nconsole.log({s});\n");
        assert_change(
            path,
            &class(field),
            &class(changed),
            client,
            &use_it(call),
            &use_it(fixed),
        );
    }
}

#[test]
fn declared_function() {
    for path in ["lib.d.ts", "lib.ts"] {
        assert_change(
            path,
            "export declare function scale(v: number): number;\n",
            "export declare function scale(v: number, w: number): number;\n",
            "main.ts",
            "import { scale } from './lib';\n\nconsole.log(scale(1));\n",
            "import { scale } from './lib';\n\nconsole.log(scale(1, 2));\n",
        );
    }
}

#[test]
fn go_function_variable() {
    assert_change(
        "shop/lib.go",
        "package shop\n\nvar Scale = func(v int) int { return v }\n",
        "package shop\n\nvar Scale = func(v int, w int) int { return v * w }\n",
        "main.go",
        "package main\nimport \"example.com/x/shop\"\nfunc main() { println(shop.Scale(1)) }\n",
        "package main\nimport \"example.com/x/shop\"\nfunc main() { println(shop.Scale(1, 2)) }\n",
    );
}

#[test]
fn python_lambda() {
    assert_change(
        "rates.py",
        "convert = lambda v: v\n",
        "convert = lambda v, w: v * w\n",
        "main.py",
        "from rates import convert\n\nprint(convert(1))\n",
        "from rates import convert\n\nprint(convert(1, 2))\n",
    );
}

#[test]
fn static_field_becoming_an_instance_field_breaks_class_calls() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "timer.ts",
        "export class Timer {\n  static make = (v: number) => v;\n}\n",
    );
    repo.write(
        "main.ts",
        "import { Timer } from './timer';\nTimer.make(1);\n",
    );
    repo.commit_all("base");
    repo.write(
        "timer.ts",
        "export class Timer {\n  make = (v: number) => v;\n}\n",
    );
    let output = status(&repo, "review");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
}

#[test]
fn retained_field_or_variable_is_not_a_removal() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "timer.js",
        "export class Timer {\n  onTick = (step) => step;\n}\n",
    );
    repo.write(
        "main.js",
        "import { Timer } from './timer.js';\nnew Timer().onTick(1);\n",
    );
    repo.write(
        "scale.go",
        "package main\nvar Scale = func(v int) int { return v }\n",
    );
    repo.write(
        "main.go",
        "package main\nfunc other(v int) int { return v }\nfunc main() { println(Scale(1)) }\n",
    );
    repo.commit_all("base");
    repo.write("scale.go", "package main\nvar Scale = other\n");
    for field in ["onTick = makeHandler();", "onTick(step) { return step; }"] {
        repo.write(
            "timer.js",
            format!("export class Timer {{\n  {field}\n}}\n"),
        );
        let hook = status(&repo, "review");
        assert_eq!(hook.status.code(), Some(0), "{field}: {hook:?}");
    }
    repo.write(
        "timer.js",
        "export class Timer {\n  onStep = (step) => step;\n}\n",
    );
    repo.write("scale.go", "package main\nvar Resize = other\n");
    let output = status(&repo, "review");
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let removed = hook["api"]["rm"].as_array().unwrap();
    for name in ["Timer.onTick", "Scale"] {
        assert_eq!(
            removed.iter().filter(|row| row["n"] == name).count(),
            1,
            "{hook}"
        );
    }
    assert!(hook.get("impacts").is_none(), "{hook}");
}

#[test]
fn optional_arguments_and_body_edits_do_not_break_calls() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "lib.d.ts",
        "export declare function scale(v: number): number;\n",
    );
    repo.write(
        "timer.ts",
        "export class Timer {\n  tick = (v: number): number => v;\n}\n",
    );
    repo.write("main.ts", "import { Timer } from './timer';\nimport { scale } from './lib';\nnew Timer().tick(scale(1));\n");
    repo.write("rates.py", "convert = lambda v: v\n");
    repo.write("main.py", "from rates import convert\nprint(convert(1))\n");
    repo.commit_all("base");
    repo.write(
        "lib.d.ts",
        "export declare function scale(v: number, k?: number): number;\n",
    );
    repo.write(
        "timer.ts",
        "export class Timer {\n  tick = (v: number, k?: number): number => v;\n}\n",
    );
    let output = status(&repo, "review");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    repo.write("rates.py", "convert = lambda v: v + 1\n");
    let result = status(&repo, "impact");
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let output = status(&repo, "review");
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(hook["api"]["mod"][0]["n"], "convert", "{hook}");
}

#[test]
fn private_members_do_not_reach_other_classes() {
    let repo = TestRepo::new();
    repo.init_git();
    let original = "export class Timer {\n  #tick = (v) => v;\n  #reset(v) {}\n  run() { this.#reset(this.#tick(1)); }\n}\n";
    repo.write("timer.js", original);
    repo.write("other.js", original.replace("Timer", "Other"));
    repo.write(
        "main.js",
        "import { Timer } from './timer.js';\nnew Timer().run();\n",
    );
    repo.commit_all("base");
    repo.write(
        "timer.js",
        original
            .replace("(v)", "(v, w)")
            .replace("tick(1)", "tick(1, 2), 3"),
    );
    for command in ["impact", "review"] {
        let result = status(&repo, command);
        assert_eq!(result.status.code(), Some(0), "{result:?}");
    }
}

#[test]
fn callback_and_bodiless_declarations_are_not_dead() {
    let repo = TestRepo::new();
    repo.write(
        "lib.ts",
        r#"export declare function ambient(a: string): void;
export class Timer extends Component {
  onTick = (step: number) => step;
  componentDidMount = () => { emitter.on('tick', this.onTick); };
  #secret = () => 1;
  #reset() {}
  [Symbol.iterator]() {}
  "quoted"() {}
  ["computed"]() {}
}
export function unused() {}
"#,
    );
    let report = repo.run_json("dead-code", &[]);
    let names: Vec<_> = report["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"unused"), "{report}");
    assert!(
        names.iter().all(|n| matches!(*n, "Timer" | "unused")),
        "{report}"
    );
}
