//! 同じ名前のメソッドと関数が、変えた型や package とつながらない別の所にある変更。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::support::{TestRepo, cargo_bin};

/// 変えたメソッドが入る区分。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    /// 呼び出しを全部直してある。
    Closed,
    /// 直していないかもしれない。
    Open,
}

/// 例 1 つ。`#` は、例ごとに違う数に置き換える。
struct Case {
    label: &'static str,
    verdict: Verdict,
    /// 変えるファイル。パスの拡張子と、変える前後の内容。
    changed: &'static [(&'static str, &'static str, &'static str)],
    /// 変えないファイル。
    same: &'static [(&'static str, &'static str)],
}

use Verdict::{Closed, Open};

const TS_CACHE: (&str, &str, &str) = (
    "cache.ts",
    "export class Cache# {\n  put#(a: number): number {\n    return a;\n  }\n}\n",
    "export class Cache# {\n  put#(a: number, b: number): number {\n    return a + b;\n  }\n}\n",
);
const TS_RUN: (&str, &str, &str) = (
    "run.ts",
    "import { Cache# } from './cache';\n\nconsole.log(new Cache#().put#(1));\n",
    "import { Cache# } from './cache';\n\nconsole.log(new Cache#().put#(1, 2));\n",
);
const TS_LOG: (&str, &str) = (
    "log.ts",
    "export class Log# {\n  put#(a: number): number {\n    return a;\n  }\n}\n",
);
const KT_CACHE: (&str, &str, &str) = (
    "Cache#.kt",
    "open class Cache# {\n    fun put#(a: Int): Int = a\n}\n",
    "open class Cache# {\n    fun put#(a: Int, b: Int): Int = a + b\n}\n",
);
const KT_RUN: (&str, &str, &str) = (
    "Run#.kt",
    "val run# = Cache#().put#(1)\n",
    "val run# = Cache#().put#(1, 2)\n",
);
const KT_LOG: (&str, &str) = (
    "Log#.kt",
    "class Log# {\n    fun put#(a: Int): Int = a\n}\n",
);
const RB_CACHE: (&str, &str, &str) = (
    "cache.rb",
    "class Cache#\n  def put#(a)\n    a\n  end\nend\n",
    "class Cache#\n  def put#(a, b)\n    a + b\n  end\nend\n",
);
const RB_RUN: (&str, &str, &str) = ("run.rb", "Cache#.new.put#(1)\n", "Cache#.new.put#(1, 2)\n");
const GO_CACHE: (&str, &str, &str) = (
    "cache.go",
    "package p#\n\ntype Cache# struct{}\n\nfunc (c *Cache#) Put#(a int) int { return a }\n",
    "package p#\n\ntype Cache# struct{}\n\nfunc (c *Cache#) Put#(a int, b int) int { return a + b }\n",
);
const GO_RUN: (&str, &str, &str) = (
    "run.go",
    "package p#\n\nvar run# = (&Cache#{}).Put#(1)\n",
    "package p#\n\nvar run# = (&Cache#{}).Put#(1, 2)\n",
);
const GO_LOG: (&str, &str) = (
    "log.go",
    "package p#\n\ntype Log# struct{}\n\nfunc (l *Log#) Put#(a int) int { return a }\n",
);
const GO_FUNCTION: (&str, &str, &str) = (
    "alpha/run.go",
    "package alpha\n\nfunc Run#(a int) int { return a }\n",
    "package alpha\n\nfunc Run#(a int, b int) int { return a + b }\n",
);
const GO_FUNCTION_USE: (&str, &str, &str) = (
    "app/use.go",
    "package app\n\nimport \"example.com/shop/c#/alpha\"\n\nvar use# = alpha.Run#(1)\n",
    "package app\n\nimport \"example.com/shop/c#/alpha\"\n\nvar use# = alpha.Run#(1, 2)\n",
);
const GO_OTHER_FUNCTION: (&str, &str) = (
    "beta/run.go",
    "package beta\n\nfunc Run#(a int) int { return a }\n\nvar own# = Run#(1)\n",
);

/// 引数を足したメソッドか関数。
const CHANGED: &[Case] = &[
    Case {
        label: "TypeScript: 別のクラスを作って入れた定数と、this のフィールド",
        verdict: Closed,
        changed: &[TS_CACHE, TS_RUN],
        same: &[
            TS_LOG,
            (
                "audit.ts",
                "import { Cache# } from './cache';\nimport { Log# } from './log';\n\nexport class Audit# {\n  private readonly log = new Log#();\n\n  run(cache: Cache#): number {\n    console.log(cache);\n    const log = new Log#();\n    return log.put#(1) + this.log.put#(2);\n  }\n}\n",
            ),
        ],
    },
    Case {
        label: "TypeScript: 同じ形の別の型の値も入る、書いた型だけの引数",
        verdict: Open,
        changed: &[TS_CACHE, TS_RUN],
        same: &[
            TS_LOG,
            (
                "audit.ts",
                "import { Log# } from './log';\n\nexport const audit# = (log: Log#): number => log.put#(1);\n",
            ),
        ],
    },
    Case {
        label: "TypeScript: 入れ直した変数",
        verdict: Open,
        changed: &[TS_CACHE, TS_RUN],
        same: &[
            TS_LOG,
            (
                "audit.ts",
                "import { Log# } from './log';\n\nexport function audit#(other: any): number {\n  let log = new Log#();\n  log = other;\n  return log.put#(1);\n}\n",
            ),
        ],
    },
    Case {
        label: "TypeScript: 別の名前で取り込んだ、変えたクラス",
        verdict: Open,
        changed: &[TS_CACHE, TS_RUN],
        same: &[
            TS_LOG,
            (
                "audit.ts",
                "import { Cache# as Log# } from './cache';\n\nexport const audit# = new Log#().put#(1);\n",
            ),
        ],
    },
    Case {
        label: "TypeScript: 変えたクラスの孫",
        verdict: Open,
        changed: &[TS_CACHE, TS_RUN],
        same: &[
            (
                "middle.ts",
                "import { Cache# } from './cache';\n\nexport class Middle# extends Cache# {}\n",
            ),
            (
                "log.ts",
                "import { Middle# } from './middle';\n\nexport class Log# extends Middle# {\n  put#(a: number): number {\n    return a;\n  }\n}\n",
            ),
        ],
    },
    Case {
        label: "TypeScript: 代わりに渡す型",
        verdict: Open,
        changed: &[TS_CACHE, TS_RUN],
        same: &[(
            "fake.ts",
            "export class FakeCache# {\n  put#(a: number): number {\n    return a;\n  }\n}\n",
        )],
    },
    Case {
        label: "Kotlin: 型を書いた引数とフィールド、自分の呼び出し",
        verdict: Closed,
        changed: &[KT_CACHE, KT_RUN],
        same: &[
            (
                "Log#.kt",
                "class Log# {\n    fun put#(a: Int): Int = a\n\n    fun twice(): Int = put#(1) + this.put#(2)\n}\n",
            ),
            (
                "Audit#.kt",
                "class Audit#(private val log: Log#, val cache: Cache#) {\n    fun run(other: Log#?): Int {\n        val made = Log#()\n        return log.put#(1) + other!!.put#(2) + made.put#(3)\n    }\n}\n",
            ),
        ],
    },
    Case {
        label: "Kotlin: ラムダの引数と同じ綴りの、変えたクラスのフィールド",
        verdict: Open,
        changed: &[KT_CACHE, KT_RUN],
        same: &[
            KT_LOG,
            (
                "Audit#.kt",
                "class Audit#(private val log: Cache#) {\n    fun run(logs: List<Log#>): Int {\n        logs.forEach { log: Log# -> println(log) }\n        return log.put#(1)\n    }\n}\n",
            ),
        ],
    },
    Case {
        label: "Kotlin: 変えたクラスを指す型引数",
        verdict: Open,
        changed: &[KT_CACHE, KT_RUN],
        same: &[
            KT_LOG,
            (
                "Audit#.kt",
                "fun <Log# : Cache#> audit#(log: Log#): Int = log.put#(1)\n",
            ),
        ],
    },
    Case {
        label: "Kotlin: 型の別名",
        verdict: Open,
        changed: &[KT_CACHE, KT_RUN],
        same: &[
            KT_LOG,
            ("Alias#.kt", "typealias Journal# = Cache#\n"),
            (
                "Audit#.kt",
                "fun audit#(log: Journal#): Int = log.put#(1)\n",
            ),
        ],
    },
    Case {
        label: "Kotlin: 両方を継承する無名の型",
        verdict: Open,
        changed: &[KT_CACHE, KT_RUN],
        same: &[(
            "Store#.kt",
            "interface Store# {\n    fun put#(a: Int): Int\n}\n\nval both#: Store# = object : Cache#(), Store# {}\n\nfun audit#(store: Store#): Int = store.put#(1)\n",
        )],
    },
    Case {
        label: "C#: フィールド・プロパティ・null 条件・パターン変数",
        verdict: Closed,
        changed: &[
            (
                "Cache#.cs",
                "public class Cache#\n{\n    public int Put#(int a) => a;\n}\n",
                "public class Cache#\n{\n    public int Put#(int a, int b) => a + b;\n}\n",
            ),
            (
                "Run#.cs",
                "public static class Run#\n{\n    public static int Value = new Cache#().Put#(1);\n}\n",
                "public static class Run#\n{\n    public static int Value = new Cache#().Put#(1, 2);\n}\n",
            ),
        ],
        same: &[
            (
                "Log#.cs",
                "public class Log#\n{\n    public int Put#(int a) => a;\n}\n",
            ),
            (
                "Audit#.cs",
                "public class Audit#\n{\n    private readonly Log# _log = new Log#();\n    public Log# Journal { get; set; }\n\n    public int Check(object value, Cache# cache)\n    {\n        var made = new Log#();\n        return _log.Put#(1) + (_log?.Put#(2) ?? 0) + this._log.Put#(3) + Journal.Put#(4) + made.Put#(5)\n            + (value is Log# found ? found.Put#(6) : 0);\n    }\n}\n",
            ),
        ],
    },
    Case {
        label: "C#: 継承したかもしれないプロパティ",
        verdict: Open,
        changed: &[
            (
                "Cache#.cs",
                "public class Cache#\n{\n    public int Put#(int a) => a;\n}\n",
                "public class Cache#\n{\n    public int Put#(int a, int b) => a + b;\n}\n",
            ),
            (
                "Run#.cs",
                "public static class Run#\n{\n    public static int Value = new Cache#().Put#(1);\n}\n",
                "public static class Run#\n{\n    public static int Value = new Cache#().Put#(1, 2);\n}\n",
            ),
        ],
        same: &[
            (
                "Log#.cs",
                "public class Log#\n{\n    public int Put#(int a) => a;\n}\n",
            ),
            (
                "Audit#.cs",
                "public class Base#\n{\n    protected Cache# Log# = new Cache#();\n}\n\npublic class Audit# : Base#\n{\n    public int Check() => Log#.Put#(1);\n}\n",
            ),
        ],
    },
    Case {
        label: "Swift: プロパティと、省略できる引数",
        verdict: Closed,
        changed: &[
            (
                "Cache#.swift",
                "open class Cache# {\n    open func put#(_ a: Int) -> Int { return a }\n}\n",
                "open class Cache# {\n    open func put#(_ a: Int, _ b: Int) -> Int { return a + b }\n}\n",
            ),
            (
                "Run#.swift",
                "let run# = Cache#().put#(1)\n",
                "let run# = Cache#().put#(1, 2)\n",
            ),
        ],
        same: &[(
            "Log#.swift",
            "public final class Log# {\n    public func put#(_ a: Int) -> Int { return a }\n}\n\nfinal class Audit# {\n    private let log = Log#()\n\n    func check(_ other: Log#?, _ cache: Cache#) -> Int {\n        return log.put#(1) + (other?.put#(2) ?? 0) + self.log.put#(3)\n    }\n}\n",
        )],
    },
    Case {
        label: "Swift: 後から準拠した protocol",
        verdict: Open,
        changed: &[
            (
                "Cache#.swift",
                "open class Cache# {\n    open func put#(_ a: Int) -> Int { return a }\n}\n",
                "open class Cache# {\n    open func put#(_ a: Int, _ b: Int) -> Int { return a + b }\n}\n",
            ),
            (
                "Run#.swift",
                "let run# = Cache#().put#(1)\n",
                "let run# = Cache#().put#(1, 2)\n",
            ),
        ],
        same: &[(
            "Store#.swift",
            "public protocol Store# {\n    func put#(_ a: Int) -> Int\n}\n\nextension Cache#: Store# {}\n",
        )],
    },
    Case {
        label: "PHP: 型を書いた引数・プロパティと、new を入れた変数",
        verdict: Closed,
        changed: &[
            (
                "Cache#.php",
                "<?php\n\nclass Cache#\n{\n    public function put#($a)\n    {\n        return $a;\n    }\n}\n",
                "<?php\n\nclass Cache#\n{\n    public function put#($a, $b)\n    {\n        return $a + $b;\n    }\n}\n",
            ),
            (
                "run.php",
                "<?php\n\necho (new Cache#())->put#(1);\n",
                "<?php\n\necho (new Cache#())->put#(1, 2);\n",
            ),
        ],
        same: &[(
            "Log#.php",
            "<?php\n\nclass Log#\n{\n    public function put#($a)\n    {\n        return $a;\n    }\n}\n\nclass Audit#\n{\n    private Log# $log;\n\n    public function check(Log# $other, Cache# $cache)\n    {\n        $made = new Log#();\n        return $this->log->put#(1) + $other->put#(2) + $made->put#(3);\n    }\n}\n",
        )],
    },
    Case {
        label: "PHP: class_alias で付けた名前",
        verdict: Open,
        changed: &[
            (
                "Cache#.php",
                "<?php\n\nclass Cache#\n{\n    public function put#($a)\n    {\n        return $a;\n    }\n}\n",
                "<?php\n\nclass Cache#\n{\n    public function put#($a, $b)\n    {\n        return $a + $b;\n    }\n}\n",
            ),
            (
                "run.php",
                "<?php\n\necho (new Cache#())->put#(1);\n",
                "<?php\n\necho (new Cache#())->put#(1, 2);\n",
            ),
        ],
        same: &[(
            "Log#.php",
            "<?php\n\nclass_alias('Cache#', 'Journal#');\n\nclass Log#\n{\n    public function put#($a)\n    {\n        return $a;\n    }\n}\n\nfunction audit#(Journal# $log)\n{\n    return $log->put#(1);\n}\n",
        )],
    },
    Case {
        label: "Java: 継承のある別のクラス",
        verdict: Closed,
        changed: &[
            (
                "Cache#.java",
                "public class Cache# {\n    public int put#(int a) {\n        return a;\n    }\n}\n",
                "public class Cache# {\n    public int put#(int a, int b) {\n        return a + b;\n    }\n}\n",
            ),
            (
                "Run#.java",
                "public class Run# {\n    int value = new Cache#().put#(1);\n}\n",
                "public class Run# {\n    int value = new Cache#().put#(1, 2);\n}\n",
            ),
        ],
        same: &[(
            "Log#.java",
            "public class Log# extends Base# {\n    public int put#(int a) {\n        return a;\n    }\n}\n\nclass Base# {\n}\n\nclass Audit# extends Base# {\n    private final Log# log = new Log#();\n\n    int check(Object value, Cache# cache) {\n        return log.put#(1) + (value instanceof Log# found ? found.put#(2) : 0);\n    }\n}\n",
        )],
    },
    Case {
        label: "Ruby: 別のクラスの定義と、その中の呼び出し",
        verdict: Closed,
        changed: &[RB_CACHE, RB_RUN],
        same: &[(
            "log.rb",
            "class Base#\n  def put#(a)\n    a\n  end\nend\n\nclass Log# < Base#\n  before_action :put#\n\n  def show(values)\n    values.each { |value| put#(value) }\n    self.put#(1)\n  end\nend\n",
        )],
    },
    Case {
        label: "Ruby: 別のオブジェクトで実行するブロックの中",
        verdict: Open,
        changed: &[RB_CACHE, RB_RUN],
        same: &[(
            "log.rb",
            "class Log#\n  def put#(a)\n    a\n  end\n\n  def show(cache)\n    cache.instance_eval do\n      put#(1)\n    end\n  end\nend\n",
        )],
    },
    Case {
        label: "Ruby: 後から取り込んだモジュール",
        verdict: Open,
        changed: &[RB_CACHE, RB_RUN],
        same: &[(
            "log.rb",
            "module Store#\n  def put#(a)\n    a\n  end\nend\n\nCache#.include(Store#)\n",
        )],
    },
    Case {
        label: "Ruby: private のメソッドは、受け手を書いて呼べない",
        verdict: Closed,
        changed: &[(
            "cache.rb",
            "class Cache#\n  def show\n    put#(1)\n  end\n\n  private\n\n  def put#(a)\n    a\n  end\nend\n",
            "class Cache#\n  def show\n    put#(1, 2)\n  end\n\n  private\n\n  def put#(a, b)\n    a + b\n  end\nend\n",
        )],
        same: &[("log.rb", "def audit#(log)\n  log.put#(1)\nend\n")],
    },
    Case {
        label: "Go: 構造体のフィールドと変数",
        verdict: Closed,
        changed: &[GO_CACHE, GO_RUN],
        same: &[
            GO_LOG,
            (
                "audit.go",
                "package p#\n\ntype Service# struct {\n\tlog *Log#\n}\n\nfunc (s *Service#) Audit(cache *Cache#) int {\n\tvar log Log#\n\tmade := &Log#{}\n\treturn s.log.Put#(1) + log.Put#(2) + made.Put#(3)\n}\n",
            ),
        ],
    },
    Case {
        label: "Go: 同じ名前のメソッドを求める interface",
        verdict: Open,
        changed: &[GO_CACHE, GO_RUN],
        same: &[(
            "log.go",
            "package p#\n\ntype Store# interface {\n\tPut#(a int) int\n}\n",
        )],
    },
    Case {
        label: "Go: 別の package の同じ名前の関数",
        verdict: Closed,
        changed: &[GO_FUNCTION, GO_FUNCTION_USE],
        same: &[
            GO_OTHER_FUNCTION,
            (
                "app/other.go",
                "package app\n\nimport (\n\t\"os/exec\"\n\n\t\"example.com/shop/c#/beta\"\n)\n\nvar other# = beta.Run#(1)\n\nfunc start#(cmd *exec.Cmd) { cmd.Run#() }\n",
            ),
        ],
    },
    Case {
        label: "Go: 別名を付けた import と、点の import",
        verdict: Open,
        changed: &[GO_FUNCTION, GO_FUNCTION_USE],
        same: &[
            GO_OTHER_FUNCTION,
            (
                "app/other.go",
                "package app\n\nimport beta \"example.com/shop/c#/alpha\"\n\nvar other# = beta.Run#(1)\n",
            ),
        ],
    },
];

/// 消したか、名前を変えたメソッドか関数。
const REMOVED: &[Case] = &[
    Case {
        label: "TypeScript: 別のクラスの呼び出し",
        verdict: Closed,
        changed: &[
            (
                "cache.ts",
                "export class Cache# {\n  put#(a: number): number {\n    return a;\n  }\n}\n",
                "export class Cache# {\n  store#(a: number): number {\n    return a;\n  }\n}\n",
            ),
            (
                "run.ts",
                "import { Cache# } from './cache';\n\nconsole.log(new Cache#().put#(1));\n",
                "import { Cache# } from './cache';\n\nconsole.log(new Cache#().store#(1));\n",
            ),
        ],
        same: &[
            TS_LOG,
            (
                "audit.ts",
                "import { Log# } from './log';\n\nexport const audit# = new Log#().put#(1);\n",
            ),
        ],
    },
    Case {
        label: "TypeScript: 受け手の型が分からない呼び出し",
        verdict: Open,
        changed: &[(
            "cache.ts",
            "export class Cache# {\n  put#(a: number): number {\n    return a;\n  }\n}\n",
            "export class Cache# {\n  store#(a: number): number {\n    return a;\n  }\n}\n",
        )],
        same: &[
            TS_LOG,
            (
                "audit.ts",
                "export const audit# = (log: any): number => log.put#(1);\n",
            ),
        ],
    },
    Case {
        label: "Java: 使っていないオーバーロード",
        verdict: Closed,
        changed: &[(
            "Calc#.java",
            "public class Calc# {\n    public static int put#(int a, int b) {\n        return a + b;\n    }\n\n    public static int put#(int a, int b, int c) {\n        return a + b + c;\n    }\n}\n",
            "public class Calc# {\n    public static int put#(int a, int b) {\n        return a + b;\n    }\n}\n",
        )],
        same: &[(
            "Report#.java",
            "public class Report# {\n    int value = Calc#.put#(1, 2);\n}\n",
        )],
    },
    Case {
        label: "Java: 使っている可変長のオーバーロード",
        verdict: Open,
        changed: &[(
            "Calc#.java",
            "public class Calc# {\n    public static int put#(int a, int b) {\n        return a + b;\n    }\n\n    public static int put#(int a, int... rest) {\n        return a;\n    }\n}\n",
            "public class Calc# {\n    public static int put#(int a, int b) {\n        return a + b;\n    }\n}\n",
        )],
        same: &[(
            "Report#.java",
            "public class Report# {\n    int value = Calc#.put#(1, 2, 3);\n}\n",
        )],
    },
    Case {
        label: "Java: 子クラスが上書きするオーバーロード",
        verdict: Open,
        changed: &[(
            "Calc#.java",
            "public class Calc# {\n    public int put#(int a, int b) {\n        return a + b;\n    }\n\n    public int put#(int a, int b, int c) {\n        return a + b + c;\n    }\n}\n",
            "public class Calc# {\n    public int put#(int a, int b) {\n        return a + b;\n    }\n}\n",
        )],
        same: &[(
            "Sub#.java",
            "public class Sub# extends Calc# {\n    @Override\n    public int put#(int a, int b, int c) {\n        return super.put#(a, b, c);\n    }\n}\n",
        )],
    },
    Case {
        label: "Go: 別の package の同じ名前の関数の呼び出し",
        verdict: Closed,
        changed: &[
            (
                "alpha/run.go",
                "package alpha\n\nfunc Run#(a int) int { return a }\n",
                "package alpha\n\nfunc Start#(a int) int { return a }\n",
            ),
            (
                "app/use.go",
                "package app\n\nimport \"example.com/shop/c#/alpha\"\n\nvar use# = alpha.Run#(1)\n",
                "package app\n\nimport \"example.com/shop/c#/alpha\"\n\nvar use# = alpha.Start#(1)\n",
            ),
        ],
        same: &[
            GO_OTHER_FUNCTION,
            (
                "app/other.go",
                "package app\n\nimport \"example.com/shop/c#/beta\"\n\nvar other# = beta.Run#(1)\n",
            ),
        ],
    },
];

/// 例を並べたリポジトリ。例ごとに、`c<番号>` のフォルダに置く。
fn repository(cases: &[Case]) -> TestRepo {
    let repo = TestRepo::new();
    repo.write("go.mod", "module example.com/shop\n\ngo 1.22\n");
    let write = |index: usize, path: &str, text: &str| {
        let fill = |text: &str| text.replace('#', &index.to_string());
        let path = format!("c{index}/{}", fill(path));
        repo.create_dir_all(path.rsplit_once('/').unwrap().0);
        repo.write(&path, fill(text));
    };
    for (index, case) in cases.iter().enumerate() {
        for (path, before, _) in case.changed {
            write(index, path, before);
        }
        for (path, text) in case.same {
            write(index, path, text);
        }
    }
    repo.init_git();
    repo.commit_all("before");
    for (index, case) in cases.iter().enumerate() {
        for (path, _, after) in case.changed {
            write(index, path, after);
        }
    }
    repo.stage_all();
    repo
}

/// 例の番号ごとの、`review --hook` の区分と、影響に挙がった行の数。
fn verdicts(
    repo: &TestRepo,
    staged: bool,
    buckets: [&str; 2],
) -> BTreeMap<usize, BTreeSet<Verdict>> {
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .args(staged.then_some("--staged"))
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stderr).unwrap();
    let index_of = |path: &Value| -> usize {
        let path = path.as_str().unwrap();
        path[1..path.find('/').unwrap()].parse().unwrap()
    };
    let mut found: BTreeMap<usize, BTreeSet<Verdict>> = BTreeMap::new();
    let mut add = |index, verdict| {
        found.entry(index).or_default().insert(verdict);
    };
    for (bucket, verdict) in buckets.into_iter().zip([Closed, Open]) {
        for one in result["api"][bucket].as_array().into_iter().flatten() {
            let name = one["n"].as_str().unwrap();
            if name.contains("ut") || name.contains("Run") {
                add(index_of(&one["f"]), verdict);
            }
        }
    }
    // 別の型の呼び出しが影響に残れば、直してあっても止まる。
    for group in result["impacts"].as_array().into_iter().flatten() {
        add(index_of(&group["src"]), Open);
    }
    found
}

fn assert_verdicts(cases: &[Case], buckets: [&str; 2]) {
    let repo = repository(cases);
    for staged in [false, true] {
        let found = verdicts(&repo, staged, buckets);
        let wrong: Vec<_> = cases
            .iter()
            .enumerate()
            .filter(|(index, case)| found.get(index) != Some(&BTreeSet::from([case.verdict])))
            .map(|(index, case)| (case.label, found.get(&index)))
            .collect();
        assert!(wrong.is_empty(), "--staged: {staged} {wrong:#?}");
    }
}

#[test]
fn changed_members_close_only_without_uses_of_related_types() {
    assert_verdicts(CHANGED, ["mod_closed", "mod"]);
}

#[test]
fn removed_members_are_dead_only_without_uses_of_related_types() {
    assert_verdicts(REMOVED, ["rm_dead", "rm"]);
}

#[test]
fn swift_closure_cases_are_not_instance_method_calls() {
    let repo = TestRepo::new();
    let records = |parameter: &str| {
        format!("final class Records {{\n  func archive({parameter}) async throws {{}}\n}}\n")
    };
    repo.write("Records.swift", records("name: String"));
    repo.write(
        "Choice.swift",
        "enum Choice {\n  case archive(item: Int)\n}\n",
    );
    let options = "\
func makeRecords() -> Records { Records() }
func options() -> [() -> Choice] {
  let actions: [() -> Choice] = [
    { .archive(item: 1) }
  ]
  return actions
}
";
    repo.write("Options.swift", options);
    repo.init_git();
    repo.commit_all("before");
    repo.write("Records.swift", records("item: Int"));
    let impact = || {
        cargo_bin()
            .args(["impact", "--git", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap()
    };
    let review = repo.run_json("review", &["--git"]);
    let change = &review["impact"]["changes"][0];
    assert_eq!(change["signature_changes"][0]["name"], "archive");
    assert!(change["impacted_callers"].is_null(), "{change}");
    assert_eq!(impact().status.code(), Some(0));

    // 呼び出し元は未変更のまま、列挙ケースのラベルが合わなければ除外しない。
    repo.write(
        "Choice.swift",
        "enum Choice {\n  case archive(id: Int)\n}\n",
    );
    repo.write(
        "Options.swift",
        format!("{options}func update(_ r: Records) async throws {{ try await r.archive(name: \"a\") }}\n"),
    );
    repo.write("Records.swift", records("name: String"));
    repo.commit_all("add callers");
    repo.write("Records.swift", records("item: Int"));
    let context = repo.run_json("context", &["--git"]);
    let callers = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap();
    let lines: Vec<_> = callers
        .iter()
        .map(|one| one["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [3, options.lines().count() as u64]);
    assert_eq!(impact().status.code(), Some(1));
}

/// 省略できる引数の削除は、同じ名前の関数を自分で定義して使うだけのファイルがあっても、互換とみなせる。
#[test]
fn optional_parameter_removals_ignore_files_with_their_own_function() {
    let own_py =
        "def convert(value, rate):\n    return value\n\n\ndef other():\n    return convert(1, 2)\n";
    let own_ts = "function convert(value: number, rate: number): number {\n  return value * rate;\n}\n\nexport const other = (): number => convert(1, 2);\n";
    let cases = [
        (
            "py",
            "def convert(value, rate=1):\n    return value * rate\n",
            "def convert(value):\n    return value\n",
            "from rates import convert\n\n\ndef show():\n    return convert({})\n",
            own_py,
        ),
        (
            "ts",
            "export function convert(value: number, rate = 1): number {\n  return value * rate;\n}\n",
            "export function convert(value: number): number {\n  return value;\n}\n",
            "import { convert } from './rates';\n\nexport const show = (): number => convert({});\n",
            own_ts,
        ),
    ];
    // 消した引数を渡している呼び出しが残れば、止まる。
    for (argument, code) in [("1", 0), ("1, 2", 1)] {
        for (extension, before, after, report, own) in cases {
            let repo = TestRepo::new();
            let write = |name: &str, text: &str| repo.write(format!("{name}.{extension}"), text);
            write("rates", before);
            write("report", &report.replace("{}", argument));
            write("own", own);
            repo.init_git();
            repo.commit_all("before");
            write("rates", after);
            let output = cargo_bin()
                .args(["review", "--git", "--hook", "--dir"])
                .arg(repo.root())
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(code),
                "{extension} {argument}: {output:?}"
            );
        }
    }
}
