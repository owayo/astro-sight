"""旧新 CLI の参照検索・シンボル抽出を交互に測定し、出力一致と生データを保存する。"""

import argparse
import csv
import ctypes
import hashlib
import json
import os
import platform
import statistics
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from functools import partial
from pathlib import Path
from tempfile import TemporaryFile


def process_memory_reader(pid):
    """Windows のプロセス終了後にもピーク working set を取得できるハンドルを持つ。"""
    if os.name != "nt":
        return lambda: None
    from ctypes import wintypes

    class Counters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
            (name, ctypes.c_size_t)
            for name in (
                "peak_working_set",
                "working_set",
                "peak_paged",
                "paged",
                "peak_nonpaged",
                "nonpaged",
                "pagefile",
                "peak_pagefile",
            )
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    psapi.GetProcessMemoryInfo.argtypes = [
        wintypes.HANDLE,
        ctypes.POINTER(Counters),
        wintypes.DWORD,
    ]
    handle = kernel.OpenProcess(0x0410, False, pid)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())

    def read_and_close():
        try:
            counters = Counters()
            counters.cb = ctypes.sizeof(counters)
            if not psapi.GetProcessMemoryInfo(
                handle, ctypes.byref(counters), counters.cb
            ):
                raise ctypes.WinError(ctypes.get_last_error())
            return counters.peak_working_set
        finally:
            kernel.CloseHandle(handle)

    return read_and_close


def measured(executable, arguments):
    started = time.perf_counter()
    with subprocess.Popen(
        [str(executable), *map(str, arguments)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    ) as process:
        try:
            read_memory = process_memory_reader(process.pid)
        except BaseException:
            process.kill()
            process.communicate()
            raise
        try:
            stdout, stderr = process.communicate(timeout=120)
            elapsed = (time.perf_counter() - started) * 1000
        except BaseException:
            process.kill()
            process.communicate()
            raise
        finally:
            peak = read_memory()
        if process.returncode:
            raise RuntimeError(
                f"exit {process.returncode}: {stderr.decode(errors='replace')}"
            )
    return stdout, elapsed, peak


def cases(input_root):
    """深さ・出現数だけが異なる入力を保存し、通常入力と負の対照も測る。"""
    result = []

    def add(name, source, symbol):
        file = f"{name}.rs"
        (input_root / file).write_bytes(source.encode())
        result.append(
            (
                name,
                [
                    "refs",
                    "--dir",
                    input_root,
                    "--glob",
                    file,
                    "--name",
                    symbol,
                    "--format",
                    "json",
                ],
            )
        )

    for depth in (500, 1000, 2000):
        add(
            f"deep-{depth}",
            "use crate::target::" + "nested::" * depth + "leaf;\npub fn target() {}\n",
            "target",
        )
    for depth in (250, 500):
        add(f"many-{depth}", "use crate::" + "nested::" * depth + "leaf;\n", "nested")
    add(
        "leaf-control",
        "use crate::" + "nested::" * 2000 + "target;\npub fn target() {}\n",
        "target",
    )
    result.append(
        (
            "absent-control",
            [
                "refs",
                "--dir",
                input_root,
                "--glob",
                "deep-2000.rs",
                "--name",
                "absent",
                "--format",
                "json",
            ],
        )
    )
    add(
        "ordinary",
        "pub fn target() {}\n"
        + "\n".join(
            f"pub fn f{i}() {{ target(); ordinary!(target); }}" for i in range(500)
        )
        + "\n",
        "target",
    )
    fixtures = Path(__file__).resolve().parents[1] / "tests" / "fixtures"
    result.append(
        (
            "mixed-languages",
            [
                "refs",
                "--dir",
                fixtures,
                "--names",
                "main,greet,add",
                "--format",
                "json",
            ],
        )
    )
    return result


def line_context_cases(input_root):
    """同じ参照を一行に詰めた入力と、出現ごとに改行した入力を比較する。"""
    result = []

    def add(name, directory, *options):
        result.append((name, ["refs", "--dir", directory, "--format", "json", *options]))

    for count in (2048, 8192, 32768):
        for layout, separator in (("line", " "), ("lines", "\n")):
            name = f"{layout}-{count}"
            file = f"{name}.js"
            body = separator.join(["consume(value);"] * count)
            (input_root / file).write_bytes(f"function use(value) {{\n{body}\n}}\n".encode())
            add(name, input_root, "--glob", file, "--name", "value")
    largest = "line-32768.js"
    add("absent", input_root, "--glob", largest, "--name", "AbsentName")
    add("batch", input_root, "--glob", largest, "--names", "consume,value")
    root = Path(__file__).resolve().parents[1]
    add("fixtures", root / "tests" / "fixtures", "--names", "main,greet,add")
    add("repo", root / "src", "--name", "new")
    return result


def escape_cases(input_root):
    """書式マクロの名前とエスケープを含むが検索名を含まないファイルが多い入力と、対照を測る。

    Rust の書式マクロの暗黙キャプチャはエスケープで綴れるので、事前フィルタはこの印を持つ
    ファイルを特別に扱う。印だけを外した `plain` を対照にする。
    """
    result = []
    for variant, label in (("escapes", r"\x41\u{42}"), ("plain", "AB")):
        root = input_root / variant
        (root / "src").mkdir(parents=True, exist_ok=True)
        (root / "src" / "target.rs").write_text(
            "pub const TARGET_NAME: u32 = 1;\n", encoding="utf-8"
        )
        for user in range(5):
            (root / "src" / f"user_{user}.rs").write_text(
                "use crate::target::TARGET_NAME;\n"
                f"pub fn use_{user}() -> u32 {{ TARGET_NAME + {user} }}\n",
                encoding="utf-8",
            )
        for noise in range(240):
            helpers = "\n".join(
                f"pub fn helper_{noise}_{index}(input: &[u32]) -> u32 {{\n"
                f"    input.iter().map(|x| if *x > {index} {{ x * 2 }} else {{ x + 1 }}).sum()\n"
                "}"
                for index in range(40)
            )
            (root / "src" / f"noise_{noise}.rs").write_text(
                f"pub fn render_{noise}(value: u32) -> String {{\n"
                f'    let label = "{label}";\n'
                '    format!("{label}: {value}")\n'
                f"}}\n{helpers}\n",
                encoding="utf-8",
            )
        for name, arguments in (
            (f"{variant}-refs", ["--name", "TARGET_NAME"]),
            (f"{variant}-refs-batch", ["--names", "TARGET_NAME,OTHER_NAME"]),
        ):
            result.append(
                (name, ["refs", "--dir", root, *arguments, "--format", "json"])
            )
    return result


def symbol_cases(input_root):
    """型とメソッドが増える入力、型のない対照と実ソースを測る。"""
    result = []
    for count in (1000, 4000, 16000):
        source = "\n".join(
            f"class Box{i} {{\n  method(): number {{ return {i}; }}\n}}"
            for i in range(count)
        )
        path = input_root / f"classes-{count}.ts"
        path.write_text(source + "\n", encoding="utf-8")
        result.append(
            (f"classes-{count}", ["symbols", "--path", path, "--format", "json"])
        )
    path = input_root / "functions.ts"
    path.write_text(
        "\n".join(f"function f{i}(): number {{ return {i}; }}" for i in range(4000)),
        encoding="utf-8",
    )
    result.append(
        ("functions-control", ["symbols", "--path", path, "--format", "json"])
    )
    root = Path(__file__).resolve().parents[1]
    result.append(
        (
            "real-rust",
            ["symbols", "--path", root / "src/engine/cochange.rs", "--format", "json"],
        )
    )
    result.append(
        (
            "mixed-fixtures",
            ["symbols", "--dir", root / "tests/fixtures", "--format", "json"],
        )
    )
    # CLI の永続キャッシュが旧新で共有されると抽出自体を比較できない。
    # session はこの層を通らず、要求の変換時にこの CLI 専用フラグを取り除く。
    for _, arguments in result:
        arguments.append("--no-cache")
    return result


def comment_cases(input_root):
    """宣言の直前にあるコメントの長さと、同じ親に並ぶ宣言の数を変える。"""
    result = []

    def add(name, path):
        args = ["symbols", "--path", path, "--no-cache", "--doc", "--format", "json"]
        result.append((name, args))

    def generate(name, source):
        path = input_root / f"{name}.rs"
        path.write_bytes(source.encode("utf-8"))
        add(name, path)

    definition = "pub fn end() {}\n"
    comment = "/// 説明\n"
    for count in (64, 2048, 8192):
        generate(f"doc-{count}", comment * count + definition)
    generate("detached", definition + comment * 8192 + "use std::fmt;\n")
    functions = [f"pub fn f{i}() {{}}\n" for i in range(4096)]
    generate("short-docs", "".join(comment + f for f in functions))
    generate("no-docs", "".join(functions))
    generate("nested", "mod inner {\n" * 256 + "".join(functions) + "}\n" * 256)
    add("real-rust", Path(__file__).resolve().parents[1] / "src/engine/cochange.rs")
    return result


@contextmanager
def session_measurements(executable):
    """起動をウォームアップへ含め、同じ session 内の要求時間を測る。"""
    with (
        TemporaryFile() as errors,
        subprocess.Popen(
            [str(executable), "session"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=errors,
        ) as process,
    ):
        executor = ThreadPoolExecutor(max_workers=1)

        def run(arguments):
            args = list(map(str, arguments))
            if args[0] == "symbols":
                if "--path" not in args:
                    raise ValueError("session symbols requires --path")
                requests = [
                    {"command": "symbols", "path": args[args.index("--path") + 1]}
                ]
            else:
                directory = args[args.index("--dir") + 1]
                glob = args[args.index("--glob") + 1] if "--glob" in args else None
                names = (
                    args[args.index("--names") + 1].split(",")
                    if "--names" in args
                    else [args[args.index("--name") + 1]]
                )
                requests = [
                    {"command": "refs", "dir": directory, "name": name}
                    for name in names
                ]
                if glob is not None:
                    for request in requests:
                        request["glob"] = glob
            output = []
            started = time.perf_counter()
            for request in requests:
                process.stdin.write(json.dumps(request).encode() + b"\n")
                process.stdin.flush()
                line = executor.submit(process.stdout.readline).result(timeout=120)
                if not line or "error" in json.loads(line):
                    raise RuntimeError(f"session request failed: {line!r}")
                output.append(line)
            elapsed = (time.perf_counter() - started) * 1000
            return b"".join(output), elapsed, process_memory_reader(process.pid)()

        try:
            yield run
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            executor.shutdown(wait=True)


@contextmanager
def measurement_pair(variants, mode):
    with ExitStack() as stack:
        yield {
            variant: (
                partial(measured, executable)
                if mode == "cli"
                else stack.enter_context(session_measurements(executable))
            )
            for variant, executable in variants.items()
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output-directory", type=Path, required=True)
    parser.add_argument("--repeats", type=int, default=9)
    parser.add_argument("--mode", choices=("cli", "session"), default="cli")
    parser.add_argument(
        "--suite",
        choices=("refs", "symbols", "escapes", "lines", "comments"),
        default="refs",
    )
    options = parser.parse_args()
    if options.repeats < 3:
        parser.error("--repeats must be at least 3")
    output = options.output_directory.resolve()
    inputs = output / "inputs"
    inputs.mkdir(parents=True, exist_ok=True)
    variants = {
        "before": options.baseline.resolve(strict=True),
        "after": options.candidate.resolve(strict=True),
    }
    rows, summary = [], []
    suites = {
        "refs": cases,
        "symbols": symbol_cases,
        "comments": comment_cases,
        "escapes": escape_cases,
        "lines": line_context_cases,
    }
    selected = suites[options.suite](inputs)
    if options.mode == "session":
        # ディレクトリの symbols は NDJSON 複数行なので CLI だけで測る。
        selected = [
            (name, args)
            for name, args in selected
            if "--dir" not in args or args[0] != "symbols"
        ]
    for name, arguments in selected:
        with measurement_pair(variants, options.mode) as runs:
            expected, _, _ = runs["before"](arguments)
            actual, _, _ = runs["after"](arguments)
            if expected != actual:
                raise RuntimeError(f"output mismatch: {name}")
            (output / f"{name}.json").write_bytes(expected)
            # ウォームアップ後は実行順を交互に反転する。
            for iteration in range(1, options.repeats + 1):
                order = ("before", "after") if iteration % 2 else ("after", "before")
                for variant in order:
                    actual, elapsed, peak = runs[variant](arguments)
                    if actual != expected:
                        raise RuntimeError(f"unstable output: {name} / {variant}")
                    rows.append(
                        {
                            "case": name,
                            "variant": variant,
                            "iteration": iteration,
                            "ms": elapsed,
                            "peak_working_set_bytes": peak,
                        }
                    )
            stats = {}
            for variant in variants:
                samples = [
                    row
                    for row in rows
                    if row["case"] == name and row["variant"] == variant
                ]
                times = [row["ms"] for row in samples]
                memory = [
                    row["peak_working_set_bytes"]
                    for row in samples
                    if row["peak_working_set_bytes"] is not None
                ]
                stats[variant] = {
                    "median_ms": statistics.median(times),
                    "min_ms": min(times),
                    "max_ms": max(times),
                    "max_working_set_bytes": max(memory) if memory else None,
                }
            improvement = 100 * (
                1 - stats["after"]["median_ms"] / stats["before"]["median_ms"]
            )
            summary.append(dict(case=name, **stats, improvement_percent=improvement))
            print(
                f"{name}: {stats['before']['median_ms']:.2f} -> "
                f"{stats['after']['median_ms']:.2f} ms ({improvement:.1f}%)",
                flush=True,
            )
    with (output / "samples.csv").open("w", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
    report = {
        "repeats": options.repeats,
        "mode": options.mode,
        "suite": options.suite,
        "symbols_result_cache": "disabled"
        if options.suite in ("symbols", "comments")
        else None,
        "os": platform.platform(),
        "processors": os.cpu_count(),
        "python": platform.python_version(),
        "cases": summary,
        "executable_sha256": {
            name: hashlib.sha256(path.read_bytes()).hexdigest()
            for name, path in variants.items()
        },
    }
    (output / "summary.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
