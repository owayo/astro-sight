"""Prepare Rust method evidence for one explicitly selected Cargo build."""

import argparse
import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path, PureWindowsPath


@dataclass(frozen=True)
class LibraryBuild:
    name: str
    crate_hash: str
    lock_hash: str
    thir_hash: str


class PreparationError(Exception):
    pass


def command(argv, cwd, message, env=None, *, show_errors=False):
    result = subprocess.run(
        argv,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=None if show_errors else subprocess.DEVNULL,
        check=False,
    )
    if result.returncode:
        raise PreparationError(message)
    return result.stdout


def git(root, *args):
    return command(["git", "--no-replace-objects", *args], root, "Git query failed")


def is_link(info):
    return stat.S_ISLNK(info.st_mode) or bool(
        getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    )


def relative_path(raw):
    name = raw.decode("utf-8")
    parts = name.split("/")
    if (
        any(part in ("", ".", "..") or part.lower() == ".git" for part in parts)
        or "\\" in name
        or ":" in name
        or PureWindowsPath(name).drive
        or (
            os.name == "nt"
            and any(
                ":" in part
                or part.endswith((" ", "."))
                or PureWindowsPath(part).is_reserved()
                for part in parts
            )
        )
    ):
        raise PreparationError("unsupported Git path")
    return Path(*parts)


def git_records(data):
    if data and not data.endswith(b"\0"):
        raise PreparationError("incomplete Git file listing")
    return data.split(b"\0")[:-1]


def path_info(root, relative):
    current = root
    for part in relative.parts:
        current = current / part
        try:
            info = current.lstat()
        except (FileNotFoundError, NotADirectoryError):
            return None
        if is_link(info):
            raise PreparationError("symlinks and reparse points are unsupported")
    return info


def copy_regular_file(source, target, info):
    target.parent.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256()
    with source.open("rb") as reader, target.open("xb") as writer:
        if not os.path.samestat(info, os.fstat(reader.fileno())):
            raise PreparationError("worktree changed while opening a file")
        while chunk := reader.read(1024 * 1024):
            digest.update(chunk)
            writer.write(chunk)
        current = os.fstat(reader.fileno())
        if (info.st_size, info.st_mtime_ns) != (current.st_size, current.st_mtime_ns):
            raise PreparationError("worktree changed while copying a file")
    if info.st_mode & stat.S_IXUSR:
        target.chmod(0o755)
    return digest.digest()


def copy_worktree(root, dest):
    paths = git_records(
        git(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z")
    )
    special = set()
    for record in git_records(git(root, "ls-files", "--stage", "-z")):
        meta, name = record.split(b"\t", 1)
        mode, _, stage = meta.split()
        if stage != b"0":
            raise PreparationError("unmerged index entries are unsupported")
        if mode not in (b"100644", b"100755"):
            special.add(name)

    tree_hash = hashlib.sha256()
    files = {}
    for raw in sorted(set(paths)):
        relative = relative_path(raw)
        info = path_info(root, relative)
        if info is None:
            continue
        if raw in special or not stat.S_ISREG(info.st_mode):
            raise PreparationError("only regular worktree files can be copied")
        digest = copy_regular_file(root / relative, dest / relative, info)
        files[relative] = digest
        tree_hash.update(raw + b"\0" + digest)
    return tree_hash.hexdigest(), files


def copy_commit(root, commit, dest):
    tree = git_records(git(root, "ls-tree", "-r", "-z", "--full-tree", commit))
    files = {}
    with subprocess.Popen(
        ["git", "--no-replace-objects", "cat-file", "--batch"],
        cwd=root,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as batch:
        try:
            for record in tree:
                meta, name = record.split(b"\t", 1)
                mode, kind, oid = meta.split()
                if kind != b"blob" or mode not in (b"100644", b"100755"):
                    raise PreparationError(
                        "base contains a symlink or a non-regular file"
                    )
                relative = relative_path(name)
                target = dest / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                batch.stdin.write(oid + b"\n")
                batch.stdin.flush()
                reported, kind, size = batch.stdout.readline().split()
                if reported != oid or kind != b"blob" or not size.isdigit():
                    raise PreparationError("unexpected Git object")
                remaining = int(size)
                digest = hashlib.sha256()
                with target.open("xb") as writer:
                    while remaining:
                        chunk = batch.stdout.read(min(remaining, 1024 * 1024))
                        if not chunk:
                            raise PreparationError("incomplete Git blob")
                        digest.update(chunk)
                        writer.write(chunk)
                        remaining -= len(chunk)
                if batch.stdout.read(1) != b"\n":
                    raise PreparationError("incomplete Git blob")
                if mode == b"100755":
                    target.chmod(0o755)
                files[relative] = digest.digest()
            batch.stdin.close()
            if batch.wait():
                raise PreparationError("reading the base revision failed")
        finally:
            if batch.poll() is None:
                batch.kill()
    return files


def copy_build_inputs(root, before, after, names, output):
    digests = {}
    for name in sorted(set(names)):
        relative = relative_path(name.encode("utf-8"))
        source = root / relative
        if source == output:
            raise PreparationError("a build input cannot also be the evidence output")
        info = path_info(root, relative)
        if info is None or not stat.S_ISREG(info.st_mode):
            raise PreparationError("each build input must be an existing regular file")
        if (before / relative).exists() or (after / relative).exists():
            raise PreparationError(
                "build inputs must be ignored and absent from both snapshots"
            )
        command(
            ["git", "check-ignore", "-q", "--", "./" + name],
            root,
            "build inputs must be explicitly ignored by Git",
        )
        target = before / relative
        digest = copy_regular_file(source, target, info)
        copy_regular_file(target, after / relative, target.stat())
        digests[relative.as_posix()] = digest.hex()
    return digests


def config_flags(flags):
    tokens = flags.split() if isinstance(flags, str) else flags
    if not isinstance(tokens, list) or not all(isinstance(t, str) for t in tokens):
        return False
    it = iter(tokens)
    for token in it:
        if token in ("--cfg", "-C"):
            token += ("=" if token == "--cfg" else "") + next(it, "")
        if not (
            re.fullmatch(r'--cfg=(?:[a-zA-Z_]\w*)(?:="[^"\r\n]*")?', token)
            or re.fullmatch(r"-Ctarget-feature=[+-][\w.-]+(?:,[+-][\w.-]+)*", token)
        ):
            return False
    return True


def config_digest(path):
    if path.resolve() != path or not path.is_file():
        raise PreparationError("Cargo configuration must be a regular file")
    with path.open("rb") as reader:
        data = reader.read(1024 * 1024 + 1)
    if len(data) > 1024 * 1024:
        raise PreparationError("Cargo configuration exceeds the supported 1 MiB limit")
    settings = tomllib.loads(data.decode("utf-8"))
    # These forms have the same meaning after relocating the Cargo workspace.
    # Relative wrappers, source replacements or includes can select other input.
    for table, values in settings.items():
        if not isinstance(values, dict):
            raise PreparationError("unsupported Cargo configuration")
        if table == "env":
            for value in values.values():
                if isinstance(value, str):
                    continue
                if (
                    not isinstance(value, dict)
                    or set(value) - {"value", "force", "relative"}
                    or not isinstance(value.get("value"), str)
                    or value.get("relative", False)
                ):
                    raise PreparationError(
                        "unsupported relative Cargo environment configuration"
                    )
        elif table in {"build", "target"}:
            groups = [values] if table == "build" else values.values()
            for group in groups:
                if (
                    not isinstance(group, dict)
                    or set(group) - {"rustflags"}
                    or not config_flags(group.get("rustflags", []))
                ):
                    raise PreparationError(
                        "unsupported Cargo build flags or target configuration"
                    )
        else:
            raise PreparationError("unsupported Cargo configuration table: " + table)
    return hashlib.sha256(data).hexdigest()


def cargo_configs(root, cargo_home):
    configs = {}
    for scope, directory in (("workspace", root / ".cargo"), ("home", cargo_home)):
        for name in ("config", "config.toml"):
            path = directory / name
            if path.exists() or path.is_symlink():
                configs[scope + "/" + name] = config_digest(path)
    for ancestor in root.parents:
        directory = ancestor / ".cargo"
        if directory == cargo_home:
            continue
        if any(
            (directory / n).exists() or (directory / n).is_symlink()
            for n in ("config", "config.toml")
        ):
            raise PreparationError(
                "an ancestor Cargo configuration cannot be reproduced inside the snapshot"
            )
    return configs


def validate_output(root, output):
    if output.is_symlink() or output.resolve() != output:
        raise PreparationError("output must not pass through a symlink")
    for option in ("--absolute-git-dir", "--git-common-dir"):
        git_dir = Path(
            os.fsdecode(
                git(root, "rev-parse", "--path-format=absolute", option).rstrip(b"\n")
            )
        ).resolve()
        if output.is_relative_to(git_dir):
            raise PreparationError("output cannot be inside Git metadata")
    if output.is_relative_to(root):
        name = output.relative_to(root).as_posix()
        if git(root, "--literal-pathspecs", "ls-files", "-z", "--", name):
            raise PreparationError("output is tracked")
        status = subprocess.run(
            ["git", "check-ignore", "-q", "--", name],
            cwd=root,
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if status.returncode:
            raise PreparationError("output inside the worktree must be ignored")


def toolchain(root, args):
    def which(name):
        data = command(
            ["rustup", "which", "--toolchain", args.toolchain, name],
            root,
            "the selected toolchain must already be installed",
        )
        return os.fsdecode(data.rstrip(b"\r\n"))

    cargo, rustc = which("cargo"), which("rustc")
    version = command([rustc, "-vV"], root, "rustc version query failed").decode(
        "utf-8"
    )
    details = dict(line.split(": ", 1) for line in version.splitlines() if ": " in line)
    commit = details.get("commit-hash", "")
    release = details.get("release", "")
    if not re.fullmatch(r"[0-9a-f]{40}", commit) or not re.fullmatch(
        r"[\w.-]+", release
    ):
        raise PreparationError("unsupported rustc version information")
    if "-nightly" not in release and not args.bootstrap:
        raise PreparationError("the selected compiler requires --bootstrap for THIR")
    return cargo, rustc, f"rustc {release} ({commit})"


def binding_names_in_changed_sources(changed, snapshots):
    from extract import MAX_SOURCE

    names = set()
    for relative in changed:
        if relative.suffix != ".rs":
            continue
        for snapshot in snapshots:
            path = snapshot / relative
            if not path.is_file():
                continue
            with path.open("rb") as source:
                data = source.read(MAX_SOURCE + 1)
            if len(data) > MAX_SOURCE:
                raise PreparationError(
                    "changed Rust source exceeds evidence input limit"
                )
            # Comments between fn and its identifier may be nested.
            if re.search(rb"\bfn\s*/", data):
                names.update(re.findall(rb"[A-Za-z_][A-Za-z_0-9]*", data))
            else:
                names.update(
                    re.findall(rb"\bfn\s+(?:r#)?([A-Za-z_][A-Za-z_0-9]*)", data)
                )
    return {name.decode("ascii") for name in names}


def compile_snapshot(args, snapshot, build, cargo, rustc, features, binding_names):
    from extract import extract

    build.mkdir()
    env = os.environ.copy()
    env.update(
        {
            "RUSTUP_TOOLCHAIN": args.toolchain,
            "RUSTC": rustc,
            "RUSTC_WRAPPER": "",
            "RUSTC_WORKSPACE_WRAPPER": "",
            "CARGO_NET_OFFLINE": "true",
            "CARGO_TARGET_DIR": str(build / "target"),
            "CARGO_BUILD_BUILD_DIR": str(build / "build"),
        }
    )
    env.pop("RUSTC_BOOTSTRAP", None)
    if args.bootstrap and args.binary:
        env["RUSTC_BOOTSTRAP"] = args.binary.replace("-", "_")
    common = ["--offline"]
    if not args.library or (snapshot / "Cargo.lock").exists():
        common.append("--locked")
    meta_args = [cargo, "metadata", *common, "--format-version", "1"]
    metadata = json.loads(
        command(
            [*meta_args, "--no-deps"],
            snapshot,
            "Cargo metadata failed",
            env,
            show_errors=True,
        )
    )
    packages = [
        p
        for p in metadata["packages"]
        if p["name"] == args.package and p["id"] in metadata["workspace_members"]
    ]
    if len(packages) != 1:
        raise PreparationError("expected one workspace package with the selected name")
    package = packages[0]
    package_dir = Path(package["manifest_path"]).resolve().parent
    libraries = {"lib", "rlib", "dylib", "staticlib", "cdylib"}
    bins = [
        t
        for t in package["targets"]
        if (
            bool(libraries.intersection(t["kind"]))
            if args.library
            else t["name"] == args.binary and "bin" in t["kind"]
        )
    ]
    if (
        len(bins) != 1
        or not package_dir.is_relative_to(snapshot)
        or not Path(bins[0]["src_path"]).resolve().is_relative_to(snapshot)
    ):
        raise PreparationError("expected one selected Cargo target inside the snapshot")
    target_name = bins[0]["name"]
    if args.bootstrap:
        env["RUSTC_BOOTSTRAP"] = target_name.replace("-", "_")
    feature_args = ["--features", ",".join(features)] if features else []
    graph = json.loads(
        command(
            [
                *meta_args,
                "--manifest-path",
                package["manifest_path"],
                "--filter-platform",
                args.target,
                *feature_args,
            ],
            snapshot,
            "Cargo feature resolution failed",
            env,
            show_errors=True,
        )
    )
    if any(
        p["source"] is None
        and not Path(p["manifest_path"]).resolve().is_relative_to(snapshot)
        for p in graph["packages"]
    ):
        raise PreparationError(
            "a Cargo path dependency is outside the workspace snapshot"
        )

    dump = build / "thir.txt"
    proof = build / "semantics.txt"
    compiler_options = [
        "-Zunpretty=thir-tree",
        "-Ztrim-diagnostic-paths=no",
        "-o",
        str(dump),
    ]
    if args.compiler_driver:
        env["RUSTC_WORKSPACE_WRAPPER"] = str(args.compiler_driver)
        # The wrapper runs the same rustc libraries as the selected toolchain.
        compiler_bin = Path(rustc).parent
        if os.name == "nt":
            env["PATH"] = os.pathsep.join([str(compiler_bin), env.get("PATH", "")])
        else:
            loader = (
                "DYLD_LIBRARY_PATH" if sys.platform == "darwin" else "LD_LIBRARY_PATH"
            )
            previous = env.get(loader)
            directory = str(compiler_bin.parent / "lib")
            env[loader] = (
                os.pathsep.join([directory, previous]) if previous else directory
            )
        compiler_options.append("--astro-sight-proof=" + str(proof))
        if args.library:
            compiler_options.append("--astro-sight-library")
    options = [
        "--profile",
        "check",
        "--target",
        args.target,
        "-p",
        args.package,
        *(["--lib"] if args.library else ["--bin", args.binary]),
    ]
    if features:
        options.extend(["--features", ",".join(features)])
    events = command(
        [
            cargo,
            "rustc",
            *common,
            *options,
            "--message-format=json-render-diagnostics",
            "--",
            *compiler_options,
        ],
        snapshot,
        "offline Cargo compilation failed for " + snapshot.name,
        env,
        show_errors=True,
    )
    if not dump.is_file() or not dump.stat().st_size:
        raise PreparationError("rustc produced no THIR dump")
    signatures = None
    semantics = None
    implicit_bodies = None
    async_functions = None
    library_id = None
    data_arguments = set() if args.library else None
    if args.compiler_driver:
        digest = hashlib.sha256()
        implicit_bodies = set()
        async_functions = set()
        for line in driver_records(proof, b"ASTRO_RUST_SEMANTICS_V2"):
            if args.library and line.startswith(b"L\t"):
                value = re.fullmatch(rb"L\t([0-9a-f]{16})\n", line)
                if not value or library_id is not None:
                    raise PreparationError("invalid local crate identity")
                library_id = value[1].decode("ascii")
                continue
            if args.library and line.startswith(b"P\t"):
                value = re.fullmatch(rb"P\t(\d+)\t(\d+)\t([^\r\n\t]+)\n", line)
                if not value:
                    raise PreparationError("invalid library argument position")
                data_arguments.add(
                    (int(value[1]), value[2].decode("ascii"), value[3].decode("utf8"))
                )
                continue
            if line.startswith(b"Q\t"):
                target = re.fullmatch(
                    rb"Q\t([1-9][0-9]{0,9})\t(0|[1-9][0-9]{0,9})\n", line
                )
                if not target:
                    raise PreparationError("invalid Rust async function evidence")
                key = (int(target[1]), int(target[2]))
                if key in async_functions:
                    raise PreparationError("duplicate Rust async function evidence")
                async_functions.add(key)
                continue
            digest.update(line)
            if line.startswith(b"I\t"):
                index = re.fullmatch(rb"I\t(0|[1-9][0-9]{0,9})\n", line)
                if not index or int(index[1]) in implicit_bodies:
                    raise PreparationError("invalid Rust destructor evidence")
                implicit_bodies.add(int(index[1]))
        if args.library and library_id is None:
            raise PreparationError("the driver omitted the local crate identity")
        semantics = digest.hexdigest()
        signatures = {}
        for line in driver_records(
            proof.with_name(proof.name + ".signatures"), b"ASTRO_RUST_SIGNATURES_V1"
        ):
            entry = re.fullmatch(rb"F\t(0|[1-9][0-9]{0,9})\t([0-9a-f]{32})\n", line)
            if not entry or int(entry[1]) in signatures:
                raise PreparationError("invalid Rust function signature evidence")
            signatures[int(entry[1])] = entry[2].decode("ascii")
    calls = extract(
        dump,
        snapshot,
        package_dir,
        binding_names,
        signatures=signatures,
        implicit_bodies=implicit_bodies,
        async_functions=async_functions,
        library_arguments=data_arguments,
    )
    hashes = (
        {}
        if args.library
        else dependency_hashes(events, calls.upstream_crates(), rustc, build, env, args)
    )
    library_kinds = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
    bin_only = not any(
        library_kinds.intersection(t["kind"]) for t in package["targets"]
    )
    lib = None
    if args.library:
        lock = snapshot / "Cargo.lock"
        if not lock.is_file() or lock.stat().st_size > 100 * 1024 * 1024:
            raise PreparationError("unsupported resolved Cargo lockfile")
        with lock.open("rb") as reader:
            lock_hash = hashlib.file_digest(reader, "sha256").hexdigest()
        local = f"{target_name.replace('-', '_')}[{library_id[:4]}]"
        selected = b"\n".join(
            line
            for line in events.splitlines()
            if json.loads(line).get("package_id") == package["id"]
        )
        identity = dependency_hashes(selected, {local}, rustc, build, env, args).get(
            local
        )
        if not identity or identity[0] != library_id:
            raise PreparationError(
                "could not verify metadata from the selected library compilation"
            )
        with dump.open("rb") as reader:
            thir_hash = hashlib.file_digest(reader, "sha256").hexdigest()
        lib = LibraryBuild(target_name, identity[1], lock_hash, thir_hash)
    return calls, package_dir.relative_to(snapshot), bin_only, hashes, semantics, lib


def driver_records(path, header):
    # The driver writes the footer only after visiting every local definition.
    records = 0
    with path.open("rb") as reader:
        if reader.readline(64) != header + b"\n":
            raise PreparationError("unsupported Rust semantic evidence")
        while line := reader.readline(1024 * 1024 + 1):
            if not line.endswith(b"\n") or len(line) > 1024 * 1024:
                break
            if line.startswith(b"END\t"):
                if (
                    records
                    and line == f"END\t{records}\n".encode()
                    and not reader.read(1)
                ):
                    return
                break
            records += 1
            yield line
    raise PreparationError("incomplete Rust semantic evidence")


def dependency_hashes(events, crates, rustc, build, env, args):
    # THIR abbreviates StableCrateId to four hex digits. Check the complete ID
    # and crate contents reported by rustc for Cargo's actual target artifacts.
    names = {crate.partition("[")[0] for crate in crates}
    observed = {}
    unreadable = set()
    reader_env = env.copy()
    if args.bootstrap:
        reader_env["RUSTC_BOOTSTRAP"] = "evidence_inspect"
    for line in events.splitlines():
        event = json.loads(line)
        if event["reason"] != "compiler-artifact":
            continue
        target = event["target"]
        name = target["name"].replace("-", "_")
        library_kinds = (
            {"lib", "rlib", "dylib", "staticlib", "cdylib"}
            if args.library
            else {"lib", "rlib", "dylib"}
        )
        if name not in names or not library_kinds.intersection(target["kind"]):
            continue
        files = [Path(path) for path in event["filenames"]]
        paths = [path for path in files if path.suffix == ".rmeta"]
        if not paths:
            paths = [path for path in files if path.suffix == ".rlib"]
        if not paths:
            unreadable.add(name)
        for path in paths:
            if not path.resolve().is_relative_to(build):
                unreadable.add(name)
                continue
            result = subprocess.run(
                [rustc, "--crate-name", "evidence_inspect", "-Zls=root", path],
                cwd=build,
                env=reader_env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                check=False,
            )
            if result.returncode:
                unreadable.add(name)
                continue
            metadata = result.stdout.decode("utf-8")
            identity = re.search(
                r"(?m)^hash ([0-9a-f]{32}) stable_crate_id StableCrateId\((\d+)\)\r?$",
                metadata,
            )
            target_triple = re.search(r"(?m)^triple (\S+)\r?$", metadata)
            crate_name = re.search(r"(?m)^name (\w+)-[0-9a-f]+\r?$", metadata)
            if (
                not identity
                or not target_triple
                or not crate_name
                or crate_name[1] != name
            ):
                unreadable.add(name)
                continue
            if target_triple[1] != args.target:
                continue
            full_id = f"{int(identity[2]):016x}"
            key = f"{name}[{full_id[:4]}]"
            if key in crates:
                observed.setdefault(key, set()).add((full_id, identity[1]))
    return {
        key: identities.pop()
        for key, identities in observed.items()
        if len(identities) == 1 and key.partition("[")[0] not in unreadable
    }


def publish(root, output, data):
    validate_output(root, output)
    output.parent.mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w", encoding="utf-8", newline="\n", dir=output.parent, delete=False
        ) as writer:
            temporary = Path(writer.name)
            json.dump(
                data, writer, ensure_ascii=False, separators=(",", ":"), allow_nan=False
            )
            writer.write("\n")
            writer.flush()
            os.fsync(writer.fileno())
        validate_output(root, output)
        os.replace(temporary, output)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def prepare(args):
    from extract import merge, merge_bindings

    root = args.dir.resolve(strict=True)
    if command(
        ["git", "replace", "--list"], root, "could not check Git object replacements"
    ):
        raise PreparationError(
            "Git object replacements are unsupported for Rust type evidence"
        )
    git_root = os.fsdecode(git(root, "rev-parse", "--show-toplevel").rstrip(b"\r\n"))
    if Path(git_root).resolve() != root:
        raise PreparationError("--dir must select the Git worktree root")
    output = args.out.absolute()
    validate_output(root, output)
    commit = (
        git(root, "rev-parse", "--verify", "--end-of-options", args.base + "^{commit}")
        .strip()
        .decode("ascii")
    )
    if not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", commit):
        raise PreparationError("invalid base commit")
    features = sorted(set(filter(None, re.split(r"[\s,]+", args.features))))
    cargo, rustc, compiler = toolchain(root, args)
    if args.compiler_driver:
        if compiler != "rustc 1.100.0 (0ef1bc386059596dada8fb65b50425aab2ea637a)":
            raise PreparationError("the semantic driver requires rustc 1.100.0")
        args.compiler_driver = args.compiler_driver.resolve(strict=True)
        if not args.compiler_driver.is_file():
            raise PreparationError("--compiler-driver must select a driver executable")
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    if not cargo_home.is_absolute() or cargo_home.resolve() != cargo_home:
        raise PreparationError(
            "CARGO_HOME must be an absolute, non-redirected directory"
        )
    configs = cargo_configs(root, cargo_home)
    if Path(tempfile.gettempdir()).resolve().is_relative_to(root):
        raise PreparationError("temporary build directory must be outside the worktree")
    flag_env = {
        k: v
        for k, v in os.environ.items()
        if k in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"}
        or (k.startswith("CARGO_TARGET_") and k.endswith("_RUSTFLAGS"))
    }
    scope = {
        "compiler": compiler,
        "target": args.target,
        "package": args.package,
        **({} if args.library else {"binary": args.binary}),
        "features": features,
        "profile": "check",
        "source_inputs": "isolated_git_snapshot",
        "default_features": True,
        "toolchain": args.toolchain,
        "bootstrap": args.bootstrap,
        "cargo_configs": configs,
        "rustflags_env_sha256": hashlib.sha256(
            json.dumps(
                flag_env, sort_keys=True, ensure_ascii=True, separators=(",", ":")
            ).encode("ascii")
        ).hexdigest(),
    }
    with tempfile.TemporaryDirectory(prefix="astro-rust-evidence-") as sandbox:
        work = Path(sandbox).resolve()
        before, after = work / "before", work / "after"
        before.mkdir()
        after.mkdir()
        old_files = copy_commit(root, commit, before)
        digest, new_files = copy_worktree(root, after)
        scope["build_inputs"] = copy_build_inputs(
            root, before, after, args.build_input, output
        )
        if any(cargo_configs(side, cargo_home) != configs for side in (before, after)):
            raise PreparationError(
                "Cargo configuration differs across snapshots; supply ignored configs as build inputs"
            )
        changed = {
            p
            for p in old_files.keys() | new_files.keys()
            if old_files.get(p) != new_files.get(p)
        }
        # rustc crate hashes include source locations. Keep the same absolute
        # paths and isolate Cargo artifacts between the two compilations.
        binding_names = binding_names_in_changed_sources(changed, (before, after))
        source, build = work / "source", work / "build"
        before.rename(source)
        old, old_dir, old_bin_only, old_hashes, old_semantics, old_lib = (
            compile_snapshot(args, source, build, cargo, rustc, features, binding_names)
        )
        source.rename(before)
        build.rename(work / "old-build")
        after.rename(source)
        new, new_dir, new_bin_only, new_hashes, new_semantics, new_lib = (
            compile_snapshot(args, source, build, cargo, rustc, features, binding_names)
        )
        upstream_unchanged = (
            old_bin_only
            and new_bin_only
            and old_dir == new_dir
            and all(
                p.is_relative_to(old_dir / "src") and p.suffix == ".rs" for p in changed
            )
        )
        verified = {key for key in new_hashes if old_hashes.get(key) == new_hashes[key]}
        strong = old_semantics is not None and old_semantics == new_semantics
        if args.compiler_driver:
            scope["semantic_driver"] = {"version": 2, "matched": strong}
        if args.library:
            if (
                old_dir != new_dir
                or old_lib.name != new_lib.name
                or old_lib.lock_hash != new_lib.lock_hash
            ):
                raise PreparationError(
                    "library identity or resolved Cargo lockfile changed"
                )
            scope["library"] = new_lib.name
            scope["library_hashes"] = {
                "old": old_lib.crate_hash,
                "new": new_lib.crate_hash,
                "cargo_lock_sha256": new_lib.lock_hash,
                "old_thir_sha256": old_lib.thir_hash,
                "new_thir_sha256": new_lib.thir_hash,
            }
        sites = (
            []
            if args.library
            else merge(
                old,
                new,
                upstream_unchanged=upstream_unchanged,
                verified_crates=verified,
                strong_scope_verified=strong,
            )
        )
        bindings = (
            []
            if args.library
            else merge_bindings(
                old, new, method_sites=sites, strong_scope_verified=strong
            )
        )
        if args.library and strong and old_lib == new_lib:
            for key, value in sorted(new.library_arguments.items()):
                if value != old.library_arguments.get(key):
                    continue
                path, line, column, name = key
                (_, _, owner, local, ty), _, _, _ = value
                resolution = {
                    "role": "data_argument",
                    "owner": owner,
                    "local": local,
                    "ty": ty,
                }
                bindings.append(
                    {
                        "file": path,
                        "line": line,
                        "column": column,
                        "name": name,
                        "old": resolution,
                        "new": resolution,
                    }
                )
    publish(
        root,
        output,
        {
            "schema": 1,
            "base_commit": commit,
            "worktree_sha256": digest,
            "scope": scope,
            "sites": sites,
            "bindings": bindings,
        },
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dir", required=True, type=Path, help="Git and Cargo workspace root"
    )
    parser.add_argument("--base", default="HEAD", help="before revision (default HEAD)")
    parser.add_argument("--package", required=True)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--bin", dest="binary")
    target.add_argument(
        "--lib", dest="library", action="store_true", help="select the package library"
    )
    parser.add_argument("--target", required=True, help="compiler target triple")
    parser.add_argument(
        "--features", default="", help="additional Cargo features separated by commas"
    )
    parser.add_argument(
        "--build-input",
        action="append",
        default=[],
        metavar="RELATIVE_FILE",
        help="copy one ignored build input into both snapshots (repeatable)",
    )
    parser.add_argument(
        "--toolchain", required=True, help="already installed rustup toolchain"
    )
    parser.add_argument(
        "--compiler-driver",
        type=Path,
        metavar="PATH",
        help="use the bundled semantic driver built for rustc 1.100.0",
    )
    parser.add_argument(
        "--bootstrap",
        action="store_true",
        help="allow unstable flags only for the selected binary crate",
    )
    parser.add_argument(
        "--out", required=True, type=Path, help="external or Git-ignored JSON file"
    )
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]*", args.target):
        parser.error("--target must be a target triple")
    if args.library and not args.compiler_driver:
        parser.error("--lib requires --compiler-driver")
    if args.binary is not None and not re.fullmatch(
        r"[A-Za-z_][A-Za-z0-9_-]*", args.binary
    ):
        parser.error("--bin must be a Cargo binary crate name")
    try:
        prepare(args)
    except PreparationError as error:
        parser.exit(1, f"evidence preparation failed: {error}\n")
    except (OSError, ValueError, KeyError, ImportError, subprocess.SubprocessError):
        parser.exit(
            1, "evidence preparation failed while reading inputs or running tools\n"
        )


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    main()
