//! 必須メソッドの追加や引数の変更を、実装側が反映しているか。

use super::support::{TestRepo, cargo_bin};

/// 1 つの言語の、契約と実装の最小の形。
struct Lang {
    /// 契約でも実装でもないファイル (呼び出し側、Cargo.toml など)。
    extra: &'static [(&'static str, &'static str)],
    contract_path: &'static str,
    /// 契約の中身。引数は、型の本体の末尾に足す行と、型の宣言の後ろに足す行。
    contract: fn(&str, &str) -> String,
    implementor_path: &'static str,
    /// 実装の中身。引数は、継承の句に書く名前と、本体の末尾に足す行。
    implementor: fn(&str, &str) -> String,
    /// 継承の句に契約を直接書くときの名前。
    direct: &'static str,
    /// 足す必須のメソッド (既定の実装なし)。
    required: &'static str,
    /// 既定の実装つきで足す形 (本体の末尾に足す行、宣言の後ろに足す行)。
    default: Option<(&'static str, &'static str)>,
    /// 実装側に足すメソッド。
    implemented: &'static str,
    /// 間の抽象の型 (ファイル、中身、実装の継承の句に書く名前)。
    mid: Option<(&'static str, &'static str, &'static str)>,
}

fn put(repo: &TestRepo, path: &str, content: &str) {
    if let Some(parent) = std::path::Path::new(path).parent() {
        repo.create_dir_all(parent);
    }
    repo.write(path, content);
}

/// `base` をコミットし、`change` を作業ツリーに書いて `review --git --hook` の終了コードを確かめる。
fn check(base: &[(&str, String)], change: &[(&str, String)], exit: i32, label: &str) {
    let repo = TestRepo::new();
    repo.init_git();
    for (path, content) in base {
        put(&repo, path, content);
    }
    repo.commit_all("base");
    for (path, content) in change {
        put(&repo, path, content);
    }
    let out = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(exit), "{label}: {stderr}");
    if exit == 1 {
        let hook: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
        let api = &hook["api"];
        assert_eq!(api["mod"][0]["n"], "Sink", "{label}: {stderr}");
        assert!(
            api["add"].as_array().is_none_or(|items| items
                .iter()
                .all(|i| !i["n"].as_str().unwrap().starts_with("Sink."))),
            "{stderr}"
        );
        assert_eq!(
            api["implementations"][0]["implementor"], "FileSink",
            "{stderr}"
        );
        assert_eq!(api["implementations"][0]["reason"], "missing", "{stderr}");
    }
}

fn check_lang(lang: &Lang) {
    let extra = || -> Vec<(&'static str, String)> {
        lang.extra
            .iter()
            .map(|(path, content)| (*path, (*content).to_owned()))
            .collect()
    };
    let contract = |inside: &str, after: &str| (lang.contract_path, (lang.contract)(inside, after));
    let implementor = |heritage: &str, inside: &str| {
        (lang.implementor_path, (lang.implementor)(heritage, inside))
    };

    let mut base = extra();
    base.push(contract("", ""));
    base.push(implementor(lang.direct, ""));

    // 必須のメソッドを足し、実装側を直し忘れた。
    check(&base, &[contract(lang.required, "")], 1, "forgot");
    // 同じ差分で実装側にも足した。
    check(
        &base,
        &[
            contract(lang.required, ""),
            implementor(lang.direct, lang.implemented),
        ],
        0,
        "fixed",
    );
    // 既定の実装つきで足した。
    if let Some((inside, after)) = lang.default {
        check(&base, &[contract(inside, after)], 0, "default");
    }

    // 間接の継承。間の抽象の型は義務を下へ送る。
    if let Some((mid_path, mid_content, heritage)) = lang.mid {
        let mut base = extra();
        base.push(contract("", ""));
        base.push((mid_path, mid_content.to_owned()));
        base.push(implementor(heritage, ""));
        check(&base, &[contract(lang.required, "")], 1, "indirect forgot");
        // 間の抽象の型は持たず、末端の具体の型が持つ。
        check(
            &base,
            &[
                contract(lang.required, ""),
                implementor(heritage, lang.implemented),
            ],
            0,
            "indirect fixed",
        );
    }
}

#[test]
fn required_interface_method_reaches_java_implementors() {
    check_lang(&Lang {
        extra: &[(
            "app/Main.java",
            "package app;\n\nclass Main {\n    void run(Sink sink) {\n        sink.write(1);\n    }\n}\n",
        )],
        contract_path: "app/Sink.java",
        contract: |inside, after| {
            format!(
                "package app;\n\npublic interface Sink {{\n    void write(int v);\n{inside}}}\n{after}"
            )
        },
        implementor_path: "app/FileSink.java",
        implementor: |heritage, inside| {
            format!(
                "package app;\n\npublic class FileSink {heritage} {{\n    public void write(int v) {{}}\n{inside}}}\n"
            )
        },
        direct: "implements Sink",
        required: "    void close();\n",
        default: Some(("    default void close() {}\n", "")),
        implemented: "    public void close() {}\n",
        mid: Some((
            "app/BaseSink.java",
            "package app;\n\npublic abstract class BaseSink implements Sink {\n}\n",
            "extends BaseSink",
        )),
    });
}

#[test]
fn required_trait_method_reaches_rust_impls() {
    check_lang(&Lang {
        extra: &[
            (
                "Cargo.toml",
                "[package]\nname = \"sinks\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "src/lib.rs",
                "pub mod app;\npub mod file_sink;\npub mod sink;\n",
            ),
            (
                "src/app.rs",
                "use crate::sink::Sink;\n\npub fn run(sink: &dyn Sink) {\n    sink.write(1);\n}\n",
            ),
        ],
        contract_path: "src/sink.rs",
        contract: |inside, after| {
            format!("pub trait Sink {{\n    fn write(&self, v: i32);\n{inside}}}\n{after}")
        },
        implementor_path: "src/file_sink.rs",
        implementor: |_heritage, inside| {
            format!(
                "use crate::sink::Sink;\n\npub struct FileSink;\n\nimpl Sink for FileSink {{\n    fn write(&self, _v: i32) {{}}\n{inside}}}\n"
            )
        },
        direct: "",
        required: "    fn close(&self);\n",
        default: Some(("    fn close(&self) {}\n", "")),
        implemented: "    fn close(&self) {}\n",
        mid: None,
    });
}

#[test]
fn required_interface_method_reaches_csharp_implementors() {
    check_lang(&Lang {
        extra: &[(
            "App/Program.cs",
            "namespace App;\n\npublic static class Program\n{\n    public static void Run(Sink sink)\n    {\n        sink.Write(1);\n    }\n}\n",
        )],
        contract_path: "App/Sink.cs",
        contract: |inside, after| {
            format!(
                "namespace App;\n\npublic interface Sink\n{{\n    void Write(int v);\n{inside}}}\n{after}"
            )
        },
        implementor_path: "App/FileSink.cs",
        implementor: |heritage, inside| {
            format!(
                "namespace App;\n\npublic class FileSink : {heritage}\n{{\n    public void Write(int v) {{}}\n{inside}}}\n"
            )
        },
        direct: "Sink",
        required: "    void Close();\n",
        default: Some(("    void Close() {}\n", "")),
        implemented: "    public void Close() {}\n",
        mid: Some((
            "App/SubSink.cs",
            "namespace App;\n\npublic interface SubSink : Sink\n{\n}\n",
            "SubSink",
        )),
    });
}

#[test]
fn required_interface_method_reaches_kotlin_implementors() {
    check_lang(&Lang {
        extra: &[(
            "app/Main.kt",
            "package app\n\nfun run(sink: Sink) {\n    sink.write(1)\n}\n",
        )],
        contract_path: "app/Sink.kt",
        contract: |inside, after| {
            format!("package app\n\ninterface Sink {{\n    fun write(v: Int)\n{inside}}}\n{after}")
        },
        implementor_path: "app/FileSink.kt",
        implementor: |heritage, inside| {
            format!(
                "package app\n\nclass FileSink : {heritage} {{\n    override fun write(v: Int) {{}}\n{inside}}}\n"
            )
        },
        direct: "Sink",
        required: "    fun close()\n",
        default: Some(("    fun close() {}\n", "")),
        implemented: "    override fun close() {}\n",
        mid: Some((
            "app/BaseSink.kt",
            "package app\n\nabstract class BaseSink : Sink\n",
            "BaseSink()",
        )),
    });
}

#[test]
fn required_protocol_method_reaches_swift_conformers() {
    check_lang(&Lang {
        extra: &[(
            "Sources/App/Main.swift",
            "public func run(_ sink: Sink) {\n    sink.write(1)\n}\n",
        )],
        contract_path: "Sources/App/Sink.swift",
        contract: |inside, after| {
            format!("public protocol Sink {{\n    func write(_ v: Int)\n{inside}}}\n{after}")
        },
        implementor_path: "Sources/App/FileSink.swift",
        implementor: |heritage, inside| {
            format!(
                "public struct FileSink: {heritage} {{\n    public init() {{}}\n    public func write(_ v: Int) {{}}\n{inside}}}\n"
            )
        },
        direct: "Sink",
        required: "    func close()\n",
        // Swift の既定の実装は、無条件の extension に書く。
        default: Some((
            "    func close()\n",
            "\nextension Sink {\n    public func close() {}\n}\n",
        )),
        implemented: "    public func close() {}\n",
        mid: Some((
            "Sources/App/SubSink.swift",
            "public protocol SubSink: Sink {\n}\n",
            "SubSink",
        )),
    });
}

#[test]
fn required_abstract_method_reaches_python_subclasses() {
    check_lang(&Lang {
        extra: &[(
            "app/main.py",
            "from app.sink import Sink\n\n\ndef run(sink: Sink):\n    sink.write(1)\n",
        )],
        contract_path: "app/sink.py",
        contract: |inside, after| {
            format!(
                "from abc import ABC, abstractmethod\n\n\nclass Sink(ABC):\n    @abstractmethod\n    def write(self, v):\n        ...\n{inside}{after}"
            )
        },
        implementor_path: "app/file_sink.py",
        implementor: |heritage, inside| {
            let import = if heritage == "Sink" {
                "from app.sink import Sink"
            } else {
                "from app.base_sink import BaseSink"
            };
            format!(
                "{import}\n\n\nclass FileSink({heritage}):\n    def write(self, v):\n        pass\n{inside}"
            )
        },
        direct: "Sink",
        required: "\n    @abstractmethod\n    def close(self):\n        ...\n",
        default: Some(("\n    def close(self):\n        pass\n", "")),
        implemented: "\n    def close(self):\n        pass\n",
        mid: Some((
            "app/base_sink.py",
            "from app.sink import Sink\n\n\nclass BaseSink(Sink):\n    pass\n",
            "BaseSink",
        )),
    });
}

#[test]
fn required_interface_method_reaches_php_implementors() {
    check_lang(&Lang {
        extra: &[(
            "src/Runner.php",
            "<?php\n\nnamespace App;\n\nfunction run(Sink $sink): void\n{\n    $sink->write(1);\n}\n",
        )],
        contract_path: "src/Sink.php",
        contract: |inside, after| {
            format!(
                "<?php\n\nnamespace App;\n\ninterface Sink\n{{\n    public function write(int $v): void;\n{inside}}}\n{after}"
            )
        },
        implementor_path: "src/FileSink.php",
        implementor: |heritage, inside| {
            format!(
                "<?php\n\nnamespace App;\n\nclass FileSink {heritage}\n{{\n    public function write(int $v): void {{}}\n{inside}}}\n"
            )
        },
        direct: "implements Sink",
        required: "    public function close(): void;\n",
        // interface は既定の実装を持てない。対照は下の抽象クラスで確かめる。
        default: None,
        implemented: "    public function close(): void {}\n",
        mid: Some((
            "src/BaseSink.php",
            "<?php\n\nnamespace App;\n\nabstract class BaseSink implements Sink\n{\n}\n",
            "extends BaseSink",
        )),
    });

    // 抽象クラスに本体つきのメソッドを足しても、継承したクラスは壊れない。
    let sink = |inside: &str| {
        (
            "src/Sink.php",
            format!(
                "<?php\n\nnamespace App;\n\nabstract class Sink\n{{\n    abstract public function write(int $v): void;\n{inside}}}\n"
            ),
        )
    };
    let base = [
        sink(""),
        (
            "src/FileSink.php",
            "<?php\n\nnamespace App;\n\nclass FileSink extends Sink\n{\n    public function write(int $v): void {}\n}\n"
                .to_owned(),
        ),
    ];
    check(
        &base,
        &[sink("    public function close(): void {}\n")],
        0,
        "abstract class default",
    );
    // 対照の対: 同じ抽象クラスに abstract のメソッドを足すと止まる。
    check(
        &base,
        &[sink("    abstract public function close(): void;\n")],
        1,
        "abstract class forgot",
    );
}

#[test]
fn pure_virtual_function_reaches_cpp_derived_classes() {
    check_lang(&Lang {
        extra: &[(
            "src/main.cpp",
            "#include \"../include/sink.hpp\"\n\nvoid run(Sink& sink) {\n    sink.write(1);\n}\n",
        )],
        contract_path: "include/sink.hpp",
        contract: |inside, after| {
            format!(
                "#pragma once\n\nclass Sink {{\npublic:\n    virtual ~Sink() = default;\n    virtual void write(int v) = 0;\n{inside}}};\n{after}"
            )
        },
        implementor_path: "src/file_sink.hpp",
        implementor: |heritage, inside| {
            let include = if heritage == "Sink" {
                "sink.hpp"
            } else {
                "base_sink.hpp"
            };
            format!(
                "#pragma once\n#include \"../include/{include}\"\n\nclass FileSink : public {heritage} {{\npublic:\n    void write(int v) override {{}}\n{inside}}};\n"
            )
        },
        direct: "Sink",
        required: "    virtual void close() = 0;\n",
        default: Some(("    virtual void close() {}\n", "")),
        implemented: "    void close() override {}\n",
        mid: Some((
            "include/base_sink.hpp",
            "#pragma once\n#include \"sink.hpp\"\n\nclass BaseSink : public Sink {\n};\n",
            "BaseSink",
        )),
    });
}

#[test]
fn stale_implementations_and_overrides_follow_arity() {
    for (contract, implementation, method, old, new, base, body) in [
        (
            "Sink.java",
            "FileSink.java",
            "public interface Sink {\n    void put(ARGS);\n}",
            "int x",
            "int x, int y",
            "public class FileSink implements Sink",
            "@Override public void put(ARGS) {}",
        ),
        (
            "Sink.kt",
            "FileSink.kt",
            "interface Sink {\n    fun put(ARGS)\n}",
            "x: Int",
            "x: Int, y: Int",
            "class FileSink : Sink",
            "override fun put(ARGS) {}",
        ),
        (
            "Sink.cs",
            "FileSink.cs",
            "public interface Sink {\n    void Put(ARGS);\n}",
            "int x",
            "int x, int y",
            "public class FileSink : Sink",
            "public void Put(ARGS) {}",
        ),
        (
            "Sink.swift",
            "FileSink.swift",
            "protocol Sink {\n    func put(ARGS)\n}",
            "_ x: Int",
            "_ x: Int, _ y: Int",
            "struct FileSink: Sink",
            "func put(ARGS) {}",
        ),
        (
            "Sink.php",
            "FileSink.php",
            "<?php\ninterface Sink {\n    public function put(ARGS): void;\n}",
            "int $x",
            "int $x, int $y",
            "<?php\nclass FileSink implements Sink",
            "public function put(ARGS): void {}",
        ),
        (
            "sink.rs",
            "file_sink.rs",
            "pub trait Sink {\n    fn put(ARGS);\n}",
            "&self, x:i32",
            "&self, x:i32, y:i32",
            "use crate::sink::Sink;\npub struct FileSink;\nimpl Sink for FileSink",
            "fn put(ARGS) {}",
        ),
        (
            "Sink.ts",
            "FileSink.ts",
            "export abstract class Sink {\n    abstract put(ARGS): void;\n}",
            "x: number, y: number",
            "x: number",
            "import {Sink} from './Sink';\nexport class FileSink extends Sink",
            "put(ARGS) {}",
        ),
        (
            "Sink.ts",
            "FileSink.ts",
            "export class Sink {\n    put(ARGS) {}\n}",
            "x: number, y: number",
            "x: number",
            "import {Sink} from './Sink';\nexport class FileSink extends Sink",
            "override put(ARGS) {}",
        ),
        (
            "Sink.java",
            "FileSink.java",
            "public class Sink {\n    public void put(ARGS) {}\n}",
            "int x",
            "int x, int y",
            "public class FileSink extends Sink",
            "@Override public void put(ARGS) {}",
        ),
        (
            "Sink.hpp",
            "FileSink.hpp",
            "#pragma once\nclass Sink {\npublic:\n    virtual void put(ARGS) {}\n};",
            "int x",
            "int x, int y",
            "#include \"Sink.hpp\"\nclass FileSink : public Sink",
            "public: void put(ARGS) override {}",
        ),
        (
            "sink.py",
            "file_sink.py",
            "from abc import ABC, abstractmethod\nclass Sink(ABC):\n    @abstractmethod\n    def put(ARGS): ...",
            "self, x",
            "self, x, y",
            "from sink import Sink\nclass FileSink(Sink):",
            "def put(ARGS): pass",
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        let src = if contract.ends_with(".py") {
            format!("{base}\n    {body}\n")
        } else if contract.ends_with(".hpp") {
            format!("{base} {{\n    {body}\n}};\n")
        } else {
            format!("{base} {{\n    {body}\n}}\n")
        };
        let run = || {
            cargo_bin()
                .args(["impact", "--git", "--dir"])
                .arg(repo.root())
                .output()
                .unwrap()
        };
        repo.write(contract, format!("{method}\n").replace("ARGS", old));
        repo.write(implementation, src.replace("ARGS", old));
        repo.commit_all("base");
        repo.write(contract, format!("{method}\n").replace("ARGS", new));
        let stale = run();
        assert_eq!(stale.status.code(), Some(1), "{contract}: {stale:?}");
        let report = repo.run_json("context", &["--git"]);
        let calls = report["changes"][0]["impacted_callers"].as_array().unwrap();
        assert!(
            calls.iter().any(|c| c["path"] == implementation
                && c["line"] == base.lines().count()
                && c["name"] == "FileSink"),
            "{contract}: {report}"
        );
        repo.write(implementation, src.replace("ARGS", new));
        let fixed = run();
        assert_eq!(fixed.status.code(), Some(0), "{contract}: {fixed:?}");
    }
}

#[test]
fn java_qualification_and_unresolved_bases() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("Sink.java", "package shop;\npublic interface Sink {\n}\n");
    repo.write("Client.java","package app;\nimport shop.Sink;\nclass Other implements other.Sink {}\nclass FileSink extends External implements Sink {}\nclass Base { public void close() {} }\nclass Good extends Base implements Sink {}\n");
    repo.commit_all("base");
    repo.write(
        "Sink.java",
        "package shop;\npublic interface Sink {\n    void close();\n}\n",
    );
    let run = || {
        cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap()
    };
    let uncertain = run();
    assert_eq!(uncertain.status.code(), Some(0), "{uncertain:?}");
    let hook: serde_json::Value = serde_json::from_slice(&uncertain.stderr).unwrap();
    let checks = hook["api"]["implementations"].as_array().unwrap();
    assert_eq!(checks.len(), 1, "{hook}");
    assert_eq!(checks[0]["implementor"], "FileSink");
    assert_eq!(checks[0]["reason"], "external_base");
    assert_eq!(hook["api"]["add"][0]["n"], "Sink.close");
    repo.write("Client.java","package app;\nimport shop.Sink;\nclass Other implements other.Sink {}\nclass FileSink implements Sink {}\n");
    let missing = run();
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    let hook: serde_json::Value = serde_json::from_slice(&missing.stderr).unwrap();
    let checks = hook["api"]["implementations"].as_array().unwrap();
    assert_eq!(checks.len(), 1, "{hook}");
    assert_eq!(checks[0]["line"], 3);
    assert_eq!(checks[0]["path"], "Client.java");
    assert_eq!(checks[0]["reason"], "missing");
}

#[test]
fn go_requires_explicit_assertion() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "sink.go",
        "package app\ntype Sink interface {\n    Write()\n}\n",
    );
    let implementor = "package app\ntype FileSink struct{}\nfunc (s *FileSink) Write() {}\n";
    repo.write("file.go", implementor);
    repo.commit_all("base");
    repo.write(
        "sink.go",
        "package app\ntype Sink interface {\n    Write()\n    Close()\n}\n",
    );
    let run = || {
        cargo_bin()
            .args(["impact", "--git", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(run(), Some(0));
    let asserted = format!("{implementor}var _ Sink = (*FileSink)(nil)\n");
    repo.write("file.go", &asserted);
    assert_eq!(run(), Some(1));
    repo.write(
        "file.go",
        format!("{asserted}func (s *FileSink) Close() {{}}\n"),
    );
    assert_eq!(run(), Some(0));
}
