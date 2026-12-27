use anyhow::Result;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, QueryCursor};

use crate::language::LangId;
use crate::models::lint::{PatternMatch, Rule};

/// YAML ファイルからルールを読み込む。
pub fn load_rules_from_file(path: &str) -> Result<Vec<Rule>> {
    let content = std::fs::read_to_string(path)?;
    let rules: Vec<Rule> = serde_yaml::from_str(&content)?;
    Ok(rules)
}

/// ディレクトリ内の全 YAML ファイルからルールを読み込む。
pub fn load_rules_from_dir(dir: &str) -> Result<Vec<Rule>> {
    let mut all_rules = Vec::new();
    let dir_path = std::path::Path::new(dir);
    if !dir_path.is_dir() {
        return Ok(all_rules);
    }

    let mut entries: Vec<_> = std::fs::read_dir(dir_path)?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let path = e.path();
            matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("yaml" | "yml")
            )
        })
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let content = std::fs::read_to_string(entry.path())?;
        let rules: Vec<Rule> = serde_yaml::from_str(&content)?;
        all_rules.extend(rules);
    }
    Ok(all_rules)
}

/// 指定ルールでファイルを lint する。
/// (matches, warnings) を返す。warnings にはスキップ・無効ルールの情報を含む。
pub fn lint_file(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
    rules: &[Rule],
) -> Result<(Vec<PatternMatch>, Vec<String>)> {
    // query と pattern を別々に照合し、最後にルール順で出力する。
    let mut hits = vec![Vec::new(); rules.len()];
    let mut patterns = Vec::new();
    let mut empty_patterns = Vec::new();
    let mut warnings = Vec::new();

    for (index, rule) in rules.iter().enumerate() {
        // 知らない言語名は「違反なし」と見分けられないので、黙って飛ばさず申告する
        let Some(rule_lang) = resolve_rule_language(&rule.language) else {
            warnings.push(format!(
                "Rule '{}': unknown language '{}'; skipped (known: {})",
                rule.id,
                rule.language,
                known_language_names().join(", ")
            ));
            continue;
        };
        // 別の言語のルールは当てない (複数の言語のルールを 1 か所に置ける)
        if !rule_applies_to(rule_lang, lang_id) {
            continue;
        }

        // バリデーション: query または pattern のいずれかが必須
        if rule.query.is_some() && rule.pattern.is_some() {
            warnings.push(format!(
                "Rule '{}': query and pattern are mutually exclusive; using query",
                rule.id
            ));
        }
        if rule.query.is_none() && rule.pattern.is_none() {
            warnings.push(format!(
                "Rule '{}': must have either query or pattern; skipped",
                rule.id
            ));
            continue;
        }

        if let Some(query_src) = &rule.query {
            // モード 1: tree-sitter クエリ
            match crate::engine::query_cache::cached_query(lang_id, query_src) {
                Ok(query) => {
                    let mut cursor = QueryCursor::new();
                    let mut query_matches = cursor.matches(&query, root, source);

                    while let Some(m) = query_matches.next() {
                        for capture in m.captures() {
                            let node = capture.node;
                            hits[index].push((
                                node.start_position(),
                                node.utf8_text(source).unwrap_or(""),
                            ));
                        }
                    }
                }
                Err(e) => {
                    warnings.push(format!(
                        "Rule '{}': invalid tree-sitter query: {e}; skipped",
                        rule.id
                    ));
                    continue;
                }
            }
        } else if let Some(pattern) = rule.pattern.as_deref() {
            // 空文字は識別子ごとに 1 件。各バイト境界での一致を列挙せずに扱う。
            if pattern.is_empty() {
                empty_patterns.push(index);
            } else {
                patterns.push((index, pattern));
            }
        }
    }

    if !patterns.is_empty() || !empty_patterns.is_empty() {
        collect_pattern_matches(root, source, lang_id, &patterns, &empty_patterns, &mut hits);
    }
    let mut matches = Vec::with_capacity(hits.iter().map(Vec::len).sum());
    for (rule, bucket) in rules.iter().zip(hits) {
        matches.extend(bucket.into_iter().map(|(position, text)| PatternMatch {
            rule_id: rule.id.clone(),
            severity: rule.severity,
            message: rule.message.clone(),
            line: position.row,
            column: position.column,
            matched_text: text.to_owned(),
        }));
    }
    Ok((matches, warnings))
}

/// ルールの `language` に書いた名前を言語に解決する。知らない名前は `None`。
///
/// 名前は `LangId` の表示名 (`lang` に出る値) と同じ綴りだけを受け付ける。
fn resolve_rule_language(name: &str) -> Option<LangId> {
    LangId::ALL_TREE_SITTER
        .iter()
        .copied()
        .chain(std::iter::once(LangId::Xojo))
        .find(|lang| lang.to_string() == name)
}

/// 警告に載せる言語名の一覧 (対応言語として案内するものだけ。順は固定)。
fn known_language_names() -> Vec<String> {
    LangId::ALL_TREE_SITTER
        .iter()
        .map(|lang| lang.to_string())
        .collect()
}

/// `rule_lang` のルールを `file_lang` のファイルに当てるか。
///
/// TSX の文法は TypeScript の構文をほぼ含むので、`typescript` のルールは `.tsx` にも当てる。
/// TSX に無いノードを使うクエリは、コンパイルの失敗として警告に出る。
/// `tsx` のルールは JSX のノードを前提にできるので、`.tsx` だけに当てる。
fn rule_applies_to(rule_lang: LangId, file_lang: LangId) -> bool {
    rule_lang == file_lang || (rule_lang == LangId::Typescript && file_lang == LangId::Tsx)
}

/// pattern と照らす、どの言語にも共通の識別子ノード。
const COMMON_PATTERN_KINDS: &[&str] = &[
    "identifier",
    "field_identifier",
    "type_identifier",
    "property_identifier",
    "simple_identifier",
    "word",
    "name",
];

/// pattern と照らす識別子ノードのうち、言語ごとに足すもの。
///
/// 足すのは葉のノードだけにする。pattern は部分一致で比べるので、入れ物のノード
/// (`qualified_name`、PHP の `variable_name`) を足すと、中の葉と二重に当たる。
fn extra_pattern_kinds(lang_id: LangId) -> &'static [&'static str] {
    match lang_id {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "shorthand_property_identifier",
            "shorthand_property_identifier_pattern",
            "private_property_identifier",
        ],
        LangId::Rust => &["shorthand_field_identifier"],
        LangId::Cpp => &["namespace_identifier"],
        LangId::Go => &["package_identifier"],
        LangId::Ruby => &["constant"],
        LangId::Bash => &["variable_name"],
        LangId::C
        | LangId::Python
        | LangId::Php
        | LangId::Java
        | LangId::Kotlin
        | LangId::Swift
        | LangId::CSharp
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

/// AST を走査し、identifier ノードをテキストパターンと照合する。
///
/// 木全体を辿るので、子 1 段ごとに再帰すると深い式を持つファイル 1 つでスタックを
/// 使い切る。children の再帰と同じ前順で反復して辿り、一致を同じ順に返す。
fn collect_pattern_matches<'a>(
    root: Node<'_>,
    source: &'a [u8],
    lang_id: LangId,
    patterns: &[(usize, &str)],
    empty_patterns: &[usize],
    hits: &mut [Vec<(tree_sitter::Point, &'a str)>],
) {
    use std::ops::ControlFlow;

    use crate::engine::tree_walk::{Children, Walk, walk_preorder};

    let extra_kinds = extra_pattern_kinds(lang_id);
    // 単一パターンやオートマトンの構築限界を超える入力は contains で照合する。
    let matcher = if patterns.len() > 1 {
        aho_corasick::AhoCorasick::new(patterns.iter().map(|&(_, pattern)| pattern)).ok()
    } else {
        None
    };
    let mut last_seen = vec![0; patterns.len()];
    let mut visit = 0usize;

    #[cfg(test)]
    PATTERN_WALKS.set(PATTERN_WALKS.get() + 1);
    let _: ControlFlow<()> = walk_preorder(root, Children::All, |node, _| {
        let kind = node.kind();
        // identifier 系ノードをチェック
        let is_identifier = COMMON_PATTERN_KINDS.contains(&kind) || extra_kinds.contains(&kind);

        if is_identifier && let Ok(text) = node.utf8_text(source) {
            let mut record = |index: usize| hits[index].push((node.start_position(), text));
            for &index in empty_patterns {
                record(index);
            }
            if let Some(matcher) = &matcher {
                // 重なるパターンも拾い、同一ノード内の同じルールの再一致だけを除く。
                visit += 1;
                for found in matcher.find_overlapping_iter(text) {
                    let id = found.pattern().as_usize();
                    if last_seen[id] != visit {
                        last_seen[id] = visit;
                        record(patterns[id].0);
                    }
                }
            } else {
                for &(index, pattern) in patterns {
                    if text.contains(pattern) {
                        record(index);
                    }
                }
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
}

#[cfg(test)]
thread_local! {
    static PATTERN_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::lint::Severity;

    fn parse_rust(source: &str) -> (tree_sitter::Tree, LangId) {
        let lang_id = LangId::Rust;
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&lang_id.ts_language()).unwrap();
        let tree = parser.parse(source.as_bytes(), None).unwrap();
        (tree, lang_id)
    }

    fn make_rule(
        id: &str,
        language: &str,
        severity: Severity,
        query: Option<&str>,
        pattern: Option<&str>,
    ) -> Rule {
        Rule {
            id: id.to_string(),
            language: language.to_string(),
            severity,
            message: format!("{id} matched"),
            query: query.map(|s| s.to_string()),
            pattern: pattern.map(|s| s.to_string()),
        }
    }

    // --- YAML ルール読み込みテスト ---

    /// YAML ファイルからルールを正常に読み込む
    #[test]
    fn load_rules_from_yaml_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.yaml");
        std::fs::write(
            &path,
            r#"
- id: no-unwrap
  language: rust
  severity: warning
  message: "avoid unwrap()"
  pattern: "unwrap"
"#,
        )
        .unwrap();
        let rules = load_rules_from_file(path.to_str().unwrap()).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, "no-unwrap");
        assert_eq!(rules[0].pattern.as_deref(), Some("unwrap"));
    }

    /// ディレクトリ内の複数 YAML ファイルからルールを読み込む
    #[test]
    fn load_rules_from_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.yaml"),
            r#"
- id: rule-a
  language: rust
  severity: info
  message: "rule a"
  pattern: "foo"
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("b.yml"),
            r#"
- id: rule-b
  language: rust
  severity: error
  message: "rule b"
  pattern: "bar"
"#,
        )
        .unwrap();
        // .txt は無視される
        std::fs::write(dir.path().join("c.txt"), "not yaml").unwrap();

        let rules = load_rules_from_dir(dir.path().to_str().unwrap()).unwrap();
        assert_eq!(rules.len(), 2);
        let ids: Vec<&str> = rules.iter().map(|r| r.id.as_str()).collect();
        assert!(ids.contains(&"rule-a"));
        assert!(ids.contains(&"rule-b"));
    }

    /// 存在しないディレクトリでは空リストを返す
    #[test]
    fn load_rules_from_nonexistent_dir() {
        let rules = load_rules_from_dir("/nonexistent/dir").unwrap();
        assert!(rules.is_empty());
    }

    // --- tree-sitter クエリモードのテスト ---

    /// tree-sitter クエリで関数名をマッチする
    #[test]
    fn lint_query_mode_matches_function() {
        let source = "fn dangerous_operation() {}\nfn safe_fn() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = make_rule(
            "no-dangerous",
            "rust",
            Severity::Warning,
            Some("(function_item name: (identifier) @fn.name)"),
            None,
        );
        let (matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert!(warnings.is_empty());
        // 2つの関数名がマッチ
        assert_eq!(matches.len(), 2);
        let names: Vec<&str> = matches.iter().map(|m| m.matched_text.as_str()).collect();
        assert!(names.contains(&"dangerous_operation"));
        assert!(names.contains(&"safe_fn"));
    }

    /// 無効な tree-sitter クエリでは warning が出る
    #[test]
    fn lint_invalid_query_produces_warning() {
        let source = "fn foo() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = make_rule(
            "bad-query",
            "rust",
            Severity::Error,
            Some("(invalid_node_that_does_not_exist @name)"),
            None,
        );
        let (matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert!(matches.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("invalid tree-sitter query"));
    }

    // --- テキストパターンモードのテスト ---

    #[test]
    fn lint_walks_once_for_all_applicable_patterns() {
        let source = "fn ababa() {}\nfn aba() {}";
        let (tree, lang) = parse_rust(source);
        let pattern = |id, text| make_rule(id, "rust", Severity::Warning, None, Some(text));
        let rules = [
            pattern("first", "aba"),
            make_rule("other", "python", Severity::Info, None, Some("a")),
            make_rule("missing", "rust", Severity::Error, None, None),
            make_rule(
                "query",
                "rust",
                Severity::Info,
                Some("(identifier) @name"),
                Some("a"),
            ),
            pattern("overlap", "bab"),
            pattern("empty", ""),
            pattern("duplicate", "aba"),
            pattern("absent", "xyz"),
        ];
        let run = |rules: &[Rule]| {
            PATTERN_WALKS.set(0);
            lint_file(tree.root_node(), source.as_bytes(), lang, rules).unwrap()
        };
        let (query, warnings) = run(&rules[1..4]);
        assert_eq!(PATTERN_WALKS.get(), 0);
        assert_eq!(query.len(), 2);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("'missing'"));
        assert!(warnings[1].contains("'query'"));

        let (actual, mixed_warnings) = run(&rules);
        assert_eq!(PATTERN_WALKS.get(), 1);
        assert_eq!(mixed_warnings, warnings);
        assert_eq!(
            actual
                .iter()
                .map(|m| (
                    m.rule_id.as_str(),
                    m.line,
                    m.column,
                    m.matched_text.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("first", 0, 3, "ababa"),
                ("first", 1, 3, "aba"),
                ("query", 0, 3, "ababa"),
                ("query", 1, 3, "aba"),
                ("overlap", 0, 3, "ababa"),
                ("empty", 0, 3, "ababa"),
                ("empty", 1, 3, "aba"),
                ("duplicate", 0, 3, "ababa"),
                ("duplicate", 1, 3, "aba"),
            ]
        );
    }

    /// identifier のテキストパターンマッチ
    #[test]
    fn lint_pattern_mode_matches_identifier() {
        let source = "fn foo_unsafe() {}\nfn bar() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = make_rule(
            "no-unsafe-name",
            "rust",
            Severity::Warning,
            None,
            Some("unsafe"),
        );
        let (matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].matched_text, "foo_unsafe");
    }

    // --- バリデーションテスト ---

    /// query と pattern の両方が指定された場合に warning が出る
    #[test]
    fn lint_both_query_and_pattern_warns() {
        let source = "fn foo() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = Rule {
            id: "both".to_string(),
            language: "rust".to_string(),
            severity: Severity::Info,
            message: "both".to_string(),
            query: Some("(function_item name: (identifier) @fn.name)".to_string()),
            pattern: Some("foo".to_string()),
        };
        let (_matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("mutually exclusive"));
    }

    /// query も pattern もない場合はスキップされる
    #[test]
    fn lint_neither_query_nor_pattern_skips() {
        let source = "fn foo() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = make_rule("empty", "rust", Severity::Error, None, None);
        let (matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert!(matches.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("must have either query or pattern"));
    }

    /// 異なる言語のルールはスキップされる
    #[test]
    fn lint_skips_different_language_rules() {
        let source = "fn foo() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = make_rule(
            "js-rule",
            "javascript",
            Severity::Warning,
            None,
            Some("foo"),
        );
        let (matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert!(matches.is_empty());
        assert!(warnings.is_empty());
    }

    /// パターンマッチの行番号・列番号が正しい
    #[test]
    fn lint_match_position_is_correct() {
        let source = "fn foo() {}\nfn bar_target() {}";
        let (tree, lang_id) = parse_rust(source);
        let rule = make_rule("find-target", "rust", Severity::Info, None, Some("target"));
        let (matches, _) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].line, 1); // 2行目（0-indexed）
        assert_eq!(matches[0].matched_text, "bar_target");
    }

    /// 修正前の再帰版 (浅い入力でだけ使う参照実装)。
    fn collect_pattern_matches_recursive(
        node: Node<'_>,
        source: &[u8],
        pattern: &str,
        rule: &Rule,
        matches: &mut Vec<PatternMatch>,
    ) {
        let kind = node.kind();
        let is_identifier = kind == "identifier"
            || kind == "field_identifier"
            || kind == "type_identifier"
            || kind == "property_identifier"
            || kind == "simple_identifier"
            || kind == "word"
            || kind == "name";
        if is_identifier
            && let Ok(text) = node.utf8_text(source)
            && text.contains(pattern)
        {
            matches.push(PatternMatch {
                rule_id: rule.id.clone(),
                severity: rule.severity,
                message: rule.message.clone(),
                line: node.start_position().row,
                column: node.start_position().column,
                matched_text: text.to_string(),
            });
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_pattern_matches_recursive(child, source, pattern, rule, matches);
        }
    }

    /// パターンの一致は、反復版と再帰版で同じものを同じ順に返す。
    #[test]
    fn pattern_matches_match_recursive_version() {
        let source = "struct TargetBox { target_field: u32 }\n\
                      impl TargetBox {\n\
                      \x20   fn target_method(&self) -> u32 { let target = self.target_field; target + other_target() }\n\
                      }\n\
                      fn other_target() -> u32 { (((1))) }\n";
        let (tree, _) = parse_rust(source);
        let rule = make_rule("t", "rust", Severity::Info, None, Some("arget"));
        let (actual, warnings) = lint_file(
            tree.root_node(),
            source.as_bytes(),
            LangId::Rust,
            std::slice::from_ref(&rule),
        )
        .unwrap();
        assert!(warnings.is_empty());
        let mut expected = Vec::new();
        collect_pattern_matches_recursive(
            tree.root_node(),
            source.as_bytes(),
            "arget",
            &rule,
            &mut expected,
        );
        let key = |m: &PatternMatch| (m.line, m.column, m.matched_text.clone());
        assert_eq!(
            actual.iter().map(key).collect::<Vec<_>>(),
            expected.iter().map(key).collect::<Vec<_>>()
        );
        assert!(actual.len() >= 7, "{}", actual.len());
    }

    // --- #898: 言語名の解決と、pattern が照らすノードの種類 ---

    fn parse(lang_id: LangId, source: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&lang_id.ts_language()).unwrap();
        parser.parse(source.as_bytes(), None).unwrap()
    }

    /// (行, 列, 一致したテキスト) の列にして比べる。
    fn lint_positions(
        lang_id: LangId,
        source: &str,
        rule: Rule,
    ) -> (Vec<(usize, usize, String)>, Vec<String>) {
        let tree = parse(lang_id, source);
        let (matches, warnings) =
            lint_file(tree.root_node(), source.as_bytes(), lang_id, &[rule]).unwrap();
        (
            matches
                .into_iter()
                .map(|m| (m.line, m.column, m.matched_text))
                .collect(),
            warnings,
        )
    }

    const TS_SOURCE: &str = "import { danger } from './lib';
const opts = { danger };
class A { #danger = 1; f() { return this.#danger; } }
danger();
";

    fn ts_expected() -> Vec<(usize, usize, String)> {
        vec![
            (0, 9, "danger".to_string()),
            (1, 15, "danger".to_string()),
            (2, 10, "#danger".to_string()),
            (2, 41, "#danger".to_string()),
            (3, 0, "danger".to_string()),
        ]
    }

    /// `typescript` のルールは `.ts` でも `.tsx` でも同じ箇所に当たる。
    /// 省略形のプロパティと private 名も pattern の対象になる。
    #[test]
    fn typescript_rule_applies_to_ts_and_tsx() {
        for lang_id in [LangId::Typescript, LangId::Tsx] {
            let rule = make_rule(
                "no-danger",
                "typescript",
                Severity::Warning,
                None,
                Some("danger"),
            );
            let (positions, warnings) = lint_positions(lang_id, TS_SOURCE, rule);
            assert!(warnings.is_empty(), "{lang_id}: {warnings:?}");
            assert_eq!(positions, ts_expected(), "{lang_id}");
        }
    }

    /// 対照: `tsx` のルールは `.tsx` だけに当たり、`.ts` には警告なしで当たらない。
    #[test]
    fn tsx_rule_applies_only_to_tsx() {
        let rule = || make_rule("no-danger", "tsx", Severity::Warning, None, Some("danger"));
        let (positions, warnings) = lint_positions(LangId::Tsx, TS_SOURCE, rule());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(positions, ts_expected());

        let (positions, warnings) = lint_positions(LangId::Typescript, TS_SOURCE, rule());
        assert!(positions.is_empty(), "{positions:?}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// `typescript` の query も `.tsx` に当たる。TSX の文法に無いノードを使う query は、
    /// 0 件ではなく警告になる。
    #[test]
    fn typescript_query_rule_on_tsx_matches_or_warns() {
        let rule = make_rule(
            "calls",
            "typescript",
            Severity::Info,
            Some("(call_expression function: (identifier) @callee)"),
            None,
        );
        let (positions, warnings) = lint_positions(LangId::Tsx, TS_SOURCE, rule);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(positions, vec![(3, 0, "danger".to_string())]);

        let rule = make_rule(
            "assertion",
            "typescript",
            Severity::Info,
            Some("(type_assertion) @x"),
            None,
        );
        let (positions, warnings) = lint_positions(LangId::Tsx, TS_SOURCE, rule);
        assert!(positions.is_empty(), "{positions:?}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("invalid tree-sitter query"),
            "{warnings:?}"
        );
    }

    /// 知らない言語名のルールは、どの言語のファイルでも警告に出る。
    #[test]
    fn unknown_language_name_is_reported() {
        for (lang_id, source) in [
            (LangId::Typescript, TS_SOURCE),
            (LangId::Rust, "fn danger() {}"),
        ] {
            for name in ["ts", "TypeScript", ""] {
                let rule = make_rule("typo", name, Severity::Warning, None, Some("danger"));
                let (positions, warnings) = lint_positions(lang_id, source, rule);
                assert!(positions.is_empty(), "{lang_id} {name:?}: {positions:?}");
                assert_eq!(warnings.len(), 1, "{lang_id} {name:?}: {warnings:?}");
                assert!(
                    warnings[0].contains("Rule 'typo'")
                        && warnings[0].contains(&format!("unknown language '{name}'"))
                        && warnings[0].contains("typescript"),
                    "{warnings:?}"
                );
                // 対応言語として案内しない名前は一覧に出さない
                assert!(!warnings[0].contains("xojo"), "{warnings:?}");
            }
        }
    }

    /// 対照: 表示名はどれも知っている名前として解決でき、別の言語のファイルでは警告なしで飛ぶ。
    #[test]
    fn every_display_name_is_a_known_language() {
        for &lang_id in LangId::ALL_TREE_SITTER {
            assert_eq!(resolve_rule_language(&lang_id.to_string()), Some(lang_id));
        }
        assert_eq!(resolve_rule_language("xojo"), Some(LangId::Xojo));
        assert_eq!(resolve_rule_language("ts"), None);
        assert!(rule_applies_to(LangId::Typescript, LangId::Tsx));
        assert!(!rule_applies_to(LangId::Tsx, LangId::Typescript));
        assert!(!rule_applies_to(LangId::Javascript, LangId::Typescript));
        assert!(!rule_applies_to(LangId::Javascript, LangId::Tsx));
    }

    /// JavaScript の分割代入の束縛と、オブジェクトの省略形のプロパティに当たる。
    #[test]
    fn pattern_matches_javascript_shorthand_properties() {
        let source = "const { danger } = require('./lib');
module.exports = { danger };
";
        let rule = make_rule(
            "no-danger",
            "javascript",
            Severity::Warning,
            None,
            Some("danger"),
        );
        let (positions, warnings) = lint_positions(LangId::Javascript, source, rule);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            positions,
            vec![(0, 8, "danger".to_string()), (1, 19, "danger".to_string())]
        );
    }

    /// Ruby の定数と Bash の変数 (代入の左辺と展開の中) に当たる。
    #[test]
    fn pattern_matches_ruby_constants_and_bash_variables() {
        let rule = make_rule("r", "ruby", Severity::Warning, None, Some("DANGER"));
        let (positions, _) = lint_positions(LangId::Ruby, "DANGER = 1\nputs DANGER\n", rule);
        assert_eq!(
            positions,
            vec![(0, 0, "DANGER".to_string()), (1, 5, "DANGER".to_string())]
        );

        let rule = make_rule("b", "bash", Severity::Warning, None, Some("danger_var"));
        let source = "danger_var=1\necho \"$danger_var\"\necho ${danger_var}\n";
        let (positions, _) = lint_positions(LangId::Bash, source, rule);
        assert_eq!(
            positions,
            vec![
                (0, 0, "danger_var".to_string()),
                (1, 7, "danger_var".to_string()),
                (2, 7, "danger_var".to_string()),
            ]
        );
    }

    /// Rust の構造体パターンの省略形、C++ の名前空間、Go のパッケージ名に当たる。
    #[test]
    fn pattern_matches_rust_cpp_go_leaf_identifiers() {
        let rule = make_rule("r", "rust", Severity::Warning, None, Some("danger"));
        let source =
            "struct Cfg { danger: u32 }\nfn f(c: Cfg) -> u32 { let Cfg { danger } = c; danger }\n";
        let (positions, _) = lint_positions(LangId::Rust, source, rule);
        assert_eq!(
            positions,
            vec![
                (0, 13, "danger".to_string()),
                (1, 32, "danger".to_string()),
                (1, 46, "danger".to_string()),
            ]
        );

        let rule = make_rule("c", "cpp", Severity::Warning, None, Some("danger_ns"));
        let source = "namespace danger_ns { int f(); }\nint g() { return danger_ns::f(); }\n";
        let (positions, _) = lint_positions(LangId::Cpp, source, rule);
        assert_eq!(
            positions,
            vec![
                (0, 10, "danger_ns".to_string()),
                (1, 17, "danger_ns".to_string())
            ]
        );

        let rule = make_rule("g", "go", Severity::Warning, None, Some("danger_pkg"));
        let (positions, _) = lint_positions(LangId::Go, "package danger_pkg\n", rule);
        assert_eq!(positions, vec![(0, 8, "danger_pkg".to_string())]);
    }

    /// 対照: PHP の変数と修飾名は、入れ物のノードと中の名前とで二重に当たらない。
    #[test]
    fn php_variable_and_qualified_name_match_once() {
        let rule = make_rule("p", "php", Severity::Warning, None, Some("anger"));
        let source = "<?php\n$danger = 1;\necho \\App\\Danger::class;\n";
        let (positions, warnings) = lint_positions(LangId::Php, source, rule);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            positions,
            vec![(1, 1, "danger".to_string()), (2, 10, "Danger".to_string())]
        );
    }

    /// 言語ごとに足したノード名は、その言語の文法に実在する。
    /// 存在しない名前は 1 つも当たらないだけで、エラーにならない。
    #[test]
    fn extra_pattern_kinds_exist_in_every_grammar() {
        for &lang_id in LangId::ALL_TREE_SITTER {
            let language = lang_id.ts_language();
            for kind in extra_pattern_kinds(lang_id) {
                assert_ne!(
                    language.id_for_node_kind(kind, true),
                    0,
                    "{lang_id}: {kind} は文法に無い"
                );
                assert!(
                    !COMMON_PATTERN_KINDS.contains(kind),
                    "{lang_id}: {kind} は共通の一覧と重なる"
                );
            }
        }
    }
}
