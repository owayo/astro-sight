//! package・namespace・module を改名するか、宣言を別の所へ移した後に、元の名前で指したままの行。

use std::collections::{BTreeMap, BTreeSet};

use super::stale_imports::{
    added, assert_stale, changed, deleted, names, repository, review, same, stale,
};

#[test]
fn java_and_kotlin_packages_are_followed_by_name() {
    assert_stale(
        &[
            deleted(
                "src/shop/Rates.java",
                "package shop;\n\npublic class Rates {\n    public static int one() {\n        return 1;\n    }\n}\n",
            ),
            added(
                "src/money/Rates.java",
                "package money;\n\npublic class Rates {\n    public static int one() {\n        return 1;\n    }\n}\n",
            ),
            same(
                "src/shop/Keep.java",
                "package shop;\n\npublic class Keep {}\n",
            ),
            same(
                "src/app/A.java",
                "package app;\n\nimport shop.Rates;\n\nclass A { int x() { return Rates.one(); } }\n",
            ),
            same(
                "src/app/B.java",
                "package app;\n\nclass B { int x() { return shop.Rates.one(); } }\n",
            ),
            // `shop` は残っているので、`shop.*` の行ではなく、使う行を直す。
            same(
                "src/app/C.java",
                "package app;\n\nimport shop.*;\n\nclass C { Keep k; int x() { return Rates.one(); } }\n",
            ),
            // 同じ package からは、import なしで指す。
            same(
                "test/shop/RatesTest.java",
                "package shop;\n\nclass RatesTest { int x() { return Rates.one(); } }\n",
            ),
            same(
                "src/app/D.kt",
                "package app\n\nimport shop.Rates\n\nfun d() = Rates.one()\n",
            ),
            changed(
                "src/calc.kt",
                "package lib\n\nfun total(v: Int) = v\n\nval limit = 1\n",
                "package core\n\nfun total(v: Int) = v\n\nval limit = 1\n",
            ),
            same(
                "src/app/E.kt",
                "package app\n\nimport lib.*\n\nfun e() = total(limit)\n",
            ),
            same(
                "src/app/F.kt",
                "package app\n\nimport lib.total as sum\nimport lib.limit\n\nfun f() = sum(limit)\n",
            ),
            // 対照: 同じ名前の、別の宣言。
            same(
                "src/app/G.java",
                "package app;\n\nclass G {\n    static class Rates { static int one() { return 1; } }\n    int x() { return Rates.one(); }\n}\n",
            ),
            same(
                "src/app/H.kt",
                "package app\n\nclass H {\n    fun total(v: Int) = v\n    fun h() = total(1)\n}\n",
            ),
        ],
        &[
            ("src/calc.kt", "lib", &["src/app/E.kt:3"]),
            ("src/calc.kt", "lib.limit", &["src/app/F.kt:4"]),
            ("src/calc.kt", "lib.total", &["src/app/F.kt:3"]),
            (
                "src/shop/Rates.java",
                "shop.Rates",
                &[
                    "src/app/A.java:3",
                    "src/app/B.java:3",
                    "src/app/C.java:5",
                    "src/app/D.kt:3",
                    "test/shop/RatesTest.java:3",
                ],
            ),
        ],
    );
}

#[test]
fn csharp_and_php_namespaces_are_followed_by_name() {
    const CALC: &str = "namespace Lib
{
    public class Calc
    {
        public static int One() { return 1; }
    }
}
";
    assert_stale(
        &[
            changed(
                "Calc.cs",
                CALC,
                "namespace Core\n{\n    public class Calc\n    {\n        public static int One() { return 1; }\n    }\n}\n",
            ),
            same("Keep.cs", "namespace Lib { public class Keep { } }\n"),
            same(
                "A.cs",
                "using Lib;\n\nnamespace App\n{\n    class A { Keep k; int X() { return Calc.One(); } }\n}\n",
            ),
            same(
                "B.cs",
                "using C = Lib.Calc;\n\nnamespace App { class B { int X() { return C.One(); } } }\n",
            ),
            // 対照: 初期化子に書いた、同じ名前のプロパティ。
            same(
                "E.cs",
                "using Lib;\n\nnamespace App { class E { object X() { return new Keep { Calc = 1 }; } } }\n",
            ),
            changed(
                "Rate.cs",
                "namespace Old.Tax;\n\npublic class Rate { }\n",
                "namespace New.Tax;\n\npublic class Rate { }\n",
            ),
            // 名前空間ごと無くなれば、`using` の行を直す。
            same("Usings.cs", "global using Old.Tax;\n"),
            same("D.cs", "namespace App { class D { Rate r; } }\n"),
            changed(
                "src/Calc.php",
                "<?php\n\nnamespace Lib;\n\nclass Calc {\n    static function one() { return 1; }\n}\n",
                "<?php\n\nnamespace Core;\n\nclass Calc {\n    static function one() { return 1; }\n}\n",
            ),
            same(
                "src/a.php",
                "<?php\n\nnamespace App;\n\nuse Lib\\Calc as C;\n\nC::one();\n",
            ),
            same("src/b.php", "<?php\n\n\\Lib\\Calc::one();\n"),
            // 対照: 使わない `use` は、実行しても壊れない。
            same("src/c.php", "<?php\n\nnamespace App;\n\nuse Lib\\Calc;\n"),
        ],
        &[
            ("Calc.cs", "Lib.Calc", &["A.cs:5", "B.cs:1"]),
            ("Rate.cs", "Old.Tax", &["Usings.cs:1"]),
            ("src/Calc.php", "Lib\\Calc", &["src/a.php:5", "src/b.php:3"]),
        ],
    );
}

#[test]
fn go_ruby_and_cpp_names_are_followed_by_name() {
    assert_stale(
        &[
            same("go.mod", "module example.com/m\n\ngo 1.22\n"),
            // package の名前だけを変えると、別名を付けた import は壊れない。
            changed(
                "calc/calc.go",
                "package calc\n\nfunc One() int { return 1 }\n",
                "package util\n\nfunc One() int { return 1 }\n",
            ),
            same(
                "app/a.go",
                "package app\n\nimport \"example.com/m/calc\"\n\nfunc A() int { return calc.One() }\n",
            ),
            same(
                "app/b.go",
                "package app\n\nimport calc \"example.com/m/calc\"\n\nfunc B() int { return calc.One() }\n",
            ),
            // フォルダを変えると、import の行が壊れる。
            deleted(
                "tax/tax.go",
                "package tax\n\nfunc Rate() int { return 1 }\n",
            ),
            added(
                "duty/tax.go",
                "package tax\n\nfunc Rate() int { return 1 }\n",
            ),
            same(
                "app/c.go",
                "package app\n\nimport \"example.com/m/tax\"\n\nfunc C() int { return tax.Rate() }\n",
            ),
            changed(
                "shop.rb",
                "module Shop\n  class Rates\n  end\nend\n",
                "module Money\n  class Rates\n  end\nend\n",
            ),
            same("a.rb", "Shop::Rates.new\n"),
            same("b.rb", "include Shop\nRates.new\n"),
            changed(
                "kit.rb",
                "module Kit\n  class Tool\n  end\nend\n",
                "module Kit\nend\n\nmodule Box\n  class Tool\n  end\nend\n",
            ),
            same(
                "c.rb",
                "module Kit\n  def self.make\n    Tool.new\n  end\nend\n",
            ),
            // 対照: 元の名前を、別名として残す。
            changed(
                "old.rb",
                "module Old\n  class Part\n  end\nend\n",
                "module New\n  class Part\n  end\nend\n\nOld = New\n",
            ),
            same("d.rb", "Old::Part.new\n"),
            // 対照: 定数と同じ綴りのメソッドを呼ぶ。
            same("e.rb", "def Shop(value)\n  value\nend\n\nShop(1)\n"),
            changed(
                "calc.h",
                "#pragma once\n\nnamespace lib {\nint total(int value);\n}\n",
                "#pragma once\n\nnamespace core {\nint total(int value);\n}\n",
            ),
            same(
                "a.cpp",
                "#include \"calc.h\"\n\nint a() { return lib::total(1); }\n",
            ),
            same(
                "b.cpp",
                "#include \"calc.h\"\n\nusing namespace lib;\n\nint b() { return total(1); }\n",
            ),
            // 定義の側だけを直し忘れる。
            same(
                "calc.cpp",
                "#include \"calc.h\"\n\nint lib::total(int value) { return value; }\n",
            ),
            changed(
                "tax.hpp",
                "namespace tax {\nint rate();\n}\n",
                "namespace duty {\nint rate();\n}\nnamespace tax = duty;\n",
            ),
            same(
                "d.cpp",
                "#include \"tax.hpp\"\n\nint d() { return tax::rate(); }\n",
            ),
        ],
        &[
            ("calc.h", "lib", &["b.cpp:3"]),
            ("calc.h", "lib::total", &["a.cpp:3", "calc.cpp:3"]),
            ("calc/calc.go", "calc.One", &["app/a.go:5"]),
            ("kit.rb", "Kit::Tool", &["c.rb:3"]),
            ("shop.rb", "Shop", &["a.rb:1", "b.rb:1"]),
            ("tax/tax.go", "tax", &["app/c.go:3"]),
        ],
    );
}

#[test]
fn updated_names_keep_package_moves_informational() {
    let repo = repository(&[
        // 関数だけを別の package へ移し、使う側も直す。
        changed(
            "src/calc.kt",
            "package lib\n\nfun total(value: Int): Int = value\n\nclass Keep\n",
            "package lib\n\nclass Keep\n",
        ),
        added(
            "src/core.kt",
            "package core\n\nfun total(value: Int): Int = value\n",
        ),
        changed(
            "src/app/a.kt",
            "package app\n\nimport lib.Keep\nimport lib.total\n\nfun a(k: Keep) = total(1)\n",
            "package app\n\nimport core.total\nimport lib.Keep\n\nfun a(k: Keep) = total(1)\n",
        ),
        // 同じ package の中でファイルを分ける。
        changed(
            "src/shop/Rates.java",
            "package shop;\n\npublic class Rates {}\n\nclass Tax {}\n",
            "package shop;\n\npublic class Rates {}\n",
        ),
        added("src/shop/Tax.java", "package shop;\n\nclass Tax {}\n"),
        same(
            "src/shop/Use.java",
            "package shop;\n\nclass Use { Tax tax; Rates rates; }\n",
        ),
        changed(
            "Calc.cs",
            "namespace Lib { public class Calc { } }\n",
            "namespace Core { public class Calc { } }\n",
        ),
        changed(
            "Use.cs",
            "using Lib;\n\nnamespace App { class Use { Calc c; } }\n",
            "using Core;\n\nnamespace App { class Use { Calc c; } }\n",
        ),
    ]);
    for staged in [false, true] {
        let result = review(&repo, staged);
        assert_eq!(stale(&result), BTreeMap::new(), "staged: {staged}");
        let pair = |file: &str, name: &str| (file.to_owned(), name.to_owned());
        assert_eq!(
            names(&result, "moved"),
            BTreeSet::from([
                pair("src/calc.kt", "total"),
                pair("src/shop/Rates.java", "Tax"),
            ])
        );
    }
}
