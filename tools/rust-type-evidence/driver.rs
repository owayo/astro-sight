//! Rust 1.100.0 の選択したコンパイルから、THIR と展開後の定義を一緒に取り出す。
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_hir_analysis;
extern crate rustc_interface;
extern crate rustc_middle;
extern crate rustc_mir_build;
extern crate rustc_session;
extern crate rustc_span;

use rustc_data_structures::fingerprint::Fingerprint;
use rustc_data_structures::stable_hash::{StableHash, StableHasher};
use rustc_driver::{Callbacks, Compilation};
use rustc_hir::def::DefKind;
use rustc_interface::interface;
use rustc_middle::thir::{Expr, ExprId, ExprKind, PatKind, Thir};
use rustc_middle::ty::{self, TyCtxt};
use rustc_middle::util::Providers;
use rustc_mir_build::thir::print::thir_tree;
use rustc_span::def_id::LOCAL_CRATE;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const VERSION: &str = env!("ASTRO_SIGHT_RUSTC_VERSION");
const SEMANTICS: &str = "ASTRO_RUST_SEMANTICS_V2";
const SIGNATURES: &str = "ASTRO_RUST_SIGNATURES_V1";

fn fingerprint(value: Fingerprint) -> String {
    format!("{:032x}", u128::from_le_bytes(value.to_le_bytes()))
}

fn hash(tcx: TyCtxt<'_>, value: impl StableHash) -> String {
    tcx.with_stable_hashing_context(|mut context| {
        let mut hasher = StableHasher::new();
        value.stable_hash(&mut context, &mut hasher);
        fingerprint(hasher.finish())
    })
}

fn write_records(path: &Path, header: &str, rows: BTreeSet<String>) -> io::Result<()> {
    let mut output = BufWriter::new(File::create_new(path)?);
    writeln!(output, "{header}")?;
    let count = rows.len();
    for row in rows {
        writeln!(output, "{row}")?;
    }
    writeln!(output, "END\t{count}")?;
    output.flush()
}

struct Evidence {
    manifest: PathBuf,
    thir: PathBuf,
    async_calls: BTreeSet<String>,
    library: bool,
    accessors: BTreeSet<u32>,
    arguments: BTreeSet<(u32, String)>,
}

fn unscoped<'a, 'tcx>(body: &'a Thir<'tcx>, mut id: ExprId) -> &'a Expr<'tcx> {
    loop {
        let expr = &body.exprs[id];
        match expr.kind {
            ExprKind::Scope { value, .. } => id = value,
            _ => return expr,
        }
    }
}

// 引数の共有参照からプリミティブのフィールドを読むだけの自由関数。
fn is_field_reader(body: &Thir<'_>, root: ExprId) -> bool {
    let [param] = body.params.raw.as_slice() else {
        return false;
    };
    let Some(pat) = &param.pat else { return false };
    let PatKind::Binding {
        var,
        subpattern: None,
        ..
    } = &pat.kind
    else {
        return false;
    };
    let ty::Ref(_, inner, rustc_hir::Mutability::Not) = *param.ty.kind() else {
        return false;
    };
    if !matches!(inner.kind(), ty::Adt(def, _) if def.is_struct() && def.did().is_local()) {
        return false;
    }
    let ExprKind::Block { block } = unscoped(body, root).kind else {
        return false;
    };
    let block = &body.blocks[block];
    let Some(value) = block.expr.filter(|_| block.stmts.is_empty()) else {
        return false;
    };
    let value = unscoped(body, value);
    if !matches!(
        value.ty.kind(),
        ty::Uint(_) | ty::Int(_) | ty::Bool | ty::Char | ty::Float(_)
    ) {
        return false;
    }
    let ExprKind::Field { lhs, .. } = value.kind else {
        return false;
    };
    let ExprKind::Deref { arg } = unscoped(body, lhs).kind else {
        return false;
    };
    matches!(unscoped(body, arg).kind, ExprKind::VarRef { id } if id == *var)
}

impl Evidence {
    fn library_argument(&mut self, body: &Thir<'_>, value: ExprId, target: u32) {
        let mut arg = unscoped(body, value);
        if let ExprKind::Borrow { arg: place, .. } = arg.kind {
            let ExprKind::Deref { arg: receiver } = unscoped(body, place).kind else {
                return;
            };
            arg = unscoped(body, receiver);
        }
        if let ExprKind::VarRef { id } = arg.kind
            && !arg.span.from_expansion()
            && matches!(arg.ty.kind(), ty::Ref(_, inner, rustc_hir::Mutability::Not)
                if matches!(inner.kind(), ty::Adt(def, _) if def.is_struct() && def.did().is_local()))
        {
            let record = format!(
                "P\t{}\t{}\t{:?}",
                id.0.owner.def_id.local_def_index.as_u32(),
                id.0.local_id.as_u32(),
                arg.span
            );
            self.arguments.insert((target, record));
        }
    }
    fn thir(&mut self, tcx: TyCtxt<'_>) -> io::Result<()> {
        let mut out = BufWriter::new(File::create_new(&self.thir)?);
        // rustc の -Zunpretty=thir-tree と同順。MIR の解析が THIR を消費する前に書く。
        rustc_hir_analysis::check_crate(tcx);
        tcx.dcx().abort_if_errors();
        let mut providers = Providers::default();
        rustc_mir_build::provide(&mut providers);
        for id in tcx.hir_body_owners() {
            writeln!(out, "{id:?}:\n{}\n", thir_tree(tcx, id))?;
            // 通常の MIR 構築が消費するクエリキャッシュとは別に、同じ展開結果から THIR を下ろす。
            let (body, root) = (providers.queries.thir_body)(tcx, id)
                .map_err(|_| io::Error::other("missing compiler call information"))?;
            let body = body.steal();
            if self.library && tcx.def_kind(id) == DefKind::Fn && is_field_reader(&body, root) {
                self.accessors.insert(id.local_def_index.as_u32());
            }
            for expr in &body.exprs {
                if self.library
                    && let ExprKind::Call {
                        ty,
                        ref args,
                        from_hir_call: true,
                        ..
                    } = expr.kind
                    && let [arg] = args.as_ref()
                    && let ty::FnDef(target, _) = *ty.kind()
                    && target.is_local()
                    && tcx.def_kind(target) == DefKind::Fn
                {
                    self.library_argument(&body, *arg, target.index.as_u32());
                }
                if let ExprKind::Call {
                    ty,
                    from_hir_call: true,
                    ..
                } = expr.kind
                    && let ty::FnDef(target, _) = *ty.kind()
                    && !target.is_local()
                    && (tcx.def_kind(target) == DefKind::Fn
                        || tcx.inherent_impl_of_assoc(target).is_some())
                    && tcx.asyncness(target).is_async()
                    && let ty::Alias(_, alias) = *expr.ty.kind()
                    && let ty::AliasTyKind::Opaque { def_id } = alias.kind
                    && tcx.parent(def_id) == target
                {
                    self.async_calls.insert(format!(
                        "Q\t{}\t{}",
                        target.krate.as_u32(),
                        target.index.as_u32()
                    ));
                }
            }
        }
        out.flush()
    }

    fn manifest(&self, tcx: TyCtxt<'_>) -> io::Result<()> {
        let mut rows = self.async_calls.clone();
        if self.library {
            rows.insert(format!(
                "L\t{:016x}",
                tcx.stable_crate_id(LOCAL_CRATE).as_u64()
            ));
            rows.extend(
                self.arguments
                    .iter()
                    .filter(|(target, _)| self.accessors.contains(target))
                    .map(|(_, row)| row.clone()),
            );
        }
        let mut signatures = BTreeSet::new();
        let mut short_ids = BTreeSet::new();
        for krate in std::iter::once(LOCAL_CRATE).chain(tcx.crates(()).iter().copied()) {
            let name = tcx.crate_name(krate);
            let stable = tcx.stable_crate_id(krate).as_u64();
            let debug = format!("{:?}", krate.as_def_id());
            let short = debug
                .split_once(" ~ ")
                .and_then(|(_, name)| name.split_once('['))
                .and_then(|(_, tail)| tail.split_once(']'))
                .map(|(short, _)| short)
                .filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| io::Error::other("unsupported compiler crate identity"))?;
            if !short_ids.insert((name, short.to_owned())) {
                return Err(io::Error::other(
                    "ambiguous shortened compiler crate identity",
                ));
            }
            let svh = if krate == LOCAL_CRATE {
                "-".to_owned()
            } else {
                tcx.crate_hash(krate).to_hex()
            };
            rows.insert(format!(
                "C\t{}\t{name}\t{stable:016x}\t{short}\t{svh}",
                krate.as_u32()
            ));
        }
        for id in tcx.iter_local_def_id() {
            let index = id.local_def_index.as_u32();
            let kind = tcx.def_kind(id);
            let path = fingerprint(tcx.def_path_hash(id.into()).0);
            rows.insert(format!("D\t{index}\t{path}\t{kind:?}"));
        }
        // 暗黙の破棄では、呼び出す側の THIR に実装メソッド名が現れない。
        // ローカルの全実装を対象とし、別のトレイトにある同名メソッドは含めない。
        let lang_items = tcx.lang_items();
        for trait_id in [
            lang_items.drop_trait(),
            lang_items.destruct_trait(),
            lang_items.async_drop_trait(),
        ] {
            let trait_id =
                trait_id.ok_or_else(|| io::Error::other("missing destructor lang item"))?;
            let methods = tcx.associated_item_def_ids(trait_id);
            for &impl_id in tcx.local_trait_impls(trait_id) {
                let implementors = tcx.impl_item_implementor_ids(impl_id);
                for &method in methods {
                    if tcx.def_kind(method) != DefKind::AssocFn {
                        continue;
                    }
                    let target = match implementors.get(&method) {
                        Some(&target) => target,
                        None if tcx.defaultness(method).has_value() => method,
                        None => return Err(io::Error::other("missing destructor implementation")),
                    };
                    if tcx.def_kind(target) != DefKind::AssocFn {
                        return Err(io::Error::other("unresolved destructor method"));
                    }
                    // 上流の既定メソッドはクレートハッシュを照合する。
                    if let Some(id) = target.as_local() {
                        rows.insert(format!("I\t{}", id.local_def_index.as_u32()));
                    }
                }
            }
        }
        for owner in tcx.hir_crate_items(()).owners() {
            let id = owner.def_id;
            let index = id.local_def_index.as_u32();
            let nodes = tcx.hir_owner_nodes(owner);
            let attrs = tcx
                .hir_attr_map(owner)
                .opt_hash
                .ok_or_else(|| io::Error::other("missing HIR attribute hash"))?;
            rows.insert(format!("A\t{index}\t{}", fingerprint(attrs)));
            let kind = tcx.def_kind(id);
            match kind {
                DefKind::Fn | DefKind::AssocFn => {
                    let sig = nodes
                        .node()
                        .fn_sig()
                        .ok_or_else(|| io::Error::other("missing HIR function signature"))?;
                    let sig = hash(
                        tcx,
                        (
                            sig,
                            tcx.fn_sig(id).instantiate_identity(),
                            tcx.generics_of(id),
                            tcx.clauses_of(id),
                        ),
                    );
                    signatures.insert(format!("F\t{index}\t{sig}"));
                }
                DefKind::Const | DefKind::Static { .. } | DefKind::AssocConst => {
                    let ty = hash(
                        tcx,
                        (
                            tcx.type_of(id).instantiate_identity(),
                            tcx.generics_of(id),
                            tcx.clauses_of(id),
                        ),
                    );
                    rows.insert(format!("T\t{index}\t{ty}"));
                }
                _ => {
                    let owner = tcx.hir_owner(id);
                    let full = hash(tcx, owner);
                    rows.insert(format!("H\t{index}\t{full}"));
                }
            }
        }
        let mut path = self.manifest.clone().into_os_string();
        path.push(".signatures");
        write_records(Path::new(&path), SIGNATURES, signatures)?;
        write_records(&self.manifest, SEMANTICS, rows)
    }
}

impl Callbacks for Evidence {
    fn after_expansion<'tcx>(&mut self, _: &interface::Compiler, tcx: TyCtxt<'tcx>) -> Compilation {
        if let Err(err) = self.thir(tcx) {
            tcx.dcx().fatal(format!("could not write Rust THIR: {err}"));
        }
        Compilation::Continue
    }

    fn after_analysis<'tcx>(&mut self, _: &interface::Compiler, tcx: TyCtxt<'tcx>) -> Compilation {
        if let Err(err) = self.manifest(tcx) {
            tcx.dcx()
                .fatal(format!("could not write Rust semantic evidence: {err}"));
        }
        if self.library {
            Compilation::Continue
        } else {
            Compilation::Stop
        }
    }
}

fn rustc_output(compiler: &OsString, args: &[&str]) -> io::Result<String> {
    let result = Command::new(compiler).args(args).output()?;
    if !result.status.success() {
        return Err(io::Error::other("could not query selected rustc"));
    }
    String::from_utf8(result.stdout)
        .map(|s| s.trim_end().to_owned())
        .map_err(io::Error::other)
}

const MARKER: &str = "--astro-sight-proof=";

fn selected_args(raw: &[OsString]) -> io::Result<Option<(Vec<String>, PathBuf)>> {
    let response = raw
        .iter()
        .any(|arg| arg.as_encoded_bytes().starts_with(b"@"));
    let explicit = raw
        .iter()
        .any(|arg| arg.as_encoded_bytes().starts_with(MARKER.as_bytes()));
    if !response && !explicit {
        return Ok(None);
    }
    let Some(mut args): Option<Vec<_>> = raw
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect()
    else {
        if explicit {
            return Err(io::Error::other("unsupported non-UTF-8 compiler argument"));
        }
        return Ok(None);
    };
    if response {
        args = rustc_driver::catch_fatal_errors(|| {
            let diagnostics = rustc_session::EarlyDiagCtxt::new(Default::default());
            rustc_driver::args::arg_expand_all(&diagnostics, &args)
        })
        .map_err(|_| io::Error::other("invalid rustc response file"))?;
    }
    let mut markers = args.iter().enumerate().filter_map(|(i, arg)| {
        arg.strip_prefix(MARKER)
            .map(|path| (i, PathBuf::from(path)))
    });
    let Some((at, manifest)) = markers.next() else {
        return Ok(None);
    };
    if markers.next().is_some() {
        return Err(io::Error::other("multiple proof outputs"));
    }
    args.remove(at);
    Ok(Some((args, manifest)))
}

fn run() -> io::Result<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let compiler = args
        .next()
        .ok_or_else(|| io::Error::other("expected rustc path"))?;
    if compiler == "--astro-sight-driver-version" {
        println!("{VERSION}");
        return Ok(ExitCode::SUCCESS);
    }
    let raw: Vec<_> = args.collect();
    let Some((mut args, manifest)) = selected_args(&raw)? else {
        let status = Command::new(compiler).args(raw).status()?;
        return Ok(ExitCode::from(
            status.code().and_then(|n| n.try_into().ok()).unwrap_or(1),
        ));
    };
    if rustc_output(&compiler, &["-vV"])?
        .lines()
        .ne(VERSION.lines())
    {
        return Err(io::Error::other(
            "selected rustc differs from the compiler driver",
        ));
    }
    let library = args
        .iter()
        .position(|arg| arg == "--astro-sight-library")
        .is_some_and(|i| {
            args.remove(i);
            true
        });
    let pretty: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "-Zunpretty=thir-tree")
        .map(|(i, _)| i)
        .collect();
    if pretty.len() != 1 || !manifest.is_absolute() {
        return Err(io::Error::other(
            "expected THIR and an absolute proof output",
        ));
    }
    args.remove(pretty[0]);
    let mut outs = args.windows(2).filter(|args| args[0] == "-o");
    let thir = outs
        .next()
        .map(|a| PathBuf::from(&a[1]))
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("expected an absolute THIR output"))?;
    if outs.next().is_some() {
        return Err(io::Error::other("multiple THIR outputs"));
    }
    if library && let Some(i) = args.iter().position(|s| s == "-o") {
        args.drain(i..=i + 1);
    }
    let cache = manifest.with_added_extension("incremental");
    args.push(format!("-Cincremental={}", cache.display()));
    args.push("-Zincremental-ignore-spans=yes".to_owned());
    if !args
        .iter()
        .any(|arg| arg == "--sysroot" || arg.starts_with("--sysroot="))
    {
        args.extend([
            "--sysroot".to_owned(),
            rustc_output(&compiler, &["--print", "sysroot"])?,
        ]);
    }
    // run_compiler は @ を一度展開する。応答ファイル内で文字どおりの @ から始まった引数は
    // 再展開せずに渡す。Cargo と同じ改行区切りで表現できない引数は拒否する。
    let literal_args = if args.iter().any(|arg| arg.starts_with('@')) {
        if args
            .iter()
            .any(|arg| arg.contains('\n') || arg.ends_with('\r'))
        {
            return Err(io::Error::other(
                "cannot re-encode multiline literal rustc response arguments",
            ));
        }
        let path = manifest.with_added_extension("rustc-args");
        let mut response = BufWriter::new(File::create_new(&path)?);
        for arg in &args {
            writeln!(response, "{arg}")?;
        }
        response.flush()?;
        args = vec![format!("@{}", path.display())];
        Some(path)
    } else {
        None
    };
    args.insert(0, compiler.to_string_lossy().into_owned());
    let result = rustc_driver::catch_with_exit_code(|| {
        rustc_driver::run_compiler(
            &args,
            &mut Evidence {
                manifest,
                thir,
                async_calls: BTreeSet::new(),
                library,
                accessors: BTreeSet::new(),
                arguments: BTreeSet::new(),
            },
        )
    });
    if let Some(path) = literal_args {
        std::fs::remove_file(path)?;
    }
    Ok(result)
}

fn main() -> ExitCode {
    run().unwrap_or_else(|e| {
        eprintln!("{e}");
        ExitCode::FAILURE
    })
}
