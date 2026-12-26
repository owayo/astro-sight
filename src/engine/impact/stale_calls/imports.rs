//! 呼び出す側のファイルの取り込みと、それが変えたファイルを指すか。
//!
//! 参照が変えた関数を指すかは、影響の分析が先に確かめている。ここでは、名前がその取り込みで付いたものかと、
//! 書いた経路が変えたファイルの名前で終わるかだけを見る。

use tree_sitter::Node;

use super::syntax::is_js;
use crate::language::LangId;

/// 取り込み 1 つ。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Import {
    /// ファイルの中での名前。`import a.b` では `a.b`。
    pub(super) local: String,
    /// 取り込んだものの、元の名前。モジュールそのものなら `None`。
    pub(super) name: Option<String>,
    /// モジュールの経路の、最後の部分。
    pub(super) module: String,
}

/// 取り込みの文か。中の名前は、使い方として読まない。
pub(super) fn is_statement(lang: LangId, kind: &str) -> bool {
    match lang {
        LangId::Python => matches!(
            kind,
            "future_import_statement" | "import_from_statement" | "import_statement"
        ),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => kind == "import_statement",
        LangId::Go => kind == "import_declaration",
        LangId::Java | LangId::Swift => kind == "import_declaration",
        LangId::Kotlin => kind == "import_header",
        LangId::CSharp => kind == "using_directive",
        LangId::Php => kind == "namespace_use_declaration",
        LangId::Rust => kind == "use_declaration",
        LangId::C => kind == "preproc_include",
        LangId::Ruby | LangId::Zig | LangId::Cpp | LangId::Bash | LangId::Xojo => false,
    }
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// `'./shop/rates.js'` の `rates`。
fn module_of(specifier: &str) -> String {
    let path = specifier.trim_matches(['"', '\'', '`']);
    let last = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = match last.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() && stem != "." => stem,
        _ => last,
    };
    stem.to_owned()
}

pub(super) fn read(lang: LangId, statement: Node<'_>, source: &[u8]) -> Vec<Import> {
    let mut found = Vec::new();
    let mut add = |local: &str, name: Option<&str>, module: &str| {
        found.push(Import {
            local: local.to_owned(),
            name: name.map(str::to_owned),
            module: module.to_owned(),
        });
    };
    match lang {
        LangId::Python => {
            let module = statement.child_by_field_name("module_name");
            let module_name = module.map(|module| text(module, source));
            let last = |path: &str| path.rsplit('.').next().unwrap_or(path).to_owned();
            let mut cursor = statement.walk();
            for part in statement.children_by_field_name("name", &mut cursor) {
                let field = |name| part.child_by_field_name(name).map(|n| text(n, source));
                let name = field("name").unwrap_or_else(|| text(part, source));
                match module_name {
                    Some(module) => add(field("alias").unwrap_or(name), Some(name), &last(module)),
                    None => add(field("alias").unwrap_or(name), None, &last(name)),
                }
            }
        }
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            let module = statement.child_by_field_name("source");
            let module = module.map_or_else(String::new, |module| module_of(text(module, source)));
            let clauses = children(statement).into_iter();
            for clause in clauses.filter(|child| child.kind() == "import_clause") {
                for part in children(clause) {
                    match part.kind() {
                        "identifier" => add(text(part, source), Some("default"), &module),
                        "namespace_import" => {
                            for name in children(part) {
                                add(text(name, source), None, &module);
                            }
                        }
                        "named_imports" => {
                            for one in children(part) {
                                let Some(name) = one.child_by_field_name("name") else {
                                    continue;
                                };
                                let local = one.child_by_field_name("alias").unwrap_or(name);
                                let name = Some(text(name, source));
                                add(text(local, source), name, &module);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        LangId::Go => {
            let mut open = vec![statement];
            while let Some(node) = open.pop() {
                if node.kind() != "import_spec" {
                    open.extend(children(node));
                    continue;
                }
                let Some(path) = node.child_by_field_name("path") else {
                    continue;
                };
                let path = text(path, source).trim_matches(['"', '`']);
                let module = path.rsplit('/').next().unwrap_or(path);
                let alias = node.child_by_field_name("name");
                add(
                    alias.map_or(module, |alias| text(alias, source)),
                    None,
                    module,
                );
            }
        }
        LangId::Rust => {
            // 開いている経路と、その前に書いた最後の部分。
            let mut open: Vec<(Node<'_>, String)> = Vec::new();
            open.extend(
                statement
                    .child_by_field_name("argument")
                    .map(|argument| (argument, String::new())),
            );
            while let Some((node, module)) = open.pop() {
                let field = |name| node.child_by_field_name(name);
                let last = |path: Node<'_>| {
                    let path = text(path, source);
                    path.rsplit("::").next().unwrap_or(path).trim().to_owned()
                };
                let module_of = |path: Option<Node<'_>>| path.map_or(module.clone(), last);
                match node.kind() {
                    "identifier" => {
                        let name = text(node, source);
                        add(name, Some(name), &module);
                    }
                    "scoped_identifier" => {
                        if let Some(name) = field("name") {
                            let name = text(name, source);
                            add(name, Some(name), &module_of(field("path")));
                        }
                    }
                    "use_as_clause" => {
                        if let (Some(path), Some(alias)) = (field("path"), field("alias")) {
                            let outer = path.child_by_field_name("path");
                            add(text(alias, source), Some(&last(path)), &module_of(outer));
                        }
                    }
                    "scoped_use_list" => {
                        let outer = module_of(field("path"));
                        open.extend(field("list").map(|list| (list, outer)));
                    }
                    "use_list" => {
                        open.extend(children(node).into_iter().map(|one| (one, module.clone())));
                    }
                    _ => {}
                }
            }
        }
        LangId::Kotlin | LangId::Php => {
            // 名前が何の取り込みかだけを見る。
            let spelling = text(statement, source);
            let spelling = spelling.trim_end_matches(';');
            let local = spelling.rsplit([' ', '.', '\\']).next().unwrap_or(spelling);
            add(local, Some(local), "");
        }
        LangId::Java
        | LangId::CSharp
        | LangId::Swift
        | LangId::C
        | LangId::Ruby
        | LangId::Zig
        | LangId::Cpp
        | LangId::Bash
        | LangId::Xojo => {}
    }
    found
}

/// `const rates = require('./rates')` と `const rates = @import("rates.zig")` の取り込み。
pub(super) fn binding(lang: LangId, node: Node<'_>, source: &[u8]) -> Option<Vec<Import>> {
    if is_js(lang) && node.kind() == "variable_declarator" {
        let value = node.child_by_field_name("value")?;
        let is_require = value.kind() == "call_expression"
            && value
                .child_by_field_name("function")
                .is_some_and(|function| text(function, source) == "require");
        let arguments = value
            .child_by_field_name("arguments")
            .filter(|_| is_require)?;
        let module = module_of(text(*children(arguments).first()?, source));
        let import = |local: Node<'_>, name: Option<Node<'_>>| Import {
            local: text(local, source).to_owned(),
            name: name.map(|name| text(name, source).to_owned()),
            module: module.clone(),
        };
        let target = node.child_by_field_name("name")?;
        return match target.kind() {
            "identifier" => Some(vec![import(target, None)]),
            "object_pattern" => {
                let mut found = Vec::new();
                for part in children(target) {
                    found.push(match part.kind() {
                        "shorthand_property_identifier_pattern" => import(part, Some(part)),
                        "pair_pattern" => {
                            let local = part.child_by_field_name("value")?;
                            import(local, Some(part.child_by_field_name("key")?))
                        }
                        _ => return None,
                    });
                }
                Some(found)
            }
            _ => None,
        };
    }
    if lang == LangId::Zig && node.kind() == "variable_declaration" {
        let parts = children(node);
        let [local, .., value] = parts.as_slice() else {
            return None;
        };
        let (call, name) = match value.kind() {
            "field_expression" => (
                value.child_by_field_name("object")?,
                value.child_by_field_name("member"),
            ),
            _ => (*value, None),
        };
        let spelling = text(call, source).strip_prefix("@import(")?;
        return Some(vec![Import {
            local: text(*local, source).to_owned(),
            name: name.map(|name| text(name, source).to_owned()),
            module: module_of(spelling.trim_end_matches(')').trim()),
        }]);
    }
    None
}

/// `path` のファイルを指すモジュールの名前。
fn module_names(lang: LangId, path: &str) -> Vec<&str> {
    let (directory, file) = path.rsplit_once('/').unwrap_or(("", path));
    let folder = directory.rsplit('/').next().unwrap_or(directory);
    if lang == LangId::Go {
        return vec![folder];
    }
    let stem = file.split_once('.').map_or(file, |(stem, _)| stem);
    let is_folder = matches!(stem, "__init__" | "index" | "lib" | "main" | "mod");
    if is_folder {
        vec![stem, folder]
    } else {
        vec![stem]
    }
}

/// 名前 `local` で取り込んだ `name` が、`path` のファイルのものか。
pub(super) fn names_file(
    lang: LangId,
    imports: &[Import],
    (local, name): (&str, &str),
    path: &str,
) -> bool {
    let modules = module_names(lang, path);
    imports.iter().any(|import| {
        let is_same = match import.name.as_deref() {
            Some("default") => import.local == name,
            imported => imported == Some(name),
        };
        import.local == local && is_same && modules.contains(&import.module.as_str())
    })
}

/// 編集した Rust の呼び出しでは、別の対象を同じ名前で取り込んでいれば、
/// 修飾とファイル名の一致だけで直し忘れとしない。
pub(super) fn has_competing_import(imports: &[Import], call: &super::Call, path: &str) -> bool {
    let local = match &call.target {
        super::Target::Bare => &call.written,
        super::Target::Named(parts) => {
            let [name] = parts.as_slice() else {
                return true;
            };
            name
        }
        super::Target::Own(_) => return true,
    };
    let mut bindings = imports.iter().filter(|import| import.local == *local);
    let Some(binding) = bindings.next() else {
        return false;
    };
    bindings.next().is_some()
        || matches!(call.target, super::Target::Named(_))
            && binding
                .name
                .as_deref()
                .is_none_or(|name| !module_names(LangId::Rust, path).contains(&name))
}

/// `qualifier` が、`path` のファイルのモジュールを指すか。
pub(super) fn is_module(
    lang: LangId,
    imports: &[Import],
    qualifier: &[String],
    path: &str,
) -> bool {
    let modules = module_names(lang, path);
    let is_named = |name: &str| modules.contains(&name);
    let spelling = qualifier.join(".");
    imports.iter().any(|import| {
        import.local == spelling
            && match &import.name {
                None => is_named(&import.module),
                // `from shop import rates` と `use crate::rates;`
                Some(name) => is_named(name) && matches!(lang, LangId::Python | LangId::Rust),
            }
    }) || lang == LangId::Rust && qualifier.last().is_some_and(|last| is_named(last))
}
