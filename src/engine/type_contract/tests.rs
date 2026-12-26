use super::HeaderChange::{Breaking, Compatible, Constructor, Same, Unknown};
use super::{HeaderChange, rules, unique_header};
use crate::engine::parser;
use crate::language::LangId;

fn compare(lang: LangId, old: &str, new: &str) -> HeaderChange {
    let parse = |source: &str| parser::parse_source(source.as_bytes(), lang).unwrap();
    let (before, after) = (parse(old), parse(new));
    let before = unique_header(lang, before.root_node(), old.as_bytes(), "Rate");
    let after = unique_header(lang, after.root_node(), new.as_bytes(), "Rate");
    let (Some(before), Some(after)) = (before, after) else {
        panic!("{lang}: 見出しを読めない\n{old}\n{new}");
    };
    before.compare(&after)
}

fn assert_all(cases: &[(LangId, HeaderChange, &str, &str)]) {
    for (lang, expected, old, new) in cases {
        assert_eq!(compare(*lang, old, new), *expected, "{lang}\n{old}\n{new}");
    }
}

/// 表に書いた節の名前が、その文法に実在すること。名前を誤っても 1 つも一致しなくなるだけで、エラーに
/// ならない。
#[test]
fn rule_tables_exist_in_every_grammar() {
    for &lang in LangId::ALL_TREE_SITTER {
        let Some(rules) = rules(lang) else {
            assert_eq!(lang, LangId::Bash);
            continue;
        };
        let language = lang.ts_language();
        let tables = [
            rules.declarations,
            rules.bodies,
            rules.type_parameters,
            rules.constructors,
            rules.bases,
            rules.modifiers,
            rules.annotations,
            rules.braced,
            if lang == LangId::Go {
                super::GO_ALIAS_MEMBERS
            } else {
                &[]
            },
        ];
        assert!(!rules.declarations.is_empty(), "{lang}: 宣言の節が無い");
        for kind in tables.into_iter().flatten() {
            assert_ne!(
                language.id_for_node_kind(kind, true),
                0,
                "{lang}: 実在しない節の名前 \"{kind}\""
            );
        }
    }
}

#[test]
fn spelling_changes_keep_the_header() {
    assert_all(&[
        (
            LangId::Kotlin,
            Same,
            "data class Rate(val name: String, val percent: Int) : Base(name)\n",
            "data class Rate(\n    val name: String, // 名前\n    val percent: Int,\n)\n    : Base(name)\n",
        ),
        (
            LangId::Kotlin,
            Same,
            "class Rate(name: String, percent: Int = 1) : Base(name), Store by a\n",
            "class Rate(name: String, percent: Int = 2) : Base(name.trim()), Store by b\n",
        ),
        (
            LangId::Kotlin,
            Same,
            "class Rate<K : Any>(val key: K) : Base<K>()\n",
            "class Rate<T : Any>(val key: T) : Base<T>()\n",
        ),
        (
            LangId::Kotlin,
            Same,
            "class Rate(val name: String)\n",
            "@Serializable\nclass Rate(val name: String)\n",
        ),
        (
            LangId::CSharp,
            Same,
            "public record Rate(string Name, int Percent = 1);\n",
            "[Serializable]\npublic partial record Rate(\n    string Name,\n    int Percent = 2\n)\n{\n}\n",
        ),
        (
            LangId::Cpp,
            Same,
            "class Rate : public Base {\n};\n",
            "class Rate\n    : public Base\n{\n};\n",
        ),
        (
            LangId::Python,
            Same,
            "class Rate(Base, metaclass=M):\n    pass\n",
            "class Rate(\n    Base,\n    metaclass=M,\n):\n    pass\n",
        ),
        (
            LangId::Php,
            Same,
            "<?php\nclass Rate implements A, B {\n}\n",
            "<?php\nclass Rate implements\n    A,\n    B\n{\n}\n",
        ),
        (
            LangId::Go,
            Same,
            "package a\n\ntype Rate[K comparable, V any] struct {\n\tKey K\n}\n",
            "package a\n\ntype Rate[\n\tK comparable,\n\tV any,\n] struct {\n\tKey K\n}\n",
        ),
        (
            LangId::Typescript,
            Same,
            "class Rate<K> extends Base<K> implements A {\n}\n",
            "class Rate<K>\n  extends Base<K>\n  implements A\n{\n}\n",
        ),
        (
            LangId::Rust,
            Same,
            "pub struct Rate<K> where K: Clone {\n    key: K,\n}\n",
            "pub struct Rate<K>\nwhere\n    K: Clone,\n{\n    key: K,\n}\n",
        ),
        // 列挙子と、値を持つメンバーは、見出しに数えない。
        (
            LangId::Kotlin,
            Same,
            "enum class Rate { LOW, HIGH }\n",
            "enum class Rate {\n    LOW,\n}\n",
        ),
        (
            LangId::Zig,
            Same,
            "pub const Rate = enum { low, high };\n",
            "pub const Rate = enum {\n    low,\n};\n",
        ),
        (
            LangId::C,
            Same,
            "struct Rate { int x; int y; };\n",
            "struct Rate { int x; };\n",
        ),
    ]);
}

#[test]
fn wider_types_stay_compatible() {
    assert_all(&[
        (
            LangId::Kotlin,
            Compatible,
            "final class Rate(val name: String)\n",
            "open class Rate(val name: String) : Named, Base()\n",
        ),
        (
            LangId::CSharp,
            Compatible,
            "internal sealed class Rate\n{\n}\n",
            "public class Rate : INamed\n{\n}\n",
        ),
        (
            LangId::Java,
            Compatible,
            "final class Rate {\n}\n",
            "public class Rate extends Base implements Named {\n}\n",
        ),
        (
            LangId::Swift,
            Compatible,
            "public final class Rate {\n}\n",
            "open class Rate: Named {\n}\n",
        ),
        (
            LangId::Php,
            Compatible,
            "<?php\nabstract class Rate\n{\n}\n",
            "<?php\nclass Rate implements Named\n{\n}\n",
        ),
    ]);
}

#[test]
fn constructor_parameters_are_told_apart_from_the_rest() {
    assert_all(&[
        (
            LangId::Kotlin,
            Constructor,
            "data class Rate(\n    val name: String,\n)\n",
            "data class Rate(\n    val name: String,\n    val percent: Int,\n)\n",
        ),
        (
            LangId::Kotlin,
            Constructor,
            "class Rate(name: String)\n",
            "open class Rate(name: Int) : Named\n",
        ),
        (
            LangId::CSharp,
            Constructor,
            "public record Rate(string Name);\n",
            "public record Rate(string Name, int Percent);\n",
        ),
        (
            LangId::Java,
            Constructor,
            "record Rate(String name) {\n}\n",
            "record Rate(String name, int percent) {\n}\n",
        ),
        (
            LangId::Kotlin,
            Breaking,
            "class Rate(name: String) : Base()\n",
            "class Rate(name: Int)\n",
        ),
    ]);
}

#[test]
fn record_method_additions_keep_existing_contracts() {
    let record = "public record Rate(int X, int Y);";
    let method = "public record Rate(int X, int Y) { public int Sum() => X + Y; }";
    assert_all(&[
        (LangId::CSharp, Same, record, method),
        (
            LangId::CSharp,
            Same,
            method,
            "public record Rate(int X, int Y) { public int First() { return X; }\n public int Sum() => X+Y; }",
        ),
        (
            LangId::CSharp,
            Constructor,
            record,
            "public record Rate(int X, int Y, int Z) { public void Deconstruct(out int x, out int y) => (x, y) = (X, Y); }",
        ),
        (LangId::CSharp, Unknown, method, record),
        (
            LangId::CSharp,
            Unknown,
            method,
            "public record Rate(int X, int Y) { public int Sum(int n) => X + Y + n; }",
        ),
        (
            LangId::CSharp,
            Unknown,
            "public abstract record Rate(int X, int Y);",
            "public abstract record Rate(int X, int Y) { public abstract int Sum(); }",
        ),
        (
            LangId::CSharp,
            Breaking,
            record,
            "internal record Rate(int X, int Y) { public int Sum() => X + Y; }",
        ),
    ]);
}

#[test]
fn narrower_types_are_breaking() {
    assert_all(&[
        (
            LangId::Kotlin,
            Breaking,
            "class Rate(val name: String)\n    : Base()\n",
            "class Rate(val name: String)\n",
        ),
        (
            LangId::Kotlin,
            Breaking,
            "open class Rate\n",
            "abstract class Rate\n",
        ),
        (
            LangId::Kotlin,
            Breaking,
            "sealed class Rate\n",
            "open class Rate\n",
        ),
        (
            LangId::Kotlin,
            Breaking,
            "class Rate<K>(val key: K)\n",
            "class Rate<K>(val key: K) where K : Any\n",
        ),
        (
            LangId::CSharp,
            Breaking,
            "public enum Rate : int\n{\n    Low,\n}\n",
            "public enum Rate : long\n{\n    Low,\n}\n",
        ),
        (
            LangId::Cpp,
            Breaking,
            "template <typename K, int N>\nclass Rate {\n};\n",
            "template <typename K, long N>\nclass Rate {\n};\n",
        ),
        (
            LangId::Cpp,
            Breaking,
            "class Rate {\n};\n",
            "class Rate final {\n};\n",
        ),
        (
            LangId::Python,
            Breaking,
            "class Rate(\n    Base,\n    metaclass=A,\n):\n    pass\n",
            "class Rate(\n    Base,\n    metaclass=B,\n):\n    pass\n",
        ),
        (
            LangId::Php,
            Breaking,
            "<?php\nclass Rate\n{\n}\n",
            "<?php\nreadonly class Rate\n{\n}\n",
        ),
        (
            LangId::Zig,
            Breaking,
            "pub const Rate = struct {\n    x: i32,\n};\n",
            "pub const Rate = extern struct {\n    x: i32,\n};\n",
        ),
        (
            LangId::Go,
            Breaking,
            "package a\n\ntype Rate int\n",
            "package a\n\ntype Rate string\n",
        ),
    ]);
}

#[test]
fn undecidable_headers_are_unknown() {
    assert_all(&[
        // 足した基底のメンバーを、ほかの型が実装していないかもしれない。
        (
            LangId::Kotlin,
            Unknown,
            "interface Rate\n",
            "interface Rate : Named\n",
        ),
        (
            LangId::Swift,
            Unknown,
            "class Rate {\n}\n",
            "@MainActor\nclass Rate {\n}\n",
        ),
        // 外した注釈から、メンバーを作っていたかもしれない。
        (
            LangId::Kotlin,
            Unknown,
            "@Parcelize\nclass Rate\n",
            "class Rate\n",
        ),
        // 1 行に書いた本体の、メソッドの変更。
        (
            LangId::Go,
            Unknown,
            "package a\n\ntype Rate interface{ Show() int }\n",
            "package a\n\ntype Rate interface{ Show() string }\n",
        ),
        (
            LangId::Rust,
            Unknown,
            "pub struct Rate {\n    key: i32,\n}\n",
            "pub struct Rate<K> {\n    key: K,\n}\n",
        ),
        // `Rate` と書いて作っていた値が、作れなくなる。
        (
            LangId::Rust,
            Unknown,
            "pub struct Rate;\n",
            "pub struct Rate {\n    key: i32,\n}\n",
        ),
    ]);
}

#[test]
fn unreadable_headers_are_not_compared() {
    let is_read = |lang: LangId, source: &str| {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        unique_header(lang, tree.root_node(), source.as_bytes(), "Rate").is_some()
    };
    assert!(is_read(LangId::Kotlin, "class Rate(val name: String)\n"));
    assert!(!is_read(LangId::Kotlin, "class Rate(val name String)\n"));
    // 同じ名前の型がいくつかあれば、どれの変更か決められない。
    assert!(!is_read(
        LangId::Kotlin,
        "class A {\n    class Rate\n}\n\nclass B {\n    class Rate\n}\n"
    ));
    assert!(is_read(
        LangId::C,
        "struct Rate;\nstruct Rate { int x; };\n"
    ));
    assert!(is_read(LangId::C, "typedef struct { int x; } Rate;\n"));
}

#[test]
fn headers_are_shown_on_one_line() {
    let shown = |lang: LangId, source: &str| {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        let header = unique_header(lang, tree.root_node(), source.as_bytes(), "Rate");
        header.unwrap().display()
    };
    let kotlin = "@Suppress(\"unused\")\n@Entity\ndata class Rate(\n    val name: String, // 名前\n    val rates: Map<String, Int> = mapOf(),\n) : Base(name),\n    Named {\n    val size = 1\n}\n";
    assert_eq!(
        shown(LangId::Kotlin, kotlin),
        "@Entity data class Rate(val name: String, val rates: Map<String, Int> = mapOf()) : Base(name), Named"
    );
    assert_eq!(
        shown(
            LangId::CSharp,
            "public record Rate(\n    string Name,\n    int Percent\n);\n"
        ),
        "public record Rate(string Name, int Percent)"
    );
    // 1 行に書いた本体は、値を持つメンバーのほかを残す。
    assert_eq!(
        shown(
            LangId::Go,
            "package a\n\ntype Rate interface{ Show() int }\n"
        ),
        "type Rate interface { Show() int }"
    );
    assert_eq!(shown(LangId::C, "enum Rate { LOW, HIGH };\n"), "enum Rate");
}

#[test]
fn go_alias_includes_the_entire_target() {
    let old = "package a\ntype Rate[T any] = map[string]T\n";
    for (ty, expected) in [
        ("map [string] /* value */ T", Same),
        ("map[string]int", Breaking),
    ] {
        let new = format!("package a\ntype Rate[T any] = {ty}\n");
        assert_eq!(compare(LangId::Go, old, &new), expected);
    }
    assert_eq!(
        compare(
            LangId::Go,
            "package a\ntype Rate = struct { X int; Y string }\n",
            "package a\ntype Rate =\n struct {\n X int\n Y string\n}\n",
        ),
        Same
    );
    assert_eq!(
        compare(
            LangId::Go,
            "package a\ntype Rate = interface {\n Price() int\n}\n",
            "package a\ntype Rate = interface {\n Price() string\n}\n",
        ),
        Breaking
    );
}
