//! dead-code のフレームワーク規約除外 (テストランナー / 自動生成 / DI) の統合テスト。

#[allow(unused_imports)]
use super::support::*;
#[allow(unused_imports)]
use std::process::{Command, Stdio};

#[test]
fn python_io_protocol_methods_follow_base_contracts() {
    for (base, methods, unrelated) in [
        (
            "IOBase",
            &[
                "fileno",
                "seek",
                "truncate",
                "close",
                "flush",
                "isatty",
                "readable",
                "readline",
                "readlines",
                "seekable",
                "tell",
                "writable",
                "writelines",
                "read",
                "write",
            ][..],
            "readinto",
        ),
        (
            "RawIOBase",
            &["readinto", "write", "read", "readall", "close"][..],
            "detach",
        ),
        (
            "BufferedIOBase",
            &[
                "detach",
                "read",
                "read1",
                "write",
                "readinto",
                "readinto1",
                "seek",
            ][..],
            "readall",
        ),
        (
            "TextIOBase",
            &["detach", "read", "readline", "write", "tell"][..],
            "readinto",
        ),
    ] {
        let repo = TestRepo::new();
        let mut source = format!("import io\nclass Stream(io.{base}):\n");
        for method in methods.iter().copied().chain([unrelated, "unused_helper"]) {
            source.push_str(&format!(
                "    def {method}(self, *args):\n        return None\n"
            ));
        }
        source.push_str("stream = Stream()\n");
        repo.write("stream.py", source);
        let json = repo.run_json("dead-code", &[]);
        let names: Vec<_> = json["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|symbol| symbol["name"].as_str().unwrap())
            .collect();
        for method in methods {
            assert!(
                !names.contains(&format!("Stream.{method}").as_str()),
                "{base}: {method} reported dead: {json}"
            );
            assert!(
                !json["unverified_symbols"]
                    .as_array()
                    .is_some_and(|symbols| symbols
                        .iter()
                        .any(|symbol| symbol["name"] == format!("Stream.{method}"))),
                "{base}: ownership not resolved: {json}"
            );
        }
        for method in [unrelated, "unused_helper"] {
            assert!(
                names.contains(&format!("Stream.{method}").as_str()),
                "{base}: {method} missing from dead: {json}"
            );
        }
    }
}

#[test]
fn python_io_protocol_methods_resolve_aliases_and_indirect_bases() {
    for prelude in [
        "import io as streams\nclass Parent(streams.RawIOBase):\n    pass\n",
        "from io import RawIOBase as Raw\nclass Parent(Raw):\n    pass\n",
        "from io import RawIOBase\nAlias = RawIOBase\nclass Parent(Alias):\n    pass\n",
        "from bases import Parent\n",
        "import bases as helpers\nParent = helpers.Parent\n",
    ] {
        let repo = TestRepo::new();
        repo.write(
            "bases.py",
            "import io\nclass Parent(io.RawIOBase):\n    pass\n",
        );
        repo.write("stream.py", format!("{prelude}class Stream(Parent):\n    def readinto(self, buffer):\n        return 0\n    def unused_helper(self):\n        return None\nstream = Stream()\n"));
        let json = repo.run_json("dead-code", &[]);
        let names: Vec<_> = json["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|symbol| symbol["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&"Stream.readinto"), "{prelude}: {json}");
        assert!(
            !json["unverified_symbols"]
                .as_array()
                .is_some_and(|symbols| symbols
                    .iter()
                    .any(|symbol| symbol["name"] == "Stream.readinto")),
            "{prelude}: ownership not resolved: {json}"
        );
        assert!(names.contains(&"Stream.unused_helper"), "{prelude}: {json}");
    }
}

#[test]
fn python_io_protocol_methods_preserve_unrelated_and_unknown_owners() {
    for prelude in [
        "class Parent:\n    pass\n",
        "class Parent(object):\n    pass\n",
        "class RawIOBase:\n    pass\nParent = RawIOBase\n",
        "from local_io import RawIOBase as Parent\n",
        "import local_io as io\nParent = io.RawIOBase\n",
    ] {
        let repo = TestRepo::new();
        repo.write("local_io.py", "class RawIOBase:\n    pass\n");
        repo.write("stream.py", format!("{prelude}class Stream(Parent):\n    def readinto(self, buffer):\n        return 0\n    def unused_helper(self):\n        return None\nstream = Stream()\n"));
        let json = repo.run_json("dead-code", &[]);
        for method in ["readinto", "unused_helper"] {
            assert!(
                json["dead_symbols"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|symbol| symbol["name"] == format!("Stream.{method}")),
                "{prelude}: {json}"
            );
        }
    }
    for prelude in [
        "from unknown_streams import Raw as Parent\n",
        "import io as streams\nimport unknown_streams as streams\nParent = streams.RawIOBase\n",
    ] {
        let repo = TestRepo::new();
        repo.write("stream.py", format!("{prelude}class Stream(Parent):\n    def readinto(self, buffer):\n        return 0\n    def unused_helper(self):\n        return None\nstream = Stream()\n"));
        let json = repo.run_json("dead-code", &[]);
        assert!(
            json["unverified_symbols"]
                .as_array()
                .is_some_and(|symbols| symbols
                    .iter()
                    .any(|symbol| symbol["name"] == "Stream.readinto")),
            "{prelude}: {json}"
        );
        assert!(
            json["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Stream.unused_helper"),
            "{prelude}: {json}"
        );
    }
}

#[test]
fn python_io_protocol_methods_keep_absolute_io_module_collisions_unverified() {
    for (prelude, base, path, ambiguous) in [
        (
            "from .io import RawIOBase as Parent\n",
            "Parent",
            "pkg/stream.py",
            false,
        ),
        ("import io\n", "io.RawIOBase", "stream.py", true),
        (
            "from io import RawIOBase as Parent\n",
            "Parent",
            "stream.py",
            true,
        ),
        ("from io import *\n", "RawIOBase", "stream.py", true),
    ] {
        let repo = TestRepo::new();
        repo.write("io.py", "class RawIOBase:\n    pass\n");
        repo.create_dir_all("pkg");
        repo.write("pkg/__init__.py", "");
        repo.write("pkg/io.py", "class RawIOBase:\n    pass\n");
        repo.write(path, format!("{prelude}import io\nimport shutil\nclass Stream({base}):\n    def __init__(self, size):\n        self.remaining = size\n    def readinto(self, buffer):\n        n = min(len(buffer), self.remaining)\n        buffer[:n] = bytes(n)\n        self.remaining -= n\n        return n\n    def unused_helper(self):\n        return None\nout = io.BytesIO()\nshutil.copyfileobj(Stream(4), out)\n"));
        let json = repo.run_json("dead-code", &[]);
        let in_category = |category: &str, name: &str| {
            json[category]
                .as_array()
                .is_some_and(|symbols| symbols.iter().any(|symbol| symbol["name"] == name))
        };
        assert_eq!(
            in_category("unverified_symbols", "Stream.readinto"),
            ambiguous,
            "{prelude}: {json}"
        );
        assert_eq!(
            in_category("dead_symbols", "Stream.readinto"),
            !ambiguous,
            "{prelude}: {json}"
        );
        assert!(
            in_category("dead_symbols", "Stream.unused_helper"),
            "{prelude}: {json}"
        );
    }
}

#[test]
fn python_io_protocol_methods_do_not_hide_same_named_unrelated_methods() {
    let repo = TestRepo::new();
    repo.write("stream.py", "import io\nclass Stream(io.RawIOBase):\n    def readinto(self, buffer):\n        return 0\nclass Plain:\n    def readinto(self, buffer):\n        return 0\nstream = Stream()\nplain = Plain()\n");
    let json = repo.run_json("dead-code", &[]);
    let names: Vec<_> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| symbol["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Plain.readinto"], "{json}");
    let refs = repo.run_json("refs", &["--name", "readinto"]);
    assert_eq!(refs["refs"].as_array().unwrap().len(), 2, "{refs}");
}

#[test]
fn python_io_protocol_methods_cover_properties_and_mixin_implementations() {
    for (source, protected) in [
        (
            "import io\nclass Mixin(object):\n    def readinto(self, buffer):\n        return 0\n    def unused_helper(self):\n        return None\nclass Stream(Mixin, io.RawIOBase):\n    pass\nstream = Stream()\n",
            vec!["Mixin.readinto"],
        ),
        (
            "import io\nclass Stream(io.TextIOBase):\n    @property\n    def closed(self):\n        return False\n    @property\n    def encoding(self):\n        return 'utf-8'\n    @property\n    def errors(self):\n        return 'strict'\n    @property\n    def newlines(self):\n        return None\n    def unused_helper(self):\n        return None\nstream = Stream()\n",
            vec![
                "Stream.closed",
                "Stream.encoding",
                "Stream.errors",
                "Stream.newlines",
            ],
        ),
    ] {
        let repo = TestRepo::new();
        repo.write("stream.py", source);
        let json = repo.run_json("dead-code", &[]);
        for name in protected {
            for category in ["dead_symbols", "unverified_symbols"] {
                assert!(
                    !json[category]
                        .as_array()
                        .is_some_and(|symbols| symbols.iter().any(|symbol| symbol["name"] == name)),
                    "{name} in {category}: {json}"
                );
            }
        }
        let names: Vec<_> = json["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|symbol| symbol["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 1, "{json}");
        assert!(names[0].ends_with(".unused_helper"), "{json}");
    }
}

#[test]
fn python_io_protocol_methods_do_not_block_review_hook() {
    let repo = TestRepo::new();
    repo.write("base.py", "print('base')\n");
    repo.init_git();
    repo.commit_all("initial");
    let source = "import io\nimport shutil\nimport unittest\nclass Zeros(io.RawIOBase):\n    def __init__(self, size):\n        self.remaining = size\n    def readinto(self, buffer):\n        n = min(len(buffer), self.remaining)\n        buffer[:n] = bytes(n)\n        self.remaining -= n\n        return n\nclass ZerosTests(unittest.TestCase):\n    def test_copy(self):\n        out = io.BytesIO()\n        shutil.copyfileobj(Zeros(4), out)\n        self.assertEqual(bytes(4), out.getvalue())\n";
    repo.write("test_zeros.py", source);
    let dead = repo.run_json("dead-code", &["--git"]);
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        dead["dead_symbols"].as_array().unwrap().is_empty(),
        "{dead}"
    );
    repo.write(
        "test_zeros.py",
        source.replace(
            "    def readinto",
            "    def unused_helper(self):\n        return None\n    def readinto",
        ),
    );
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(hook["blocking_categories"], serde_json::json!(["dead"]));
    assert_eq!(hook["dead"].as_array().unwrap().len(), 1, "{hook}");
    assert_eq!(hook["dead"][0]["n"], "Zeros.unused_helper");
}

#[test]
fn dead_code_swift_protocol_witnesses_preserve_helpers_and_dead_owners() {
    let repo = TestRepo::new();
    repo.write("Witnesses.swift", r#"import AppKit
import SwiftUI
public struct Point: Hashable {
  public func hash(into hasher: inout Hasher) {}
  public func hash(with text: String) {}
  public func helper() {}
}
public final class Delegate: NSObject, NSApplicationDelegate {
  public func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
}
extension Delegate: NSMenuDelegate {
  public func menuNeedsUpdate(_ menu: NSMenu) {}
  public func unusedMenuHelper() {}
}
public struct Canvas: NSViewRepresentable {
  public func makeNSView(context: Context) -> NSView { NSView() }
  public func updateNSView(_ nsView: NSView, context: Context) {}
}
public class Preferences: NSViewController {
  public override func viewDidLoad() {}
}
"#);
    let value = repo.run_json("dead-code", &[]);
    let dead = value["dead_symbols"].as_array().unwrap();
    assert!(dead.iter().any(|s| s["name"] == "Point"), "{value}");
    assert!(
        dead.iter().any(|s| s["name"] == "Point.hash"),
        "hash(with:) must remain: {value}"
    );
    for name in ["Point.helper", "Delegate.unusedMenuHelper"] {
        assert!(dead.iter().any(|s| s["name"] == name), "{name}: {value}");
    }
    for name in [
        "Delegate.menuNeedsUpdate",
        "Delegate.applicationShouldTerminateAfterLastWindowClosed",
        "Canvas.makeNSView",
        "Canvas.updateNSView",
        "Preferences.viewDidLoad",
    ] {
        assert!(!dead.iter().any(|s| s["name"] == name), "{name}: {value}");
    }
}

#[test]
fn dead_code_swift_window_delegate_callback_is_a_typed_runtime_witness() {
    let source = r#"import AppKit
@MainActor
public final class ExamplePanel: NSPanel, NSWindowDelegate {
    public init() {
        super.init(contentRect: .zero,
                   styleMask: [.titled, .closable],
                   backing: .buffered, defer: true)
        delegate = self
    }
    public func windowWillClose(_ notification: Notification) {}
    public func unusedHelper() {}
}
"#;
    for source in [
        source.to_owned(),
        source.replace("import AppKit", "import AppKit\nimport Foundation\nimport SwiftUI"),
        source
            .replace("NSWindowDelegate", "AppKit.NSWindowDelegate")
            .replace(": Notification", ": Foundation.Notification")
            .replace(") {}", ") -> Swift.Void {}"),
        source.replace(
            "    public func windowWillClose(_ notification: Notification) {}",
            "}\nextension ExamplePanel {\n    public func windowWillClose(_ notification: Notification) -> () {}",
        ),
        format!("// 名前🙂\r\n{}", source.replace('\n', "\r\n")),
    ] {
        let repo = TestRepo::new();
        repo.write("Panel.swift", &source);
        let value = repo.run_json("dead-code", &[]);
        for field in ["dead_symbols", "test_only_symbols"] {
            assert!(
                value[field].as_array().is_none_or(|symbols| {
                    !symbols.iter().any(|symbol| {
                        symbol["name"] == "ExamplePanel.windowWillClose"
                            || symbol["name"] == "windowWillClose"
                    })
                }),
                "{source}: {value}"
            );
        }
        assert!(
            value["dead_symbols"].as_array().unwrap().iter().any(|symbol| {
                symbol["name"] == "ExamplePanel.unusedHelper" || symbol["name"] == "unusedHelper"
            }),
            "{value}"
        );
        let references = repo.run_json("refs", &["--name", "windowWillClose"]);
        let references = references["refs"].as_array().unwrap();
        assert_eq!(references.len(), 1, "{references:?}");
        assert_eq!(references[0]["kind"], "def");
        let line = source.lines().position(|line| line.contains("public func windowWillClose")).unwrap();
        assert_eq!(references[0]["ln"], line);
        assert_eq!(references[0]["col"], 16);
    }
}

#[test]
fn dead_code_swift_appkit_delegate_requirements_keep_only_test_helpers_in_the_hook() {
    let repo = TestRepo::new();
    repo.create_dir_all("Sources/WinKit");
    repo.create_dir_all("Sources/App");
    repo.create_dir_all("Tests/WinKitTests");
    repo.write(
        "Sources/App/main.swift",
        r#"import AppKit
import WinKit
let window = NSWindow()
let guardian = CloseGuard()
guardian.attach(to: window)
"#,
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write(
        "Sources/WinKit/CloseGuard.swift",
        r#"import AppKit
@MainActor
public final class CloseGuard: NSObject, NSWindowDelegate {
    public func attach(to window: NSWindow) { window.delegate = self }
    public func windowShouldClose(_ sender: NSWindow) -> Bool { false }
    public func testHelper() {}
}
"#,
    );
    repo.write(
        "Tests/WinKitTests/CloseGuardTests.swift",
        r#"import AppKit
import Testing
@testable import WinKit
@MainActor @Test func keepsWindowOpen() {
    let guardObject = CloseGuard()
    #expect(!guardObject.windowShouldClose(NSWindow()))
    guardObject.testHelper()
}
"#,
    );
    let value = repo.run_json("dead-code", &[]);
    let output = cargo_bin()
        .current_dir(repo.root())
        .args(["review", "--dir", ".", "--git", "--hook"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    for (symbols, key) in [
        (&hook["test_only"], "n"),
        (&value["test_only_symbols"], "name"),
    ] {
        let entries = symbols.as_array().unwrap();
        assert!(
            entries.iter().any(|s| s[key] == "CloseGuard.testHelper"),
            "{symbols}"
        );
        assert!(
            !entries
                .iter()
                .any(|s| s[key] == "CloseGuard.windowShouldClose"),
            "{symbols}"
        );
    }
}

#[test]
fn dead_code_swift_appkit_delegate_requirements_check_owner_and_signature() {
    let repo = TestRepo::new();
    let source = r#"import AppKit
import Foundation
public final class CloseGuard: NSObject, NSWindowDelegate {
    public func windowShouldClose(_ sender: NSWindow) -> Bool { false }
    public func windowDidResize(_ note: Notification) {}
    public func unusedHelper() {}
}
public final class App: NSObject, NSApplicationDelegate {
    public func applicationDidFinishLaunching(_ note: Notification) {}
    public func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool { true }
}
public final class Menu: NSObject, NSMenuDelegate {
    public func menuWillOpen(_ menu: NSMenu) {}
    public func numberOfItems(in menu: NSMenu) -> Int { 1 }
}
"#;
    repo.write("Delegates.swift", source);
    let value = repo.run_json("dead-code", &[]);
    let dead = value["dead_symbols"].as_array().unwrap();
    assert!(
        dead.iter().any(|s| s["name"] == "CloseGuard.unusedHelper"),
        "{value}"
    );
    for name in [
        "CloseGuard.windowShouldClose",
        "CloseGuard.windowDidResize",
        "App.applicationDidFinishLaunching",
        "App.applicationSupportsSecureRestorableState",
        "Menu.menuWillOpen",
        "Menu.numberOfItems",
    ] {
        assert!(!dead.iter().any(|s| s["name"] == name), "{name}: {value}");
    }
    for (changed, name) in [
        (
            source.replace(", NSWindowDelegate", ""),
            "CloseGuard.windowShouldClose",
        ),
        (
            source.replace("sender: NSWindow", "sender: String"),
            "CloseGuard.windowShouldClose",
        ),
        (source.replace("in menu:", "_ menu:"), "Menu.numberOfItems"),
    ] {
        repo.write("Delegates.swift", changed);
        let value = repo.run_json("dead-code", &[]);
        let dead = value["dead_symbols"].as_array().unwrap();
        assert!(dead.iter().any(|s| s["name"] == name), "{name}: {value}");
    }
}

#[test]
fn dead_code_swift_window_delegate_keeps_non_witnesses_dead() {
    for (prefix, owner, method) in [
        (
            "import AppKit\n",
            "Panel",
            "public func windowWillClose(_ note: Notification) {}",
        ),
        (
            "import Foundation\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) {}",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(note: Notification) {}",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: String) {}",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) -> Bool { false }",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public static func windowWillClose(_ note: Notification) {}",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) async {}",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) throws {}",
        ),
        (
            "import AppKit\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification, extra: Int) {}",
        ),
        (
            "import AppKit\npublic struct Notification {}\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) {}",
        ),
        (
            "import AppKit\nprotocol NSWindowDelegate {}\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) {}",
        ),
        (
            "import AppKit\npublic struct Foundation {}\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Foundation.Notification) {}",
        ),
        (
            "import AppKit\npublic struct AppKit {}\n",
            "Panel: AppKit.NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) {}",
        ),
        (
            "import AppKit\nimport Other\n",
            "Panel: NSWindowDelegate",
            "public func windowWillClose(_ note: Notification) {}",
        ),
    ] {
        let repo = TestRepo::new();
        let source = format!("{prefix}public class {owner} {{\n    {method}\n}}\n");
        repo.write("Panel.swift", &source);
        let value = repo.run_json("dead-code", &[]);
        assert!(
            value["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Panel.windowWillClose"),
            "{source}: {value}"
        );
    }
}

#[test]
fn dead_code_swift_window_delegate_review_uses_the_selected_source() {
    for staged in [false, true] {
        let repo = TestRepo::new();
        repo.write(
            "Panel.swift",
            "import AppKit\npublic class Panel: NSWindowDelegate {}\n",
        );
        repo.init_git();
        repo.commit_all("base");
        repo.write("Panel.swift", "import AppKit\npublic class Panel: NSWindowDelegate {\n    public func windowWillClose(_ note: Notification) {}\n    public func unusedHelper() {}\n}\n");
        if staged {
            repo.stage_all();
            repo.write("Panel.swift", "import AppKit\npublic class Panel {\n    public func windowWillClose(_ note: Notification) {}\n    public func unusedHelper() {}\n}\n");
        }
        for command in ["dead-code", "review"] {
            let mut args = vec!["--git"];
            if command == "review" {
                args.push("--include-wip-dead");
            }
            if staged {
                args.push("--staged");
            }
            let value = repo.run_json(command, &args);
            let dead = value["dead_symbols"].as_array().unwrap();
            assert!(
                !dead
                    .iter()
                    .any(|symbol| symbol["name"] == "Panel.windowWillClose"),
                "{command}, staged={staged}: {value}"
            );
            assert!(
                dead.iter()
                    .any(|symbol| symbol["name"] == "Panel.unusedHelper"),
                "{value}"
            );
            if command == "review" {
                assert!(
                    value["api_changes"]["added"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|symbol| symbol["name"] == "Panel.windowWillClose"),
                    "{value}"
                );
            }
        }
        if staged {
            let ordinary = repo.run_json("dead-code", &[]);
            assert!(
                ordinary["dead_symbols"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|symbol| symbol["name"] == "Panel.windowWillClose"),
                "{ordinary}"
            );
        }
    }
}

#[test]
fn dead_code_swift_protocol_custom_configuration_is_explicit_and_typed() {
    let repo = TestRepo::new();
    repo.write("Widget.swift", "import Acme\npublic struct Widget: Acme.RefreshDelegate {\n public func refresh(_ value: Swift.String) {}\n public func refresh(_ value: Swift.Int) {}\n public func unusedHelper() {}\n}\n");
    repo.write("custom.toml", "[[swift_protocol_methods]]\nprotocol = 'Acme.RefreshDelegate'\nmethod = 'refresh'\nlabels = ['_']\nparameter_types = ['Swift.String']\nreturn_type = 'Swift.Void'\n");
    let output = cargo_bin_with_explicit_config()
        .args([
            "--config",
            repo.path("custom.toml").to_str().unwrap(),
            "dead-code",
            "--dir",
            repo.root().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let dead = value["dead_symbols"].as_array().unwrap();
    assert!(
        dead.iter().any(|s| s["name"] == "Widget.refresh"),
        "typed helper must remain: {value}"
    );
    assert_eq!(
        dead.iter()
            .filter(|s| s["name"] == "Widget.refresh")
            .count(),
        1,
        "{value}"
    );
    assert!(
        dead.iter().any(|s| s["name"] == "Widget.unusedHelper"),
        "{value}"
    );
    assert_eq!(
        dead.iter().find(|s| s["name"] == "Widget.refresh").unwrap()["line"],
        3,
        "{value}"
    );
}

#[test]
fn dead_code_swift_protocol_cross_file_conformances_use_the_whole_target() {
    let repo = TestRepo::new();
    repo.write("Package.swift", "import PackageDescription\nlet package = Package(name: \"Example\", targets: [.target(name: \"First\"), .target(name: \"Second\"), .target(name: \"Third\")])\n");
    for target in ["First", "Second", "Third"] {
        repo.create_dir_all(format!("Sources/{target}"));
    }
    repo.write(
        "Sources/First/Point.swift",
        "public struct Point: Hashable {}\n",
    );
    repo.write("Sources/First/Hash.swift", "extension Point {\n public func hash(into hasher: inout Hasher) {}\n public func unusedFirstHelper() {}\n}\n");
    repo.write("Sources/Second/Point.swift", "public struct Point {\n public func hash(into hasher: inout Hasher) {}\n public func unusedSecondHelper() {}\n}\n");
    repo.write(
        "Sources/Second/Conformance.swift",
        "extension Point: Hashable {}\n",
    );
    // Same owner spelling in a different target must not inherit a conformance.
    repo.write(
        "Sources/Third/Point.swift",
        "public struct Point {\n public func hash(into hasher: inout Hasher) {}\n}\n",
    );
    let value = repo.run_json("dead-code", &[]);
    let methods: Vec<_> = value["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|symbol| symbol["name"].as_str().unwrap().ends_with("hash"))
        .collect();
    assert_eq!(methods.len(), 1, "{value}");
    assert_eq!(methods[0]["file"], "Sources/Third/Point.swift", "{value}");
    for name in ["Point.unusedFirstHelper", "Point.unusedSecondHelper"] {
        assert!(
            value["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == name),
            "{value}"
        );
    }
    // The implementation is the only selected candidate file; conformance is unchanged elsewhere.
    let value = repo.run_json("dead-code", &["--glob", "Sources/Second/Point.swift"]);
    assert!(
        !value["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "Point.hash"),
        "{value}"
    );
}

#[test]
fn dead_code_swift_protocol_witnesses_are_excluded_from_test_only() {
    let repo = TestRepo::new();
    repo.create_dir_all("tests");
    repo.write("Point.swift", "public struct Point: Hashable {\n public func hash(into hasher: inout Hasher) {}\n public func testOnlyHelper() {}\n}\n");
    repo.write("tests/PointTests.swift", "func exercise(point: Point, hasher: inout Hasher) { point.hash(into: &hasher); point.testOnlyHelper() }\n");
    let value = repo.run_json("dead-code", &[]);
    assert!(
        value["test_only_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "Point.testOnlyHelper"),
        "{value}"
    );
    for field in ["dead_symbols", "test_only_symbols"] {
        assert!(
            !value[field]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Point.hash"),
            "{value}"
        );
    }
}

#[test]
fn dead_code_swift_protocol_requires_matching_shape_and_unambiguous_names() {
    for (prefix, owner, method) in [
        (
            "",
            "Point: Hashable",
            "public func hash(into value: inout String) {}",
        ),
        (
            "",
            "Point: Hashable",
            "public static func hash(into value: inout Hasher) {}",
        ),
        (
            "",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) async {}",
        ),
        (
            "",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) throws {}",
        ),
        (
            "",
            "Point: Hashable",
            "public func hash<T>(into value: inout Hasher) {}",
        ),
        ("", "Point", "public func hash(into value: inout Hasher) {}"),
        (
            "protocol Hashable {}\n",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) {}",
        ),
        (
            "typealias Hasher = String\n",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) {}",
        ),
        (
            "import Other\n",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) {}",
        ),
        (
            "#declareTypes()\n",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) {}",
        ),
        (
            "@DeclarePeers public struct Other {}\n",
            "Point: Hashable",
            "public func hash(into value: inout Hasher) {}",
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "Point.swift",
            format!("{prefix}public struct {owner} {{\n {method}\n}}\n"),
        );
        let value = repo.run_json("dead-code", &[]);
        let key = if prefix.starts_with("#declareTypes") || prefix.starts_with("@DeclarePeers") {
            "unverified_symbols"
        } else {
            "dead_symbols"
        };
        assert!(
            value[key]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Point.hash"),
            "{prefix} {owner} {method}: {value}"
        );
    }
}

#[test]
fn dead_code_swift_protocol_custom_static_and_qualified_names() {
    for (protocol, parameter, excluded) in [
        ("Acme.RefreshDelegate", "Swift.String", true),
        ("RefreshDelegate", "Swift.String", false),
        ("Acme.RefreshDelegate", "String", false),
    ] {
        let repo = TestRepo::new();
        repo.write("Widget.swift", format!("import Acme\nimport Other\npublic struct Widget: {protocol} {{\n public static func refresh(_ value: {parameter}) {{}}\n}}\n"));
        repo.write("custom.toml", "[[swift_protocol_methods]]\nprotocol='Acme.RefreshDelegate'\nmethod='refresh'\nlabels=['_']\nparameter_types=['Swift.String']\nreturn_type='Swift.Void'\nstatic=true\n");
        let output = cargo_bin_with_explicit_config()
            .arg("--config")
            .arg(repo.path("custom.toml"))
            .args(["dead-code", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let present = value["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "Widget.refresh");
        assert_eq!(present, !excluded, "{protocol} {parameter}: {value}");
    }
}

#[test]
fn dead_code_swift_protocol_custom_unqualified_types_keep_import_ambiguity() {
    for (expected, actual, returns, excluded) in [
        ("Payload", "Payload", "Swift.Void", false),
        ("Swift.String", "Swift.String", "Void", false),
        ("Swift.String", "Swift.String", "Swift.Void", true),
    ] {
        let repo = TestRepo::new();
        repo.write("Widget.swift", format!("import Acme\nimport Other\npublic struct Widget: Acme.P {{\n public func refresh(_ value: {actual}) -> {returns} {{}}\n}}\n"));
        repo.write("custom.toml", format!("[[swift_protocol_methods]]\nprotocol='Acme.P'\nmethod='refresh'\nlabels=['_']\nparameter_types=['{expected}']\nreturn_type='Swift.Void'\n"));
        let output = cargo_bin_with_explicit_config()
            .arg("--config")
            .arg(repo.path("custom.toml"))
            .args(["dead-code", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let present = value["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "Widget.refresh");
        assert_eq!(present, !excluded, "{expected} {returns}: {value}");
    }
}

#[test]
fn dead_code_swift_protocol_git_and_review_preserve_api_and_refs() {
    let repo = TestRepo::new();
    repo.write(
        "Widget.swift",
        "import Acme\npublic struct Widget: Acme.RefreshDelegate {\n public func removedHelper() {}\n}\n",
    );
    repo.write("custom.toml", "[[swift_protocol_methods]]\nprotocol='Acme.RefreshDelegate'\nmethod='refresh'\nlabels=['_']\nparameter_types=['Swift.String']\nreturn_type='Swift.Void'\n");
    repo.init_git();
    repo.commit_all("base");
    repo.write("Widget.swift", "import Acme\npublic struct Widget: Acme.RefreshDelegate {\n public func refresh(_ value: Swift.String) {}\n public func unusedHelper() {}\n}\n");
    for command in ["dead-code", "review"] {
        let mut process = cargo_bin_with_explicit_config();
        process
            .arg("--config")
            .arg(repo.path("custom.toml"))
            .arg(command)
            .arg("--dir")
            .arg(repo.root())
            .arg("--git");
        if command == "review" {
            process.arg("--include-wip-dead");
        }
        let output = process.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            !value["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Widget.refresh"),
            "{value}"
        );
        assert!(
            value["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Widget.unusedHelper"),
            "{value}"
        );
        if command == "review" {
            assert!(
                value["api_changes"]["added"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|symbol| symbol["name"] == "Widget.refresh"),
                "{value}"
            );
            let ordinary = repo.run_json("review", &["--git", "--include-wip-dead"]);
            assert_eq!(value["api_changes"], ordinary["api_changes"], "{value}");
            assert!(
                value["api_changes"]["removed_dead"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|symbol| symbol["name"] == "Widget.removedHelper"),
                "{value}"
            );
        }
    }
    let ordinary = repo.run_json("refs", &["--name", "refresh"]);
    let output = cargo_bin_with_explicit_config()
        .arg("--config")
        .arg(repo.path("custom.toml"))
        .args(["refs", "--dir"])
        .arg(repo.root())
        .args(["--name", "refresh"])
        .output()
        .unwrap();
    let configured: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(ordinary, configured);
}

#[test]
fn dead_code_swift_protocol_staged_uses_index_for_candidate_and_conformance() {
    for staged_conformance in [false, true] {
        let repo = TestRepo::new();
        repo.write("Package.swift", "import PackageDescription\nlet package = Package(name: \"Example\", targets: [.target(name: \"Core\")])\n");
        repo.create_dir_all("Sources/Core");
        repo.write("Sources/Core/Point.swift", "public struct Point {}\n");
        repo.write("Sources/Core/Conformance.swift", "\n");
        repo.init_git();
        repo.commit_all("base");
        repo.write(
            "Sources/Core/Point.swift",
            "public struct Point {\n public func hash(into hasher: inout Hasher) {}\n}\n",
        );
        if staged_conformance {
            repo.write(
                "Sources/Core/Conformance.swift",
                "extension Point: Hashable {}\n",
            );
        }
        repo.stage_all();
        // Working tree says precisely the opposite of the index.
        repo.write(
            "Sources/Core/Conformance.swift",
            if staged_conformance {
                "\n"
            } else {
                "extension Point: Hashable {}\n"
            },
        );
        for command in ["dead-code", "review"] {
            let mut args = vec!["--git", "--staged"];
            if command == "review" {
                args.push("--include-wip-dead");
            }
            let value = repo.run_json(command, &args);
            let present = value["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "Point.hash");
            assert_eq!(
                present, !staged_conformance,
                "{command}, staged={staged_conformance}: {value}"
            );
        }
    }
}

#[test]
fn dead_code_swift_protocol_bad_config_fails_before_session_or_mcp_starts() {
    let repo = TestRepo::new();
    repo.write("bad.toml", "[[swift_protocol_methods]]\nprotocol='Acme.P'\nmethod='refresh'\nlabels=['_']\nreturn_type='Void'\n");
    for command in ["dead-code", "review", "session", "mcp"] {
        let mut process = cargo_bin_with_explicit_config();
        process
            .arg("--config")
            .arg(repo.path("bad.toml"))
            .arg(command)
            .stdin(Stdio::null());
        if matches!(command, "dead-code" | "review") {
            process.arg("--dir").arg(repo.root());
        }
        let output = process.output().unwrap();
        assert!(!output.status.success(), "{command}");
        let diagnostic = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            diagnostic.contains("Failed to parse config file"),
            "{command}: {diagnostic}"
        );
    }
}

/// GitLab issue #24 回帰: Flyway の Java マイグレーションクラス
/// (`extends BaseJavaMigration`) は dead-code 検出から除外される。
#[test]
fn dead_code_excludes_flyway_java_migration() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/migration/src/main/java/db/migration")).unwrap();

    // Flyway migration クラス (extends BaseJavaMigration) ─ 除外対象
    let flyway_class = "package db.migration;\n\
                        import org.flywaydb.core.api.migration.BaseJavaMigration;\n\
                        import org.flywaydb.core.api.migration.Context;\n\
                        public class V2021_01_02__Zipcode extends BaseJavaMigration {\n\
                            public void migrate(Context context) throws Exception {}\n\
                        }\n";
    std::fs::write(
        root.join("app/migration/src/main/java/db/migration/V2021_01_02__Zipcode.java"),
        flyway_class,
    )
    .unwrap();

    // 通常の Java クラス (Flyway 非継承) ─ 直接参照なしなので dead に残るべき
    let regular_class = "package app.util;\n\
                         public class OrphanService {\n\
                             public void noOp() {}\n\
                         }\n";
    std::fs::create_dir_all(root.join("app/util")).unwrap();
    std::fs::write(root.join("app/util/OrphanService.java"), regular_class).unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead_names
            .iter()
            .any(|n| n.contains("V2021_01_02__Zipcode")),
        "Flyway BaseJavaMigration 継承クラスは framework entrypoint として除外されるべき: {dead_names:?}"
    );
    assert!(
        dead_names.iter().any(|n| n.contains("OrphanService")),
        "Flyway を継承しない通常の Java クラスは dead として残るべき (回帰担保): {dead_names:?}"
    );
}

/// GitLab issue #21: Laravel Eloquent リレーション戻り型 (`BelongsTo` 等) を持つ public
/// method は dead-code 検出から除外される。`->with('x')` 文字列 / magic property 経由で
/// Eloquent が呼ぶため、静的 caller が 0 件でも dead ではない。
#[test]
fn dead_code_excludes_laravel_eloquent_relation_methods() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/Models")).unwrap();
    let model_src = "<?php
namespace App\\Models;
use Illuminate\\Database\\Eloquent\\Relations\\BelongsTo;
use Illuminate\\Database\\Eloquent\\Relations\\HasMany;
class QueueModel extends Model {
    public function omataseGuidance(): BelongsTo { return $this->belongsTo(Guidance::class); }
    public function tags(): HasMany { return $this->hasMany(Tag::class); }
    public function plainHelper(): string { return ''; }
}
";
    std::fs::write(root.join("app/Models/QueueModel.php"), model_src).unwrap();
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    for name in ["omataseGuidance", "tags"] {
        assert!(
            !dead_names.iter().any(|n| n.contains(name)),
            "Eloquent relation メソッド `{name}` は除外されるべき: {dead_names:?}"
        );
    }
    // 戻り型が string の通常メソッドは除外対象外 (回帰担保)。
    assert!(
        dead_names.iter().any(|n| n.contains("plainHelper")),
        "Eloquent relation でない自前 method は dead として残るべき (回帰担保): {dead_names:?}"
    );
}

/// GitLab issue #22: `implements CanResetPasswordContract` クラスの
/// `getEmailForPasswordReset` / `sendPasswordResetNotification` は Laravel framework
/// (PasswordBroker / Notification) が contract 経由で呼ぶため dead から除外する。
#[test]
fn dead_code_excludes_laravel_can_reset_password_contract_methods() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/Models")).unwrap();
    let model_src = "<?php
namespace App\\Models;
class AccountEloquent extends Model implements CanResetPasswordContract {
    public function getEmailForPasswordReset(): string { return $this->email; }
    public function sendPasswordResetNotification($token): void {}
    public function someOtherMethod(): string { return ''; }
}
";
    std::fs::write(root.join("app/Models/AccountEloquent.php"), model_src).unwrap();
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    for name in ["getEmailForPasswordReset", "sendPasswordResetNotification"] {
        assert!(
            !dead_names.iter().any(|n| n.contains(name)),
            "CanResetPasswordContract 実装メソッド `{name}` は除外されるべき: {dead_names:?}"
        );
    }
    // contract 実装ではない自前 method は除外対象外 (回帰担保)。
    assert!(
        dead_names.iter().any(|n| n.contains("someOtherMethod")),
        "contract 実装ではない自前 method は dead として残るべき (回帰担保): {dead_names:?}"
    );
}

/// GitLab issue #20: `implements ControlValueAccessor` の Angular 装飾クラスの 4 規約
/// メソッド (writeValue / registerOnChange / registerOnTouched / setDisabledState) は
/// dead-code 検出から除外される。Angular Forms ランタイムが NG_VALUE_ACCESSOR provider
/// 経由で ngModel/formControl バインド時に呼ぶため、静的 caller が 0 件でも dead ではない。
#[test]
fn dead_code_excludes_angular_control_value_accessor_methods() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/app/shared")).unwrap();
    let cva_src = "\
import { Directive } from '@angular/core';
import { ControlValueAccessor } from '@angular/forms';
@Directive()
export abstract class AbstractBaseControl implements ControlValueAccessor {
    writeValue(obj: any) {}
    registerOnChange(fn: any) {}
    registerOnTouched(fn: any) {}
    setDisabledState(isDisabled: boolean) {}
    customHelper(): void {}
}
";
    std::fs::write(root.join("src/app/shared/abstract.ts"), cva_src).unwrap();
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    for name in [
        "writeValue",
        "registerOnChange",
        "registerOnTouched",
        "setDisabledState",
    ] {
        assert!(
            !dead_names.iter().any(|n| n.contains(name)),
            "ControlValueAccessor 規約メソッド `{name}` は除外されるべき: {dead_names:?}"
        );
    }
    // CVA 規約名でない自前メソッドは除外対象外 (回帰担保)。
    assert!(
        dead_names.iter().any(|n| n.contains("customHelper")),
        "CVA 規約外の自前メソッドは dead として残るべき (回帰担保): {dead_names:?}"
    );
}

/// GitLab issue #25: `@Directive()` / `@Component` 装飾の無い abstract 基底クラスでも
/// `implements ControlValueAccessor` を伴えば CVA 規約メソッドを dead から除外する。
/// 具象子クラスが別ファイルで `@Component({...NG_VALUE_ACCESSOR provider...})` を宣言し
/// `extends` する Angular の慣用パターン (装飾なし AbstractBaseControl 系) に対応。
#[test]
fn dead_code_excludes_cva_methods_in_undecorated_abstract_base() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/app/shared")).unwrap();
    // 抽象基底クラス: Angular デコレータ無し、`implements ControlValueAccessor` のみ
    let base_src = "\
import { ControlValueAccessor } from '@angular/forms';
export abstract class AbstractBaseControlComponent implements ControlValueAccessor {
    writeValue(obj: any) {}
    registerOnChange(fn: any) {}
    registerOnTouched(fn: any) {}
    customHelper() {}
}
";
    std::fs::write(
        root.join("src/app/shared/abstract.base.control.component.ts"),
        base_src,
    )
    .unwrap();
    // 具象子クラス: 別ファイルで @Component + NG_VALUE_ACCESSOR provider、extends 基底
    let concrete_src = "\
import { Component } from '@angular/core';
import { NG_VALUE_ACCESSOR } from '@angular/forms';
import { AbstractBaseControlComponent } from './abstract.base.control.component';
@Component({
    selector: 'bz-input-control',
    template: '<input />',
    providers: [{ provide: NG_VALUE_ACCESSOR, useExisting: InputControlComponent, multi: true }],
})
export class InputControlComponent extends AbstractBaseControlComponent {}
";
    std::fs::write(
        root.join("src/app/shared/input-control.component.ts"),
        concrete_src,
    )
    .unwrap();
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    for name in ["writeValue", "registerOnChange", "registerOnTouched"] {
        assert!(
            !dead_names.iter().any(|n| n.contains(name)),
            "装飾なし abstract 基底クラスの CVA 規約メソッド `{name}` は除外されるべき: {dead_names:?}"
        );
    }
    // CVA 規約外の自前メソッド customHelper は除外対象外 (装飾なし基底クラスでも誤抑止しない、回帰担保)。
    assert!(
        dead_names.iter().any(|n| n.contains("customHelper")),
        "CVA 規約外の自前メソッドは dead として残るべき (装飾なし基底でも誤抑止しない、回帰担保): {dead_names:?}"
    );
}

/// GitLab issue #23: `@HostListener` 付きメソッドは Angular ランタイムがイベント発火時に
/// 呼ぶため、静的 caller 0 件でも dead から除外する。
#[test]
fn dead_code_excludes_angular_host_listener_method() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    let component_src = "\
import { Component, HostListener } from '@angular/core';
@Component({ template: '' })
export class AppComponent {
    @HostListener('window:beforeunload', ['$event'])
    beforeUnloadHandler() {}
    plainHelper() {}
}
";
    std::fs::write(root.join("src/app/app.component.ts"), component_src).unwrap();
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead_names.iter().any(|n| n.contains("beforeUnloadHandler")),
        "@HostListener 付きメソッドは dead から除外されるべき: {dead_names:?}"
    );
    // member decorator が無い通常メソッドは除外対象外 (回帰担保)。
    assert!(
        dead_names.iter().any(|n| n.contains("plainHelper")),
        "member decorator のない通常メソッドは dead として残るべき (回帰担保): {dead_names:?}"
    );
}

fn dead_code_names(root: &std::path::Path) -> Vec<String> {
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect()
}

/// Angular は service (`@Injectable`) と pipe (`@Pipe`) の破棄時にも `ngOnDestroy` を呼び、
/// pipe の `transform` はテンプレートの `| name` から呼ぶ。どちらも TS 上の caller は 0 件が
/// 正常なので dead から除外する。service / pipe に `ngOnInit` などの他の hook は呼ばれないので、
/// そちらは dead のまま残す (hook 名を広げない)。
#[test]
fn dead_code_excludes_angular_service_and_pipe_runtime_methods() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::write(
        root.join("src/app/poller.service.ts"),
        "\
import { Injectable, OnDestroy } from '@angular/core';
@Injectable({ providedIn: 'root' })
export class PollerService implements OnDestroy {
    ngOnDestroy(): void {}
    ngOnInit(): void {}
}
",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/trim.pipe.ts"),
        "\
import { Pipe, PipeTransform } from '@angular/core';
@Pipe({ name: 'trim' })
export class TrimPipe implements PipeTransform {
    transform(value: string): string { return value.trim(); }
    ngOnDestroy(): void {}
    unusedHelper(): void {}
}
",
    )
    .unwrap();

    let dead_names = dead_code_names(root);
    for live in [
        "PollerService.ngOnDestroy",
        "TrimPipe.transform",
        "TrimPipe.ngOnDestroy",
    ] {
        assert!(
            !dead_names.iter().any(|n| n == live),
            "{live} は Angular ランタイムが呼ぶので dead ではない: {dead_names:?}"
        );
    }
    // 対照: service の ngOnInit は Angular に呼ばれず、pipe の自前メソッドも規約外。
    for dead in ["PollerService.ngOnInit", "TrimPipe.unusedHelper"] {
        assert!(
            dead_names.iter().any(|n| n == dead),
            "{dead} は dead として残るべき: {dead_names:?}"
        );
    }
}

/// 言語規約のエントリポイント (`main` / `Main`) はランタイムやローダが名前で呼ぶので、
/// リポジトリ内の caller が 0 件でも dead ではない。Java / C# は入口を宣言する型も
/// ビルド設定からしか参照されないので対象にする。入口と同じ型・ファイルにある
/// 他の未参照シンボルは引き続き dead として報告する (対照)。
#[test]
fn dead_code_excludes_program_entrypoints() {
    let cases: [(&str, &str, &[&str], &[&str]); 6] = [
        (
            "main.c",
            "int main(void) { return 0; }\nint unused_c_helper(void) { return 1; }\n",
            &["main"],
            &["unused_c_helper"],
        ),
        (
            "main.cpp",
            "#include <cstdio>\nint main() { return 0; }\nint unused_cpp_helper() { return 1; }\n",
            &["main"],
            &["unused_cpp_helper"],
        ),
        (
            "windows.cpp",
            "#ifdef _WIN32\nint wmain(int count, wchar_t**) { return count; }\n#else\nint main(int count, char**) { return count; }\n#endif\nint WINAPI wWinMain(HINSTANCE a, HINSTANCE b, LPWSTR c, int d) { return d; }\nint unused_win_helper() { return 1; }\n",
            &["wmain", "main", "wWinMain"],
            &["unused_win_helper"],
        ),
        (
            "Main.kt",
            "fun main(args: Array<String>) {}\nfun unusedHelper() {}\n",
            &["main"],
            &["unusedHelper"],
        ),
        (
            "App.java",
            "public class App {\n    public static void main(String[] args) {}\n    public static void unusedHelper() {}\n}\n",
            &["App", "App.main"],
            &["App.unusedHelper"],
        ),
        (
            "Program.cs",
            "class Program\n{\n    static void Main(string[] args) {}\n    public static void UnusedHelper() {}\n}\n",
            &["Program", "Program.Main"],
            &["Program.UnusedHelper"],
        ),
    ];
    for (file, source, live, dead) in cases {
        // 同名の `main` が複数ファイルにあると同名スキップに当たるので言語ごとに分ける。
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join(file), source).unwrap();
        let dead_names = dead_code_names(dir.path());
        for name in live {
            assert!(
                !dead_names.iter().any(|n| n == name),
                "{file}: エントリポイント {name} は dead ではない: {dead_names:?}"
            );
        }
        for name in dead {
            assert!(
                dead_names.iter().any(|n| n == name),
                "{file}: {name} は dead として残るべき: {dead_names:?}"
            );
        }
    }
}

#[test]
fn windows_crt_entrypoints_do_not_block_review_hook() {
    let repo = TestRepo::new();
    let original = "#ifdef _WIN32\nint wmain(int count, wchar_t**) { return count; }\n#else\nint main(int count, char**) { return count; }\n#endif\nint unused_win_helper() { return 1; }\n";
    repo.write("main.cpp", original);
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "main.cpp",
        original.replace("return count;", "return count + 1;"),
    );
    let json = repo.run_json("review", &["--git"]);
    assert!(
        json["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .all(|symbol| symbol["name"] != "wmain" && symbol["name"] != "main"),
        "{json}"
    );
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // 対照: 同じ差分で変更した通常の未参照関数は dead に残る。
    repo.write("main.cpp", original.replace("return 1;", "return 2;"));
    let json = repo.run_json("review", &["--git"]);
    assert!(
        json["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "unused_win_helper"),
        "{json}"
    );
}

#[test]
fn dead_code_excludes_angular_component_referenced_by_selector_tag() {
    // GitLab #26: standalone component class は TS 上の直接参照が無くても、
    // template の custom element tag (`<bz-popup>`) が selector に一致すれば live。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::write(
        root.join("src/app/popup.component.ts"),
        "\
import { Component } from '@angular/core';
@Component({ selector: 'bz-popup', template: '' })
export class PopupComponent {}
",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/unused.component.ts"),
        "\
import { Component } from '@angular/core';
@Component({ selector: 'bz-unused', template: '' })
export class UnusedComponent {}
",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/host.component.html"),
        "<section><bz-popup></bz-popup></section>\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead_names.iter().any(|n| n.contains("PopupComponent")),
        "template selector `<bz-popup>` に対応する component class は live になるべき: {dead_names:?}"
    );
    assert!(
        dead_names.iter().any(|n| n.contains("UnusedComponent")),
        "未使用 selector の component は dead として残るべき: {dead_names:?}"
    );
}

#[test]
fn dead_code_excludes_angular_provider_option_callback() {
    // GitLab #26: RECAPTCHA_LOADER_OPTIONS の useValue callback は ng-recaptcha 側から
    // 呼ばれるため、直接 caller が 0 件でも dead ではない。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::write(
        root.join("src/app/app.component.ts"),
        "\
import { Component } from '@angular/core';
import { RECAPTCHA_LOADER_OPTIONS } from 'ng-recaptcha-2';
@Component({
  template: '',
  providers: [{
    provide: RECAPTCHA_LOADER_OPTIONS,
    useValue: {
      onBeforeLoad(url: URL) { return url; },
      otherCallback() { return 1; },
    }
  }]
})
export class AppComponent {}
",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead_names.iter().any(|n| n.contains("onBeforeLoad")),
        "RECAPTCHA_LOADER_OPTIONS の onBeforeLoad callback は dead から除外されるべき: {dead_names:?}"
    );
    assert!(
        dead_names.iter().any(|n| n.contains("otherCallback")),
        "allowlist 外の provider object method は dead として残るべき: {dead_names:?}"
    );
}

#[test]
fn dead_code_keeps_c_struct_live_when_used_as_type() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("sample.c"),
        "\
struct text_server_data {
    int command;
};

struct unused_data {
    int value;
};

struct forward_only;
struct forward_only {
    int y;
};

typedef struct forward_alias forward_alias;
struct forward_alias {
    int z;
};

int parse_header(struct text_server_data* header) {
    struct text_server_data local;
    local.command = header->command;
    return local.command;
}
",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead_names.iter().any(|n| n == "text_server_data"),
        "型として使われている struct は dead ではない: {dead_names:?}"
    );
    assert!(
        dead_names.iter().any(|n| n == "unused_data"),
        "未使用 struct は dead として残るべき: {dead_names:?}"
    );
    assert!(
        dead_names.iter().any(|n| n == "forward_only"),
        "forward declaration だけでは body 付き struct を live にしない: {dead_names:?}"
    );
    assert!(
        dead_names.iter().any(|n| n == "forward_alias"),
        "typedef forward declaration だけでは body 付き struct を live にしない: {dead_names:?}"
    );
}

#[test]
fn dead_code_skips_linguist_generated_files() {
    // .gitattributes で linguist-generated 指定されたファイルは
    // dead-code 検出から除外する（tree-sitter parser.c 等の生成物対応）。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join(".gitattributes"),
        "src/generated_sample.rs linguist-generated\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/generated_sample.rs"),
        "pub fn unused_generated_symbol() {}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/hand_written_sample.rs"),
        "pub fn unused_hand_written_symbol() {}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success(), "dead-code は成功するべき");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead = json["dead_symbols"].as_array().expect("dead_symbols 配列");
    let names: Vec<&str> = dead.iter().filter_map(|s| s["name"].as_str()).collect();

    assert!(
        !names.contains(&"unused_generated_symbol"),
        "linguist-generated ファイルのシンボルは報告すべきでない: {names:?}"
    );
    assert!(
        names.contains(&"unused_hand_written_symbol"),
        "通常ファイルの未参照シンボルは dead として報告されるべき: {names:?}"
    );
}

/// 生成ファイルは dead 判定の**候補**から外すだけで、その中の参照は数える。
///
/// gRPC の生成ハンドラ (`*_grpc.pb.go`) だけが手書きのサーバ実装を呼ぶ構成で、旧実装は
/// 生成ファイルを参照の走査からも外していたため、生きている `Server.SayHello` を dead と
/// 報告していた (`--include-generated` も dead-code には配線されておらず、除外の申告も
/// 無かった)。候補から外した生成ファイルは `generated_candidates_skipped` で申告し、
/// `--include-generated` では生成ファイルのシンボルも候補にする。
#[test]
fn dead_code_counts_references_inside_generated_files() {
    const GENERATED: &str = "\
// Code generated by protoc-gen-go-grpc. DO NOT EDIT.

package api

type GreeterServer interface {
\tSayHello(name string) string
}

func Dispatch(s GreeterServer) string {
\treturn s.SayHello(\"x\")
}
";
    const SERVER: &str = "\
package server

type Server struct{}

func (s *Server) SayHello(name string) string {
\treturn \"hello \" + name
}

func (s *Server) Unused() {}
";
    fn dead_names(json: &serde_json::Value) -> Vec<String> {
        json["dead_symbols"]
            .as_array()
            .expect("dead_symbols 配列")
            .iter()
            .filter_map(|s| s["name"].as_str().map(str::to_string))
            .collect()
    }

    let repo = TestRepo::new();
    repo.create_dir_all("api");
    repo.create_dir_all("server");
    repo.write("api/greeter_grpc.pb.go", GENERATED);
    repo.write("server/server.go", SERVER);

    let default = repo.run_json("dead-code", &[]);
    let dead = dead_names(&default);
    assert!(
        !dead.iter().any(|n| n == "Server.SayHello"),
        "生成ハンドラから呼ばれるサーバ実装は live: {default}"
    );
    // 対照: 生成ファイルから呼ばれていないメソッドは dead のまま。
    assert!(
        dead.iter().any(|n| n == "Server.Unused"),
        "どこからも呼ばれないメソッドは dead: {default}"
    );
    // 生成ファイル自身のシンボルは既定では候補にしない (未参照の Dispatch も報告しない)。
    assert!(!dead.iter().any(|n| n == "Dispatch"), "{default}");
    assert_eq!(
        default["generated_candidates_skipped"],
        serde_json::json!({"generated": 1, "paths": ["api/greeter_grpc.pb.go"]}),
        "候補から外した生成ファイルを申告する: {default}"
    );

    // --include-generated: 生成ファイルも候補になり、申告は消える。参照の数え方は同じ。
    let included = repo.run_json("dead-code", &["--include-generated"]);
    let dead = dead_names(&included);
    assert!(
        dead.iter().any(|n| n == "Dispatch"),
        "生成ファイルの未参照シンボルも候補になる: {included}"
    );
    assert!(!dead.iter().any(|n| n == "Server.SayHello"), "{included}");
    assert!(
        included.get("generated_candidates_skipped").is_none(),
        "{included}"
    );

    // --git: diff に入った生成ファイルも候補から外して申告し、参照は数える。
    repo.init_git();
    repo.commit_all("init");
    repo.write(
        "api/greeter_grpc.pb.go",
        format!("{GENERATED}\n// regenerated\n"),
    );
    repo.write("server/server.go", format!("{SERVER}\n// touched\n"));
    let git = repo.run_json("dead-code", &["--git"]);
    let dead = dead_names(&git);
    assert!(!dead.iter().any(|n| n == "Server.SayHello"), "{git}");
    assert!(dead.iter().any(|n| n == "Server.Unused"), "{git}");
    assert_eq!(
        git["generated_candidates_skipped"]["paths"],
        serde_json::json!(["api/greeter_grpc.pb.go"]),
        "{git}"
    );
}

#[test]
fn dead_code_excludes_vendor_dir_by_default() {
    // パッケージマネージャ配下 (vendor/, node_modules/, .venv/ 等) は
    // 既定で dead-code 走査から除外される。`--include-vendor` で opt-in 可能。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("vendor/pkg-a/src")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("vendor/pkg-a/src/lib.php"),
        "<?php\nfunction vendor_only_helper(): void { echo 'x'; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app.php"),
        "<?php\nfunction app_only_helper(): void { echo 'y'; }\n",
    )
    .unwrap();

    // 既定: vendor 除外
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<&str> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        !names.contains(&"vendor_only_helper"),
        "vendor/ 配下の symbol は既定で dead-code に含めない: {names:?}"
    );
    assert!(
        names.contains(&"app_only_helper"),
        "src/ 配下の未参照 symbol は dead として報告される: {names:?}"
    );

    // opt-in: --include-vendor で vendor も含める
    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--include-vendor",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<&str> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        names.contains(&"vendor_only_helper"),
        "--include-vendor で vendor/ 配下も対象に含まれる: {names:?}"
    );
}

#[test]
fn dead_code_excludes_tests_dir_by_default() {
    // テストディレクトリ (tests/, Tests/, __tests__/, spec/, testdata/) は
    // 既定で dead-code 走査から除外される。`--include-tests` で opt-in 可能。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("tests/unit")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    // 意図的に PHPUnit 命名規約 (`^test[A-Z_]`) に合致しない関数名を使い、
    // 「ディレクトリ除外」単独での効果を検証する。
    std::fs::write(
        root.join("tests/unit/sample_case.php"),
        "<?php\nfunction fixture_assertion_helper(): void { echo 'y'; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/runtime.php"),
        "<?php\nfunction runtime_only_helper(): void { echo 'z'; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<&str> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        !names.contains(&"fixture_assertion_helper"),
        "tests/ 配下の symbol は既定で dead-code に含めない: {names:?}"
    );
    assert!(
        names.contains(&"runtime_only_helper"),
        "src/ 配下の未参照 symbol は dead として報告される: {names:?}"
    );

    // opt-in: --include-tests
    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--include-tests",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<&str> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        names.contains(&"fixture_assertion_helper"),
        "--include-tests で tests/ 配下も対象に含まれる: {names:?}"
    );
}

#[test]
fn dead_code_framework_laravel_excludes_migrations_and_controllers() {
    // --framework laravel で Laravel の規約的エントリポイント
    // (database/migrations, app/Http/Controllers 等) が除外されることを検証。
    // 一次創作の Laravel-ish な最小構造を使い、対象プロジェクトのコードは引用しない。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("app/Http/Controllers")).unwrap();
    std::fs::create_dir_all(root.join("app/Services")).unwrap();
    std::fs::create_dir_all(root.join("database/migrations")).unwrap();
    std::fs::create_dir_all(root.join("database/seeds")).unwrap();

    std::fs::write(
        root.join("app/Http/Controllers/SampleController.php"),
        "<?php\nclass SampleController {\n    public function index() { return 'x'; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/Services/SampleService.php"),
        "<?php\nclass SampleService {\n    public function loadProfile() { return []; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("database/migrations/2025_01_example.php"),
        "<?php\nclass CreateExampleTable {\n    public function up() {}\n    public function down() {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("database/seeds/ExampleSeeder.php"),
        "<?php\nclass ExampleSeeder {\n    public function run() {}\n}\n",
    )
    .unwrap();

    // --framework laravel なし: Controllers / migrations / seeds も dead 候補に出る
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        names.iter().any(|n| n.contains("SampleController")),
        "framework preset なしでは Controller が dead 候補に出る: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.contains("CreateExampleTable")),
        "framework preset なしでは migration class が dead 候補に出る: {names:?}"
    );

    // --framework laravel: Controllers / migrations / seeds は除外、Services は残る
    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--framework",
            "laravel",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    for banned in ["SampleController", "CreateExampleTable", "ExampleSeeder"] {
        assert!(
            !names.iter().any(|n| n.contains(banned)),
            "{banned} は Laravel preset で除外されるべき: {names:?}"
        );
    }
    assert!(
        names
            .iter()
            .any(|n| n.contains("SampleService") || n.contains("loadProfile")),
        "app/Services/ 配下は Laravel preset でも dead 判定される: {names:?}"
    );
}

#[test]
fn dead_code_excludes_php_pseudo_enum_factory() {
    // Laravel / DDD 系の AbstractValueObject 派生クラスの擬似 enum パターンが dead-code から
    // 除外されることを検証する。dead-code 経路は常に exclude_framework_entrypoints=true
    // で呼ばれるため、preset 指定の有無に関わらず擬似 enum は除外される。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src/Models/Menu")).unwrap();
    std::fs::write(
        root.join("src/Models/Menu/MenuName.php"),
        r#"<?php
class MenuName extends AbstractValueObjectString {
    public static function MENU_HOME(): self {
        return new self('MENU_HOME');
    }
    public static function MENU_DASHBOARD(): static {
        return new static('MENU_DASHBOARD');
    }
    /** メソッド名と new self('...') の文字列が不一致 → 擬似 enum ではない */
    public static function notPseudo(): self {
        return new self('different_name');
    }
    public function getValue(): string {
        return 'unused-impl';
    }
}
"#,
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    // 擬似 enum (MENU_HOME / MENU_DASHBOARD) は除外される
    for banned in ["MENU_HOME", "MENU_DASHBOARD"] {
        assert!(
            !names.iter().any(|n| n.contains(banned)),
            "PHP 擬似 enum factory ({banned}) は除外されるべき: {names:?}"
        );
    }
    // 擬似 enum でない static method (notPseudo) は残る
    assert!(
        names.iter().any(|n| n.contains("notPseudo")),
        "メソッド名と new self() の引数が不一致なら擬似 enum ではないので dead に残る: {names:?}"
    );
}

#[test]
fn dead_code_excludes_php_method_with_runtime_annotation() {
    // @TypeItem などの runtime annotation 付きメソッドは reflection 経由で
    // 動的呼び出しされるため dead-code から除外する。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src/Bases/Meta")).unwrap();
    std::fs::write(
        root.join("src/Bases/Meta/EntityType.php"),
        r#"<?php
class EntityType extends AbstractValueObjectString {
    /**
     * @\App\Annotations\TypeItem(id=1, name="SurveyNode", alt_name="survey-node")
     * @return static
     */
    public static function SurveyNode(): self {
        return new self('SurveyNode');
    }

    /** 通常の static method (annotation なし) */
    public static function plainMethod(): self {
        return new self('plainMethod');
    }
}
"#,
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--framework",
            "laravel",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    assert!(
        !names.iter().any(|n| n.contains("SurveyNode")),
        "@TypeItem 付きメソッドは dead から除外されるべき: {names:?}"
    );
    // plainMethod は擬似 enum パターンなので、こちらも除外される (= dead に出ない)
}

/// `--framework nextjs` で Next.js App Router の規約 entrypoint
/// (page / layout / route / loading 等) と Pages Router 配下が dead-code から除外される。
/// (レポート 2026-05-04-next-page-and-react-memo-false-positives.md パターン2 の再現)
#[test]
fn dead_code_framework_nextjs_excludes_app_and_pages_routes() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src/app/(authenticated)/dashboard")).unwrap();
    std::fs::create_dir_all(root.join("src/app/api/users")).unwrap();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::create_dir_all(root.join("src/pages/api")).unwrap();
    std::fs::create_dir_all(root.join("src/services")).unwrap();

    std::fs::write(
        root.join("src/app/(authenticated)/dashboard/page.tsx"),
        "export default function DashboardPage() { return null; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/api/users/route.ts"),
        "export function GET() { return new Response('ok'); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/layout.tsx"),
        "export default function RootLayout({ children }: { children: React.ReactNode }) { return <>{children}</>; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/pages/api/legacy.ts"),
        "export default function handler() { return null; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/services/orphan.ts"),
        "export function unusedService() { return 1; }\n",
    )
    .unwrap();

    // --framework なし: 全部 dead に出る
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        names.iter().any(|n| n == "DashboardPage"),
        "preset なしでは page default export も dead 判定: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "unusedService"),
        "preset なしでは services 配下も dead 判定: {names:?}"
    );

    // --framework nextjs: app/page, app/route, app/layout, pages/** は除外、services は残る
    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--framework",
            "nextjs",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    for banned in ["DashboardPage", "GET", "RootLayout", "handler"] {
        assert!(
            !names.iter().any(|n| n == banned),
            "{banned} は Next.js preset で除外されるべき: {names:?}"
        );
    }
    assert!(
        names.iter().any(|n| n == "unusedService"),
        "src/services/ 配下は Next.js preset でも dead 判定される: {names:?}"
    );
}

/// `--framework` 未指定でも `package.json` の `dependencies.next` を検出して nextjs
/// プリセットを自動適用する。Issue 2026-05-20 で 3 回再発した `app/**/page.tsx` の
/// default export が dead 判定される問題への対応。
#[test]
fn dead_code_auto_detect_nextjs_from_package_json_dependencies() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src/app/(authenticated)/admin")).unwrap();
    std::fs::create_dir_all(root.join("src/services")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{ "name": "demo", "dependencies": { "next": "^15.0.0", "react": "^19.0.0" } }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/(authenticated)/admin/page.tsx"),
        "export default function AdminPage() { return null; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/services/orphan.ts"),
        "export function unusedService() { return 1; }\n",
    )
    .unwrap();

    // --framework 指定なし: package.json の next 依存から自動的に nextjs プリセット適用
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    assert!(
        !names.iter().any(|n| n == "AdminPage"),
        "package.json に next 依存があれば --framework 未指定でも AdminPage は除外されるべき: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "unusedService"),
        "src/services/ 配下は auto-detect でも dead 判定される (誤除外しない): {names:?}"
    );
}

/// ルートに manifest がないモノレポでも、配下の Next.js workspace を自動検出する。
#[test]
fn dead_code_auto_detect_nextjs_from_monorepo_package() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let app = root.join("apps/site");
    let sibling = root.join("apps/api");

    std::fs::create_dir_all(app.join("src/app/dashboard")).unwrap();
    std::fs::create_dir_all(app.join("src/services")).unwrap();
    std::fs::create_dir_all(sibling.join("app/admin")).unwrap();
    std::fs::write(
        app.join("package.json"),
        r#"{ "name": "site", "dependencies": { "next": "^15.0.0" } }"#,
    )
    .unwrap();
    std::fs::write(
        app.join("src/app/dashboard/page.tsx"),
        "export default function DashboardPage() { return null; }\n",
    )
    .unwrap();
    std::fs::write(
        app.join("src/services/orphan.ts"),
        "export function unusedService() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        sibling.join("package.json"),
        r#"{ "name": "api", "dependencies": { "react": "^19.0.0" } }"#,
    )
    .unwrap();
    std::fs::write(
        sibling.join("app/admin/page.tsx"),
        "export default function SiblingPage() { return null; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    assert!(
        !names.iter().any(|n| n == "DashboardPage"),
        "monorepo 配下の package.json で Next.js を検出し、規約ページを除外する: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "unusedService"),
        "同じ workspace 内でも規約外 export は dead のままにする: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "SiblingPage"),
        "Next.js ではない兄弟 workspace の規約風ファイルは除外しない: {names:?}"
    );
}

/// `devDependencies` 経由の `next` 依存も自動検出対象に含める (Next.js は通常
/// dependencies に置かれるが、SSG 専用や CLI tooling として dev に置くプロジェクトもある)。
#[test]
fn dead_code_auto_detect_nextjs_from_package_json_dev_dependencies() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("app")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{ "name": "demo", "devDependencies": { "next": "^15.0.0" } }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("app/page.tsx"),
        "export default function HomePage() { return null; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !names.iter().any(|n| n == "HomePage"),
        "devDependencies.next からも自動検出されるべき: {names:?}"
    );
}

/// `package.json` が無いプロジェクトでは auto-detect は発動せず、`app/**/page.tsx` の
/// default export は dead 判定のまま残る (誤検出しない方向への保守的フォールバック)。
#[test]
fn dead_code_auto_detect_skipped_without_package_json() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::write(
        root.join("src/app/page.tsx"),
        "export default function NotNextPage() { return null; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        names.iter().any(|n| n == "NotNextPage"),
        "package.json が無ければ auto-detect は発動せず、page.tsx の default export は dead 判定のまま: {names:?}"
    );
}

/// `peerDependencies` / `optionalDependencies` 経由の `next` は誤爆しやすいため
/// auto-detect の対象外とする (Next.js ライブラリやテスト fixture 対策)。
#[test]
fn dead_code_auto_detect_ignores_peer_dependencies_next() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{ "name": "next-helper-lib", "peerDependencies": { "next": ">=13" } }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/page.tsx"),
        "export default function PeerOnlyPage() { return null; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        names.iter().any(|n| n == "PeerOnlyPage"),
        "peerDependencies のみの next は auto-detect 対象外。page.tsx の default export は dead 判定のまま: {names:?}"
    );
}

#[test]
fn dead_code_exclude_glob_and_exclude_dir_drop_targets() {
    // --exclude-glob 'app/Legacy/**' と --exclude-dir custom_dir で
    // それぞれサブツリーが除外されることを検証。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("app/Legacy")).unwrap();
    std::fs::create_dir_all(root.join("custom_dir/sub")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();

    std::fs::write(
        root.join("app/Legacy/OldHandler.php"),
        "<?php\nclass OldHandler {\n    public function legacyEntry() {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("custom_dir/sub/PluginBridge.php"),
        "<?php\nclass PluginBridge {\n    public function pluginEntry() {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/runtime.php"),
        "<?php\nfunction runtime_only_entry() {}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--exclude-glob",
            "app/Legacy/**",
            "--exclude-dir",
            "custom_dir",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();

    assert!(
        !names
            .iter()
            .any(|n| n.contains("OldHandler") || n.contains("legacyEntry")),
        "--exclude-glob 指定パターンは除外される: {names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n.contains("PluginBridge") || n.contains("pluginEntry")),
        "--exclude-dir 指定ディレクトリは除外される: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "runtime_only_entry"),
        "非除外 src/ の未参照シンボルは dead として報告される: {names:?}"
    );
}

#[test]
fn dead_code_framework_laravel_preset_works_when_dir_is_app_root() {
    // F1 回帰テスト: `--dir <fixture>/app --framework laravel` の場合も
    // プリセット glob が効き、`Http/Controllers/` 配下が dead_symbols から除外されること。
    // 従来は `**/app/Http/Controllers/**` が `--dir` 相対パス (`Http/Controllers/...`) に
    // マッチせず Controller が全件 FP になっていた。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/Http/Controllers")).unwrap();
    std::fs::create_dir_all(root.join("app/Services")).unwrap();

    std::fs::write(
        root.join("app/Http/Controllers/SampleController.php"),
        "<?php\nclass SampleController {\n    public function index() { return 'x'; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/Services/SampleService.php"),
        "<?php\nclass SampleService {\n    public function loadProfile() { return []; }\n}\n",
    )
    .unwrap();

    // --dir を `app/` 直下に指定 — 旧挙動では Laravel プリセット無効で SampleController が dead
    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.join("app").to_str().unwrap(),
            "--framework",
            "laravel",
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !names.iter().any(|n| n.contains("SampleController")),
        "--dir が app/ 直下でも Laravel preset で Controllers/ は除外されるべき (F1 regression): {names:?}"
    );
    // app/Services は Laravel プリセットの対象外なので dead 判定が残るのが正しい
    assert!(
        names
            .iter()
            .any(|n| n.contains("SampleService") || n.contains("loadProfile")),
        "app/Services は Laravel preset 対象外のため dead 判定されるべき: {names:?}"
    );
}

#[test]
fn dead_code_framework_laravel_excludes_exceptions_handler() {
    // F2 回帰テスト: Laravel プリセットに `**/app/Exceptions/**` が含まれること。
    // App\Exceptions\Handler::report は bootstrap/app.php の規約で登録される
    // フレームワーク hook で、dead_symbols に含めるべきでない。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/Exceptions")).unwrap();
    std::fs::create_dir_all(root.join("app/Services")).unwrap();

    std::fs::write(
        root.join("app/Exceptions/Handler.php"),
        "<?php\nclass Handler {\n    public function report(\\Throwable $e) { return null; }\n    public function render($request, \\Throwable $e) { return null; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/Services/SampleService.php"),
        "<?php\nclass SampleService {\n    public function loadProfile() { return []; }\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--framework",
            "laravel",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    for banned in ["Handler", "report", "render"] {
        assert!(
            !names.iter().any(|n| n.contains(banned)),
            "{banned} は app/Exceptions/ 配下なので Laravel preset で除外されるべき: {names:?}"
        );
    }
}

#[test]
fn dead_code_framework_laravel_covers_renamed_app_dir() {
    // F6 (F1 拡張で代替): Laravel プリセットの `**/X/**` 省略版マッチにより、
    // `app/` を `core/` のようにリネームした独自レイアウトや、
    // モノレポでサブディレクトリ配下に Laravel 規約構造を持つ場合でも
    // プリセットが効くこと。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    // `core/` (Laravel 標準の `app/` をリネームした想定) 配下に規約構造を作る
    std::fs::create_dir_all(root.join("core/Http/Controllers")).unwrap();
    std::fs::create_dir_all(root.join("core/Services")).unwrap();
    std::fs::create_dir_all(root.join("packages/sub/Http/Middleware")).unwrap();

    std::fs::write(
        root.join("core/Http/Controllers/SampleController.php"),
        "<?php\nclass SampleController {\n    public function index() { return 'x'; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("core/Services/SampleService.php"),
        "<?php\nclass SampleService {\n    public function loadProfile() { return []; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("packages/sub/Http/Middleware/SampleMiddleware.php"),
        "<?php\nclass SampleMiddleware {\n    public function handle() { return null; }\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "dead-code",
            "--dir",
            root.to_str().unwrap(),
            "--framework",
            "laravel",
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let names: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    // F1 で追加した `**/Http/Controllers/**` `**/Http/Middleware/**` 等の省略版マッチが
    // Laravel 標準外 (`core/`, `packages/sub/`) のレイアウトにも効くこと
    assert!(
        !names.iter().any(|n| n.contains("SampleController")),
        "core/Http/Controllers 配下 (リネーム済み app/) は preset で除外されるべき: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("SampleMiddleware")),
        "packages/sub/Http/Middleware (モノレポ配下) は preset で除外されるべき: {names:?}"
    );
    // core/Services は preset 対象外なので残る
    assert!(
        names
            .iter()
            .any(|n| n.contains("SampleService") || n.contains("loadProfile")),
        "core/Services は preset 対象外で dead 判定が残るべき: {names:?}"
    );
}

#[test]
fn dead_code_excludes_kotlin_override() {
    // Kotlin の `override` メソッドは親 interface / superclass 経由で呼ばれるため
    // cross-file refs では追跡できず、dead-code 判定で偽陽性になる。
    // AdapterView.OnItemSelectedListener / TextWatcher の override は除外されるべき。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("MainActivity.kt"),
        r#"package com.example

class MainActivity : AppCompatActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {}

    fun setup() {
        val watcher = object : TextWatcher {
            override fun afterTextChanged(s: Editable?) {}
        }
    }

    override fun onItemSelected(parent: AdapterView<*>?, view: View?, position: Int, id: Long) {}
    override fun onNothingSelected(parent: AdapterView<*>?) {}

    fun unusedRegular() {}
}
"#,
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success(), "dead-code は成功するべき");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead = json["dead_symbols"].as_array().expect("dead_symbols 配列");
    let names: Vec<&str> = dead.iter().filter_map(|s| s["name"].as_str()).collect();

    for override_name in [
        "MainActivity.onCreate",
        "MainActivity.onItemSelected",
        "MainActivity.onNothingSelected",
        "MainActivity.afterTextChanged",
    ] {
        assert!(
            !names.contains(&override_name),
            "Kotlin の override メソッド {override_name} は dead に含めるべきでない: {names:?}"
        );
    }
    // override でない通常メソッドは dead として残る
    assert!(
        names.contains(&"MainActivity.unusedRegular"),
        "override でない未参照メソッドは dead として報告されるべき: {names:?}"
    );
}

#[test]
fn dead_code_excludes_java_override_annotation() {
    // Java の `@Override` アノテーション付きメソッドも dead から除外される。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("Sample.java"),
        r#"package com.example;

public class Sample extends Base {
    @Override
    public void handleEvent() {}

    public void plainUnused() {}
}
"#,
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success(), "dead-code は成功するべき");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead = json["dead_symbols"].as_array().expect("dead_symbols 配列");
    let names: Vec<&str> = dead.iter().filter_map(|s| s["name"].as_str()).collect();

    assert!(
        !names.iter().any(|n| n.ends_with(".handleEvent")),
        "@Override 付きメソッドは dead に含めるべきでない: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with(".plainUnused")),
        "@Override のない未参照メソッドは dead として報告されるべき: {names:?}"
    );
}

#[test]
fn dead_code_excludes_android_manifest_activity() {
    // AndroidManifest.xml で `android:name=".MainActivity"` と宣言された
    // activity は Android OS から起動されるため dead に含めるべきでない。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("AndroidManifest.xml"),
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android">
  <application>
    <activity android:name=".MainActivity" android:exported="true">
      <intent-filter>
        <action android:name="android.intent.action.MAIN" />
        <category android:name="android.intent.category.LAUNCHER" />
      </intent-filter>
    </activity>
  </application>
</manifest>
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("MainActivity.kt"),
        r#"package com.example

class MainActivity : AppCompatActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {}
}
"#,
    )
    .unwrap();

    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success(), "dead-code は成功するべき");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead = json["dead_symbols"].as_array().expect("dead_symbols 配列");
    let names: Vec<&str> = dead.iter().filter_map(|s| s["name"].as_str()).collect();

    assert!(
        !names.contains(&"MainActivity"),
        "AndroidManifest.xml で宣言された activity は dead 扱いすべきでない: {names:?}"
    );
}

#[test]
fn go_test_entrypoints_are_live_but_unused_helpers_remain_dead() {
    for package in ["calc", "calc_test"] {
        let repo = TestRepo::new();
        let source = format!(
            r#"//go:build integration
package {package}
import tt "testing"
func TestAdd(t *tt.T) {{ UsedHelper() }}
func BenchmarkAdd(b *tt.B) {{}}
func FuzzAdd(f *tt.F) {{}}
func TestMain(m *tt.M) {{}}
func Example() {{}}
func ExampleAdd() {{}}
func ExampleAdd_method() {{}}
func TestÉ(t *tt.T) {{}}
func Testª(t *tt.T) {{}}
func Testé(t *tt.T) {{}}
func Test(t *tt.T) {{}}
func UsedHelper() {{}}
func UnusedHelper() {{}}
func Testfoo(t *tt.T) {{}}
func TestWrong(t *tt.B) {{}}
func TestMany(t, other *tt.T) {{}}
func TestReturn(t *tt.T) int {{ return 0 }}
func TestGeneric[T any](t *tt.T) {{}}
func TestVariadic(t ...*tt.T) {{}}
func TestValue(t tt.T) {{}}
func ExampleArgs(t *tt.T) {{}}
func Examplelower() {{}}
type Holder struct {{}}
func (h Holder) TestMethod(t *tt.T) {{}}
"#
        );
        repo.write("calc_test.go", &source);
        repo.write(
            "calc.go",
            format!(
                "package {package}\nimport \"testing\"\nfunc TestOrdinary(t *testing.T) {{}}\n"
            ),
        );
        let json = repo.run_json("dead-code", &[]);
        let names: Vec<_> = json["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        for live in [
            "TestAdd",
            "BenchmarkAdd",
            "FuzzAdd",
            "TestMain",
            "Example",
            "ExampleAdd",
            "ExampleAdd_method",
            "TestÉ",
            "Testª",
            "Test",
            "UsedHelper",
        ] {
            assert!(
                !names.contains(&live),
                "{package}: {live} reported dead: {json}"
            );
        }
        for dead in [
            "UnusedHelper",
            "Testfoo",
            "Testé",
            "TestWrong",
            "TestMany",
            "TestReturn",
            "TestGeneric",
            "TestVariadic",
            "TestValue",
            "ExampleArgs",
            "Examplelower",
            "Holder.TestMethod",
            "TestOrdinary",
        ] {
            assert!(
                names.contains(&dead),
                "{package}: {dead} missing from dead: {json}"
            );
        }
    }
}

#[test]
fn go_test_entrypoints_do_not_block_review_hook() {
    let repo = TestRepo::new();
    repo.write("calc.go", "package calc\n");
    repo.init_git();
    repo.commit_all("initial");
    repo.write("calc_test.go", "package calc\nimport . \"testing\"\nfunc TestAdd(t *T) {}\nfunc BenchmarkAdd(b *B) {}\nfunc FuzzAdd(f *F) {}\nfunc TestMain(m *M) {}\nfunc Example() {}\n");
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    repo.write(
        "calc_test.go",
        "package calc\nimport \"testing\"\nfunc TestAdd(t *testing.T) {}\nfunc UnusedHelper() {}\n",
    );
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("UnusedHelper"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("TestAdd"));
}

/// Rust の cdylib が `#[unsafe(no_mangle)]` で外へ出す関数は、`--include-wip-dead` でも、ABI を変えた
/// ときも hook の dead にしない (Issue #394)。ABI の変更は api.mod に残し、同じ module の属性の無い
/// 未参照の関数は対照として dead のまま。
#[test]
fn rust_extern_exports_do_not_block_review_hook() {
    fn hook(repo: &TestRepo, extra: &[&str]) -> (Option<i32>, serde_json::Value) {
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .args(extra)
            .output()
            .unwrap();
        let value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
        (output.status.code(), value)
    }
    fn dead_names(value: &serde_json::Value) -> Vec<&str> {
        value["dead"]
            .as_array()
            .map(|dead| dead.iter().filter_map(|d| d["n"].as_str()).collect())
            .unwrap_or_default()
    }
    let export = "#[unsafe(no_mangle)]\npub extern \"system\" fn host_export_probe(value: u32) -> u32 {\n    value.saturating_add(7)\n}\n";
    let repo = TestRepo::new();
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"host-export-example\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n",
    );
    repo.create_dir_all("src");
    repo.write("src/lib.rs", "");
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/lib.rs", "mod exports;\n");
    repo.write("src/exports.rs", export);
    repo.git(["add", "--intent-to-add", "src/exports.rs"]);
    let (code, value) = hook(&repo, &["--include-wip-dead"]);
    assert_eq!(code, Some(0), "{value}");
    assert!(dead_names(&value).is_empty(), "{value}");

    repo.write(
        "src/exports.rs",
        format!("{export}pub fn unused_helper() -> u32 {{\n    1\n}}\n"),
    );
    let (code, value) = hook(&repo, &["--include-wip-dead"]);
    assert_eq!(code, Some(1), "{value}");
    assert_eq!(dead_names(&value), ["unused_helper"], "{value}");

    repo.write("src/exports.rs", export);
    repo.commit_all("export");
    repo.write(
        "src/exports.rs",
        "#[unsafe(no_mangle)]\npub extern \"system\" fn host_export_probe(value: u32) -> u64 {\n    u64::from(value).saturating_add(7)\n}\n",
    );
    let (code, value) = hook(&repo, &[]);
    assert_eq!(code, Some(1), "{value}");
    assert_eq!(
        value["blocking_categories"],
        serde_json::json!(["api.mod"]),
        "{value}"
    );
    assert!(dead_names(&value).is_empty(), "{value}");
    assert!(
        value["api"]["mod"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["n"] == "host_export_probe"),
        "{value}"
    );
}

#[test]
fn go_test_entrypoints_accept_alias_types_and_testmain_t() {
    for source in [
        "package calc\nimport \"testing\"\nfunc TestMain(t *testing.T) {}\nfunc TestUnnamed(*testing.T) {}\n",
        "package calc\nimport (`testing`)\nfunc TestMain(t *testing.T) {}\n",
        "package calc\nimport \"testing\"\ntype T = testing.T\nfunc TestAlias(t *T) {}\n",
        "package calc\nimport th \"example.com/testhelper\"\nfunc TestAlias(t *th.T) {}\n",
        "package calc\nfunc TestEmpty(t *T) () {}\nfunc TestComment(/* c */ t *T) {}\n",
        "package calc\nfunc TestBody(t *T) { value := }\n",
    ] {
        let repo = TestRepo::new();
        repo.write("calc_test.go", source);
        let json = repo.run_json("dead-code", &[]);
        assert!(
            json["dead_symbols"].as_array().unwrap().is_empty(),
            "{json}"
        );
    }
}

fn check_runtime_callbacks(file: &str, source: &str, callbacks: &[&str], unused: &[&str]) {
    let repo = TestRepo::new();
    repo.write(file, source);
    let report = repo.run_json("dead-code", &[]);
    let dead = report["dead_symbols"].as_array().unwrap();
    let names: Vec<_> = dead
        .iter()
        .map(|s| s["name"].as_str().unwrap().rsplit('.').next().unwrap())
        .collect();
    for name in callbacks {
        assert!(!names.contains(name), "{file}: {name}: {names:?}");
    }
    for name in unused {
        assert!(names.contains(name), "{file}: {name}: {names:?}");
    }
}

#[test]
fn runtime_callbacks_go() {
    check_runtime_callbacks(
        "s.go",
        r##"package demo
type Adapter struct{}
func (a Adapter) ServeHTTP(w http.ResponseWriter, r *http.Request) {}
func (a Adapter) MarshalJSON() ([]byte,error) {return nil,nil}
func (a Adapter) Error() string {return ""}
func (a Adapter) Len() int {return 0}
func (a Adapter) Less(i,j int) bool {return false}
func (a Adapter) Swap(i,j int) {}
func (a Adapter) SpareGo() {}
func (a Adapter) Unused() {}
"##,
        &["ServeHTTP", "MarshalJSON", "Error", "Len", "Less", "Swap"],
        &["SpareGo"],
    );
}

#[test]
fn runtime_callbacks_py() {
    check_runtime_callbacks(
        "s.py",
        r##"import threading, logging, json
from http.server import BaseHTTPRequestHandler
class Worker(threading.Thread):
    def run(self): pass
    def spare_py(self): pass
class Logger(logging.Handler):
    def emit(self,record): pass
class Encoder(json.JSONEncoder):
    def default(self,obj): pass
class Router(BaseHTTPRequestHandler):
    def do_GET(self): pass
@register("topic")
def listener(): pass
"##,
        &["run", "emit", "default", "do_GET", "listener"],
        &["spare_py"],
    );
}

#[test]
fn runtime_callbacks_rb() {
    check_runtime_callbacks(
        "s.rb",
        r##"class Box
  def level=(v); end
  def <=>(other); 0; end
  def [](key); 1; end
  def method_missing(name, *args); end
  def respond_to_missing?(name, all=false); true; end
  def spare_rb; end
  def spare_level=(v); end
end
b = Box.new
b.level = 3
"##,
        &[
            "level=",
            "<=>",
            "[]",
            "method_missing",
            "respond_to_missing?",
        ],
        &["spare_rb", "spare_level="],
    );
}

#[test]
fn runtime_callbacks_php() {
    check_runtime_callbacks(
        "unused.php",
        "<?php class Dormant {public function __construct() {}}",
        &[],
        &["__construct"],
    );
    check_runtime_callbacks(
        "s.php",
        r##"<?php
class Widget implements JsonSerializable {
  public function __construct() {}
  public function __toString(): string {return "";}
  public function __get($prop) {}
  public function __invoke() {}
  public function jsonSerialize(): array {return [];}
  public function sparePhp() {}
}
$widget = new Widget();
"##,
        &[
            "__construct",
            "__toString",
            "__get",
            "__invoke",
            "jsonSerialize",
        ],
        &["sparePhp"],
    );
}

#[test]
fn runtime_callbacks_cs() {
    check_runtime_callbacks(
        "s.cs",
        r##"public class Value : IDisposable {
  public void Dispose() {}
  public void Deconstruct(out int x, out int y) {x=y=0;}
  public void SpareCs() {}
}
public static class Ext {
  public static int Size(this string s) => s.Length;
}
[ApiController]
public class WidgetController : ControllerBase {
  [HttpGet] public void Fetch() {}
  [Fact] public void Verify() {}
  public void ExtraCs() {}
}
"##,
        &[
            "Dispose",
            "Deconstruct",
            "Ext",
            "WidgetController",
            "Fetch",
            "Verify",
        ],
        &["ExtraCs", "SpareCs"],
    );
}

#[test]
fn runtime_callbacks_js() {
    check_runtime_callbacks(
        "s.js",
        r##"export class Thing {
  toJSON() {return {};}
  toString() {return "";}
  spareJs() {}
}
export class Panel extends React.Component {
  componentDidMount() {}
  render() {}
  extraJs() {}
}
export class Element extends HTMLElement {
  connectedCallback() {}
  staleJs() {}
}
"##,
        &[
            "toJSON",
            "toString",
            "componentDidMount",
            "render",
            "connectedCallback",
        ],
        &["spareJs", "extraJs", "staleJs"],
    );
}

#[test]
fn runtime_callbacks_ts() {
    check_runtime_callbacks(
        "s.ts",
        r##"export class Payload {
  toJSON(): string {return "";}
  toString(): string {return "";}
  spareTs(): void {}
}
"##,
        &["toJSON", "toString"],
        &["spareTs"],
    );
}

#[test]
fn runtime_callbacks_java() {
    check_runtime_callbacks(
        "Demo.java",
        r##"@RestController
public class Demo implements Runnable {
  public void run() {}
  public String toString() {return "";}
  @GetMapping("/") public String index() {return "";}
  @SuppressWarnings("unused") public void spareJava() {}
}
"##,
        &["Demo", "run", "toString", "index"],
        &["spareJava"],
    );
}

#[test]
fn runtime_callbacks_kt() {
    check_runtime_callbacks(
        "s.kt",
        r##"class Schedule {
    @Scheduled(fixedRate = 5)
    fun tick() {}
    fun spareKt() {}
}
"##,
        &["tick"],
        &["spareKt"],
    );
}

#[test]
fn runtime_callbacks_cpp() {
    check_runtime_callbacks(
        "s.cpp",
        r##"class Collection : public External {
public:
  int* begin() { return nullptr; }
  int* end() { return nullptr; }
  void check() override {}
  void spareCpp() {}
};
"##,
        &["begin", "end", "check"],
        &["spareCpp"],
    );
}

#[test]
fn runtime_callbacks_zig() {
    check_runtime_callbacks(
        "main.zig",
        r##"const std = @import("std");
pub fn main() void {}
pub const Row = struct {
    pub fn format(self: Row, writer: *std.Io.Writer) std.Io.Writer.Error!void { _ = self; _ = writer; }
    pub fn spareZig() void {}
};
"##,
        &["main", "format"],
        &["spareZig"],
    );
}

#[test]
fn runtime_callbacks_rs() {
    check_runtime_callbacks(
        "lib.rs",
        r##"#[wasm_bindgen]
pub fn register() {}
#[inline]
pub fn spare_rs() {}
"##,
        &["register"],
        &["spare_rs"],
    );
}

#[test]
fn runtime_callbacks_swift() {
    check_runtime_callbacks(
        "Point.swift",
        r##"public struct Point: Hashable {
    public func hash(into hasher: inout Hasher) {}
    public func spareSwift() {}
}
@discardableResult public func run() -> Int { 0 }
#if DEBUG
public func debugOnly() {}
#endif
"##,
        &["hash"],
        &["spareSwift"],
    );
}

#[test]
fn runtime_callbacks_controls_and_unverified() {
    check_runtime_callbacks(
        "a.go",
        "package demo\ntype Data struct{}\nfunc (d Data) ServeHTTP(x int) {}\nfunc (d Data) Less(i int) bool {return false}\nfunc Error() string {return \"\"}\n",
        &[],
        &["ServeHTTP", "Less", "Error"],
    );
    check_runtime_callbacks(
        "a.py",
        "class Local:\n    def run(self): pass\n    def emit(self, value): pass\n",
        &[],
        &["run", "emit"],
    );
    check_runtime_callbacks(
        "a.rb",
        "class ArrayLike\n  def <=>(a,b); end\n  def unused=(v); end\nend\nx.unused\n",
        &[],
        &["<=>", "unused="],
    );
    check_runtime_callbacks(
        "a.js",
        "export class Local {render() {} connectedCallback() {}}\n",
        &[],
        &["render", "connectedCallback"],
    );
    let repo = TestRepo::new();
    repo.write(
        "a.py",
        "@custom_entry\ndef registered(): pass\n@staticmethod\ndef plain(): pass\n",
    );
    let value = repo.run_json("dead-code", &[]);
    assert!(
        value["unverified_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "registered"),
        "{value}"
    );
    assert!(
        value["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "plain"),
        "{value}"
    );
}

#[test]
fn runtime_callbacks_ruby_writer_in_another_file() {
    let repo = TestRepo::new();
    repo.write("box.rb", "class Box\n def level=(v); end\nend\n");
    repo.write("box_test.rb", "Box.new.level = 3\n");
    let value = repo.run_json("dead-code", &[]);
    let item = value["test_only_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Box.level=")
        .unwrap();
    assert_eq!(item["reference_evidence"]["references"]["test_total"], 1);
    assert_eq!(
        item["reference_evidence"]["references"]["sites"][0]["file"],
        "box_test.rb"
    );
}

#[test]
fn runtime_callbacks_comment_on_thread_run_does_not_block_hook() {
    let repo = TestRepo::new();
    repo.init_git();
    let source = "import threading\nclass Worker(threading.Thread):\n    def run(self):\n        print('working')\n";
    repo.write("worker.py", source);
    repo.write("main.py", "from worker import Worker\nWorker().start()\n");
    repo.commit_all("baseline");
    repo.write(
        "worker.py",
        source.replace("run(self):", "run(self):  # worker"),
    );
    let hook = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let refs = repo.run_json("refs", &["--name", "run"]);
    assert!(
        refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["kind"] == "def")
    );
    repo.write("worker.py", source.replace("run(self)", "run(self, value)"));
    let review = repo.run_json("review", &["--git"]);
    assert!(
        review["api_changes"]["modified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "Worker.run"),
        "{review}"
    );
}
