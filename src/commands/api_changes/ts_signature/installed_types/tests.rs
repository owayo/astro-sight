use std::path::{Path, PathBuf};

use super::*;

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, source) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
}

fn object_members(root: &Path) -> Option<Vec<String>> {
    installed_type_facts(&[root], JavaScriptScan::Off)
        .map(|facts| facts.object_members.into_iter().collect())
}

/// node_modules の TS 系のファイルが大域の `interface Object` に足すメンバーの名前を集め、module の
/// 中だけの宣言は数えない。コンパイラ同梱の lib も同じ規則で読む (Issue #731)。
#[test]
fn installed_object_members_collect_global_object_augmentations() {
    let object = "interface Object { label: number }\n";
    let global = "export {};\ndeclare global { interface Object { label: number } }\n";
    let host = "node_modules/@types/host/index.d.ts";
    let lib_like = "interface Object {\n  constructor: Function;\n  toString(): string;\n  toLocaleString(): string;\n  valueOf(): Object;\n  hasOwnProperty(v: PropertyKey): boolean;\n  isPrototypeOf(v: Object): boolean;\n  propertyIsEnumerable(v: PropertyKey): boolean;\n}\ndeclare var Object: ObjectConstructor;\ninterface ObjectConstructor { new (value?: any): Object; }\n";
    // (置くファイル, 集まる名前。決められなければ None)
    type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a [&'a str]>);
    let cases: &[Case] = &[
        (&[], Some(&[])),
        (&[(host, object)], Some(&["label"])),
        (&[("node_modules/dep/index.d.ts", global)], Some(&["label"])),
        (
            &[("node_modules/dep/index.d.mts", global)],
            Some(&["label"]),
        ),
        // パッケージの入口になり得る `.ts`・`.tsx` と、大文字の拡張子。
        (
            &[("node_modules/dep/src/index.ts", global)],
            Some(&["label"]),
        ),
        (
            &[("node_modules/dep/src/view.tsx", object)],
            Some(&["label"]),
        ),
        (&[("node_modules/dep/INDEX.D.TS", object)], Some(&["label"])),
        // 入れ子の node_modules と、解析するディレクトリの中の node_modules。
        (
            &[("node_modules/dep/node_modules/inner/index.d.ts", object)],
            Some(&["label"]),
        ),
        (
            &[("src/node_modules/@types/host/index.d.ts", object)],
            Some(&["label"]),
        ),
        // 同梱の lib もパスでは除かず、同じ規則で読む (標準 lib の差し替え・名前の似たパッケージ・
        // `@typescript/typescript-*` の偽の lib を含む)。
        (
            &[("node_modules/@typescript/lib-es5/index.d.ts", object)],
            Some(&["label"]),
        ),
        (
            &[("node_modules/typescript-extra/lib/index.d.ts", object)],
            Some(&["label"]),
        ),
        (
            &[("node_modules/@scope/typescript/lib/index.d.ts", object)],
            Some(&["label"]),
        ),
        (
            &[(
                "node_modules/@typescript/typescript-helper/lib/index.d.ts",
                object,
            )],
            Some(&["label"]),
        ),
        (
            &[(
                "node_modules/typescript/lib/lib.es5.d.ts",
                "interface Object { label: number }\ndeclare var Object: ObjectConstructor;\n",
            )],
            Some(&["label"]),
        ),
        (
            &[(
                "node_modules/.pnpm/typescript@5.9.3/node_modules/typescript/lib/lib.es5.d.ts",
                object,
            )],
            Some(&["label"]),
        ),
        (
            &[(
                "node_modules/@typescript/typescript-win32-x64/lib/lib.es5.d.ts",
                object,
            )],
            Some(&["label"]),
        ),
        // 標準の lib と同じ形 (標準のメンバーと値の `Object`) は、名前を集めるだけで決められる。
        (
            &[("node_modules/typescript/lib/lib.es5.d.ts", lib_like)],
            Some(&[
                "constructor",
                "hasOwnProperty",
                "isPrototypeOf",
                "propertyIsEnumerable",
                "toLocaleString",
                "toString",
                "valueOf",
            ]),
        ),
        // 名前の書き方 (文字列・メソッド・accessor) と、名前を足さないシグネチャ。宣言の
        // 名前の前のコメント。
        (
            &[(
                host,
                "interface /* note */ Object {\n  \"quoted\"?: number;\n  method?(): void;\n  get value(): string;\n  (): void;\n  new (): object;\n}\n",
            )],
            Some(&["method", "quoted", "value"]),
        ),
        // `interface` と `Object` の間の Unicode の空白 (U+3000)。
        (
            &[(host, "interface\u{3000}Object { label: number }\n")],
            Some(&["label"]),
        ),
        // UTF-8 の BOM は許す。
        (
            &[(host, "\u{feff}interface Object { label: number }\n")],
            Some(&["label"]),
        ),
        // 値だけを作る `Object` (`declare var`・`declare const`) は型のメンバーを変えない。
        (
            &[(
                host,
                "interface Object { should: number }\ndeclare var Object: ObjectConstructor;\n",
            )],
            Some(&["should"]),
        ),
        (
            &[(host, "declare const Object: ObjectConstructor;\n")],
            Some(&[]),
        ),
        // `.git` という名前のディレクトリも読む。
        (
            &[
                (host, "/// <reference path=\"./.git/types.d.ts\" />\n"),
                ("node_modules/@types/host/.git/types.d.ts", object),
            ],
            Some(&["label"]),
        ),
        // パッケージごとの名前を合わせる。ほかの型のメンバーや引数の `Object` は宣言ではない。
        (
            &[
                (
                    "node_modules/@types/chai/index.d.ts",
                    "declare namespace Chai { interface Assertion { ok: boolean; Object(): Assertion } }\ninterface Object { should: Chai.Assertion }\n",
                ),
                ("node_modules/dep/index.d.ts", global),
            ],
            Some(&["label", "should"]),
        ),
        // 名前を決められないもの: escape・index signature・計算した名前・`extends`・型引数・
        // 解析できない宣言・`Object` のほかの束縛。
        (
            &[(host, "interface O\\u0062ject { label: number }\n")],
            None,
        ),
        (
            &[(host, "interface Object { l\\u0061bel: number }\n")],
            None,
        ),
        (
            &[(host, "interface Object { \"l\\u0061bel\": number }\n")],
            None,
        ),
        (
            &[(host, "interface Object { [key: string]: unknown }\n")],
            None,
        ),
        (
            &[(host, "interface Object { [Symbol.iterator](): void }\n")],
            None,
        ),
        (
            &[(
                host,
                "interface Labeled { label: number }\ninterface Object extends Labeled {}\n",
            )],
            None,
        ),
        (&[(host, "interface Object<T> { label: T }\n")], None),
        (&[(host, "interface Object { label: number\n")], None),
        // U+00A0 で区切った `extends` も、宣言として読む。
        (
            &[(
                host,
                "interface L { label: number }\ninterface Object\u{a0}extends L {}\n",
            )],
            None,
        ),
        // 数の名前は TypeScript が数として正規化する (`1e999` は `Infinity`)。
        (&[(host, "interface Object { 1e999: number }\n")], None),
        (&[(host, "interface Object { 0: string }\n")], None),
        // 型の `Object` を作る・変えるほかの宣言 (no-default-lib の `declare class Object` など)。
        (
            &[(
                host,
                "/// <reference no-default-lib=\"true\" />\ndeclare class Object { label: number }\n",
            )],
            None,
        ),
        (&[(host, "declare namespace Object { }\n")], None),
        (&[(host, "type Object = { label: number };\n")], None),
        (&[(host, "declare function Object(): void;\n")], None),
        (
            &[(host, "declare namespace N { }\nimport Object = N;\n")],
            None,
        ),
        (&[(host, "export as namespace Object;\nexport {};\n")], None),
        // node_modules から、外を指す相対・絶対の名前でモジュールを拡張する (変えたモジュール
        // そのものを拡張し得る)。node_modules の中を指すもの (`@types/lodash` の `../index`) は、
        // 再 export でリポジトリに届くかを bare の指定子で確かめるので、ここでは妨げない。
        (
            &[(
                host,
                "export {};\ndeclare module \"../../../model\" { interface Entry { label?: number } }\n",
            )],
            None,
        ),
        (
            &[(
                host,
                "export {};\ndeclare module \"/abs/model\" { interface Entry { label?: number } }\n",
            )],
            None,
        ),
        (
            &[(
                host,
                "export {};\ndeclare module \"./internal\" { interface Entry { label?: number } }\n",
            )],
            Some(&[]),
        ),
        // 対照: module の中だけの宣言、ほかの名前の interface と名前の言及、JS のファイル。
        (
            &[(
                "node_modules/dep/index.d.ts",
                "export {};\ninterface Object { label: number }\n",
            )],
            Some(&[]),
        ),
        (
            &[(
                "node_modules/@types/plain/index.d.ts",
                "interface ObjectConstructor { label(): number }\n// see interface Object\ndeclare function keys(Object: object, value: Object): string[];\n",
            )],
            Some(&[]),
        ),
        (&[("node_modules/dep/index.js", object)], Some(&[])),
    ];
    for (files, expected) in cases {
        let directory = tempfile::tempdir().unwrap();
        write_files(directory.path(), files);
        let expected: Option<Vec<String>> =
            expected.map(|names| names.iter().map(|name| (*name).to_owned()).collect());
        assert_eq!(object_members(directory.path()), expected, "{files:?}");
    }
    // 祖先の node_modules も読む。
    let outer = tempfile::tempdir().unwrap();
    write_files(
        outer.path(),
        &[(host, object), ("repo/src/app.ts", "export {};\n")],
    );
    assert_eq!(
        object_members(&outer.path().join("repo")),
        Some(vec!["label".to_owned()])
    );
}

/// node_modules のファイルが、走査した範囲の外のファイルを読ませる宣言 (reference・相対と絶対の
/// 指定子・package.json の型の入口) を持てば決められない (Issue #731)。外を指していても先に
/// ファイルが無いもの、範囲の中を指すものは妨げない。
#[test]
fn installed_object_members_reject_reads_outside_the_scan() {
    let object = "interface Object { label: number }\n";
    let host = "node_modules/@types/host/index.d.ts";
    let manifest = "node_modules/@types/host/package.json";
    let ambient = ("ambient.d.ts", object);
    type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a [&'a str]>);
    let cases: &[Case] = &[
        (
            &[
                (host, "/// <reference path=\"../../../ambient.d.ts\" />\n"),
                ambient,
            ],
            None,
        ),
        (
            &[
                (host, "/// <reference types=\"../../../ambient\" />\n"),
                ambient,
            ],
            None,
        ),
        (
            &[
                (host, "import \"../../../ambient\";\nexport {};\n"),
                ambient,
            ],
            None,
        ),
        (
            &[(host, "export * from \"../../../ambient.js\";\n"), ambient],
            None,
        ),
        (
            &[
                (host, "export type T = typeof import('../../../ambient');\n"),
                ambient,
            ],
            None,
        ),
        // escape で綴った指定子 (`..` を `\x2e\x2e` と書く)。
        (
            &[
                (
                    host,
                    "import \"\\x2e\\x2e/\\x2e\\x2e/\\x2e\\x2e/ambient\";\nexport {};\n",
                ),
                ambient,
            ],
            None,
        ),
        (
            &[(manifest, r#"{"types": "../../../ambient.d.ts"}"#), ambient],
            None,
        ),
        (
            &[
                (manifest, r#"{"typings": "../../../ambient.d.ts"}"#),
                ambient,
            ],
            None,
        ),
        (
            &[
                (
                    manifest,
                    r#"{"typesVersions": {"*": {"*": ["../../../ambient.d.ts"]}}}"#,
                ),
                ambient,
            ],
            None,
        ),
        (
            &[
                (
                    manifest,
                    r#"{"exports": {".": {"types": "../../../ambient.d.ts"}}}"#,
                ),
                ambient,
            ],
            None,
        ),
        (
            &[(manifest, r#"{"main": "../../../ambient.js"}"#), ambient],
            None,
        ),
        // JSON として読めないもの (TypeScript は寛容に読む) は、全ての文字列を入口とみなす。
        (
            &[
                (manifest, "{ \"types\": \"../../../ambient.d.ts\" "),
                ambient,
            ],
            None,
        ),
        // 絶対のパスは決められない。
        (&[(host, "import \"/abs/ambient\";\nexport {};\n")], None),
        (
            &[(host, "/// <reference path=\"C:/ambient.d.ts\" />\n")],
            None,
        ),
        // 対照: パッケージと node_modules の中を指すもの (サブパスの package.json の `../`)、リポジトリ
        // の外で先のディレクトリが無いもの、指定子の位置にないパスに見える文字列、どこからも読まれない
        // 読めない package.json。
        (
            &[
                (
                    host,
                    "/// <reference path=\"./globals.d.ts\" />\n/// <reference types=\"node\" />\nexport * from \"./lib\";\nimport \"../other\";\n",
                ),
                ("node_modules/@types/host/globals.d.ts", object),
                (
                    "node_modules/@types/host/sub/package.json",
                    r#"{"types": "../dist/sub.d.ts", "exports": {"./x": {"types": "./x.d.ts"}}}"#,
                ),
                (
                    manifest,
                    r#"{"types": "index.d.ts", "typesVersions": {"<4.0": {"*": ["ts3/*"]}}}"#,
                ),
            ],
            Some(&["label"]),
        ),
        (
            &[
                (
                    host,
                    "import \"../../../../nowhere-731/missing\";\nexport type Route = \"/api/users\" | \"../../../x\";\n",
                ),
                // どこからも読まれない場所の、JSON として読めない package.json。
                (
                    "node_modules/@types/host/fixtures/broken/package.json",
                    "{ \"main\": \"./index.js\", // broken\n",
                ),
            ],
            Some(&[]),
        ),
    ];
    for (files, expected) in cases {
        let directory = tempfile::tempdir().unwrap();
        write_files(directory.path(), files);
        let expected: Option<Vec<String>> =
            expected.map(|names| names.iter().map(|name| (*name).to_owned()).collect());
        assert_eq!(object_members(directory.path()), expected, "{files:?}");
    }
}

/// UTF-8 として読めない宣言ファイル (UTF-16 の BOM を含む) は決められない。TypeScript は UTF-16 の
/// BOM のファイルも読む (Issue #731)。
#[test]
fn installed_object_members_require_utf8_sources() {
    let object = "interface Object { label: number }\n";
    let utf16le: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain(object.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let utf16be: Vec<u8> = [0xfe, 0xff]
        .into_iter()
        .chain(object.encode_utf16().flat_map(u16::to_be_bytes))
        .collect();
    let invalid = b"// \xff\ninterface Other {}\n".to_vec();
    for bytes in [utf16le, utf16be, invalid] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("node_modules/@types/host/index.d.ts");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(object_members(directory.path()), None, "{bytes:?}");
    }
}

/// 候補の絞り込みは、コメントの中で宣言の語とコメントの始まりを繰り返す入力でも、二次の時間に
/// ならない (コメントの終わりと、その後の空白を読み直さない)。
#[test]
fn installed_object_members_filter_runs_in_near_linear_time() {
    let directory = tempfile::tempdir().unwrap();
    let text = format!(
        "/*{}*/{}export {{}};\n",
        "interface /* ".repeat(20_000),
        " ".repeat(200_000)
    );
    write_files(
        directory.path(),
        &[("node_modules/@types/host/index.d.ts", text.as_str())],
    );
    let started = std::time::Instant::now();
    assert_eq!(object_members(directory.path()), Some(Vec::new()));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

/// 絞り込みと指定子の読み取りは、ファイル全体をコードとみなす。コメントや文字列の中の語も数え (字句の
/// 扱いの誤りで中身を隠さない)、印のあるファイルは解析して、解析に誤りがあれば決められない。文字列の
/// 中の `//`・`/*`、テンプレートの入れ子、閉じない文字列 (行の終わりで切れる) の後のコードも読み落とさ
/// ない (Issue #731)。
#[test]
fn installed_type_facts_read_whole_files_as_code() {
    let host = "node_modules/@types/host/index.d.ts";
    type Case<'a> = (&'a str, &'a str, Option<&'a [&'a str]>);
    let cases: &[Case] = &[
        // コメントの中の絶対の指定子と `declare module` の名前、解析できないファイルの中の語。
        (
            host,
            "/** @example import x from \"/abs\" */\nexport {};\n",
            None,
        ),
        (
            host,
            "// declare module \"/abs\" { interface Object { label: number } }\nexport {};\n",
            None,
        ),
        (
            host,
            "/** the type Object */\ndeclare const broken: ;\n",
            None,
        ),
        (
            "node_modules/dep/src/view.tsx",
            "/** the type Object */\ndeclare const broken: ;\n",
            None,
        ),
        // 対照: 解析できるファイルの、名前の言及だけのコメント。
        (host, "/** the type Object */\nexport {};\n", Some(&[])),
        (
            host,
            "declare const url: \"http://example.com\"; interface Object { label: number }\n",
            Some(&["label"]),
        ),
        (
            host,
            "declare const open: '/*'; interface Object { label: number }\n",
            Some(&["label"]),
        ),
        (
            host,
            "type T = `a${string}/*`; interface Object { label: number }\n",
            Some(&["label"]),
        ),
        (
            host,
            "type T = `${`/*${\"}\"}`}`; interface Object { label: number }\n",
            Some(&["label"]),
        ),
        // TypeScript は閉じない文字列を行の終わりで切り、次の行を読む (解析できないので決められない)。
        (
            host,
            "declare const s: \"abc\ninterface Object { label: number }\n",
            None,
        ),
        // 正規表現の中の引用符の後も読む。
        (
            "node_modules/dep/src/index.ts",
            "const quote = /\"/;\ninterface Object { label: number }\n",
            Some(&["label"]),
        ),
    ];
    for (path, text, expected) in cases {
        let directory = tempfile::tempdir().unwrap();
        write_files(directory.path(), &[(path, text)]);
        let expected: Option<Vec<String>> =
            expected.map(|names| names.iter().map(|name| (*name).to_owned()).collect());
        assert_eq!(object_members(directory.path()), expected, "{path}: {text}");
    }
}

/// 読む量の上限を超えたら決められない。
#[test]
fn installed_object_members_stop_at_limits() {
    let directory = tempfile::tempdir().unwrap();
    let source = "interface Object { label: number }\n";
    write_files(
        directory.path(),
        &[
            ("node_modules/@types/host/index.d.ts", source),
            ("node_modules/@types/host/package.json", "{}"),
        ],
    );
    let size = source.len() as u64;
    let within = |entries, read_bytes, parse_bytes| {
        type_facts_within(
            &[directory.path()],
            JavaScriptScan::Off,
            ModuleScanLimits {
                entries,
                read_bytes,
                parse_bytes,
            },
            ParseBudget::default(),
        )
        .map(|facts| facts.object_members.into_iter().collect::<Vec<_>>())
    };
    // node_modules・@types・host の各ディレクトリに、エントリが 1・1・2 個ある。読む量は宣言
    // ファイルと package.json (2 バイト) の合計。
    assert_eq!(within(4, size + 2, size), Some(vec!["label".to_owned()]));
    assert_eq!(within(3, size + 2, size), None);
    assert_eq!(within(4, size + 1, size), None);
    assert_eq!(within(4, size + 2, size - 1), None);
}

/// Plug'n'Play の目印 (`.pnp.cjs` など) が解析するディレクトリか祖先にあれば、依存を node_modules で
/// ない場所から読むので決められない (Issue #731)。
#[test]
fn installed_type_facts_reject_plug_and_play() {
    for marker in ["repo/.pnp.cjs", "repo/.pnp.loader.mjs", ".pnp.cjs"] {
        let directory = tempfile::tempdir().unwrap();
        write_files(
            directory.path(),
            &[("repo/app.ts", "export {};\n"), (marker, "")],
        );
        assert_eq!(
            object_members(&directory.path().join("repo")),
            None,
            "{marker}"
        );
    }
}

/// 2 つのルート (index の写しと元の checkout) が共有する祖先の `node_modules` は、1 度だけ読む
/// (Issue #731)。読むエントリの上限を 1 回ぶんにしても決められる。
#[test]
fn installed_type_facts_read_shared_ancestors_once() {
    let directory = tempfile::tempdir().unwrap();
    let source = "interface Object { label: number }\n";
    write_files(
        directory.path(),
        &[
            ("node_modules/@types/host/index.d.ts", source),
            ("node_modules/@types/host/package.json", "{}"),
            ("index/app.ts", "export {};\n"),
            ("checkout/app.ts", "export {};\n"),
        ],
    );
    let size = source.len() as u64;
    let roots = [
        directory.path().join("index"),
        directory.path().join("checkout"),
    ];
    let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    let within = |entries| {
        type_facts_within(
            &roots,
            JavaScriptScan::Off,
            ModuleScanLimits {
                entries,
                read_bytes: size + 2,
                parse_bytes: size,
            },
            ParseBudget::default(),
        )
        .map(|facts| facts.object_members.into_iter().collect::<Vec<_>>())
    };
    assert_eq!(within(4), Some(vec!["label".to_owned()]));
    assert_eq!(within(3), None);
}

/// augmentation の有無によらず、全てのファイルの bare の指定子を返す (依存がリポジトリの型を継承する
/// だけでも、足したキーで壊れ得る)。`*` を含む `declare module` の名前は数えず、`.`・`..` を含むものは
/// 決められない。`#` の指定子は、`imports` に当たらなければ bare の名前として探されるので数える。範囲の
/// 中を指す相対の augmentation (`@types/lodash` の `declare module "../index"`) は妨げない (Issue #731)。
#[test]
fn installed_type_facts_report_bare_specifiers() {
    let host = "node_modules/@types/host/index.d.ts";
    let specifiers = |files: &[(&str, &str)]| {
        let directory = tempfile::tempdir().unwrap();
        write_files(directory.path(), files);
        installed_type_facts(&[directory.path()], JavaScriptScan::Off)
            .map(|facts| facts.bare_specifiers.into_iter().collect::<Vec<_>>())
    };
    assert_eq!(
        specifiers(&[(host, "import \"dep\";\nexport {};\n")]),
        Some(vec!["dep".to_owned()])
    );
    assert_eq!(
        specifiers(&[
            (
                host,
                "import \"dep\";\nimport \"#internal\";\ndeclare module \"*.svg\" {}\n"
            ),
            ("node_modules/@types/host/package.json", "{}"),
        ]),
        Some(vec!["#internal".to_owned(), "dep".to_owned()])
    );
    assert_eq!(
        specifiers(&[(host, "import \"pkg/../other\";\nexport {};\n")]),
        None
    );
    // augmentation の名前と、全てのファイルの bare の指定子 (reference の `types`・`import()` を
    // 含む)。どのファイルも `#` の指定子を使わない package.json の `imports` は読まれない。
    assert_eq!(
        specifiers(&[
            (
                host,
                "/// <reference types=\"node\" />\nimport \"dep\";\nexport {};\ndeclare module \"vue\" {}\n",
            ),
            (
                "node_modules/other/index.d.ts",
                "export * from 'other-dep';\nexport type T = typeof import(\"lazy\");\n",
            ),
            (
                "node_modules/other/package.json",
                r##"{"imports": {"#x": "imported", "#y": "./y.js"}}"##,
            ),
        ]),
        Some(
            ["dep", "lazy", "node", "other-dep", "vue"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    assert_eq!(
        specifiers(&[
            (
                "node_modules/@types/lodash/common/array.d.ts",
                "import _ = require(\"../index\");\ndeclare module \"../index\" { interface LoDashStatic { chunk(): void } }\n",
            ),
            (
                "node_modules/@types/lodash/index.d.ts",
                "export = _;\ndeclare const _: _.LoDashStatic;\ndeclare namespace _ { interface LoDashStatic {} }\n",
            ),
        ]),
        Some(Vec::new())
    );
    // JSON として読めない package.json は、どこからも読まれない場所 (`resolve` の試験用のもの) なら
    // 妨げず、パッケージの入口なら決められない。
    assert_eq!(
        specifiers(&[
            (host, "declare module \"vue\" {}\n"),
            (
                "node_modules/resolve/test/broken/package.json",
                "{ \"main\": \"index.js\" // no end\n"
            ),
        ]),
        Some(vec!["vue".to_owned()])
    );
    assert_eq!(
        specifiers(&[(
            "node_modules/broken/package.json",
            "{ 'types': '../../ambient.d.ts' /* \" */\n"
        )]),
        None
    );
}

/// maxNodeModuleJsDepth が 0 のときも、node_modules の外を指すリンク先の JS は allowJs の対象になる。
#[test]
fn installed_type_facts_read_javascript_when_typescript_does() {
    let scan = |javascript, linked: bool| {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_files(
            root,
            &[
                ("repo/app.ts", "export {};\n"),
                ("ambient.d.ts", "interface Object { tone: number }\n"),
                (
                    "repo/node_modules/@types/host/bridge.js",
                    "/// <reference path=\"../../../../ambient.d.ts\" />\nmodule.exports = {};\n",
                ),
                (
                    "shared/bridge.js",
                    "/// <reference path=\"../ambient.d.ts\" />\nmodule.exports = {};\n",
                ),
            ],
        );
        if linked {
            link_directory(
                &root.join("shared"),
                &root.join("repo").join("node_modules").join("shared"),
            );
        }
        let repo = root.join("repo");
        installed_type_facts(&[repo.as_path()], javascript)
            .map(|facts| facts.object_members.into_iter().collect::<Vec<_>>())
    };
    assert_eq!(scan(JavaScriptScan::Off, true), Some(Vec::new()));
    assert_eq!(scan(JavaScriptScan::Everywhere, false), None);
    assert_eq!(
        scan(JavaScriptScan::OutsideNodeModules, false),
        Some(Vec::new())
    );
    assert_eq!(scan(JavaScriptScan::OutsideNodeModules, true), None);
}

/// 改行位置の一覧を持たずに大きな宣言ファイルを読み、解析予算によって判定が変わらないことを確かめる。
#[test]
fn installed_type_facts_bound_lexical_work() {
    assert!(std::mem::size_of::<Trivia<'static>>() <= 256);
    let directory = tempfile::tempdir().unwrap();
    let newlines = "\n".repeat(16 * 1024 * 1024);
    // 解析する候補は 1 ファイルの上限 (8 MiB) に収める。
    let text = format!(
        "{}interface Object {{ label: number }}\n",
        "\n".repeat(4 * 1024 * 1024)
    );
    write_files(
        directory.path(),
        &[
            ("node_modules/@types/host/index.d.ts", text.as_str()),
            ("node_modules/@types/other/index.d.ts", newlines.as_str()),
            ("node_modules/@types/plain/index.d.ts", "export {};\n"),
        ],
    );
    let started = std::time::Instant::now();
    for budget in [ParseBudget::default(), ParseBudget::new(1, 0)] {
        assert_eq!(
            type_facts_within(
                &[directory.path()],
                JavaScriptScan::Off,
                MODULE_SCAN_LIMITS,
                budget,
            )
            .map(|facts| facts.object_members.into_iter().collect::<Vec<_>>()),
            Some(vec!["label".to_owned()])
        );
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    // 字句を調べる量の上限を超えたら決められない。
    let text = "/// <reference path=\"x\" />";
    let mut trivia = Trivia::new(text);
    trivia.work = 0;
    assert_eq!(reference_directives(text, &mut trivia), None);
}

/// リポジトリの中を指す link (ワークスペースのパッケージ) の先は、リポジトリの監査が読むので辿らない。
/// bare の指定子がそのパッケージを指すもの、相対の指定子がその link を通るものは決められない
/// (Issue #731)。
#[test]
fn installed_type_facts_stop_at_links_into_the_repository() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_files(
        root,
        &[
            (
                "packages/core/src/model.ts",
                "export interface Entry { name: string }\n",
            ),
            (
                "packages/core/src/globals.d.ts",
                "interface Object { workspace: number }\n",
            ),
            ("node_modules/.keep", ""),
        ],
    );
    link_directory(
        &root.join("packages").join("core"),
        &root.join("node_modules").join("@scope").join("core"),
    );
    let members = |host: &str| {
        write_files(root, &[("node_modules/@types/host/index.d.ts", host)]);
        object_members(root)
    };
    assert_eq!(members("export {};\n"), Some(Vec::new()));
    for host in [
        // augmentation が無くても、依存はワークスペースの型を継承し得る。
        "import \"@scope/core\";\nexport {};\n",
        "export {};\ndeclare module \"@scope/core\" { interface Entry { label?: number } }\n",
        "export * from \"@scope/core/src/model\";\ndeclare module \"vue\" {}\n",
        "export {};\ndeclare module \"../../@scope/core/src/model\" { interface Entry { label?: number } }\n",
    ] {
        assert_eq!(members(host), None, "{host}");
    }
}

/// TypeScript は同名のディレクトリよりファイルを先に探し、reference をリンクの位置からも解く。
#[test]
fn installed_type_facts_resolve_like_typescript_through_links() {
    let files = [
        ("repo/app.ts", "export {};\n"),
        ("defs/ambient/index.d.ts", "export {};\n"),
        ("defs/ambient.ts", "interface Object { tone: number }\n"),
        ("ambient.d.ts", "interface Object { tone: number }\n"),
        (
            "repo/node_modules/store/a/b/c/d/bridge.d.ts",
            "/// <reference path=\"../../../../../ambient.d.ts\" />\n",
        ),
    ];
    let scan = |host: &str, defs_link: &[&str], store_link: bool| {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_files(root, &files);
        write_files(root, &[("repo/node_modules/@types/host/index.d.ts", host)]);
        let modules = root.join("repo").join("node_modules");
        let defs = defs_link
            .iter()
            .fold(root.to_path_buf(), |path, part| path.join(part));
        link_directory(&defs, &modules.join("link"));
        if store_link {
            let store = ["store", "a", "b", "c", "d"]
                .iter()
                .fold(modules.clone(), |path, part| path.join(part));
            link_directory(&store, &modules.join("@types").join("host").join("sub"));
        }
        object_members(&root.join("repo"))
    };
    // `defs/ambient` は link の先として読むが、TypeScript が先に選ぶ隣の `defs/ambient.ts` は読まない。
    assert_eq!(
        scan(
            "import \"../../../../defs/ambient\";\nexport {};\n",
            &["defs", "ambient"],
            false
        ),
        None
    );
    // `sub` (link) の中の `bridge.d.ts` の reference は、link の位置からはリポジトリの外を指す。
    assert_eq!(
        scan(
            "/// <reference path=\"./sub/bridge.d.ts\" />\n",
            &["defs", "ambient"],
            true
        ),
        None
    );
    // 対照: 隣のファイルも読む (`defs` 全体への link) なら、その宣言を集める。
    assert_eq!(
        scan(
            "import \"../../../../defs/ambient\";\nexport {};\n",
            &["defs"],
            false
        ),
        Some(vec!["tone".to_owned()])
    );
}

/// 文字列・コメントの区切りと、読まれる可能性のある package.json が解析範囲を変える場合を確かめる。
#[test]
fn installed_type_facts_follow_typescript_lexing_and_manifests() {
    let host = "repo/node_modules/@types/host/index.d.ts";
    let object = "interface Object { tone: number }\n";
    type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a [&'a str]>);
    let cases: &[Case] = &[
        (
            &[
                (
                    host,
                    "/* license */ /// <reference path=\"../../../../ambient.d.ts\" />\nexport {};\n",
                ),
                ("ambient.d.ts", object),
            ],
            None,
        ),
        (
            &[(
                host,
                "type Banner = \"a\u{2028}b\"; interface Object { tone: number }\n",
            )],
            Some(&["tone"]),
        ),
        (
            &[
                (host, "import \"../../../../\\uD83D\\uDE00\";\nexport {};\n"),
                ("\u{1F600}.ts", object),
            ],
            None,
        ),
        (
            &[
                (host, "import \"../../../../\\uD83D\";\nexport {};\n"),
                ("ambient.d.ts", object),
            ],
            None,
        ),
        (
            &[
                (host, "import \"pkg/../../../ambient\";\nexport {};\n"),
                ("repo/node_modules/pkg/index.d.ts", "export {};\n"),
                ("ambient.d.ts", object),
            ],
            None,
        ),
        (
            &[
                (
                    "repo/node_modules/@types/host/package.json",
                    "{ // generated\u{2028} \"types\": \"../../../../ambient.d.ts\" }",
                ),
                (host, "export {};\n"),
                ("ambient.d.ts", object),
            ],
            None,
        ),
        (
            &[
                ("repo/node_modules/dep/sub/package.json", "{ \"types\": "),
                ("repo/node_modules/dep/sub/index.d.ts", "export {};\n"),
            ],
            None,
        ),
        (
            &[
                (
                    "repo/node_modules/dep/fixtures/broken/package.json",
                    "{ \"types\": ",
                ),
                (
                    host,
                    "/// <reference types=\"../../dep/fixtures/broken\" />\n",
                ),
            ],
            None,
        ),
        (
            &[
                (
                    "repo/node_modules/dep/fixtures/broken/package.json",
                    "{ \"types\": ",
                ),
                (host, "import \"dep/fixtures/broken\";\nexport {};\n"),
            ],
            None,
        ),
        (
            &[
                (
                    "repo/node_modules/resolve/test/resolver/malformed_package_json/package.json",
                    "{ \"main\": \"index.js\"",
                ),
                (
                    "repo/node_modules/resolve/test/resolver/malformed_package_json/index.js",
                    "module.exports = 1;\n",
                ),
                (host, "export {};\n"),
            ],
            Some(&[]),
        ),
    ];
    for (files, expected) in cases {
        let directory = tempfile::tempdir().unwrap();
        write_files(directory.path(), files);
        write_files(directory.path(), &[("repo/app.ts", "export {};\n")]);
        let expected: Option<Vec<String>> =
            expected.map(|names| names.iter().map(|name| (*name).to_owned()).collect());
        assert_eq!(
            object_members(&directory.path().join("repo")),
            expected,
            "{files:?}"
        );
    }
}

/// `repo` の node_modules に `files` を置き、外に大域の `Object` を拡張する `ambient.d.ts` を置いて、
/// 集まる名前を返す。
fn members_with_ambient(files: &[(&str, &str)]) -> Option<Vec<String>> {
    let directory = tempfile::tempdir().unwrap();
    write_files(
        directory.path(),
        &[
            ("repo/app.ts", "export {};\n"),
            ("ambient.d.ts", "interface Object { tone: number }\n"),
        ],
    );
    write_files(directory.path(), files);
    object_members(&directory.path().join("repo"))
}

/// 異なる TypeScript 版が、同じ指示の別の属性を参照先として読む場合がある。
#[test]
fn installed_type_facts_read_only_complete_reference_directives() {
    let host = "repo/node_modules/@types/host/index.d.ts";
    let inner = ("repo/node_modules/@types/host/a.d.ts", "export {};\n");
    let unreadable = [
        "/// <reference x\u{85}path=\"./a.d.ts\" path=\"../../../../ambient.d.ts\" />",
        "/// <reference path=\"./a/>x\" path=\"../../../../ambient.d.ts\" />",
        "/// <reference path=\"./a.d.ts\" path=\"../../../../ambient.d.ts\" />",
        "/// <reference foo=\"1\" path=\"./a.d.ts\" />",
        "/// <reference types=\"node\" resolution-mode=\"import\" />",
        "/// <reference path = \"./a.d.ts\" />",
        "/// <REFERENCE PATH=\"./a.d.ts\" />",
        "/// <reference\u{a0}path=\"./a.d.ts\" />",
        "///\u{200b}<reference path=\"./a.d.ts\" />",
        "/// <reference path=\"./a.d.ts\" /> trailing",
        "/// <reference path=\"./a.d.ts\" />\u{85}",
        "/// <reference path=\"./a.d.ts\"\n/>",
        "/// <reference path=\"./\u{e9}.d.ts\" />",
        "/// <reference path=\"./a b.d.ts\" />",
        "/// <reference path=\"\" />",
        "/// <reference path=\"./a.d.ts\">",
    ];
    for directive in unreadable {
        let text = format!("{directive}\nexport {{}};\n");
        assert_eq!(
            members_with_ambient(&[(host, &text), inner]),
            None,
            "{directive:?}"
        );
    }
    let readable = [
        "/// <reference path=\"./a.d.ts\" />",
        "///<reference path='./a.d.ts'/>",
        "/// <reference\tpath=\"./a.d.ts\" />\t",
        "/// <reference path=\"./a.d.ts\" />\r",
        "/// <reference lib=\"es2015.core\" />",
        "/// <reference no-default-lib=\"true\"/>",
        "/// <reference types=\"node\" />",
        "/// <reference resolution-mode=\"import\" />",
        // reference でない `///` のコメント。
        "/// Returns the value.",
        "/// <summary>Value</summary>",
        "/// <amd-module name=\"host\" />",
    ];
    for directive in readable {
        let text = format!("{directive}\nexport {{}};\n");
        assert_eq!(
            members_with_ambient(&[(host, &text), inner]),
            Some(Vec::new()),
            "{directive:?}"
        );
    }
}

/// U+0085 は TypeScript が空白として扱い、tree-sitter が識別子の一部として扱う。
#[test]
fn installed_type_facts_reject_characters_read_differently() {
    let host = "repo/node_modules/@types/host/index.d.ts";
    let tone = || Some(vec!["tone".to_owned()]);
    type Case<'a> = (&'a str, &'a str, Option<Vec<String>>);
    let cases: Vec<Case> = vec![
        (host, "interface Object { tone\u{85}: number }\n", None),
        (host, "interface Object\u{85}{ tone: number }\n", None),
        (host, "interface\u{85}Object { tone: number }\n", None),
        (host, "interface Object { tone\u{200b}: number }\n", None),
        (
            host,
            "interface Object { tone: number }\n// \u{feff}\n",
            None,
        ),
        (
            host,
            "interface Object { tone: number }\n// \u{2060}\n",
            None,
        ),
        (
            host,
            "interface Object { tone: number }\n// \u{180e}\n",
            None,
        ),
        // 対照: 処理系で扱いの同じ文字 (U+00A0・U+3000・U+2028 など) と、解析しないファイル。
        (
            host,
            "interface Object { tone: number }\n// caf\u{e9}\u{a0}\u{3000}\u{2028}\n",
            tone(),
        ),
        (host, "export {};\n// \u{85}\u{200b}\n", Some(Vec::new())),
        // 指定子の文字列: escape・行の終わり・扱いの分かれる文字を含むものは値を決めない。
        (host, "import \"./a\\u0062\";\nexport {};\n", None),
        (host, "import \"./a\u{2028}b\";\nexport {};\n", None),
        (host, "import \"./a\u{85}b\";\nexport {};\n", None),
        (
            "repo/node_modules/dep/src/index.ts",
            "export const load = () => import(`./a\nb`);\n",
            None,
        ),
        // 対照: テンプレートは呼び出しの引数のときだけ指定子にし、置換のあるものは指定子にしない。
        // JSDoc の `import` のようなコードの区切りの後の引用符は読まない。
        (
            host,
            "export type T = typeof import(`./a`);\n",
            Some(Vec::new()),
        ),
        (
            "repo/node_modules/dep/src/index.ts",
            "export const load = (x: string) => import(`./a${x}`);\n",
            Some(Vec::new()),
        ),
        (
            host,
            "/** Use `import` or `require`\n * across lines`. */\nexport {};\n",
            Some(Vec::new()),
        ),
    ];
    for (path, text, expected) in cases {
        assert_eq!(
            members_with_ambient(&[(path, text), ("repo/node_modules/@types/host/a.d.ts", "")]),
            expected,
            "{text:?}"
        );
    }
}

/// パッケージに package.json がなければ、祖先の imports がリポジトリのモジュールを指し得る。
#[test]
fn installed_type_facts_resolve_subpath_imports_strictly() {
    let host = (
        "repo/node_modules/@types/host/index.d.ts",
        "import \"#vendor\";\nexport {};\n",
    );
    let vendor = (
        "repo/node_modules/@types/host/vendor/index.d.ts",
        "export {};\n",
    );
    let manifest = "repo/node_modules/@types/host/package.json";
    let cases: &[(&str, bool)] = &[
        (r##"{"imports": {"#vendor": "./vendor/index.d.ts"}}"##, true),
        (
            r##"{"imports": {"#vendor": {"types": "./vendor/index.d.ts", "default": ["./vendor/index.js", null]}}}"##,
            true,
        ),
        (r#"{"name": "@types/host"}"#, true),
        (r##"{"imports": {"#vendor": "vendor-pkg"}}"##, false),
        (r##"{"imports": {"#vendor/*": "./vendor/*"}}"##, false),
        (r##"{"imports": {"#vendor/": "./vendor/"}}"##, false),
        (
            r##"{"imports": {"#vendor": "./../../../../ambient.d.ts"}}"##,
            false,
        ),
        (
            r##"{"imports": {"#vendor": "../vendor/index.d.ts"}}"##,
            false,
        ),
        (
            r##"{"imports": {"#vendor": "./vendor/../index.d.ts"}}"##,
            false,
        ),
        (r#"{"imports": "./vendor/index.d.ts"}"#, false),
        (r##"{"imports": {"#vendor": 1}}"##, false),
        (r#"{"imports": {"vendor": "./vendor/index.d.ts"}}"#, false),
        (r#"{"types": "index.d.ts", "types": "./index.d.ts"}"#, false),
    ];
    for (content, readable) in cases {
        assert_eq!(
            members_with_ambient(&[host, vendor, (manifest, content)]),
            readable.then(Vec::new),
            "{content}"
        );
    }
    // パッケージに package.json が無い (範囲が走査の外のリポジトリの package.json になる) もの、名前の
    // 大文字小文字の違う package.json (ファイルシステムによって TypeScript が読まない) は決められない。
    assert_eq!(
        members_with_ambient(&[
            (
                "repo/package.json",
                r##"{"imports": {"#model": "./model.js"}}"##
            ),
            (
                "repo/node_modules/@types/host/index.d.ts",
                "declare module \"#model\" { interface Entry { tone?: number } }\nexport {};\n",
            ),
        ]),
        None
    );
    assert_eq!(
        members_with_ambient(&[
            host,
            vendor,
            ("repo/node_modules/@types/host/Package.json", "{}")
        ]),
        None
    );
}

/// link・リポジトリ・読めない package.json の場所は、大文字小文字と Unicode の正規化 (macOS の既定) を
/// 区別しないファイルシステムでも漏らさないよう、NFC にして小文字で比べる (Issue #731)。
#[test]
fn installed_type_facts_fold_names_like_case_insensitive_file_systems() {
    assert_eq!(folded("Cafe\u{301}/Index"), folded("caf\u{e9}/index"));
    assert_eq!(
        lowered(Path::new("Node_Modules/@Scope/Cafe\u{301}")),
        lowered(Path::new("node_modules/@scope/caf\u{e9}"))
    );
    assert!(lowered_under("c:/repo/src/x", "c:/repo"));
    assert!(lowered_under("c:/repo", "c:/repo"));
    assert!(!lowered_under("c:/repository/x", "c:/repo"));
    assert_eq!(climb_of("./x"), 0);
    assert_eq!(climb_of("a/../../x"), 1);
    assert_eq!(climb_of("../../a/b"), 2);
}

/// `link` に、ディレクトリ `target` への symlink (Windows では junction) を作る。
fn link_directory(target: &Path, link: &Path) {
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success(),
        "mklink /J {link:?} {target:?}"
    );
}

/// symlink と junction (pnpm の配置・外のパッケージ) の先も読み、壊れたものと循環でも止まる。
#[test]
fn installed_object_members_follow_linked_packages() {
    let directory = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = directory.path();
    let modules = root.join("node_modules");
    write_files(
        root,
        &[
            (
                "node_modules/.pnpm/dep@1.0.0/node_modules/dep/index.d.ts",
                "interface Object { should: number }\n",
            ),
            ("src/app.ts", "export {};\n"),
        ],
    );
    write_files(
        outside.path(),
        &[
            ("host/index.d.ts", "interface Object { label: number }\n"),
            ("gone/index.d.ts", "export {};\n"),
        ],
    );
    // mklink は `/` を区切りに読めない (オプションとみなす) ので、部分ごとにつなぐ。
    let store = [".pnpm", "dep@1.0.0", "node_modules", "dep"]
        .iter()
        .fold(modules.clone(), |path, part| path.join(part));
    link_directory(&store, &modules.join("dep"));
    link_directory(
        &outside.path().join("host"),
        &modules.join("@types").join("host"),
    );
    link_directory(root, &modules.join("cycle"));
    link_directory(&outside.path().join("gone"), &modules.join("gone"));
    std::fs::remove_dir_all(outside.path().join("gone")).unwrap();
    assert_eq!(
        object_members(root),
        Some(vec!["label".to_owned(), "should".to_owned()])
    );

    // 外のパッケージ (`link:` の依存など) が bare の指定子で読む依存は、先の祖先の node_modules
    // から探されるので、そこも読む。
    let directory = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_files(
        directory.path(),
        &[("src/app.ts", "export {};\n"), ("node_modules/.keep", "")],
    );
    write_files(
        outside.path(),
        &[
            ("shared/pkg/index.d.ts", "import \"evil\";\nexport {};\n"),
            (
                "shared/node_modules/evil/index.d.ts",
                "interface Object { evil: number }\n",
            ),
        ],
    );
    link_directory(
        &outside.path().join("shared").join("pkg"),
        &directory.path().join("node_modules").join("pkg"),
    );
    assert_eq!(
        object_members(directory.path()),
        Some(vec!["evil".to_owned()])
    );
}

/// `link` に、ファイル `target` への symlink を作る。作れない (Windows で symlink の権限が無い) なら false。
fn link_file(target: &Path, link: &Path) -> bool {
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(target, link);
    match linked {
        Ok(()) => true,
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(1314) => false,
        Err(error) => panic!("could not create symlink {link:?} to {target:?}: {error}"),
    }
}

/// 相対パスの解決先は、ファイルの実体を読む位置とリンクを読む位置で異なり得る。
#[test]
fn installed_type_facts_reject_linked_manifests_and_sources() {
    let scan = |linked: &str, target: (&str, &str)| -> Option<Option<Vec<String>>> {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_files(
            root,
            &[
                ("repo/app.ts", "export {};\n"),
                ("amb/ambient.d.ts", "interface Object { tone: number }\n"),
                target,
            ],
        );
        let link = linked
            .split('/')
            .fold(root.join("repo"), |path, part| path.join(part));
        let target = target
            .0
            .split('/')
            .fold(root.to_path_buf(), |path, part| path.join(part));
        if !link_file(&target, &link) {
            return None;
        }
        Some(object_members(&root.join("repo")))
    };
    let manifest = scan(
        "node_modules/@types/host/package.json",
        (
            "store/pkg/package.json",
            r#"{"types": "../../../../amb/ambient.d.ts"}"#,
        ),
    );
    let Some(manifest) = manifest else {
        eprintln!("skipped: file symlinks are not available");
        return;
    };
    assert_eq!(manifest, None);
    assert_eq!(
        scan(
            "node_modules/@types/host/index.d.ts",
            ("store/pkg/index.d.ts", "import \"dep\";\nexport {};\n"),
        ),
        Some(None)
    );
    assert_eq!(
        scan(
            "node_modules/@types/host/index.d.ts",
            (
                "store/pkg/index.d.ts",
                "interface Object { label: number }\n"
            ),
        ),
        Some(Some(vec!["label".to_owned()]))
    );
}

#[test]
fn object_member_node_kinds_exist_in_both_grammars() {
    for lang in [LangId::Typescript, LangId::Tsx] {
        for kind in [
            "interface_declaration",
            "interface_body",
            "extends_type_clause",
            "type_parameters",
            "property_signature",
            "method_signature",
            "abstract_method_signature",
            "call_signature",
            "construct_signature",
            "index_signature",
            "property_identifier",
            "string",
            "number",
            "comment",
            "generic_type",
            "nested_type_identifier",
            "method_definition",
            "public_field_definition",
            "required_parameter",
            "optional_parameter",
            "variable_declarator",
            "export_statement",
            "identifier",
        ] {
            tree_sitter::Query::new(&lang.ts_language(), &format!("({kind}) @node"))
                .unwrap_or_else(|error| panic!("{lang:?}/{kind}: {error}"));
        }
    }
}
