//! `symbols` の一覧に出す、コンストラクター・デストラクター・演算子・添字・名前空間など (Issue #897)。

use super::support::*;

/// 1 ファイルの `symbols` の、名前・種別・所属・行 (0 始まり)。
fn listed(repo: &TestRepo, path: &str) -> Vec<(String, String, String, u64)> {
    let output = cargo_bin()
        .args(["symbols", "--no-cache", "--path"])
        .arg(repo.path(path))
        .output()
        .unwrap();
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let text = |value: &serde_json::Value| value.as_str().unwrap_or("").to_owned();
    document["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| {
            (
                text(&symbol["name"]),
                text(&symbol["kind"]),
                text(&symbol["cn"]),
                symbol["ln"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// 書いてある順に、期待する宣言だけがすべて出る。
#[test]
fn symbols_lists_constructors_operators_and_namespaces() {
    for (path, source, expected) in [
        (
            "Order.cs",
            "namespace Shop.Orders;\n\npublic class Order\n{\n    public Order(int id) { }\n    ~Order() { }\n    public int this[int i] => i;\n    public static Order operator +(Order a, Order b) => a;\n    public static implicit operator int(Order a) => 1;\n    public int Total()\n    {\n        int Local() => 1;\n        return Local();\n    }\n}\n",
            &[
                ("Shop.Orders", "mod", "", 0),
                ("Order", "class", "", 2),
                ("Order", "method", "Order", 4),
                ("~Order", "method", "Order", 5),
                ("this[]", "method", "Order", 6),
                ("operator+", "method", "Order", 7),
                ("operator int", "method", "Order", 8),
                ("Total", "fn", "Order", 9),
                ("Local", "fn", "Order", 11),
            ][..],
        ),
        (
            "Point.swift",
            "struct Point {\n    init(x: Int) {}\n    deinit {}\n    subscript(index: Int) -> Int { return index }\n    static func == (a: Point, b: Point) -> Bool { return true }\n    static func +++ (a: Point, b: Point) -> Point { return a }\n    func plain() {}\n}\nfunc <> (a: Point, b: Point) -> Bool { return true }\nprotocol Shape {\n    init(size: Int)\n    static func < (a: Self, b: Self) -> Bool\n}\n",
            &[
                ("Point", "class", "", 0),
                ("init", "method", "Point", 1),
                ("deinit", "method", "Point", 2),
                ("subscript", "method", "Point", 3),
                ("==", "method", "Point", 4),
                ("+++", "method", "Point", 5),
                ("plain", "fn", "Point", 6),
                ("<>", "fn", "", 8),
                ("Shape", "trait", "", 9),
                ("init", "method", "Shape", 10),
                ("<", "method", "Shape", 11),
            ],
        ),
        (
            "Order.kt",
            "class Order(val id: Int) {\n    constructor() : this(0)\n    fun total(): Int = 1\n    companion object {\n        fun of(): Order = Order()\n    }\n}\n",
            &[
                ("Order", "class", "", 0),
                ("Order", "method", "Order", 1),
                ("total", "fn", "Order", 2),
                ("of", "fn", "Order", 4),
            ],
        ),
        (
            "buffer.cpp",
            "namespace a::b {\nclass Buffer {\npublic:\n    Buffer() {}\n    ~Buffer() {}\n    Buffer& operator=(const Buffer& other) { return *this; }\n    explicit operator bool() const { return true; }\n    void declared();\n    Buffer& operator+=(int n);\n};\nunion Value { int i; float f; };\nbool operator ==(const Buffer& a, const Buffer& b) { return true; }\n}\na::b::Buffer& a::b::Buffer::operator+=(int n) { return *this; }\nvoid reset(Buffer *b, Buffer *c) { b->Base::operator=(*c); b->~Buffer(); }\n",
            &[
                ("a::b", "mod", "", 0),
                ("Buffer", "class", "", 1),
                ("Buffer", "fn", "Buffer", 3),
                ("~Buffer", "method", "Buffer", 4),
                ("operator=", "method", "Buffer", 5),
                ("operator bool", "method", "Buffer", 6),
                ("Value", "union", "", 10),
                ("operator==", "fn", "", 11),
                ("operator+=", "method", "", 13),
                ("reset", "fn", "", 14),
            ],
        ),
        (
            "value.c",
            "union value { int i; float f; };\ntypedef struct { int x; } point_t;\ntypedef union { int x; } either_t;\ntypedef enum { ON, OFF } mode_t;\nstruct config { int x; };\nint read_value(union value *v) { return v->i; }\n",
            &[
                ("value", "union", "", 0),
                ("point_t", "struct", "", 1),
                ("either_t", "union", "", 2),
                ("mode_t", "enum", "", 3),
                ("config", "struct", "", 4),
                ("read_value", "fn", "", 5),
            ],
        ),
        (
            "geometry.ts",
            "namespace Geometry {\n  export function area(): number { return 1; }\n}\ndeclare module 'shapes' {\n  export function side(): number;\n}\nnamespace A.B {\n  export class C {}\n}\n",
            &[
                ("Geometry", "mod", "", 0),
                ("area", "fn", "", 1),
                ("shapes", "mod", "", 3),
                ("side", "fn", "", 4),
                ("A.B", "mod", "", 6),
                ("C", "class", "", 7),
            ],
        ),
        (
            "Point.java",
            "public record Point(int x, int y) {\n    public Point {\n        if (x < 0) throw new IllegalArgumentException();\n    }\n    public Point(int x) { this(x, 0); }\n}\n",
            &[
                ("Point", "class", "", 0),
                ("Point", "method", "Point", 1),
                ("Point", "method", "Point", 4),
            ],
        ),
        (
            "shape.rs",
            "pub trait Shape {\n    type Unit;\n    const SIDES: usize;\n    fn area(&self) -> Self::Unit;\n}\npub struct Square;\nimpl Shape for Square {\n    type Unit = u32;\n    const SIDES: usize = 4;\n    fn area(&self) -> u32 { 1 }\n}\n",
            &[
                ("Shape", "trait", "", 0),
                ("Unit", "type", "", 1),
                ("SIDES", "const", "", 2),
                ("area", "fn", "Shape", 3),
                ("Square", "struct", "", 5),
                ("Square", "type", "", 6),
                ("Unit", "type", "", 7),
                ("SIDES", "const", "", 8),
                ("area", "fn", "Square", 9),
            ],
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(path, source);
        let expected: Vec<_> = expected
            .iter()
            .map(|&(name, kind, container, line)| {
                (name.to_owned(), kind.to_owned(), container.to_owned(), line)
            })
            .collect();
        assert_eq!(listed(&repo, path), expected, "{path}");
    }
}

/// `calls` が呼び出し元に挙げるコンストラクターや演算子が、同じ名前で `symbols` にもある。
#[test]
fn callers_in_calls_have_the_same_names_in_symbols() {
    for (path, source, callers) in [
        (
            "Order.cs",
            "public class Order\n{\n    public Order(int id) { Load(id); }\n    static void Load(int id) { }\n}\n",
            &["Order"][..],
        ),
        (
            "buffer.cpp",
            "struct Buffer {\n    ~Buffer() { release(); }\n    Buffer& operator=(const Buffer& other) noexcept { copy(other); return *this; }\n    explicit operator bool() const { return ready(); }\n    bool operator ()(int n) { return ready(n); }\n    Buffer& operator+=(int n);\n};\nBuffer& Buffer::operator +=(int n) { grow(n); return *this; }\nstruct Other { ~Other(); operator int() const; };\nOther::~Other() { release(); }\nOther::operator int() const { return count(); }\n",
            &[
                "~Buffer",
                "operator=",
                "operator bool",
                "operator()",
                "operator+=",
                "~Other",
                "operator int",
            ],
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(path, source);
        let output = cargo_bin()
            .args(["calls", "--path"])
            .arg(repo.path(path))
            .output()
            .unwrap();
        let calls: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let found: Vec<_> = calls["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| {
                (
                    call["caller"].as_str().unwrap(),
                    call["range"][0].as_u64().unwrap(),
                )
            })
            .collect();
        let names: Vec<_> = found.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, callers, "{path}");
        let symbols = listed(&repo, path);
        for (name, line) in found {
            assert!(
                symbols
                    .iter()
                    .any(|(symbol, _, _, at)| symbol == name && *at == line),
                "{path}: {name}: {symbols:?}"
            );
        }
    }
}

/// 一覧にだけ出す宣言は、`dead-code` にも、公開 API の差分にも出さない。
#[test]
fn listed_declarations_stay_out_of_dead_code_and_api_diff() {
    for (path, source, listed_only, dead) in [
        (
            "Order.cs",
            "namespace Shop.Orders;\npublic class Order\n{\n    public Order(int id) { }\n    ~Order() { }\n    public int this[int i] => i;\n    public static Order operator +(Order a, Order b) => a;\n    public int Total() { return 1; }\n}\n",
            &["Shop.Orders", "~Order", "this[]", "operator+"][..],
            "Order.Total",
        ),
        (
            "Point.swift",
            "public struct Point {\n    public init(x: Int) {}\n    public subscript(index: Int) -> Int { return index }\n    public static func == (a: Point, b: Point) -> Bool { return true }\n    public func plain() {}\n}\n",
            &["init", "subscript", "=="],
            "Point.plain",
        ),
        // 対照: 使っていないクラスは、副コンストラクターがあっても今までどおり出る。
        (
            "Order.kt",
            "class Order(val id: Int) {\n    constructor() : this(0)\n}\n",
            &[],
            "Order",
        ),
        (
            "point.c",
            "typedef struct { int x; } point_t;\nunion value { int i; };\n",
            &["point_t"],
            "value",
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write("README.md", "base\n");
        repo.commit_all("base");
        repo.write(path, source);
        repo.git(["add", "-N", path]);
        let review = repo.run_json("review", &["--git"]);
        let changes = review["api_changes"].to_string();
        let found = repo.run_json("dead-code", &[]);
        let names: Vec<_> = found["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|symbol| symbol["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, [dead], "{path}");
        for name in listed_only {
            assert!(!changes.contains(&format!("{name}\"")), "{path}: {changes}");
        }
        let bare = dead.rsplit('.').next().unwrap();
        assert!(changes.contains(&format!("{bare}\"")), "{path}: {changes}");
    }
}

/// `metrics` は、`symbols` の一覧に出る関数の複雑度をすべて数える。
#[test]
fn metrics_counts_the_complexity_of_listed_constructors() {
    let repo = TestRepo::new();
    repo.write(
        "Order.cs",
        "public class Order\n{\n    public Order(int id) { if (id > 0) { } }\n    public int Total() => 1;\n}\n",
    );
    let metrics = repo.run_json("metrics", &[]);
    let functions: Vec<_> = metrics["files"][0]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|function| {
            (
                function["name"].as_str().unwrap(),
                function["complexity"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(functions, [("Order", 2), ("Total", 1)], "{metrics}");
}
