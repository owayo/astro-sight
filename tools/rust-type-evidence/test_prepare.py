"""Exercise compiler evidence preparation with a self-contained Cargo workspace."""

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

PREPARE = Path(__file__).with_name("prepare.py")
TOOLCHAIN = None
CLI = None
DRIVER = None
SOURCE_PATH = "app/src/ui.rs".encode("utf-16-le")
OPAQUE_INPUT = (
    bytes([len(SOURCE_PATH)]) + SOURCE_PATH + b"\xff\0brunch\0" + bytes(1024 * 1024)
)


def invoke(root, *args, check=True, env=None):
    return subprocess.run(
        args,
        cwd=root,
        check=check,
        text=True,
        encoding="utf-8",
        capture_output=True,
        stdin=subprocess.DEVNULL,
        env=env,
    )


def write(root, path, body):
    destination = root / path
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(body.encode("utf-8"))


def fixture(root, *, async_cases=False):
    write(root, ".gitignore", "/target/\n/cache/\n/.cargo/config.toml\n")
    write(
        root,
        "Cargo.toml",
        '[workspace]\nmembers=["app","worker","generator"]\nresolver="2"\n',
    )
    write(
        root,
        "app/Cargo.toml",
        '[package]\nname="app"\nversion="0.1.0"\nedition="2024"\n'
        '[dependencies]\nworker={path="../worker"}\ngenerator={path="../generator"}\n',
    )
    write(
        root,
        "generator/Cargo.toml",
        '[package]\nname="generator"\nversion="0.1.0"\nedition="2024"\n[lib]\nproc-macro=true\n',
    )
    write(
        root,
        "generator/src/lib.rs",
        """use proc_macro::TokenStream;
#[proc_macro]
pub fn define(_: TokenStream) -> TokenStream {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let data = std::fs::read(root.join("cache/data.bin")).unwrap();
    let units: Vec<_> = data[1..=data[0] as usize].chunks_exact(2)
        .map(|v| u16::from_le_bytes([v[0], v[1]])).collect();
    let text = std::fs::read_to_string(root.join(String::from_utf16(&units).unwrap())).unwrap();
    let changed = text.contains("u32");
    let align = if changed && data.ends_with(b"align") { 16 } else { 1 };
    let field = if changed && data.ends_with(b"field") { "u64" } else { "u8" };
    let on_drop = if changed && data.ends_with(b"drop") { 2 } else { 1 };
    format!("pub const ANSWER: u8 = {}; pub const ON_DROP: u8 = {on_drop}; #[repr(C,align({align}))] pub struct Layout(pub {field});",
            u8::from(changed)).parse().unwrap()
}
""",
    )
    write(
        root,
        "app/src/indirect.rs",
        """generator::define!();
const NEXT: u8 = ANSWER;
static CURRENT: u8 = NEXT;
pub fn read() -> u8 { CURRENT }
pub fn drop_value() -> u8 { ON_DROP }
""",
    )
    write(
        root,
        "worker/Cargo.toml",
        '[package]\nname="worker"\nversion="0.1.0"\nedition="2024"\n',
    )
    write(
        root,
        "worker/src/lib.rs",
        """pub struct Worker;
pub struct Output;
pub struct Sample { pub value: u8 }
impl Sample { pub fn total(&self) -> u8 { self.value } }
impl Worker { pub async fn run(&self) -> Output { Output } }
pub trait Extension<P> { fn run(self) -> impl Copy; }
pub trait Size<P> { type Out: Copy; fn measure(self) -> Self::Out; }
impl<F: Fn(u8)> Size<(u8,)> for F {
    type Out=u8; fn measure(self) -> u8 { 1 }
}
impl<F: Fn(u8,u32)> Size<(u8,u32)> for F {
    type Out=u16; fn measure(self) -> u16 { 2 }
}
#[macro_export]
macro_rules! attach {
    ($owner:ty) => {
        pub(super) struct Marker;
        impl $crate::Extension<Marker> for &$owner {
            fn run(self) -> impl Copy {
                use $crate::Size as _;
                crate::ui::run.measure()
            }
        }
    }
}
""",
    )
    write(
        root,
        "app/src/ui.rs",
        "pub struct Seed;\nimpl Seed { fn run(&self) {} }\npub fn run(_:u8) {}\n",
    )
    write(
        root,
        "app/src/main.rs",
        """mod ui;
mod calls;
mod controls;
mod indirect;
const FIXTURE: &[u8] = include_bytes!("../../cache/data.bin");
fn main() { ui::run(1); calls::visit(); assert!(!FIXTURE.is_empty()); }
""",
    )
    write(
        root,
        "app/src/calls.rs",
        """use worker::{Worker, Extension as _};
enum Action { Open }
impl Action { fn run(self) { let _guard = Guard; } }
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) { std::hint::black_box(crate::indirect::drop_value()); }
}
mod extension { use super::Action; worker::attach!(Action); }
fn make() -> Worker { Worker }
pub fn visit() {
    let first = make();
    let _ = first.run();
    let second = make();
    let _ = second.run();
    Action::Open.run();
}
fn extension_case() {
    let borrowed = &Action::Open;
    let _ = borrowed.run();
}
fn indirect_case() -> u8 {
    let indirect = make();
    let _ = indirect.run();
    crate::indirect::read()
}
fn layout_case(observed: Option<&worker::Sample>) -> (usize, usize) {
    let layout = make();
    let _ = layout.run();
    match observed {
        Some(run) => {
            let _ = run.value * 2;
        }
        None => ()
    }
    (std::mem::size_of::<crate::indirect::Layout>(),
     std::mem::align_of::<crate::indirect::Layout>())
}
fn local_sites(sample: Option<&worker::Sample>) {
    match sample {
        Some(run) => {
            let _ = run.value + 1;
            let _ = run.total();
            assert_eq!(run.value, 1);
            std::hint::black_box(run);
        }
        None => ()
    }
}
#[cfg(test)]
mod tests { use super::*; }
""",
    )
    write(
        root,
        "app/src/controls.rs",
        """
fn function_value() {
    let run = crate::ui::run;
    std::hint::black_box(run);
}
fn pointer_value() {
    let run: fn() = crate::calls::visit;
    run();
}
fn generic_value<T>(run: T) {
    std::hint::black_box(run);
}
fn closure_value() {
    let run = || ();
    run();
}
""",
    )
    if async_cases:
        with (root / "worker/src/lib.rs").open(
            "a", encoding="utf-8", newline="\n"
        ) as worker:
            worker.write("pub mod plain;\n")
        write(
            root,
            "worker/src/plain.rs",
            """pub struct Plain;
macro_rules! define {
    ($name:ident) => { impl Plain { pub fn $name(&self) -> impl Copy { 1u8 } } }
}
define!(run);
""",
        )
        write(
            root,
            "app/src/controls.rs",
            """use worker::{Worker, plain::Plain};
fn direct() {
    let worker = Worker;
    let run = worker.run();
    drop(run);
}
fn ordinary() {
    let plain = Plain;
    let run = plain.run();
    drop(run);
}
fn alias() {
    let worker = Worker;
    let saved = worker.run();
    let run = saved;
    drop(run);
}
fn wrapped() {
    let worker = Worker;
    let run = std::convert::identity(worker.run());
    drop(run);
}
macro_rules! pass { ($x:expr) => { $x } }
fn expanded() {
    let worker = Worker;
    let run = pass!(worker.run());
    drop(run);
}
#[cfg(test)]
mod tests { use super::*; }
""",
        )
    (root / "cache").mkdir()
    (root / "cache/data.bin").write_bytes(OPAQUE_INPUT)
    invoke(root, "git", "init", "-q")
    invoke(root, "git", "config", "core.autocrlf", "false")
    invoke(root, "rustup", "run", TOOLCHAIN, "cargo", "generate-lockfile", "--offline")
    invoke(root, "git", "add", ".")
    invoke(
        root,
        "git",
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.org",
        "commit",
        "-qm",
        "initial",
    )
    for name, old, new in (
        ("ui.rs", "pub fn run(_:u8)", "pub fn run(_:u8,_:u32)"),
        ("main.rs", "ui::run(1)", "ui::run(1,0)"),
    ):
        path = root / "app" / "src" / name
        write(root, path, path.read_text(encoding="utf-8").replace(old, new))


class PrepareEvidence(unittest.TestCase):
    def test_compiler_driver_passes_cargo_response_arguments_once(self):
        if not DRIVER:
            self.skipTest("requires --compiler-driver")
        with tempfile.TemporaryDirectory(prefix="rust-evidence-args-") as tmp:
            work = Path(tmp).resolve()
            rustc = invoke(
                work, "rustup", "which", "--toolchain", TOOLCHAIN, "rustc"
            ).stdout.strip()
            command = ["rustup", "run", TOOLCHAIN, DRIVER, rustc]
            env = dict(os.environ, RUSTC_BOOTSTRAP="sample")
            common = [
                "--edition=2024",
                "--crate-name",
                "sample",
                "--crate-type=lib",
                "--emit=metadata",
            ]
            for label, source in [
                ("direct", "sample.rs"),
                ("response", "@sample source.rs"),
            ]:
                output = work / (label + ".thir")
                proof = work / (label + ".proof")
                write(work, source, "pub fn recorded() -> u8 { 1 }\n")
                args = [
                    *common,
                    source,
                    "-Zunpretty=thir-tree",
                    "-o",
                    str(output),
                    "--astro-sight-proof=" + str(proof),
                ]
                if label == "response":
                    # Cargo の応答ファイルは UTF-8 で1行1引数。行頭の @ も引数の一部になる。
                    response = work / "selected args"
                    response.write_bytes(("\n".join(args) + "\n").encode())
                    args = ["@" + str(response)]
                result = invoke(work, *command, *args, env=env, check=False)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("::recorded):", output.read_text(encoding="utf-8"))
                self.assertEqual(
                    proof.read_bytes().splitlines()[0], b"ASTRO_RUST_SEMANTICS_V2"
                )

            output = work / "ordinary.rmeta"
            response = work / "ordinary args"
            response.write_bytes(
                (
                    "\n".join([*common, "@sample source.rs", "-o", str(output)]) + "\n"
                ).encode()
            )
            invoke(work, *command, "@" + str(response), env=env)
            self.assertGreater(output.stat().st_size, 0)

    def test_library_response_preserves_metadata_and_data_argument(self):
        if not DRIVER:
            self.skipTest("requires --compiler-driver")
        with tempfile.TemporaryDirectory(prefix="rust-library-response-") as tmp:
            work = Path(tmp).resolve()
            source = "@field reader.rs"
            write(
                work,
                source,
                "pub struct Data { field: u8 }\n"
                "fn read(v: &Data) -> u8 { v.field }\n"
                "pub fn caller(run: &Data) -> u8 { read(run) }\n",
            )
            thir, proof = work / "output.thir", work / "library.proof"
            metadata = work / "sample.rmeta"
            args = [
                "--edition=2024",
                "--crate-name=sample",
                "--crate-type=lib",
                "--emit=metadata=" + str(metadata),
                source,
                "-Zunpretty=thir-tree",
                "-o",
                str(thir),
                "--astro-sight-proof=" + str(proof),
                "--astro-sight-library",
            ]
            response = work / "selected args"
            response.write_text("\n".join(args) + "\n", encoding="utf-8")
            rustc = invoke(
                work, "rustup", "which", "--toolchain", TOOLCHAIN, "rustc"
            ).stdout.strip()
            invoke(
                work,
                "rustup",
                "run",
                TOOLCHAIN,
                DRIVER,
                rustc,
                "@" + str(response),
                env=dict(os.environ, RUSTC_BOOTSTRAP="sample"),
            )
            self.assertGreater(metadata.stat().st_size, 0)
            self.assertIn("::caller):", thir.read_text(encoding="utf-8"))
            rows = proof.read_bytes().splitlines()
            self.assertEqual(sum(row.startswith(b"L\t") for row in rows), 1)
            self.assertEqual(sum(row.startswith(b"P\t") for row in rows), 1)

    def test_explicit_library_certifies_only_plain_field_reader_arguments(self):
        if not DRIVER:
            self.skipTest("requires the compiler driver")
        with tempfile.TemporaryDirectory(prefix="rust-library-evidence-") as tmp:
            work = Path(tmp)
            repo = work / "workspace"
            write(
                repo,
                "Cargo.toml",
                '[workspace]\nmembers=["app","model","logging"]\nresolver="3"\n',
            )
            package = '[package]\nname="{}"\nversion="0.1.0"\nedition="2024"\n'
            write(
                repo,
                "app/Cargo.toml",
                package.format("app") + '[dependencies]\nmodel={path="../model"}\n',
            )
            write(
                repo,
                "model/Cargo.toml",
                package.format("model")
                + '[lib]\nname="model_api"\n[dependencies]\nlogging={path="../logging"}\n',
            )
            write(repo, "logging/Cargo.toml", package.format("logging"))
            write(
                repo,
                "logging/src/lib.rs",
                "#[macro_export]\nmacro_rules! info { ($e:expr) => {{ let _ = $e; }}; }\n",
            )
            write(
                repo,
                "app/src/main.rs",
                "mod ui;\nfn main() {\n    ui::run(1);\n    model_api::apply(ui::run);\n}\n",
            )
            write(repo, "app/src/ui.rs", "pub fn run(x:u32) -> u32 { x }\n")
            lib = """pub struct Record { pub number:u32 }
pub fn total(values:&[Record]) -> u32 {
    logging::info!(values.len());
    values.iter().map(|run|
        score(run)
    ).sum()
}
fn score(v:&Record) -> u32 { v.number }
pub fn apply(run:fn(u32)->u32) -> u32 {
    invoke(run)
}
fn invoke(f:fn(u32)->u32) -> u32 { f(1) }
pub struct Wrapper { cb:fn(u32)->u32 }
fn through_wrapper(values:&[Wrapper]) -> u32 {
    values.iter().map(|run|
        execute(run)
    ).sum()
}
fn execute(v:&Wrapper) -> u32 { (v.cb)(1) }
#[cfg(test)]
mod tests { use super::*; }
"""
            write(repo, "model/src/lib.rs", lib)
            invoke(repo, "git", "init", "-q")
            invoke(repo, "git", "config", "core.autocrlf", "false")
            invoke(repo, "git", "add", ".")
            invoke(
                repo,
                "git",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "initial",
            )
            write(repo, "app/src/ui.rs", "pub fn run(x:u32, _:bool) -> u32 { x }\n")
            host = next(
                row[6:]
                for row in invoke(
                    repo, "rustup", "run", TOOLCHAIN, "rustc", "-vV"
                ).stdout.splitlines()
                if row.startswith("host: ")
            )
            out = work / "library.json"
            invoke(
                repo,
                sys.executable,
                "-B",
                PREPARE,
                "--dir",
                repo,
                "--package",
                "model",
                "--lib",
                "--target",
                host,
                "--toolchain",
                TOOLCHAIN,
                "--bootstrap",
                "--compiler-driver",
                DRIVER,
                "--out",
                out,
            )
            proof = json.loads(out.read_bytes())
            self.assertFalse((repo / "Cargo.lock").exists())
            self.assertEqual(proof["scope"]["library"], "model_api")
            self.assertNotIn("binary", proof["scope"])
            hashes = proof["scope"]["library_hashes"]
            self.assertEqual(hashes["old"], hashes["new"])
            self.assertEqual(hashes["old_thir_sha256"], hashes["new_thir_sha256"])
            self.assertEqual(
                [(s["file"], s["line"], s["old"]["role"]) for s in proof["bindings"]],
                [("model/src/lib.rs", 4, "data_argument")],
            )
            if CLI:

                def callers(extra):
                    doc = json.loads(
                        invoke(
                            repo, CLI, "context", "--dir", repo, "--git", *extra
                        ).stdout
                    )
                    if extra:
                        scope = doc["rust_type_evidence"]
                        self.assertEqual(scope["library"], "model_api")
                        self.assertNotIn("binary", scope)
                    else:
                        self.assertNotIn("rust_type_evidence", doc)
                    rows = doc["changes"][0].get("impacted_callers", [])
                    return {(s["path"], s["line"]) for s in rows}

                before = callers([])
                after = callers(["--rust-type-evidence", out])
                self.assertIn(("model/src/lib.rs", 4), before)
                self.assertEqual(after, before - {("model/src/lib.rs", 4)})
                self.assertIn(("model/src/lib.rs", 15), after)
                self.assertIn(("app/src/main.rs", 2), after)
                self.assertIn(("app/src/main.rs", 3), after)

                def rejected(data):
                    malformed = work / "mismatch.json"
                    malformed.write_text(json.dumps(data), encoding="utf8")
                    failed = invoke(
                        repo,
                        CLI,
                        "context",
                        "--dir",
                        repo,
                        "--git",
                        "--rust-type-evidence",
                        malformed,
                        check=False,
                    )
                    self.assertNotEqual(failed.returncode, 0)
                    self.assertEqual(
                        json.loads(failed.stdout)["error"]["code"], "INVALID_REQUEST"
                    )

                for field in ("old", "old_thir_sha256"):
                    broken = json.loads(out.read_bytes())
                    previous = broken["scope"]["library_hashes"][field]
                    broken["scope"]["library_hashes"][field] = "0" * len(previous)
                    rejected(broken)
                for value in ("app", "", None):
                    broken = json.loads(out.read_bytes())
                    broken["scope"]["binary"] = value
                    rejected(broken)
                stripped = json.loads(out.read_bytes())
                del stripped["scope"]["library"]
                del stripped["scope"]["library_hashes"]
                stripped["scope"]["binary"] = "app"
                rejected(stripped)

    def test_opaque_binding_needs_both_native_targets_and_the_strong_method(self):
        from dataclasses import replace

        from extract import Snapshot, merge_bindings

        key = ("module.rs", 1, 8, "run")
        call = ("module.rs", 1, 21, "run")
        caller = "example[abcd]::visit"
        ty = "Alias(No, Alias { kind: Opaque { def_id: DefId(2:4 ~ dep[abcd]::{impl#0}::run::{opaque#0}) }, args: [], .. })"
        snapshot = Snapshot(
            {},
            {},
            bindings={
                key: ((b"source", "binding", caller, "7", ty), key, b"source", b"body")
            },
            graph={caller: ((b"body", "a" * 32), set())},
            signed={caller},
            implicit=frozenset(),
            async_initializers={key: call},
        )
        method = dict(zip(("file", "line", "column", "member"), call))
        method.update(body_verified=True, new={"kind": "upstream_inherent"})
        sites = [method]
        self.assertEqual(len(merge_bindings(snapshot, snapshot, method_sites=sites)), 1)
        missing = replace(snapshot, async_initializers={})
        self.assertFalse(merge_bindings(missing, snapshot, method_sites=sites))
        self.assertFalse(merge_bindings(snapshot, missing, method_sites=sites))
        self.assertFalse(merge_bindings(snapshot, snapshot))
        method["body_verified"] = False
        self.assertFalse(merge_bindings(snapshot, snapshot, method_sites=sites))

    def test_opaque_binding_requires_a_direct_compiler_verified_async_call(self):
        with tempfile.TemporaryDirectory(prefix="rust-evidence-async-") as tmp:
            repo = Path(tmp).resolve() / "project"
            repo.mkdir()
            fixture(repo, async_cases=True)
            out = repo.parent / "evidence.json"
            version = invoke(repo, "rustup", "run", TOOLCHAIN, "rustc", "-vV")
            host = next(
                line[6:]
                for line in version.stdout.splitlines()
                if line.startswith("host: ")
            )
            result = invoke(
                repo,
                sys.executable,
                "-B",
                PREPARE,
                "--dir",
                repo,
                "--package",
                "app",
                "--bin",
                "app",
                "--target",
                host,
                "--out",
                out,
                "--toolchain",
                TOOLCHAIN,
                "--bootstrap",
                "--build-input",
                "cache/data.bin",
                *(["--compiler-driver", DRIVER] if DRIVER else []),
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            proof = json.loads(out.read_bytes())
            file = "app/src/controls.rs"
            bindings = [
                site for site in proof.get("bindings", []) if site["file"] == file
            ]
            if not DRIVER:
                self.assertFalse(bindings)
                return
            (direct,) = bindings
            source = (repo / file).read_text().splitlines()
            direct_line = source.index("    let run = worker.run();")
            self.assertEqual((direct["line"], direct["column"]), (direct_line, 8))
            self.assertEqual(direct["new"]["role"], "binding")
            self.assertEqual(direct["old"], direct["new"])
            self.assertIn("kind: Opaque", direct["new"]["ty"])
            strong = {
                site["line"]
                for site in proof["sites"]
                if site["file"] == file and site.get("body_verified")
            }
            self.assertIn(direct_line, strong)
            self.assertIn(source.index("    let run = plain.run();"), strong)
            if CLI:
                response = invoke(
                    repo,
                    CLI,
                    "context",
                    "--dir",
                    repo,
                    "--git",
                    "--rust-type-evidence",
                    out,
                )
                change = next(
                    c
                    for c in json.loads(response.stdout)["changes"]
                    if c["path"] == "app/src/ui.rs"
                )
                blocked = {
                    site["line"]
                    for site in change["impacted_callers"]
                    if site["path"] == file
                }
                low = {
                    site["line"]
                    for site in change["low_confidence_callers"]
                    if site["path"] == file
                }
                self.assertIn(direct_line, low)
                self.assertNotIn(direct_line, blocked)
                self.assertIn(direct_line + 1, blocked)
                self.assertIn(source.index("    let run = plain.run();"), blocked)
                self.assertIn(
                    source.index("    let run = pass!(worker.run());"), blocked
                )

                self.assertIn(
                    source.index("    let run = std::convert::identity(worker.run());"),
                    blocked,
                )
                fallback = invoke(repo, CLI, "context", "--dir", repo, "--git")
                change = next(
                    c
                    for c in json.loads(fallback.stdout)["changes"]
                    if c["path"] == "app/src/ui.rs"
                )
                self.assertIn(
                    direct_line,
                    {
                        s["line"]
                        for s in change["impacted_callers"]
                        if s["path"] == file
                    },
                )

    def test_local_binding_requires_one_module_and_exact_identifier_span(self):
        from extract import extract, merge_bindings

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = 'fn keep() { let _s = "あ"; let run = 1u8; }'
            write(root, "shared.rs", source)
            start = source.index("run") + 1

            def body(module, start):
                owner = f"sample[1234]::{module}::keep"
                return f"""DefId(0:10 ~ {owner}):
body:
    Pat {{
        ty: u8
        span: shared.rs:1:{start}: 1:{start + 3} (#0)
        kind: PatKind {{
            Binding {{
                name: "run"
                mode: BindingMode(No, Not)
                var: LocalVarId(HirId(DefId(0:10 ~ {owner}).3))
                ty: u8
                is_primary: true
                is_shorthand: false
                subpattern: None
            }}
        }}
    }}
"""

            def read(text, implicit_bodies=frozenset()):
                write(root, "tree.txt", text)
                return extract(
                    root / "tree.txt",
                    root,
                    root,
                    {"run"},
                    signatures={10: "a" * 32},
                    implicit_bodies=implicit_bodies,
                )

            record = body("first", start)
            old = read(record)
            (site,) = merge_bindings(old, old)
            self.assertEqual(site["column"], len(source[: start - 1].encode()))
            for unknown in (None, {99}):
                incomplete = read(record, unknown)
                self.assertEqual(merge_bindings(incomplete, incomplete), [])
            for other in (
                record + body("second", start),
                record * 2,
                body("first", start - 1),
                record.replace("(#0)", "(#1)"),
                record.replace('name: "run"', 'name: "other"'),
            ):
                self.assertEqual(merge_bindings(old, read(other)), [])

    def test_body_family_compares_nested_records_and_refuses_duplicates(self):
        from extract import Bodies

        owner = "sample[acdc]::outer"
        nested = owner + "::{closure#0}"

        def fingerprints(children):
            records = Bodies()
            for index, (definition, content) in enumerate(
                [(owner, b"outer\n"), *children], start=7
            ):
                records.hash_record(f"DefId(0:{index} ~ {definition}):\n".encode())
                records.hash_record(content)
            return records.families({owner, nested})

        stable = fingerprints([(nested, b"captured\n")])
        self.assertEqual(stable[owner], stable[nested])
        self.assertNotEqual(stable[owner], fingerprints([])[owner])
        self.assertNotEqual(
            stable[owner], fingerprints([(nested, b"changed\n")])[owner]
        )
        self.assertFalse(fingerprints([(nested, b"captured\n")] * 2))

    def test_changed_and_missing_function_signatures_reach_their_callers(self):
        from dataclasses import replace

        from extract import Bodies, Snapshot, unchanged_bodies

        head = "sample[acdc]"
        start, helper, fixed = [
            f"{head}::{name}" for name in ("start", "helper", "fixed")
        ]
        bodies = Bodies()
        bodies.hash_record(f"DefId(0:1 ~ {start}):\n".encode())
        bodies.hash_record(
            f"ty: FnDef(DefId(0:2 ~ {helper}), Binder {{ value: [], bound_vars: [] }})\n".encode()
        )
        bodies.hash_record(f"DefId(0:2 ~ {helper}):\n".encode())
        bodies.hash_record(b"literal: 1\n")
        bodies.hash_record(f"DefId(0:3 ~ {fixed}):\n".encode())
        bodies.hash_record(b"literal: 2\n")

        def snapshot(signatures):
            graph, signed = bodies.graph(signatures)
            return Snapshot({}, {}, graph=graph, signed=signed, implicit=frozenset())

        hashes = {1: "a" * 32, 2: "b" * 32, 3: "c" * 32}
        old = snapshot(hashes)
        self.assertEqual(unchanged_bodies(old, old), {start, helper, fixed})
        self.assertEqual(
            unchanged_bodies(old, snapshot({**hashes, 2: "d" * 32})), {fixed}
        )
        missing = snapshot({1: hashes[1], 3: hashes[3]})
        self.assertEqual(unchanged_bodies(missing, missing), {fixed})
        self.assertFalse(unchanged_bodies(old, snapshot(None)))
        implicit = frozenset({start})
        guarded = replace(old, implicit=implicit)
        self.assertEqual(unchanged_bodies(guarded, guarded), {start, helper, fixed})
        changed_helper = snapshot({**hashes, 2: "d" * 32})
        self.assertFalse(
            unchanged_bodies(guarded, replace(changed_helper, implicit=implicit))
        )
        self.assertFalse(unchanged_bodies(guarded, old))
        self.assertFalse(unchanged_bodies(old, guarded))

    def test_selected_feature_cannot_load_an_external_path_dependency(self):
        with tempfile.TemporaryDirectory(prefix="rust-evidence-feature-") as tmp:
            work = Path(tmp).resolve()
            repo = work / "project"
            repo.mkdir()
            fixture(repo)
            external = work / "external"
            write(
                external,
                "Cargo.toml",
                '[package]\nname="external"\nversion="0.1.0"\nedition="2024"\n',
            )
            write(external, "src/lib.rs", "pub struct External;\n")
            with (repo / "app/Cargo.toml").open(
                "a", encoding="utf-8", newline="\n"
            ) as manifest:
                manifest.write(
                    "external={optional=true,path="
                    + json.dumps(external.as_posix())
                    + '}\n[features]\nextra=["dep:external"]\n'
                )
            invoke(
                repo,
                "rustup",
                "run",
                TOOLCHAIN,
                "cargo",
                "generate-lockfile",
                "--offline",
            )
            invoke(repo, "git", "add", ".")
            invoke(
                repo,
                "git",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.org",
                "commit",
                "-qm",
                "optional external dependency",
            )
            details = invoke(
                repo, "rustup", "run", TOOLCHAIN, "rustc", "-vV"
            ).stdout.splitlines()
            host = next(
                line.removeprefix("host: ")
                for line in details
                if line.startswith("host: ")
            )
            out = work / "evidence.json"
            result = invoke(
                repo,
                sys.executable,
                "-B",
                PREPARE,
                "--dir",
                repo,
                "--package",
                "app",
                "--bin",
                "app",
                "--target",
                host,
                "--toolchain",
                TOOLCHAIN,
                "--bootstrap",
                "--build-input",
                "cache/data.bin",
                "--features",
                "extra",
                "--out",
                out,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("outside the workspace snapshot", result.stderr)
            self.assertFalse(out.exists())

    def test_compiler_resolution_and_snapshot_validation(self):
        with tempfile.TemporaryDirectory(prefix="rust-evidence-test-") as tmp:
            work = Path(tmp).resolve()
            repo = work / "project"
            repo.mkdir()
            fixture(repo)
            out = work / "evidence.json"
            out.write_bytes(b"original")
            details = invoke(
                repo, "rustup", "run", TOOLCHAIN, "rustc", "-vV"
            ).stdout.splitlines()
            host = next(
                line.removeprefix("host: ")
                for line in details
                if line.startswith("host: ")
            )

            def prepare(*extra, driver=DRIVER):
                return invoke(
                    repo,
                    sys.executable,
                    "-B",
                    PREPARE,
                    "--dir",
                    repo,
                    "--package",
                    "app",
                    "--bin",
                    "app",
                    "--target",
                    host,
                    "--out",
                    out,
                    "--toolchain",
                    TOOLCHAIN,
                    "--bootstrap",
                    *(["--compiler-driver", driver] if driver else []),
                    *extra,
                    check=False,
                )

            # Missing build input and a conflicting ignored Cargo configuration
            # must preserve the previous output, including when rustc exits mid-run.
            failed = prepare()
            self.assertNotEqual(failed.returncode, 0)
            self.assertEqual(out.read_bytes(), b"original")
            write(
                repo,
                ".cargo/config.toml",
                '[build]\nrustflags=["--cfg","feature=\\"custom\\""]\n',
            )
            failed = prepare("--build-input", "cache/data.bin")
            self.assertNotEqual(failed.returncode, 0)
            self.assertIn("Cargo configuration differs", failed.stderr)
            self.assertEqual(out.read_bytes(), b"original")

            inputs = (
                "--build-input",
                "cache/data.bin",
                "--build-input",
                ".cargo/config.toml",
            )

            def weak_export(data):
                self.assertFalse(data.get("bindings"))
                self.assertFalse(
                    any(site.get("body_verified") for site in data["sites"])
                )

            result = prepare(*inputs, driver=None)
            self.assertEqual(result.returncode, 0, result.stderr)
            without_driver = json.loads(out.read_bytes())
            weak_export(without_driver)
            proof = without_driver
            if DRIVER:
                result = prepare(*inputs)
                self.assertEqual(result.returncode, 0, result.stderr)
                proof = json.loads(out.read_bytes())
            self.assertEqual(
                proof["base_commit"],
                invoke(repo, "git", "rev-parse", "HEAD").stdout.strip(),
            )
            self.assertEqual(
                proof["scope"]["build_inputs"]["cache/data.bin"],
                hashlib.sha256(OPAQUE_INPUT).hexdigest(),
            )
            self.assertIn("workspace/config.toml", proof["scope"]["cargo_configs"])
            self.assertEqual(proof["scope"]["target"], host)

            callers = (
                (repo / "app/src/calls.rs").read_text(encoding="utf-8").splitlines()
            )

            def line(fragment, owner=None):
                start = (
                    next(n for n, text in enumerate(callers) if f"fn {owner}(" in text)
                    if owner
                    else 0
                )
                return next(
                    n
                    for n, text in enumerate(callers[start:], start)
                    if fragment in text
                )

            expected = {
                line("first.run()"),
                line("second.run()"),
                line("Action::Open.run()"),
                line("layout.run()"),
            }
            found = {
                s["line"]
                for s in proof["sites"]
                if s["file"] == "app/src/calls.rs" and s["member"] == "run"
            }
            self.assertEqual(found, expected | {line("indirect.run()")})
            self.assertEqual(
                found,
                {
                    s["line"]
                    for s in without_driver["sites"]
                    if s["file"] == "app/src/calls.rs" and s["member"] == "run"
                },
            )
            strong = {
                site["line"]
                for site in proof["sites"]
                if site["file"] == "app/src/calls.rs" and site.get("body_verified")
            }
            self.assertNotIn(line("indirect.run()"), strong)
            bindings = [
                site
                for site in proof.get("bindings", [])
                if site["file"] == "app/src/calls.rs" and site["name"] == "run"
            ]
            roles = {site["line"]: site["new"]["role"] for site in bindings}
            if DRIVER:
                self.assertTrue(expected <= strong, strong)
                self.assertEqual(roles[line("Some(run) =>", "local_sites")], "binding")
                self.assertEqual(roles[line("run.value + 1")], "var_ref")
                self.assertEqual(roles[line("Some(run) =>", "layout_case")], "binding")
                self.assertEqual(roles[line("run.value * 2")], "var_ref")
            for site in bindings:
                self.assertEqual(site["old"], site["new"])
                self.assertEqual(site["old"]["ty"], "&'{erased} worker::Sample")
                self.assertTrue(
                    site["new"]["owner"].endswith(("::local_sites", "::layout_case"))
                )
            self.assertFalse(
                any(
                    site["file"] == "app/src/controls.rs"
                    for site in proof.get("bindings", [])
                )
            )
            if DRIVER:
                original = out.read_bytes()
                data = repo / "cache/data.bin"
                for marker in (b"align", b"field", b"drop"):
                    with self.subTest(compiler_change=marker):
                        data.write_bytes(OPAQUE_INPUT + marker)
                        result = prepare(*inputs)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        altered = json.loads(out.read_bytes())
                        if marker == b"drop":
                            weak_export(altered)
                        (method,) = [
                            s
                            for s in altered["sites"]
                            if s["file"] == "app/src/calls.rs"
                            and s["line"] == line("layout.run()")
                            and s["member"] == "run"
                        ]
                        self.assertFalse(method.get("body_verified"))
                        self.assertFalse(
                            any(
                                s["file"] == "app/src/calls.rs"
                                and s["line"]
                                in (
                                    line("Some(run) =>", "layout_case"),
                                    line("run.value * 2"),
                                )
                                for s in altered.get("bindings", [])
                            )
                        )
                        if CLI:
                            response = invoke(
                                repo,
                                CLI,
                                "context",
                                "--dir",
                                repo,
                                "--git",
                                "--rust-type-evidence",
                                out,
                            )
                            change = next(
                                c
                                for c in json.loads(response.stdout)["changes"]
                                if c["path"] == "app/src/ui.rs"
                            )
                            blocked = {
                                s["line"]
                                for s in change["impacted_callers"]
                                if s["path"] == "app/src/calls.rs"
                            }
                            self.assertIn(line("layout.run()"), blocked)
                            self.assertIn(line("run.value * 2"), blocked)
                data.write_bytes(OPAQUE_INPUT)
                out.write_bytes(original)
            if CLI is not None:

                def context():
                    return invoke(
                        repo,
                        CLI,
                        "context",
                        "--dir",
                        repo,
                        "--git",
                        "--rust-type-evidence",
                        out,
                        check=False,
                    )

                response = context()
                self.assertEqual(response.returncode, 0, response.stderr)
                payload = json.loads(response.stdout)
                self.assertEqual(payload["rust_type_evidence"]["target"], host)
                self.assertEqual(payload["rust_type_evidence"]["binary"], "app")
                self.assertNotIn("library", payload["rust_type_evidence"])
                self.assertNotIn("library_hashes", payload["rust_type_evidence"])
                changed = next(
                    change
                    for change in payload["changes"]
                    if change["path"] == "app/src/ui.rs"
                )

                def rows(bucket):
                    return {
                        site["line"]
                        for site in changed.get(bucket, [])
                        if site["path"] == "app/src/calls.rs"
                    }

                expected_bucket = (
                    "low_confidence_callers" if DRIVER else "impacted_callers"
                )
                self.assertTrue(expected <= rows(expected_bucket), changed)
                main = (
                    (repo / "app/src/main.rs").read_text(encoding="utf-8").splitlines()
                )
                self.assertTrue(
                    any(
                        site["path"] == "app/src/main.rs"
                        and "ui::run(1,0)" in main[site["line"]]
                        for site in changed["impacted_callers"]
                    ),
                    changed,
                )
                self.assertIn(line("borrowed.run()"), rows("impacted_callers"), changed)
                self.assertIn(line("indirect.run()"), rows("impacted_callers"), changed)
                self.assertIn(
                    line("Some(run) =>", "local_sites"), rows(expected_bucket), changed
                )
                self.assertIn(line("run.value + 1"), rows(expected_bucket), changed)
                self.assertIn(line("run.total()"), rows("impacted_callers"), changed)
                self.assertIn(line("assert_eq!(run"), rows("impacted_callers"), changed)
                self.assertIn(
                    line("std::hint::black_box(run)"), rows("impacted_callers"), changed
                )
                initial_proof = out.read_bytes()
                data = repo / "cache/data.bin"
                data.write_bytes(OPAQUE_INPUT + b"\0run\0")
                result = prepare(
                    "--build-input",
                    "cache/data.bin",
                    "--build-input",
                    ".cargo/config.toml",
                )
                self.assertEqual(result.returncode, 0, result.stderr)

                def check_reader_blocks():
                    response = context()
                    self.assertEqual(response.returncode, 0, response.stderr)
                    change = next(
                        c
                        for c in json.loads(response.stdout)["changes"]
                        if c["path"] == "app/src/ui.rs"
                    )
                    blocked = {
                        s["line"]
                        for s in change["impacted_callers"]
                        if s["path"] == "app/src/calls.rs"
                    }
                    self.assertTrue(expected <= blocked, change)
                    self.assertIn(line("Some(run) =>", "local_sites"), blocked, change)

                check_reader_blocks()
                data.write_bytes(OPAQUE_INPUT)
                out.write_bytes(initial_proof)
                write(
                    repo,
                    "cache/reader.rs",
                    'const SOURCE: &str = include_str!("../app/src/ui.rs");\n',
                )
                check_reader_blocks()
                (repo / "cache/reader.rs").unlink()
                write(repo, "cache/data.bin", "changed input")
                self.assertNotEqual(context().returncode, 0)
                (repo / "cache/data.bin").write_bytes(OPAQUE_INPUT)
                write(repo, ".cargo/config.toml", "[build]\nrustflags=[]\n")
                self.assertNotEqual(context().returncode, 0)

            old_blob = invoke(
                repo, "git", "rev-parse", "HEAD:app/src/ui.rs"
            ).stdout.strip()
            new_blob = invoke(
                repo, "git", "hash-object", "-w", "app/src/ui.rs"
            ).stdout.strip()
            self.assertNotEqual(old_blob, new_blob)
            invoke(repo, "git", "replace", old_blob, new_blob)
            rejected = prepare(
                "--build-input", "cache/data.bin", "--build-input", ".cargo/config.toml"
            )
            self.assertNotEqual(rejected.returncode, 0)
            self.assertIn("Git object replacements", rejected.stderr)
            if CLI:
                write(
                    repo,
                    ".cargo/config.toml",
                    '[build]\nrustflags=["--cfg","feature=\\"custom\\""]\n',
                )
                replaced = context()
                self.assertNotEqual(replaced.returncode, 0)
                self.assertIn("Git object replacements", replaced.stdout)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--toolchain", required=True, help="installed rustup toolchain")
    parser.add_argument(
        "--astro-sight", type=Path, help="also test the compiled evidence consumer"
    )
    parser.add_argument(
        "--compiler-driver",
        type=Path,
        help="also test compiler-verified bindings and bodies",
    )
    options = parser.parse_args()
    TOOLCHAIN = options.toolchain
    CLI = options.astro_sight.resolve() if options.astro_sight else None
    DRIVER = options.compiler_driver.resolve() if options.compiler_driver else None
    unittest.main(argv=[sys.argv[0]])
