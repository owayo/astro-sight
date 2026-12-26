use super::*;
use crate::engine::{parser, sequence::generate_sequence_diagram};

fn check(lang: LangId, code: &str, expected: &str) {
    let source = code.as_bytes();
    let tree = parser::parse_source(source, lang).unwrap();
    let root = tree.root_node();
    let calls = extract_calls(root, source, lang, None).unwrap();
    let actual = calls
        .iter()
        .map(|e| format!("{}:{}", e.caller.name, e.callee.name))
        .collect::<Vec<_>>();
    assert_eq!(actual.join(" "), expected, "{lang:?} {code}");
    let all = extract_all_callees(root, source, lang).unwrap();
    let diagram = generate_sequence_diagram(&calls, &lang.to_string());
    for edge in calls {
        let name = &edge.callee.name;
        assert!(all.contains(name) && diagram.participants.contains(name));
        let site = edge.call_site;
        assert!(
            code.lines().nth(site.line).unwrap()[site.column..].starts_with(name),
            "{edge:?}"
        );
    }
}

#[test]
fn qualified_and_wrapped_calls() {
    check(
        LangId::Cpp,
        "void f(){ make<int>(); x.get<int>(); ns::make<A>(); a::b::read(); normal(); }",
        "f:make f:get f:make f:read f:normal",
    );
    check(
        LangId::C,
        "void f(){ x->read(1); (*cb)(2); plain(); }",
        "f:read f:cb f:plain",
    );
    check(
        LangId::Go,
        "package m\nfunc f() { Sum[int](1,2); reflect.TypeFor[int](); Pair[string,int](\"a\",1); plain() }",
        "f:Sum f:TypeFor f:Pair f:plain",
    );
    check(
        LangId::Go,
        "package m\nfunc f() { Sum[int](3); lib.Run[int](x); xs[0](); plain() }",
        "f:Sum f:Run f:plain",
    );
    check(
        LangId::Php,
        r"<?php function f($a) { \count($a); Util\render($a); foo($a); }",
        "f:count f:render f:foo",
    );
    check(
        LangId::CSharp,
        "class D { void f(D x){ x.Count(); Read<int>(2); x.Add<long>(3); x?.Show(); Changed?.Invoke(); var a=nameof(x); } }",
        "f:Count f:Read f:Add f:Show f:Invoke",
    );
}

#[test]
fn private_and_parenthesized_calls() {
    for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
        check(
            lang,
            "class A { async run() { this.#log(); await (lib.read)(arg); cb?.(); } }",
            "run:#log run:read run:cb",
        );
    }
    check(
        LangId::Typescript,
        "function f(){cb!(); (lib.read)(x); cb?.();}",
        "f:cb f:read f:cb",
    );
}

#[test]
fn splats_and_type_assignment() {
    check(
        LangId::Python,
        "def f(obj):\n    [*items()]\n    {*items()}\n    print('a', *items())\n    type(obj).n = foo()\n    type A = tuple[int, int]\n    plain()\n",
        "f:items f:items f:print f:items f:type f:foo f:plain",
    );
}

#[test]
fn token_tree_calls() {
    check(
        LangId::Rust,
        r#"fn f(){ macro_rules! m { () => { hidden() }; } println!("{}", show(x)); assert_eq!(calc(x), y); vec![calc(1)]; log!("fake()", x.get(), mod1::read(), nested!(arg())); outside(); }"#,
        "f:show f:calc f:calc f:get f:read f:arg f:outside",
    );
}

#[test]
fn ruby_bare_calls_and_locals() {
    check(
        LangId::Ruby,
        "def f(x, option: nil)\n  a = subtotal\n  a + x + Integer(x) + subtotal\n  self.more\n  test(x)\n  validate!\n  option\n  [1].each { |i| puts i }\nend\n",
        "f:subtotal f:Integer f:subtotal f:more f:test f:validate! f:each f:puts",
    );
    check(
        LangId::Ruby,
        "def f(x)\n  a,b = x,1\n  a + b\n  a()\nend\ndef g\n  a\nend\n",
        "f:a g:a",
    );
    check(
        LangId::Ruby,
        "def f(xs)\n  xs.map { _1 * 2 }\n  xs.each { |n| puts n }\n  n\nend\n",
        "f:map f:each f:puts f:n",
    );
}

#[test]
fn swift_property_and_special_callers() {
    check(
        LangId::Swift,
        r#"class D {
 init() { boot() }
 deinit { stop() }
 subscript(_ i: Int) -> Int { read(i) }
 var size: Int { calc() }
 var name: String = "" { didSet { update() } }
 func run() { let local = load() }
}"#,
        "init:boot deinit:stop subscript:read size:calc name:update run:load",
    );
}

#[test]
fn kotlin_property_and_special_callers() {
    check(
        LangId::Kotlin,
        "class D {
 init { boot() }
 constructor() { start() }
 val prop = load()
 var size: Int
   get() = calc()
   set(value) { store(value) }
 val id get() = generate()
 fun run() { val local = read() }
}\n",
        "init:boot D:start prop:load size:calc size:store id:generate run:read",
    );
}

#[test]
fn java_initializers() {
    check(LangId::Java, "class D { static { boot(); } { start(); } int total = calc(); void f(){ int a = read(); } }
record Item(int id) { Item { check(); } }", "static:boot init:start total:calc f:read Item:check");
}

#[test]
fn csharp_special_callers() {
    check(
        LangId::CSharp,
        "class D { int Value => Get(); int this[int i] { get {return Find(i);} } ~D(){ Drop(); } public static D operator +(D x,D y)=>Sum(x,y); }",
        "Value:Get this[]:Find ~D:Drop operator+:Sum",
    );
}

#[test]
fn test_and_property_hook_callers() {
    check(LangId::Zig, r#"test "my test" { run(); }"#, "my test:run");
    check(
        LangId::Php,
        "<?php class D { public string $name { get => read(); set { write($value); } } }",
        "name:read name:write",
    );
    check(
        LangId::Cpp,
        "struct A { A& operator=(const A& a){ copy(); return *this; } ~A(){drop();} };",
        "operator=:copy ~A:drop",
    );
}

#[test]
fn long_chain_keeps_every_call_in_source_order() {
    for n in [5000, 10000] {
        let code = format!("function f() {{ a{}.end(); }}", ".b()".repeat(n));
        let source = code.as_bytes();
        let tree = parser::parse_source(source, LangId::Javascript).unwrap();
        let calls = extract_calls(tree.root_node(), source, LangId::Javascript, None).unwrap();
        assert_eq!(calls.len(), n + 1);
        assert_eq!(calls[n].callee.name, "end");
        assert!(
            calls
                .windows(2)
                .all(|w| w[0].call_site.column < w[1].call_site.column)
        );
    }
}

#[test]
fn same_file_impact_only_uses_expression_calls() {
    for (lang, code) in [
        (LangId::Rust, "fn run() { assert!(predicted()); direct(); }"),
        (LangId::Ruby, "def run\n  predicted\n  direct()\nend\n"),
    ] {
        let source = code.as_bytes();
        let tree = parser::parse_source(source, lang).unwrap();
        let root = tree.root_node();
        let calls = extract_calls(root, source, lang, Some("run")).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].callee.name, "predicted");
        let expressions = expression_calls(root, source, lang);
        assert_eq!(expressions.len(), 1);
        assert_eq!(expressions[0].callee.name, "direct");
    }
}
