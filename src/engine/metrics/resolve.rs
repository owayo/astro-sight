use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::Path;
use std::rc::Rc;

use tree_sitter::Node;

use crate::engine::rust_use_tree::{PendingUse, UsePathOrigin};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;
use crate::models::metrics::MetricsDiagnostic;

pub(super) struct ResolutionIndex {
    pub rust: super::rust_modules::RustModules,
    pub javascript: super::js_config::JsConfigs,
}

pub(super) struct Dependency {
    pub source: Rc<str>,
    pub line: usize,
    pub tiers: Vec<Vec<String>>,
    pub kind: String,
    pub rule: &'static str,
    pub failure: &'static str,
}

impl Dependency {
    pub fn resolve(&self, paths: &BTreeMap<String, usize>) -> Result<usize, &'static str> {
        for tier in &self.tiers {
            let matches: BTreeSet<_> = tier.iter().filter_map(|p| paths.get(p).copied()).collect();
            if matches.len() > 1 {
                return Err("ambiguous");
            }
            if let Some(&id) = matches.first() {
                return Ok(id);
            }
        }
        Err(self.failure)
    }
}

pub(super) fn extract(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    path: &str,
    paths: &BTreeMap<String, usize>,
    index: &ResolutionIndex,
    diagnostics: &mut Vec<MetricsDiagnostic>,
) -> anyhow::Result<Vec<Dependency>> {
    if lang == LangId::Rust {
        return Ok(rust_dependencies(
            rust_declarations(root, source),
            source,
            path,
            &index.rust,
            diagnostics,
        ));
    }
    let supported = match lang {
        LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Python
        | LangId::C
        | LangId::Cpp
        | LangId::Ruby
        | LangId::Bash
        | LangId::Zig => true,
        LangId::Go
        | LangId::Java
        | LangId::Kotlin
        | LangId::Swift
        | LangId::CSharp
        | LangId::Php
        | LangId::Xojo => false,
        LangId::Rust => unreachable!(),
    };
    if !supported {
        diagnostics.push(diagnostic(path, None, "dependency_resolution_unsupported",
            format!("Local dependency resolution is not implemented for {lang}; complexity is still measured")));
        return Ok(crate::engine::imports::extract_imports(root, source, lang)?
            .into_iter()
            .map(|import| Dependency {
                source: import.source.into(),
                line: import.line,
                tiers: Vec::new(),
                kind: format!("{:?}", import.kind).to_lowercase(),
                rule: "unsupported_language",
                failure: "unsupported_language",
            })
            .collect());
    }
    let imports = crate::engine::imports::extract_imports(root, source, lang)?;
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx)
            && node.kind() == "call_expression"
            && let Some(function) = node.child_by_field_name("function")
            && matches!(text(function, source), "import" | "require")
            && let Some(arguments) = node.child_by_field_name("arguments")
        {
            let mut cursor = arguments.walk();
            let argument = arguments
                .named_children(&mut cursor)
                .find(|child| child.kind() != "comment");
            let literal = argument.is_some_and(|arg| {
                arg.kind() == "string"
                    || (text(function, source) == "import"
                        && arg.kind() == "template_string"
                        && !text(arg, source).contains("${"))
            });
            if !literal {
                diagnostics.push(diagnostic(
                    path,
                    Some(node.start_position().row),
                    "dynamic_import",
                    "Import target is not a static string; no dependency edge was inferred".into(),
                ));
            }
        }
        // 式展開を含む require は依存に出ないので、落としたことを申告する。
        if lang == LangId::Ruby
            && node.kind() == "call"
            && let Some(method) = node.child_by_field_name("method")
            && matches!(text(method, source), "require" | "require_relative")
            && let Some(arguments) = node.child_by_field_name("arguments")
        {
            let mut cursor = arguments.walk();
            let is_dynamic = arguments
                .named_children(&mut cursor)
                .any(crate::engine::imports::has_interpolation);
            if is_dynamic {
                diagnostics.push(diagnostic(
                    path,
                    Some(node.start_position().row),
                    "dynamic_import",
                    "Import target is not a static string; no dependency edge was inferred".into(),
                ));
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    let parent = parent(path);
    let mut dependencies = Vec::new();
    for import in imports {
        let target = import.source.as_str();
        let javascript = matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx);
        let (js_tiers, js_rule, js_failure) = if javascript {
            index.javascript.candidates(path, target, lang)
        } else {
            (Vec::new(), "static_local_import", "external_or_unresolved")
        };
        let tiers = match lang {
            LangId::Javascript | LangId::Typescript | LangId::Tsx => js_tiers,
            LangId::Python => python_candidates(&parent, target, paths),
            LangId::C | LangId::Cpp => {
                if import.context.contains('"') && !target.contains(['\n', '$']) {
                    vec![vec![join(&parent, target)], vec![normalize(target)]]
                } else {
                    Vec::new()
                }
            }
            LangId::Ruby => {
                if import.context.trim_start().starts_with("require_relative")
                    && !target.contains("#{")
                {
                    let base = join(&parent, target);
                    vec![vec![base.clone(), format!("{base}.rb")]]
                } else {
                    Vec::new()
                }
            }
            LangId::Bash => {
                // source の相対パスはスクリプトの場所ではなく実行時の cwd に依存する。
                Vec::new()
            }
            LangId::Zig => {
                if target.ends_with(".zig") {
                    vec![vec![join(&parent, target)]]
                } else {
                    Vec::new()
                }
            }
            LangId::Rust
            | LangId::Go
            | LangId::Java
            | LangId::Kotlin
            | LangId::Swift
            | LangId::CSharp
            | LangId::Php
            | LangId::Xojo => unreachable!(),
        };
        dependencies.push(Dependency {
            source: import.source.into(),
            line: import.line,
            tiers,
            kind: format!("{:?}", import.kind).to_lowercase(),
            rule: js_rule,
            failure: js_failure,
        });
    }
    // `from . import child` の child は package initializer と別の依存先になり得る。
    if lang == LangId::Python {
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            if node.kind() == "import_from_statement"
                && let Some(module) = node.child_by_field_name("module_name")
            {
                let module = text(module, source);
                let mut cursor = node.walk();
                for child in node.children_by_field_name("name", &mut cursor) {
                    let name = child.child_by_field_name("name").unwrap_or(child);
                    let name = text(name, source);
                    let target = if module.ends_with('.') {
                        format!("{module}{name}")
                    } else {
                        format!("{module}.{name}")
                    };
                    let tiers = python_candidates(&parent, &target, paths);
                    // from の属性 import をモジュールの不明依存として二重申告しない。
                    if tiers.iter().flatten().any(|p| paths.contains_key(p)) {
                        dependencies.push(Dependency {
                            source: target.into(),
                            line: node.start_position().row,
                            tiers,
                            kind: "import".into(),
                            rule: "python_module",
                            failure: "external_or_unresolved",
                        });
                    }
                }
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }
    Ok(dependencies)
}

pub(super) fn js_candidates(base: &str, lang: LangId) -> Vec<Vec<String>> {
    let exact = vec![base.to_string()];
    let typescript = matches!(lang, LangId::Typescript | LangId::Tsx);
    if typescript && let Some(stem) = base.strip_suffix(".js") {
        return vec![vec![format!("{stem}.ts"), format!("{stem}.tsx")], exact];
    }
    if typescript && let Some(stem) = base.strip_suffix(".mjs") {
        return vec![vec![format!("{stem}.mts")], exact];
    }
    if typescript && let Some(stem) = base.strip_suffix(".cjs") {
        return vec![vec![format!("{stem}.cts")], exact];
    }
    let extensions = ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"];
    // task.content のような名前では、末尾の .content もファイル名の一部。
    if let Some(ext) = Path::new(base).extension().and_then(|ext| ext.to_str())
        && extensions
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    {
        return vec![exact];
    }
    vec![
        exact,
        extensions
            .iter()
            .map(|ext| format!("{base}.{ext}"))
            .collect(),
        extensions
            .iter()
            .map(|ext| format!("{base}/index.{ext}"))
            .collect(),
    ]
}

fn python_candidates(
    parent: &str,
    target: &str,
    paths: &BTreeMap<String, usize>,
) -> Vec<Vec<String>> {
    let level = target.bytes().take_while(|&c| c == b'.').count();
    let module = target[level..].replace('.', "/");
    let bases = if level == 0 {
        vec![module.clone(), join("src", &module)]
    } else {
        let mut base = parent.to_string();
        for _ in 1..level {
            if base.is_empty() {
                return Vec::new();
            }
            base = self::parent(&base);
        }
        vec![join(&base, &module)]
    };
    // 同じ検索先では通常パッケージを優先する。ルートと src の検索順は不明なので同じ段に残す。
    let candidates = bases
        .into_iter()
        .map(|base| {
            let package = join(&base, "__init__.py");
            if paths.contains_key(&package) {
                package
            } else {
                format!("{base}.py")
            }
        })
        .collect();
    vec![candidates]
}

pub(super) struct RustDeclaration {
    inline: Vec<String>,
    in_block: bool,
    line: usize,
    kind: RustDeclarationKind,
}

enum RustDeclarationKind {
    Module(String),
    Extern,
    Use {
        pending: PendingUse,
        declaration: std::ops::Range<usize>,
        argument: std::ops::Range<usize>,
    },
}

pub(super) fn rust_declarations(root: Node<'_>, source: &[u8]) -> Vec<RustDeclaration> {
    let mut module = Vec::new();
    let mut scopes = Vec::new();
    let mut lexical_scopes = Vec::new();
    let mut out = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        while lexical_scopes.last().is_some_and(|&d| d >= depth) {
            lexical_scopes.pop();
        }
        if node.kind() == "block" {
            lexical_scopes.push(depth);
        }
        while scopes.last().is_some_and(|&(d, _)| d >= depth) {
            let (_, len) = scopes.pop().unwrap();
            module.truncate(len);
        }
        if node.kind() == "mod_item"
            && let Some(name) = node.child_by_field_name("name")
        {
            let name = text(name, source)
                .strip_prefix("r#")
                .unwrap_or(text(name, source));
            if node.child_by_field_name("body").is_some() {
                scopes.push((depth, module.len()));
                module.push(name.to_string());
            } else {
                out.push(RustDeclaration {
                    inline: module.clone(),
                    in_block: !lexical_scopes.is_empty(),
                    line: node.start_position().row,
                    kind: RustDeclarationKind::Module(name.into()),
                });
            }
        } else if node.kind() == "extern_crate_declaration" {
            out.push(RustDeclaration {
                inline: Vec::new(),
                in_block: false,
                line: node.start_position().row,
                kind: RustDeclarationKind::Extern,
            });
        } else if node.kind() == "use_declaration"
            && let Some(argument) = node.child_by_field_name("argument")
        {
            out.push(RustDeclaration {
                inline: module.clone(),
                in_block: !lexical_scopes.is_empty(),
                line: node.start_position().row,
                kind: RustDeclarationKind::Use {
                    pending: PendingUse::collect(argument, source),
                    declaration: node.byte_range(),
                    argument: argument.byte_range(),
                },
            });
        }
        ControlFlow::Continue(Walk::Descend)
    });
    out
}

pub(super) fn rust_dependencies(
    declarations: Vec<RustDeclaration>,
    source: &[u8],
    path: &str,
    index: &super::rust_modules::RustModules,
    diagnostics: &mut Vec<MetricsDiagnostic>,
) -> Vec<Dependency> {
    let context = index.context(path);
    let mut out = Vec::new();
    for RustDeclaration {
        inline,
        in_block,
        line,
        kind,
    } in declarations
    {
        let mut module = context
            .map(|context| context.module.clone())
            .unwrap_or_default();
        module.extend(inline);
        match kind {
            RustDeclarationKind::Module(name) => {
                let source = format!("mod {name}").into();
                module.push(name);
                let targets = context
                    .filter(|_| !in_block)
                    .map(|context| index.module(context, &module))
                    .unwrap_or_default();
                out.push(Dependency {
                    source,
                    line,
                    tiers: (!targets.is_empty())
                        .then_some(targets)
                        .into_iter()
                        .collect(),
                    kind: "module".into(),
                    rule: "rust_module_declaration",
                    failure: "rust_module_unresolved",
                });
            }
            RustDeclarationKind::Extern => diagnostics.push(diagnostic(
                path,
                Some(line),
                "rust_extern_crate_unverified",
                "Extern crate bindings are not resolved by metrics".into(),
            )),
            RustDeclarationKind::Use {
                pending,
                declaration,
                argument,
            } => {
                let mut edges = Vec::new();
                if pending.targets(&module, &mut edges).is_none() {
                    diagnostics.push(diagnostic(
                        path,
                        Some(line),
                        "rust_use_unresolved",
                        std::str::from_utf8(&source[declaration])
                            .unwrap_or("")
                            .into(),
                    ));
                }
                let original =
                    Rc::<str>::from(std::str::from_utf8(&source[argument]).unwrap_or(""));
                let mut current = context.cloned();
                if let Some(current) = &mut current {
                    current.module = module;
                }
                for (origin, mut target) in edges {
                    for segment in &mut target {
                        *segment = segment.strip_prefix("r#").unwrap_or(segment).to_string();
                    }
                    let (targets, rule) = match current.as_ref() {
                        // ブロック内の束縛はモジュールの索引だけでは証明できない。
                        _ if in_block => (Vec::new(), "rust_lexical_scope_unverified"),
                        Some(context) if origin == UsePathOrigin::Anchored => (
                            index.lookup(context, &target).unwrap_or_default(),
                            "rust_module_index",
                        ),
                        Some(context) if origin == UsePathOrigin::Global => {
                            let mut global = context.clone();
                            global.module = vec!["<extern-prelude>".into()];
                            index.bare(&global, path, &target)
                        }
                        Some(context) => index.bare(context, path, &target),
                        None => (Vec::new(), "rust_module_context_unverified"),
                    };
                    out.push(Dependency {
                        source: Rc::clone(&original),
                        line,
                        tiers: (!targets.is_empty())
                            .then_some(targets)
                            .into_iter()
                            .collect(),
                        kind: "use".into(),
                        rule,
                        failure: match rule {
                            "external"
                            | "rust_lexical_scope_unverified"
                            | "rust_module_context_unverified" => rule,
                            _ => "rust_binding_unresolved",
                        },
                    });
                }
            }
        }
    }
    if context.is_none() && !out.is_empty() {
        diagnostics.push(diagnostic(
            path,
            None,
            "rust_module_context_unverified",
            "The file has no unique declared module owner in the selected scope".into(),
        ));
    }
    out
}

pub(super) fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

pub(super) fn parent(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(p, _)| p)
        .unwrap_or("")
        .to_string()
}

pub(super) fn join(base: &str, target: &str) -> String {
    if target.starts_with('/') || target.contains(['\\', ':', '$']) {
        return format!("<unresolved>/{target}");
    }
    if base.is_empty() {
        normalize(target)
    } else {
        normalize(&format!("{base}/{target}"))
    }
}

fn normalize(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return format!("../{path}");
                }
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

pub(super) fn diagnostic(
    path: &str,
    line: Option<usize>,
    reason: &str,
    message: String,
) -> MetricsDiagnostic {
    MetricsDiagnostic {
        path: path.into(),
        line,
        reason: reason.into(),
        message,
    }
}

#[test]
fn grouped_use_shares_the_original_text_within_one_declaration() {
    let source = b"use crate::m::{A, B as Alias, nested::*};\nuse crate::m::C;";
    let tree = crate::engine::parser::parse_source(source, LangId::Rust).unwrap();
    let imports = rust_dependencies(
        rust_declarations(tree.root_node(), source),
        source,
        "lib.rs",
        &Default::default(),
        &mut Vec::new(),
    );
    assert_eq!(imports.len(), 4);
    for item in &imports[..3] {
        assert_eq!(item.source.as_ref(), "crate::m::{A, B as Alias, nested::*}");
        assert_eq!(item.line, 0);
        assert_eq!(item.source.as_ptr(), imports[0].source.as_ptr());
    }
    assert_eq!(imports[3].line, 1);
    assert_eq!(imports[3].source.as_ref(), "crate::m::C");
}
