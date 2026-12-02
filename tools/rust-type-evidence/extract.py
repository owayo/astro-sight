"""Compare direct Rust method calls recorded by rustc's THIR tree printer."""

import hashlib
import re
from bisect import bisect_left
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path

# Unknown pretty-printer forms provide no evidence. DefId indices are assigned
# per compilation; the crate disambiguator and definition path identify items.
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
ITEM = rf"{IDENT}\[[0-9a-f]+\](?:::(?:{IDENT}|\{{impl#\d+\}}))*"
HEADER = re.compile(rf"DefId\(0:\d+ ~ ({ITEM}::\{{impl#\d+\}}::{IDENT})\):")
FUNCTION = re.compile(
    rf"ty: FnDef\(DefId\((\d+):\d+ ~ ({ITEM})\), "
    r"Binder \{ value: \[([^\]]*)\], bound_vars: \[.*\] \}\)"
)
METHOD = re.compile(rf"(.+)::\{{impl#\d+\}}::({IDENT})")
SPAN = re.compile(r"(.+):([1-9]\d*):([1-9]\d*): ([1-9]\d*):([1-9]\d*) \(#0\)")
PRIMITIVES = {
    "()",
    "bool",
    "char",
    *(f"{p}{s}" for p in "ui" for s in ("8", "16", "32", "64", "128", "size")),
    "f32",
    "f64",
}
LIFETIMES = re.compile(r"(?:'\{erased\}(?:, '\{erased\})*)?")
NOMINAL = re.compile(
    rf"(?:&'\{{erased\}} (?:mut )?)?(?:{IDENT}::)*{IDENT}(?:<'\{{erased\}}(?:, '\{{erased\}})*>)?"
)
OPAQUE = re.compile(
    r"Alias\(No, Alias \{ kind: Opaque \{ def_id: DefId\(\d+:\d+ ~ (.+)::\{opaque#0\}\) \}, "
    r"args: \[([^\]]*)\], \.\. \}\)"
)
MAX_LINE = 4 * 1024 * 1024
MAX_SOURCE = 100 * 1024 * 1024
LOCAL_OWNER = rf"{IDENT}\[[0-9a-f]+\](?:::(?:{IDENT}|\{{(?:impl|closure)#\d+\}}))+"
LOCAL_ID = re.compile(
    rf"LocalVarId\(HirId\(DefId\(0:\d+ ~ ({LOCAL_OWNER})\)\.(\d+)\)\)"
)
LOCAL_HEADER = re.compile(rf"DefId\(0:\d+ ~ ({LOCAL_OWNER})\):")
LOCAL_HEADER_PATH = re.compile(LOCAL_OWNER)
LOCAL_NOMINAL = re.compile(rf"(?:{IDENT}::)+{IDENT}")
COROUTINE = re.compile(rf"Coroutine\(DefId\(0:\d+ ~ ({LOCAL_OWNER})\), \[.+\]\)")
LOCAL_REFERENCE = re.compile(rb"DefId\(0:\d+ ~ ([^()\r\n]+)\)")
FUNCTION_REFERENCE = re.compile(rb"FnDef\(DefId\((\d+):(\d+) ~ ([^()\r\n]+)\)")
CONSTANT_REFERENCE = re.compile(rb"def_id: DefId\((\d+):(\d+) ~ ([^()\r\n]+)\)")
EXPRESSION_KINDS = frozenset(
    b"Adt Array Assign AssignOp Binary Block Borrow Break Call Closure Continue Deref Field "
    b"If Let Literal LogicalOp Loop Match NamedConst NeverToAny Pointer Return Scope StaticRef "
    b"ThreadLocalRef Tuple Unary UpvarRef ValueExpr ValueTypeAscription VarRef Yield ZstLiteral".split()
)
PATTERN_KINDS = frozenset(b"Binding Constant Deref Leaf Variant Wild".split())


class Sources:
    def __init__(self, root, package):
        self.root = root.resolve()
        self.package = package.resolve()
        self.cache = {}

    def location(self, raw):
        span = SPAN.fullmatch(raw)
        if not span:
            return None
        name = span[1]
        if name not in self.cache:
            self.cache[name] = self._load(name)
        source = self.cache[name]
        if not source:
            return None
        file, digest, lines = source
        start_line, start, end_line, end = (int(n) - 1 for n in span.groups()[1:])
        if start_line >= len(lines) or end_line >= len(lines):
            return None
        if start > len(lines[start_line]) or end > len(lines[end_line]):
            return None
        # rustc counts Unicode scalar values after stripping an initial BOM;
        # tree-sitter's columns are byte offsets in the original file.
        first = lines[start_line]
        prefix = 0
        if start_line == 0 and first.startswith("\ufeff"):
            first = first[1:]
            prefix = 3
        token = first[start:end] if start_line == end_line else ""
        return (
            file,
            digest,
            start_line,
            prefix + len(first[:start].encode("utf-8")),
            token,
        )

    def _load(self, name):
        path = Path(name)
        if path.suffix != ".rs" or ".." in path.parts:
            return None
        # Cargo may run rustc at the package root or the workspace root.
        candidates = {
            p.resolve()
            for p in (self.root / path, self.package / path)
            if p.is_relative_to(self.root)
            and p.resolve().is_relative_to(self.root)
            and p.is_file()
        }
        if len(candidates) != 1:
            return None
        path = candidates.pop()
        with path.open("rb") as reader:
            data = reader.read(MAX_SOURCE + 1)
        if len(data) > MAX_SOURCE:
            raise ValueError("Rust source exceeds evidence input limit")
        lines = data.decode("utf-8").replace("\r\n", "\n").split("\n")
        return (
            path.relative_to(self.root).as_posix(),
            hashlib.sha256(data).digest(),
            lines,
        )

    def direct_async_let(self, raw, name):
        span = SPAN.fullmatch(raw)
        line = self.cache[span[1]][2][int(span[2]) - 1]
        start, end = int(span[3]) - 1, int(span[5]) - 1
        return bool(
            re.fullmatch(r"\s*let\s+(?:mut\s+)?", line[:start])
            and line[start:end] == name
            and re.match(r"\s*=\s*async(?:\s+move)?\s*\{", line[end:])
        )

    def direct_method_let(self, raw, key):
        span = SPAN.fullmatch(raw)
        line = self.cache[span[1]][2][int(span[2]) - 1]
        start, end = int(span[3]) - 1, int(span[5]) - 1
        name = key[3]
        if not re.fullmatch(r"\s*let\s+", line[:start]) or line[start:end] != name:
            return None
        call = re.match(rf"\s*=\s*{IDENT}\s*\.\s*({name})\s*\(", line[end:])
        if call:
            column = len(line[: end + call.start(1)].encode("utf-8"))
            return key[0], key[1], column, name


@dataclass
class Call:
    depth: int
    output: str
    owner: str | None = None
    target: str = ""
    literal: bool = False
    hir: bool = False
    args: bool = False
    span: str = ""
    argument_types: list = field(default_factory=list)
    binding_initializer: tuple | None = None

    def consume(self, depth, text):
        relative = depth - self.depth
        if relative == 4:
            if text.startswith("ty: "):
                self.target = text
            elif text == "from_hir_call: true":
                self.hir = True
            elif text == "args: [":
                self.args = True
        elif relative == 12:
            if self.args and text.startswith("ty: "):
                self.argument_types.append(text[4:])
            elif not self.args and text.startswith("span: "):
                self.span = text[6:]
        elif relative == 16 and not self.args and text == "ZstLiteral(user_ty: None)":
            self.literal = True

    def resolution(self, token):
        target = FUNCTION.fullmatch(self.target)
        if (
            not self.hir
            or not self.literal
            or not target
            or not LIFETIMES.fullmatch(target[3])
        ):
            return None
        definition = target[2]
        method = METHOD.fullmatch(definition)
        if not method or token != method[2] or not self.argument_types:
            return None
        if not all(NOMINAL.fullmatch(arg) for arg in self.argument_types):
            return None
        output = self.output
        if target[1] == "0":
            kind = "local_fixed_inherent"
            if output not in PRIMITIVES:
                return None
        else:
            kind = "upstream_inherent"
            if output not in PRIMITIVES and not NOMINAL.fullmatch(output):
                opaque = OPAQUE.fullmatch(output)
                if (
                    not opaque
                    or opaque[1] != definition
                    or not LIFETIMES.fullmatch(opaque[2])
                ):
                    return None
                output = definition + "::{opaque#0}[" + opaque[2] + "]"
        return (
            kind,
            definition,
            self.argument_types[0],
            output,
            tuple(self.argument_types),
        )


def save_call(call, sources, calls, owners, locals_):
    location = sources.location(call.span)
    if not location:
        return
    path, digest, line, column, token = location
    if not re.fullmatch(IDENT, token):
        return
    key = (path, line, column, token)
    # The same physical source can participate in several module instances.
    # A single unresolved or differently resolved occurrence invalidates it.
    value = (digest, call.resolution(token))
    if call.binding_initializer and value[1] and value[1][0] == "upstream_inherent":
        binding, expected_method = call.binding_initializer
        target = FUNCTION_REFERENCE.match(call.target.removeprefix("ty: ").encode())
        if target and key == expected_method:
            identity = int(target[1]), int(target[2])
            if identity in locals_.async_functions:
                locals_.initializers[binding] = key
    if key in calls and calls[key] != value:
        calls[key] = None
    else:
        calls[key] = value
    if key in owners:
        owners[key] = None
    else:
        owners[key] = call.owner


@dataclass
class Snapshot:
    calls: dict
    definitions: dict
    bindings: dict = field(default_factory=dict)
    call_owners: dict = field(default_factory=dict)
    families: dict = field(default_factory=dict)
    graph: dict = field(default_factory=dict)
    signed: set = field(default_factory=set)
    implicit: frozenset | None = None
    async_initializers: dict = field(default_factory=dict)
    library_arguments: dict = field(default_factory=dict)

    def upstream_crates(self):
        return {
            result[1].split("::", 1)[0]
            for value in self.calls.values()
            if value and (result := value[1]) and result[0] == "upstream_inherent"
        }


class Bodies:
    """Hash each original THIR record, including the nested bodies of a caller."""

    def __init__(self):
        self.sections = {}
        self.section = None
        self.owner = None
        self.complete = True
        self.references = {}
        self.required = {}
        self.members = {}
        self.unresolved = set()
        self.previous = b""
        self.indices = {}
        self.names_by_index = {}
        self.function_targets = {}
        self.dispatched = set()

    def hash_record(self, raw):
        if raw.startswith(b"DefId("):
            header = re.fullmatch(rb"DefId\(0:(\d+) ~ ([^\r\n]+)\):", raw.rstrip())
            if not header:
                self.complete = False
                self.section = None
                self.owner = None
                return
            index = int(header[1])
            name = header[2].decode("utf-8")
            if self.names_by_index.setdefault(index, name) != name:
                self.complete = False
            self.indices[name] = index
            self.owner = name
            self.references[name] = set()
            self.required[name] = set()
            self.members[name] = set()
            self.function_targets[name] = set()
            self.previous = b""
            if name in self.sections:
                self.sections[name] = self.section = None
            else:
                self.sections[name] = self.section = hashlib.sha256()
        if self.section is not None:
            self.section.update(raw)
            self.observe_references(raw)

    def observe_references(self, raw):
        owner = self.owner
        line = raw.strip()
        if not line:
            return
        if self.previous in {b"kind:", b"kind: PatKind {"}:
            kind = re.match(rb"[A-Za-z]+", line)
            supported = EXPRESSION_KINDS if self.previous == b"kind:" else PATTERN_KINDS
            if not kind or kind[0] not in supported:
                self.unresolved.add(owner)
        if self.previous == b"Call {" and not line.startswith(b"ty: FnDef(DefId("):
            self.unresolved.add(owner)
        if b"DefId(0:" in line:
            refs = LOCAL_REFERENCE.findall(line)
            if len(refs) != line.count(b"DefId(0:"):
                self.unresolved.add(owner)
            self.references[owner].update(name.decode("utf-8") for name in refs)
        targets = []
        if b"FnDef(" in line:
            targets = FUNCTION_REFERENCE.findall(line)
            if len(targets) != line.count(b"FnDef("):
                self.unresolved.add(owner)
            for crate, index, path in targets:
                name = path.decode("utf-8")
                if crate == b"0":
                    self.function_targets[owner].add((int(index), name))
                if not METHOD.fullmatch(name):
                    self.dispatched.add(name.rpartition("::")[2])
        if self.previous in {b"NamedConst {", b"StaticRef {", b"ThreadLocalRef {"}:
            target = CONSTANT_REFERENCE.fullmatch(line)
            if target:
                targets.append(target.groups())
            else:
                self.unresolved.add(owner)
        for crate, _, path in targets:
            name = path.decode("utf-8")
            if crate == b"0":
                self.required[owner].add(name)
            if not METHOD.fullmatch(name):
                self.members[owner].add(name.rpartition("::")[2])
        self.previous = line

    def graph(self, signatures):
        if not self.complete or signatures is None:
            return {}, set()
        implementations = {}
        children = {}
        for name in self.sections:
            method = METHOD.fullmatch(name)
            if method:
                implementations.setdefault(method[2], set()).add(name)
            parent = name
            while "::" in parent:
                parent = parent.rpartition("::")[0]
                if parent in self.sections:
                    children.setdefault(parent, set()).add(name)
                    break
        result = {}
        signed = {
            name
            for name, index in self.indices.items()
            if isinstance(signatures.get(index), str)
            and re.fullmatch(r"[a-f0-9]{32}", signatures[index])
        }
        called = {
            target
            for targets in self.function_targets.values()
            for _, target in targets
        }
        for name, section in self.sections.items():
            method = METHOD.fullmatch(name)
            if (
                section is None
                or name in self.unresolved
                or not self.required[name] <= self.sections.keys()
                or (name in called and name not in signed)
                or any(
                    self.indices.get(target) != index
                    for index, target in self.function_targets[name]
                )
                or (method and method[2] in self.dispatched and name not in signed)
            ):
                continue
            deps = self.references[name].intersection(self.sections)
            deps.update(children.get(name, ()))
            for member in self.members[name]:
                deps.update(implementations.get(member, ()))
            result[name] = (section.digest(), signatures.get(self.indices[name])), deps
        return result, signed

    def families(self, owners):
        families = {}
        names = sorted(self.sections)
        if not self.complete:
            return families
        for owner in owners:
            if self.sections.get(owner) is None or not LOCAL_HEADER_PATH.fullmatch(
                owner
            ):
                continue
            root = owner.partition("::{closure#")[0]
            digest = self.sections.get(root)
            if digest is None:
                continue
            digest = digest.copy()
            pos = bisect_left(names, root + "::")
            while pos < len(names) and names[pos].startswith(root + "::"):
                child = self.sections[names[pos]]
                if child is None:
                    break
                digest.update(child.digest())
                pos += 1
            else:
                families[owner] = digest.digest()
        return families


@dataclass
class DirectLet:
    """結合の型と、初期値そのものを構成する Scope・Call の列を照合する。"""

    depth: int
    binding: tuple | None = None
    method: tuple | None = None
    ty: str = ""
    kind_depth: int | None = None
    prefix: str = ""

    def initializer(self, depth, text, recent):
        if not self.binding:
            return None
        if depth == self.depth + 4 and text == "initializer: Some(":
            self.kind_depth = depth + 12
            self.prefix = text
        elif self.kind_depth is not None and depth == self.kind_depth:
            self.kind_depth = None
            if len(recent) == 6:
                prefix, expr, ty, scope, span, kind = recent
                if (
                    prefix == (depth - 12, self.prefix)
                    and expr == (depth - 8, "Expr {")
                    and ty == (depth - 4, "ty: " + self.ty)
                    and scope[0] == span[0] == depth - 4
                    and scope[1].startswith("temp_scope_id: ")
                    and SPAN.fullmatch(span[1].removeprefix("span: "))
                    and kind == (depth - 4, "kind:")
                ):
                    if text == "Scope {":
                        self.kind_depth = depth + 16
                        self.prefix = "value:"
                    elif text == "Call {":
                        return self.binding, self.method
        return None


class LocalBindings:
    """Match an identifier span to one binding and its direct variable reads."""

    def __init__(self, sources, names, async_functions, library=False):
        self.library = library
        self.sources = sources
        self.names = names
        self.body = None
        self.owners = {}
        self.records = {}
        self.pending = None
        self.leaf = None
        self.async_functions = async_functions
        self.initializers = {}
        self.let = None
        self.direct_call = None

    def observe(self, depth, text, recent):
        self.direct_call = None
        if self.async_functions:
            if self.let and depth <= self.let.depth:
                self.let = None
            if text == "kind: Let {" and recent and recent[-1] == (depth - 4, "Stmt {"):
                self.let = DirectLet(depth)
            elif self.let:
                self.direct_call = self.let.initializer(depth, text, recent)
        if depth == 0 and text.startswith("DefId("):
            header = LOCAL_HEADER.fullmatch(text)
            self.body = header[1] if header else None
        if self.leaf:
            level, role, key, digest, ty, span, fields = self.leaf
            if depth == level + 4:
                fields.append(text)
                return
            self.leaf = None
            value = None
            if depth == level and text == "}":
                value = self.resolve(role, key, digest, ty, span, fields, level)
            self.records[key] = value if key not in self.records else None
        if self.pending:
            level, key, digest, ty, span, pattern = self.pending
            self.pending = None
            if depth == level and text == ("Binding {" if pattern else "VarRef {"):
                role = "binding" if pattern else "var_ref"
                self.leaf = (depth, role, key, digest, ty, span, [])
            elif pattern or text not in {"Scope {", "Deref {", "Borrow ("}:
                self.records[key] = None
        if text not in {"kind:", "kind: PatKind {"} or len(recent) < 4:
            return
        pattern = text == "kind: PatKind {"
        node, ty = (recent[-3], recent[-2]) if pattern else (recent[-4], recent[-3])
        span = recent[-1]
        if (
            node != (depth - 4, "Pat {" if pattern else "Expr {")
            or ty[0] != depth
            or not ty[1].startswith("ty: ")
            or span[0] != depth
            or not span[1].startswith("span: ")
        ):
            return
        location = self.sources.location(span[1][6:])
        if not location or location[4] not in self.names:
            return
        path, digest, line, col, name = location
        key = (path, line, col, name)
        if self.body is None or self.owners.setdefault(key, self.body) != self.body:
            self.records[key] = None
        self.pending = (depth + 4, key, digest, ty[1][4:], span[1][6:], pattern)

    def resolve(self, role, key, digest, ty, span, fields, level):
        if role == "binding":
            if (
                len(fields) != 7
                or fields[0] != f'name: "{key[3]}"'
                or fields[1]
                not in {"mode: BindingMode(No, Not)", "mode: BindingMode(No, Mut)"}
                or not fields[2].startswith("var: ")
                or fields[3:]
                != [
                    "ty: " + ty,
                    "is_primary: true",
                    "is_shorthand: false",
                    "subpattern: None",
                ]
            ):
                return None
            identity = LOCAL_ID.fullmatch(fields[2].removeprefix("var: "))
        else:
            if len(fields) != 1 or not fields[0].startswith("id: "):
                return None
            identity = LOCAL_ID.fullmatch(fields[0].removeprefix("id: "))
        if not identity:
            return None
        owner, local = identity.groups()
        plain = re.sub(r"^&'\{erased\} (?:mut )?", "", ty)
        if OPAQUE.fullmatch(ty):
            if role != "binding" or not self.let or level != self.let.depth + 16:
                return None
            method = self.sources.direct_method_let(span, key)
            if not method:
                return None
            self.let.binding = key
            self.let.method = method
            self.let.ty = ty
        elif (
            plain not in PRIMITIVES
            and not LOCAL_NOMINAL.fullmatch(plain)
            and not (self.library and re.fullmatch(IDENT, plain))
        ):
            coroutine = COROUTINE.fullmatch(ty)
            if (
                role != "binding"
                or not coroutine
                or not coroutine[1].startswith(owner + "::{closure#")
                or any(
                    marker in ty
                    for marker in ("FnDef(", "FnPtr(", "Closure(", "/#", "Projection")
                )
                or not self.sources.direct_async_let(span, key[3])
            ):
                return None
        return digest, role, owner, local, ty

    def finish(self, families):
        if self.leaf:
            self.records[self.leaf[2]] = None
        if self.pending:
            self.records[self.pending[1]] = None
        declarations = {}
        for key, value in self.records.items():
            if value and value[1] == "binding":
                identity = value[2:4]
                declarations[identity] = key if identity not in declarations else None
        result = {}
        for key, value in self.records.items():
            if value and (decl := declarations.get(value[2:4])):
                source = self.records[decl]
                owner = value[2]
                if (
                    decl[3] == key[3]
                    and source[4] == value[4]
                    and owner in families
                    and self.owners[key].partition("::{closure#")[0]
                    == owner.partition("::{closure#")[0]
                ):
                    result[key] = value, decl, source[0], families[owner]
        return result


def extract(
    dump_path,
    snapshot_root,
    package_dir,
    binding_names=frozenset(),
    *,
    signatures=None,
    implicit_bodies=None,
    async_functions=None,
    library_arguments=None,
):
    sources = Sources(Path(snapshot_root), Path(package_dir))
    calls, definitions, owners = {}, {}, {}
    stack = []
    recent = deque(maxlen=6)
    locals_ = LocalBindings(
        sources, binding_names, async_functions, library_arguments is not None
    )
    bodies = Bodies()
    header = None
    in_body = False
    top = 0
    with Path(dump_path).open("rb") as stream:
        while raw := stream.readline(MAX_LINE + 1):
            if len(raw) > MAX_LINE:
                raise ValueError("unsupported THIR record length")
            bodies.hash_record(raw)
            stripped = raw.lstrip(b" ")
            depth = len(raw) - len(stripped)
            text = stripped.rstrip().decode("utf-8")
            if not text:
                continue
            if binding_names:
                locals_.observe(depth, text, recent)
            while stack and depth <= stack[-1].depth:
                previous = stack.pop()
                if depth == previous.depth and text == "}":
                    save_call(previous, sources, calls, owners, locals_)
            if stack:
                stack[-1].consume(depth, text)
            if depth == 0 and text.startswith("DefId("):
                top += 1
                matched = HEADER.fullmatch(text)
                header = matched[1] if matched else None
                in_body = False
            if header and depth == 0 and text == "body:":
                in_body = True
            elif header and in_body and depth == 8 and text.startswith("span: "):
                location = sources.location(text[6:])
                if location:
                    definitions[header] = location[:4]
                header = None
                in_body = False
            if text == "Call {" and len(recent) >= 5:
                expr, ty, scope, span, kind = tuple(recent)[-5:]
                if (
                    expr == (depth - 8, "Expr {")
                    and ty[0] == depth - 4
                    and ty[1].startswith("ty: ")
                    and scope[1].startswith("temp_scope_id: ")
                    and span[1].startswith("span: ")
                    and kind == (depth - 4, "kind:")
                ):
                    stack.append(
                        Call(
                            depth,
                            ty[1][4:],
                            owner=bodies.owner,
                            binding_initializer=locals_.direct_call,
                        )
                    )
            recent.append((depth, text))
    if not top:
        raise ValueError("unrecognized Rust THIR tree dump")
    names = set(owners.values()) | set(definitions)
    names.update(value[2] for value in locals_.records.values() if value)
    families = bodies.families(names)
    graph, signed = bodies.graph(signatures)
    implicit = None
    if implicit_bodies is not None and implicit_bodies <= bodies.names_by_index.keys():
        implicit = frozenset(bodies.names_by_index[index] for index in implicit_bodies)
    bindings = locals_.finish(families)
    data_arguments = {}
    for index, local, span in library_arguments or ():
        location = sources.location(span)
        if not location:
            continue
        path, _, line, col, name = location
        key = path, line, col, name
        binding = bindings.get(key)
        if binding:
            (_, role, owner, identifier, _), _, _, _ = binding
            if (
                role == "var_ref"
                and bodies.indices.get(owner) == index
                and identifier == local
            ):
                data_arguments[key] = binding
    return Snapshot(
        calls,
        definitions,
        bindings,
        owners,
        families,
        graph,
        signed,
        implicit,
        locals_.initializers,
        data_arguments,
    )


def unchanged_bodies(old, new):
    # 読めない・欠けた・異なる本体は、その本体へたどり着くすべての呼び出し元でも使わない。
    if (
        new.implicit is None
        or old.implicit != new.implicit
        or not new.implicit <= new.signed
    ):
        return set()
    parents = {}
    valid = set()
    changed = set()
    for owner, value in new.graph.items():
        if value != old.graph.get(owner):
            changed.add(owner)
            continue
        valid.add(owner)
        for dependency in value[1]:
            parents.setdefault(dependency, set()).add(owner)
            if dependency not in new.graph:
                changed.add(dependency)
    pending = list(changed)
    while pending:
        owner = pending.pop()
        for parent in parents.get(owner, ()):
            if parent in valid:
                valid.remove(parent)
                pending.append(parent)
    return valid if new.implicit <= valid else set()


def merge_bindings(old, new, *, method_sites=(), strong_scope_verified=True):
    if not strong_scope_verified:
        return []
    bindings = []
    valid = unchanged_bodies(old, new)
    methods = {
        (site["file"], site["line"], site["column"], site["member"])
        for site in method_sites
        if site.get("body_verified") and site["new"]["kind"] == "upstream_inherent"
    }
    for key, value in sorted(new.bindings.items()):
        if value != old.bindings.get(key):
            continue
        (_, role, owner, local, ty), _, _, _ = value
        if OPAQUE.fullmatch(ty):
            method = new.async_initializers.get(key)
            if method not in methods or method != old.async_initializers.get(key):
                continue
        root = owner.partition("::{closure#")[0]
        if root not in valid or root not in new.signed:
            continue
        path, line, column, name = key
        proof = {"role": role, "owner": owner, "local": local, "ty": ty}
        bindings.append(
            {
                "file": path,
                "line": line,
                "column": column,
                "name": name,
                "old": proof,
                "new": proof,
            }
        )
    return bindings


def merge(
    old,
    new,
    *,
    upstream_unchanged=False,
    verified_crates=frozenset(),
    strong_scope_verified=True,
):
    sites = []
    valid = unchanged_bodies(old, new) if strong_scope_verified else set()
    for key, value in sorted(new.calls.items()):
        if not value or not value[1] or value != old.calls.get(key):
            continue
        kind, definition, receiver, output, _ = value[1]
        if kind == "local_fixed_inherent":
            if definition not in new.definitions or new.definitions[
                definition
            ] != old.definitions.get(definition):
                continue
        elif (
            not upstream_unchanged
            or definition.split("::", 1)[0] not in verified_crates
        ):
            continue
        path, line, column, member = key
        proof = {
            "kind": kind,
            "definition": definition,
            "receiver": receiver,
            "output": output,
        }
        sites.append(
            {
                "file": path,
                "line": line,
                "column": column,
                "member": member,
                "old": proof,
                "new": proof,
            }
        )
        caller = new.call_owners.get(key)
        bodies = [caller, definition] if kind == "local_fixed_inherent" else [caller]
        if caller == old.call_owners.get(key) and all(
            body in new.families
            and new.families[body] == old.families.get(body)
            and body.partition("::{closure#")[0] in valid
            and body.partition("::{closure#")[0] in new.signed
            for body in bodies
        ):
            sites[-1]["body_verified"] = True
    return sites
