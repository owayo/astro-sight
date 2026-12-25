//! 宣言を残したまま公開範囲を狭めた変更の、外に残った利用。

use super::stale_calls::{assert_rows, changed};

/// 変えないファイル。
fn same<'a>(path: &'a str, text: &'a str) -> (&'a str, &'a str, &'a str) {
    (path, text, text)
}

#[test]
fn uses_outside_the_narrowed_scope_are_reported() {
    let rates_rb = "class Rates\n  def total(value)\n    round(value)\n  end\n\n  def round(value)\n    value.to_i\n  end\n\n  def self.make\n    new\n  end\nend\n";
    let narrowed_rb = "class Rates\n  def total(value)\n    round(value)\n  end\n\n  private\n\n  def round(value)\n    value.to_i\n  end\n\n  def self.make\n    new\n  end\n  private_class_method :make\nend\n";
    let rates_h = "#pragma once\n\nclass Rates {\npublic:\n    int total(int value);\n\n    int convert(int value);\n    static Rates make();\n};\n";
    let narrowed_h = "#pragma once\n\nclass Rates {\npublic:\n    int total(int value);\n\nprivate:\n    int convert(int value);\n    static Rates make();\n};\n";
    let repo = changed(&[
        (
            "shop/Rates.java",
            "package shop;\n\npublic class Rates {\n    public static int convert(int value) {\n        return value;\n    }\n}\n",
            "package shop;\n\npublic class Rates {\n    private static int convert(int value) {\n        return value;\n    }\n}\n",
        ),
        same(
            "app/Report.java",
            "package app;\n\nimport shop.Rates;\n\npublic class Report {\n    int show() {\n        return Rates.convert(1);\n    }\n}\n",
        ),
        // 差分で触れたファイルに残った利用。
        (
            "app/Other.java",
            "package app;\n\nimport shop.Rates;\n\npublic class Other {\n    int show() {\n        return Rates.convert(1);\n    }\n\n    int label() {\n        return 1;\n    }\n}\n",
            "package app;\n\nimport shop.Rates;\n\npublic class Other {\n    int show() {\n        return Rates.convert(1);\n    }\n\n    int label() {\n        return 2;\n    }\n}\n",
        ),
        (
            "kt/Tax.kt",
            "package tax\n\nfun levy(value: Int): Int = value\n\nclass Tax {\n    fun sum(value: Int): Int = value\n}\n",
            "package tax\n\nprivate fun levy(value: Int): Int = value\n\nclass Tax {\n    private fun sum(value: Int): Int = value\n}\n",
        ),
        same(
            "kt/Use.kt",
            "package tax\n\nfun use(tax: Tax): Int = levy(1) +\n    tax.sum(2)\n",
        ),
        (
            "swift/Price.swift",
            "public func price(_ value: Int) -> Int {\n    return value\n}\n",
            "private func price(_ value: Int) -> Int {\n    return value\n}\n",
        ),
        same(
            "swift/Use.swift",
            "func use() -> Int {\n    return price(1)\n}\n",
        ),
        (
            "php/rates.php",
            "<?php\n\nclass Rates\n{\n    protected function convert($value)\n    {\n        return $value;\n    }\n}\n",
            "<?php\n\nclass Rates\n{\n    private function convert($value)\n    {\n        return $value;\n    }\n}\n",
        ),
        // 派生クラスからも使えなくなる。
        same(
            "php/sub.php",
            "<?php\n\nrequire 'rates.php';\n\nclass Sub extends Rates\n{\n    function show()\n    {\n        return $this->convert(1);\n    }\n}\n",
        ),
        (
            "ts/rates.ts",
            "export class Rates {\n  convert(value: number): number {\n    return value;\n  }\n}\n\nexport function scale(value: number): number {\n  return value;\n}\n",
            "export class Rates {\n  private convert(value: number): number {\n    return value;\n  }\n}\n\nfunction scale(value: number): number {\n  return value;\n}\n",
        ),
        same(
            "ts/report.ts",
            "import { Rates, scale } from './rates';\n\nexport function show(rates: Rates): number {\n  return rates.convert(1) +\n    scale(2);\n}\n",
        ),
        (
            "zig/rates.zig",
            "pub fn convert(value: i32) i32 {\n    return value;\n}\n",
            "fn convert(value: i32) i32 {\n    return value;\n}\n",
        ),
        same(
            "zig/report.zig",
            "const rates = @import(\"rates.zig\");\n\npub fn show() i32 {\n    return rates.convert(1);\n}\n",
        ),
        // ここからは、範囲を宣言とは別の行に書く。
        ("rb/rates.rb", rates_rb, narrowed_rb),
        same(
            "rb/report.rb",
            "require_relative 'rates'\n\nrates = Rates.new\nputs rates.round(1.5)\nputs Rates.new.round(1.5)\nputs Rates.make\n",
        ),
        // 開き直したクラスから、別のファイルの宣言を狭める。
        same(
            "rb/tax.rb",
            "class Tax\n  def levy(value)\n    value\n  end\nend\n",
        ),
        (
            "rb/ext.rb",
            "class Tax\n  def extra\n    1\n  end\nend\n",
            "class Tax\n  def extra\n    1\n  end\n\n  private :levy\nend\n",
        ),
        same(
            "rb/use.rb",
            "require_relative 'ext'\n\nputs Tax.new.levy(1)\n",
        ),
        // クラスだけを書いた `.h` も、C++ として読む。
        ("cpp/rates.h", rates_h, narrowed_h),
        same(
            "cpp/report.cpp",
            "#include \"rates.h\"\n\nint show(Rates& rates, Rates* other) {\n    auto made = Rates::make();\n    Rates local;\n    return rates.convert(1) +\n        other->convert(2) +\n        local.convert(3);\n}\n",
        ),
    ]);
    assert_rows(
        &repo,
        &[
            "app/Other.java:7",
            "app/Report.java:7",
            "cpp/report.cpp:4",
            "cpp/report.cpp:6",
            "cpp/report.cpp:7",
            "cpp/report.cpp:8",
            "kt/Use.kt:3",
            "kt/Use.kt:4",
            "php/sub.php:9",
            "rb/report.rb:4",
            "rb/report.rb:5",
            "rb/report.rb:6",
            "rb/use.rb:3",
            "swift/Use.swift:2",
            "ts/report.ts:4",
            "ts/report.ts:5",
            "zig/report.zig:4",
        ],
    );
}

#[test]
fn uses_the_narrowed_scope_still_allows_are_not_reported() {
    let repo = changed(&[
        (
            "rates.rb",
            "class Rates\n  def total(value)\n    round(value)\n  end\n\n  def round(value)\n    value.to_i\n  end\n\n  def same(other)\n    other.scale\n  end\n\n  def scale\n    1\n  end\nend\n",
            "class Rates\n  def total(value)\n    round(value)\n  end\n\n  protected\n\n  def scale\n    1\n  end\n\n  private\n\n  def round(value)\n    value.to_i\n  end\n\n  public\n\n  def same(other)\n    other.scale\n  end\nend\n",
        ),
        // 派生クラスは、受け手を書かないか `self` を書いて呼べる。`send` は範囲に関わらず呼べる。
        same(
            "sub.rb",
            "require_relative 'rates'\n\nclass Sub < Rates\n  def twice(value, other)\n    other = Sub.new\n    round(value) + self.round(value) + other.scale\n  end\nend\n\nputs Rates.new.send(:round, 1.5)\nputs Rates.new.same(Rates.new)\n",
        ),
        // 組み込みの型・別のクラス・型の分からない変数の、同じ名前のメソッド。
        same(
            "other.rb",
            "class Money\n  def round(value)\n    value\n  end\nend\n\nputs Money.new.round(1)\nputs 1.5.round\nrates = Rates.new\nrates = 1.5\nputs rates.round\n",
        ),
        (
            "rates.hpp",
            "class Rates {\npublic:\n    int show();\n    int convert(int value);\n    int keep(int value);\n    int keep(double value);\n    friend int peek(Rates& rates);\n};\n",
            "class Rates {\npublic:\n    int show();\n    int keep(int value);\n    friend int peek(Rates& rates);\n\nprivate:\n    int convert(int value);\n    int keep(double value);\n};\n",
        ),
        // メンバー関数の定義・friend・別の型・型の分からない受け手・残したオーバーロード。
        same(
            "use.cpp",
            "#include \"rates.hpp\"\n\nint Rates::convert(int value) { return value; }\nint Rates::show() { Rates other; return other.convert(1); }\nint peek(Rates& rates) { return rates.convert(1); }\n\nint show(Money& money) { return money.convert(1) + pick().convert(2); }\nint sum(Rates& rates) { return rates.keep(1); }\n",
        ),
    ]);
    assert_rows(&repo, &[]);
}

/// 別の文で公開したままなら、狭めていない。
#[test]
fn a_function_published_by_another_statement_is_not_narrowed() {
    let repo = changed(&[
        (
            "rates.ts",
            "export function convert(value: number): number {\n  return value;\n}\n",
            "function convert(value: number): number {\n  return value;\n}\n\nexport { convert };\n",
        ),
        same(
            "report.ts",
            "import { convert } from './rates';\n\nexport function show(): number {\n  return convert(1);\n}\n",
        ),
    ]);
    assert_rows(&repo, &[]);
}
