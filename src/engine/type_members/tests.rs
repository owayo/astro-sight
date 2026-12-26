use super::{Access, Kind, member_kinds, read, type_kinds};
use crate::engine::parser;
use crate::language::LangId;

/// 表に書いた節の名前が、その文法に実在すること。
#[test]
fn tables_exist_in_every_grammar() {
    for &lang in LangId::ALL_TREE_SITTER {
        let language = lang.ts_language();
        assert_eq!(type_kinds(lang).is_empty(), member_kinds(lang).is_empty());
        for kind in type_kinds(lang).iter().chain(member_kinds(lang)) {
            assert_ne!(
                language.id_for_node_kind(kind, true),
                0,
                "{lang}: 実在しない節の名前 \"{kind}\""
            );
        }
    }
}

/// `型.名前 種類 範囲` の並び。静的なものには `static` を、上書きには `override` を、型を書いたものには型を付ける。
fn members(lang: LangId, source: &str) -> Vec<String> {
    let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
    assert!(
        !tree.root_node().has_error(),
        "{lang}: 構文エラー\n{source}"
    );
    let found = read(lang, tree.root_node(), source.as_bytes());
    let describe = |member: &super::Member<'_>| {
        let kind = match member.kind {
            Kind::Field => "field",
            Kind::Constant => "constant",
            Kind::Enumerator => "case",
            Kind::OpenEnumerator => "open-case",
            Kind::Accessor => "accessor",
        };
        let access = match member.access {
            Access::Hidden => "hidden",
            Access::Derived => "derived",
            Access::Package => "package",
            Access::Anywhere => "open",
        };
        let mut path = member.owner.clone();
        path.push(member.name.clone());
        let mut found = format!("{} {kind} {access}", path.join("."));
        for (is_on, word) in [
            (member.is_static, " static"),
            (member.is_override, " override"),
        ] {
            if is_on {
                found.push_str(word);
            }
        }
        if let Some(ty) = &member.ty {
            found.push_str(": ");
            found.push_str(ty);
        }
        found
    };
    found.members.iter().map(describe).collect()
}

#[track_caller]
fn assert_members(lang: LangId, source: &str, expected: &[&str]) {
    assert_eq!(members(lang, source), expected, "{lang}\n{source}");
}

#[test]
fn java_members() {
    assert_members(
        LangId::Java,
        "public class Rate {\n    public static final int MAX = 1, MIN = 0;\n    protected int percent;\n    private int hidden;\n    int[] list;\n    Runnable run = new Runnable() {\n        int inner;\n        public void run() { int local = 1; }\n    };\n    enum Kind { LOW(1), HIGH { int own; }; int code; }\n    private static class Node { int next; }\n}\ninterface Limits { int TOP = 1; }\nrecord Pair(int left, int... rest) { static int count; }\n",
        &[
            "Rate.MAX field open static: int",
            "Rate.MIN field open static: int",
            "Rate.percent field open: int",
            "Rate.hidden field hidden: int",
            "Rate.list field open: int[]",
            "Rate.run field open: Runnable",
            "Rate.Kind.LOW case open static",
            "Rate.Kind.HIGH case open static",
            "Rate.Kind.code field open: int",
            "Rate.Node.next field hidden: int",
            "Limits.TOP field open static: int",
            "Pair.left accessor open: int",
            "Pair.rest accessor open",
            "Pair.count field open static: int",
        ],
    );
}

#[test]
fn kotlin_members() {
    assert_members(
        LangId::Kotlin,
        "open class Rate(val name: String, private val code: Int, plain: Int) : Base() {\n    val percent: Int = 10\n    protected var base = 1\n    override val size: Int = 1\n    private val hidden = 1\n    fun show() { val local = 1 }\n    companion object {\n        const val MAX = 3\n    }\n}\n\nobject Limits {\n    val top = 1\n}\n\nenum class Color(val label: String) {\n    RED(\"r\"),\n    BLUE(\"b\");\n}\n\nval Rate.extra: Int get() = 1\nval alone = 1\n",
        &[
            "Rate.name field open: String",
            "Rate.code field hidden: Int",
            "Rate.percent field open: Int",
            "Rate.base field derived",
            "Rate.size field open override: Int",
            "Rate.hidden field hidden",
            "Rate.MAX field open static",
            "Limits.top field open static",
            "Color.label field open: String",
            "Color.RED case open static",
            "Color.BLUE case open static",
        ],
    );
}

#[test]
fn csharp_members() {
    assert_members(
        LangId::CSharp,
        "public class Rate\n{\n    public int Percent { get; private set; } = 1;\n    public const int Max = 3, Min = 1;\n    protected internal static int Count;\n    protected int Base;\n    int hidden;\n    int INamed.Size => 1;\n    public event Action Changed;\n    public void Show() { int local = 1; }\n}\npublic interface INamed { int Size { get; } }\npublic record Pair(int Left);\npublic enum Color { Red = 1 }\n",
        &[
            "Rate.Percent field open: int",
            "Rate.Max field open static: int",
            "Rate.Min field open static: int",
            "Rate.Count field open static: int",
            "Rate.Base field derived: int",
            "Rate.hidden field hidden: int",
            "Rate.Changed field open: Action",
            "INamed.Size field open: int",
            "Pair.Left field open: int",
            "Color.Red case open static",
        ],
    );
}

#[test]
fn php_members() {
    assert_members(
        LangId::Php,
        "<?php\nclass Rate\n{\n    const MAX = 3;\n    protected const int BASE = 1;\n    public static ?int $count = 0;\n    var $old;\n    private int $hidden;\n    public function __construct(private int $code, public readonly int $percent, int $plain) { $local = 1; }\n}\nenum Color: string { case Red = 'r'; const TOP = 1; }\ntrait Load { protected int $n = 1; }\n",
        &[
            "Rate.MAX constant open static",
            "Rate.BASE constant derived static: int",
            "Rate.count field open static: ?int",
            "Rate.old field open",
            "Rate.hidden field hidden: int",
            "Rate.code field hidden: int",
            "Rate.percent field open: int",
            "Color.Red case open static",
            "Color.TOP constant open static",
            "Load.n field derived: int",
        ],
    );
}

#[test]
fn swift_members() {
    assert_members(
        LangId::Swift,
        "public class Rate {\n    public private(set) var count = 0\n    static let max: Int = 3\n    private var hidden = 1\n    let a = 1, b: String\n    func show() { let local = 1 }\n}\nenum Color { case red, green; case tax(Int) }\nprotocol Shape { var size: Int { get } }\n",
        &[
            "Rate.count field open",
            "Rate.max field open static",
            "Rate.hidden field hidden",
            "Rate.a field open",
            "Rate.b field open",
            "Color.red case open static",
            "Color.green case open static",
            "Color.tax case open static",
            "Shape.size field open",
        ],
    );
}

#[test]
fn go_c_and_zig_members() {
    assert_members(
        LangId::Go,
        "package a\n\ntype Rate struct {\n\tPercent, Count int\n\tname string\n\tBase\n\t*pkg.Other\n\tServer struct {\n\t\tPort int\n\t}\n\tList []struct{ Name string }\n}\n",
        &[
            "Rate.Percent field open: int",
            "Rate.Count field open: int",
            "Rate.name field package: string",
            "Rate.Base field open: Base",
            "Rate.Other field open: Other",
            "Rate.Server field open: struct",
            "Rate.Rate.Server.Port field open: int",
            "Rate.List field open: []struct",
            "Rate.Rate.List.Name field open: string",
        ],
    );
    assert_members(
        LangId::C,
        "struct rate { int x, *y; int (*run)(int); int a[3]; struct { int in; } inner; union { int p; int q; }; };\ntypedef struct { int z; } point_t;\nenum color { RED, BLUE = 2 };\nenum { ALONE };\n",
        &[
            "rate.x field open: int",
            "rate.y field open: int*",
            "rate.run field open: int(*)(int)",
            "rate.a field open: int[3]",
            "rate.inner field open: struct",
            "rate.rate.inner.in field open: int",
            "rate.p field open: int",
            "rate.q field open: int",
            "point_t.z field open: int",
            "color.RED open-case open static",
            "color.BLUE open-case open static",
            "ALONE open-case open static",
        ],
    );
    assert_members(
        LangId::Cpp,
        "class Rate {\n    int hidden;\npublic:\n    int percent = 1;\n    static constexpr int max = 3;\n    int show() const;\n    enum Kind { A, B };\nprotected:\n    int base;\n};\nstruct Point { int x; };\nenum class Color { Red };\n",
        &[
            "Rate.hidden field hidden: int",
            "Rate.percent field open: int",
            "Rate.max field open static: int",
            "Rate.Kind.A open-case open static",
            "Rate.Kind.B open-case open static",
            "Rate.base field derived: int",
            "Point.x field open: int",
            "Color.Red case open static",
        ],
    );
    assert_members(
        LangId::Zig,
        "pub const Rate = struct {\n    percent: i32 = 1,\n    pub const max = 3;\n    pub fn show(self: Rate) i32 {\n        return self.percent;\n    }\n};\npub const Color = enum { red, blue, _ };\npub const Order = struct { rate: struct { base: i32 } };\n",
        &[
            "Rate.percent field open: i32",
            "Color.red case open static",
            "Color.blue case open static",
            "Order.rate field open: struct",
            "Order.Order.rate.base field open: i32",
        ],
    );
}

#[test]
fn ruby_and_javascript_members() {
    assert_members(
        LangId::Ruby,
        "class Shop::Rate < Base\n  attr_reader :percent, \"count\"\n  attr_accessor :ratio\n  attr_writer :only\n  other :name\n  private\n  attr_reader :secret\n  public\n  attr_reader :last\n  def show\n    attr_reader :local\n  end\nend\n",
        &[
            "Shop.Rate.percent accessor open",
            "Shop.Rate.count accessor open",
            "Shop.Rate.ratio accessor open",
            "Shop.Rate.last accessor open",
        ],
    );
    assert_members(
        LangId::Javascript,
        "export class Rate extends Base {\n  percent = 10;\n  static MAX = 3;\n  #hidden = 1;\n  constructor() {\n    super();\n    this.name = 'a';\n    other.skip = 1;\n    list.forEach(() => { this.last = 1; });\n    run(function () { this.not = 1; });\n  }\n}\n",
        &[
            "Rate.percent field open",
            "Rate.MAX field open static",
            "Rate.name field open",
            "Rate.last field open",
        ],
    );
}
