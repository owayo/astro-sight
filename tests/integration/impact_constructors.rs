//! コンストラクターの引数を変えたときの、生成の呼び出しへの影響 (Issue #851)。

use super::support::*;

/// 影響に出る行の末尾に付ける印。
const HIT: &str = " hit";

/// 言語ごとの、コンストラクターを変えるファイルと、呼び出す側のファイル。
struct Language {
    folder: &'static str,
    changed: &'static str,
    /// `{params}` と `{body}` を、変更の前後で入れ替える。
    source: &'static str,
    /// 変える前の引数、必須の引数を足した引数、省略できる引数を足した引数。
    params: [&'static str; 3],
    callers: &'static [(&'static str, &'static str)],
}

const PYTHON: Language = Language {
    folder: "python",
    changed: "rates.py",
    source: "class Rates:\n    def __init__(self, amount{params}):\n        self.amount = amount{body}\n",
    params: ["", ", percent", ", percent=1"],
    callers: &[
        (
            "report.py",
            r#"import rates
import rates as pricing
from rates import Rates
from rates import Rates as Fees


def show(value: Rates) -> Rates:
    if isinstance(value, Rates):
        return Rates(1)  # hit
    return rates.Rates(1)  # hit


pricing.Rates(amount=1)  # hit
Fees(1)  # hit
Rates(*values)  # hit
Rates(**options)  # hit
Rates(1, 2)
Rates(1, percent=2)
kinds = [Rates, rates.Rates]


class Sub(Rates):
    def __init__(self):
        super().__init__(1)  # hit

    def reset(self):
        Rates.__init__(self, 1)  # hit
        super(Sub, self).__init__(1, 2)


class Plain(Rates):
    @classmethod
    def make(cls):
        return cls(1)  # hit


Plain(1)  # hit
Sub(1)
"#,
        ),
        (
            "late.py",
            "def load():\n    from rates import Rates\n\n    return Rates(1)  # hit\n",
        ),
        ("api.py", "from rates import Rates\n"),
        ("shop.py", "from api import Rates\n\nRates(1)  # hit\n"),
        (
            "other.py",
            "class Rates:\n    def __init__(self, amount):\n        self.amount = amount\n\n\nRates(1)\n",
        ),
        (
            "outlet.py",
            "import other\nfrom other import Rates\n\nRates(1)\nother.Rates(1)\n",
        ),
        ("mock.py", "def build(Rates):\n    return Rates(1)\n"),
        ("pricing/__init__.py", "from pricing.base import Rates\n"),
        (
            "pricing/base.py",
            "class Rates:\n    def __init__(self, amount):\n        self.amount = amount\n",
        ),
        (
            "nested.py",
            "import pricing.base\nimport rates\n\npricing.Rates(1)\npricing.base.Rates(1)\nrates.registry.Rates(1)  # hit\n",
        ),
    ],
};

const JAVASCRIPT: Language = Language {
    folder: "javascript",
    changed: "rates.js",
    source: "export class Rates {\n  constructor(amount{params}) {\n    this.amount = amount{body};\n  }\n}\n",
    params: ["", ", percent", ", percent = 1"],
    callers: &[
        (
            "report.js",
            r#"import { Rates } from './rates.js';
import { Rates as Fees } from './rates.js';
import * as ns from './rates.js';

export function show(value) {
  return value instanceof Rates ? new Rates(1) : null; // hit
}

new Fees(1); // hit
new ns.Rates(1); // hit
new Rates(...values); // hit
new Rates(1, 2);
export const kinds = [Rates, ns.Rates];

export class Sub extends Rates {
  constructor() {
    super(1); // hit
  }
}

export class Plain extends Rates {}
new Plain(1); // hit
new Sub(1);
"#,
        ),
        (
            "legacy.js",
            "const { Rates } = require('./rates.js');\nconst rates = require('./rates.js');\n\nnew Rates(1); // hit\nnew rates.Rates(1); // hit\n",
        ),
        ("index.js", "export { Rates } from './rates.js';\n"),
        (
            "shop.js",
            "import { Rates } from './index.js';\n\nnew Rates(1); // hit\n",
        ),
        (
            "other.js",
            "export class Rates {\n  constructor(amount) {\n    this.amount = amount;\n  }\n}\nnew Rates(1);\n",
        ),
        (
            "outlet.js",
            "import { Rates } from './other.js';\nimport { show } from './rates.js';\n\nshow(new Rates(1));\n",
        ),
    ],
};

const TYPESCRIPT: Language = Language {
    folder: "typescript",
    changed: "rates.ts",
    source: "export class Rates {\n  constructor(readonly amount: number{params}) {\n    console.log(amount{body});\n  }\n}\n",
    params: ["", ", percent: number", ", percent?: number"],
    callers: &[
        (
            "report.ts",
            r#"import { Rates } from './rates';
import { Rates as Fees } from './rates';
import * as ns from './rates';

export function show(value: Rates): Rates {
  return new Rates(1); // hit
}

export const kind: typeof Rates = Rates;
export const fees: Fees = new Fees(1); // hit
export const named: ns.Rates = new ns.Rates(1); // hit
export const spread = new Rates(...([1] as [number])); // hit
export const current = new Rates(1, 2);

export class Sub extends Rates {
  constructor() {
    super(1); // hit
  }
}
"#,
        ),
        (
            "view.tsx",
            "import { Rates } from './rates';\n\nexport const View = () => <p>{new Rates(1).amount}</p>; // hit\n",
        ),
        (
            "other.ts",
            "export class Rates {\n  constructor(readonly amount: number) {}\n}\nexport const own = new Rates(1);\n",
        ),
        (
            "outlet.ts",
            "import { Rates } from './other';\nimport type { Rates as Changed } from './rates';\n\nexport const outlet = (rates: Changed) => new Rates(1);\n",
        ),
    ],
};

const PHP: Language = Language {
    folder: "php",
    changed: "Rates.php",
    source: "<?php\nnamespace Demo;\n\nclass Rates\n{\n    public function __construct(public int $amount{params})\n    {\n        $this->amount = $amount{body};\n    }\n}\n",
    params: ["", ", int $percent", ", int $percent = 1"],
    callers: &[
        (
            "report.php",
            r#"<?php
namespace Demo\App;

use Demo\Rates;
use Demo\Rates as Fees;

function show(Rates $value): Rates
{
    return new Rates(1); // hit
}

new \Demo\Rates(1); // hit
new Fees(amount: 1); // hit
new rates(1); // hit
new Rates(...$values); // hit
new Rates(1, 2);
$kind = Rates::class;

class Sub extends Rates
{
    public function __construct()
    {
    }

    public static function make(): self
    {
        return new self(1);
    }
}

class Plain extends Rates
{
    public static function make(): self
    {
        return new self(1); // hit
    }

    public static function copy(): static
    {
        return new static(1); // hit
    }
}

$anonymous = new class(1) extends Rates {}; // hit
"#,
        ),
        (
            "near.php",
            "<?php\nnamespace Demo;\n\nnew Rates(1); // hit\n",
        ),
        (
            "other.php",
            "<?php\nnamespace Other;\n\nclass Rates\n{\n    public function __construct(int $amount)\n    {\n    }\n}\n\nnew Rates(1);\n",
        ),
        (
            "outlet.php",
            "<?php\nnamespace Demo\\Outlet;\n\nuse Other\\Rates;\n\nnew Rates(1);\nnew \\Rates(1);\n",
        ),
    ],
};

const CSHARP: Language = Language {
    folder: "csharp",
    changed: "Demo/Rates.cs",
    source: "namespace Demo;\n\npublic class Rates\n{\n    public Rates(int amount{params})\n    {\n        System.Console.WriteLine(amount{body});\n    }\n}\n",
    params: ["", ", int percent", ", int percent = 1"],
    callers: &[
        (
            "App/Report.cs",
            r#"using Demo;
using Fees = Demo.Rates;

namespace App;

public class Report
{
    private Rates field = new(1); // hit

    public Rates Property { get; } = new(1); // hit

    public Rates Make() => new(1); // hit

    public Rates Build(Rates value)
    {
        Rates first = new(1); // hit
        var second = new Rates(amount: 1); // hit
        var third = new Demo.Rates(1); // hit
        var fourth = new Fees(1); // hit
        var fifth = new Rates(1, 2);
        Report unrelated = new(1);
        var kind = typeof(Rates);
        return new(1); // hit
    }
}

public class Sub : Rates
{
    public Sub() : base(1) // hit
    {
    }
}

public class Header(int id) : Rates(id) // hit
{
}
"#,
        ),
        (
            "Shop/Rates.cs",
            "namespace Shop;\n\npublic class Rates\n{\n    public Rates(int amount)\n    {\n    }\n}\n",
        ),
        (
            "App/Outlet.cs",
            "using Shop;\n\nnamespace App;\n\npublic class Outlet\n{\n    private Rates field = new Rates(1);\n    private Shop.Rates other = new Shop.Rates(1);\n}\n",
        ),
    ],
};

const SWIFT: Language = Language {
    folder: "swift",
    changed: "Sources/Demo/Rates.swift",
    source: "public class Rates {\n    let amount: Int\n\n    public init(_ amount: Int{params}) {\n        self.amount = amount{body}\n    }\n}\n",
    params: ["", ", _ percent: Int", ", _ percent: Int = 1"],
    callers: &[
        (
            "Sources/Demo/Report.swift",
            r#"func show(value: Rates) -> Rates {
    return Rates(1) // hit
}

let second = Rates.init(1) // hit
let third: Rates = .init(1) // hit
let fourth = Demo.Rates(1) // hit
let fifth = Rates(1, 2)
let sixth = [1].map(Rates.init) // hit
let kind = Rates.self

class Sub: Rates {
    init() {
        super.init(1) // hit
    }
}
"#,
        ),
        (
            "Sources/Shop/Rates.swift",
            "public struct Rates {\n    public init(_ amount: Int) {\n    }\n}\n",
        ),
        ("Sources/Shop/Report.swift", "let own = Rates(1)\n"),
        (
            "Sources/Demo/Nested.swift",
            "enum Billing {\n    struct Rates {\n        init(_ amount: Int) {}\n    }\n\n    static let own = Rates(1)\n}\n\nlet nested = Billing.Rates(1)\n",
        ),
    ],
};

const RUBY: Language = Language {
    folder: "ruby",
    changed: "rates.rb",
    source: "class Rates\n  def initialize(amount{params})\n    @amount = amount{body}\n  end\nend\n",
    params: ["", ", percent", ", percent = 1"],
    callers: &[
        (
            "report.rb",
            r#"require_relative 'rates'

def show(value)
  Rates === value ? Rates.new(1) : nil # hit
end

::Rates.new(1) # hit
Rates.new 1 # hit
Rates.new(*values) # hit
Rates.new(1, 2)
kinds = [Rates]

class Sub < Rates
  def initialize
    super(1) # hit
  end
end

class Forward < Rates
  def initialize(amount)
    super # hit
  end
end

class Plain < Rates
  def self.build
    new(1) # hit
  end
end

Plain.new(1) # hit
Sub.new(1)
"#,
        ),
        (
            "other.rb",
            "module Other\n  class Rates\n    def initialize(amount)\n    end\n  end\n\n  Rates.new(1)\nend\n",
        ),
        ("outlet.rb", "Other::Rates.new(1)\n"),
    ],
};

const KOTLIN: Language = Language {
    folder: "kotlin",
    changed: "Rates.kt",
    source: "package demo\n\nopen class Rates {\n    constructor(amount: Int{params}) {\n        println(amount{body})\n    }\n}\n",
    params: ["", ", percent: Int", ", percent: Int = 1"],
    callers: &[
        (
            "Report.kt",
            r#"package app

import demo.Rates
import demo.Rates as Fees

fun show(value: Rates): Rates {
    return Rates(1) // hit
}

val second = Fees(1) // hit
val third = demo.Rates(amount = 1) // hit
val fourth = Rates(1, 2)
val make = ::Rates // hit
val kind = Rates::class

class Sub : Rates(1) // hit

class Deep : Rates {
    constructor() : super(1) // hit
}
"#,
        ),
        ("Near.kt", "package demo\n\nval near = Rates(1) // hit\n"),
        (
            "Star.kt",
            "package app\n\nimport demo.*\n\nval star = Rates(1) // hit\n",
        ),
        (
            "Shop.kt",
            "package shop\n\nclass Rates {\n    constructor(amount: Int) {\n    }\n}\n\nval own = Rates(1)\n",
        ),
        (
            "Outlet.kt",
            "package app\n\nimport shop.Rates\n\nval outlet = Rates(1)\n",
        ),
        ("Far.kt", "package shop\n\nval far = Rates(1)\n"),
    ],
};

const LANGUAGES: [Language; 8] = [
    PYTHON, JAVASCRIPT, TYPESCRIPT, PHP, CSHARP, SWIFT, RUBY, KOTLIN,
];

/// すべての言語のファイルを、言語ごとのフォルダに置いたリポジトリ。
struct Workspace {
    repo: TestRepo,
}

impl Workspace {
    fn new(params: usize) -> Self {
        let workspace = Self {
            repo: TestRepo::new(),
        };
        for (path, source) in callers() {
            let (folder, _) = path.rsplit_once('/').unwrap();
            workspace.repo.create_dir_all(folder);
            workspace.repo.write(&path, source);
        }
        for language in &LANGUAGES {
            let changed = format!("{}/{}", language.folder, language.changed);
            let (folder, _) = changed.rsplit_once('/').unwrap();
            workspace.repo.create_dir_all(folder);
        }
        workspace.change(params, "");
        workspace.repo.init_git();
        workspace.repo.commit_all("base");
        workspace
    }

    /// すべての言語のコンストラクターの引数を、`params` 番目の並びにする。
    fn change(&self, params: usize, body: &str) {
        for language in &LANGUAGES {
            let source = language.source.replace("{params}", language.params[params]);
            let path = format!("{}/{}", language.folder, language.changed);
            self.repo.write(path, source.replace("{body}", body));
        }
    }
}

/// すべての言語の、呼び出す側のファイル。
fn callers() -> Vec<(String, &'static str)> {
    let files = LANGUAGES.iter().flat_map(|language| {
        let callers = language.callers.iter();
        callers.map(|(path, source)| (format!("{}/{path}", language.folder), *source))
    });
    files.collect()
}

/// 印を付けた行。
fn marked<P: AsRef<str>, S: AsRef<str>>(files: &[(P, S)]) -> Vec<String> {
    let mut rows = Vec::new();
    for (path, source) in files {
        let lines = source.as_ref().lines().enumerate();
        let hits = lines.filter(|(_, line)| line.ends_with(HIT));
        rows.extend(hits.map(|(row, _)| format!("{}:{} [Rates]", path.as_ref(), row + 1)));
    }
    rows.sort();
    rows
}

/// `impact` の終了コードと、未解決の行。
fn unresolved(repo: &TestRepo) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut rows: Vec<_> = stderr
        .lines()
        .filter_map(|line| Some(line.trim().strip_prefix("→ ")?.to_owned()))
        .collect();
    rows.sort();
    (output.status.code(), rows)
}

/// `review --hook` の `impacts` の行。
fn hook_impacts(repo: &TestRepo) -> Vec<String> {
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    if output.stderr.is_empty() {
        return Vec::new();
    }
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let groups = json["impacts"].as_array().into_iter().flatten();
    let mut rows: Vec<_> = groups
        .flat_map(|group| group["refs"].as_array().unwrap())
        .map(|site| {
            let symbols = site["s"].as_array().unwrap();
            let symbols: Vec<_> = symbols.iter().map(|s| s.as_str().unwrap()).collect();
            let row = site["ln"].as_u64().unwrap() + 1;
            format!(
                "{}:{row} [{}]",
                site["p"].as_str().unwrap(),
                symbols.join(", ")
            )
        })
        .collect();
    rows.sort();
    if !rows.is_empty() {
        assert_eq!(output.status.code(), Some(1), "{json}");
    }
    rows
}

/// 必須の引数を足すと、引数の足りなくなった生成の呼び出しだけが、クラスの影響に出る。
#[test]
fn impact_reports_constructor_calls_that_lack_a_new_argument() {
    let workspace = Workspace::new(0);
    workspace.change(1, "");
    let hits = marked(&callers());
    assert_eq!(unresolved(&workspace.repo), (Some(1), hits.clone()));
    assert_eq!(hook_impacts(&workspace.repo), hits);
}

/// 今までの呼び出しがそのまま通る変更は、影響に出ない。
#[test]
fn impact_ignores_constructor_changes_that_accept_the_old_calls() {
    let workspace = Workspace::new(0);
    for (params, body) in [(2, ""), (0, " + 1")] {
        workspace.change(params, body);
        assert_eq!(unresolved(&workspace.repo), (Some(0), vec![]), "{body}");
        assert!(hook_impacts(&workspace.repo).is_empty(), "{body}");
    }
}

/// 引数を減らすと、消した引数を渡している呼び出しと、引数の数が分からない呼び出しが出る。
#[test]
fn impact_reports_constructor_calls_with_a_removed_argument() {
    let unknown = ["*values", "**options", "...", "Rates.init)", "::Rates //"];
    let mut expected = Vec::new();
    for (path, source) in callers() {
        // 同じ名前の別のクラスを使うファイルには、引数を 2 つ渡す呼び出しも、印の付いた行も無い。
        let rows = source.lines().enumerate().filter(|(_, line)| {
            let passes_two = line.contains("(1, 2)") || line.contains("(1, percent=2)");
            passes_two || line.ends_with(HIT) && unknown.iter().any(|open| line.contains(open))
        });
        expected.extend(rows.map(|(row, _)| format!("{path}:{} [Rates]", row + 1)));
    }
    expected.sort();
    let workspace = Workspace::new(1);
    workspace.change(0, "");
    assert_eq!(unresolved(&workspace.repo), (Some(1), expected));
}

/// 名前か位置で渡した値が、別の引数に当たるようになった呼び出し。
#[test]
fn impact_follows_constructor_arguments_by_name_and_position() {
    let cases = [
        // 名前を変えると、名前で渡した呼び出しだけが壊れる。
        (
            "amount, scale=1",
            "value, scale=1",
            "Rates(1)\nRates(1, scale=2)\nRates(amount=1)  # hit\nRates(*values)\n",
        ),
        // 途中に足した引数は、位置で渡した値を受け取ってしまう。
        (
            "amount, scale=1",
            "amount, percent=0, scale=1",
            "Rates(1)\nRates(1, scale=2)\nRates(1, 2)  # hit\nRates(*values)  # hit\n",
        ),
        (
            "amount, scale",
            "scale, amount",
            "Rates(1, 2)  # hit\nRates(amount=1, scale=2)\nRates(scale=2, amount=1)\n",
        ),
        // 位置専用と、キーワード専用。
        (
            "amount, scale",
            "amount, /, scale",
            "Rates(1, 2)\nRates(1, scale=2)\nRates(amount=1, scale=2)  # hit\n",
        ),
        (
            "amount, scale=1",
            "amount, *, scale=1",
            "Rates(1)\nRates(1, scale=2)\nRates(1, 2)  # hit\n",
        ),
        // 受け取る数を広げただけの変更。
        (
            "amount, scale",
            "*amounts, scale=1",
            "Rates(1, 2)\nRates(1, scale=2)\nRates(*values)\n",
        ),
        (
            "amount",
            "amount, **options",
            "Rates(1)\nRates(amount=1)\nRates(**options)\n",
        ),
        // 変える前にも通らない呼び出しは、この変更の影響ではない。
        (
            "amount",
            "amount, percent",
            "Rates()\nRates(1, 2, 3)\nRates(price=1)\nRates(1)  # hit\n",
        ),
    ];
    let class = |params| format!("class Rates:\n    def __init__(self, {params}):\n        pass\n");
    assert_changes(cases.map(|(before, after, calls)| [class(before), class(after), calls.into()]));
}

/// 変更前と変更後のモジュールと、`Rates` を呼び出す行の組を、1 つのリポジトリで確かめる。
fn assert_changes<const N: usize>(cases: [[String; 3]; N]) {
    let repo = TestRepo::new();
    let mut reports = Vec::new();
    // 本体の最後の行を消した位置が、ファイルの終わりにならないようにする。
    let module = |source: &str| format!("{source}\n\nprint(1)\n");
    for (number, [before, _, calls]) in cases.iter().enumerate() {
        let path = format!("report{number}.py");
        let source = format!("from rates{number} import Rates\n\n{calls}");
        repo.write(&path, &source);
        repo.write(format!("rates{number}.py"), module(before));
        reports.push((path, source));
    }
    repo.init_git();
    repo.commit_all("before");
    for (number, [_, after, _]) in cases.iter().enumerate() {
        repo.write(format!("rates{number}.py"), module(after));
    }
    let hits = marked(&reports);
    assert_eq!(unresolved(&repo), (Some(1), hits.clone()));
    assert_eq!(hook_impacts(&repo), hits);
}

/// `@dataclass` のフィールドを変えると、作られる `__init__` の引数が変わる。
#[test]
fn impact_reads_dataclass_fields_as_constructor_arguments() {
    let import = "from dataclasses import dataclass, field\n\n\n";
    let class = "@dataclass\nclass Rates:\n    amount: int\n    percent: int\n";
    let cases = [
        // 必須のフィールドの追加・削除・並べ替え。
        (
            class.to_owned(),
            format!("{class}    tax: int\n"),
            "Rates(1, 2)  # hit\nRates(amount=1, percent=2)  # hit\nRates(1, 2, 3)\nprint(Rates)\n",
        ),
        // 最後のフィールドを消した位置は、クラスの範囲の外になる。
        (
            class.to_owned(),
            class.replace("    percent: int\n", ""),
            "Rates(1, 2)  # hit\nRates(1, percent=2)  # hit\nRates(1)\n",
        ),
        (
            format!("{class}\n    # 税率。\n    tax: int\n"),
            class.to_owned(),
            "Rates(1, 2, 3)  # hit\nRates(1, 2)\n",
        ),
        (
            class.to_owned(),
            class.replace(
                "    amount: int\n    percent: int\n",
                "    percent: int\n    amount: int\n",
            ),
            "Rates(1, 2)  # hit\nRates(amount=1, percent=2)\n",
        ),
        // 既定値のあるフィールドと、`__init__` に現れないフィールド。
        (
            class.to_owned(),
            format!(
                "{class}    tax: int = 0\n    tags: list = field(default_factory=list)\n    total: int = field(init=False)\n    count: ClassVar[int]\n"
            ),
            "Rates(1, 2)\n",
        ),
        (
            class.to_owned(),
            format!("{class}    tax: int = field(repr=False)\n"),
            "Rates(1, 2)  # hit\n",
        ),
        // 基底のフィールドが先に並ぶ。
        (
            format!("{class}\n\n@dataclass\nclass Fees(Rates):\n    tax: int\n"),
            format!("{class}    scale: int\n\n\n@dataclass\nclass Fees(Rates):\n    tax: int\n"),
            "Rates(1, 2)  # hit\n",
        ),
        // `__init__` を作らない・自分で書いたクラス。
        (
            class.replace("@dataclass", "@dataclass(init=False)"),
            class.replace("@dataclass", "@dataclass(init=False)") + "    tax: int\n",
            "Rates()\nRates(1, 2)\n",
        ),
        (
            format!("{class}\n    def __init__(self, amount):\n        self.amount = amount\n"),
            format!(
                "{class}    tax: int\n\n    def __init__(self, amount):\n        self.amount = amount\n"
            ),
            "Rates(1)\n",
        ),
        // dataclass を別の所から取り込んだクラスは、フィールドから `__init__` を作るとは限らない。
        (
            format!("from models import dataclass\n\n\n{class}"),
            format!("from models import dataclass\n\n\n{class}    tax: int\n"),
            "Rates(1, 2)\n",
        ),
        // 同じ引数を受け取る `__init__` を dataclass に置き換える変更。
        (
            "class Rates:\n    def __init__(self, amount, percent):\n        self.amount = amount\n"
                .to_owned(),
            class.to_owned(),
            "Rates(1, 2)\nRates(amount=1, percent=2)\nRates(*values)\n",
        ),
    ];
    assert_changes(cases.map(|(before, after, calls)| {
        let module = |source: String| match source.starts_with("from ") {
            true => source,
            false => format!("{import}{source}"),
        };
        [module(before), module(after), calls.into()]
    }));
}

/// コンストラクターを消した変更と、書き足した変更。
#[test]
fn impact_follows_removed_and_added_constructors() {
    let init = "    def __init__(self, amount):\n        self.amount = amount\n";
    let plain = "class Rates:\n    scale = 1\n";
    let base = "class Base:\n    scale = 1\n\n\n";
    let imported = "from base import Base\n\n\n";
    assert_changes([
        // クラスの最後にあった `__init__` を消した位置は、クラスの範囲の外になる。
        [
            format!("{plain}\n{init}"),
            plain.to_owned(),
            "Rates(1)  # hit\nRates()\n".to_owned(),
        ],
        // 書いていなかったクラスは、引数なしで作れなくなる。
        [
            plain.to_owned(),
            format!("{plain}\n{init}"),
            "Rates(1)\nRates()  # hit\n".to_owned(),
        ],
        // 同じファイルの基底に移した変更。
        [
            format!("{base}class Rates(Base):\n{init}"),
            format!("class Base:\n{init}\n\nclass Rates(Base):\n    scale = 1\n"),
            "Rates(1)\nRates()\n".to_owned(),
        ],
        // 別のファイルの基底に移したら、受け取る引数が分からない。
        [
            format!("{imported}class Rates(Base):\n{init}"),
            format!("{imported}class Rates(Base):\n    pass\n"),
            "Rates(1)  # hit\nRates()\n".to_owned(),
        ],
    ]);
}

/// 継承したコンストラクターを変えると、書いた基底の影響として出る。
#[test]
fn impact_reports_calls_that_inherit_the_changed_constructor() {
    let repo = TestRepo::new();
    let write = |params: &str| {
        repo.write(
            "rates.py",
            format!(
                "class Base:\n    def __init__(self, {params}):\n        pass\n\n\nclass Rates(Base):\n    pass\n"
            ),
        );
    };
    write("amount");
    repo.write(
        "report.py",
        "from rates import Rates\n\nRates(1)\nprint(Rates)\n",
    );
    repo.init_git();
    repo.commit_all("base");
    write("amount, percent");
    let rows = vec!["report.py:3 [Base]".to_owned()];
    assert_eq!(unresolved(&repo), (Some(1), rows.clone()));
    assert_eq!(hook_impacts(&repo), rows);
}

/// 型のある言語では、引数の型だけの変更も関数と同じく影響に出る。
#[test]
fn impact_treats_constructor_parameter_types_like_function_parameters() {
    let cases = [
        (
            "rates.ts",
            "export class Rates {\n  constructor(amount: number) {}\n}\n",
            ["number", "string"],
            "report.ts",
            "import { Rates } from './rates';\n\nexport const rates = new Rates(1);\n",
        ),
        (
            "Rates.php",
            "<?php\nclass Rates\n{\n    public function __construct(int $amount) {}\n}\n",
            ["int", "string"],
            "report.php",
            "<?php\n\n$rates = new Rates(1);\n",
        ),
        (
            "Rates.cs",
            "public class Rates\n{\n    public Rates(int amount)\n    {\n    }\n}\n",
            ["int", "string"],
            "Report.cs",
            "public class Report\n{\n    Rates rates = new Rates(1);\n}\n",
        ),
        (
            "Rates.swift",
            "class Rates {\n    init(_ amount: Int) {}\n}\n",
            ["Int", "String"],
            "Report.swift",
            "\n\nlet rates = Rates(1)\n",
        ),
        (
            "Rates.kt",
            "class Rates {\n    constructor(amount: Int) {}\n}\n",
            ["Int", "String"],
            "Report.kt",
            "\n\nval rates = Rates(1)\n",
        ),
    ];
    let repo = TestRepo::new();
    for (changed, source, _, report, call) in cases {
        repo.write(changed, source);
        repo.write(report, call);
    }
    repo.init_git();
    repo.commit_all("base");
    for (changed, source, [before, after], ..) in cases {
        repo.write(changed, source.replace(before, after));
    }
    let mut rows = cases.map(|(.., report, _)| format!("{report}:3 [Rates]"));
    rows.sort();
    assert_eq!(unresolved(&repo), (Some(1), rows.to_vec()));
    assert_eq!(hook_impacts(&repo), rows);
    // 同じ差分で直した呼び出しは、解決済みになる。
    for (.., report, call) in cases {
        repo.write(report, call.replace("(1)", "(\"1\")"));
    }
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    assert!(hook_impacts(&repo).is_empty());
}

/// PHP の `parent::__construct` も、変更したクラスを継承し、引数の合わなくなったものだけが出る。
#[test]
fn impact_checks_arguments_of_php_parent_constructors() {
    let repo = TestRepo::new();
    let write = |params: &str| {
        repo.write(
            "Rates.php",
            format!("<?php\nclass Rates\n{{\n    public function __construct({params}) {{}}\n}}\n"),
        );
    };
    write("$amount");
    for (name, base) in [("Sub", "Rates"), ("Report", "Exception")] {
        repo.write(
            format!("{name}.php"),
            format!(
                "<?php\nclass {name} extends {base}\n{{\n    public function __construct()\n    {{\n        parent::__construct(1);\n    }}\n}}\n"
            ),
        );
    }
    repo.init_git();
    repo.commit_all("base");
    write("$amount, $percent = 1");
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    write("$amount, $percent");
    let rows = vec!["Sub.php:6 [Rates]".to_owned()];
    assert_eq!(unresolved(&repo), (Some(1), rows.clone()));
    assert_eq!(hook_impacts(&repo), rows);
}

#[test]
fn csharp_record_deconstruction_finds_fields_declared_after_use() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("Rect.cs", "public record Rect(int W, int H);\n");
    let caller = "class Canvas {\n    void Draw() { var (w, h) = box; }\n    Rect box;\n}\n";
    repo.write("Canvas.cs", caller);
    repo.commit_all("before");
    repo.write("Rect.cs", "public record Rect(int W, int H, int Page);\n");
    let rows = vec!["Canvas.cs:2 [Rect]".to_owned()];
    assert_eq!(unresolved(&repo), (Some(1), rows.clone()));
    assert_eq!(hook_impacts(&repo), rows);
    repo.stage_all();
    repo.write("Canvas.cs", caller.replace("(w, h)", "(w, h, _)"));
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    assert!(hook_impacts(&repo).is_empty());
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--staged", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{json}");
    assert_eq!(json["impacts"][0]["refs"][0]["ln"], 1, "{json}");
    assert_eq!(json["api"]["mod"][0]["n"], "Rect", "{json}");
}

/// 拡張メソッドで分解が通っても、公開 record の契約変更は残す。
#[test]
fn impact_preserves_csharp_deconstruction_with_unique_extension() {
    let repo = TestRepo::new();
    let write = |first: &str, param: &str, arg: &str, body: &str| {
        repo.write(
            "Rect.cs",
            format!(
                "public record Rect({first}, int H{param}){body}\n\
                 public static class Shapes {{\n\
                     public static void Deconstruct(this Rect r, out int w, out int h) {{ w = r.W; h = r.H; }}\n\
                 }}\n"
            ),
        );
        repo.write(
            "Canvas.cs",
            format!(
                "public class Canvas {{\n\
                     public void Draw() {{\n\
                         var box = new Rect(4, 6{arg});\n\
                         var (w, h) = box;\n\
                     }}\n\
                 }}\n"
            ),
        );
    };
    write("int W", "", "", ";");
    repo.init_git();
    repo.commit_all("base");
    write("int W", ", int Page", ", 2", ";");
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    assert!(hook_impacts(&repo).is_empty());
    let review = repo.run_json("review", &["--git"]);
    assert_eq!(
        review["api_changes"]["modified"][0]["name"], "Rect",
        "{review}"
    );

    // 別名で書いた候補や読めない宣言があれば、一意とは言えない。
    for possible in [
        "using Box = Rect; public static class More { public static void Deconstruct(this Box r, out int a, out int b) => (a, b) = (r.W, r.H); }",
        "public static class More { public static void Deconstruct(this Rect r,",
    ] {
        repo.write("Possible.cs", possible);
        assert_eq!(
            unresolved(&repo),
            (Some(1), vec!["Canvas.cs:4 [Rect]".to_owned()]),
            "{possible}"
        );
    }
    repo.remove_file("Possible.cs");

    write("int W", ", int Page", "", ";");
    assert_eq!(
        unresolved(&repo),
        (Some(1), vec!["Canvas.cs:3 [Rect]".to_owned()])
    );

    // 同じ個数のインスタンスメソッドや、参照していたプロパティの変更も確かめる。
    for (first, body) in [
        (
            "int W",
            "{ public void Deconstruct(out int w, out long h) => (w, h) = (W, H); }",
        ),
        ("long W", ";"),
        ("int Width", ";"),
    ] {
        write(first, ", int Page", ", 2", body);
        let rows = unresolved(&repo).1;
        assert!(
            rows.iter().any(|row| row == "Canvas.cs:4 [Rect]"),
            "{first} {body}: {rows:?}"
        );
    }
}

#[test]
fn csharp_deconstruction_extensions_require_an_exact_match() {
    let repo = TestRepo::new();
    let extension = r#"public static class Shapes {
        public static void Deconstruct(this Rates r, out int a, out int b) => (a, b) = (r.A, r.B);
    }"#;
    let cases = [
        ("Available", extension.to_owned(), false),
        ("Missing", String::new(), true),
        ("Separate", String::new(), true),
        (
            "Internal",
            extension.replace("public static class", "static class"),
            true,
        ),
        (
            "OtherType",
            extension.replace("this Rates", "this Other.Rates"),
            true,
        ),
        (
            "Outside",
            format!("namespace Nested {{ {extension} }}"),
            true,
        ),
        (
            "Different",
            extension.replace("out int b", "out long b"),
            true,
        ),
        ("Ordinary", extension.replace("this Rates", "Rates"), true),
        ("ByValue", extension.replace("out int b", "int b"), true),
        (
            "Generic",
            extension.replace("Deconstruct(", "Deconstruct<T>("),
            true,
        ),
        (
            "Private",
            extension.replace("public static void", "private static void"),
            true,
        ),
        ("Competing", extension.to_owned(), true),
        ("Overloaded", extension.to_owned(), true),
    ];
    repo.create_dir_all("OtherProject");
    repo.write("App.csproj", r#"<Project Sdk="Microsoft.NET.Sdk"><ItemGroup><Compile Remove="OtherProject/**/*.cs" /></ItemGroup></Project>"#);
    repo.write(
        "OtherProject/Other.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk" />"#,
    );
    repo.write(
        "OtherProject/Shapes.cs",
        format!("namespace Separate; {extension}\n"),
    );
    repo.write(
        "Other.cs",
        "namespace Other; public record Rates(int A, int B);\n",
    );
    repo.write(
        "Conflict.cs",
        format!(
            "namespace Competing {{ {} }}\nnamespace Overloaded {{ {} }}\n",
            extension.replace("Shapes", "More"),
            extension
                .replace("Shapes", "More")
                .replace("out int b", "out long b")
        ),
    );
    let outside = "namespace Consumer; class Consumer { void Read(Available.Rates r) {\nvar (x, y) = r; // hit\n} }\n";
    let direct = r#"namespace Available; class Direct { void Read(global::Available.Rates r) {
r.Deconstruct(out int a, out int b);
r.Deconstruct(A: out var x, B: out var y); // hit
_ = r switch { (var i, var j) => i, _ => 0 };
_ = r switch { (A: var l, B: var m) => l, _ => 0 }; // hit
} }
"#;
    repo.write("Consumer.cs", outside);
    repo.write("Direct.cs", direct);
    let mut reports = vec![
        ("Consumer.cs".to_owned(), outside.to_owned()),
        ("Direct.cs".to_owned(), direct.to_owned()),
    ];
    let write = |name: &str, methods: &str, extra: &str| {
        repo.write(
            format!("{name}.cs"),
            format!(
                "namespace {name} {{\npublic record Rates(int A, int B{extra});\n{methods}\n}}\n"
            ),
        );
    };
    for (name, methods, broken) in &cases {
        write(name, methods, "");
        let mark = if *broken { "// hit" } else { "" };
        let path = format!("{name}Report.cs");
        let source = format!(
            "namespace {name}; class Report {{ void Read(global::{name}.Rates r) {{\nvar (x, y) = r; {mark}\n}} }}\n"
        );
        repo.write(&path, &source);
        reports.push((path, source));
    }
    repo.init_git();
    repo.commit_all("base");
    for (name, methods, _) in cases {
        write(name, &methods, ", int C");
    }
    let hits = marked(&reports);
    assert_eq!(unresolved(&repo), (Some(1), hits.clone()));
    assert_eq!(hook_impacts(&repo), hits);
}

/// オーバーロードのうち、変えたものを使う呼び出しだけが出る。
#[test]
fn impact_checks_only_the_changed_constructor_overload() {
    let repo = TestRepo::new();
    let write = |params: &str| {
        repo.write(
            "Rates.cs",
            format!(
                "public class Rates\n{{\n    public Rates() {{ }}\n    public Rates({params}) {{ }}\n    private Rates(int a, int b, int c, int d) {{ }}\n}}\n"
            ),
        );
    };
    write("int amount, int percent");
    repo.write(
        "Report.cs",
        "public class Report\n{\n    Rates none = new Rates();\n    Rates two = new Rates(1, 2);\n    Rates three = new Rates(1, 2, 3);\n    Rates four = new Rates(1, 2, 3, 4);\n}\n\npublic class Sub : Rates\n{\n    public Sub() { }\n}\n",
    );
    repo.init_git();
    repo.commit_all("base");
    write("int amount, int percent, int tax");
    assert_eq!(
        unresolved(&repo),
        (Some(1), vec!["Report.cs:4 [Rates]".to_owned()])
    );
    // 引数の無いコンストラクターを消すと、書かずに呼ぶ `base()` も壊れる。
    repo.write(
        "Rates.cs",
        "public class Rates\n{\n    public Rates(int amount, int percent) { }\n    private Rates(int a, int b, int c, int d) { }\n}\n",
    );
    assert_eq!(
        unresolved(&repo),
        (
            Some(1),
            vec![
                "Report.cs:11 [Rates]".to_owned(),
                "Report.cs:3 [Rates]".to_owned(),
            ]
        )
    );
}

/// `context` には、変えたファイルの中の生成の呼び出しと、呼び出した関数の名前も出る。
#[test]
fn context_lists_constructor_calls_with_the_class_name() {
    let repo = TestRepo::new();
    let write = |params: &str| {
        repo.write(
            "rates.py",
            format!(
                "class Rates:\n    def __init__(self, {params}):\n        pass\n\n    @classmethod\n    def default(cls):\n        return cls(1)\n\n\ndef make():\n    return Rates(1)\n"
            ),
        );
    };
    write("amount");
    repo.write(
        "report.py",
        "from rates import Rates\n\n\ndef show():\n    return Rates(1)\n",
    );
    repo.init_git();
    repo.commit_all("base");
    write("amount, percent");
    let context = repo.run_json("context", &["--git"]);
    let callers: Vec<_> = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|caller| {
            (
                caller["path"].as_str().unwrap(),
                caller["line"].as_u64().unwrap(),
                caller["name"].as_str().unwrap(),
                caller["symbols"].clone(),
            )
        })
        .collect();
    let symbols = serde_json::json!(["Rates"]);
    assert_eq!(
        callers,
        [
            ("rates.py", 6, "default", symbols.clone()),
            ("rates.py", 10, "make", symbols.clone()),
            ("report.py", 4, "show", symbols),
        ],
        "{context}"
    );
}

/// 変更したファイルを取り込むと確かめられない JavaScript の名前は、クラスの参照と同じ低確信度にする。
#[test]
fn unproven_javascript_constructor_calls_have_low_confidence() {
    let repo = TestRepo::new();
    let write = |params: &str| {
        repo.write(
            "rates.js",
            format!("export class Rates {{\n  constructor({params}) {{}}\n}}\n"),
        );
    };
    write("amount");
    repo.write("global.js", "new Rates(1);\n");
    repo.write(
        "package.js",
        "const Rates = require('demo');\n\nnew Rates(1);\n",
    );
    repo.init_git();
    repo.commit_all("base");
    write("amount, percent");
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    let context = repo.run_json("context", &["--git"]);
    let change = &context["changes"][0];
    assert!(change["impacted_callers"].is_null(), "{context}");
    let callers = change["low_confidence_callers"].as_array().unwrap();
    let paths: Vec<_> = callers.iter().map(|caller| &caller["path"]).collect();
    assert_eq!(paths, ["global.js", "package.js"]);
}

#[test]
fn impact_keeps_record_deconstruction_on_an_edited_line() {
    let repo = TestRepo::new();
    repo.write("Rect.cs", "public record Rect(int W, int H);\n");
    let caller = r#"public class Canvas {
    public void Draw() {
        var (w, h) = new Rect(4, 6);
        var box = new Rect(4, 6);
        var (x, y) = box;
    }
}
"#;
    repo.write("Canvas.cs", caller);
    repo.init_git();
    repo.commit_all("two outputs");
    repo.write("Rect.cs", "public record Rect(int W, int H, int Page);\n");
    let stale = caller.replace("Rect(4, 6)", "Rect(4, 6, 2)");
    repo.write("Canvas.cs", &stale);
    let rows = vec![
        "Canvas.cs:3 [Rect]".to_owned(),
        "Canvas.cs:5 [Rect]".to_owned(),
    ];
    assert_eq!(unresolved(&repo), (Some(1), rows.clone()));
    assert_eq!(hook_impacts(&repo), rows);

    repo.stage_all();
    let staged = |args: &[&str]| {
        cargo_bin()
            .args(args)
            .args(["--git", "--staged", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap()
    };
    let impact = staged(&["impact"]);
    let stderr = String::from_utf8_lossy(&impact.stderr);
    assert_eq!(impact.status.code(), Some(1), "{stderr}");
    assert!(rows.iter().all(|row| stderr.contains(row)), "{stderr}");

    let fixed = stale
        .replace("(w, h)", "(w, h, _)")
        .replace("(x, y)", "(x, y, _)");
    repo.write("Canvas.cs", fixed);
    let hook = staged(&["review", "--hook"]);
    let json: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
    let refs = &json["impacts"][0]["refs"];
    assert_eq!(hook.status.code(), Some(1), "{json}");
    assert_eq!(refs[0]["p"], "Canvas.cs", "{json}");
    assert_eq!(refs[0]["ln"], 2, "{json}");
    assert_eq!(refs[1]["ln"], 4, "{json}");
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    assert!(hook_impacts(&repo).is_empty());
    repo.stage_all();
    assert!(staged(&["impact"]).status.success());
}
