//! 受け手の型と、型のつながりの読み取り。

use tree_sitter::Point;

use super::links::{Form, links};
use super::{LangId, Members, Owner, Receiver, members, variables};
use crate::engine::parser;

fn read(lang: LangId, source: &str) -> Members {
    let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
    assert!(!tree.root_node().has_error(), "{lang:?} {source}");
    let name = if lang.is_case_insensitive() {
        "put"
    } else {
        "Put"
    };
    let is_wanted = |other: &str| other == "put" || other == name;
    members(tree.root_node(), source.as_bytes(), lang, &is_wanted).unwrap()
}

/// `// Log` と書いた行の呼び出しの受け手を確かめる。`=Log` はこの型ちょうどの値、`@Log` は変数ではない名前、
/// `-` は受け手の無い関数、`?` は分からないもの。
fn assert_receivers(lang: LangId, source: &str) {
    let members = read(lang, source);
    let mut wrong = Vec::new();
    let mut count = 0;
    for (row, line) in source.lines().enumerate() {
        let Some((_, expected)) = line.rsplit_once("// ") else {
            continue;
        };
        let expected: Vec<&str> = expected.split_whitespace().collect();
        let mut called: Vec<_> = members
            .called
            .iter()
            .filter(|(at, _)| at.row == row)
            .collect();
        called.sort_by_key(|(at, _)| at.column);
        let found: Vec<String> = called
            .into_iter()
            .map(|(_, called)| match &called.receiver {
                None => "?".to_owned(),
                Some(Receiver::None) => "-".to_owned(),
                Some(Receiver::Named(name)) => format!("@{name}"),
                Some(Receiver::Likely(name)) => format!("@{name}?"),
                Some(Receiver::Path(path)) => format!("{}/{}", path.ty, path.steps.join("/")),
                Some(Receiver::Value(value)) if value.is_exact => format!("={}", value.ty),
                Some(Receiver::Value(value)) => value.ty.clone(),
            })
            .collect();
        count += found.len();
        if found != expected {
            wrong.push((line.trim(), found));
        }
    }
    assert!(count > 0 && wrong.is_empty(), "{lang:?} {wrong:#?}");
}

#[test]
fn receivers_are_read_only_from_written_types_and_created_values() {
    assert_receivers(
        LangId::Typescript,
        "import Whole, { Log, Cache as Store } from './log';
import * as shop from './shop';
const top = new Log();
let moved = new Log();
class Audit {
  private readonly own = new Log();
  private swapped = new Log();
  plain = new Log();
  #hidden = new Log();
  constructor(private readonly given: Log) { this.swapped = given; }
  run(typed: Log, { split }: Bag) {
    top.put(1); // =Log
    moved.put(1); // ?
    this.own.put(1); // =Log
    this.swapped.put(1); // ?
    this.plain.put(1); // ?
    this.#hidden.put(1); // =Log
    this.given.put(1); // ?
    this.put(1); // Audit
    typed.put(1); // ?
    split.put(1); // ?
    let once = new Log();
    once.put(1); // =Log
    const store = new Store();
    store.put(1); // =Cache
    const whole = new Whole();
    whole.put(1); // ?
    const inner = new shop.Log<string>();
    inner!.put(1); // =Log
    [1].forEach((once) => once.put(1)); // ?
    function own() { return this.put(1); } // ?
    [1].map(() => this.put(1)); // Audit
    if (typed) { const nested = new Log(); nested.put(1); } // =Log
    new Log().put(1); // =Log
    make().put(1); // ?
    Log.put(1); // @Log
    put(1); // -
  }
}
function after(nested: any) {
  { const nested = new Log(); void nested; }
  nested.put(1); // ?
}
",
    );
    // 型引数の名前は、どの型を指すかが使う所で決まる。
    for (lang, source) in [
        (
            LangId::Typescript,
            "function f<Log>(value: Log) { const made = new Log(); made.put(1); } // ?\n",
        ),
        (
            LangId::Kotlin,
            "fun <Log : Cache> f(value: Log) { value.put(1) } // ?\n",
        ),
        (
            LangId::Go,
            "package shop\nfunc F[Log any](value Log) { value.Put(1) } // ?\n",
        ),
        (
            LangId::Java,
            "class A<Log> { void run(Log typed) { typed.put(1); } } // ?\n",
        ),
        (
            LangId::Swift,
            "func f<Log: Cache>(_ value: Log) { value.put(1) } // ?\n",
        ),
    ] {
        assert_receivers(lang, source);
    }
    assert_receivers(
        LangId::Kotlin,
        "import shop.Cache as Log2
val top = Log()
val typed: Journal = make()
class Audit(private val log: Log, plain: p.q.Log?) : Base() {
    val made = Log()
    fun run(items: List<Log>, log3: Log2) {
        log.put(1) // Log
        this.log.put(1) // Log
        made.put(1) // =Log
        plain!!.put(1) // Log
        log3.put(1) // Cache
        inherited.put(1) // ?
        top.put(1) // ?
        items.forEach { log.put(1) } // ?
        items.forEach { log: Other -> log.put(1) } // Other
        log.put(1) // Log
        for (log in items) { log.put(1) } // ?
        val (a, b) = pair
        a.put(1) // ?
        put(1) // ?
        val lazily by lazy { Log() }
        lazily.put(1) // ?
        val cast = value as Log
        cast.put(1) // Log
        when (val seen = make()) { is Log -> seen.put(1) } // ?
    }
}
class Closed {
    fun put(a: Int) {}
    fun run(value: Any) {
        put(1) // Closed
        this.put(1) // Closed
        top.put(1) // =Log
        typed.put(1) // Journal
        if (value is Log) value.put(1) // ?
        Log.put(1) // @Log
    }
}
fun Closed.extended() { put(1) } // ?
fun free() { put(1) } // -
",
    );
    assert_receivers(
        LangId::CSharp,
        "using Journal = Shop.Cache;
class Audit {
    private readonly Log _log = new Log();
    public Shop.Log Prop { get; set; }
    void Run(Log typed, ref Log other, dynamic any, Journal journal, List<Log> list) {
        _log.Put(1); // Log
        this._log.Put(1); // Log
        _log?.Put(1); // Log
        Prop.Put(1); // Log
        typed.Put(1); // Log
        other!.Put(1); // Log
        any.Put(1); // ?
        any?.Put(1); // ?
        journal.Put(1); // Cache
        journal?.Put(1)?.Trim(); // Cache
        var made = new Log(); made.Put(1); // =Log
        Log implied = new(); implied.Put(1); // Log
        foreach (var item in list) item.Put(1); // ?
        foreach (Log item in list) item.Put(1); // Log
        if (Try(out var found)) found.Put(1); // ?
        if (value is Log seen) seen.Put(1); // Log
        list.ForEach(typed => typed.Put(1)); // ?
        ((Log)value).Put(1); // Log
        (value as Log).Put(1); // Log
        var text = value; text.Put(1); // ?
        Log.Put(1); // @Log
    }
}
class Sub : Audit { void Run() { Prop.Put(1); this.Put(1); } } // ? Sub
",
    );
    assert_receivers(
        LangId::Swift,
        "let top = Log()
class Audit {
    private let log: Log
    var made = Log()
    func run(_ typed: Log, using other: Shop.Log?, any: any Store) {
        log.put(1) // Log
        self.log.put(1) // Log
        made.put(1) // =Log
        typed.put(1) // Log
        other?.put(1) // Log
        any.put(1) // Store
        top.put(1) // =Log
        if let log = make() { log.put(1) } // ?
        guard let made = make() else { return }
        made.put(1) // ?
        let cast = value as! Log
        cast.put(1) // Log
        items.forEach { typed in typed.put(1) } // ?
        for typed in items { typed.put(1) } // ?
        Log.put(1) // @Log
    }
}
extension Audit { func more() { log.put(1); top.put(1) } } // ? ?
func free() { put(1) } // -
",
    );
}

#[test]
fn receivers_follow_the_scopes_of_go_php_java_and_ruby() {
    assert_receivers(
        LangId::Go,
        "package shop
type Service struct {
	log *Log
	a, b shop.Log
	logs []Log
}
func (s *Service) Run(typed Log, more ...Log) (out *Log) {
	s.log.Put(1) // Log
	s.b.Put(1) // Log
	s.logs.Put(1) // ?
	s.Put(1) // Service
	typed.Put(1) // Log
	more.Put(1) // ?
	out.Put(1) // Log
	made := &Log{}
	made.Put(1) // =Log
	var zero Log
	zero.Put(1) // Log
	created := new(Log)
	created.Put(1) // =Log
	a, ok := make()
	a.Put(1) // ?
	if made, ok := v.(*Cache); ok { made.Put(1) } // ?
	if cast, ok := v.(*Log); ok { cast.Put(1) } // Log
	for _, typed := range items { typed.Put(1) } // ?
	switch made := v.(type) { case *Log: made.Put(1) } // ?
	func(made *Other) { made.Put(1) }(nil) // ?
	Put(1) // -
	return
}
",
    );
    assert_receivers(
        LangId::Php,
        "<?php
use App\\Models\\Cache as Journal;
class Audit extends Base {
    private ?Log $log;
    private $plain;
    public function __construct(private readonly Log $given) {}
    public function run(Log $typed, Log|null $either, Log|Other $both, Journal $journal, $untyped) {
        $this->log->put(1); // log
        $this->given->put(1); // log
        $this->plain->put(1); // ?
        $this?->log?->put(1); // log
        $typed->put(1); // log
        $either->put(1); // log
        $both->put(1); // ?
        $journal->put(1); // cache
        $untyped->put(1); // ?
        $made = new Log(); $made->put(1); // =log
        $again = new Log(); if ($untyped) { $again = $untyped; } $again->put(1); // ?
        foreach ($items as $item) { $item->put(1); } // ?
        $call = function ($typed) { return $typed->put(1); }; // ?
        $this->put(1); // audit
        Log::put(1); // @log
        self::put(1); // audit
        parent::put(1); // ?
        put(1); // -
    }
    public function dynamic(Log $typed) { extract($this->all()); $typed->put(1); } // ?
}
",
    );
    assert_receivers(
        LangId::Java,
        "class Audit extends Base {
    private final Log log = new Log();
    void run(Log typed, Log... many) {
        log.put(1); // Log
        this.log.put(1); // Log
        inherited.put(1); // ?
        typed.put(1); // Log
        many.put(1); // ?
        var made = new Log(); made.put(1); // =Log
        Log[] array = null; array.put(1); // ?
        for (Log each : items) each.put(1); // Log
        for (var each : items) each.put(1); // ?
        items.forEach(typed2 -> typed2.put(1)); // ?
        if (value instanceof Log seen) seen.put(1); // Log
        ((Log) value).put(1); // Log
        put(1); // ?
        super.put(1); // ?
        new Object() { void inner() { log.put(1); } }; // ?
    }
}
",
    );
    // Ruby のコメントは `#` で書く。
    let ruby = "class Audit < Base
  before_action :put
  delegate :put, to: :other

  def run(log)
    put(1)
    self.put(1)
    log.put(1)
    log.each { |one| put(one) }
    log.instance_eval { put(1) }
  end
end
put(1)
";
    let members = read(LangId::Ruby, ruby);
    let receiver = |row: usize| {
        let mut called = members.called.iter().filter(|(at, _)| at.row == row);
        called.next().map(|(_, called)| called.receiver.clone())
    };
    let audit =
        |row| matches!(receiver(row), Some(Some(Receiver::Value(value))) if value.ty == "Audit");
    assert!([1, 5, 6, 8].into_iter().all(audit));
    assert_eq!(receiver(2), None);
    assert!(
        [7, 9, 12]
            .into_iter()
            .all(|row| receiver(row) == Some(None))
    );
}

#[test]
fn declarations_belong_to_the_type_that_holds_them() {
    let cases: &[(LangId, &str, &[Option<&str>])] = &[
        (
            LangId::Typescript,
            "class A { put(a: number) {} }\nfunction put(a: number) {}\nconst o = { put(a: number) {} };\ninterface I { put(a: number): void }\n",
            &[Some("A"), Some(""), None, None],
        ),
        (
            LangId::Kotlin,
            "class A {\n    companion object {\n        fun put() {}\n    }\n}\nfun put() {}\nfun Log.put() {}\nfun <T> T.put() {}\nval o = object : A() {\n    fun put() {}\n}\nfun f() {\n    fun put() {}\n}\n",
            &[
                None,
                None,
                Some("A"),
                None,
                None,
                Some(""),
                Some("Log"),
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        ),
        (
            LangId::CSharp,
            "class A { void Put() {} }\nstatic class E { static void Put(this Log log) {} }\ninterface I { void Put(); }\n",
            &[Some("A"), Some("Log"), Some("I")],
        ),
        (
            LangId::Swift,
            "struct A { func put() {} }\nextension Shop.Log { func put() {} }\nprotocol P { func put() }\n",
            &[Some("A"), Some("Log"), Some("P")],
        ),
        (
            LangId::Go,
            "package shop\nfunc (a *A) Put() {}\nfunc Put() {}\ntype I interface { Put() }\n",
            &[None, Some("A"), Some(""), None],
        ),
        (
            LangId::Ruby,
            "class Shop::A; def put(a); end; end\nclass B; class << self; def put(a); end; end; end\ndef put(a); end\n",
            &[Some("A"), Some("B"), Some("")],
        ),
    ];
    for (lang, source, expected) in cases {
        let members = read(*lang, source);
        for (row, expected) in expected.iter().enumerate() {
            let mut declared = members.declared.iter().filter(|(at, _)| at.row == row);
            let owner = declared.next().map(|(_, declared)| match &declared.owner {
                Owner::Type(ty) => ty.as_str(),
                Owner::None => "",
            });
            assert_eq!(owner, *expected, "{lang:?} {row}: {source}");
        }
    }
}

#[test]
fn links_name_every_base_and_alias() {
    let cases: &[(LangId, &str, &str)] = &[
        (
            LangId::Typescript,
            "import { Cache as Base } from './cache';\nimport Whole from './whole';\nclass A extends Base<Log> implements I, ns.J {}\nclass B extends Whole {}\nclass C extends mixin(Log) {}\ninterface D extends I {}\ntype E = Log & { a: number };\ntype F = (log: Log) => void;\nexport { Log as G };\nconst H = Log;\nconst I2 = class extends Log {};\nconst J2 = make(Log);\nconst lower = Log;\n",
            "A:Cache,I,ns,J B:Whole? C:mixin,Log? D:I(i) E:Log(a) F:(a) G:Log(a) H:Log(a) I2:Log :Log J2:make,Log(u)?",
        ),
        (
            LangId::Kotlin,
            "import shop.Cache as Base\nclass A<T : Log>(val log: Log) : Base<Log>(1), p.Store by log\ninterface B : Store\nobject C : Store\ntypealias D = shop.Log\nval e = object : Log(), Store {}\nfun F(): Log = Log()\n",
            "A:Cache,Store B:Store(i) C:Store D:Log(a) :Log,Store F:(u)",
        ),
        (
            LangId::CSharp,
            "using Base = Shop.Cache;\nclass A<T> : Base, Shop.IStore<Log> where T : Log {}\npartial class B {}\ninterface C : IStore {}\nrecord D(int X) : R(X);\nstruct E : IStore {}\n",
            "A:Cache,IStore B: C:IStore(i) D:R E:IStore",
        ),
        (
            LangId::Swift,
            "class A: Base<Log>, Shop.Store {}\nextension Shop.B: Store where T: Log {}\nprotocol C: Store { associatedtype D: Log }\ntypealias E = Shop.Log\n",
            "A:Base,Store B:Store C:Store(i) D:(u) E:Log(a)",
        ),
        (
            LangId::Go,
            "package p\ntype A struct { Cache; *shop.Log; name Other }\ntype B interface { Put(); Store }\ntype C = Log\ntype D Log\ntype E func()\n",
            "A:Cache,Log B:Store(i) C:Log(a) D:Log E:",
        ),
        (
            LangId::Php,
            "<?php\nuse App\\Cache as Base;\nclass A extends Base implements Store, \\App\\I { use T1, T2; }\ninterface B extends Store {}\ntrait C { use T1; }\n$d = new class extends Log {};\nclass_alias(Log::class, 'App\\E');\n",
            "a:cache,store,i,t1,t2 b:store(i) c:t1(i) :log e:log(a)",
        ),
        (
            LangId::Java,
            "class A<T extends Log> extends p.Base<Log> implements Store, I<Log> {}\ninterface B extends Store {}\nenum C implements Store { X }\nrecord D(Log log) implements Store {}\nclass E { Object o = new Log() { }; Object p = new Log(); }\n",
            "A:Base,Store,I B:Store(i) C:Store D:Store E: :Log",
        ),
        (
            LangId::Ruby,
            "class Shop::A < Base::Log\n  include Store, Shop::Mix\n  class << self\n    include Other\n  end\nend\nmodule B; extend self; end\nC = Shop::Log\nD = Class.new(Log) { }\nE = make(Log)\nLog.include(Store)\nLog.send(:prepend, Store)\nclass F < DelegateClass(Log); end\n",
            "A:Base,Log,Store,Shop,Mix,Other B:(i) C:Log(a) D:Log E:(u) Log:Store Log:Store F:DelegateClass,Log?",
        ),
    ];
    for (lang, source, expected) in cases {
        let tree = parser::parse_source(source.as_bytes(), *lang).unwrap();
        let found = links(tree.root_node(), source.as_bytes(), *lang).unwrap();
        let shown: Vec<String> = found
            .iter()
            .map(|link| {
                let form = match link.form {
                    Form::Class => "",
                    Form::Interface => "(i)",
                    Form::Alias => "(a)",
                    Form::Unknown => "(u)",
                };
                let mark = if link.is_opaque { "?" } else { "" };
                format!("{}:{}{form}{mark}", link.name, link.supers.join(","))
            })
            .collect();
        assert_eq!(shown.join(" "), *expected, "{lang:?}");
    }
}

/// 呼び出しと宣言が深く入れ子になっても、深さの 2 乗の時間がかからない。
#[test]
fn deep_scopes_are_read_once() {
    let depth = 3_000;
    let open = "log.put(() => ".repeat(depth);
    let source = format!("const log = new Log();\n{open}1{};\n", ")".repeat(depth));
    let started = std::time::Instant::now();
    let members = read(LangId::Typescript, &source);
    assert_eq!(members.called.len(), depth);
    let first = Point::new(1, 4);
    assert!(matches!(
        &members.called[&first].receiver,
        Some(Receiver::Value(value)) if value.ty == "Log"
    ));
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

/// 文法に無い節の名前は、エラーにならずに読み飛ばされる。
#[test]
fn node_kinds_exist_in_every_grammar() {
    let langs = [
        // JavaScript・TypeScript と共有する表。
        LangId::Tsx,
        LangId::Kotlin,
        LangId::CSharp,
        LangId::Swift,
        LangId::Go,
        LangId::Php,
        LangId::Java,
    ];
    for lang in langs {
        let grammar = lang.ts_language();
        let mut kinds = variables::node_kinds(lang);
        let missing: Vec<_> = kinds
            .by_ref()
            .filter(|kind| grammar.id_for_node_kind(kind, true) == 0)
            .collect();
        assert!(missing.is_empty(), "{lang:?} {missing:?}");
    }
}
