//! C / C++ のソースに書いた `static` 関数を、ほかのファイルから指しうるか。
//!
//! `static` 関数は、同じ翻訳単位の中だけで見える。別のソースにある同名の関数の呼び出しは無関係だが、
//! `#include "rates.c"` と書いたファイルや、関数の後で取り込むヘッダーからは指せる。取り込みは
//! ファイルの名前だけで辿る (別のディレクトリに同じ名前のファイルがあれば、どちらでもありうるとみなす)。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use camino::Utf8Path;

use crate::engine::parser;
use crate::language::LangId;

/// 単独でコンパイルするソースか。ヘッダーに書いた `static` 関数は、取り込む側から見える。
pub(super) fn is_source_file(path: &str) -> bool {
    Utf8Path::new(path).extension().is_some_and(|extension| {
        ["c", "cc", "cpp", "cxx"]
            .iter()
            .any(|source| extension.eq_ignore_ascii_case(source))
    })
}

/// 走査するファイルの `#include`。`static` 関数の参照を最初に調べるときに読む。
pub(super) struct IncludeIndex<'a> {
    files: &'a [PathBuf],
    graph: OnceLock<Graph>,
    units: Mutex<HashMap<String, Arc<Unit>>>,
}

#[derive(Default)]
struct Graph {
    /// ファイルの名前ごとの取り込み。
    includes: HashMap<String, Includes>,
    /// `#include SOURCE` のような、マクロで書いた取り込みがある。
    computed: bool,
    /// `#define` に書いたソースの名前。マクロで書いた取り込みの先になりうる。
    macros: HashSet<String>,
    /// 読めないファイルがある。
    unreadable: bool,
}

#[derive(Default)]
struct Includes {
    names: HashSet<String>,
    /// 先を決められない取り込みか、走査しない拡張子のファイルの取り込みがある。
    open: bool,
}

/// あるソースと同じ翻訳単位に入りうるファイル。
struct Unit {
    names: HashSet<String>,
    open: bool,
}

impl<'a> IncludeIndex<'a> {
    pub(super) fn new(files: &'a [PathBuf]) -> Self {
        Self {
            files,
            graph: OnceLock::new(),
            units: Mutex::default(),
        }
    }

    /// `source` の `static` 関数を、`reference` から指しうるか。
    pub(super) fn may_share_unit(&self, source: &str, reference: &str) -> bool {
        let graph = self.graph.get_or_init(|| Graph::read(self.files));
        let (source, reference) = (file_name(source), file_name(reference));
        if graph.unreadable
            || (graph.computed
                && [&source, &reference]
                    .iter()
                    .any(|name| graph.macros.contains(*name)))
        {
            return true;
        }
        let unit = {
            let mut units = self
                .units
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let unit = units
                .entry(source)
                .or_insert_with_key(|source| Arc::new(graph.unit(source)));
            Arc::clone(unit)
        };
        unit.names.contains(&reference) || (unit.open && !is_source_file(&reference))
    }
}

impl Graph {
    fn read(files: &[PathBuf]) -> Self {
        let mut graph = Self::default();
        for path in files {
            let Some(path) = Utf8Path::from_path(path) else {
                graph.unreadable = true;
                continue;
            };
            if !matches!(LangId::from_path(path), Ok(LangId::C | LangId::Cpp)) {
                continue;
            }
            let Ok(source) = parser::read_file(path) else {
                graph.unreadable = true;
                continue;
            };
            graph.read_file(path.as_str(), source.as_bytes());
        }
        graph
    }

    fn read_file(&mut self, path: &str, source: &[u8]) {
        let includes = self.includes.entry(file_name(path)).or_default();
        for directive in directives(source) {
            match directive {
                Directive::Include(name) => {
                    // 拡張子の無い名前は、標準ライブラリのヘッダー。
                    let scanned = LangId::from_path(Utf8Path::new(&name)).is_ok();
                    includes.open |= !scanned && Utf8Path::new(&name).extension().is_some();
                    includes.names.insert(name);
                }
                Directive::Computed => {
                    includes.open = true;
                    self.computed = true;
                }
                Directive::Define(names) => self.macros.extend(names),
            }
        }
    }

    /// `source` を取り込むファイルと、それらと `source` が取り込むファイル。
    fn unit(&self, source: &str) -> Unit {
        let mut names = HashSet::new();
        let mut roots = vec![source.to_owned()];
        let mut next = 0;
        while let Some(root) = roots.get(next).cloned() {
            next += 1;
            for (name, includes) in &self.includes {
                if includes.names.contains(&root) && names.insert(name.clone()) {
                    roots.push(name.clone());
                }
            }
        }
        let mut open = false;
        let mut visited = HashSet::new();
        let mut pending = roots;
        while let Some(name) = pending.pop() {
            if !visited.insert(name.clone()) {
                continue;
            }
            if let Some(includes) = self.includes.get(&name) {
                open |= includes.open;
                names.extend(includes.names.iter().cloned());
                pending.extend(includes.names.iter().cloned());
            }
        }
        Unit { names, open }
    }
}

/// 比べるためのファイルの名前。大文字小文字を区別しないファイルシステムの表記の違いを除く。
fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_lowercase()
}

enum Directive {
    Include(String),
    Computed,
    /// `#define` に書いたソースの名前。
    Define(Vec<String>),
}

/// ファイルの取り込みに関わる指令。コメントや `#if 0` の中も数える (余分に数えても、参照を残す側に
/// 倒れる)。
fn directives(source: &[u8]) -> Vec<Directive> {
    let mut found = Vec::new();
    let mut lines = source.split(|&byte| byte == b'\n');
    while let Some(line) = lines.next() {
        let Some(text) = directive_text(line) else {
            continue;
        };
        let mut text = text.to_vec();
        // 行末の `\` は次の行へ続く。
        while let Some(end) = text.trim_ascii_end().strip_suffix(b"\\").map(<[u8]>::len) {
            text.truncate(end);
            text.push(b' ');
            match lines.next() {
                Some(line) => text.extend_from_slice(line),
                None => break,
            }
        }
        let text = skip_blank(&text);
        let word_end = text
            .iter()
            .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
            .unwrap_or(text.len());
        let (word, operand) = text.split_at(word_end);
        match word {
            b"include" | b"include_next" | b"import" => {
                let operand = skip_blank(operand);
                let close = match operand.first() {
                    Some(b'"') => b'"',
                    Some(b'<') => b'>',
                    _ => {
                        found.push(Directive::Computed);
                        continue;
                    }
                };
                let path = operand[1..]
                    .split(|&byte| byte == close)
                    .next()
                    .unwrap_or_default();
                found.push(Directive::Include(file_name(&String::from_utf8_lossy(
                    path,
                ))));
            }
            b"define" => {
                let names: Vec<_> = String::from_utf8_lossy(operand)
                    .split(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '(' | ')'))
                    .filter(|word| is_source_file(word))
                    .map(file_name)
                    .collect();
                if !names.is_empty() {
                    found.push(Directive::Define(names));
                }
            }
            _ => {}
        }
    }
    found
}

/// 指令の行なら、`#` の後ろ。
fn directive_text(line: &[u8]) -> Option<&[u8]> {
    fn after_hash(text: &[u8]) -> Option<&[u8]> {
        text.strip_prefix(b"#").or_else(|| text.strip_prefix(b"%:"))
    }
    after_hash(skip_blank(line)).or_else(|| {
        // 前の行から続くコメントの終わりの後ろ。
        let end = memchr::memmem::find(line, b"*/")?;
        after_hash(skip_blank(&line[end + 2..]))
    })
}

/// 先頭の空白とブロックコメントを除く。
fn skip_blank(mut text: &[u8]) -> &[u8] {
    loop {
        text = text.trim_ascii_start();
        let Some(comment) = text.strip_prefix(b"/*") else {
            return text;
        };
        let Some(end) = memchr::memmem::find(comment, b"*/") else {
            return &[];
        };
        text = &comment[end + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(files: &[(&str, &str)]) -> Graph {
        let mut graph = Graph::default();
        for (path, source) in files {
            graph.read_file(path, source.as_bytes());
        }
        graph
    }

    fn may_share(files: &[(&str, &str)], source: &str, reference: &str) -> bool {
        let index = IncludeIndex::new(&[]);
        assert!(index.graph.set(graph(files)).is_ok());
        index.may_share_unit(source, reference)
    }

    #[test]
    fn separate_sources_do_not_share_a_unit() {
        let files = [
            ("src/rates.c", "#include \"rates.h\"\n#include <stdio.h>\n"),
            ("src/report.c", "#include \"rates.h\"\n"),
            ("src/rates.h", "#include \"types.h\"\n"),
            ("src/types.h", ""),
            ("src/other.h", ""),
            ("lib/rates.c", ""),
        ];
        assert!(!may_share(&files, "src/rates.c", "src/report.c"));
        assert!(!may_share(&files, "src/rates.c", "src/other.h"));
        assert!(!may_share(&files, "src/rates.c", "lib/rates.c"));
        // ソースが取り込むヘッダーは、static 関数の後の行に展開されうる。
        assert!(may_share(&files, "src/rates.c", "src/rates.h"));
        assert!(may_share(&files, "src/rates.c", "src/types.h"));
    }

    #[test]
    fn included_sources_share_the_unit_of_the_including_file() {
        let files = [
            ("rates.c", ""),
            ("report.c", ""),
            ("ledger.c", ""),
            (
                "all.c",
                "#include \"../src/Rates.c\"\n#include <report.c>\n",
            ),
            ("main.c", "#include \"all.c\"\n#include \"main.h\"\n"),
            ("main.h", ""),
        ];
        for reference in ["all.c", "main.c", "main.h", "report.c", "other/rates.c"] {
            assert!(may_share(&files, "rates.c", reference), "{reference}");
        }
        assert!(!may_share(&files, "rates.c", "ledger.c"));
        assert!(!may_share(&files, "ledger.c", "rates.c"));
    }

    #[test]
    fn unknown_includes_keep_what_they_may_reach() {
        // マクロの取り込みは、ソースの名前を書いた `#define` があれば、そのソースを指しうる。
        let named = [
            ("rates.c", ""),
            ("report.c", ""),
            ("all.c", "#define PART \"rates.c\"\n#include PART\n"),
        ];
        assert!(may_share(&named, "rates.c", "report.c"));
        // ログのためのファイル名だけなら、取り込みではない。
        let logged = [("rates.c", "#define TAG \"rates.c\"\n"), ("report.c", "")];
        assert!(!may_share(&logged, "rates.c", "report.c"));
        // 設定のヘッダーをマクロで取り込むファイルは、どのヘッダーも取り込みうる。
        let config = [
            ("rates.c", "#include CONFIG_HEADER\n"),
            ("report.c", ""),
            ("config.h", ""),
        ];
        assert!(may_share(&config, "rates.c", "config.h"));
        assert!(!may_share(&config, "rates.c", "report.c"));
        // 走査しない拡張子のファイルの先は分からない。
        let inline = [("rates.c", "#include \"table.inl\"\n"), ("table.h", "")];
        assert!(may_share(&inline, "rates.c", "table.h"));
        let standard = [("rates.cpp", "#include <vector>\n"), ("table.h", "")];
        assert!(!may_share(&standard, "rates.cpp", "table.h"));
    }

    #[test]
    fn directives_are_read_from_every_spelling() {
        let includes = |source: &str| {
            let mut includes: Vec<_> = graph(&[("a.c", source)])
                .includes
                .remove("a.c")
                .unwrap()
                .names
                .into_iter()
                .collect();
            includes.sort();
            includes
        };
        for source in [
            "#include \"b.c\"",
            "  #  include   \"b.c\"\r\n",
            "#include\"b.c\" // note",
            "#include <dir/b.c>",
            "#include \"dir\\\\B.C\"",
            "#import \"b.c\"",
            "#include_next <b.c>",
            "/* note */ #include \"b.c\"",
            "/* long\n note */ #include /* why */ \"b.c\"",
            "# /* x */ include \"b.c\"",
            "#include \\\n  \"b.c\"\n",
            "%:include \"b.c\"",
            "#if 0\n#include \"b.c\"\n#endif",
        ] {
            assert_eq!(includes(source), ["b.c"], "{source}");
        }
        for source in [
            "int include = 1;",
            "#includes \"b.c\"",
            "// #include \"b.c\"",
            "",
        ] {
            assert!(includes(source).is_empty(), "{source}");
        }
        assert!(graph(&[("a.c", "#include \\\n PART")]).computed);
        assert!(!graph(&[("a.c", "#define X 1\n#pragma once\n")]).computed);
    }

    #[test]
    fn only_standalone_sources_limit_static_functions() {
        for path in ["a.c", "dir/a.CC", "a.cpp", "a.cxx"] {
            assert!(is_source_file(path), "{path}");
        }
        for path in ["a.h", "a.hpp", "a.hh", "a.hxx", "a", "c", "a.inc"] {
            assert!(!is_source_file(path), "{path}");
        }
    }
}
