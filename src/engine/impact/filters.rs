//! impact streaming Pass で使うフィルタ群。
//!
//! ここにまとめる理由:
//!   - import の判定などは、構文木や行の文字列を受け取って結果を返すだけで、state を持たない。
//!   - Pass 2 / Pass 3 の両方から呼ばれる共通ユーティリティ。
//!   - テストを同居させておくと import 文の言語別バリエーションを追加しやすい。
//!
//! Pass 1 の cross-file 収録判定 (`CrossFileFilterContext`) も、判定材料が per-file 定数
//! だけで副作用を持たない同種のフィルタなのでここに置く。
use std::collections::{HashMap, HashSet};

use crate::engine::symbols;
use crate::language::LangId;
use crate::models::impact::{AffectedSymbol, SignatureChange};
use crate::models::symbol::Symbol;

use super::declaration;
use super::import_facts::lang_is_ts_family;
use super::signature::is_symbol_in_changed_lines;
use super::symbol_reach::{self, Visibility};
use super::test_context::is_in_test_context;

/// Pass 1 の cross-file 収録判定に必要な per-file 定数をまとめた借用コンテキスト。
///
/// `should_include_for_cross_file` は affected シンボル 1 件ごとに呼ばれるが、判定材料の
/// うち変化するのは `sym` だけで、残りはすべて「その diff ファイル」に固定された値。
/// ファイルごとに 1 度だけ組み立てて affected ループから使い回す。
pub(super) struct CrossFileFilterContext<'a> {
    pub(super) overrides: symbols::OverrideMethods,
    pub(super) sig_changes: &'a [SignatureChange],
    pub(super) rust_kind_changes: &'a HashSet<String>,
    pub(super) rust_alias_changes: &'a HashSet<String>,
    /// 初期値だけを変えた非公開の Rust の const / static (`declaration::rust_value_only_constants`)。
    pub(super) rust_value_only_constants: &'a HashMap<String, declaration::RustValueOnlyConstant>,
    /// 宣言の行を書き換えても契約が同じ関数 (`declaration::DeclarationProof::unchanged_callables`)。
    pub(super) unchanged_callables: &'a HashSet<String>,
    pub(super) rust_private_method_owners: &'a HashMap<String, declaration::PrivateMethodOwner>,
    pub(super) rust_visible_inherent_methods: &'a HashSet<(usize, usize)>,
    /// 見出しを旧新で比べられた型 (`declaration::LazyOldSide::type_changes`)。
    pub(super) type_changes: &'a HashMap<tree_sitter::Point, bool>,
    /// 変更前は別のファイルから見えていた宣言 (`narrowed::hidden`)。
    pub(super) hidden: &'a HashSet<(usize, usize)>,
    /// 対象ファイルの diff 区間 (`diff::FileSections`。シンボル名が変更行に出現するかの
    /// 照合に使う)。diff 全体を渡しても結果は同じだが、シンボルごとに走査するため遅い。
    pub(super) diff_input: &'a str,
    /// diff の新側パス。
    pub(super) file_path: &'a str,
    pub(super) root: tree_sitter::Node<'a>,
    pub(super) source: &'a [u8],
    pub(super) lang_id: LangId,
    pub(super) published: &'a symbol_reach::Published<'a>,
    /// 新側の実変更行 (`+` 行、0-indexed)。
    pub(super) changed_new_lines: &'a HashSet<usize>,
    /// 新側の削除位置 (`diff::ChangedLineFacts::deletion_gaps`)。
    pub(super) deletion_gaps: &'a HashSet<usize>,
}

impl CrossFileFilterContext<'_> {
    /// affected シンボルを cross-file 参照検索に含めるべきか判定する。
    ///
    /// 5段階のフィルタを適用する：
    /// 1. impl ブロックの型名をスキップ（API に影響しない）
    /// 2. テストコンテキスト内のシンボルをスキップ
    /// 3. ボディのみの変更（シグネチャ変更なし）の関数/メソッドをスキップ
    /// 4. 別のファイルから見えないシンボルをスキップ
    /// 5. 変更された diff 行にシンボル名が出現しない場合スキップ
    ///
    /// `original` は `sym` を作った元のシンボル。判定はすべてこのシンボルで行う
    /// (名前で引き直すと、同名のローカル const・入れ子の関数・非公開メソッドを取り違える)。
    pub(super) fn should_include_for_cross_file(
        &self,
        sym: &AffectedSymbol,
        original: &Symbol,
    ) -> bool {
        // 1. impl ブロックの型名とモジュール宣言をスキップ
        // モジュール宣言（例: `pub mod tensor`）は API サーフェスを変更しない。
        // 実際の内容変更は diff 内のモジュール自身のファイルから検出される。
        if matches!(sym.kind.as_str(), "impl" | "module")
            || (sym.kind == "type"
                && (self.lang_id != LangId::Rust || !self.rust_alias_changes.contains(&sym.name)))
        {
            return false;
        }
        // Rust の type はモジュール直下の type alias のときだけ判定対象にする
        // (impl / trait の関連型は名前だけの cross-file 探索に流さない)。
        let overlapping = if self.lang_id == LangId::Rust && sym.kind == "type" {
            Some(original)
                .filter(|candidate| declaration::rust_module_alias(self.root, candidate).is_some())
        } else {
            Some(original)
        };
        // 2. テストコンテキスト内のシンボルをスキップ
        if overlapping.is_some_and(|s| {
            is_in_test_context(
                self.root,
                self.source,
                &s.range,
                self.lang_id,
                self.file_path,
            )
        }) {
            return false;
        }
        // 3. ボディのみの変更の関数/メソッドをスキップ
        if (sym.kind == "function" || sym.kind == "method")
            && !self.sig_changes.iter().any(|sc| sc.name == sym.name)
            && !(self.lang_id == LangId::Rust && self.rust_kind_changes.contains(&sym.name))
        {
            return false;
        }
        // 3'. 関数を束縛する変数も、呼び出し方と戻り値が同じなら同じ扱いにする。
        if sym.kind == "variable" && self.unchanged_callables.contains(&sym.name) {
            return false;
        }
        // 3a. Kotlin/Java/Swift/TS/C# の `override` メソッドは親 interface/class から
        // 呼ばれるため cross-file caller を追跡できない。親 API のシグネチャは不変なので
        // 下流互換性にも影響せず、本体変更は impl 変更として扱い api.mod から除外する。
        if (sym.kind == "function" || sym.kind == "method")
            && overlapping.is_some_and(|s| {
                self.overrides
                    .contains(self.root, self.source, self.lang_id, &s.range)
            })
        {
            return false;
        }
        // 3b. 見出しを比べられた型は、使う側に響く変更だけを探す。
        let start = tree_sitter::Point::new(original.range.start.line, original.range.start.column);
        let header_change = self.type_changes.get(&start).copied();
        if header_change == Some(false) {
            return false;
        }
        // 比べられなければ、宣言ヘッダ行が変更されていない型シンボルをスキップ。
        // 型宣言ノードの開始行 (= シンボル range の開始行) が新側変更行に含まれない場合は、
        // body 内の変更や、名前を言及する docblock コメント (`* class Foo`) / 文字列の変更が
        // あっても他ファイルのクラス参照へ伝播しない。docblock コメントは AST 上の型宣言ノードに
        // 含まれない別ノードなので、宣言開始行と変更行の交差で判定すればコメント/文字列の名前
        // 言及を確実に除外できる (GitLab #35: クラス参照の過剰列挙、テキスト照合の誤マッチを排除)。
        // 宣言開始行のみを見るため `trait GuestMemory` のような単一行ヘッダにも、フリー関数の
        // シグネチャ行に型名が出現するだけのケースにも正しく作用する。
        if matches!(
            sym.kind.as_str(),
            "trait" | "struct" | "class" | "interface" | "enum" | "union"
        ) && let Some(s) = overlapping
            && header_change.is_none()
            && !self.changed_new_lines.contains(&s.range.start.line)
        {
            return false;
        }
        // 3c. オブジェクト直下に重複しないメンバーを足しただけなら検索を省く。
        // 式の内側の追加や削除は宣言名が差分に出なくても参照側に届く (5)。
        let added_members_only = (sym.kind == "variable")
            .then(|| js_ts_object_initializer(self.root, self.lang_id, &original.range))
            .flatten()
            .map(|object| {
                adds_only_object_members(object, original, self.source, self.changed_new_lines)
            });
        if added_members_only == Some(true)
            && (self.deletion_gaps.is_empty()
                || !crate::engine::diff::has_deletion_in_new_range(
                    self.diff_input,
                    self.file_path,
                    original.range.start.line,
                    original.range.end.line,
                ))
        {
            return false;
        }
        // 4. 別のファイルから見えないシンボルをスキップ
        if !overlapping.is_some_and(|s| {
            (self.lang_id == LangId::Rust && declaration::is_rust_file_root_symbol(self.root, s))
                || (self.lang_id == LangId::Rust
                    && self.rust_private_method_owners.contains_key(&s.name)
                    && declaration::rust_private_inherent_method(self.root, self.source, s)
                        .is_some())
                || [self.rust_visible_inherent_methods, self.hidden]
                    .iter()
                    .any(|seen| seen.contains(&(s.range.start.line, s.range.start.column)))
                || symbol_reach::visibility(self.root, self.source, self.lang_id, s, self.published)
                    != Visibility::File
        }) {
            return false;
        }
        // 5. 変更行にシンボル名が出現しない場合スキップ。
        // ただしシグネチャ変更が検出済みのシンボルは除外しない。複数行の引数リストへの
        // 引数追加 (`+    b: u32,`) は変更行に名前が出ないが、宣言ヘッダの比較で呼び出し
        // 契約の変更と確定している (`declaration::reconcile_declaration_changes`)。
        // 初期値だけを変えた非公開の Rust の const / static も除外しない。名前の有無は同じ
        // ファイルのほかの差分 (テストの追加など) で変わるので使わず、参照の位置で振り分ける
        // (パターンや配列長などの値をコンパイル時に使う参照は blocking、関数の本体で読むだけの
        // 参照は情報提供。`rust_const_value`)。
        if !self.sig_changes.iter().any(|sc| sc.name == sym.name)
            && header_change != Some(true)
            && !self.rust_alias_changes.contains(&sym.name)
            && !self.rust_value_only_constants.contains_key(&sym.name)
            && !added_members_only.is_some_and(|added_only| {
                !added_only
                    || super::symbol_range_has_deletion(
                        original.range.start.line,
                        original.range.end.line,
                        self.deletion_gaps,
                    )
            })
            && !is_symbol_in_changed_lines(self.diff_input, self.file_path, &sym.name, self.lang_id)
        {
            return false;
        }
        // 6. 新規追加シンボル (change_type == "added") は cross-file caller がまだない
        //    ため検索対象から除外する。同一 commit 内で追加された caller は他ファイルの
        //    シンボル変更経由で別途検出されるため、本シンボル単独の cross-file 探索は
        //    ノイズだけが残る。新規ファイルの全シンボルがここで除外される。
        if sym.change_type == "added" {
            return false;
        }
        true
    }
}

/// 括弧や TS の型表記を外した初期値がオブジェクトのとき、そのノードを返す。
fn js_ts_object_initializer<'a>(
    root: tree_sitter::Node<'a>,
    lang_id: LangId,
    range: &crate::models::location::Range,
) -> Option<tree_sitter::Node<'a>> {
    let mut value = js_ts_variable_value(root, lang_id, range)?;
    loop {
        match value.kind() {
            "object" => return Some(value),
            "parenthesized_expression" | "as_expression" | "satisfies_expression" => {
                value = value
                    .named_children(&mut value.walk())
                    .find(|n| !n.is_extra())?;
            }
            _ => return None,
        }
    }
}

fn adds_only_object_members(
    object: tree_sitter::Node<'_>,
    symbol: &Symbol,
    source: &[u8],
    added: &HashSet<usize>,
) -> bool {
    let start = object.start_position().row;
    let end = object.end_position().row;
    // 宣言・括弧・as const・オブジェクトの境界も元の行にあることを確かめる。
    if object.has_error()
        || (symbol.range.start.line..=start)
            .chain(end..=symbol.range.end.line)
            .any(|line| added.contains(&line))
    {
        return false;
    }
    let rows = |node: tree_sitter::Node<'_>| node.start_position().row..=node.end_position().row;
    let touches = |node| rows(node).any(|line| added.contains(&line));
    let is_new = |node| rows(node).all(|line| added.contains(&line));
    let mut existing = HashSet::new();
    let mut inserted = HashSet::new();
    for member in object.named_children(&mut object.walk()) {
        if member.is_extra() {
            // 追加したブロックコメントが既存の行を覆う場合は証明できない。
            if touches(member) && !is_new(member) {
                return false;
            }
            continue;
        }
        let Some(name) = object_member_name(member, source) else {
            return false;
        };
        if is_new(member) {
            inserted.insert(name);
            continue;
        }
        // key と value の間のコメントや空行は値を変えない。
        if touches(member)
            && (member.kind() != "pair"
                || member
                    .children(&mut member.walk())
                    .any(|part| touches(part) && !(part.is_extra() && is_new(part))))
        {
            return false;
        }
        existing.insert(name);
    }
    inserted.is_disjoint(&existing)
}

/// spread や計算されたキーは既存メンバーを上書きし得る。
fn object_member_name<'a>(
    member: tree_sitter::Node<'_>,
    source: &'a [u8],
) -> Option<std::borrow::Cow<'a, str>> {
    let mut key = match member.kind() {
        "pair" => member.child_by_field_name("key")?,
        "method_definition" => member.child_by_field_name("name")?,
        "shorthand_property_identifier" => member,
        _ => return None,
    };
    if key.kind() == "computed_property_name" {
        key = key
            .named_children(&mut key.walk())
            .find(|n| !n.is_extra())?;
        if !matches!(key.kind(), "string" | "number") {
            return None;
        }
    }
    let raw = key.utf8_text(source).ok()?;
    let raw = match key.kind() {
        "property_identifier" | "shorthand_property_identifier" => raw,
        "string" => crate::engine::js_string::quoted_contents(raw)?,
        // Number の安全な整数範囲の正準 10 進表記は、文字列キーと直接比較できる。
        "number"
            if raw
                .parse::<u64>()
                .is_ok_and(|n| n < (1 << 53) && n.to_string() == raw) =>
        {
            raw
        }
        _ => return None,
    };
    let name = crate::engine::js_string::decoded(raw)?;
    (name != "__proto__").then_some(name)
}

/// variable シンボルの range (variable_declarator 全体) から JS/TS の初期化子ノードを返す。
/// 対象言語外・ノード不一致・value 欠落は `None`。
fn js_ts_variable_value<'a>(
    root: tree_sitter::Node<'a>,
    lang_id: LangId,
    range: &crate::models::location::Range,
) -> Option<tree_sitter::Node<'a>> {
    if !matches!(
        lang_id,
        LangId::Javascript | LangId::Typescript | LangId::Tsx
    ) {
        return None;
    }
    let start = tree_sitter::Point {
        row: range.start.line,
        column: range.start.column,
    };
    let end = tree_sitter::Point {
        row: range.end.line,
        column: range.end.column,
    };
    // variable シンボルの range は variable_declarator 全体を指す。念のため祖先方向にも辿る。
    let mut cur = root.descendant_for_point_range(start, end);
    while let Some(n) = cur {
        if n.kind() == "variable_declarator" {
            return n.child_by_field_name("value");
        }
        cur = n.parent();
    }
    None
}

/// 同一ファイル判定。
///
/// 参照側 (`refs` の走査結果を `--dir` で strip したパス) も変更側 (`--relative` 付き
/// `git diff` 由来の new_path) も `--dir` 相対なので完全一致で判定する。
/// 旧実装は `ref_path.ends_with("/{source_path}")` も許していたため、`src/util.ts` を
/// 変更すると `packages/app/src/util.ts` の呼び出し側まで「同じファイル内の参照」として
/// 捨てていた (見逃し)。後方一致は参照パスが絶対パスだった頃の名残で、現在の経路では
/// 参照パスは常に `--dir` 相対になる。
pub(super) fn is_same_source_file(ref_path: &str, source_path: &str) -> bool {
    ref_path == source_path
}

/// import・再公開の宣言になりうるノードの種別。名前を取り込む宣言だけを並べる
/// (PHP の `require` / `include` の引数はパスを組み立てる式で、中の名前は普通の利用なので入れない)。
fn import_node_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Rust => &["use_declaration"],
        LangId::Javascript => &["import_statement", "export_statement"],
        LangId::Typescript | LangId::Tsx => {
            &["import_statement", "import_alias", "export_statement"]
        }
        LangId::C => &["preproc_include"],
        // C++20 の `import name;` には専用のノードが無く、宣言か式文として読まれる。
        LangId::Cpp => &["preproc_include", "declaration", "expression_statement"],
        LangId::Python => &[
            "import_statement",
            "import_from_statement",
            "future_import_statement",
        ],
        LangId::Go | LangId::Java | LangId::Swift => &["import_declaration"],
        LangId::Kotlin => &["import_header"],
        // トレイトの `use` は `use_declaration`、クロージャの `use` は `anonymous_function_use_clause`。
        LangId::Php => &["namespace_use_declaration"],
        LangId::CSharp => &["using_directive"],
        LangId::Bash => &["command"],
        LangId::Ruby => &["call"],
        LangId::Zig => &["variable_declaration", "using_namespace_declaration"],
        // lexer-only 言語は AST を持たない。
        LangId::Xojo => &[],
    }
}

/// `import_node_kinds` のノードのうち、取り込む名前が並ぶ範囲を返す (import でなければ空)。
fn import_ranges(node: tree_sitter::Node<'_>, source: &[u8]) -> Vec<std::ops::Range<usize>> {
    let whole = |is_import: bool| is_import.then(|| node.byte_range()).into_iter().collect();
    match node.kind() {
        "export_statement" => whole(
            node.child_by_field_name("source").is_some()
                || node
                    .named_children(&mut node.walk())
                    .any(|child| child.kind() == "export_clause"),
        ),
        // C# の `using A = B;` は型の別名の宣言。`A` での利用は名前で探せないので、この行を利用として残す。
        "using_directive" => whole(node.child_by_field_name("name").is_none()),
        "declaration" | "expression_statement" => whole(is_cpp_module_import(node, source)),
        "call" => whole(is_ruby_require(node, source)),
        "command" => bash_sourced_file(node, source)
            .map(|file| file.byte_range())
            .into_iter()
            .collect(),
        "variable_declaration" | "using_namespace_declaration" => zig_import_ranges(node, source),
        _ => whole(true),
    }
}

/// C++20 のモジュールの `import name;` / `import <header>;` か。
fn is_cpp_module_import(statement: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    source[statement.byte_range()]
        .strip_prefix(b"import")
        .is_some_and(|rest| {
            let name = rest.trim_ascii_start();
            name.len() < rest.len()
                && name
                    .first()
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || b"_<\"".contains(byte))
                && !name.iter().any(|byte| b"=({".contains(byte))
        })
}

/// Ruby の `require 'x'` / `require_relative 'x'` か。引数が文字列 1 つのときだけで、パスを式で組み立てる形や
/// 自作の `require :name, String` は含めない。
fn is_ruby_require(call: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    call.child_by_field_name("method").is_some_and(|method| {
        matches!(
            &source[method.byte_range()],
            b"require" | b"require_relative"
        )
    }) && call.child_by_field_name("receiver").is_none()
        && call
            .child_by_field_name("arguments")
            .filter(|arguments| arguments.named_child_count() == 1)
            .and_then(|arguments| arguments.named_child(0))
            .is_some_and(|path| {
                path.kind() == "string"
                    && path
                        .named_children(&mut path.walk())
                        .all(|part| part.kind() != "interpolation")
            })
}

/// Bash の `source x` / `. x` が読み込むファイルの名前。コマンド置換で組み立てたパスと、ファイルに渡す
/// 引数は含めない。
fn bash_sourced_file<'a>(
    command: tree_sitter::Node<'a>,
    source: &[u8],
) -> Option<tree_sitter::Node<'a>> {
    let name = command.child_by_field_name("name")?;
    let file = command.child_by_field_name("argument")?;
    (matches!(&source[name.byte_range()], b"source" | b".") && file.kind() == "word")
        .then_some(file)
}

/// Zig の宣言がそのまま束縛する `@import("x.zig").a` の範囲。取り込み先を選ぶ `if` / `switch` の枝も含む。
/// 呼び出し・型の注釈・代入・ほかの式の中の `@import("x.zig").a` は、取り込みではなく利用。
fn zig_import_ranges(
    declaration: tree_sitter::Node<'_>,
    source: &[u8],
) -> Vec<std::ops::Range<usize>> {
    // `_ = ...` は値を捨てるだけなので、束縛と同じに扱う。
    let binds = declaration.children(&mut declaration.walk()).any(|child| {
        matches!(child.kind(), "const" | "var" | "usingnamespace")
            || source[child.byte_range()] == *b"_"
    });
    if !binds || declaration.child_by_field_name("type").is_some() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut pending: Vec<_> = last_operand(declaration).into_iter().collect();
    while let Some(value) = pending.pop() {
        let mut cursor = value.walk();
        match value.kind() {
            "if_expression" => {
                let condition = value.child_by_field_name("condition");
                pending.extend(
                    value
                        .named_children(&mut cursor)
                        .filter(|branch| Some(*branch) != condition),
                );
            }
            "switch_expression" => pending.extend(
                value
                    .named_children(&mut cursor)
                    .filter(|case| case.kind() == "switch_case")
                    .filter_map(last_operand),
            ),
            _ if is_zig_import(value, source) => ranges.push(value.byte_range()),
            _ => {}
        }
    }
    ranges.sort_unstable_by_key(|range| range.start);
    ranges
}

/// `@import("x.zig")` か、そこから名前だけをたどる `@import("x.zig").a.b` か。
fn is_zig_import(mut value: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    while value.kind() == "field_expression"
        && let Some(object) = value.child_by_field_name("object")
    {
        value = object;
    }
    value.kind() == "builtin_function"
        && value
            .named_child(0)
            .is_some_and(|name| source[name.byte_range()] == *b"@import")
}

/// コメントを除いた最後の名前付きの子 (宣言の右辺や `switch` の枝の値)。
fn last_operand(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .last()
}

/// 構文エラーのあるファイルで、参照のある文が import と言えるかを行の文字列から判定する。見るのはその言語の
/// 書き方だけ。Rust と JS / TS は、構文木で確かめられなければ import とみなさない。
fn is_import_text(lang: LangId, statement: &str) -> bool {
    match lang {
        LangId::Rust | LangId::Javascript | LangId::Typescript | LangId::Tsx => false,
        LangId::Python => {
            statement.starts_with("import ")
                || (statement.starts_with("from ") && statement.contains(" import "))
        }
        LangId::Go | LangId::Java | LangId::Kotlin | LangId::Swift => {
            statement.starts_with("import ")
        }
        LangId::C => statement.starts_with("#include "),
        LangId::Cpp => statement.starts_with("#include ") || statement.starts_with("import "),
        // `use (` はクロージャの変数の受け渡し。
        LangId::Php => statement.starts_with("use ") && !statement.starts_with("use ("),
        // `using var a = ...` / `using (...)` は資源の管理、`using A = B` は型の別名。
        LangId::CSharp => statement.starts_with("using ") && !statement.contains(['=', '(']),
        // パスが文字列だけの `require` に限る。
        LangId::Ruby => statement
            .strip_prefix("require_relative")
            .or_else(|| statement.strip_prefix("require"))
            .map(|path| path.trim_matches([' ', '(', ')']))
            .is_some_and(|path| {
                ['\'', '"'].into_iter().any(|quote| {
                    path.strip_prefix(quote)
                        .and_then(|rest| rest.strip_suffix(quote))
                        .is_some_and(|name| !name.contains(quote) && !name.contains("#{"))
                })
            }),
        // `@import("x.zig").a` の前に呼び出しがあるか、後に何か続けば、取り込んだ名前をその場で使っている。
        LangId::Zig => statement
            .split_once("@import(")
            .filter(|(head, _)| !head.contains('('))
            .and_then(|(_, rest)| rest.split_once(')'))
            .is_some_and(|(_, names)| {
                names
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_'))
            }),
        LangId::Bash | LangId::Xojo => false,
    }
}

/// import・再公開の宣言の範囲。参照ごとの祖先走査を避け、ファイルごとに一度作る。
#[derive(Default)]
pub(super) struct ImportSpans {
    lang: Option<LangId>,
    /// 構文エラーがあり、宣言の範囲を証明できない。
    has_error: bool,
    spans: Vec<std::ops::Range<usize>>,
    escaped_names: HashSet<String>,
}

impl ImportSpans {
    pub(super) fn build(mut node: tree_sitter::Node<'_>, lang: LangId, source: &[u8]) -> Self {
        while let Some(parent) = node.parent() {
            node = parent;
        }
        let mut index = Self {
            lang: Some(lang),
            has_error: node.has_error(),
            ..Self::default()
        };
        if index.has_error {
            return index;
        }
        let kinds = import_node_kinds(lang);
        let check_escapes = lang_is_ts_family(lang) && source.contains(&b'\\');
        let _ = crate::engine::tree_walk::walk_preorder(
            node,
            crate::engine::tree_walk::Children::Named,
            |node, _| {
                if kinds.contains(&node.kind()) {
                    let ranges = import_ranges(node, source);
                    if !ranges.is_empty() {
                        index.spans.extend(ranges);
                        if !check_escapes || node.kind() == "import_statement" {
                            return std::ops::ControlFlow::Continue(
                                crate::engine::tree_walk::Walk::Skip,
                            );
                        }
                    }
                }
                // refs は元の綴りで探すため、import の外で escape された名前は追跡を証明できない。
                if check_escapes
                    && node.named_child_count() == 0
                    && crate::engine::js_occurrence::identifier_kind(node.kind())
                    && let Ok(raw) = node.utf8_text(source)
                    && raw.contains('\\')
                    && let Some(name) = crate::engine::js_string::decoded(raw)
                {
                    index.escaped_names.insert(name.into_owned());
                }
                std::ops::ControlFlow::<(), _>::Continue(crate::engine::tree_walk::Walk::Descend)
            },
        );
        index
    }

    /// 参照が import・再公開の宣言にあるか。`line` (前後の空白を除いた行) と `column` は、構文エラーの
    /// あるファイルでだけ使う。
    pub(super) fn is_import(
        &self,
        node: tree_sitter::Node<'_>,
        source: &[u8],
        line: &str,
        column: usize,
    ) -> bool {
        self.contains(node)
            || self.lang.is_some_and(|lang| {
                (lang_is_ts_family(lang) && is_commonjs_require_binding(node, source))
                    || (self.has_error
                        && is_import_text(lang, statement_segment_at_column(line, column).trim()))
            })
    }

    fn contains(&self, node: tree_sitter::Node<'_>) -> bool {
        self.spans
            .partition_point(|span| span.start <= node.start_byte())
            .checked_sub(1)
            .is_some_and(|index| node.end_byte() <= self.spans[index].end)
    }

    pub(super) fn same_named_specifier(&self, node: tree_sitter::Node<'_>, source: &[u8]) -> bool {
        let Some(spec) = node.parent() else {
            return false;
        };
        if !matches!(spec.kind(), "import_specifier" | "export_specifier") {
            return false;
        }
        let Some(name) = spec.child_by_field_name("name") else {
            return false;
        };
        let Some(alias) = spec.child_by_field_name("alias") else {
            return name == node;
        };
        if spec.kind() != "import_specifier" || (node != name && node != alias) {
            return false;
        }
        let Some(local) = super::ts_const_aliases::import_name(alias, source) else {
            return false;
        };
        !self.escaped_names.contains(local.as_ref())
            && super::ts_const_aliases::import_name(name, source)
                .is_some_and(|imported| imported == local)
    }
}

/// JS/TS の参照ノードが CommonJS の import の束縛位置にあるか。
///
/// import とみなすのは次の 2 つだけ (どちらも括弧は透過する):
/// - `require(...)` を初期化子に持つ変数宣言の束縛パターン (`const { foo } = require('./a')`
///   の束縛名・`{ foo: bar }` の取り出すキー・入れ子・既定値付き・rest)。既定値の式と
///   computed key の式はパターン内でも実行される式なので含めない
///   (`const { foo = foo(1) } = ...` の 2 つ目の `foo` は呼び出し)。
/// - 初期化子そのものが `require(...).foo` の変数宣言の `foo` (`const foo = require('./a').foo`)。
///
/// それ以外 (`require('./a').foo(1)` の呼び出し、同じ宣言の別の declarator、代入式
/// `x = require('./a').foo`、`require('./a').sub` の分割代入など) は import と証明しない
/// (呼び出し元として blocking 側に残す)。callee は素の `require` 識別子に限る。
fn is_commonjs_require_binding(node: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let is_field = |parent: tree_sitter::Node<'_>, field: &str, child: tree_sitter::Node<'_>| {
        parent
            .child_by_field_name(field)
            .is_some_and(|n| n.id() == child.id())
    };
    // `const foo = require('./a').foo;`
    if let Some(member) = node.parent()
        && member.kind() == "member_expression"
        && is_field(member, "property", node)
        && member
            .child_by_field_name("object")
            .is_some_and(|object| is_require_call(unwrap_parens(object), source))
    {
        let mut value = member;
        while let Some(parent) = value.parent()
            && parent.kind() == "parenthesized_expression"
        {
            value = parent;
        }
        return value.parent().is_some_and(|declarator| {
            declarator.kind() == "variable_declarator" && is_field(declarator, "value", value)
        });
    }
    // 束縛パターンを宣言まで辿る。実行される式 (既定値・computed key) へ入った時点で証明しない。
    let mut child = node;
    while let Some(parent) = child.parent() {
        match parent.kind() {
            "object_pattern" | "array_pattern" | "rest_pattern" => {}
            "object_assignment_pattern" | "assignment_pattern" => {
                if !is_field(parent, "left", child) {
                    return false;
                }
            }
            "pair_pattern" => {
                // 取り出すキーは静的な名前だけ (computed key は式)。
                if is_field(parent, "key", child) {
                    if child.kind() == "computed_property_name" {
                        return false;
                    }
                } else if !is_field(parent, "value", child) {
                    return false;
                }
            }
            "variable_declarator" => {
                return is_field(parent, "name", child)
                    && parent
                        .child_by_field_name("value")
                        .is_some_and(|value| is_require_call(unwrap_parens(value), source));
            }
            _ => return false,
        }
        child = parent;
    }
    false
}

/// 冗長な括弧を外す。
fn unwrap_parens(mut node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    while node.kind() == "parenthesized_expression"
        && let Some(inner) = node.named_child(0)
    {
        node = inner;
    }
    node
}

/// 素の `require` 識別子を callee とする呼び出し (`require('./a')`) か。
fn is_require_call(node: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    node.kind() == "call_expression"
        && node.child_by_field_name("function").is_some_and(|callee| {
            callee.kind() == "identifier" && callee.utf8_text(source).ok() == Some("require")
        })
}

fn statement_segment_at_column(ctx: &str, column: usize) -> &str {
    let mut col = column.min(ctx.len());
    while col > 0 && !ctx.is_char_boundary(col) {
        col -= 1;
    }
    let start = ctx[..col].rfind(';').map_or(0, |ix| ix + 1);
    let end = ctx[col..].find(';').map_or(ctx.len(), |ix| col + ix);
    &ctx[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::impact::HunkInfo;

    // --- CrossFileFilterContext::should_include_for_cross_file ---

    /// `src/lib.rs` の 1 行目 (0-indexed 0) を書き換えた unified diff を作る。
    fn one_line_diff(new_line: &str) -> String {
        format!("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,1 @@\n-// old\n+{new_line}\n",)
    }

    fn affected(name: &str, kind: &str, change_type: &str) -> AffectedSymbol {
        AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: name.to_string(),
            kind: kind.to_string(),
            change_type: change_type.to_string(),
        }
    }

    /// Pass 1 と同じく、hunk に重なるシンボルを affected の元のシンボルとして選ぶ
    /// (これらのテストの fixture では名前が一意)。該当が無い名前はフィルタ 1 で
    /// シンボルを見る前に除外されるケースなので、先頭のシンボルで代用する。
    fn original_for<'a>(syms: &'a [Symbol], name: &str, hunks: &[HunkInfo]) -> &'a Symbol {
        syms.iter()
            .find(|s| s.name == name && super::super::symbol_overlaps_hunks(s, hunks))
            .or_else(|| syms.first())
            .expect("fixture has at least one symbol")
    }

    /// 1 行目全体を hunk とみなす per-file 定数を組み立ててから判定を実行する。
    fn include_for_rust(
        source: &str,
        sym: &AffectedSymbol,
        sig_changes: &[SignatureChange],
        changed_lines: &[usize],
    ) -> bool {
        include_for_rust_with_alias_changes(source, sym, sig_changes, changed_lines, &[])
    }

    fn include_for_rust_with_alias_changes(
        source: &str,
        sym: &AffectedSymbol,
        sig_changes: &[SignatureChange],
        changed_lines: &[usize],
        alias_changes: &[&str],
    ) -> bool {
        let bytes = source.as_bytes();
        let tree = crate::engine::parser::parse_source(bytes, LangId::Rust).expect("parse");
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, bytes, LangId::Rust).expect("symbols");
        let hunks = vec![HunkInfo {
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 1,
        }];
        let diff_input = one_line_diff(source.lines().next().unwrap_or_default());
        let changed_new_lines: HashSet<usize> = changed_lines.iter().copied().collect();
        let deletion_gaps =
            crate::engine::diff::extract_changed_line_facts(&diff_input, "src/lib.rs")
                .deletion_gaps;
        let rust_alias_changes: HashSet<String> = alias_changes
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        let ctx = CrossFileFilterContext {
            overrides: Default::default(),
            published: &symbol_reach::Published::default(),
            rust_kind_changes: &HashSet::new(),
            rust_alias_changes: &rust_alias_changes,
            rust_value_only_constants: &HashMap::new(),
            unchanged_callables: &HashSet::new(),
            type_changes: &HashMap::new(),
            rust_private_method_owners: &HashMap::new(),
            rust_visible_inherent_methods: &HashSet::new(),
            hidden: &HashSet::new(),
            sig_changes,
            diff_input: &diff_input,
            file_path: "src/lib.rs",
            root,
            source: bytes,
            lang_id: LangId::Rust,
            changed_new_lines: &changed_new_lines,
            deletion_gaps: &deletion_gaps,
        };
        ctx.should_include_for_cross_file(sym, original_for(&syms, &sym.name, &hunks))
    }

    fn sig_change(name: &str) -> SignatureChange {
        SignatureChange {
            name: name.to_string(),
            old_signature: "fn foo()".to_string(),
            new_signature: "fn foo(a: usize)".to_string(),
        }
    }

    // 1. impl owner / モジュール宣言は AST を見る前に除外される
    #[test]
    fn cross_file_filter_skips_impl_and_module_kind() {
        let source = "pub fn foo(a: usize) -> usize { a }\n";
        assert!(!include_for_rust(
            source,
            &affected("Foo", "impl", "modified"),
            &[sig_change("Foo")],
            &[0]
        ));
        assert!(!include_for_rust(
            source,
            &affected("foo", "module", "modified"),
            &[sig_change("foo")],
            &[0]
        ));
    }

    #[test]
    fn cross_file_filter_includes_rust_type_alias_without_pub() {
        assert!(!include_for_rust(
            "pub type Id = u64;\n",
            &affected("Id", "type", "modified"),
            &[],
            &[0]
        ));
        for source in [
            "type Id = u64;\n",
            "pub(crate) type Id = u64;\n",
            "pub type Id = u64;\n",
        ] {
            assert!(include_for_rust_with_alias_changes(
                source,
                &affected("Id", "type", "modified"),
                &[],
                &[0],
                &["Id"]
            ));
        }
    }

    // シグネチャ変更のある exported fn は cross-file 検索に含める
    #[test]
    fn cross_file_filter_includes_exported_fn_with_signature_change() {
        let source = "pub fn foo(a: usize) -> usize { a }\n";
        assert!(include_for_rust(
            source,
            &affected("foo", "function", "modified"),
            &[sig_change("foo")],
            &[0]
        ));
    }

    // 3. シグネチャ変更が無い (= ボディのみ変更) 関数は除外
    #[test]
    fn cross_file_filter_skips_body_only_change() {
        let source = "pub fn foo(a: usize) -> usize { a }\n";
        assert!(!include_for_rust(
            source,
            &affected("foo", "function", "modified"),
            &[],
            &[0]
        ));
    }

    #[test]
    fn cross_file_filter_skips_private_function_inside_inline_module() {
        let source = "mod inner { fn foo(a: usize) -> usize { a } }\n";
        assert!(!include_for_rust(
            source,
            &affected("foo", "function", "modified"),
            &[sig_change("foo")],
            &[0]
        ));
    }

    // 6. 新規追加シンボルは cross-file caller がまだ無いため除外
    #[test]
    fn cross_file_filter_skips_added_symbol() {
        let source = "pub fn foo(a: usize) -> usize { a }\n";
        assert!(!include_for_rust(
            source,
            &affected("foo", "function", "added"),
            &[sig_change("foo")],
            &[0]
        ));
    }

    /// TS ソース + 指定 diff で `should_include_for_cross_file` を評価する (3c フィルタ用)。
    fn include_for_ts(
        source: &str,
        sym: &AffectedSymbol,
        diff_input: &str,
        changed_lines: &[usize],
        hunks: Vec<HunkInfo>,
    ) -> bool {
        let bytes = source.as_bytes();
        let tree = crate::engine::parser::parse_source(bytes, LangId::Typescript).expect("parse");
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, bytes, LangId::Typescript).expect("symbols");
        let changed_new_lines: HashSet<usize> = changed_lines.iter().copied().collect();
        let deletion_gaps =
            crate::engine::diff::extract_changed_line_facts(diff_input, "mod.ts").deletion_gaps;
        let ctx = CrossFileFilterContext {
            overrides: Default::default(),
            published: &symbol_reach::Published::default(),
            rust_kind_changes: &HashSet::new(),
            rust_alias_changes: &HashSet::new(),
            rust_value_only_constants: &HashMap::new(),
            unchanged_callables: &HashSet::new(),
            type_changes: &HashMap::new(),
            rust_private_method_owners: &HashMap::new(),
            rust_visible_inherent_methods: &HashSet::new(),
            hidden: &HashSet::new(),
            sig_changes: &[],
            diff_input,
            file_path: "mod.ts",
            root,
            source: bytes,
            lang_id: LangId::Typescript,
            changed_new_lines: &changed_new_lines,
            deletion_gaps: &deletion_gaps,
        };
        ctx.should_include_for_cross_file(sym, original_for(&syms, &sym.name, &hunks))
    }

    // 3c. オブジェクトリテラル変数への「メンバー追加のみ」変更は cross-file 検索から除外
    #[test]
    fn cross_file_filter_skips_object_literal_member_addition_only() {
        let source = "export function alpha(): number {\n  return 1;\n}\nexport const api = {\n  alpha,\n  gamma,\n};\n";
        let diff = "--- a/mod.ts\n+++ b/mod.ts\n@@ -4,3 +4,4 @@\n export const api = {\n   alpha,\n+  gamma,\n };\n";
        let hunks = vec![HunkInfo {
            old_start: 4,
            old_count: 3,
            new_start: 4,
            new_count: 4,
        }];
        assert!(!include_for_ts(
            source,
            &affected("api", "variable", "modified"),
            diff,
            &[5],
            hunks
        ));
    }

    // 3c. メンバーの書き換え (`-` 行が range 内) を含む場合は従来どおり cross-file 検索に含める
    #[test]
    fn cross_file_filter_keeps_object_literal_member_rewrite() {
        let source = "export function alpha(): number {\n  return 1;\n}\nexport const api = {\n  alpha,\n  beta: betaV2, // api member rewrite\n};\n";
        let diff = "--- a/mod.ts\n+++ b/mod.ts\n@@ -4,4 +4,4 @@\n export const api = {\n   alpha,\n-  beta,\n+  beta: betaV2, // api member rewrite\n };\n";
        let hunks = vec![HunkInfo {
            old_start: 4,
            old_count: 4,
            new_start: 4,
            new_count: 4,
        }];
        assert!(include_for_ts(
            source,
            &affected("api", "variable", "modified"),
            diff,
            &[5],
            hunks
        ));
    }

    // 5. 複数行のオブジェクトリテラル変数は、名前が変更行に無くてもメンバーの削除・値の書き換えが
    // あれば除外しない (名前が宣言ヘッダ行にしか無いため、フィルタ 5 では判定できない)。
    // `as const` で包んだものも同じ。直前の別宣言の削除と新しいメンバーの追加は除外する。
    #[test]
    fn cross_file_filter_keeps_multi_line_object_member_removal_without_name_on_changed_lines() {
        // (ラベル, 変更後のメンバー行, diff の hunk (ヘッダ込み), cross-file 検索に含めるか)
        let cases = [
            (
                "末尾のメンバー削除",
                "  alpha: 1,\n",
                "@@ -1,4 +1,3 @@\n export const api = {\n   alpha: 1,\n-  beta: 2,\n }SUFFIX;\n",
                true,
            ),
            (
                "先頭のメンバー削除",
                "  alpha: 1,\n",
                "@@ -1,4 +1,3 @@\n export const api = {\n-  beta: 2,\n   alpha: 1,\n }SUFFIX;\n",
                true,
            ),
            (
                "唯一のメンバー削除",
                "",
                "@@ -1,3 +1,2 @@\n export const api = {\n-  beta: 2,\n }SUFFIX;\n",
                true,
            ),
            (
                "-U0 のメンバー削除",
                "  alpha: 1,\n",
                "@@ -3 +2,0 @@\n-  beta: 2,\n",
                true,
            ),
            (
                "値の書き換え",
                "  alpha: 2,\n",
                "@@ -1,3 +1,3 @@\n export const api = {\n-  alpha: 1,\n+  alpha: 2,\n }SUFFIX;\n",
                true,
            ),
            (
                "対照: メンバー追加のみ",
                "  alpha: 1,\n  beta: 2,\n",
                "@@ -1,3 +1,4 @@\n export const api = {\n   alpha: 1,\n+  beta: 2,\n }SUFFIX;\n",
                false,
            ),
            (
                "対照: メンバー追加 + 直前の別の宣言の削除",
                "  alpha: 1,\n  beta: 2,\n",
                "@@ -1,4 +1,4 @@\n-export const before = 1;\n export const api = {\n   alpha: 1,\n+  beta: 2,\n }SUFFIX;\n",
                false,
            ),
        ];
        for suffix in ["", " as const"] {
            for (label, members, hunk, expected) in cases {
                let source = format!("export const api = {{\n{members}}}{suffix};\n");
                let diff = format!(
                    "--- a/mod.ts\n+++ b/mod.ts\n{}",
                    hunk.replace("SUFFIX", suffix)
                );
                let hunks = crate::engine::diff::parse_unified_diff(&diff)
                    .into_iter()
                    .next()
                    .expect("diff file")
                    .hunks;
                let added: Vec<usize> =
                    crate::engine::diff::extract_changed_line_facts(&diff, "mod.ts")
                        .added_lines
                        .into_iter()
                        .collect();
                assert_eq!(
                    include_for_ts(
                        &source,
                        &affected("api", "variable", "modified"),
                        &diff,
                        &added,
                        hunks
                    ),
                    expected,
                    "{label} (suffix={suffix:?})\n{diff}"
                );
            }
        }
    }

    // 3c. 宣言ヘッダ行自体が変更された場合は除外しない (署名変更の可能性)
    #[test]
    fn cross_file_filter_keeps_object_literal_with_changed_header() {
        let source = "export function alpha(): number {\n  return 1;\n}\nexport const api = {\n  alpha,\n  gamma,\n};\n";
        let diff = "--- a/mod.ts\n+++ b/mod.ts\n@@ -4,3 +4,4 @@\n-export const api2 = {\n+export const api = {\n   alpha,\n+  gamma,\n };\n";
        let hunks = vec![HunkInfo {
            old_start: 4,
            old_count: 3,
            new_start: 4,
            new_count: 4,
        }];
        assert!(include_for_ts(
            source,
            &affected("api", "variable", "modified"),
            diff,
            &[3, 5],
            hunks
        ));
    }

    // 5. 変更行に名前が出ないシンボルでも、シグネチャ変更が確定していれば除外しない。
    // 複数行の引数リストへの引数追加 (`+  b: number,`) は名前を含まないが、宣言ヘッダの比較で
    // 呼び出し契約の変更と確定している (`declaration::reconcile_declaration_changes`)。
    #[test]
    fn cross_file_filter_keeps_signature_change_whose_name_is_not_on_changed_lines() {
        let source = "export const arrow = (\n  a: number,\n  b: number,\n): number => a;\n";
        let diff = "--- a/mod.ts\n+++ b/mod.ts\n@@ -1,3 +1,4 @@\n export const arrow = (\n   a: number,\n+  b: number,\n ): number => a;\n";
        let bytes = source.as_bytes();
        let tree = crate::engine::parser::parse_source(bytes, LangId::Typescript).expect("parse");
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, bytes, LangId::Typescript).expect("symbols");
        let hunks = vec![HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 4,
        }];
        let changed_new_lines: HashSet<usize> = HashSet::from([2]);
        let deletion_gaps = HashSet::new();
        let include = |sig_changes: &[SignatureChange]| {
            CrossFileFilterContext {
                overrides: Default::default(),
                published: &symbol_reach::Published::default(),
                rust_kind_changes: &HashSet::new(),
                rust_alias_changes: &HashSet::new(),
                rust_value_only_constants: &HashMap::new(),
                unchanged_callables: &HashSet::new(),
                type_changes: &HashMap::new(),
                rust_private_method_owners: &HashMap::new(),
                rust_visible_inherent_methods: &HashSet::new(),
                hidden: &HashSet::new(),
                sig_changes,
                diff_input: diff,
                file_path: "mod.ts",
                root,
                source: bytes,
                lang_id: LangId::Typescript,
                changed_new_lines: &changed_new_lines,
                deletion_gaps: &deletion_gaps,
            }
            .should_include_for_cross_file(
                &affected("arrow", "variable", "modified"),
                original_for(&syms, "arrow", &hunks),
            )
        };
        assert!(include(&[sig_change("arrow")]));
        // 対照: シグネチャ変更が無ければ従来どおり「名前が変更行に無い」で除外する
        // (本体だけの変更を cross-file 検索に載せない既存の抑制)。
        assert!(!include(&[]));
    }

    /// 初期値だけを変えた非公開の Rust の static は、変更行に名前が無くても cross-file 検索に
    /// 載せる (Issue #257)。名前の有無は同じファイルのほかの差分で変わるので、参照の位置で
    /// 振り分ける。
    #[test]
    fn cross_file_filter_keeps_rust_value_only_constant_whose_name_is_not_on_changed_lines() {
        let source =
            "pub(super) static GREETING: Note = Note {\n    text: \"Hello, world.\",\n};\n";
        let diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n pub(super) static GREETING: Note = Note {\n-    text: \"Hello.\",\n+    text: \"Hello, world.\",\n };\n";
        let bytes = source.as_bytes();
        let tree = crate::engine::parser::parse_source(bytes, LangId::Rust).expect("parse");
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, bytes, LangId::Rust).expect("symbols");
        let hunks = vec![HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 3,
        }];
        let changed_new_lines: HashSet<usize> = HashSet::from([1]);
        let deletion_gaps =
            crate::engine::diff::extract_changed_line_facts(diff, "src/lib.rs").deletion_gaps;
        let include = |value_only: &HashMap<String, declaration::RustValueOnlyConstant>| {
            CrossFileFilterContext {
                overrides: Default::default(),
                published: &symbol_reach::Published::default(),
                rust_kind_changes: &HashSet::new(),
                rust_alias_changes: &HashSet::new(),
                rust_value_only_constants: value_only,
                unchanged_callables: &HashSet::new(),
                type_changes: &HashMap::new(),
                rust_private_method_owners: &HashMap::new(),
                rust_visible_inherent_methods: &HashSet::new(),
                hidden: &HashSet::new(),
                sig_changes: &[],
                diff_input: diff,
                file_path: "src/lib.rs",
                root,
                source: bytes,
                lang_id: LangId::Rust,
                changed_new_lines: &changed_new_lines,
                deletion_gaps: &deletion_gaps,
            }
            .should_include_for_cross_file(
                &affected("GREETING", "constant", "modified"),
                original_for(&syms, "GREETING", &hunks),
            )
        };
        let proven = HashMap::from([(
            "GREETING".to_owned(),
            declaration::RustValueOnlyConstant {
                is_static: true,
                type_names: ["Note".to_owned()].into(),
            },
        )]);
        assert!(include(&proven));
        // 対照: 証明が無ければ従来どおり「名前が変更行に無い」で除外する。
        assert!(!include(&HashMap::new()));
    }

    // 3b. 宣言ヘッダ行が変更行に含まれない型シンボルは除外 (body/コメントのみ変更)
    #[test]
    fn cross_file_filter_skips_struct_with_unchanged_header() {
        let source = "pub struct Foo {\n    pub a: usize,\n}\n";
        assert!(include_for_rust(
            source,
            &affected("Foo", "struct", "modified"),
            &[],
            &[0]
        ));
        assert!(!include_for_rust(
            source,
            &affected("Foo", "struct", "modified"),
            &[],
            &[1]
        ));
    }

    // --- is_same_source_file ---

    #[test]
    fn same_source_file_exact_match() {
        assert!(is_same_source_file("src/main.rs", "src/main.rs"));
    }

    /// 変更ファイルと末尾が一致するだけの別ファイル (`packages/app/src/util.ts` と
    /// `src/util.ts`) は同一ファイルではない。旧実装はパス区切り付きの後方一致で同一扱いし、
    /// monorepo で同名パスを持つパッケージの呼び出し側を捨てていた。
    #[test]
    fn same_source_file_rejects_path_suffix_match() {
        assert!(!is_same_source_file(
            "packages/app/src/util.ts",
            "src/util.ts"
        ));
        assert!(!is_same_source_file("other/src/main.rs", "src/main.rs"));
        // 対照: 完全一致は引き続き同一ファイル。
        assert!(is_same_source_file("src/util.ts", "src/util.ts"));
    }

    #[test]
    fn same_source_file_different_similar_suffix() {
        assert!(!is_same_source_file("test_main.rs", "main.rs"));
    }

    // --- ImportSpans ---

    /// `source` に出る `name` を前から順に調べ、それぞれを import とみなすかを返す。
    fn import_flags(lang: LangId, source: &str, name: &str) -> Vec<bool> {
        let bytes = source.as_bytes();
        let tree = crate::engine::parser::parse_source(bytes, lang).expect("parse");
        let root = tree.root_node();
        let spans = ImportSpans::build(root, lang, bytes);
        let index = crate::engine::refs::LineIndex::new(bytes);
        source
            .match_indices(name)
            .map(|(start, _)| {
                let node = root
                    .descendant_for_byte_range(start, start + name.len())
                    .expect("node");
                let point = node.start_position();
                let line = crate::engine::refs::TrimmedLine::new(bytes, &index, point.row);
                spans.is_import(node, bytes, &line.context(), line.column(point.column))
            })
            .collect()
    }

    #[test]
    fn import_node_kinds_exist_in_every_grammar() {
        for &lang in LangId::ALL_TREE_SITTER {
            for kind in import_node_kinds(lang) {
                tree_sitter::Query::new(&lang.ts_language(), &format!("({kind}) @node"))
                    .unwrap_or_else(|error| panic!("{lang}: {kind}: {error}"));
            }
        }
    }

    /// 名前を取り込む位置だけを import とみなす。`require(...)` などの引数・パスを組み立てる式・条件・型の
    /// 中の名前と、import ではない `use` / `using` の名前は利用のまま。
    #[test]
    fn import_spans_cover_only_the_imported_names_of_each_language() {
        let cases: &[(LangId, &str, &str, &[bool])] = &[
            (
                LangId::Rust,
                "convert",
                "use crate::convert;\npub use crate::convert;\nfn f() { require(convert(1)); }\n",
                &[true, true, false],
            ),
            (
                LangId::Javascript,
                "convert",
                "import convert from './a';\nimport{ convert } from './a';\nconst { convert } = require('./a');\nconst x = require(convert(1));\nrequire('./a').convert(1);\n",
                &[true, true, true, false, false],
            ),
            (
                LangId::Typescript,
                "convert",
                "import convert = require('./a');\nexport { convert } from './a';\nexport{ convert };\nexport type { convert };\nexport const x = convert();\nexport function convert() {}\nexport type convert = {};\n",
                &[true, true, true, true, false, false, false],
            ),
            (
                LangId::Python,
                "convert",
                "import convert\nfrom rates import convert; convert(1)\nfrom rates import (\n    convert as other,\n)\nif True: from rates import convert\nx = require(convert(1))\nrequire(convert(1))\n",
                &[true, true, false, true, true, false, false],
            ),
            (
                LangId::Java,
                "convert",
                "import static demo.Rates.convert;\nimport static demo\n    .convert\n    .*;\nclass A { int a = require(Rates.convert(1)); }\n",
                &[true, true, false],
            ),
            (
                LangId::Kotlin,
                "convert",
                "import demo.convert; import demo.convert as other\nfun f() {\n    require(convert(1) > 0)\n}\n",
                &[true, true, false],
            ),
            (
                LangId::Swift,
                "convert",
                "import func Demo.convert; let a = convert(1)\n@testable import convert\nlet b = require(convert(1))\n",
                &[true, false, true, false],
            ),
            (
                LangId::Go,
                "convert",
                "package app\nimport (\n\t\"os\"\n\tconvert \"example.com/rates\"\n)\nfunc f() { require(convert.Do(1)) }\n",
                &[true, false],
            ),
            (
                LangId::Php,
                "convert",
                "<?php\nuse function Demo\\convert;\nuse Demo\\{\n    convert as other,\n    rate\n};\nrequire convert('a');\ninclude_once(convert('a'));\nclass A { use convert; }\n$f = function () use ($convert) { return 1; };\n",
                &[true, true, false, false, false, false],
            ),
            (
                LangId::CSharp,
                "convert",
                "global using static Demo.convert;\nusing Demo.convert;\nusing Other = Demo.convert;\nclass A { void F() { using var a = convert(1); using (convert(1)) { } using S b = convert(1); } }\n",
                &[true, true, false, false, false, false],
            ),
            (
                LangId::C,
                "convert",
                "#include convert\nvoid f(void) { require(convert(1)); }\n",
                &[true, false],
            ),
            (
                LangId::Cpp,
                "convert",
                "#include convert\nimport convert;\nimport <convert>;\nimport x = convert(1);\nvoid f() { auto y = require(convert(1)); }\n",
                &[true, true, true, false, false],
            ),
            (
                LangId::Ruby,
                "convert",
                "require 'x' if convert(1)\nrequire convert(1)\nrequire_relative \"#{convert(1)}/x\"\nuse Rack::Thing, convert(1)\n",
                &[false, false, false, false],
            ),
            (
                LangId::Ruby,
                "require",
                "require 'json'\nx = require('json')\nrequire File.join('a')\nrequire :name, String\nobj.require 'a'\n",
                &[true, true, false, false, false],
            ),
            // `load` の参照が見つかるのは自作の `load` を変えたときだけなので、呼び出しのまま残す。
            (LangId::Ruby, "load", "load 'tasks/x.rake'\n", &[false]),
            (
                LangId::Bash,
                "convert",
                "source convert\n. convert\nsource ./lib.sh convert\nsource \"$(convert a)\"\nimport convert\n",
                &[true, true, false, false, false],
            ),
            (
                LangId::Zig,
                "convert",
                "const a = @import(\"x.zig\").convert;\nusingnamespace @import(\"x.zig\").convert.b;\nconst b = if (c) @import(\"x.zig\").convert else @import(\"y.zig\").convert;\nconst d = switch (k) {\n    .a => @import(\"x.zig\").convert,\n    else => @import(\"y.zig\").convert,\n};\n",
                &[true, true, true, true, true, true],
            ),
            (
                LangId::Zig,
                "convert",
                "const a = @import(\"x.zig\").convert(1);\nconst b: T = @import(\"x.zig\").convert;\nconst c = &@import(\"x.zig\").convert;\nconst d = if (@import(\"x.zig\").convert) 1 else 2;\nfn e(p: @import(\"x.zig\").convert) void {\n    f = @import(\"x.zig\").convert;\n    _ = @import(\"x.zig\").convert;\n}\n",
                &[false, false, false, false, false, false, true],
            ),
        ];
        for (lang, name, source, expected) in cases {
            let tree = crate::engine::parser::parse_source(source.as_bytes(), *lang).unwrap();
            assert!(!tree.root_node().has_error(), "{lang}: {source}");
            assert_eq!(
                import_flags(*lang, source, name),
                *expected,
                "{lang}: {source}"
            );
        }
    }

    #[test]
    fn import_spans_use_ast_boundaries_for_rust_and_js_families() {
        let cases = [
            (
                LangId::Rust,
                "use crate::helper; fn run() { show(\"; use fake\", helper()); }",
            ),
            (
                LangId::Rust,
                "fn run() { use crate::{\nhelper,\n}; show(\"; use fake\", helper()); }",
            ),
            (
                LangId::Javascript,
                "import { helper } from './api'; show('; import fake', helper());",
            ),
            (
                LangId::Typescript,
                "export {\nhelper\n}; export const value = helper();",
            ),
            (
                LangId::Tsx,
                "import { helper } from './api'; const value = <span>{helper()}</span>;",
            ),
            (
                LangId::Typescript,
                "import alias = api.helper; show(\"; import fake\", helper());",
            ),
            (
                LangId::Tsx,
                "import alias = api.helper; const value = <span>{helper()}</span>;",
            ),
        ];
        for (lang, source) in cases {
            let tree = crate::engine::parser::parse_source(source.as_bytes(), lang).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let first = source.find("helper").unwrap();
            let last = source.rfind("helper").unwrap();
            let first = tree
                .root_node()
                .descendant_for_byte_range(first, first + 6)
                .unwrap();
            let last = tree
                .root_node()
                .descendant_for_byte_range(last, last + 6)
                .unwrap();
            let spans = ImportSpans::build(last, lang, source.as_bytes());
            assert!(spans.contains(first), "{source}");
            assert!(!spans.contains(last), "{source}");
        }
    }

    /// 構文エラーのあるファイルで使う文字列の規則は、その言語の書き方にだけ当たる。
    #[test]
    fn import_text_rules_apply_only_to_their_own_language() {
        use LangId::{C, CSharp, Cpp, Go, Java, Kotlin, Php, Python, Ruby, Swift, Zig};
        let cases: &[(&str, &[LangId])] = &[
            (
                "import demo.convert",
                &[Cpp, Python, Go, Java, Kotlin, Swift],
            ),
            ("from rates import convert", &[Python]),
            ("use Demo\\convert", &[Php]),
            ("use ($convert) { return 1", &[]),
            ("#include convert", &[C, Cpp]),
            ("using Demo.Convert", &[CSharp]),
            ("using Other = Demo.Convert", &[]),
            ("using (Convert(1))", &[]),
            ("require 'convert'", &[Ruby]),
            ("require_relative(\"convert\")", &[Ruby]),
            ("require \"#{convert(1)}/x\"", &[]),
            ("require 'x' if convert('y')", &[]),
            ("require convert(1)", &[]),
            ("require(convert(1))", &[]),
            ("x = require(convert(1))", &[]),
            ("const a = @import(\"x.zig\").convert", &[Zig]),
            ("const a = @import(\"x.zig\").convert(1)", &[]),
            ("const a = convert(@import(\"x.zig\").b)", &[]),
            ("const a: @import(\"x.zig\").convert = b", &[]),
        ];
        for (statement, expected) in cases {
            let langs = LangId::ALL_TREE_SITTER.iter().copied();
            let actual: Vec<_> = langs
                .chain([LangId::Xojo])
                .filter(|&lang| is_import_text(lang, statement))
                .collect();
            assert_eq!(actual, *expected, "{statement}");
        }
    }

    /// 構文エラーのあるファイルでは、参照の列を含む文だけを行の文字列で判定する。Rust と JS / TS は
    /// import と証明しない。
    #[test]
    fn import_spans_fall_back_to_the_statement_text_in_parse_errors() {
        let cases: &[(LangId, &str, &[bool])] = &[
            (
                LangId::Kotlin,
                "import demo.helper; val x = helper(1)\nfun f() { require(helper(1)) }\nfun run( {",
                &[true, false, false],
            ),
            (
                LangId::Python,
                "from rates import (\n    helper,\n)\nfrom rates import helper\ndef run(:",
                &[false, true],
            ),
            (
                LangId::CSharp,
                "using Demo.helper;\nclass A { void F() { using var a = helper(1); require(helper(1)); } void run( {",
                &[true, false, false],
            ),
            (LangId::Rust, "use crate::helper; fn run( {", &[false]),
            (
                LangId::Typescript,
                "import { helper } from './api'; function run( {",
                &[false],
            ),
        ];
        for (lang, source, expected) in cases {
            let tree = crate::engine::parser::parse_source(source.as_bytes(), *lang).unwrap();
            assert!(tree.root_node().has_error(), "{source}");
            assert_eq!(import_flags(*lang, source, "helper"), *expected, "{source}");
        }
    }

    /// JS/TS の参照ノードが CommonJS の束縛位置か。束縛パターン内でも既定値・computed key の
    /// 式は実行されるので import ではない。
    #[test]
    fn commonjs_require_binding_accepts_only_binding_positions() {
        // (ソース, 対象の `foo` の出現番号 (0 始まり), import とみなすか)
        let cases = [
            ("const { foo } = require('./a');", 0, true),
            ("const { foo: bar } = require('./a');", 0, true),
            ("const { foo = 1 } = require('./a');", 0, true),
            ("const { a: { foo } } = require('./a');", 0, true),
            ("const { ...foo } = require('./a');", 0, true),
            ("const foo = require('./a').foo;", 1, true),
            ("const foo = (require('./a')).foo;", 1, true),
            ("const { foo } = (require('./a'));", 0, true),
            // 呼び出し・他の式の中の参照は import ではない。
            ("const value = require('./a').foo(1);", 0, false),
            ("require('./a').foo(1);", 0, false),
            ("const m = require('./m'), r = foo(1);", 0, false),
            ("const { bar = foo(1) } = require('./a');", 0, false),
            ("const { [foo(1)]: value } = require('./a');", 0, false),
            ("let x; x = require('./a').foo;", 0, false),
            ("exports.foo = require('./a').foo;", 1, false),
            ("const { foo } = require('./a').sub;", 0, false),
            ("const { foo } = load('./a');", 0, false),
            ("const { foo } = obj.require('./a');", 0, false),
        ];
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            for (source, occurrence, expected) in cases {
                let tree =
                    crate::engine::parser::parse_source(source.as_bytes(), lang).expect("parse");
                let start = source
                    .match_indices("foo")
                    .nth(occurrence)
                    .unwrap_or_else(|| panic!("{source}: occurrence {occurrence}"))
                    .0;
                let point = tree_sitter::Point::new(0, start);
                let node = tree
                    .root_node()
                    .named_descendant_for_point_range(point, point)
                    .expect("node");
                assert_eq!(
                    is_commonjs_require_binding(node, source.as_bytes()),
                    expected,
                    "{lang}: {source} ({})",
                    node.kind()
                );
            }
        }
    }
}
