//! `impl Trait` と async の戻り値に漏れる auto trait を、本体と宣言の依存から保守的に比べる。
//!
//! 変更された library package の宣言を名前でつなぐ。単純な直接呼び出しは、同じ module の
//! 無条件の非公開関数が一意なときだけその宣言に結ぶ。属性のない非公開の型・値の名前は、旧新の配置と展開を
//! 確かめられたときだけ定義した module とその子孫へ伝える。ほかは同名の候補も依存に残す。公開面と、
//! 両立しない cfg の判定は既存の証明を使う。ファイル数・読み込み量・parse の不足は申告する。
//!
//! glob の import は束縛名を決められない。可視性の修飾の無い glob が変える束縛は、置いた module M と
//! 子孫の module の中だけなので、M の範囲の印 (`@glob:<M の鍵>`) を束縛名に入れ、M と子孫の全ての宣言を変化の
//! 起点にする (Issue #381)。宣言は自分の module の範囲の印だけを参照し、範囲の印の変化は子の module の範囲の
//! 印へ伝える (宣言ごとに祖先の全ての印を持たない)。可視性の修飾のある glob と位置の分からない glob は、
//! package 全体の印 (`@unknown-imports`) にする。宣言を経ずに外へ効く構成 (trait の impl・マクロの呼び出し・
//! 組み込みでない属性・extern ブロック) は名前の伝播に載らないので、範囲の印から伝播した変化がそこへ届くか
//! (展開の見えないマクロの呼び出しと属性は、範囲の glob で意味の変わる宣言があれば届くとする)、旧新のどちらかの
//! 版で範囲を確かめ切れない (置き場をたどり切れない・lib crate のファイルを全て読めていない・`include!` がある・
//! glob のファイルを文字列のパスで読み得る・範囲と祖先の `mod` に属性マクロが付く) なら、package 全体に戻す。
//!
//! lib crate の module の木に無いファイル (`scripts/` の単独のスクリプト、bin だけが使う module など) は lib の型を
//! 変えないので、版ごとに、lib 側から取り込み得るものだけを比べる ([`outside_files`]、Issue #684)。
//!
//! trait の impl は宣言でないので、名前の変化にならない。auto trait (`Send` など) の impl は対象の型の auto trait
//! を決め、その型を隠れた型に含む不透明な戻り値から外へ漏れるので、追加・削除・変更を対象の型の名前の変化として
//! 伝える ([`AutoImpl`]、Issue #687)。
//!
//! 宣言が依存する名前は、識別子の出現の位置で見分けて集める ([`Positions::collect`]、Issue #696)。フィールドの
//! 位置の名前は参照にしない。メソッドの呼び出しの名前と型の後ろの名前 (`Self::name`・`T::name` など) は関連項目の
//! 名前 ([`member_name`]) にし、関連項目の変化だけを受ける。前の部分を構文で決められない修飾パス `P::name` は、
//! ファイルを全て読んだ後に版の crate で `P` を解いて決める ([`resolve_qualified`])。
//!
//! 文面の変わった use 宣言は、束縛ごとに旧新を比べる ([`import_changes`]、Issue #697)。同じものを取り込む束縛は
//! 変化にせず、足した・消した・経路の変わった束縛の名前だけを変化にする。スコープの trait はメソッドの解決を
//! 名前を書かずに変えるので、trait を取り込み得る束縛 (crate の外の項目、解けない束縛、`_` の取り込み) か glob が
//! 変わったときだけ、置いた module のメソッドの解決の印 (`@methods:<module の鍵>`) を変化に入れる。印はメソッドの
//! 呼び出しと型の後ろの名前を持つ宣言だけが参照する ([`classify_imports`])。module の束縛を名前で書かずに使い得る
//! 展開 (確かめられないマクロと属性) がある module は、今までどおり module の全ての宣言に伝える ([`mark_unseen`])。
//! 変わった束縛名は、束縛を名指せる module の範囲 (可視性の修飾の無い束縛は置いた module と子孫) の宣言にだけ届け
//! ([`Branch::within`])、外の crate (extern prelude に入り得る crate の名前) から始まる経路の束縛は、経路の先頭の
//! 名前の変化でだけ変わるとする。束縛は edition が 2018 以降と決まる版でだけ解く。
//!
//! 出すのは公開の関数の変化と不足の申告だけなので、漏れる関数の候補が旧新のどちらにも無く、ファイルを全て読めた package
//! は、宣言を集める前に終える ([`source_files`]、Issue #863)。ほかの package の宣言は、旧新で同じファイルは 1 度だけ
//! ([`Snapshot::share`])、ファイルごとに並列に集める。変化を伝える処理は [`propagation`] にある。

mod clap_help;
mod field_iterators;
mod outside_files;
mod propagation;
mod receivers;
mod source_files;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::ControlFlow;
use std::rc::Rc;

use super::rust_dependencies::crates::{CrateVersion, LibraryVersions};
use super::rust_dependencies::placements::Placements;
use super::rust_dependencies::test_scopes::TestScopes;
use super::rust_dependencies::{
    Candidate, CrateFiles, DependencyIndex, Opened, Resolver, Target, candidates_cover,
    candidates_in_context,
};
use super::*;
use crate::engine::rust_use_tree::{RustPubUseEdge, UsePathOrigin, expand_rust_use_bindings};
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::models::review::{ApiModificationUnverified, ApiModificationUnverifiedReason};
use crate::models::truncation::{TruncationInfo, TruncationReason};

const MAX_FILES: usize = 10_000;
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const UNKNOWN_IMPORTS: &str = "@unknown-imports";
/// module の範囲の印の接頭辞 (`@glob:<module の鍵>`。鍵は crate root からの経路を親から増分で作った指紋)。
/// Issue #381。
const GLOB_SCOPE: &str = "@glob:";
/// 版の lib crate の置き場をたどれない宣言が参照する印。どの module の範囲の glob の変化でも起点に入る
/// (Issue #381)。
const ANY_GLOB_SCOPE: &str = "@glob-any";
/// module の取り込みの印の接頭辞 (`@imports:<module の鍵>`。置き場の分からないファイルは
/// `@imports:<パス>#<inline module の経路>`)。module の全ての宣言が参照し、use 宣言の変化を束縛ごとに比べられない
/// ときに変化に入れる (Issue #697)。
const IMPORTS_SCOPE: &str = "@imports:";
/// module のメソッドの解決の印の接頭辞 (`@methods:<module の鍵>`)。メソッドの呼び出しなど、スコープの trait で
/// 解決が変わり得る出現を持つ宣言が参照し、trait を取り込み得る束縛か glob が変わると変化に入れる (Issue #697)。
const METHODS_SCOPE: &str = "@methods:";
/// 置き場の分からない宣言が参照するメソッドの解決の印。どの module の変化でも起点に入る (Issue #697)。
const ANY_METHODS_SCOPE: &str = "@methods-any";
/// module の束縛の印の接頭辞 (`@exports:<module の鍵>`)。その module を取り込む glob だけが参照し、module の
/// use 宣言の束縛が変わると変化に入れる (Issue #697)。
const EXPORTS_SCOPE: &str = "@exports:";
/// 先の分からない glob が参照する束縛の印。どの module の束縛の変化でも起点に入る (Issue #697)。
const ANY_EXPORTS_SCOPE: &str = "@exports-any";
/// 項目位置のマクロの呼び出しを同じスコープごとに比べる内部名。
const ITEM_MACROS: &str = "@item-macros";
/// 展開が束縛を名前で書かずに使わない std の derive (Issue #697)。展開は `::core` の経路と付いた項目のトークン
/// だけを使う。
const KNOWN_DERIVES: [&str; 9] = super::rust_declarations::STD_DERIVES;
/// 展開が束縛を名前で書かずに使わない std のマクロ (Issue #697)。展開は `$crate` の経路と引数のトークン、書式の
/// 文字列が名指す名前 ([`format_captures`]) と、メソッドの呼び出し (`write!` の `write_fmt`。マクロの呼び出しを
/// 持つ宣言はメソッドの解決の印を参照する) だけを使う。
const KNOWN_MACROS: [&str; 33] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "format",
    "format_args",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "panic",
    "unreachable",
    "todo",
    "unimplemented",
    "vec",
    "matches",
    "concat",
    "stringify",
    "line",
    "column",
    "file",
    "module_path",
    "env",
    "option_env",
    "cfg",
    "include_str",
    "include_bytes",
    "compile_error",
    "dbg",
];

type Key = (String, [u8; 32], String, String);
/// 変化した名前と、その変化の有る条件ごとの分岐。
type ChangedNames = BTreeMap<String, Vec<Branch>>;

/// 名前の変化の 1 つの分岐 (有る条件と、変化の元の種類)。
#[derive(Clone)]
struct Branch {
    conditions: Rc<[AvailabilityAttr]>,
    /// 変化が局所の値の束縛 ([`Declaration::local_names`]) を経ずに済むと言える範囲 (Issue #682)。
    functions: Functions,
    /// 名前の変化が届く module とその子孫。None なら crate 全体。
    within: Option<BTreeSet<Vec<String>>>,
    /// 項目マクロの見えない生成項目にまで広げる分岐か。
    item_macros: bool,
}

impl Branch {
    /// module `module` (crate root からの経路。1 つに決まらなければ None) の宣言に、この分岐の変化が届き得るか
    /// (Issue #697)。置いた module の決まらない宣言には届き得るとする。
    fn reaches(&self, module: Option<&[String]>) -> bool {
        within_reaches(self.within.as_ref(), module)
    }
}

/// 範囲 `within` (範囲と子孫の module。None なら crate 全体) の変化が、module `module` の宣言に届き得るか。
fn within_reaches(within: Option<&BTreeSet<Vec<String>>>, module: Option<&[String]>) -> bool {
    within.is_none_or(|within| {
        module.is_none_or(|module| within.iter().any(|scope| module.starts_with(scope)))
    })
}

/// 値の名前空間の変化と、そのうち局所の値の束縛を経ずに済む範囲 (Issue #682・#748)。局所の値の束縛は関数を
/// 指さないので、関数の中身の変化はその名前を経て届かない。ただし識別子のパターンは、同じ名前の定数・unit の
/// 構造体・unit のバリアントに解決すると束縛にならない。そのため、名前を名指せる関数の追加・削除・可視性の変更は、
/// パターンの意味を変え得る (glob の定数や prelude の `None` を隠す・現す)。ほかの種類の変化 (定数・型・取り込み・
/// 印) は、パターンの定数としても届き得る。
#[derive(Clone, PartialEq, Eq)]
enum Functions {
    /// 型や module の名前も変え得る。
    No,
    /// 値の名前空間にだけ項目を作るが、パターンの定数には影響し得る。
    Value,
    /// 既にある関数の中身 (本体・シグネチャ) と、関連関数だけの変化。どの module の名前の解決も変えない。
    Contents,
    /// 非公開の関数の追加・削除を含む変化。関数を置いた module (この集合) と子孫の外では、名前の解決を変えない。
    Hidden(BTreeSet<Vec<String>>),
}

impl Functions {
    /// 2 つの元からの変化を合わせる (どちらの元についても言える範囲だけを残す)。
    fn merge(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Value, _) | (_, Self::Value) => Self::Value,
            (Self::Contents, Self::Contents) => Self::Contents,
            (Self::Contents, Self::Hidden(modules)) | (Self::Hidden(modules), Self::Contents) => {
                Self::Hidden(modules.clone())
            }
            (Self::Hidden(left), Self::Hidden(right)) => {
                Self::Hidden(left.union(right).cloned().collect())
            }
        }
    }

    /// module `module` (crate root からの経路。分からなければ None) の宣言で、局所の値の束縛を経ずに済むか。
    fn bypasses(&self, module: Option<&[String]>) -> bool {
        match self {
            Self::No | Self::Value => false,
            Self::Contents => true,
            Self::Hidden(modules) => module
                .is_some_and(|module| modules.iter().all(|hidden| !module.starts_with(hidden))),
        }
    }
}

/// 関数の宣言の置き場と形 (Issue #682)。変化が局所の値の束縛を経ずに済む範囲 ([`Functions`]) を決める。
#[derive(Clone)]
struct FunctionPlace {
    /// 置いた module (crate root からの経路。決まらなければ None)。
    module: Option<Vec<String>>,
    /// impl・trait の中の関連関数か (識別子のパターンの名前の解決に現れない)。
    associated: bool,
    /// 可視性の修飾 (空白を除いた綴り。無ければ None)。
    visibility: Option<String>,
    /// 関数か、囲む impl・trait・module に展開の見えない属性が付く (展開が項目を作り得る)。
    opaque: bool,
}

struct Scope {
    /// 同じファイル直下の構造体に対する無条件の inherent impl。
    inherent_struct: Option<String>,
    depth: usize,
    name: String,
    key: blake3::Hash,
    /// impl・trait の見出し (本体を除く) の識別子。囲む関数の依存に入れる (Issue #381)。位置で見分けた名前
    /// ([`Positions::collect`]。Issue #696)。
    header: BTreeSet<String>,
    /// impl・trait の見出しの、前の部分を後から解く修飾パス (Issue #696)。
    header_qualified: BTreeSet<Qualified>,
    /// impl・trait の見出しにスコープの trait で解決が変わり得る出現があるか、展開の見えない属性が付く (中の項目は
    /// メソッドの解決の印を参照する。Issue #697)。
    header_methods: bool,
    /// impl・trait の generics の引数の名前 (中の項目の `T::name` を関連項目の名前にする。Issue #696)。module は空。
    generics: BTreeSet<String>,
    /// impl・trait の見出し (本体を除く) の指紋。中のメソッドの型が本体に依存しない候補 ([`Stable`]) の指紋に
    /// 入れる (Issue #692)。module は None。
    fingerprint: Option<blake3::Hash>,
    /// 展開の見えない属性が付く (中の項目を書き換え得る。Issue #682)。
    opaque: bool,
    /// 中の宣言を置く module の範囲の鍵 (ファイルを置いた module ごと。impl・trait は囲む module のもの。版の
    /// lib crate の木をたどれなければ None。Issue #381)。
    modules: Option<Vec<blake3::Hash>>,
}

#[derive(Clone)]
struct PublicFunction {
    name: String,
    kind: String,
    signature: String,
    context: RustDeclarationContext,
    body: blake3::Hash,
    references: BTreeSet<String>,
    /// 前の部分を後から解く修飾パス。解いた名前を [`Self::references`] に入れる ([`resolve_qualified`]。
    /// Issue #696)。
    qualified: BTreeSet<Qualified>,
}

#[derive(Clone)]
struct Declaration {
    fingerprint: blake3::Hash,
    /// 同じ module 内の直接呼び出し先を特定できる自由関数について、可視性以外の宣言を比較する。
    local_implementation: Option<blake3::Hash>,
    name: String,
    /// impl・trait の中の項目 (関連項目) の、メソッドの呼び出しや型の後ろの名前としての形 ([`member_name`])。
    /// 変化を名前とこの形の両方で伝える (Issue #696)。関連項目でなければ None。
    member: Option<String>,
    bound_names: BTreeSet<String>,
    /// 宣言が依存する名前。型が本体に依存しない関数の候補 ([`Self::stable`]) は、宣言 (本体を除く) の分だけを
    /// 持ち、本体の分は [`Self::body_references`] に分ける (Issue #682)。
    references: BTreeSet<String>,
    /// [`Self::references`] の分の、前の部分を後から解く修飾パス (Issue #696)。
    qualified: BTreeSet<Qualified>,
    /// 型が本体に依存しない関数の候補の、本体だけが参照する名前 (Issue #682)。候補として扱えない版の組では
    /// [`Self::references`] とともに依存に入れる。
    body_references: BTreeSet<String>,
    /// [`Self::body_references`] の分の、前の部分を後から解く修飾パス (Issue #696)。
    body_qualified: BTreeSet<Qualified>,
    /// 全ての出現が局所の値の束縛に解決する名前 ([`local_names`]。Issue #682)。囲む impl・trait の見出し
    /// (const generics の式など) に現れる名前は除く。見出しの名前の変化は、束縛を経ずに見出しの型を変え得る。
    local_names: BTreeSet<String>,
    /// 修飾する側の経路か module の宣言名にだけ現れる名前 (Issue #748)。
    path_only: BTreeSet<String>,
    /// 属性の展開で別の項目を作り得ない定数または static。
    plain_value: bool,
    conditions: Vec<AvailabilityAttr>,
    public: Option<PublicFunction>,
    /// 可視性の修飾の無い glob を含む use 宣言の、置いた module の経路 (位置が分かるとき。Issue #381)。
    glob_scope: Option<Vec<String>>,
    /// use 宣言の束縛の経路 ([`ImportBindings::routes`])。全ての束縛の経路が分かる use 宣言だけが持つ
    /// (Issue #683)。
    routes: Option<BTreeMap<String, BTreeSet<String>>>,
    /// `mod` の宣言か (範囲の glob で意味の変わる項目には数えない。Issue #381)。
    module: bool,
    /// 関数の宣言の置き場と形 (関数でなければ None。変化を関数だけからの変化として伝える。Issue #682)。
    function: Option<FunctionPlace>,
    /// 型が本体に依存しない関数の候補 ([`stable_function`])。旧新の版の条件は [`Dependents::stable`] で
    /// 確かめる (Issue #682)。
    stable: Option<Stable>,
    /// use 宣言の束縛 (use 宣言でなければ None。Issue #697)。
    imports: Option<Imports>,
    /// 定義した module とその子孫だけが名指せる型・値。旧新の配置や展開が不明なら解除する。
    private_item: bool,
    /// 置いた module のメソッドの解決の印 ([`module_references`])。型に解けた修飾パスの後ろの名前を関連項目の名前に
    /// したとき、同じ参照に足す ([`resolve_qualified`]。Issue #697)。
    method_markers: BTreeSet<String>,
    /// 宣言を置いた module (crate root からの経路。`mod` の宣言は名前を束縛する親の module。1 つに決まるときだけ)。
    /// 範囲の限られた use の束縛の変化 ([`Branch::within`]) が届くかを決める (Issue #697)。
    place: Option<Vec<String>>,
}

impl Declaration {
    /// この宣言から伝わる名前の可視範囲。関連項目や生成項目の印は別の場所にも届き得る。
    fn name_scope(&self, name: &str) -> Option<&[String]> {
        if self.private_item && name == self.name {
            self.place.as_deref()
        } else {
            self.imports
                .as_ref()
                .and_then(Imports::within)
                .filter(|_| !name.starts_with('@'))
        }
    }

    /// 宣言の変化として伝える名前: 宣言の名前、関連項目の名前 ([`Self::member`]。Issue #696)、束縛名と、use 宣言は
    /// 置いた module の取り込みの印 (Issue #697)。
    fn names(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.name)
            .chain(&self.member)
            .chain(&self.bound_names)
            .chain(self.imports.iter().flat_map(|imports| &imports.markers))
    }
}

/// use 宣言の束縛 (Issue #697)。文面の変わった use 宣言は束縛ごとに旧新を比べ ([`import_changes`])、取り込む先の
/// 変わった束縛 (足した・消した・経路の変わった束縛) の名前だけを変化に入れる。変わった束縛が trait を取り込み得るか
/// glob なら、置いた module のメソッドの解決の印も入れる。束縛ごとに比べられない use 宣言 (束縛を展開できない、
/// 展開の見えない属性が付く、置いた module が 1 つに決まらない、置いた module の展開を確かめ切れない) は、今までどおり
/// 置いた module の取り込みの印と全ての束縛名を入れる。
#[derive(Clone)]
struct Imports {
    /// 置いた module の取り込みの印 ([`import_markers`])。
    markers: BTreeSet<String>,
    /// 置いた module のメソッドの解決の変化 ([`module_changes`])。
    methods: BTreeSet<String>,
    /// 置いた module の束縛の変化 ([`module_changes`])。module を取り込む glob に伝える。
    exports: BTreeSet<String>,
    /// 束縛 (glob も)。展開できないか、匿名の取り込みの経路を確かめ切れない use 宣言は None。
    bindings: Option<Vec<ImportBinding>>,
    /// 置いたスコープ (ファイルの中の inline module の経路)。
    scope: Vec<String>,
    /// 置いた module の crate root からの経路 (置いた module が 1 つに決まるときだけ)。
    module: Option<Vec<String>>,
    /// glob を含む (取り込む module の印を参照する)。
    globs: bool,
    /// 展開の見えない属性が付く。
    opaque: bool,
    /// trait を取り込み得る束縛名 (版の crate で解いて決める。[`classify_imports`])。決められなければ None (全て)。
    traits: Option<BTreeSet<String>>,
    /// 旧新のどちらかの版で、置いた module に展開を確かめ切れない構成がある ([`mark_unseen`])。
    unseen: bool,
    /// 束縛名を名指せる module の範囲 ([`binding_scope`]。crate root からの経路)。crate 全体なら None。
    within: Option<Vec<String>>,
}

impl Imports {
    /// 束縛名の変化が届き得る module の範囲 (範囲と子孫。crate 全体なら None)。範囲の外の宣言は束縛を名指せない。
    /// 展開の見えない属性が付く (書き換えた可視性は分からない) か、置いた module の展開を確かめ切れない (展開が
    /// 束縛を再公開し得る) use 宣言は crate 全体にする。
    fn within(&self) -> Option<&[String]> {
        self.within
            .as_deref()
            .filter(|_| !self.opaque && !self.unseen)
    }

    /// 束縛名 `name` が trait を取り込み得るか。
    fn may_be_trait(&self, name: &str) -> bool {
        self.traits
            .as_ref()
            .is_none_or(|traits| traits.contains(name))
    }

    /// 束縛ごとに比べられるか。
    fn comparable(&self) -> bool {
        self.bindings.is_some() && self.module.is_some() && !self.opaque && !self.unseen
    }
}

/// use 宣言の束縛 1 つ (glob も。Issue #697)。
#[derive(Clone)]
struct ImportBinding {
    /// 束縛名・経路の起点 ([`UsePathOrigin`])・経路・可視性と、`self` の取り込み (型の名前空間の名前だけを作る) か。
    /// 旧新で同じ識別の束縛は同じものを取り込む。
    identity: String,
    /// 書かれた束縛名 (匿名の取り込みは `_`、glob は None)。
    name: Option<String>,
    /// 経路の名前 (取り込む module の経路と項目の名前。glob は module の経路) と経路の起点。外の crate から始まる
    /// 経路は、先頭の名前だけを経路にする ([`classify_imports`])。
    route: Vec<String>,
    origin: UsePathOrigin,
    /// 経路の名前の変化で変わる束縛名 (glob は束縛名の印)。
    bound: Vec<String>,
}

/// 型が本体に依存しない関数の候補 (Issue #682)。async でも const でもなく、戻り値に不透明な型を含まない
/// 関数の型は、宣言と囲む impl・trait の見出しだけで決まる (impl・trait の中のメソッドも。Issue #692)。本体に
/// 外へ効き得る構成 (入れ子の impl・module・`macro_rules!`、マクロの呼び出し、展開の見えない属性) が無く、関数と
/// 囲む impl・trait と置いた module に属性マクロが付いていなければ、本体の変更も本体が参照する名前の変化も、
/// ほかの宣言の型や漏れる auto trait を変えない。
#[derive(Clone)]
struct Stable {
    /// 置いた module の、crate root からの経路 (属性マクロと文字列のパスでの取り込みを確かめる)。
    module: Vec<String>,
    /// 本体を除いた宣言 (付いた属性も) と、囲む impl・trait の見出しの指紋。
    header: blake3::Hash,
}

/// 宣言を経ずに外へ効き得る構成 (Issue #381)。trait の impl (対象の型の auto trait と trait の解決)、
/// extern ブロック (中の関数を宣言として持たない)、関数の本体などの中の impl (中の項目を宣言として持たない) は、
/// 参照する名前を構成のトークンから読める。マクロの呼び出し (展開が式の中のブロックにも impl や項目を作り得る)
/// と組み込みでない属性 (属性マクロ・derive が付いた型以外にも項目を作り得る) は、展開が見えない。
/// 参照する名前と置いた位置の印のどれかが範囲の glob の変化に入れば、その変化が届き得る。展開の見えない構成は、
/// 範囲の glob で意味の変わる宣言があれば、名前を書いていなくても展開がそれを名指し得るので届き得る。
#[derive(Clone)]
struct Transmitter {
    references: BTreeSet<String>,
    /// 有る条件 (属性は付いた項目の条件)。
    conditions: Vec<AvailabilityAttr>,
    /// 展開が見えないか。
    opaque: bool,
}

/// auto trait ([`AUTO_TRAITS`]) の impl (否定の impl も。Issue #687)。対象の型の auto trait を決め、その型を
/// 隠れた型に含む不透明な戻り値から外へ漏れる。impl は宣言でないので名前の変化にならず、旧新の片方にだけある
/// impl を、対象の型の名前の変化として伝える ([`auto_impl_changes`])。
#[derive(Clone)]
struct AutoImpl {
    /// 対象の型の名前 (見出しの型の最後の名前。generics を除く)。書いた名前のまま伝える (型別名や use の `as` の
    /// 別名で書いた対象から、元の型の名前はたどらない。元の型の変化は今までどおり別名へ伝わる)。
    target: String,
    /// impl (付いた属性も) の指紋。
    fingerprint: blake3::Hash,
    /// 有る条件。
    conditions: Vec<AvailabilityAttr>,
}

/// 対象の型の auto trait を決める trait の名前 (書いたパスの最後の名前で見分ける。別名は見分けない。Issue #687)。
/// 同じ名前の自作の trait の impl も数える (保守的に変化を多く出すだけ)。
const AUTO_TRAITS: [&str; 5] = ["Send", "Sync", "Unpin", "UnwindSafe", "RefUnwindSafe"];

#[derive(Clone, Default)]
struct Snapshot {
    field_iterators: field_iterators::Candidates,
    declarations: BTreeMap<Key, Vec<Declaration>>,
    /// 同名の関連項目のうち、ローカルな構造体の inherent 項目に限れないもの。
    other_members: BTreeSet<String>,
    /// lib crate に置いたファイル (か置き場の分からないファイル) の、宣言を経ずに外へ効き得る構成 (Issue #381)。
    /// どの module にも使われていないファイルの構成は、`include!` で取り込まれてもその呼び出しが展開の見えない
    /// 構成として数えるので持たない。
    transmitters: Vec<Transmitter>,
    /// auto trait の impl (Issue #687)。lib crate の木に無いファイルのものは、lib 側から取り込み得るときだけ
    /// 足す ([`Self::absorb`])。
    auto_impls: Vec<AutoImpl>,
    /// 宣言の `mod` か中身に組み込みでない属性の付いた module の経路。属性マクロが配下ごと書き換え得る
    /// (Issue #381)。
    attributed: BTreeSet<Vec<String>>,
    /// 中身を全て読んだか、テストの module として比べないファイル (Issue #381)。lib crate のファイルを全て
    /// 読めたかを確かめる。
    added: BTreeSet<String>,
    /// 旧新で中身も置き場も同じで、1 度だけ宣言を集めたファイル ([`Self::share`]。Issue #863)。
    unchanged: HashSet<String>,
    /// マクロの呼び出しと属性の文字列のパスで読み得るファイル (小文字にそろえたパス。Issue #381)。中の glob は、
    /// 展開した先の module の束縛も変え得るので範囲に絞れない。
    included: BTreeSet<String>,
    /// どの範囲の glob も確かめ切れない構成がある (Issue #381): 取り込むファイルを決められない構成 (`include!`、
    /// 解けない文字列のパス。どのファイルも取り込み得る) か、付く項目の無い外側の属性 (展開を確かめられない)。
    unconfined: bool,
    /// 範囲の印を子の module に伝える辺。所有元を確定できない関数の名前から局所の鍵にも伝える。
    scope_children: BTreeMap<String, BTreeSet<String>>,
    /// module の置き場を確かめきれなかったとき、名前だけの依存に戻す自由関数。
    local_functions: BTreeMap<(String, Vec<String>), BTreeMap<String, String>>,
    clap_help: BTreeMap<Key, (Vec<String>, blake3::Hash)>,
    /// lib crate に、`impl Trait` を値に持つ型別名・関連型 (TAIT・ATPIT) を書いている (Issue #682)。隠れた型を
    /// 決める関数は今の rustc では `#[define_opaque]` が要る (展開の見えない属性で候補から外れる) が、属性の
    /// 要らなかった版の toolchain も考え、書いてあれば型が本体に依存しない関数として扱わない。
    opaque_aliases: bool,
    /// lib 側のファイルの、ほかのファイルを lib に取り込み得る構成 (Issue #684)。lib crate の木に無いファイルを
    /// 比べるかを決める。
    sources: outside_files::Sources,
    /// module (取り込みの印 [`import_markers`]) ごとの、展開の見えない構成 (Issue #697)。展開が module の束縛を名前で
    /// 書かずに使い得るなら、その module の use 宣言の変化を束縛ごとに比べない ([`mark_unseen`])。
    expansions: BTreeMap<String, Expansions>,
}

/// module の、展開の見えない構成 (Issue #697)。
#[derive(Clone, Default)]
struct Expansions {
    /// 展開を確かめられない構成 (item 位置のマクロの呼び出し、std の外のマクロの呼び出し、属性マクロ、std の外の
    /// derive、中身の属性) がある。
    unknown: bool,
    /// 展開が束縛を名前で書かずに使わない std の derive とマクロ ([`known_attribute`]・[`known_macro`]) の名前。
    /// 同じ名前のマクロを crate が持ち込み得るなら、確かめられない構成と同じにする。
    known: BTreeSet<String>,
}

impl Expansions {
    /// 展開の見えない属性 `attributes` を数える。
    fn attributes(&mut self, attributes: &[tree_sitter::Node<'_>], source: &[u8]) {
        for attribute in attributes {
            match known_attribute(*attribute, source) {
                Some(names) => self.known.extend(names),
                None => self.unknown = true,
            }
        }
    }

    /// マクロの呼び出し `node` を数える。
    fn macro_call(&mut self, node: tree_sitter::Node<'_>, source: &[u8]) {
        match known_macro(node, source) {
            Some(names) => self.known.extend(names),
            None => self.unknown = true,
        }
    }

    /// `other` を足す。
    fn merge(&mut self, other: Self) {
        self.unknown |= other.unknown;
        self.known.extend(other.known);
    }
}

/// 版での、ファイルの置き場とテストの module の判定。
struct FilePlacement<'v> {
    /// ファイルを置いた module の全て (crate root からの経路)。版の lib crate の木をたどれなければ None、
    /// どの module にも使われていなければ空 (木に無いファイルは、lib 側から取り込み得るときだけ比べる。
    /// Issue #684)。
    modules: Option<Vec<Vec<String>>>,
    /// テストの module の判定 (Issue #382)。公開の契約はテストでない build のものなので、旧新の両方で
    /// テストの module のスコープにある宣言は、依存の変化の起点にも伝播の中継にも入れない
    /// (`rust_dependencies/dependents.rs` と同じ約束)。テストの module に当たる、ファイルの中の inline module の
    /// 経路を持つ (確かめるのは、ファイル直下と `test` を書いた属性の付く module だけ)。
    tests: Option<BTreeSet<Vec<String>>>,
    index: Option<&'v DependencyIndex>,
}

impl<'v> FilePlacement<'v> {
    /// 版 `version` でのファイル `path` の置き場。`#[path]` もたどった木で引く。`inline` は、ファイルの中で
    /// テストの module かを確かめる inline module の経路。
    fn of(
        tests: &TestScopes<'_, '_>,
        version: &'v CrateVersion<'_>,
        path: &str,
        inline: &[Vec<String>],
    ) -> Self {
        let modules = version.tree_modules(path);
        let index = (|| {
            let [module] = modules.as_deref()? else {
                return None;
            };
            let [placement] = version.placements().files.get(module)?.as_slice() else {
                return None;
            };
            (placement.file == path
                && placement
                    .clauses
                    .iter()
                    .any(|clause| clause.attributes.as_deref() == Some(&[])))
            .then_some(placement.index.as_deref())
            .flatten()
        })();
        let mut placement = Self {
            modules,
            tests: None,
            index,
        };
        placement.tests = Some(
            std::iter::once(&Vec::new())
                .chain(inline)
                .filter(|inline| {
                    placement
                        .scope_module(inline)
                        .is_some_and(|module| tests.contains(&module))
                })
                .cloned()
                .collect(),
        );
        placement
    }

    /// `other` と同じ置き場か (同じ中身のファイルなら、集める宣言も同じ)。
    fn same(&self, other: &Self) -> bool {
        self.modules == other.modules
            && self.tests == other.tests
            && match (self.index, other.index) {
                (Some(index), Some(other)) => std::ptr::eq(index, other),
                (None, None) => true,
                _ => false,
            }
    }

    /// lib crate に置いたファイルか、置き場の分からないファイルか (どの module にも使われていないファイルで
    /// ない)。木に無いファイルは別に読む (Issue #684)。
    fn in_library(&self) -> bool {
        self.modules
            .as_ref()
            .is_none_or(|modules| !modules.is_empty())
    }

    /// 置き場の分からない (版の lib crate を開けない) ファイル。
    fn unknown() -> Self {
        Self {
            modules: None,
            tests: None,
            index: None,
        }
    }

    /// ファイルを置いた module (1 つに決まるとき)。
    fn module(&self) -> Option<&[String]> {
        match self.modules.as_deref() {
            Some([module]) => Some(module),
            _ => None,
        }
    }

    /// ファイルの中の inline module の経路 `inline` のスコープが、テストの module の中か。
    fn excludes(&self, inline: &[String]) -> bool {
        self.tests
            .as_ref()
            .is_some_and(|tests| tests.contains(inline))
    }

    /// ファイルの中の inline module の経路 `inline` のスコープの、crate root からの経路 (置いた module が
    /// 1 つに決まるとき)。
    fn scope_module(&self, inline: &[String]) -> Option<Vec<String>> {
        let mut module = self.module()?.to_vec();
        module.extend_from_slice(inline);
        Some(module)
    }

    /// ファイルを置いた全ての module での、inline module の経路 `inline` のスコープの経路。
    fn placed_scopes<'s>(&'s self, inline: &'s [String]) -> impl Iterator<Item = Vec<String>> + 's {
        self.modules.iter().flatten().map(move |module| {
            let mut scope = module.clone();
            scope.extend_from_slice(inline);
            scope
        })
    }
}

/// 鍵 `key` の module の範囲の印。
fn glob_scope_marker(key: &blake3::Hash) -> String {
    format!("{GLOB_SCOPE}{}", key.to_hex())
}

/// crate root の範囲の鍵。
fn root_scope_key() -> blake3::Hash {
    blake3::hash(b"crate")
}

/// 鍵 `parent` の module の子 `name` の範囲の鍵 (経路を複製せず、親から増分で作る)。
fn child_scope_key(parent: &blake3::Hash, name: &str) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(parent.as_bytes());
    hash.update(&(name.len() as u64).to_le_bytes());
    hash.update(name.as_bytes());
    hash.finalize()
}

/// 宣言の位置の印: 置いた module (ファイルを置いた module ごと) の範囲の印。祖先の範囲の変化は、範囲の印の
/// 子へのつながり ([`Snapshot::scope_children`]) で届く。版の lib crate の木をたどれなければ (`keys` が None)、
/// どの範囲の glob の変化でも起点に入る印。どの module にも使われていなければ印は無い (lib crate に入るのは、
/// `include!` などの取り込みとマクロの中の `mod` だけで、その呼び出しは外へ効き得る構成。木に無いファイルは、lib 側
/// から取り込み得るときだけ比べる。Issue #684)。
fn position_markers(keys: Option<&[blake3::Hash]>) -> BTreeSet<String> {
    match keys {
        Some(keys) => keys.iter().map(glob_scope_marker).collect(),
        None => BTreeSet::from([ANY_GLOB_SCOPE.to_owned()]),
    }
}

/// crate root から module `module` までの範囲の鍵 (範囲の印の子へのつながりは覚えない。[`Snapshot::scope_chain`])。
fn module_key(module: &[String]) -> blake3::Hash {
    module
        .iter()
        .fold(root_scope_key(), |key, name| child_scope_key(&key, name))
}

/// 宣言を置いた module の取り込みの印 (Issue #697)。置いた module ごとの鍵 (`keys`。[`Scope::modules`]) の印にする。
/// 版の lib crate の木をたどれないか、どの module にも使われていなければ、ファイル `path` と inline module の経路
/// `inline` の印にする。impl・trait の中の項目も、囲む module の印を参照する (impl・trait に use 宣言は置けない)。
fn import_markers(
    path: &str,
    inline: &[String],
    keys: Option<&[blake3::Hash]>,
) -> BTreeSet<String> {
    match keys {
        Some(keys) if !keys.is_empty() => keys
            .iter()
            .map(|key| format!("{IMPORTS_SCOPE}{}", key.to_hex()))
            .collect(),
        _ => BTreeSet::from([format!("{IMPORTS_SCOPE}{path}#{}", inline.join("::"))]),
    }
}

/// 宣言を置いた module の、接頭辞 `prefix` の印 (参照する側。Issue #697)。置き場の分からない (`keys` が None か
/// 空の) 宣言は、どの module の変化でも起点に入る印 `any`。
fn module_references(prefix: &str, any: &str, keys: Option<&[blake3::Hash]>) -> BTreeSet<String> {
    match keys {
        Some(keys) if !keys.is_empty() => keys
            .iter()
            .map(|key| format!("{prefix}{}", key.to_hex()))
            .collect(),
        _ => BTreeSet::from([any.to_owned()]),
    }
}

/// use 宣言を置いた module の、接頭辞 `prefix` の変化 (変化に入れる側。Issue #697)。置き場の分からない宣言の参照
/// する印 `any` も入れる。どの module にも使われていない (lib 側から取り込み得るので比べる。Issue #684) ファイルの
/// use 宣言は、取り込んだ先の module が分からないので package 全体の印も入れる。
fn module_changes(prefix: &str, any: &str, keys: Option<&[blake3::Hash]>) -> BTreeSet<String> {
    let mut changes = BTreeSet::from([any.to_owned()]);
    match keys {
        Some([]) => {
            changes.insert(UNKNOWN_IMPORTS.to_owned());
        }
        Some(keys) => changes.extend(keys.iter().map(|key| format!("{prefix}{}", key.to_hex()))),
        None => {}
    }
    changes
}

/// 可視性の修飾 `visibility` (空白を除いた綴り) の use の束縛を名指せる module の範囲 (Issue #697)。`module` は置いた
/// module の crate root からの経路。修飾の無い (`pub(self)` と同じ) 束縛は置いた module と子孫から、`pub(super)` の
/// 束縛は親の module と子孫からだけ名指せる (経路での参照も glob での取り込みも、範囲の外からは可視性の検査で
/// 通らない。マクロの展開の名前は呼び出した位置で解く)。ほかの修飾は crate 全体として None。
fn binding_scope(visibility: &str, module: &[String]) -> Option<Vec<String>> {
    match visibility {
        "" | "pub(self)" | "pub(inself)" => Some(module.to_vec()),
        "pub(super)" | "pub(insuper)" => module.split_last().map(|(_, parent)| parent.to_vec()),
        _ => None,
    }
}

/// 書式の文字列 `text` (`{name}`・`{name:>width$}`・`{:.prec$}`) が暗黙に取り込む名前 (Issue #697)。`format!` などの
/// 引数の文字列が名指す束縛は、識別子として現れない。書式の文字列でない文字列からも拾う (名前が増えるだけ)。
fn format_captures(text: &str) -> BTreeSet<String> {
    let identifier = |word: &str| {
        let mut chars = word.chars();
        chars
            .next()
            .is_some_and(|first| first.is_alphabetic() || first == '_')
            && chars.all(|c| c.is_alphanumeric() || c == '_')
            && word != "_"
    };
    let mut names = BTreeSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if let Some(escaped) = rest.strip_prefix('{') {
            rest = escaped;
            continue;
        }
        let Some(close) = rest.find('}') else {
            break;
        };
        let inner = &rest[..close];
        rest = &rest[close + 1..];
        let (argument, spec) = inner.split_once(':').unwrap_or((inner, ""));
        let argument = argument.trim();
        if identifier(argument) {
            names.insert(
                crate::language::normalize_identifier(crate::language::LangId::Rust, argument)
                    .into_owned(),
            );
        }
        // 幅と精度の引数 (`width$`・`.prec$`)。
        for (index, _) in spec.match_indices('$') {
            let head = &spec[..index];
            let start = head
                .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
                .map_or(0, |position| position + 1);
            let word = &head[start..];
            if identifier(word) {
                names.insert(word.to_owned());
            }
        }
    }
    names
}

/// use の経路の先頭の名前を型の名前空間で解いた候補 `candidates` が、外の crate (extern prelude・`::` の経路・
/// prelude) だけか (Issue #697)。crate の中の項目・module・別名、解けない glob・マクロ・読めないファイルの候補と、
/// 項目を置き換え得る属性の付いた候補があるか、解けなければ偽。
fn outside_crate(candidates: Option<Vec<Candidate>>) -> bool {
    candidates.is_some_and(|candidates| {
        !candidates.is_empty()
            && candidates.iter().all(|candidate| {
                candidate.definition.is_none()
                    && candidate.replaceable.is_empty()
                    && matches!(
                        &candidate.target,
                        Target::Identity(identity)
                            if ["extern:", "global:", "prelude:"]
                                .iter()
                                .any(|prefix| identity.starts_with(prefix))
                    )
            })
    })
}

/// 束縛の候補 `candidates` (型の名前空間) のどれかが trait であり得るか (Issue #697)。項目を置き換え得る属性の無い
/// 構造体・enum・union の定義、属性マクロの付かない module・型別名の束縛は trait でない。置き換え得る属性が derive の
/// 補助の属性 (`#[serde(..)]`) だけと確かめた構造体・enum・union の定義 (`ItemDefinition::derive_helpers`) も、
/// crate root も補助の属性をほかの属性マクロに当て得なければ (`helpers`) trait でない。外の crate・読めない
/// ファイル・解けない glob・マクロ・prelude の候補と、ほかの項目を置き換え得る属性の付いた定義は trait であり得る。
/// ファイルを置く設定 `placements` のどれとも両立しない候補は数えない。置き換え得る属性の無い型の定義の候補が全ての
/// 設定を覆えば、解けない glob・prelude・マクロの候補 ([`hidden_by_definition`]) も数えない (同じ名前空間の同じ名前を
/// 隠すか、足せない。[`PrefixTypes::is_type`] と同じ)。
fn may_be_trait(candidates: Vec<Candidate>, placements: &[Vec<String>], helpers: bool) -> bool {
    let own: &[AvailabilityAttr] = &[];
    let candidates = candidates_in_context(Some(own), placements, candidates);
    let definitions: Vec<Candidate> = candidates
        .iter()
        .filter(|candidate| type_definition(candidate))
        .cloned()
        .collect();
    let covered = !definitions.is_empty() && candidates_cover(Some(own), placements, &definitions);
    candidates.iter().any(|candidate| {
        let proven = match (&candidate.definition, &candidate.target) {
            (Some(definition), _) => {
                (!definition.opaque || (helpers && definition.derive_helpers))
                    && matches!(definition.kind, "struct_item" | "enum_item" | "union_item")
            }
            (None, Target::Module(_)) => candidate.replaceable.is_empty(),
            (None, Target::Identity(identity)) => {
                identity.starts_with("alias:") && candidate.replaceable.is_empty()
            }
        };
        !proven && !(covered && hidden_by_definition(candidate))
    })
}

/// 展開の見えない属性 `attribute` (`attribute_item`) が、std の derive ([`KNOWN_DERIVES`]) を名前だけで並べた
/// `#[derive(..)]` か、`#[derive(Default)]` の variant に付ける `#[default]` なら、その名前 (`derive` も)。ほかは
/// None (Issue #697)。
fn known_attribute(attribute: tree_sitter::Node<'_>, source: &[u8]) -> Option<BTreeSet<String>> {
    let mut cursor = attribute.walk();
    let inner = attribute
        .named_children(&mut cursor)
        .find(|child| child.kind() == "attribute")?;
    let path = inner
        .named_child(0)
        .filter(|path| path.kind() == "identifier")?;
    let name = reference_name(path, source)?;
    let arguments = inner.child_by_field_name("arguments");
    if inner.child_by_field_name("value").is_some() {
        return None;
    }
    match (name.as_str(), arguments) {
        ("default", None) => Some(BTreeSet::from([name])),
        ("derive", Some(arguments)) => {
            let mut names = BTreeSet::from([name]);
            let mut cursor = arguments.walk();
            let mut expected = true;
            for token in arguments.children(&mut cursor) {
                match token.kind() {
                    "(" | ")" => {}
                    "," => expected = true,
                    "identifier" if expected => {
                        let derive = reference_name(token, source)?;
                        if !KNOWN_DERIVES.contains(&derive.as_str()) {
                            return None;
                        }
                        names.insert(derive);
                        expected = false;
                    }
                    _ => return None,
                }
            }
            Some(names)
        }
        _ => None,
    }
}

/// マクロの呼び出し `node` が、std のマクロ ([`KNOWN_MACROS`]) を名前だけで呼び、引数の中でも名前だけの std の
/// マクロだけを呼ぶなら、それらの名前。ほかは None (Issue #697)。
fn known_macro(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<BTreeSet<String>> {
    let name = node
        .child_by_field_name("macro")
        .filter(|name| name.kind() == "identifier")
        .and_then(|name| reference_name(name, source))?;
    if !KNOWN_MACROS.contains(&name.as_str()) {
        return None;
    }
    let mut names = BTreeSet::from([name]);
    let mut cursor = node.walk();
    let mut trees: Vec<tree_sitter::Node<'_>> = node
        .children(&mut cursor)
        .filter(|child| child.kind() == "token_tree")
        .collect();
    while let Some(tree) = trees.pop() {
        let mut cursor = tree.walk();
        let tokens: Vec<_> = tree.children(&mut cursor).collect();
        for (index, token) in tokens.iter().enumerate() {
            match token.kind() {
                "token_tree" => trees.push(*token),
                "!" if index > 0 => {
                    let previous = tokens[index - 1];
                    if previous.kind() != "identifier"
                        || (index > 1 && tokens[index - 2].kind() == "::")
                    {
                        // `!` の前が名前だけでないもの (パスのマクロなど) は決められない。否定の `!` は名前の後に
                        // 来ない。
                        if previous.kind() == "identifier" {
                            return None;
                        }
                        continue;
                    }
                    let nested = reference_name(previous, source)?;
                    if !KNOWN_MACROS.contains(&nested.as_str()) {
                        return None;
                    }
                    names.insert(nested);
                }
                _ => {}
            }
        }
    }
    Some(names)
}

/// スコープの並びのうち、inline module の名前 (ファイルの中の経路)。
fn inline_modules(scopes: &[Scope]) -> Vec<String> {
    scopes
        .iter()
        .filter_map(|scope| scope.name.strip_prefix("mod_item:").map(str::to_owned))
        .collect()
}

fn public_functions(declarations: &[Declaration]) -> Vec<&PublicFunction> {
    declarations
        .iter()
        .filter_map(|item| item.public.as_ref())
        .collect()
}

fn bodies_changed(before: &[&PublicFunction], after: &[&PublicFunction]) -> bool {
    let mut groups: BTreeMap<_, (Vec<_>, Vec<_>)> = BTreeMap::new();
    for function in before {
        groups
            .entry(*function.body.as_bytes())
            .or_default()
            .0
            .push(&function.context);
    }
    for function in after {
        groups
            .entry(*function.body.as_bytes())
            .or_default()
            .1
            .push(&function.context);
    }
    groups.values().any(|(old, new)| {
        super::rust_availability::compare(old, new)
            != super::rust_availability::AvailabilityChange::Same
    })
}

/// use 宣言の束縛 ([`import_bound_names`])。
struct ImportBindings {
    /// 束縛名。glob は範囲の印 (Issue #381) か package 全体の印。
    names: BTreeSet<String>,
    /// 可視性の修飾の無い glob を置いた module の経路 ([`Declaration::glob_scope`])。
    glob_scope: Option<Vec<String>>,
    /// 束縛の経路: 取り込む module と項目の名前 (書いた経路を crate root から並べたもの) から、その名前を通る
    /// 束縛名 (別名も。glob は束縛名の印) へ (Issue #683)。use 宣言の文面が変わらなければ、経路の名前の変化で
    /// 変わるのはその名前を通る束縛だけで、ほかの束縛と置いたスコープの名前の解決は変わらない。展開できない
    /// use 宣言 (解決できない経路など) は None。外の crate から始まる経路の束縛は、版の crate で
    /// 先頭の名前を解いてから先頭の名前だけにする ([`classify_imports`]。Issue #697)。
    routes: Option<BTreeMap<String, BTreeSet<String>>>,
    /// 束縛 ([`Imports::bindings`]。Issue #697)。展開できない use 宣言は None。
    bindings: Option<Vec<ImportBinding>>,
    /// glob を含むか (展開できない use 宣言も、書いた木で見る。Issue #697)。
    globs: bool,
    /// 束縛名を名指せる module の範囲 ([`Imports::within`]。Issue #697)。
    within: Option<Vec<String>>,
}

/// use 宣言 `node` の束縛名と、module の範囲の印にした glob の module と、束縛の経路。glob は、可視性の修飾が
/// 無く置いた module が分かれば、その範囲の印と位置の分からない参照側の印にする (Issue #381)。そうでなければ
/// package 全体の印にする。`keys` は置いた位置の範囲の鍵 ([`Scope::modules`])。
fn import_bound_names(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    path: &str,
    inline: &[String],
    file: &FilePlacement<'_>,
    keys: Option<&[blake3::Hash]>,
) -> ImportBindings {
    let normalize = |name: &str| {
        crate::language::normalize_identifier(crate::language::LangId::Rust, name).into_owned()
    };
    let mut names = BTreeSet::new();
    let mut routes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut edges = Vec::new();
    let mut self_edges = Vec::new();
    let scope = file.scope_module(inline);
    let argument = node.child_by_field_name("argument");
    let expanded = (|| {
        // 置き場の決まらないファイルは、パスの規約の module で展開する。
        let module = match &scope {
            Some(module) => module.clone(),
            None => {
                let (_, mut module) = super::rust_public::source_module_path(path)?;
                module.extend_from_slice(inline);
                module
            }
        };
        let argument = argument.filter(|node| !node.has_error())?;
        expand_rust_use_bindings(argument, source, &module, &mut edges, &mut self_edges)
    })();
    let known = expanded.is_some() && !edges.is_empty();
    if !known {
        names.insert(UNKNOWN_IMPORTS.to_owned());
    }
    // 可視性の修飾 (空白を除いた綴り。束縛の識別に入れる。Issue #697)。
    let visibility: String = {
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .find(|child| child.kind() == "visibility_modifier")
            .map(|visibility| {
                visibility
                    .utf8_text(source)
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect()
            })
            .unwrap_or_default()
    };
    // 可視性の修飾の無い (`pub(self)`・`pub(in self)` と同じ) glob の束縛は、置いた module と子孫からしか
    // 見えない。
    let private = matches!(visibility.as_str(), "" | "pub(self)" | "pub(inself)");
    let globs = argument.is_some_and(|argument| {
        any_node(argument, Children::Named, |node| {
            node.kind() == "use_wildcard"
        })
    });
    let path_text = |segments: &[String]| {
        segments
            .iter()
            .map(|segment| normalize(segment))
            .collect::<Vec<_>>()
            .join("::")
    };
    // 束縛名を名指せる module の範囲 (Issue #697。use 宣言の束縛は全て同じ可視性と module を持つ)。
    let within = scope
        .as_ref()
        .and_then(|module| binding_scope(&visibility, module));
    let mut bindings = Vec::new();
    let mut glob_scope = None;
    for (index, edge) in edges.into_iter().enumerate() {
        // 束縛の識別 (Issue #697)。経路の起点も入れる (`use crate::util::Ext` と 2018 の外の crate の
        // `use util::Ext` は、同じ経路に展開される)。
        let origin = edge.origin();
        let (identity, name) = match &edge {
            RustPubUseEdge::Named {
                exported_name,
                target_module,
                target_item,
                ..
            } => (
                format!(
                    "{}\u{1}{origin:?}\u{1}{}\u{1}{}\u{1}{visibility}\u{1}{}",
                    normalize(exported_name),
                    path_text(target_module),
                    normalize(target_item),
                    self_edges.contains(&index),
                ),
                Some(normalize(exported_name)),
            ),
            RustPubUseEdge::Wildcard { target_module, .. } => (
                format!(
                    "*\u{1}{origin:?}\u{1}{}\u{1}{visibility}",
                    path_text(target_module)
                ),
                None,
            ),
        };
        // 束縛 1 つ (glob は束縛名の印) と、その経路の名前。
        let (bound, route) = match edge {
            RustPubUseEdge::Named {
                exported_name,
                target_module,
                target_item,
                ..
            } => {
                let mut route = target_module;
                route.push(target_item);
                let bound = if exported_name == "_" {
                    module_changes(METHODS_SCOPE, ANY_METHODS_SCOPE, keys)
                        .into_iter()
                        .collect()
                } else {
                    vec![normalize(&exported_name)]
                };
                (bound, route)
            }
            RustPubUseEdge::Wildcard { target_module, .. } => {
                let bound = match scope
                    .as_ref()
                    .filter(|_| private)
                    .zip(keys.and_then(|keys| match keys {
                        [key] => Some(key),
                        _ => None,
                    })) {
                    Some((module, key)) => {
                        glob_scope = Some(module.clone());
                        vec![glob_scope_marker(key), ANY_GLOB_SCOPE.to_owned()]
                    }
                    // glob の候補名を狭く証明できない場合は package の opaque 戻り値に残す。
                    None => vec![UNKNOWN_IMPORTS.to_owned()],
                };
                (bound, target_module)
            }
        };
        let route: Vec<String> = route.iter().map(|segment| normalize(segment)).collect();
        for segment in &route {
            routes
                .entry(segment.clone())
                .or_default()
                .extend(bound.iter().cloned());
        }
        names.extend(bound.iter().cloned());
        bindings.push(ImportBinding {
            identity,
            name,
            route,
            origin,
            bound,
        });
    }
    ImportBindings {
        names,
        glob_scope,
        routes: known.then_some(routes),
        bindings: known.then_some(bindings),
        globs,
        within,
    }
}

fn matching_move(moved: &MovedSymbol, path: &str, function: &PublicFunction) -> bool {
    moved.to == path
        && moved.name == function.name
        && moved.kind == function.kind
        && moved.to_inline_module == super::rust_declarations::inline_module_of(&function.context)
}

fn previous_declarations<'a>(
    old: &'a Snapshot,
    key: &Key,
    function: &PublicFunction,
    moved: &[MovedSymbol],
) -> Option<(&'a str, &'a [Declaration])> {
    if let Some((key, declarations)) = old.declarations.get_key_value(key) {
        return Some((key.0.as_str(), declarations.as_slice()));
    }
    let mut candidates = old.declarations.iter().filter(|(old_key, declarations)| {
        moved.iter().any(|movement| {
            matching_move(movement, &key.0, function)
                && movement.from == old_key.0
                && declarations.iter().any(|declaration| {
                    declaration.public.as_ref().is_some_and(|previous| {
                        previous.name == movement.name
                            && previous.kind == movement.kind
                            && super::rust_declarations::inline_module_of(&previous.context)
                                == movement.from_inline_module
                    })
                })
        })
    });
    let (key, declarations) = candidates.next()?;
    candidates
        .next()
        .is_none()
        .then_some((key.0.as_str(), declarations.as_slice()))
}

fn identifiers(node: tree_sitter::Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let body = matches!(node.kind(), "mod_item" | "trait_item")
        .then(|| node.child_by_field_name("body"))
        .flatten();
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |node, _| {
        if Some(node) == body {
            return ControlFlow::Continue(Walk::Skip);
        }
        names.extend(reference_name(node, source));
        ControlFlow::Continue(Walk::Descend)
    });
    names
}

/// 参照の名前にする識別子 `node` の名前。`_` (名前のない定数・推論させる型・匿名のライフタイム `'_`・`as _`) は
/// 名前で項目を指さないので None (Issue #685)。
fn reference_name(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    if !matches!(
        node.kind(),
        "identifier" | "type_identifier" | "field_identifier"
    ) {
        return None;
    }
    let name = node.utf8_text(source).ok()?;
    let name = crate::language::normalize_identifier(crate::language::LangId::Rust, name);
    (name != "_").then(|| name.into_owned())
}

/// 修飾する側の経路にだけ現れる名前。同じ名前が値や展開の見えない位置にもあれば残さない。
/// module の宣言名も関数や定数を参照しない (`mod x;` が同名の関数の変化を型の変化として中継しない)。
fn path_only_names(node: tree_sitter::Node<'_>, source: &[u8]) -> BTreeSet<String> {
    if node.kind() != "mod_item"
        && memchr::memmem::find(&source[node.byte_range()], b"::").is_none()
    {
        return BTreeSet::new();
    }
    let mut only = BTreeSet::new();
    let mut other = BTreeSet::new();
    let mut marked = HashSet::new();
    let body = matches!(node.kind(), "mod_item" | "trait_item")
        .then(|| node.child_by_field_name("body"))
        .flatten();
    let complete = walk_preorder(node, Children::Named, |child, _| {
        if Some(child) == body {
            return ControlFlow::Continue(Walk::Skip);
        }
        let path = match child.kind() {
            "attribute_item"
            | "inner_attribute_item"
            | "macro_invocation"
            | "macro_definition"
            | "ERROR" => return ControlFlow::Break(()),
            "mod_item" => child.child_by_field_name("name"),
            "scoped_identifier" | "scoped_type_identifier" | "scoped_use_list" => {
                child.child_by_field_name("path")
            }
            "use_wildcard" => child.named_child(0),
            _ => None,
        };
        if let Some(part) = path.and_then(|path| match path.kind() {
            "identifier" | "type_identifier" => Some(path),
            "scoped_identifier" | "scoped_type_identifier" => path.child_by_field_name("name"),
            _ => None,
        }) {
            marked.insert(part.id());
        }
        if matches!(
            child.kind(),
            "identifier" | "type_identifier" | "field_identifier" | "shorthand_field_identifier"
        ) && let Ok(text) = child.utf8_text(source)
        {
            let name = crate::language::normalize_identifier(crate::language::LangId::Rust, text)
                .into_owned();
            if marked.remove(&child.id()) {
                only.insert(name);
            } else {
                other.insert(name);
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    if complete.is_break() {
        return BTreeSet::new();
    }
    only.retain(|name| !other.contains(name));
    only
}

/// 関連項目 (impl・trait の中の項目) だけが指し得る位置の名前 `name` の形 (`.name`。Issue #696)。メソッドの
/// 呼び出しの名前と、型の後ろの名前 (`Self::name`・`<T>::name`・generics の引数の `T::name`・型に解ける
/// `Type::name`) は、同じ名前の自由な項目 (関数・型・定数・module) を指さない。関連項目の変化は名前とこの形の
/// 両方で、自由な項目の変化は名前だけで伝えるので、この形の参照には関連項目の変化だけが届く。識別子は `.` を
/// 含まないので、名前と印 (`@` で始まる) と混ざらない。
fn member_name(name: &str) -> String {
    format!(".{name}")
}

/// 全ファイルを読んでから束縛を確かめる修飾パスの先頭、またはフィールドを経由するメソッドの受け手。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum MemberReceiver {
    Path(Vec<String>),
    TupleVecField,
    IteratorElement(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Qualified {
    /// 出現を囲む inline module の経路 (ファイルの中。`P` を引くスコープ)。
    scope: Vec<String>,
    prefix: MemberReceiver,
    /// `X` (`r#` を外す)。
    name: String,
}

/// 識別子の出現から集めた、宣言が依存する名前 (Issue #696)。
#[derive(Default)]
struct Occurrences {
    /// 名前 (`X`) と、関連項目だけが指し得る位置の名前 ([`member_name`])。
    names: BTreeSet<String>,
    /// 前の部分を後から解く修飾パス。
    qualified: BTreeSet<Qualified>,
    /// スコープの trait で解決が変わり得る出現 (メソッドの呼び出し、型の後ろの名前 (`<T as Trait>::name` を除く)、
    /// マクロの呼び出し、展開の見えない属性) があるか (Issue #697)。
    methods: bool,
}

impl Occurrences {
    /// `other` の名前と修飾パスを足す。
    fn extend(&mut self, other: Self) {
        self.names.extend(other.names);
        self.qualified.extend(other.qualified);
        self.methods |= other.methods;
    }

    /// 囲む impl・trait の見出し (`scopes`) の名前と修飾パスを足す (中の項目は見出しの型と trait に依存する)。
    fn extend_headers(&mut self, scopes: &[Scope]) {
        for scope in scopes {
            self.names.extend(scope.header.iter().cloned());
            self.qualified
                .extend(scope.header_qualified.iter().cloned());
            self.methods |= scope.header_methods;
        }
    }
}

/// 親で決めた、子の識別子の見方 (Issue #696)。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// 名前にする (同じ module の関数の呼び出しと確かめた修飾パスの名前)。
    Bare,
    /// 関連項目の名前にする (メソッドの呼び出しの名前と、型の束縛 `Item = T` の名前)。
    Member,
    /// 参照にしない (修飾パスの連なりとして集め終えたノードと、enum の variant の宣言の名前)。
    Done,
}

/// 修飾パスの前の部分の見方 (Issue #696)。
enum Prefix {
    /// 型 (`Self`・generics の引数・`<T>`・型の引数を付けた型と、型の関連型)。後ろの名前は関連項目か variant。
    Type,
    /// `crate`・`self`・`super` だけの経路 (module)。後ろの名前は module の項目。
    Module(Vec<String>),
    /// 版の crate で後から解く経路。
    Path(Vec<String>),
    /// 決められない (先頭の `::` の外の crate、ブロックの束縛が隠し得る名前、マクロの変数など)。後ろの名前は名前の
    /// まま。
    Unknown,
}

/// 深さとともに戻す、出現の見方の枠 (Issue #696)。
enum Frame {
    /// 位置を見分けない部分木 (属性・マクロの呼び出し・use 宣言など)。
    Raw,
    /// 中の修飾パスの前の部分と generics の引数を隠し得るブロック ([`block_shadows`])。
    Shadowed,
    /// 足した generics の引数の数。
    Generics(usize),
}

/// ブロック `block` の直下に、中の修飾パスの前の部分 (型の名前空間の名前) と generics の引数を隠し得るもの (型・
/// trait・module・use 宣言・extern crate・extern ブロックの宣言と、展開が項目を作り得るもの (文や末尾のマクロ・
/// `macro_rules!`・展開の見えない属性)) があるか (Issue #696)。ブロックの中の束縛は、版の crate の束縛の索引に
/// 無い。
fn block_shadows(block: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let mut cursor = block.walk();
    block.named_children(&mut cursor).any(|child| {
        macro_statement(child)
            || matches!(
                child.kind(),
                "use_declaration"
                    | "extern_crate_declaration"
                    | "mod_item"
                    | "struct_item"
                    | "enum_item"
                    | "union_item"
                    | "type_item"
                    | "trait_item"
                    | "foreign_mod_item"
                    | "macro_definition"
                    | "macro_invocation"
            )
            || (child.kind() == "attribute_item"
                && !super::rust_declarations::transparent_attribute(child, source))
    })
}

/// 識別子の出現の位置を見分ける文脈 (Issue #696)。
struct Positions<'a> {
    fields: Option<&'a receivers::Fields>,
    source: &'a [u8],
    /// 出現を囲む inline module の経路 (ファイルの中。修飾パスの前の部分を引くスコープ)。
    scope: &'a [String],
    /// 出現を囲む module の crate root からの経路 (同じ module の関数の呼び出し
    /// ([`super::rust_dependencies::local_callee`]) を確かめる。決まらなければ None)。
    module: Option<&'a [String]>,
    /// 囲む項目 (impl・trait・関数) の generics の引数の名前。
    generics: &'a BTreeSet<String>,
}

impl Positions<'_> {
    /// ノード `node` の中 (`skip` の部分木を除く) の識別子の出現を、位置で見分けて `found` に集める (Issue #696)。
    /// フィールドの位置 (フィールドの参照・宣言、構造体の式とパターンのフィールドの名前)、enum の variant の宣言の
    /// 名前、ライフタイムとラベルは参照にしない。メソッドの呼び出しの名前と型の束縛 (`Item = T`) の名前は関連項目の
    /// 名前 ([`member_name`]) にする。修飾パス `P::X` の `X` は、`P` が型 ([`Prefix::Type`]) なら関連項目の名前、
    /// `crate`・`self`・`super` だけなら名前、ほかは `P` を後から解く ([`Qualified`])。同じ module の関数の呼び出しと
    /// 確かめた修飾パス (`crate::m::f()`) は名前にする (同じ module の束縛に置き換える。[`bind_local_calls`])。
    /// 項目・use 宣言・文のマクロを持つブロック ([`block_shadows`]) の中は、`P` と generics の引数を構文で決めない
    /// (`Self` は隠れない)。型の引数の並びの `Item: Send` (関連型の境界) は型の引数と見分けられないので名前にする。
    /// 属性・マクロの呼び出し・use 宣言・可視性の修飾の中は見分けず、全ての識別子を名前にする (use 宣言の束縛の
    /// 経路 ([`ImportBindings::routes`]) は書いた名前で引く)。
    fn collect(
        &self,
        node: tree_sitter::Node<'_>,
        skip: Option<tree_sitter::Node<'_>>,
        found: &mut Occurrences,
    ) {
        let source = self.source;
        let mut marks: HashMap<usize, Mark> = HashMap::new();
        let mut frames: Vec<(usize, Frame)> = Vec::new();
        let (mut raw, mut shadowed) = (0usize, 0usize);
        let mut generics: Vec<String> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(node, Children::Named, |node, depth| {
            while let Some((level, frame)) = frames.last()
                && *level >= depth
            {
                match frame {
                    Frame::Raw => raw -= 1,
                    Frame::Shadowed => shadowed -= 1,
                    Frame::Generics(count) => generics.truncate(generics.len() - count),
                }
                frames.pop();
            }
            if Some(node) == skip {
                return ControlFlow::Continue(Walk::Skip);
            }
            if raw > 0 {
                found.names.extend(reference_name(node, source));
                return ControlFlow::Continue(Walk::Descend);
            }
            let kind = node.kind();
            // generics の引数は、引数の並び (境界) から項目の中まで効く。
            if matches!(
                kind,
                "function_item"
                    | "function_signature_item"
                    | "impl_item"
                    | "trait_item"
                    | "struct_item"
                    | "enum_item"
                    | "union_item"
                    | "type_item"
                    | "associated_type"
            ) {
                let parameters = super::rust_dependencies::generic_parameter_names(node, source);
                if !parameters.is_empty() {
                    frames.push((depth, Frame::Generics(parameters.len())));
                    generics.extend(parameters);
                }
            }
            match kind {
                "attribute_item"
                | "inner_attribute_item"
                | "macro_invocation"
                | "use_declaration"
                | "extern_crate_declaration"
                | "macro_definition"
                | "visibility_modifier" => {
                    // マクロの展開と展開の見えない属性は、スコープの trait でメソッドを解決し得る (`write!` の
                    // `write_fmt` など)。書式の文字列の名前 (`{name}`) は識別子として現れないので、文字列から拾う
                    // (Issue #697)。
                    if kind == "macro_invocation" {
                        found.methods = true;
                        let _: ControlFlow<()> =
                            walk_preorder(node, Children::Named, |inner, _| {
                                if matches!(inner.kind(), "string_literal" | "raw_string_literal") {
                                    let text = string_value(inner, source).unwrap_or_else(|| {
                                        inner.utf8_text(source).unwrap_or_default().to_owned()
                                    });
                                    found.names.extend(format_captures(&text));
                                    return ControlFlow::Continue(Walk::Skip);
                                }
                                ControlFlow::Continue(Walk::Descend)
                            });
                    } else if matches!(kind, "attribute_item" | "inner_attribute_item")
                        && !super::rust_declarations::transparent_attribute(node, source)
                    {
                        found.methods = true;
                    }
                    raw += 1;
                    frames.push((depth, Frame::Raw));
                }
                "lifetime" | "label" => return ControlFlow::Continue(Walk::Skip),
                "block" if block_shadows(node, source) => {
                    shadowed += 1;
                    frames.push((depth, Frame::Shadowed));
                }
                "call_expression" => {
                    // メソッドの呼び出し (`x.m()`・`x.m::<T>()`) の名前は関連項目の名前にする。
                    if shadowed == 0
                        && let Some((field, element, name)) = self
                            .fields
                            .and_then(|fields| receivers::closure_method(node, source, fields))
                    {
                        found.qualified.insert(Qualified {
                            scope: self.scope.to_vec(),
                            prefix: MemberReceiver::IteratorElement(element.to_owned()),
                            name,
                        });
                        marks.insert(field, Mark::Done);
                    }
                    let function = node.child_by_field_name("function");
                    let method = function.and_then(|function| match function.kind() {
                        "field_expression" => Some(function),
                        "generic_function" => function
                            .child_by_field_name("function")
                            .filter(|inner| inner.kind() == "field_expression"),
                        _ => None,
                    });
                    if let Some(method) = method
                        && let Some(field) = method.child_by_field_name("field")
                    {
                        if self.fields.is_some_and(|fields| {
                            receivers::on_vec_field(method, source, &fields.tuple)
                        }) && let Some(name) = reference_name(field, source)
                        {
                            found.qualified.insert(Qualified {
                                scope: self.scope.to_vec(),
                                prefix: MemberReceiver::TupleVecField,
                                name,
                            });
                            marks.insert(field.id(), Mark::Done);
                        } else {
                            marks.entry(field.id()).or_insert(Mark::Member);
                        }
                        // メソッドはスコープの trait からも解決する (Issue #697)。
                        found.methods = true;
                    }
                    if let Some(callee) = self.module.and_then(|module| {
                        super::rust_dependencies::local_callee(node, source, module)
                    }) {
                        marks.entry(callee.id()).or_insert(Mark::Bare);
                    }
                }
                "type_binding" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        marks.insert(name.id(), Mark::Member);
                    }
                }
                "enum_variant" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        marks.insert(name.id(), Mark::Done);
                    }
                }
                "scoped_identifier" | "scoped_type_identifier"
                    if marks.get(&node.id()) != Some(&Mark::Done) =>
                {
                    let generic = |name: &str| {
                        self.generics.contains(name) || generics.iter().any(|known| known == name)
                    };
                    self.qualified_path(node, &generic, shadowed > 0, &mut marks, found);
                }
                // フィールドの位置の名前は参照にしない (メソッドの呼び出しの名前を除く)。
                "field_identifier" => {
                    if marks.remove(&node.id()) == Some(Mark::Member)
                        && let Some(name) = reference_name(node, source)
                    {
                        found.names.insert(member_name(&name));
                    }
                    return ControlFlow::Continue(Walk::Skip);
                }
                "identifier" | "type_identifier" => {
                    match marks.remove(&node.id()) {
                        Some(Mark::Done) => {}
                        Some(Mark::Member) => found
                            .names
                            .extend(reference_name(node, source).map(|name| member_name(&name))),
                        Some(Mark::Bare) | None => {
                            found.names.extend(reference_name(node, source));
                        }
                    }
                    return ControlFlow::Continue(Walk::Skip);
                }
                _ => {}
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// 修飾パスの連なり (外側の `scoped_identifier`・`scoped_type_identifier` の `node` から先頭まで) の、各区切りの
    /// 後ろの名前を集め、集めたノードを `marks` に済みとして覚える (Issue #696)。`generic` は generics の引数の名前か、
    /// `shadowed` はブロックの束縛が前の部分を隠し得るか。`marks` の [`Mark::Bare`] の名前 (同じ module の関数の
    /// 呼び出し) は名前にする。
    fn qualified_path(
        &self,
        node: tree_sitter::Node<'_>,
        generic: &dyn Fn(&str) -> bool,
        shadowed: bool,
        marks: &mut HashMap<usize, Mark>,
        found: &mut Occurrences,
    ) {
        // 深い経路 (`m::m::…::X`) でもスタックを溢れさせないよう、繰り返しでたどる。
        let mut chain = vec![node];
        while let Some(path) = chain[chain.len() - 1].child_by_field_name("path")
            && matches!(path.kind(), "scoped_identifier" | "scoped_type_identifier")
        {
            chain.push(path);
        }
        let head = chain[chain.len() - 1].child_by_field_name("path");
        let mut prefix = match head {
            Some(head) if matches!(head.kind(), "crate" | "self" | "super") => {
                Prefix::Module(vec![head.kind().to_owned()])
            }
            Some(head) if matches!(head.kind(), "identifier" | "type_identifier") => {
                match reference_name(head, self.source) {
                    // `Self` はブロックの束縛にも隠れない。
                    Some(name) if name == "Self" => Prefix::Type,
                    Some(_) if shadowed => Prefix::Unknown,
                    Some(name) if generic(&name) => Prefix::Type,
                    Some(name) => Prefix::Path(vec![name]),
                    None => Prefix::Unknown,
                }
            }
            Some(head) if matches!(head.kind(), "bracketed_type" | "generic_type") => Prefix::Type,
            // 先頭の `::` (外の crate の名前) とマクロの変数など。
            _ => Prefix::Unknown,
        };
        // `<T as Trait>::name` の `name` は書いた trait の関連項目で、スコープの trait では解決しない (Issue #697)。
        let mut named_trait = head.is_some_and(|head| {
            head.kind() == "bracketed_type"
                && head
                    .named_child(0)
                    .is_some_and(|inner| inner.kind() == "qualified_type")
        });
        // 先頭の `::` の後ろの名前は crate の名前で、その後ろの名前は crate の root の項目 (どちらもスコープの trait では
        // 解決しない。Issue #697)。
        let mut crate_items = if head.is_none() { 2usize } else { 0 };
        for scoped in chain.iter().rev() {
            let after_trait = std::mem::take(&mut named_trait);
            let crate_item = crate_items > 0;
            crate_items = crate_items.saturating_sub(1);
            marks.insert(scoped.id(), Mark::Done);
            let Some(name_node) = scoped.child_by_field_name("name") else {
                prefix = Prefix::Unknown;
                continue;
            };
            if name_node.kind() == "super" {
                prefix = match prefix {
                    Prefix::Module(mut segments) => {
                        segments.push("super".to_owned());
                        Prefix::Module(segments)
                    }
                    _ => Prefix::Unknown,
                };
                continue;
            }
            let Some(name) = matches!(name_node.kind(), "identifier" | "type_identifier")
                .then(|| reference_name(name_node, self.source))
                .flatten()
            else {
                prefix = Prefix::Unknown;
                continue;
            };
            let proved = marks.insert(name_node.id(), Mark::Done) == Some(Mark::Bare);
            match &prefix {
                Prefix::Type if !proved => {
                    found.names.insert(member_name(&name));
                    // 型の後ろの名前は、スコープの trait の関連項目にも解決する (Issue #697)。
                    found.methods |= !after_trait;
                }
                Prefix::Path(segments) if !proved => {
                    found.qualified.insert(Qualified {
                        scope: self.scope.to_vec(),
                        prefix: MemberReceiver::Path(segments.clone()),
                        name: name.clone(),
                    });
                }
                Prefix::Unknown if !proved => {
                    found.names.insert(name.clone());
                    // 決められない前の部分は型かもしれず、後ろの名前はスコープの trait の関連項目にも解決し得る
                    // (Issue #697)。
                    found.methods |= !after_trait && !crate_item;
                }
                _ => {
                    found.names.insert(name.clone());
                }
            }
            prefix = match prefix {
                Prefix::Module(mut segments) | Prefix::Path(mut segments) => {
                    segments.push(name);
                    Prefix::Path(segments)
                }
                other => other,
            };
        }
    }
}

/// 関数の中で、名前の出現がすべて直接呼び出しの関数位置なら同じ module の束縛で置き換えられる。
/// 引数・局所宣言・ほかの修飾パスにも同名があれば残す。名前を展開する use、マクロ、属性も保留する。
fn retain_direct_calls(
    function: tree_sitter::Node<'_>,
    source: &[u8],
    module: &[String],
    candidates: &mut BTreeMap<String, String>,
) {
    if candidates.is_empty() {
        return;
    }
    let definition = function.child_by_field_name("name");
    let mut callee = None;
    let _: ControlFlow<()> = walk_preorder(function, Children::Named, |node, _| {
        match node.kind() {
            "use_declaration"
            | "macro_invocation"
            | "macro_definition"
            | "attribute_item"
            | "inner_attribute_item"
            | "extern_crate_declaration" => candidates.clear(),
            "call_expression" => {
                callee = super::rust_dependencies::local_callee(node, source, module)
            }
            "identifier"
            | "type_identifier"
            | "field_identifier"
            | "shorthand_field_identifier"
                if Some(node) != callee && Some(node) != definition =>
            {
                if let Ok(text) = node.utf8_text(source) {
                    let name =
                        crate::language::normalize_identifier(crate::language::LangId::Rust, text);
                    candidates.remove(name.as_ref());
                } else {
                    candidates.clear();
                }
            }
            _ => {}
        }
        if candidates.is_empty() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(Walk::Descend)
        }
    });
}

fn bind_local_calls(references: &mut BTreeSet<String>, local: &BTreeMap<String, String>) {
    for (name, key) in local {
        if references.remove(name) {
            references.insert(key.clone());
        }
    }
}

/// 関数のシグネチャの型の識別子 (引数の型・型引数・戻り値の型・where 節。Issue #381)。async の future と
/// 不透明な戻り値は引数を取り込むので、本体に書かれていない引数の型の auto trait にも依存する。引数の
/// 名前 (パターン) と関数自身の名前は入れない。出現の位置で見分ける ([`Positions::collect`]。`positions` の
/// generics は関数の generics の引数を含む。Issue #696)。
fn signature_identifiers(
    function: tree_sitter::Node<'_>,
    positions: &Positions<'_>,
) -> Occurrences {
    let skipped = [
        function.child_by_field_name("name"),
        function.child_by_field_name("body"),
    ];
    let mut found = Occurrences::default();
    let mut cursor = function.walk();
    for child in function.named_children(&mut cursor) {
        if skipped.contains(&Some(child))
            || matches!(child.kind(), "visibility_modifier" | "function_modifiers")
        {
            continue;
        }
        if child.kind() == "parameters" {
            let mut parameters = child.walk();
            for parameter in child.named_children(&mut parameters) {
                if let Some(ty) = parameter.child_by_field_name("type") {
                    positions.collect(ty, None, &mut found);
                }
            }
            continue;
        }
        positions.collect(child, None, &mut found);
    }
    found
}

/// impl・trait `node` の見出し (本体と可視性の修飾を除く) の出現を、位置で見分けて集める (Issue #381・#696)。
/// `positions` の generics は見出しの generics の引数を含む。
fn header_occurrences(node: tree_sitter::Node<'_>, positions: &Positions<'_>) -> Occurrences {
    let body = node.child_by_field_name("body");
    let mut found = Occurrences::default();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if Some(child) != body && child.kind() != "visibility_modifier" {
            positions.collect(child, None, &mut found);
        }
    }
    found
}

/// impl・trait の見出し (本体を除く) の識別子 (Issue #381)。メソッドの receiver は impl の対象の型。
fn header_identifiers(node: tree_sitter::Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let body = node.child_by_field_name("body");
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| Some(*child) != body && child.kind() != "visibility_modifier")
        .flat_map(|child| identifiers(child, source))
        .collect()
}

/// ノードの中の全ての識別子 (module・trait の本体も)。
fn all_identifiers(node: tree_sitter::Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |node, _| {
        names.extend(reference_name(node, source));
        ControlFlow::Continue(Walk::Descend)
    });
    names
}

/// 前順の走査 (名前付きのノード) で、ノードの直前に並ぶ外側の属性 (間のコメントを飛ばす。書いた順) を、
/// 兄弟をたどり直さずに渡す (Issue #381)。`prev_named_sibling`・`next_named_sibling` は親を根から探し直すので、
/// 深い入れ子の中でノードごとに呼ぶと二乗になる。
#[derive(Default)]
struct AttributeRun<'n> {
    /// 深さごとの、まだ項目の来ていない外側の属性。
    levels: Vec<Vec<tree_sitter::Node<'n>>>,
}

impl<'n> AttributeRun<'n> {
    /// 深さ `depth` のノード `node` を訪れる。`node` の直前の外側の属性と、項目の来ないまま並びの終わった属性
    /// (終えた部分木の分) を返す。外側の属性とコメントは次の項目の分として覚え、自分の分は空。
    fn visit(
        &mut self,
        node: tree_sitter::Node<'n>,
        depth: usize,
    ) -> (Vec<tree_sitter::Node<'n>>, Vec<tree_sitter::Node<'n>>) {
        let mut trailing = Vec::new();
        while self.levels.len() > depth + 1 {
            trailing.extend(self.levels.pop().into_iter().flatten());
        }
        self.levels.resize_with(depth + 1, Vec::new);
        let preceding = match node.kind() {
            "attribute_item" => {
                self.levels[depth].push(node);
                Vec::new()
            }
            "line_comment" | "block_comment" => Vec::new(),
            _ => std::mem::take(&mut self.levels[depth]),
        };
        (preceding, trailing)
    }

    /// 走査の終わりに、項目の来ないまま残った属性。
    fn finish(self) -> Vec<tree_sitter::Node<'n>> {
        self.levels.into_iter().flatten().collect()
    }
}

/// ノードの、宣言を経ずに外へ効き得る構成としての見方 (Issue #381)。名前は記録するときにだけ集める。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Construct {
    /// 外へ効き得る構成。展開が見えないか、見出しの名前だけを参照するか (ほかは全体の名前。属性は付いた項目の
    /// 名前 ([`attributed_item_identifiers`]) も)。
    Transmitter { opaque: bool, header: bool },
    /// 展開しない属性 (中を見ない)。
    Inert,
    /// ほか。
    Other,
}

/// 中身を持つ項目 (module・trait・impl・関数)。付いた属性の構成は見出しの名前だけを参照する (中身の宣言と
/// 構成は、それぞれ名前と位置を持つ。入れ子の属性ごとに中身を集め直さない)。
fn header_only(item: tree_sitter::Node<'_>) -> bool {
    matches!(
        item.kind(),
        "mod_item" | "trait_item" | "impl_item" | "function_item"
    )
}

/// 属性の付いた項目 `item` のうち、属性の構成が参照する名前 ([`header_only`] の項目は見出しだけ)。
fn attributed_item_identifiers(item: tree_sitter::Node<'_>, source: &[u8]) -> BTreeSet<String> {
    if header_only(item) {
        header_identifiers(item, source)
    } else {
        all_identifiers(item, source)
    }
}

/// マクロの呼び出しだけの文 (`name!(..);`)。有る条件の属性は文の前に付くので、文ごと構成として扱う。
fn macro_statement(node: tree_sitter::Node<'_>) -> bool {
    if node.kind() != "expression_statement" {
        return false;
    }
    let mut cursor = node.walk();
    let mut children = node
        .named_children(&mut cursor)
        .filter(|child| !matches!(child.kind(), "line_comment" | "block_comment"));
    matches!(
        (children.next(), children.next()),
        (Some(child), None) if child.kind() == "macro_invocation"
    )
}

/// マクロの呼び出し `node` (それだけの文 ([`macro_statement`]) なら中の呼び出し)。マクロの呼び出しでなければ None。
fn macro_call(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    if node.kind() == "macro_invocation" {
        return Some(node);
    }
    if !macro_statement(node) {
        return None;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == "macro_invocation")
}

/// ノード `node` の構成。trait の impl は見出しの名前 (中の項目は宣言として持つ)、`nested` (関数の本体などの
/// 中) の impl は中の項目を宣言として持たないので全体の名前、extern ブロックは全体の名前を参照する。マクロの
/// 呼び出し (それだけの文も) と、展開しない属性 ([`super::rust_declarations::transparent_attribute`]) でない
/// 属性は展開が見えない。
fn construct(node: tree_sitter::Node<'_>, source: &[u8], nested: bool) -> Construct {
    if macro_statement(node) {
        return Construct::Transmitter {
            opaque: true,
            header: false,
        };
    }
    match node.kind() {
        "impl_item" if nested => Construct::Transmitter {
            opaque: false,
            header: false,
        },
        "impl_item" if node.child_by_field_name("trait").is_some() => Construct::Transmitter {
            opaque: false,
            header: true,
        },
        "foreign_mod_item" => Construct::Transmitter {
            opaque: false,
            header: false,
        },
        "macro_invocation" => Construct::Transmitter {
            opaque: true,
            header: false,
        },
        "attribute_item" | "inner_attribute_item"
            if super::rust_declarations::transparent_attribute(node, source) =>
        {
            Construct::Inert
        }
        "attribute_item" | "inner_attribute_item" => Construct::Transmitter {
            opaque: true,
            header: false,
        },
        _ => Construct::Other,
    }
}

/// impl `node` が auto trait ([`AUTO_TRAITS`]) の impl なら、対象の型ごとの [`AutoImpl`] (有る条件
/// `conditions`。Issue #687)。対象が名前の型でなければ (rustc は auto trait の impl として受理しない)、型に
/// 書いた名前の全てを対象にする。
fn auto_impls(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    conditions: &[AvailabilityAttr],
) -> Vec<AutoImpl> {
    let auto = node.kind() == "impl_item"
        && node
            .child_by_field_name("trait")
            .and_then(|name| type_name(name, source))
            .is_some_and(|name| AUTO_TRAITS.contains(&name.as_str()));
    let Some(ty) = node.child_by_field_name("type").filter(|_| auto) else {
        return Vec::new();
    };
    let targets = type_name(ty, source)
        .map_or_else(|| identifiers(ty, source), |name| BTreeSet::from([name]));
    let fingerprint = fingerprint(node, source);
    targets
        .into_iter()
        .map(|target| AutoImpl {
            target,
            fingerprint,
            conditions: conditions.to_vec(),
        })
        .collect()
}

/// 名前の型 `node` の名前 (パスと generics を除いた最後の名前。Issue #687)。名前の型でなければ None。
fn type_name(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "type_identifier" => reference_name(node, source),
        "scoped_type_identifier" => type_name(node.child_by_field_name("name")?, source),
        "generic_type" => type_name(node.child_by_field_name("type")?, source),
        _ => None,
    }
}

/// 識別子 `node` が `include` か (`r#include` も)。
fn include_identifier(node: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    node.kind() == "identifier"
        && node.utf8_text(source).is_ok_and(|text| {
            crate::language::normalize_identifier(crate::language::LangId::Rust, text) == "include"
        })
}

/// エスケープ `text` (`\n`・`\x2e`・`\u{2e}` など) の文字。行の継続 (`\` と改行) は空。解けなければ None。
fn unescape(text: &str) -> Option<String> {
    let rest = text.strip_prefix('\\')?;
    let mut chars = rest.chars();
    let head = chars.next()?;
    let tail = chars.as_str();
    let decoded = match head {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '0' => '\0',
        '\\' | '\'' | '"' => head,
        '\n' | '\r' => return Some(String::new()),
        'x' => char::from(u8::from_str_radix(tail, 16).ok()?),
        'u' => {
            let digits = tail
                .strip_prefix('{')
                .and_then(|digits| digits.strip_suffix('}'))
                .unwrap_or(tail)
                .replace('_', "");
            char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?
        }
        _ => return None,
    };
    Some(decoded.to_string())
}

/// 文字列リテラル `node` (`string_literal`・`raw_string_literal`) の値 (エスケープを解く。行の継続の後の空白を
/// 飛ばす)。解けなければ None。
fn string_value(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    let mut value = String::new();
    let mut continued = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let text = child.utf8_text(source).ok()?;
        match child.kind() {
            "string_content" if continued => value.push_str(text.trim_start()),
            "string_content" => value.push_str(text),
            "escape_sequence" => {
                let decoded = unescape(text)?;
                continued = decoded.is_empty();
                value.push_str(&decoded);
                continue;
            }
            _ => return None,
        }
        continued = false;
    }
    Some(value)
}

/// ファイル `path` の中のノード `node` (マクロの呼び出し・属性・`macro_rules!` の定義・use 宣言) が取り込み得る
/// Rust のファイルを `included` に足す (Issue #381)。値 (エスケープを解いた文字列リテラル 1 つ) が `.rs` で終わる
/// (大文字小文字を問わない) 文字列は、そのファイルのディレクトリからの相対パスとし、小文字にそろえて覚える
/// (展開がそのファイルを読み得る。大文字小文字を区別しないファイルシステムでは別の綴りでも同じファイル)。
/// 取り込むファイルを決められなければ false を返す: `include` の名前 (`include!` の呼び出し、別名・展開・取り込みの
/// 中の名前。`r#include` も) がある、値を解けない文字列か、解けない `.rs` のパス (絶対パスなど) がある。
/// `include!` の取り込み先は文字列でも確かめ切れない (生成物 (`OUT_DIR`) が追跡中のファイルを取り込む、
/// シンボリックリンクや大文字小文字の違う綴りで同じファイルを指す)。
fn record_includes(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    path: &str,
    included: &mut BTreeSet<String>,
) -> bool {
    use super::rust_dependencies::crates::{join_path, parent_dir};
    let mut known = true;
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |inner, _| {
        if matches!(inner.kind(), "string_literal" | "raw_string_literal") {
            match string_value(inner, source) {
                Some(value) if value.to_ascii_lowercase().ends_with(".rs") => {
                    match join_path(parent_dir(path), &value) {
                        Some(target) => {
                            included.insert(target.to_lowercase());
                        }
                        None => known = false,
                    }
                }
                Some(_) => {}
                None => known = false,
            }
            return ControlFlow::Continue(Walk::Skip);
        }
        if include_identifier(inner, source) {
            known = false;
        }
        ControlFlow::Continue(Walk::Descend)
    });
    known
}

/// 宣言の中 (関数の本体など) の構成 (Issue #381)。
#[derive(Default)]
struct Nested {
    /// 外へ効き得る構成 (参照する名前と、展開が見えないか)。
    transmitters: Vec<(BTreeSet<String>, bool)>,
    /// auto trait の impl (有る条件は、impl 自身に付いた属性の分だけ。Issue #687)。
    auto_impls: Vec<AutoImpl>,
    /// 文字列のパスで取り込み得るファイル。
    included: BTreeSet<String>,
    /// 取り込むファイルを決められない構成がある。
    unconfined: bool,
    /// 展開の見えない構成 (Issue #697)。
    expansions: Expansions,
}

impl Nested {
    /// 1 つの項目 `item` (付く項目が無ければ None) に付く外側の属性 `attributes` のうち、展開の見えないものの
    /// 取り込み得るファイルを確かめ、`named` なら 1 つの構成として参照する名前とともに覚える (項目の名前を属性ごとに
    /// 集め直さない)。展開の見えない属性があったかを返す。
    fn attributes(
        &mut self,
        attributes: &[tree_sitter::Node<'_>],
        item: Option<tree_sitter::Node<'_>>,
        source: &[u8],
        path: &str,
        named: bool,
    ) -> bool {
        let opaque = opaque_attributes(attributes, source);
        if opaque.is_empty() {
            return false;
        }
        // 付く項目の無い属性は、展開を確かめられない。
        match item {
            Some(_) => self.expansions.attributes(&opaque, source),
            None => self.expansions.unknown = true,
        }
        for attribute in &opaque {
            self.unconfined |= !record_includes(*attribute, source, path, &mut self.included);
        }
        if named {
            self.transmitters
                .push((attribute_identifiers(&opaque, item, source), true));
        }
        true
    }
}

/// 外側の属性 `attributes` のうち、展開の見えないもの ([`construct`] が [`Construct::Inert`] でない属性)。
fn opaque_attributes<'n>(
    attributes: &[tree_sitter::Node<'n>],
    source: &[u8],
) -> Vec<tree_sitter::Node<'n>> {
    attributes
        .iter()
        .copied()
        .filter(|attribute| construct(*attribute, source, true) != Construct::Inert)
        .collect()
}

/// 展開の見えない属性 `opaque` とその付いた項目 `item` の、1 つの構成として参照する名前。
fn attribute_identifiers(
    opaque: &[tree_sitter::Node<'_>],
    item: Option<tree_sitter::Node<'_>>,
    source: &[u8],
) -> BTreeSet<String> {
    let mut names = item
        .map(|item| attributed_item_identifiers(item, source))
        .unwrap_or_default();
    for attribute in opaque {
        names.extend(all_identifiers(*attribute, source));
    }
    names
}

/// 宣言 `node` (ファイル `path` の中) の中 (関数の本体など) の構成 (Issue #381)。どの設定にも無い `#[cfg]` の
/// 付いた文・式・項目の中は、付いた属性ごと見ない。中の impl と extern ブロックの中の構成も見る。外の構成が
/// 全体の名前を持つ部分木では名前を集め直さない: 展開の見えない属性の付いた項目 ([`header_only`] の項目を除く)
/// の中の構成は、その属性の構成に含まれるので覚えない。impl の中の impl は、外の impl に含まれるので覚えない。
/// 取り込み得るファイルは、どこでも確かめる。兄弟と親はたどり直さない (深い入れ子で二乗にしない)。
fn nested_constructs(node: tree_sitter::Node<'_>, source: &[u8], path: &str) -> Nested {
    let mut nested = Nested::default();
    // 外の構成が全体の名前を持つ部分木の深さ (展開の見えない構成のものと、impl のもの)。
    let mut opaque_cover: Option<usize> = None;
    let mut impl_cover: Option<usize> = None;
    let mut attributes = AttributeRun::default();
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |inner, depth| {
        if depth == 0 {
            return ControlFlow::Continue(Walk::Descend);
        }
        for cover in [&mut opaque_cover, &mut impl_cover] {
            if cover.is_some_and(|level| depth <= level) {
                *cover = None;
            }
        }
        let (preceding, trailing) = attributes.visit(inner, depth);
        nested.attributes(&trailing, None, source, path, true);
        let kind = inner.kind();
        if matches!(kind, "attribute_item" | "line_comment" | "block_comment") {
            return ControlFlow::Continue(Walk::Skip);
        }
        if !preceding.is_empty()
            && super::rust_declarations::availability_after(inner, &preceding, source)
                .is_some_and(|conditions| super::rust_availability::unsatisfiable(&conditions))
        {
            return ControlFlow::Continue(Walk::Skip);
        }
        let attributed = nested.attributes(
            &preceding,
            Some(inner),
            source,
            path,
            opaque_cover.is_none(),
        );
        if attributed && opaque_cover.is_none() && !header_only(inner) {
            opaque_cover = Some(depth);
        }
        if matches!(kind, "macro_definition" | "use_declaration") {
            nested.unconfined |= !record_includes(inner, source, path, &mut nested.included);
            return ControlFlow::Continue(Walk::Skip);
        }
        match construct(inner, source, true) {
            Construct::Transmitter { opaque, header } => {
                if opaque {
                    nested.unconfined |=
                        !record_includes(inner, source, path, &mut nested.included);
                    // マクロの呼び出し (それだけの文も) は std のマクロか確かめ、中身の属性は確かめない (Issue #697)。
                    match macro_call(inner) {
                        Some(call) => nested.expansions.macro_call(call, source),
                        None => nested.expansions.unknown = true,
                    }
                }
                // auto trait の impl は、外の構成に含まれても覚える (対象の型の auto trait を決める。
                // Issue #687)。有る条件の分からない impl は、条件を足さない (どの設定にもあるとする)。
                if kind == "impl_item" {
                    let conditions =
                        super::rust_declarations::availability_after(inner, &preceding, source)
                            .unwrap_or_default();
                    nested
                        .auto_impls
                        .extend(auto_impls(inner, source, &conditions));
                }
                if opaque_cover.is_none() && !(kind == "impl_item" && impl_cover.is_some()) {
                    let names = if header {
                        header_identifiers(inner, source)
                    } else {
                        all_identifiers(inner, source)
                    };
                    nested.transmitters.push((names, opaque));
                    if kind == "impl_item" {
                        impl_cover = Some(depth);
                    }
                }
                // impl と extern ブロックは中の構成も見る。
                ControlFlow::Continue(if opaque { Walk::Skip } else { Walk::Descend })
            }
            Construct::Inert => ControlFlow::Continue(Walk::Skip),
            Construct::Other => ControlFlow::Continue(Walk::Descend),
        }
    });
    nested.attributes(&attributes.finish(), None, source, path, true);
    nested
}

fn fingerprint(node: tree_sitter::Node<'_>, source: &[u8]) -> blake3::Hash {
    item_fingerprint(node, source, None, None)
}

fn item_fingerprint(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    help: Option<tree_sitter::Node<'_>>,
    omit_child: Option<tree_sitter::Node<'_>>,
) -> blake3::Hash {
    let mut tokens = TokenHasher::default();
    let omitted = if matches!(node.kind(), "mod_item" | "trait_item") {
        node.child_by_field_name("body")
    } else {
        omit_child
    };
    if let Some(omitted) = omitted {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor).filter(|child| *child != omitted) {
            tokens.node(child, source);
        }
    } else {
        tokens.node(node, source);
    }
    let mut previous = node.prev_named_sibling();
    while let Some(attribute) = previous {
        match attribute.kind() {
            "attribute_item" if Some(attribute) == help => {
                tokens.token(None, "@clap-about-literal");
            }
            "attribute_item" => tokens.node(attribute, source),
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = attribute.prev_named_sibling();
    }
    tokens.finish()
}

/// トークンの並び ([`push_tokens`]) の指紋。大きい宣言でトークンごとに文字列を作らないよう、つないで指紋に入れる。
#[derive(Default)]
struct TokenHasher {
    hash: blake3::Hasher,
    buffer: Vec<u8>,
}

impl TokenHasher {
    /// ためてから指紋に入れる大きさ。
    const CHUNK: usize = 16 * 1024;

    /// ノード `node` のトークン。識別子の `r#` は外す。
    fn node(&mut self, node: tree_sitter::Node<'_>, source: &[u8]) {
        // マクロの入力 (トークン木) の中の doc コメントは、マクロに渡る属性なので入れる。
        let mut macro_input: Option<usize> = None;
        let _: ControlFlow<()> = walk_preorder(node, Children::All, |node, depth| {
            if macro_input.is_some_and(|level| depth <= level) {
                macro_input = None;
            }
            let kind = node.kind();
            let comment = matches!(kind, "line_comment" | "block_comment");
            if comment && !(macro_input.is_some() && doc_comment(node)) {
                return ControlFlow::Continue(Walk::Skip);
            }
            let literal = matches!(
                kind,
                "string_literal"
                    | "raw_string_literal"
                    | "char_literal"
                    | "integer_literal"
                    | "float_literal"
                    | "boolean_literal"
            );
            if comment || literal || node.child_count() == 0 {
                let text = node.utf8_text(source).unwrap_or_default();
                if !text.is_empty() {
                    self.token(node.is_named().then_some(kind), text);
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            if kind == "token_tree" && macro_input.is_none() {
                macro_input = Some(depth);
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// トークン 1 つ (種類 `kind` は名前付きのノードのもの)。
    fn token(&mut self, kind: Option<&str>, text: &str) {
        let composed: String;
        let text = match kind {
            Some(kind) if kind.ends_with("identifier") => {
                let text = if text.is_ascii() {
                    text
                } else {
                    composed = unicode_normalization::UnicodeNormalization::nfc(text).collect();
                    &composed
                };
                let named = matches!(kind, "identifier" | "type_identifier" | "field_identifier");
                text.strip_prefix("r#").filter(|_| named).unwrap_or(text)
            }
            _ => text,
        };
        let prefix = kind.map_or(0, |kind| kind.len() + 1);
        self.buffer
            .extend_from_slice(&((prefix + text.len()) as u64).to_le_bytes());
        if let Some(kind) = kind {
            self.buffer.extend_from_slice(kind.as_bytes());
            self.buffer.push(b':');
        }
        self.buffer.extend_from_slice(text.as_bytes());
        if self.buffer.len() >= Self::CHUNK {
            self.hash.update(&self.buffer);
            self.buffer.clear();
        }
    }

    fn finish(mut self) -> blake3::Hash {
        self.hash.update(&self.buffer);
        self.hash.finalize()
    }
}

/// コメント `node` が doc コメント (`///`・`//!`・`/** */`・`/*! */`) か。
fn doc_comment(node: tree_sitter::Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| {
        matches!(
            child.kind(),
            "outer_doc_comment_marker" | "inner_doc_comment_marker" | "doc_comment"
        )
    })
}

fn opaque_function(node: tree_sitter::Node<'_>) -> bool {
    node.kind() == "function_item"
        && (node
            .child_by_field_name("return_type")
            .is_some_and(|ty| any_node(ty, Children::Named, |node| node.kind() == "abstract_type"))
            || {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .find(|child| child.kind() == "function_modifiers")
                    .is_some_and(|modifiers| {
                        any_node(modifiers, Children::All, |node| node.kind() == "async")
                    })
            })
}

/// 関数 `node` の型が本体に依存しない形なら、本体を除いた宣言 (付いた属性も) の指紋 (Issue #682)。戻り値の型が
/// 不透明な型やマクロを含む、`unsafe`・`extern` 以外の修飾子 (`const`・`async`・`default` など) が付く、本体に
/// 外へ効き得る構成 ([`stable_body`]) があるときは None。
fn stable_function(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<blake3::Hash> {
    if node.kind() != "function_item"
        || node.child_by_field_name("return_type").is_some_and(|ty| {
            any_node(ty, Children::Named, |child| {
                matches!(child.kind(), "abstract_type" | "macro_invocation")
            })
        })
    {
        return None;
    }
    let mut cursor = node.walk();
    let modifiers = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "function_modifiers");
    if modifiers.is_some_and(|modifiers| {
        let mut cursor = modifiers.walk();
        modifiers
            .children(&mut cursor)
            .any(|modifier| !matches!(modifier.kind(), "unsafe" | "extern_modifier"))
    }) {
        return None;
    }
    let body = node.child_by_field_name("body")?;
    stable_body(body, source).then(|| item_fingerprint(node, source, None, Some(body)))
}

/// 関数の本体 `body` に、外へ効き得る構成が無いか (Issue #682): 入れ子の impl (本体の外の型にも効く)・module・
/// trait・extern ブロック・`macro_rules!`・extern crate、マクロの呼び出し (式の位置でも引数のブロックに impl を
/// 作り得る。std のマクロを名指しても、同名のマクロや展開の見えない属性が作る束縛を除き切れない)、展開の見えない
/// 属性。
fn stable_body(body: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    walk_preorder(body, Children::Named, |node, _| {
        let stable = match node.kind() {
            "impl_item"
            | "mod_item"
            | "trait_item"
            | "foreign_mod_item"
            | "macro_definition"
            | "macro_invocation"
            | "extern_crate_declaration" => false,
            "attribute_item" | "inner_attribute_item" => {
                super::rust_declarations::transparent_attribute(node, source)
            }
            _ => true,
        };
        if stable {
            ControlFlow::Continue(Walk::Descend)
        } else {
            ControlFlow::Break(())
        }
    })
    .is_continue()
}

/// ファイルの局所の束縛の索引と、展開の見えない属性が書き換え得る範囲 (Issue #682。[`local_names`] で使う)。
struct FileBindings {
    index: crate::engine::rust_scope::RustScopeIndex,
    opaque: crate::engine::impact::OpaqueAttributeScopes,
}

impl FileBindings {
    /// 構文木 `root` のファイルの分を作る (束縛の索引を作れない解析エラーのファイルでは None)。
    fn build(root: tree_sitter::Node<'_>, source: &[u8]) -> Option<Self> {
        Some(Self {
            index: crate::engine::rust_scope::RustScopeIndex::build(root, source)?,
            opaque: crate::engine::impact::OpaqueAttributeScopes::build(root, source),
        })
    }
}

/// 関数 `node` の中で、全ての出現が局所の値の束縛 (引数・`let`・パターンと、その束縛を読む位置。クロージャが
/// 捕捉して読む位置と、let chain の中を含む `if let` の値も) に解決する名前 (Issue #682)。関数の名前は値の束縛のパターンにならず、
/// 束縛の後の出現は束縛を指すので、関数だけからの変化はこの名前を経て届かない。束縛の証明は impact と同じ
/// 規則 (`RustScopeIndex::impact_binding` の値の束縛と、字句スコープで確かめた束縛) に寄せ、展開の見えない
/// 属性が書き換え得る範囲の出現はどちらでも証明しない。ただし名前がどの束縛を指すかだけを問うので、クロージャの
/// 引数の本体での出現と局所の束縛の呼び出しは、位置によらず束縛を指すとする
/// (`RustScopeIndex::value_binding_along`。Issue #698)。束縛を証明できない出現 (マクロの引数の中、右辺に同名を
/// 含む `let`、`for` や `match` の腕のパターン、同名の use や文マクロが束縛を隠し得るブロックの中など) が 1 つ
/// でもある名前は入れない。`bindings` はファイルの分 (作れなければ None で、空を返す)。
fn local_names(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    bindings: Option<&FileBindings>,
) -> BTreeSet<String> {
    use crate::engine::lexical_binding::LexicalBinding;

    let Some(bindings) = bindings else {
        return BTreeSet::new();
    };
    // 束縛として証明し得ない名前の出現は、確かめずに局所でないとする (結果は確かめた場合と同じ)。
    let provable = bindings.index.provable_names(node);
    let mut names: BTreeMap<String, bool> = BTreeMap::new();
    // 走査中の祖先 (関数から親まで)。識別子ごとに木の根から祖先をたどり直さない。
    let mut ancestors: Vec<tree_sitter::Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "field_identifier"
        ) && let Ok(name) = node.utf8_text(source)
        {
            let name = crate::language::normalize_identifier(crate::language::LangId::Rust, name);
            let local = node.kind() == "identifier"
                && provable.contains(name.as_ref())
                && matches!(
                    bindings.index.value_binding_along(node, &ancestors, source),
                    LexicalBinding::RustValueBinding | LexicalBinding::RustScopedValue
                )
                && !bindings.opaque.contains(node);
            match names.get_mut(name.as_ref()) {
                Some(known) => *known &= local,
                None => {
                    names.insert(name.into_owned(), local);
                }
            }
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    names
        .into_iter()
        .filter_map(|(name, local)| local.then_some(name))
        .collect()
}

/// 公開の関数の (qualname, 種類, signature) と宣言の文脈。
type ExportedFunction = ((String, String, String), RustDeclarationContext);

/// ファイル `path` の公開の宣言のうち、位置 `starts` から始まる関数を、開始位置ごとに返す。
fn exported_functions(
    path: &str,
    root: tree_sitter::Node<'_>,
    source: &[u8],
    starts: &[(usize, usize)],
) -> Option<BTreeMap<(usize, usize), ExportedFunction>> {
    let lang = crate::language::LangId::Rust;
    let mut symbols =
        crate::engine::symbols::extract_symbols_without_complexity(root, source, lang).ok()?;
    // 関数の持ち主になる型・trait・impl と、調べる関数だけを残す。
    symbols.retain(|symbol| {
        let start = (symbol.range.start.line, symbol.range.start.column);
        starts.contains(&start)
            || matches!(
                symbol.kind,
                SymbolKind::Class
                    | SymbolKind::Struct
                    | SymbolKind::Trait
                    | SymbolKind::Interface
                    | SymbolKind::Enum
                    | SymbolKind::Union
                    | SymbolKind::Type
            )
    });
    let facts =
        filter_exported_file_facts(&symbols, root, source, lang, true, false, Some(path), false);
    let declarations = facts.symbols.into_iter().zip(facts.rust_declarations?);
    Some(
        declarations
            .map(|(symbol, context)| (context.start, (symbol, context)))
            .collect(),
    )
}

impl Snapshot {
    /// 版のファイル `path` の宣言。読めない (大きさの上限を超えるか構文エラーの) ファイルは None。
    fn of_file(
        path: &str,
        version: &source_files::Version,
        file: &FilePlacement<'_>,
    ) -> Option<Self> {
        if version.oversized() {
            return None;
        }
        let mut snapshot = Self::default();
        // ファイルを置いた module がテストの module なら、中の宣言を比べない。
        if file.excludes(&[]) {
            snapshot.added.insert(path.to_owned());
            return Some(snapshot);
        }
        let parsed = version.file();
        let opaque_functions = &version.survey()?.opaque_functions;
        snapshot.add_tree(
            path,
            parsed.tree.as_ref()?.root_node(),
            &parsed.source,
            opaque_functions,
            file,
        )?;
        Some(snapshot)
    }

    #[cfg(test)]
    fn add(
        &mut self,
        path: &str,
        source: &[u8],
        _strip: &ts_strip_internal::StripInternal,
        file: &FilePlacement<'_>,
    ) -> Option<()> {
        let tree = parser::parse_source(source, crate::language::LangId::Rust).ok()?;
        let survey = source_files::Survey::of(tree.root_node(), source);
        self.add_tree(
            path,
            tree.root_node(),
            source,
            &survey.opaque_functions,
            file,
        )
    }

    /// 構文木 `root` のファイル `path` の宣言を足す。テストの module のスコープにある宣言は足さない。
    /// `opaque_functions` は、公開の関数になり得る関数 ([`opaque_function`]) の開始位置。
    fn add_tree(
        &mut self,
        path: &str,
        root: tree_sitter::Node<'_>,
        source: &[u8],
        opaque_functions: &[(usize, usize)],
        file: &FilePlacement<'_>,
    ) -> Option<()> {
        // 公開の宣言は、公開の関数になり得る関数の分だけ調べる。
        let mut exported = if opaque_functions.is_empty() {
            BTreeMap::new()
        } else {
            exported_functions(path, root, source, opaque_functions)?
        };
        self.field_iterators.scan(root, source, path, file);
        self.sources.scan(root, source, path);
        // 深さとともにスコープを戻す。各ノードから祖先をたどり直さない。
        let mut scopes: Vec<Scope> = Vec::new();
        let file_conditions = super::rust_declarations::file_availability(root, source);
        let mut condition_scopes: Vec<(usize, Option<Vec<AvailabilityAttr>>)> = Vec::new();
        // ファイルを置いた module の範囲の鍵 (置いた module ごと。Issue #381)。
        let file_keys: Option<Vec<blake3::Hash>> = file.modules.as_ref().map(|modules| {
            modules
                .iter()
                .map(|module| self.scope_chain(module))
                .collect()
        });
        // 外側の属性は、付く項目を訪れたときに項目とまとめて読む (属性ごとに兄弟をたどり直さない。Issue #381)。
        let mut attributes = AttributeRun::default();
        // 局所の値の束縛の索引 (関数の宣言があるときに、ファイルにつき 1 度だけ作る。Issue #682)。
        let mut bindings: Option<Option<FileBindings>> = None;
        let structs = std::cell::LazyCell::new(|| receivers::local_structs(root, source));
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            while scopes.last().is_some_and(|scope| scope.depth >= depth) {
                scopes.pop();
            }
            while condition_scopes
                .last()
                .is_some_and(|(level, _)| *level >= depth)
            {
                condition_scopes.pop();
            }
            let (preceding, trailing) = attributes.visit(node, depth);
            // 付く項目の無い外側の属性 (rustc は受理しない) は、展開を確かめられないので範囲に絞らない。
            if !opaque_attributes(&trailing, source).is_empty() {
                self.unconfined = true;
            }
            let kind = node.kind();
            if matches!(kind, "attribute_item" | "line_comment" | "block_comment") {
                return ControlFlow::Continue(Walk::Skip);
            }
            let macro_attributes = opaque_attributes(&preceding, source);
            // 置いた位置の範囲の鍵 (`mod` の宣言も、名前を束縛する親の module のもの)。
            let keys = scopes
                .last()
                .map_or_else(|| file_keys.clone(), |scope| scope.modules.clone());
            let module_item = scopes
                .last()
                .is_none_or(|scope| scope.name.starts_with("mod_item:"));
            // 置いた位置の inline module の経路と取り込みの印 (`mod` の宣言も親の module のもの。Issue #697)。
            let position_inline = inline_modules(&scopes);
            let here = || import_markers(path, &position_inline, keys.as_deref());
            if matches!(kind, "mod_item" | "impl_item" | "trait_item") {
                let field = if kind == "impl_item" { "type" } else { "name" };
                if let Some(name_node) = node.child_by_field_name(field)
                    && let Ok(name) = name_node.utf8_text(source)
                {
                    let normalized =
                        crate::language::normalize_identifier(crate::language::LangId::Rust, name)
                            .into_owned();
                    let modules = if kind == "mod_item" {
                        keys.as_ref().map(|keys| {
                            keys.iter()
                                .map(|key| self.scope_child(key, &normalized))
                                .collect()
                        })
                    } else {
                        keys.clone()
                    };
                    let inherent_struct = (scopes.is_empty()
                        && kind == "impl_item"
                        && preceding.is_empty()
                        && node.child_by_field_name("trait").is_none()
                        && node.child_by_field_name("type_parameters").is_none()
                        && name_node.kind() == "type_identifier"
                        && structs.contains_key(name))
                    .then(|| name.to_owned());
                    let name = if kind == "impl_item" {
                        fingerprint(name_node, source).to_hex().to_string()
                    } else {
                        normalized
                    };
                    let name = format!("{kind}:{name}");
                    let mut hash = blake3::Hasher::new();
                    if let Some(parent) = scopes.last() {
                        hash.update(parent.key.as_bytes());
                    }
                    hash.update(&(name.len() as u64).to_le_bytes());
                    hash.update(name.as_bytes());
                    let generics: BTreeSet<String> = if kind == "mod_item" {
                        BTreeSet::new()
                    } else {
                        super::rust_dependencies::generic_parameter_names(node, source)
                            .into_iter()
                            .collect()
                    };
                    let (mut header, fingerprint) = if kind == "mod_item" {
                        (Occurrences::default(), None)
                    } else {
                        let module = file.scope_module(&position_inline);
                        let positions = Positions {
                            fields: None,
                            source,
                            scope: &position_inline,
                            module: module.as_deref(),
                            generics: &generics,
                        };
                        (
                            header_occurrences(node, &positions),
                            Some(item_fingerprint(
                                node,
                                source,
                                None,
                                node.child_by_field_name("body"),
                            )),
                        )
                    };
                    // impl・trait に付いた展開の見えない属性 (`#[async_trait]` など) の名前も見出しの名前にし、中の
                    // 項目にメソッドの解決の印を参照させる (属性の名前の取り込みの変化が届く。Issue #697)。
                    if kind != "mod_item" && !macro_attributes.is_empty() {
                        for attribute in &macro_attributes {
                            header.names.extend(all_identifiers(*attribute, source));
                        }
                        header.methods = true;
                    }
                    scopes.push(Scope {
                        inherent_struct,
                        depth,
                        name,
                        key: hash.finalize(),
                        header: header.names,
                        header_qualified: header.qualified,
                        header_methods: header.methods,
                        generics,
                        fingerprint,
                        opaque: !macro_attributes.is_empty(),
                        modules,
                    });
                }
            }
            // テストの module は、宣言ごと中身も比べない (付いた属性も数えない)。確かめるのは `test` を書いた属性の
            // 付く宣言だけ (囲むテストの module は、その宣言で飛ばしている。片方の版だけ確かめても、比べる宣言が
            // 増えて変化が多く出るだけで、見落としにはならない)。
            if kind == "mod_item"
                && file.tests.is_some()
                && source_files::mentions_test(&preceding, source)
                && file.excludes(&inline_modules(&scopes))
            {
                return ControlFlow::Continue(Walk::Skip);
            }
            let shape = construct(node, source, false);
            if shape == Construct::Inert {
                return ControlFlow::Continue(Walk::Skip);
            }
            let item_macro = matches!(shape, Construct::Transmitter { opaque: true, .. })
                && scopes
                    .last()
                    .is_none_or(|scope| scope.name.starts_with("mod_item:"))
                && macro_call(node).is_some();
            // trait の本体の必須の関数と関連型 (`fn get(&self) -> u8;`・`type Out;`) と、extern ブロックの関数も
            // 宣言にする (Issue #696)。trait の宣言は本体を含まないので、そのままでは変化が届かない。
            let declaration = item_macro
                || matches!(
                    kind,
                    "function_item"
                        | "function_signature_item"
                        | "type_item"
                        | "associated_type"
                        | "struct_item"
                        | "enum_item"
                        | "union_item"
                        | "const_item"
                        | "static_item"
                        | "use_declaration"
                        | "macro_definition"
                        | "trait_item"
                        | "mod_item"
                );
            let nested_body = node
                .child_by_field_name("body")
                .filter(|body| body.kind() == "declaration_list");
            if macro_attributes.is_empty()
                && shape == Construct::Other
                && !declaration
                && nested_body.is_none()
            {
                return ControlFlow::Continue(Walk::Descend);
            }
            // 項目の有る条件 (囲む項目とファイルの条件、直前の外側の属性、inline module の中身の先頭の属性)。
            let enclosing = condition_scopes
                .last()
                .map_or(&file_conditions, |(_, conditions)| conditions);
            let conditions = enclosing
                .as_ref()
                .zip(super::rust_declarations::availability_after(
                    node, &preceding, source,
                ))
                .map(|(enclosing, own)| enclosing.iter().cloned().chain(own).collect::<Vec<_>>());
            let unconditional = conditions.as_deref() == Some(&[]);
            let known_conditions = conditions.is_some();
            let available = conditions.clone().unwrap_or_default();
            let satisfiable = !super::rust_availability::unsatisfiable(&available);
            // 展開の見えない属性は、付いた項目とまとめて 1 つの構成として、参照する名前と置いた位置の印と有る条件
            // とともに覚える (Issue #381)。属性マクロの付いた `mod` の宣言は、中身ごと書き換え得る (`scopes` は
            // 宣言した module を含む)。どの設定にも無い項目の属性は数えない。
            if !macro_attributes.is_empty() && satisfiable {
                for attribute in &macro_attributes {
                    if !record_includes(*attribute, source, path, &mut self.included) {
                        self.unconfined = true;
                    }
                }
                // 置いた module の展開の見えない構成として数える (Issue #697)。
                for marker in here() {
                    self.expansions
                        .entry(marker)
                        .or_default()
                        .attributes(&macro_attributes, source);
                }
                if file.in_library() {
                    let mut references =
                        attribute_identifiers(&macro_attributes, Some(node), source);
                    references.extend(position_markers(keys.as_deref()));
                    self.transmitters.push(Transmitter {
                        references,
                        conditions: available.clone(),
                        opaque: true,
                    });
                }
                if kind == "mod_item" {
                    self.attributed
                        .extend(file.placed_scopes(&inline_modules(&scopes)));
                }
            }
            // 宣言を経ずに外へ効き得る構成を、参照する名前と置いた位置の印と有る条件とともに覚える (Issue #381)。
            // 中の項目を宣言として持つ trait の impl と extern ブロック (static を宣言として持つ) は中へ降りる。
            // どの module にも使われていないファイルの構成は持たない (取り込み得るファイルだけは覚える)。
            if let Construct::Transmitter { opaque, header } = shape {
                if satisfiable {
                    if opaque && !record_includes(node, source, path, &mut self.included) {
                        self.unconfined = true;
                    }
                    // item 位置のマクロの呼び出しと中身の属性は、展開を確かめられない (Issue #697)。
                    if opaque {
                        for marker in here() {
                            self.expansions.entry(marker).or_default().unknown = true;
                        }
                    }
                    // auto trait の impl は、木に無いファイルのものも覚える (lib 側から取り込み得るときだけ足す。
                    // Issue #687)。
                    self.auto_impls.extend(auto_impls(node, source, &available));
                    if file.in_library() {
                        let mut references = if header {
                            header_identifiers(node, source)
                        } else {
                            all_identifiers(node, source)
                        };
                        references.extend(position_markers(keys.as_deref()));
                        self.transmitters.push(Transmitter {
                            references,
                            conditions: available.clone(),
                            opaque,
                        });
                        // 中身の属性 (`#![..]`) は、その module の配下ごと書き換え得る。
                        if kind == "inner_attribute_item" {
                            self.attributed
                                .extend(file.placed_scopes(&inline_modules(&scopes)));
                        }
                    }
                }
                if !item_macro && !matches!(kind, "impl_item" | "foreign_mod_item") {
                    return ControlFlow::Continue(Walk::Skip);
                }
            }
            if !declaration && nested_body.is_none() {
                return ControlFlow::Continue(Walk::Descend);
            }
            if let Some(body) = nested_body {
                let mut nested = conditions;
                if kind != "mod_item" {
                    nested = nested
                        .zip(super::rust_declarations::file_availability(body, source))
                        .map(|(mut conditions, inner)| {
                            conditions.extend(inner);
                            conditions
                        });
                }
                condition_scopes.push((depth, nested));
            }
            if !declaration {
                return ControlFlow::Continue(Walk::Descend);
            }
            // 内部キーには祖先の全名を複製せず、親から増分で作った固定長の指紋を使う。
            let scope = scopes
                .last()
                .map_or_else(|| blake3::hash(&[]), |scope| scope.key);
            if !satisfiable {
                return ControlFlow::Continue(Walk::Skip);
            }
            // 宣言が参照する取り込みの印 (置いた module のもの。impl・trait の中の項目も)。`mod` の宣言は中の
            // module の取り込みの印を参照する (中の取り込みの変化を、マクロが作る見えない項目の代わりに module の名前で
            // 伝える。中身が別のファイルの module も、そのファイルの宣言と同じ module の鍵の印。Issue #697)。
            let import_marks = if kind == "mod_item" {
                import_markers(
                    path,
                    &inline_modules(&scopes),
                    scopes.last().and_then(|scope| scope.modules.as_deref()),
                )
            } else {
                here()
            };
            // 置いた module のメソッドの解決の印 (Issue #697)。
            let method_markers =
                module_references(METHODS_SCOPE, ANY_METHODS_SCOPE, keys.as_deref());
            // 付いた展開の見えない属性の名前 (属性の名前の取り込みの変化が届く) と、展開がスコープの trait でメソッドを
            // 解決し得るか (std の derive の展開は trait を経路で名指す。Issue #697)。
            let attribute_names: BTreeSet<String> = macro_attributes
                .iter()
                .flat_map(|attribute| all_identifiers(*attribute, source))
                .collect();
            let attribute_methods = macro_attributes
                .iter()
                .any(|attribute| known_attribute(*attribute, source).is_none());
            // 宣言を置いた module (`mod` の宣言は、名前を束縛する親の module) の範囲の印。
            let markers = position_markers(keys.as_deref());
            // `macro_rules!` の定義と use 宣言は、`include!` を呼び得る名前と取り込み得るファイルを確かめる。
            if matches!(kind, "macro_definition" | "use_declaration")
                && !record_includes(node, source, path, &mut self.included)
            {
                self.unconfined = true;
            }
            // 中身を飛ばす宣言は、中 (関数の本体など) の外へ効き得る構成をここで覚える (`macro_rules!` の定義と
            // use 宣言の中は構成を持たない。取り込みは上で確かめた)。
            if !item_macro
                && !matches!(
                    kind,
                    "mod_item" | "trait_item" | "macro_definition" | "use_declaration"
                )
            {
                let nested = nested_constructs(node, source, path);
                if file.in_library() {
                    for (mut references, opaque) in nested.transmitters {
                        references.extend(markers.iter().cloned());
                        self.transmitters.push(Transmitter {
                            references,
                            conditions: available.clone(),
                            opaque,
                        });
                    }
                }
                // 中の auto trait の impl は、宣言の有る条件を足して覚える (木に無いファイルのものも。Issue #687)。
                for auto_impl in nested.auto_impls {
                    self.auto_impls.push(AutoImpl {
                        conditions: available
                            .iter()
                            .cloned()
                            .chain(auto_impl.conditions)
                            .collect(),
                        ..auto_impl
                    });
                }
                self.included.extend(nested.included);
                self.unconfined |= nested.unconfined;
                // 中の展開の見えない構成も、置いた module のものとして数える (Issue #697)。
                if nested.expansions.unknown || !nested.expansions.known.is_empty() {
                    for marker in here() {
                        let entry = self.expansions.entry(marker).or_default();
                        entry.unknown |= nested.expansions.unknown;
                        entry.known.extend(nested.expansions.known.iter().cloned());
                    }
                }
            }
            // use 宣言は置いたスコープごとにまとめて比べる (束縛ごとの比較で、宣言の間を移った束縛を変化にしない。
            // Issue #697)。この名前を参照する宣言は無い。
            let name = if item_macro {
                ITEM_MACROS.to_owned()
            } else if kind == "use_declaration" {
                format!("@uses:{path}:{}", scope.to_hex())
            } else {
                let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                else {
                    return ControlFlow::Continue(Walk::Skip);
                };
                crate::language::normalize_identifier(crate::language::LangId::Rust, name)
                    .into_owned()
            };
            // impl・trait の中の項目 (関連項目) か。
            let associated = scopes
                .last()
                .is_some_and(|scope| !scope.name.starts_with("mod_item:"));
            // 出現の位置を見分ける文脈 (Issue #696): 囲む inline module・module と、囲む impl・trait と宣言自身の
            // generics の引数。
            let inline = inline_modules(&scopes);
            let path_in_crate = file.scope_module(&inline);
            let mut generics: BTreeSet<String> = scopes
                .iter()
                .flat_map(|scope| scope.generics.iter().cloned())
                .collect();
            generics.extend(super::rust_dependencies::generic_parameter_names(
                node, source,
            ));
            let positions = Positions {
                fields: scopes
                    .last()
                    .and_then(|s| s.inherent_struct.as_ref())
                    .and_then(|name| structs.get(name))
                    .filter(|fields| {
                        !fields.is_empty()
                            && preceding.is_empty()
                            && receivers::plain_method(node, source)
                    }),
                source,
                scope: &inline,
                module: path_in_crate.as_deref(),
                generics: &generics,
            };
            // 宣言の名前の依存と、囲む impl・trait の見出し (中の項目は見出しの型と trait に依存する) と、
            // 置いた位置の印。`mod`・trait の本体の項目は別の宣言にする。関連項目の名前の位置は宣言で参照でないので、
            // 入れない (同じ名前の自由な項目の変化が、関連項目を経てメソッドの呼び出しの名前に届かない。Issue #696)。
            let skip = if matches!(kind, "mod_item" | "trait_item") {
                node.child_by_field_name("body")
            } else if associated {
                node.child_by_field_name("name")
            } else {
                None
            };
            let mut found = Occurrences::default();
            positions.collect(node, skip, &mut found);
            found.extend_headers(&scopes);
            let Occurrences {
                names: mut references,
                mut qualified,
                methods,
            } = found;
            references.extend(import_marks.iter().cloned());
            references.extend(markers.iter().cloned());
            references.extend(attribute_names.iter().cloned());
            if methods || attribute_methods {
                references.extend(method_markers.iter().cloned());
            }
            let mut local = BTreeMap::new();
            let mut private_key = None;
            if kind == "function_item"
                && !associated
                && let (Some(index), Some([module])) = (file.index, keys.as_deref())
            {
                let mut candidates: BTreeMap<_, _> = references
                    .iter()
                    .filter(|reference| index.restricted_function_binding(&inline, reference))
                    .map(|name| (name.clone(), format!("@fn:{}:{name}", module.to_hex())))
                    .collect();
                if !candidates.is_empty()
                    && let Some(path_in_crate) = path_in_crate.as_deref()
                {
                    if let Some(key) = candidates.get(&name) {
                        self.local_functions
                            .entry((path.to_owned(), path_in_crate.to_vec()))
                            .or_default()
                            .insert(name.clone(), key.clone());
                        private_key = Some(key.clone());
                    }
                    if macro_attributes.is_empty() && available.is_empty() {
                        retain_direct_calls(node, source, path_in_crate, &mut candidates);
                        bind_local_calls(&mut references, &candidates);
                        local = candidates;
                    }
                }
            }
            // 型が本体に依存しない関数の候補 (Issue #682・#692): 属性マクロの付かない関数で、囲むのは module と、
            // 属性マクロの付かない impl・trait (`#[async_trait]` などは中のメソッドを書き換え得る) だけ。置いた module
            // が 1 つに決まり、有る条件が分かるもの。宣言の分の参照 (シグネチャの型、囲む impl・trait の見出し、取り込み
            // と位置の印) と本体の分を分けて持つ (関数自身の名前は本体の分に入る)。
            let stable = (kind == "function_item"
                && macro_attributes.is_empty()
                && known_conditions
                && scopes
                    .iter()
                    .all(|scope| scope.name.starts_with("mod_item:") || !scope.opaque))
            .then(|| {
                let mut header = blake3::Hasher::new();
                header.update(stable_function(node, source)?.as_bytes());
                for fingerprint in scopes.iter().filter_map(|scope| scope.fingerprint) {
                    header.update(fingerprint.as_bytes());
                }
                Some(Stable {
                    module: path_in_crate.clone()?,
                    header: header.finalize(),
                })
            })
            .flatten();
            let mut body_references = BTreeSet::new();
            let mut body_qualified = BTreeSet::new();
            if stable.is_some() {
                let mut header = signature_identifiers(node, &positions);
                // 囲む impl・trait の見出し (`Self` の型・trait・generics) は、メソッドの型にも効く (Issue #692)。
                header.extend_headers(&scopes);
                header.names.extend(import_marks.iter().cloned());
                header.names.extend(markers.iter().cloned());
                // メソッドの解決の印は、宣言の分 (シグネチャと見出し) に出現があるときだけ宣言の分に入れ、ほかは本体の
                // 分にする (Issue #697)。
                if header.methods {
                    header.names.extend(method_markers.iter().cloned());
                }
                body_references = references.difference(&header.names).cloned().collect();
                body_qualified = qualified.difference(&header.qualified).cloned().collect();
                references = header.names;
                qualified = header.qualified;
            }
            // 関数は、局所の値の束縛だけに解決する名前を覚える (Issue #682)。候補の関数も、旧新の版の条件で候補として
            // 扱えないときは本体の参照を依存に入れるので、同じく覚える。
            let absent_from_header = |name: &String| {
                scopes.iter().all(|scope| {
                    !scope.header.contains(name)
                        && scope.header_qualified.iter().all(|path| path.name != *name)
                })
            };
            let locals = if kind == "function_item" {
                let bindings = bindings.get_or_insert_with(|| FileBindings::build(root, source));
                let mut locals = local_names(node, source, bindings.as_ref());
                // 囲む impl・trait の見出しの名前は、見出し (const generics の式も含む) からも依存に入るので、
                // 関数の中で局所の束縛だけに解決しても局所にしない。見出しの修飾パス (`consts::capacity()`) の
                // 後ろの名前も、解けば名前になり得るので同じ (Issue #696)。
                locals.retain(absent_from_header);
                locals
            } else {
                BTreeSet::new()
            };
            let ImportBindings {
                names: mut bound_names,
                glob_scope,
                routes,
                bindings: import_bindings,
                globs,
                within,
            } = if kind == "use_declaration" {
                import_bound_names(node, source, path, &inline, file, keys.as_deref())
            } else {
                ImportBindings {
                    names: BTreeSet::new(),
                    glob_scope: None,
                    routes: None,
                    bindings: None,
                    globs: false,
                    within: None,
                }
            };
            // use 宣言の束縛と、置いた module の印 (Issue #697)。置いた module が 1 つに決まるときだけ束縛ごとに
            // 比べる。
            let imports = (kind == "use_declaration").then(|| Imports {
                markers: import_marks.clone(),
                methods: module_changes(METHODS_SCOPE, ANY_METHODS_SCOPE, keys.as_deref()),
                exports: module_changes(EXPORTS_SCOPE, ANY_EXPORTS_SCOPE, keys.as_deref()),
                bindings: import_bindings,
                scope: inline.clone(),
                module: path_in_crate.clone(),
                globs,
                opaque: !macro_attributes.is_empty(),
                traits: None,
                unseen: false,
                within,
            });
            let full_fingerprint = fingerprint(node, source);
            let local_implementation = private_key.as_ref().map(|_| {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .find(|child| child.kind() == "visibility_modifier")
                    .map_or(full_fingerprint, |visibility| {
                        item_fingerprint(node, source, None, Some(visibility))
                    })
            });
            if preceding.is_empty()
                && let Some(owner) = scopes
                    .last()
                    .and_then(|scope| scope.inherent_struct.as_deref())
                && structs.get(owner).is_some_and(|fields| fields.is_element)
                && receivers::shared_method(node, source)
            {
                bound_names.insert(receivers::method_key(path, owner, &name));
            }
            bound_names.extend(private_key);
            // 同じファイルの同じスコープにある型別名は、include! 先でも名前解決に使われる。
            let type_aliases = || format!("@include-type-aliases:{path}:{}", scope.to_hex());
            if kind == "type_item" && !associated {
                bound_names.insert(type_aliases());
            }
            // 項目マクロの展開が作る束縛は木に現れない。同じ module の宣言と mod 宣言が
            // 参照する印を使い、呼び出しの引数や macro_rules! の定義の変化を呼び出し元に伝える。
            if item_macro {
                bound_names.extend(import_marks.iter().cloned());
                // include! 先では呼び出し側の use の別名を参照できる。その名前は引数の構文木に現れない。
                if macro_call(node)
                    .is_some_and(|call| outside_files::includes_build_output(call, source))
                {
                    // 生成した宣言の名前は構文木から取れず、別の module でもそれを使い得る。
                    bound_names.insert(UNKNOWN_IMPORTS.to_owned());
                    references.insert(type_aliases());
                    references.extend(module_references(
                        EXPORTS_SCOPE,
                        ANY_EXPORTS_SCOPE,
                        keys.as_deref(),
                    ));
                }
            }
            let start = node.start_position();
            let public = if opaque_function(node) {
                exported.remove(&(start.row, start.column)).and_then(
                    |((name, kind, signature), context)| {
                        let body = node.child_by_field_name("body")?;
                        // 本体と、取り込む引数の型・囲む impl と trait の見出し (receiver の型) に依存する。
                        let mut function_references = Occurrences::default();
                        positions.collect(body, None, &mut function_references);
                        bind_local_calls(&mut function_references.names, &local);
                        function_references.extend(signature_identifiers(node, &positions));
                        function_references.extend_headers(&scopes);
                        function_references
                            .names
                            .extend(import_marks.iter().cloned());
                        function_references.names.insert(UNKNOWN_IMPORTS.to_owned());
                        function_references.names.extend(markers.iter().cloned());
                        // 付いた属性の名前と、メソッドの解決の印 (Issue #697)。
                        function_references
                            .names
                            .extend(attribute_names.iter().cloned());
                        if function_references.methods || attribute_methods {
                            function_references
                                .names
                                .extend(method_markers.iter().cloned());
                        }
                        Some(PublicFunction {
                            name,
                            kind,
                            signature,
                            context,
                            body: fingerprint(body, source),
                            references: function_references.names,
                            qualified: function_references.qualified,
                        })
                    },
                )
            } else {
                None
            };
            let key = (
                path.to_owned(),
                *scope.as_bytes(),
                kind.to_owned(),
                name.clone(),
            );
            // 型別名・関連型の値の `impl Trait` (TAIT・ATPIT) は、関数の本体が隠れた型を決め得る (Issue #682)。
            if kind == "type_item"
                && file.in_library()
                && node.child_by_field_name("type").is_some_and(|ty| {
                    any_node(ty, Children::Named, |node| node.kind() == "abstract_type")
                })
            {
                self.opaque_aliases = true;
            }
            if kind == "struct_item"
                && unconditional
                && let Some(index) = file.index
                && let Some(help) = clap_help::about(&preceding, source)
            {
                let inline = inline_modules(&scopes);
                if let Some(module) = file.scope_module(&inline)
                    && index.known_derive_scope(
                        &inline,
                        super::rust_declarations::replaceable_attribute_conditions(node, source)
                            .len(),
                    )
                {
                    self.clap_help.insert(
                        key.clone(),
                        (module, item_fingerprint(node, source, Some(help), None)),
                    );
                }
            }
            if associated
                && (scopes.last().is_none_or(|s| s.inherent_struct.is_none())
                    || !macro_attributes.is_empty())
            {
                self.other_members.insert(name.clone());
            }
            let private_item = module_item
                && matches!(
                    kind,
                    "struct_item"
                        | "enum_item"
                        | "union_item"
                        | "trait_item"
                        | "type_item"
                        | "const_item"
                        | "static_item"
                )
                && preceding.is_empty()
                && path_in_crate.as_ref().is_some_and(|module| {
                    !module.is_empty()
                        && matches!(
                            super::rust_dependencies::visibility(node, source, module),
                            super::rust_dependencies::Visibility::Within(scope) if scope == *module
                        )
                });
            self.declarations.entry(key).or_default().push(Declaration {
                fingerprint: full_fingerprint,
                local_implementation,
                private_item,
                member: associated.then(|| member_name(&name)),
                name,
                bound_names,
                references,
                qualified,
                body_references,
                body_qualified,
                local_names: locals,
                path_only: if preceding.is_empty()
                    && !node.has_error()
                    && scopes.iter().all(|scope| !scope.opaque)
                {
                    let mut names = path_only_names(node, source);
                    names.retain(absent_from_header);
                    names
                } else {
                    BTreeSet::new()
                },
                plain_value: matches!(kind, "const_item" | "static_item")
                    && known_conditions
                    && macro_attributes.is_empty()
                    && scopes.iter().all(|scope| !scope.opaque),
                conditions: available,
                public,
                glob_scope,
                routes,
                module: kind == "mod_item",
                // trait の必須の関数も、関連関数の宣言として伝える (Issue #696)。extern ブロックの関数は、ブロックに付く
                // 展開の見えない属性を確かめないので、関数だけからの変化にしない。
                function: (kind == "function_item"
                    || (kind == "function_signature_item" && associated))
                    .then(|| FunctionPlace {
                        module: path_in_crate.clone(),
                        associated,
                        visibility: {
                            let mut cursor = node.walk();
                            node.named_children(&mut cursor)
                                .find(|child| child.kind() == "visibility_modifier")
                                .and_then(|visibility| visibility.utf8_text(source).ok())
                                .map(|visibility| visibility.split_whitespace().collect())
                        },
                        opaque: !macro_attributes.is_empty()
                            || scopes.iter().any(|scope| scope.opaque),
                    }),
                stable,
                imports,
                method_markers,
                // `macro_rules!` の本体の名前 (`super::Thing`・`self::x` も) は呼び出しの位置で引くので、マクロの
                // 定義は置き場の外へも届き得る (範囲の限られた use の束縛の変化を、置き場で絞らない)。
                place: match kind {
                    "mod_item" => file.scope_module(&position_inline),
                    "macro_definition" => None,
                    _ => path_in_crate,
                },
            });
            ControlFlow::Continue(if matches!(kind, "mod_item" | "trait_item") {
                Walk::Descend
            } else {
                Walk::Skip
            })
        });
        // 項目の来ないまま残った外側の属性 (rustc は受理しない) も、展開を確かめられない。
        if !opaque_attributes(&attributes.finish(), source).is_empty() {
            self.unconfined = true;
        }
        self.added.insert(path.to_owned());
        Some(())
    }

    /// module の範囲の印にした glob の、ファイルと module。
    fn glob_scopes(&self) -> impl Iterator<Item = (&str, &Vec<String>)> {
        self.declarations
            .iter()
            .flat_map(|((path, ..), declarations)| {
                declarations.iter().filter_map(move |declaration| {
                    Some((path.as_str(), declaration.glob_scope.as_ref()?))
                })
            })
    }

    /// 範囲の glob の変化 `glob` (範囲の印から伝播した変化) が、宣言の変化を経ずに外へ効き得る構成に届くか
    /// (Issue #381)。構成が変化した名前 (module の名前も) か位置の印を参照すれば届く。展開の見えない構成は、
    /// 範囲の glob で意味の変わった項目 (`mod` でない宣言の名前。`items` はその有る条件) があれば、名前を書いていなくても
    /// 展開がそれを名指し得るので届く。範囲の外のコードは範囲の private な glob の束縛を名指せないので、意味の変わった
    /// 項目が無ければ観測できるものが無い (展開が crate のソースファイルを読んで範囲の中身を別の場所に作ることは、
    /// `include!` の名前と、1 つの文字列リテラルで書いたパス ([`record_includes`]) でだけ数える)。
    fn transmits(&self, glob: &ChangedNames, items: &[Rc<[AvailabilityAttr]>]) -> bool {
        // 構成のトークンは束縛を証明しないので、局所の値の束縛だけの名前は無い。
        let locals = BTreeSet::new();
        self.transmitters.iter().any(|transmitter| {
            affected(
                &transmitter.references,
                &locals,
                &locals,
                None,
                &transmitter.conditions,
                glob,
            ) || (transmitter.opaque
                && items.iter().any(|conditions| {
                    let combined: Vec<_> = transmitter
                        .conditions
                        .iter()
                        .chain(conditions.iter())
                        .cloned()
                        .collect();
                    !super::rust_availability::unsatisfiable(&combined)
                }))
        })
    }

    /// この版で、範囲の glob の変化を範囲の宣言と外へ効き得る構成で確かめる前提がそろうか (Issue #381。版ごとに
    /// 1 度): 置き場をたどり切れている (場所を決められない `mod` の宣言が無い)、lib crate に置いたファイルを全て
    /// 読んだ (テストの module として比べないものを除く)、どの範囲も確かめ切れない構成 ([`Self::unconfined`]) が
    /// 無い。`placements` はこの版の lib crate の置き場。
    fn confinable(&self, placements: Option<&Placements>) -> bool {
        self.read_library(placements) && !self.unconfined
    }

    /// この版の lib crate の置き場 `placements` をたどり切れていて (場所を決められない `mod` の宣言が無い)、置いた
    /// ファイルを全て読んだか (テストの module として比べないものを除く)。
    fn read_library(&self, placements: Option<&Placements>) -> bool {
        let Some(placements) = placements else {
            return false;
        };
        placements.incomplete.is_none()
            && placements.unknown.is_empty()
            && placements
                .files
                .values()
                .flatten()
                .all(|placement| placement.index.is_some() && self.added.contains(&placement.file))
    }

    /// 旧新で中身も置き場も同じファイル `path` の `self` を旧い版の分とし、新しい版の分を返す。版ごとに解く use 宣言と、
    /// ファイルと module の事実は、旧新の両方が持つ。ほかの宣言と構成は旧い版だけが持ち、[`paired`] が新しい版の
    /// 宣言としても渡す。auto trait の impl は旧新で同じ数だけあるので、増減を数える分から外す。
    fn share(&mut self, path: &str) -> Self {
        self.unchanged.insert(path.to_owned());
        self.auto_impls.clear();
        let declarations = self
            .declarations
            .iter()
            .filter(|((_, _, kind, _), _)| kind == "use_declaration")
            .map(|(key, imports)| (key.clone(), imports.clone()))
            .collect();
        Self {
            field_iterators: self.field_iterators.clone(),
            declarations,
            other_members: BTreeSet::new(),
            transmitters: Vec::new(),
            auto_impls: Vec::new(),
            attributed: self.attributed.clone(),
            added: self.added.clone(),
            unchanged: self.unchanged.clone(),
            included: self.included.clone(),
            unconfined: self.unconfined,
            scope_children: self.scope_children.clone(),
            local_functions: self.local_functions.clone(),
            clap_help: BTreeMap::new(),
            opaque_aliases: self.opaque_aliases,
            sources: self.sources.clone(),
            expansions: self.expansions.clone(),
        }
    }

    /// 別に集めたファイルの宣言 `other` を足す。
    fn absorb(&mut self, other: Snapshot) {
        self.field_iterators.merge(other.field_iterators);
        for (key, declarations) in other.declarations {
            self.declarations
                .entry(key)
                .or_default()
                .extend(declarations);
        }
        self.transmitters.extend(other.transmitters);
        self.auto_impls.extend(other.auto_impls);
        self.other_members.extend(other.other_members);
        self.attributed.extend(other.attributed);
        self.added.extend(other.added);
        self.unchanged.extend(other.unchanged);
        self.included.extend(other.included);
        self.unconfined |= other.unconfined;
        for (marker, children) in other.scope_children {
            self.scope_children
                .entry(marker)
                .or_default()
                .extend(children);
        }
        self.local_functions.extend(other.local_functions);
        self.clap_help.extend(other.clap_help);
        self.opaque_aliases |= other.opaque_aliases;
        self.sources.merge(other.sources);
        for (marker, expansions) in other.expansions {
            self.expansions.entry(marker).or_default().merge(expansions);
        }
    }

    /// この版で、ファイル `path` の module `scope` の範囲の glob を確かめ切れるか ([`Self::confinable`] の版で):
    /// glob のファイルを文字列のパスで読み得ず (展開した先の module の束縛も変える)、範囲と祖先の `mod` の宣言と
    /// 中身に属性マクロが付いていない。
    fn confines(&self, path: &str, scope: &[String]) -> bool {
        !self.included.contains(&path.to_lowercase())
            && !(0..=scope.len()).any(|depth| self.attributed.contains(&scope[..depth]))
    }

    /// crate root から module `module` までの範囲の鍵を作り、範囲の印の子へのつながりを覚える (Issue #381)。
    fn scope_chain(&mut self, module: &[String]) -> blake3::Hash {
        module
            .iter()
            .fold(root_scope_key(), |key, name| self.scope_child(&key, name))
    }

    /// 鍵 `parent` の module の子 `name` の範囲の鍵を作り、範囲の印の子へのつながりを覚える (Issue #381)。
    fn scope_child(&mut self, parent: &blake3::Hash, name: &str) -> blake3::Hash {
        let child = child_scope_key(parent, name);
        self.scope_children
            .entry(glob_scope_marker(parent))
            .or_default()
            .insert(glob_scope_marker(&child));
        child
    }
}

/// 全ファイルを読んだ後、旧新の片側で置き場が不明な glob や自由関数を package 全体の名前に戻す。
fn confine(old: &mut Snapshot, new: &mut Snapshot, library: Option<&LibraryVersions<'_>>) {
    let scopes: BTreeSet<(String, Vec<String>)> = [&*old, &*new]
        .into_iter()
        .flat_map(|snapshot| {
            snapshot.glob_scopes().chain(
                snapshot
                    .local_functions
                    .keys()
                    .map(|(path, scope)| (path.as_str(), scope)),
            )
        })
        .map(|(path, scope)| (path.to_owned(), scope.clone()))
        .collect();
    if scopes.is_empty() {
        return;
    }
    let placements = [
        library.map(|library| library.old.placements()),
        library.map(|library| library.new.placements()),
    ];
    let confinable = old.confinable(placements[0]) && new.confinable(placements[1]);
    let unconfined: BTreeSet<(String, Vec<String>)> = scopes
        .into_iter()
        .filter(|(path, scope)| {
            !(confinable && old.confines(path, scope) && new.confines(path, scope))
        })
        .collect();
    for snapshot in [old, new] {
        for (scope, bindings) in std::mem::take(&mut snapshot.local_functions) {
            if unconfined.contains(&scope) {
                for (name, key) in bindings {
                    snapshot.scope_children.entry(name).or_default().insert(key);
                }
            }
        }
        for ((path, ..), declarations) in &mut snapshot.declarations {
            for declaration in declarations {
                if declaration
                    .glob_scope
                    .as_ref()
                    .is_some_and(|scope| unconfined.contains(&(path.clone(), scope.clone())))
                {
                    declaration.bound_names.insert(UNKNOWN_IMPORTS.to_owned());
                    // glob の束縛名の印を package 全体の印に替えたので、束縛の経路でも狭めない (Issue #683)。
                    declaration.routes = None;
                }
            }
        }
    }
}

/// `_` (名前のない定数・`as _` の束縛) は名前で項目を指さないので、変化の名前にしない (Issue #685)。関連項目の
/// 名前の形 ([`member_name`]) も同じ。
fn unnamed(name: &str) -> bool {
    matches!(name, "_" | "._")
}

/// 名前 `name` の、有る条件 `conditions` での変化 (元の種類 `functions`) を覚える。
fn remember(
    changes: &mut ChangedNames,
    name: &str,
    conditions: &[AvailabilityAttr],
    functions: &Functions,
) {
    remember_within(changes, name, conditions, functions, None, true);
}

/// [`remember`] の、変化が届き得る module の範囲 `within` (範囲と子孫。None なら crate 全体) を限るもの (Issue #697)。
/// 同じ条件の分岐は 1 つにし、種類と範囲を合わせる。
fn remember_within(
    changes: &mut ChangedNames,
    name: &str,
    conditions: &[AvailabilityAttr],
    functions: &Functions,
    within: Option<&[String]>,
    item_macros: bool,
) {
    if unnamed(name) {
        return;
    }
    let branches = changes.entry(name.to_owned()).or_default();
    match branches
        .iter_mut()
        .find(|known| *known.conditions == *conditions && known.item_macros == item_macros)
    {
        Some(known) => {
            known.functions = known.functions.merge(functions);
            known.within = known.within.take().zip(within).map(|(mut scopes, scope)| {
                scopes.insert(scope.to_vec());
                scopes
            });
        }
        None => branches.push(Branch {
            conditions: conditions.into(),
            functions: functions.clone(),
            within: within.map(|scope| BTreeSet::from([scope.to_vec()])),
            item_macros,
        }),
    }
}

/// 有る条件 `a` と `b` の両方が成り立つ条件 (Issue #687)。片方が空ならもう片方をそのまま使い、両方あれば鍵の
/// 順にそろえて重複を除く (伝播の輪をめぐっても条件が伸び続けない)。
fn conjunction(a: &[AvailabilityAttr], b: &[AvailabilityAttr]) -> Vec<AvailabilityAttr> {
    if a.is_empty() {
        return b.to_vec();
    }
    if b.is_empty() {
        return a.to_vec();
    }
    let mut all: Vec<_> = a.iter().chain(b).cloned().collect();
    all.sort_by(|left, right| {
        left.key
            .cmp(&right.key)
            .then_with(|| left.shown.cmp(&right.shown))
    });
    all.dedup();
    all
}

/// 名前 `names` を、有る条件 `conditions` と元の種類 `functions` の変化として覚える。
fn remember_names<'d>(
    changes: &mut ChangedNames,
    names: impl IntoIterator<Item = &'d String>,
    conditions: &[AvailabilityAttr],
    functions: &Functions,
) {
    for name in names {
        remember(changes, name, conditions, functions);
    }
}

/// 宣言の名前の変化を、項目マクロの見えない生成項目にまで広げる範囲。
#[derive(Clone, Copy)]
enum MacroReach<'a> {
    Any,
    Within(&'a [String]),
    None,
}

impl MacroReach<'_> {
    /// 可視範囲 `within` の名前の変化を覚える範囲と、生成項目にまで広げるかの組ごとに `remember` を呼ぶ。通常の名前は
    /// 解決できない修飾パスや属性マクロにも伝える。生成項目に広げる経路では、非公開関数の名前をその可視範囲に
    /// 限り、同名のトークンだけから module 全体を変化にしない。
    fn each(self, within: Option<&[String]>, mut remember: impl FnMut(Option<&[String]>, bool)) {
        match self {
            MacroReach::Within(scope) => {
                remember(within, false);
                remember(Some(scope), true);
            }
            MacroReach::Any => remember(within, true),
            MacroReach::None => remember(within, false),
        }
    }
}

/// 名前 `name` の変化が届いた宣言 `declaration` の、変化に入れる名前。届いた宣言のトークンは変わらない (変わった
/// 宣言は起点として別に覚える)。use 宣言に取り込む module か項目の名前の変化が届いたときは、その名前を通る
/// 束縛 ([`ImportBindings::routes`]) だけが変わる。置いたスコープの取り込みの印は入れない: 印を参照する同じ
/// スコープの宣言 (ほかの use 宣言と、範囲の glob も) の名前の解決は変わらない (Issue #683)。印の変化 (範囲の glob の
/// 変化など) が届いたときと、束縛の経路の分からない use 宣言とほかの宣言は、名前 ([`Declaration::names`]) を
/// 全て入れる。
///
/// use 宣言の変化は、置いた module のメソッドの解決の印と束縛の印にも入れる (Issue #697): 経路の名前で届いた
/// use 宣言は、その名前を通る束縛が trait を取り込み得るか glob ならメソッドの解決の印を、束縛の印を足す。取り込む
/// module のメソッドの解決の印・束縛の印で届いた glob は、置いた module の同じ印を入れる (`use super::*;` の連なり
/// にも伝わる)。置いた module の展開を確かめ切れない use 宣言は、印で届いたときに置いた module の取り込みの印と、
/// glob の束縛名の印 (範囲の印。外へ効き得る構成に届くかも確かめる。Issue #381) も入れる。
fn reached_names<'d>(declaration: &'d Declaration, name: &str) -> Vec<&'d String> {
    let Some(imports) = &declaration.imports else {
        return declaration.names().collect();
    };
    let unseen = imports
        .unseen
        .then(|| {
            imports.markers.iter().chain(
                declaration
                    .bound_names
                    .iter()
                    .filter(|bound| bound.starts_with('@')),
            )
        })
        .into_iter()
        .flatten();
    if name.starts_with(METHODS_SCOPE) || name == ANY_METHODS_SCOPE {
        return imports.methods.iter().chain(unseen).collect();
    }
    if name.starts_with(EXPORTS_SCOPE) || name == ANY_EXPORTS_SCOPE {
        return imports.exports.iter().chain(unseen).collect();
    }
    match &declaration.routes {
        Some(routes) if !name.starts_with('@') => {
            let routed: Vec<&String> = routes.get(name).into_iter().flatten().collect();
            if routed.is_empty() {
                return routed;
            }
            let methods = routed
                .iter()
                .any(|bound| bound.starts_with('@') || imports.may_be_trait(bound));
            routed
                .into_iter()
                .chain(&imports.exports)
                .chain(methods.then_some(&imports.methods).into_iter().flatten())
                .collect()
        }
        _ => declaration
            .names()
            .chain(&imports.methods)
            .chain(&imports.exports)
            .collect(),
    }
}

/// 名前 `references` のどれかが、有る条件 `conditions` と両立する分岐で変化したか。全ての出現が局所の値の束縛に
/// 解決する名前 `local_names` は、module `module` の宣言で局所の束縛を経ずに済む変化を受けない (Issue #682)。
/// 範囲の限られた use の束縛の変化は、範囲と子孫の外の module の宣言に届かない (Issue #697)。
fn affected(
    references: &BTreeSet<String>,
    local_names: &BTreeSet<String>,
    path_only: &BTreeSet<String>,
    module: Option<&[String]>,
    conditions: &[AvailabilityAttr],
    changes: &ChangedNames,
) -> bool {
    references.iter().any(|name| {
        changes.get(name).is_some_and(|branches| {
            let local = local_names.contains(name);
            branches.iter().any(|branch| {
                let combined: Vec<_> = conditions
                    .iter()
                    .chain(branch.conditions.iter())
                    .cloned()
                    .collect();
                !(path_only.contains(name) && branch.functions != Functions::No)
                    && !(local && branch.functions.bypasses(module))
                    && branch.reaches(module)
                    && !super::rust_availability::unsatisfiable(&combined)
            })
        })
    })
}

/// 変化を伝える先 (旧新の両方)。
struct Dependents<'s> {
    has_item_macros: bool,
    /// module の範囲の印 → 子の module の範囲の印 (Issue #381)。
    scope_children: BTreeMap<&'s str, BTreeSet<&'s str>>,
    /// 旧新の版。
    snapshots: [&'s Snapshot; 2],
    /// 名前とそれを参照する宣言 (伝える変化があるときにだけ作る)。
    graph: std::cell::OnceCell<propagation::Graph<'s>>,
}

impl<'s> Dependents<'s> {
    /// 旧新の版の宣言とそのファイル (旧新で同じものは 1 度だけ)。
    fn declarations(&self) -> impl Iterator<Item = (&'s str, &'s Declaration)> + use<'s> {
        self.snapshots.into_iter().flat_map(|snapshot| {
            snapshot
                .declarations
                .iter()
                .flat_map(|((path, ..), declarations)| {
                    declarations
                        .iter()
                        .map(move |declaration| (path.as_str(), declaration))
                })
        })
    }

    /// 変化 `changes` を、参照する宣言へ伝える。
    fn propagate(&self, changes: ChangedNames) -> propagation::Propagated {
        self.graph
            .get_or_init(|| propagation::Graph::new(self))
            .propagate(changes)
    }

    /// 非公開関数の束縛を一意に確かめた場合だけ、その可視範囲で生成項目に伝える。
    /// confine が置き場を確定できなかった関数には、名前から局所の鍵への辺がある。
    fn macro_reach<'d>(&self, declaration: &'d Declaration) -> MacroReach<'d> {
        if !self.has_item_macros
            || declaration.local_implementation.is_none()
            || self.scope_children.contains_key(declaration.name.as_str())
        {
            return MacroReach::Any;
        }
        declaration
            .function
            .as_ref()
            .filter(|function| function.visibility.is_none() && !function.opaque)
            .and_then(|function| function.module.as_deref())
            .map_or(MacroReach::Any, MacroReach::Within)
    }
    /// ファイル `path` の宣言 `declaration` を型が本体に依存しない関数として扱えるなら、その候補 (Issue #682)。
    /// 旧新のどちらの版の lib crate にも `impl Trait` の型別名・関連型を書いておらず、置いた module と祖先に
    /// 属性マクロが付かず、ファイルを文字列のパスで読み得ない ([`Snapshot::confines`]) ときだけ扱う。
    fn stable<'d>(&self, path: &str, declaration: &'d Declaration) -> Option<&'d Stable> {
        declaration.stable.as_ref().filter(|stable| {
            self.snapshots
                .iter()
                .all(|snapshot| !snapshot.opaque_aliases && snapshot.confines(path, &stable.module))
        })
    }

    /// ファイル `path` の宣言 `declaration` が、展開で項目を作り得ない関数なら、その置き場 (Issue #682)。関数と
    /// 囲む impl・trait に展開の見えない属性が付かず、置いた module が決まり、旧新の両方で module と祖先に属性
    /// マクロが付かず、ファイルを文字列のパスで読み得ない ([`Snapshot::confines`]) ときだけ扱う。
    fn function<'d>(&self, path: &str, declaration: &'d Declaration) -> Option<&'d FunctionPlace> {
        declaration.function.as_ref().filter(|place| {
            !place.opaque
                && place.module.as_ref().is_some_and(|module| {
                    self.snapshots
                        .iter()
                        .all(|snapshot| snapshot.confines(path, module))
                })
        })
    }

    /// 非公開の置き場や属性展開を確かめられなければ、値の名前空間しか変えないとは断定しない。
    fn non_function(&self, path: &str, declaration: &Declaration) -> Functions {
        if declaration.plain_value
            && declaration.place.as_deref().is_some_and(|place| {
                self.snapshots
                    .iter()
                    .all(|snapshot| snapshot.confines(path, place))
            })
        {
            Functions::Value
        } else {
            Functions::No
        }
    }

    fn reached(&self, path: &str, declaration: &Declaration) -> Functions {
        if self.function(path, declaration).is_some() {
            Functions::Contents
        } else {
            self.non_function(path, declaration)
        }
    }

    /// ファイル `path` の変わった宣言 `declaration` の変化が、局所の値の束縛を経ずに済む範囲 (Issue #682)。
    /// `counterpart` は、同じ鍵の宣言が旧新で 1 つずつのときのもう一方。名前と可視性と有る条件が変わらない関数は
    /// 中身だけの変化で、関連関数は追加・削除でも名前の解決に現れない。非公開の関数の追加・削除は、置いた module の
    /// 外では名指せない。ほか (公開の関数の追加・削除・可視性の変更、関数でない宣言) は局所の束縛を経て届き得る。
    fn functions(
        &self,
        path: &str,
        declaration: &Declaration,
        counterpart: Option<&Declaration>,
    ) -> Functions {
        let Some(place) = self.function(path, declaration) else {
            return self.non_function(path, declaration);
        };
        if place.associated {
            return Functions::Contents;
        }
        let contents = counterpart.is_some_and(|counterpart| {
            counterpart.conditions == declaration.conditions
                && self
                    .function(path, counterpart)
                    .is_some_and(|other| !other.associated && other.visibility == place.visibility)
        });
        match &place.module {
            _ if contents => Functions::Contents,
            Some(module) if place.visibility.is_none() => {
                Functions::Hidden(BTreeSet::from([module.clone()]))
            }
            _ => Functions::Value,
        }
    }
}

fn dependents<'s>(old: &'s Snapshot, new: &'s Snapshot) -> Dependents<'s> {
    let mut dependents = Dependents {
        has_item_macros: [old, new].into_iter().any(|snapshot| {
            let mut keys = snapshot.declarations.keys();
            keys.any(|(.., name)| name == ITEM_MACROS)
        }),
        scope_children: BTreeMap::new(),
        snapshots: [old, new],
        graph: std::cell::OnceCell::new(),
    };
    for (parent, children) in old.scope_children.iter().chain(&new.scope_children) {
        dependents
            .scope_children
            .entry(parent)
            .or_default()
            .extend(children.iter().map(String::as_str));
    }
    dependents
}

/// 範囲の glob の変化 (変化 `changes` の範囲の印) だけから伝播した変化と、そのうち意味の変わった項目の有る条件
/// (Issue #381)。範囲の glob と関係の無い変更が外へ効き得る構成に届いても、package 全体には戻さない。
fn glob_changes(dependents: &Dependents<'_>, changes: &ChangedNames) -> propagation::Propagated {
    let seeds = changes
        .iter()
        .filter(|(name, _)| name.starts_with(GLOB_SCOPE) || name.as_str() == ANY_GLOB_SCOPE)
        .map(|(name, branches)| {
            let branches = branches.iter().map(|branch| Branch {
                within: None,
                ..branch.clone()
            });
            (name.clone(), branches.collect())
        })
        .collect();
    dependents.propagate(seeds)
}

#[cfg(test)]
fn changed_names(old: &Snapshot, new: &Snapshot) -> ChangedNames {
    changed_names_with(old, new, &dependents(old, new))
}

/// 旧新の宣言を鍵の順に組にする。旧い版にだけ持つ、旧新で同じファイルの宣言 ([`Snapshot::share`]) は、新しい版の宣言と
/// しても渡す。
fn paired<'s>(
    old: &'s Snapshot,
    new: &'s Snapshot,
) -> impl Iterator<Item = (&'s Key, &'s [Declaration], &'s [Declaration])> {
    let unchanged = &new.unchanged;
    let mut olds = old.declarations.iter().peekable();
    let mut news = new.declarations.iter().peekable();
    std::iter::from_fn(move || {
        let order = match (olds.peek(), news.peek()) {
            (Some((old, _)), Some((new, _))) => old.cmp(new),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => return None,
        };
        let old = order.is_le().then(|| olds.next()).flatten();
        let new = order.is_ge().then(|| news.next()).flatten();
        let (key, _) = old.or(new)?;
        let shared = new.is_none() && unchanged.contains(&key.0);
        let declarations = |side: Option<(&Key, &'s Vec<Declaration>)>| {
            side.map_or(&[][..], |(_, declarations)| declarations.as_slice())
        };
        let new = if shared { old } else { new };
        Some((key, declarations(old), declarations(new)))
    })
}

fn changed_names_with(old: &Snapshot, new: &Snapshot, dependents: &Dependents<'_>) -> ChangedNames {
    let mut changes = ChangedNames::new();
    let mut direct = Vec::new();
    for (key, olds, news) in paired(old, new) {
        // 文面の変わらない宣言は変化の起点にならない。
        if olds.len() == news.len()
            && olds
                .iter()
                .zip(news)
                .all(|(before, after)| before.fingerprint == after.fingerprint)
        {
            continue;
        }
        // 文面の変わった use 宣言は、束縛ごとに比べる (Issue #697)。
        if key.2 == "use_declaration" {
            import_changes(olds, news, &mut changes);
            continue;
        }
        if let ([before], [after]) = (olds, news)
            && before.fingerprint != after.fingerprint
            && before.bound_names == after.bound_names
            && before.conditions == after.conditions
        {
            // 型が本体に依存しない関数の本体だけの変更は、ほかの宣言の型を変えない (Issue #682)。
            if let (Some(previous), Some(current)) = (
                dependents.stable(&key.0, before),
                dependents.stable(&key.0, after),
            ) && previous.header == current.header
                && previous.module == current.module
            {
                direct.push(after);
                continue;
            }
            // 可視性だけの変更は glob や解決できない名前には伝える。同じ module の
            // 関数に解決済みの呼び出しは専用の鍵を参照しており、従来の実装を呼ぶ。
            if before.local_implementation.is_some()
                && before.local_implementation == after.local_implementation
            {
                let functions = dependents
                    .functions(&key.0, before, Some(after))
                    .merge(&dependents.functions(&key.0, after, Some(before)));
                remember(&mut changes, &before.name, &before.conditions, &functions);
                continue;
            }
        }
        let fingerprints = |declarations: &[Declaration]| {
            let mut hashes: Vec<_> = declarations
                .iter()
                .map(|declaration| *declaration.fingerprint.as_bytes())
                .collect();
            hashes.sort();
            hashes
        };
        let before = fingerprints(olds);
        let after = fingerprints(news);
        if before != after {
            // 旧新で 1 つずつの宣言は、互いを同じ宣言の前後として比べる (Issue #682)。
            let counterpart = |declaration: &Declaration| match (olds, news) {
                ([previous], [current]) if std::ptr::eq(declaration, previous) => Some(current),
                ([previous], [current]) if std::ptr::eq(declaration, current) => Some(previous),
                _ => None,
            };
            for declaration in olds.iter().chain(news) {
                let hash = declaration.fingerprint.as_bytes();
                if before.iter().filter(|known| *known == hash).count()
                    != after.iter().filter(|known| *known == hash).count()
                {
                    let functions =
                        dependents.functions(&key.0, declaration, counterpart(declaration));
                    let macros = dependents.macro_reach(declaration);
                    for name in declaration.names() {
                        macros.each(declaration.name_scope(name), |within, item_macros| {
                            remember_within(
                                &mut changes,
                                name,
                                &declaration.conditions,
                                &functions,
                                within,
                                item_macros,
                            );
                        });
                    }
                }
            }
        }
    }
    // auto trait の impl の追加・削除・変更は、対象の型の auto trait を変える (Issue #687)。型の名前の変化として、
    // その型を含む宣言と、隠れた型に含み得る不透明な戻り値へ伝える。
    for auto_impl in auto_impl_changes(&old.auto_impls, &new.auto_impls) {
        remember(
            &mut changes,
            &auto_impl.target,
            &auto_impl.conditions,
            &Functions::No,
        );
    }
    if !changes.is_empty() {
        changes = dependents.propagate(changes).changes;
    }
    // 本体だけが変わった関数を直接参照する候補は残す。use の束縛や戻り値の型の変化としては広げない。
    for declaration in direct {
        for name in declaration.names() {
            remember(
                &mut changes,
                name,
                &declaration.conditions,
                &Functions::Contents,
            );
        }
    }
    changes
}

/// 置いたスコープの同じ use 宣言の旧新 `olds`・`news` の変化を覚えて伝える (Issue #697)。文面の変わった use 宣言
/// (指紋の数の違う宣言) の束縛を、識別 ([`ImportBinding::identity`]) と有る条件ごとに旧新で数え、数の違う束縛
/// (足した・消した・経路の変わった束縛) の名前 (束縛を名指せる module の範囲 [`Imports::within`] にだけ届ける) と、
/// 置いた module の束縛の印を入れる。その束縛が trait を取り込み得るか (消した束縛は旧い版で、足した束縛は新しい版で
/// 解く。[`classify_imports`]) glob なら、置いた module のメソッドの解決の印も入れる。同じものを取り込む束縛
/// (書き方を変えた・宣言の間を移った・付いた属性を変えた束縛) は変化にしない。束縛ごとに比べられない宣言
/// ([`Imports::comparable`]) があれば、今までどおり文面の変わった宣言の名前 (置いた module の取り込みの印と全ての
/// 束縛名) と、メソッドの解決の印と束縛の印を入れる。
fn import_changes(olds: &[Declaration], news: &[Declaration], changes: &mut ChangedNames) {
    // 指紋ごとの旧新の宣言の数。use 宣言の多いスコープ (glob を並べる module) でも、宣言の数に比例する手間で数える。
    let mut counts: HashMap<[u8; 32], [usize; 2]> = HashMap::new();
    for (side, declarations) in [olds, news].into_iter().enumerate() {
        for declaration in declarations {
            counts
                .entry(*declaration.fingerprint.as_bytes())
                .or_default()[side] += 1;
        }
    }
    let changed: [Vec<&Declaration>; 2] = [olds, news].map(|declarations| {
        declarations
            .iter()
            .filter(|declaration| {
                let [before, after] = counts[declaration.fingerprint.as_bytes()];
                before != after
            })
            .collect()
    });
    let comparable = changed.iter().flatten().all(|declaration| {
        declaration
            .imports
            .as_ref()
            .is_some_and(Imports::comparable)
    });
    if !comparable {
        for declaration in changed.iter().flatten() {
            let imports = declaration.imports.iter();
            let names = declaration
                .names()
                .chain(imports.flat_map(|imports| imports.methods.iter().chain(&imports.exports)));
            remember_names(changes, names, &declaration.conditions, &Functions::No);
        }
        return;
    }
    // 束縛 (識別と有る条件) ごとの、旧新の版の束縛。
    type Side<'d> = Vec<(&'d Declaration, &'d Imports, &'d ImportBinding)>;
    type BindingKey<'d> = (&'d str, Vec<(Vec<String>, String)>);
    let mut bindings: BTreeMap<BindingKey<'_>, [Side<'_>; 2]> = BTreeMap::new();
    for (side, declarations) in changed.iter().enumerate() {
        for declaration in declarations {
            let Some(imports) = &declaration.imports else {
                continue;
            };
            let conditions: Vec<_> = declaration
                .conditions
                .iter()
                .map(|condition| (condition.key.clone(), condition.shown.clone()))
                .collect();
            for binding in imports.bindings.iter().flatten() {
                bindings
                    .entry((binding.identity.as_str(), conditions.clone()))
                    .or_default()[side]
                    .push((declaration, imports, binding));
            }
        }
    }
    for [before, after] in bindings.into_values() {
        if before.len() == after.len() {
            continue;
        }
        for (declaration, imports, binding) in before.into_iter().chain(after) {
            let globs: Vec<&String> = match &binding.name {
                Some(name) if name == "_" => Vec::new(),
                // 束縛名は、束縛を名指せる module の範囲にだけ届ける。
                Some(name) => {
                    remember_within(
                        changes,
                        name,
                        &declaration.conditions,
                        &Functions::No,
                        imports.within(),
                        true,
                    );
                    Vec::new()
                }
                // glob は束縛名の印 (置き場で範囲に絞れなければ package 全体の印)。
                None => declaration
                    .bound_names
                    .iter()
                    .filter(|name| name.starts_with('@'))
                    .collect(),
            };
            let methods = binding
                .name
                .as_ref()
                .is_none_or(|name| imports.may_be_trait(name));
            remember_names(
                changes,
                globs
                    .into_iter()
                    .chain(&imports.exports)
                    .chain(methods.then_some(&imports.methods).into_iter().flatten()),
                &declaration.conditions,
                &Functions::No,
            );
        }
    }
}

/// 旧新の片方にだけある auto trait の impl (Issue #687)。対象の型・指紋・有る条件の同じ impl を旧新で 1 つずつ
/// 組にし、組にならないものを返す (同じ impl の数の違いも)。置いた位置は比べない (名前のない定数の本体から
/// module 直下へ移しても、対象の型の auto trait は変わらない)。
fn auto_impl_changes<'s>(old: &'s [AutoImpl], new: &'s [AutoImpl]) -> Vec<&'s AutoImpl> {
    let mut groups: BTreeMap<(&str, [u8; 32]), [Vec<&AutoImpl>; 2]> = BTreeMap::new();
    for (side, auto_impls) in [old, new].into_iter().enumerate() {
        for auto_impl in auto_impls {
            groups
                .entry((auto_impl.target.as_str(), *auto_impl.fingerprint.as_bytes()))
                .or_default()[side]
                .push(auto_impl);
        }
    }
    let mut changed = Vec::new();
    for [mut before, mut after] in groups.into_values() {
        before.retain(|previous| {
            match after
                .iter()
                .position(|current| current.conditions == previous.conditions)
            {
                Some(index) => {
                    after.swap_remove(index);
                    false
                }
                None => true,
            }
        });
        changed.extend(before);
        changed.extend(after);
    }
    changed
}

/// prelude の名前のうち、型と trait の名前 (言語の基本型と、標準の prelude の型・trait。Issue #696)。版の crate に
/// 束縛の無いこの名前を前の部分に書いた修飾パス (`u8::MAX`・`Vec::new`・`Default::default`) の後ろの名前は、関連
/// 項目を指す。
const PRELUDE_TYPES: [&str; 58] = [
    "bool",
    "char",
    "str",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f16",
    "f32",
    "f64",
    "f128",
    "Option",
    "Result",
    "Vec",
    "String",
    "Box",
    "Clone",
    "Copy",
    "Default",
    "Drop",
    "Eq",
    "Ord",
    "PartialEq",
    "PartialOrd",
    "From",
    "Into",
    "TryFrom",
    "TryInto",
    "AsRef",
    "AsMut",
    "ToOwned",
    "ToString",
    "Iterator",
    "IntoIterator",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Extend",
    "FromIterator",
    "Fn",
    "FnMut",
    "FnOnce",
    "AsyncFn",
    "AsyncFnMut",
    "AsyncFnOnce",
    "Send",
    "Sync",
    "Sized",
    "Unpin",
    "Future",
    "IntoFuture",
];

/// std・core の root の、安定した module の名前 (Issue #697)。`std::mem::take` のように、この module を crate の
/// 名前から書いた前の部分 ([`PrefixTypes::std_module`]) の後ろの名前は module の項目で、スコープの trait では解決
/// しない。安定した module は型に変わらない (互換を壊す) ので、名前で決まる。unstable の module は入れない (名前や
/// 形が変わり得る)。
const STD_MODULES: [&str; 64] = [
    "alloc",
    "any",
    "arch",
    "array",
    "ascii",
    "backtrace",
    "borrow",
    "boxed",
    "cell",
    "char",
    "clone",
    "cmp",
    "collections",
    "convert",
    "default",
    "env",
    "error",
    "f32",
    "f64",
    "ffi",
    "fmt",
    "fs",
    "future",
    "hash",
    "hint",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "io",
    "isize",
    "iter",
    "marker",
    "mem",
    "net",
    "num",
    "ops",
    "option",
    "os",
    "panic",
    "path",
    "pin",
    "prelude",
    "primitive",
    "process",
    "ptr",
    "range",
    "rc",
    "result",
    "slice",
    "str",
    "string",
    "sync",
    "task",
    "thread",
    "time",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "vec",
];

/// 束縛の候補 `candidate` が、項目を置き換え得る属性 (属性マクロなど。`derive` は数えない) の無い型 (構造体・
/// enum・union・trait) の定義か (Issue #696)。
fn type_definition(candidate: &Candidate) -> bool {
    candidate.definition.as_ref().is_some_and(|definition| {
        !definition.opaque
            && matches!(
                definition.kind,
                "struct_item" | "enum_item" | "union_item" | "trait_item"
            )
    })
}

/// 束縛の候補 `candidate` が、型の定義の候補がどの設定でもあれば効かない、解けない glob・prelude・item 位置の
/// マクロの候補か (Issue #696)。prelude は glob と明示の束縛に隠れる。解けない glob が同じ名前で別のものを
/// 指せば、使った所で曖昧としてコンパイルできない。マクロは、明示の束縛と同じ名前空間に同じ名前の項目を足せ
/// ない。glob で取り込んだ型を、マクロが展開した同じ名前の module が隠す形は見落とす (批評 A3 で受け入れた穴)。
fn hidden_by_definition(candidate: &Candidate) -> bool {
    matches!(
        &candidate.target,
        Target::Identity(identity)
            if ["prelude:", "glob:", "macros:"]
                .iter()
                .any(|prefix| identity.starts_with(prefix))
    )
}

/// 版の crate で開いた module のファイルと、それを置く設定 (Issue #696)。
#[derive(Clone)]
struct PlacedFile {
    file: super::rust_dependencies::File,
    /// crate root から `mod` をたどる条件の枝 (たどれなければ条件の無い枝 1 つ)。
    placements: Vec<Vec<String>>,
}

/// 版の crate での、修飾パスの前の部分が型かの判定 (Issue #696)。開いたファイルと置く設定、prelude の名前の判定を
/// 覚える。
struct PrefixTypes<'v, 'a> {
    version: &'v CrateVersion<'a>,
    /// extern prelude に入り得る crate の名前 (manifest を読めなければ None)。
    externs: Option<&'v HashSet<String>>,
    /// manifest の依存の名前 (manifest を読めなければ None)。std・core の名前を別の crate に付け得るかを決める
    /// (Issue #697)。
    dependencies: Option<&'v HashSet<String>>,
    /// パスごとの、開いたファイルと置く設定。この版の module のファイルとして開けなければ None。
    files: HashMap<String, Option<PlacedFile>>,
    /// prelude の名前ごとの、crate root で引いても prelude の候補だけか ([`Self::root_prelude`])。
    prelude: HashMap<String, bool>,
}

impl<'v, 'a> PrefixTypes<'v, 'a> {
    fn new(
        version: &'v CrateVersion<'a>,
        externs: Option<&'v HashSet<String>>,
        dependencies: Option<&'v HashSet<String>>,
    ) -> Self {
        Self {
            version,
            externs,
            dependencies,
            files: HashMap::new(),
            prelude: HashMap::new(),
        }
    }

    /// ファイル `path` の inline module の経路 `scope` で、経路 `prefix` (`crate`・`self`・`super` も) が型 (構造体・
    /// enum・union・trait・型別名か、prelude の型と trait) にだけ解けるか。解けないか、ほかの候補 (module・外の
    /// crate・外の glob・マクロ・項目を置き換え得る属性の付いた項目など) があれば偽。ファイルを置くどの設定とも
    /// 両立しない候補は数えない。置き換え得る属性の無い型の定義の候補が、ファイルを置く全ての設定を覆えば
    /// ([`candidates_cover`])、解けない glob・prelude・マクロの候補 ([`hidden_by_definition`]) も数えない。
    /// resolver は `derive` の付いた定義にも、明示の束縛の無い設定の候補としてそれらを足す (`derive` は型を
    /// 消さない)。
    fn is_type(&mut self, path: &str, scope: &[String], prefix: &[String]) -> bool {
        let version = self.version;
        let Some(PlacedFile { file, placements }) = self.placed(path) else {
            return false;
        };
        let resolver = Resolver::new(Some(version as &dyn CrateFiles), file.clone(), None, None);
        let Some(candidates) = resolver.resolve_type_path(&file, scope, prefix) else {
            return false;
        };
        // ファイルを置くどの設定とも両立しない候補は効かない。出現の宣言の有る条件は見ない (置く設定の全てで
        // 確かめるので、宣言の有る設定より広い)。
        let own: &[AvailabilityAttr] = &[];
        let candidates = candidates_in_context(Some(own), &placements, candidates);
        let definitions: Vec<Candidate> = candidates
            .iter()
            .filter(|candidate| type_definition(candidate))
            .cloned()
            .collect();
        let covered =
            !definitions.is_empty() && candidates_cover(Some(own), &placements, &definitions);
        !candidates.is_empty()
            && candidates.iter().all(|candidate| {
                (covered && hidden_by_definition(candidate)) || self.candidate_type(candidate)
            })
    }

    /// ファイル `path` を、この版の module のファイルとして開いたものと置く設定 (開けなければ None)。
    fn placed(&mut self, path: &str) -> Option<PlacedFile> {
        let version = self.version;
        self.files
            .entry(path.to_owned())
            .or_insert_with(|| match version.open_file(path) {
                Opened::File(file) => {
                    let placements =
                        Resolver::new(Some(version as &dyn CrateFiles), file.clone(), None, None)
                            .placement_branches(&file)
                            .unwrap_or_else(|| vec![Vec::new()]);
                    Some(PlacedFile { file, placements })
                }
                Opened::Unparsed(_) | Opened::Unknown => None,
            })
            .clone()
    }

    /// ファイル `path` の inline module の経路 `scope` で、経路 `prefix` が module (項目を置き換え得る属性の付かない
    /// もの) にだけ解けるか (Issue #697)。module の後ろの名前は module の項目で、スコープの trait では解決しない。
    /// crate の中の module のほか、std・core の crate と module ([`Self::std_module`]) も module とする。解けないか、
    /// ほかの候補 (型・外の crate の経路・解けない glob など) があれば偽。ファイルを置くどの設定とも両立しない候補は
    /// 数えない。
    fn is_module(&mut self, path: &str, scope: &[String], prefix: &[String]) -> bool {
        let version = self.version;
        let Some(PlacedFile { file, placements }) = self.placed(path) else {
            return false;
        };
        let resolver = Resolver::new(Some(version as &dyn CrateFiles), file.clone(), None, None);
        if self.std_module(&resolver, &file, scope, prefix) {
            return true;
        }
        let Some(candidates) = resolver.resolve_type_path(&file, scope, prefix) else {
            return false;
        };
        let own: &[AvailabilityAttr] = &[];
        let candidates = candidates_in_context(Some(own), &placements, candidates);
        !candidates.is_empty()
            && candidates.iter().all(|candidate| {
                matches!(candidate.target, Target::Module(_)) && candidate.replaceable.is_empty()
            })
    }

    /// ファイル `file` の inline module の経路 `scope` で、経路 `prefix` が std・core の crate (`std`) か、その安定した
    /// module ([`STD_MODULES`]) を crate の名前から書いたもの (`std::mem`) か (Issue #697)。crate の名前が、その
    /// スコープで prelude の候補だけに解け ([`prelude_only`]。同じ名前の束縛・glob・マクロが無く、extern prelude の
    /// crate を指す)、crate root でも prelude の候補だけに解け (root の `extern crate … as std;` が extern prelude の
    /// 名前を付け替えない)、manifest の依存の名前でもない (sysroot の crate のまま) ときだけ真。
    fn std_module(
        &mut self,
        resolver: &Resolver<'_>,
        file: &super::rust_dependencies::File,
        scope: &[String],
        prefix: &[String],
    ) -> bool {
        let (krate, module) = match prefix {
            [krate] => (krate, None),
            [krate, module] => (krate, Some(module)),
            _ => return false,
        };
        matches!(krate.as_str(), "std" | "core")
            && module.is_none_or(|module| STD_MODULES.contains(&module.as_str()))
            && self
                .dependencies
                .is_some_and(|dependencies| !dependencies.contains(krate))
            && prelude_only(resolver, file, scope, krate)
            && self.root_prelude(krate)
    }

    /// 束縛の候補 `candidate` が型か。項目は、置き換え得る属性の無い構造体・enum・union・trait
    /// ([`type_definition`])。型別名は、置き換え得る属性の無いもの。
    fn candidate_type(&mut self, candidate: &Candidate) -> bool {
        if candidate.definition.is_some() {
            return type_definition(candidate);
        }
        match &candidate.target {
            Target::Identity(identity) if identity.starts_with("alias:") => {
                candidate.replaceable.is_empty()
            }
            Target::Identity(identity) => identity
                .strip_prefix("prelude:")
                .is_some_and(|name| self.prelude_type(name)),
            Target::Module(_) => false,
        }
    }

    /// prelude の名前 `name` が、型か trait の名前 ([`PRELUDE_TYPES`]) のままか。extern prelude の crate の名前
    /// (manifest の依存と、crate root の `extern crate … as name;`) は prelude の名前を隠すので、どちらにも無いと
    /// 確かめられるときだけ真。
    fn prelude_type(&mut self, name: &str) -> bool {
        PRELUDE_TYPES.contains(&name)
            && self.externs.is_some_and(|externs| !externs.contains(name))
            && self.root_prelude(name)
    }

    /// crate root で名前 `name` を引いても prelude の候補だけか。そうなら、root に同じ名前の束縛 (`extern crate`・
    /// `use`・宣言・glob・マクロ) は無い。root を開けなければ偽。
    fn root_prelude(&mut self, name: &str) -> bool {
        if let Some(&known) = self.prelude.get(name) {
            return known;
        }
        let version = self.version;
        let known = match version.root() {
            Opened::File(root) => {
                let resolver =
                    Resolver::new(Some(version as &dyn CrateFiles), root.clone(), None, None);
                prelude_only(&resolver, &root, &[], name)
            }
            Opened::Unparsed(_) | Opened::Unknown => false,
        };
        self.prelude.insert(name.to_owned(), known);
        known
    }
}

/// ファイル `file` の inline module の経路 `scope` で、名前 `name` (型の名前空間) が prelude の候補だけに解けるか
/// (同じ名前の束縛・解けない glob・item 位置のマクロが無いか)。
fn prelude_only(
    resolver: &Resolver<'_>,
    file: &super::rust_dependencies::File,
    scope: &[String],
    name: &str,
) -> bool {
    let prelude = Target::Identity(format!("prelude:{name}"));
    resolver
        .resolve_type_path(file, scope, &[name.to_owned()])
        .is_some_and(|candidates| {
            matches!(candidates.as_slice(), [candidate] if candidate.target == prelude)
        })
}

/// 前の部分を後から解く修飾パス `P::X` ([`Qualified`]) を、package の旧新の版の crate で解いて名前にする
/// (Issue #696)。`P` が型 ([`PrefixTypes::is_type`]) とファイルを読んだ全ての版で確かめられれば `X` を関連項目の
/// 名前 ([`member_name`]) に、ほか (module・外の crate・解けない・版の crate を開けない) は名前 (`X`) にする。
/// 旧新のどちらかの版で型と言えない `P` の後ろの名前は、自由な項目も指し得る。`P` が module
/// ([`PrefixTypes::is_module`]) と全ての版で確かめられなければ、`X` はスコープの trait の関連項目にも解決し得るので、
/// 宣言を置いた module のメソッドの解決の印 ([`Declaration::method_markers`]) も参照に足す (Issue #697)。`library` は
/// 旧新の lib crate (開けなければ None)、`externs` は extern prelude に入り得る crate の名前、`dependencies` は
/// manifest の依存の名前 (どちらも manifest を読めなければ None)。
fn resolve_qualified(
    old: &mut Snapshot,
    new: &mut Snapshot,
    library: Option<&LibraryVersions<'_>>,
    externs: Option<&HashSet<String>>,
    dependencies: Option<&HashSet<String>>,
) {
    // (ファイル, inline module の経路, 前の部分) ごとの、型に解けるかと module に解けるか (Issue #697)。
    type PrefixPlace = (String, Vec<String>, MemberReceiver);
    let mut types: HashMap<PrefixPlace, (bool, bool)> = HashMap::new();
    let mut element_methods = HashMap::<String, [bool; 2]>::new();
    for snapshot in [&*old, &*new] {
        for ((path, ..), declarations) in &snapshot.declarations {
            for declaration in declarations {
                let public = declaration
                    .public
                    .iter()
                    .flat_map(|public| &public.qualified);
                for qualified in declaration
                    .qualified
                    .iter()
                    .chain(&declaration.body_qualified)
                    .chain(public)
                {
                    if let MemberReceiver::IteratorElement(element) = &qualified.prefix {
                        element_methods
                            .entry(receivers::method_key(path, element, &qualified.name))
                            .or_default();
                    }
                    types
                        .entry((
                            path.clone(),
                            qualified.scope.clone(),
                            qualified.prefix.clone(),
                        ))
                        .or_insert((false, false));
                }
            }
        }
    }
    // 旧新の両方で同じ型の inherent メソッドが呼べる場合だけ、所有型の鍵で照合する。
    if !element_methods.is_empty() {
        for (_, olds, news) in paired(old, new) {
            for (index, declarations) in [olds, news].into_iter().enumerate() {
                for key in declarations
                    .iter()
                    .flat_map(|declaration| &declaration.bound_names)
                {
                    if let Some(versions) = element_methods.get_mut(key) {
                        versions[index] = true;
                    }
                }
            }
        }
    }
    if let Some(library) = library {
        let closed_receivers = types
            .keys()
            .any(|(_, _, prefix)| !matches!(prefix, MemberReceiver::Path(_)))
            && [(&*old, &library.old), (&*new, &library.new)]
                .into_iter()
                .all(|(snapshot, version)| {
                    snapshot.confinable(Some(version.placements()))
                        && snapshot.included.is_empty()
                        && !snapshot.transmitters.iter().any(|t| t.opaque)
                });
        let mut versions = [
            (
                PrefixTypes::new(&library.old, externs, dependencies),
                &old.added,
            ),
            (
                PrefixTypes::new(&library.new, externs, dependencies),
                &new.added,
            ),
        ];
        for ((path, scope, prefix), (typed, module)) in &mut types {
            let mut read = false;
            let mut all = true;
            let mut modules = true;
            for (version, added) in &mut versions {
                if added.contains(path) {
                    read = true;
                    match prefix {
                        MemberReceiver::Path(segments) => {
                            all = all && version.is_type(path, scope, segments);
                            modules = modules && version.is_module(path, scope, segments);
                        }
                        MemberReceiver::TupleVecField | MemberReceiver::IteratorElement(_) => {
                            all = all && closed_receivers && version.is_prelude_vec(path, scope);
                            modules = false;
                        }
                    }
                }
            }
            *typed = read && all;
            *module = read && modules;
        }
    }
    // 型に解けた後ろの名前は関連項目の名前にする。module と確かめられない前の部分の後ろの名前は、スコープの trait の
    // 関連項目にも解決し得るので、置いた module のメソッドの解決の印も同じ参照に足す (Issue #697)。
    let resolve = |path: &str,
                   qualified: BTreeSet<Qualified>,
                   markers: &BTreeSet<String>,
                   references: &mut BTreeSet<String>| {
        for qualified in qualified {
            let place = (
                path.to_owned(),
                qualified.scope.clone(),
                qualified.prefix.clone(),
            );
            let (typed, module) = types.get(&place).copied().unwrap_or((false, false));
            if !module {
                references.extend(markers.iter().cloned());
            }
            if let MemberReceiver::IteratorElement(element) = &qualified.prefix {
                let key = receivers::method_key(path, element, &qualified.name);
                let uncertain = [qualified.name.as_str(), "iter", "filter", "map"]
                    .into_iter()
                    .any(|name| {
                        old.other_members.contains(name) || new.other_members.contains(name)
                    });
                if typed && !uncertain && element_methods.get(&key) == Some(&[true, true]) {
                    references.insert(key);
                    references.insert(element.clone());
                } else {
                    references.insert(member_name(&qualified.name));
                }
            } else if qualified.prefix == MemberReceiver::TupleVecField {
                // 標準 Vec とその deref 先のスライスには、別の構造体の inherent メソッドは届かない。
                if !typed
                    || old.other_members.contains(&qualified.name)
                    || new.other_members.contains(&qualified.name)
                {
                    references.insert(member_name(&qualified.name));
                }
            } else if typed {
                references.insert(member_name(&qualified.name));
            } else {
                references.insert(qualified.name);
            }
        }
    };
    for snapshot in [&mut old.declarations, &mut new.declarations] {
        for ((path, ..), declarations) in snapshot {
            for declaration in declarations {
                let markers = &declaration.method_markers;
                resolve(
                    path,
                    std::mem::take(&mut declaration.qualified),
                    markers,
                    &mut declaration.references,
                );
                resolve(
                    path,
                    std::mem::take(&mut declaration.body_qualified),
                    markers,
                    &mut declaration.body_references,
                );
                if let Some(public) = &mut declaration.public {
                    resolve(
                        path,
                        std::mem::take(&mut public.qualified),
                        markers,
                        &mut public.references,
                    );
                }
            }
        }
    }
}

/// use 宣言の束縛を、それぞれの版の crate で解いて決める (Issue #697)。束縛名ごとに、型の名前空間で trait を取り込み
/// 得るか ([`Imports::traits`]。[`may_be_trait`]) を決める。解けない束縛名は trait を取り込み得るとする。経路の先頭の
/// 名前が外の crate だけに解け ([`outside_crate`])、extern prelude に入り得る crate の名前 (`externs`) でもある束縛は、
/// 経路 ([`Declaration::routes`]) を先頭の名前だけにする (crate の名前の変化は外の crate の中の名前を変えない。版ごとに
/// 解くので、片方の版で先頭の名前が crate の中を指せば、その版の宣言は経路の全ての名前で届く。`extern crate self as
/// name;` の `name` は resolver では外の crate に見えるが、依存の名前でないので経路を残す)。glob を含む use 宣言は、
/// 取り込む module のメソッドの解決の印と束縛の印を参照する (取り込む module の変化を、置いた module のメソッドの解決に
/// 伝える)。外の crate への glob と enum の glob は参照しない (外の crate は差分で変わらず、enum の変化は名前で届く)。
/// 先の分からない glob は、置き場の分からない宣言の印を参照する。置いた module が 1 つに決まり、版の crate で
/// そのファイルを同じ module として開け、package `package` の lib target の edition が 2018 以降と決まる版でだけ
/// 解く (resolver は use の経路を 2018 以降の読み方で解く。2015 の経路は crate root から読む)。解かない版は、全ての
/// 束縛名を trait を取り込み得るとし、経路の全ての名前で届け、glob は置き場の分からない宣言の印を参照する。
/// `library` は旧新の lib crate (開けなければ None)、`externs` は extern prelude に入り得る crate の名前 (manifest を
/// 読めなければ None で、経路を縮めない)。
fn classify_imports(
    old: &mut Snapshot,
    new: &mut Snapshot,
    library: Option<&LibraryVersions<'_>>,
    package: &str,
    externs: Option<&HashSet<String>>,
) {
    for (snapshot, version) in [
        (old, library.map(|library| &library.old)),
        (new, library.map(|library| &library.new)),
    ] {
        // resolver は use の経路を 2018 以降の読み方で解くので、edition が 2018 以降と決まる版でだけ解く。
        let version = version.filter(|version| {
            version.edition(package) == Some(crate::engine::rust_edition::RustEdition::E2018OrLater)
        });
        let known_placements =
            version.is_some_and(|version| snapshot.confinable(Some(version.placements())));
        // ファイルごとの、版の crate で開いたファイルとそこから解く resolver と、ファイルを置く設定 (たどれなければ
        // 条件の無い枝 1 つ)。use 宣言ごとに作り直さない。
        type FileResolver<'v> = (super::rust_dependencies::File, Resolver<'v>);
        let mut files: HashMap<String, Option<FileResolver<'_>>> = HashMap::new();
        let mut placements: HashMap<String, Vec<Vec<String>>> = HashMap::new();
        // `::` で始まる経路の先頭の名前を引く crate root (crate root の crate の中の束縛に解ける名前は縮めない)。
        let root = version.and_then(|version| match version.root() {
            Opened::File(root) => Some((
                Resolver::new(Some(version as &dyn CrateFiles), root.clone(), None, None),
                root,
            )),
            Opened::Unparsed(_) | Opened::Unknown => None,
        });
        // crate root が、derive の補助の属性の名前をほかの属性マクロに当て得ないか (束縛の先の構造体に付いた補助の
        // 属性を、項目を置き換えないものと決める)。
        let helpers = root
            .as_ref()
            .is_some_and(|(_, root)| root.keeps_attribute_names());
        for ((path, ..), declarations) in &mut snapshot.declarations {
            for declaration in declarations {
                let Some(imports) = &mut declaration.imports else {
                    continue;
                };
                let opened = match version {
                    Some(version) => files
                        .entry(path.clone())
                        .or_insert_with(|| match version.open_file(path) {
                            Opened::File(file) => Some((
                                file.clone(),
                                Resolver::new(Some(version as &dyn CrateFiles), file, None, None),
                            )),
                            Opened::Unparsed(_) | Opened::Unknown => None,
                        })
                        .as_ref(),
                    None => None,
                };
                // 置いた module と、版の crate で開いたファイルの module が同じときだけ解く。
                let opened = opened.filter(|(file, _)| {
                    imports.module.as_ref().is_some_and(|module| {
                        file.file_module().is_some_and(|file_module| {
                            file_module.iter().chain(&imports.scope).eq(module.iter())
                        })
                    })
                });
                // 匿名の取り込みには引ける束縛名が無い。extern prelude の crate を直接指すと確かめた
                // 経路だけを絞る。root の `extern crate self as std` も同名の束縛に含める。
                let external_unnamed = |binding: &ImportBinding| {
                    let Some((file, resolver)) = opened else {
                        return false;
                    };
                    let Some(first) = binding.route.first() else {
                        return false;
                    };
                    known_placements
                        && !imports.opaque
                        && !imports.unseen
                        && binding.origin != UsePathOrigin::Anchored
                        && externs.is_some_and(|names| names.contains(first))
                        && (binding.origin == UsePathOrigin::Global
                            || prelude_only(resolver, file, &imports.scope, first))
                        && root.as_ref().is_some_and(|(resolver, file)| {
                            prelude_only(resolver, file, &[], first)
                        })
                };
                if imports.bindings.iter().flatten().any(|binding| {
                    binding.name.as_deref() == Some("_") && !external_unnamed(binding)
                }) {
                    // 配置や展開が不明な匿名 import は、経路に書かれた名前だけで依存を除外しない。
                    if !known_placements || imports.unseen {
                        declaration.path_only.clear();
                    }
                    declaration.bound_names.insert(UNKNOWN_IMPORTS.to_owned());
                    declaration.routes = None;
                    imports.bindings = None;
                }
                if let (Some((file, resolver)), Some(bindings)) = (opened, &imports.bindings) {
                    let placements: &[Vec<String>] =
                        placements.entry(path.clone()).or_insert_with(|| {
                            resolver
                                .placement_branches(file)
                                .unwrap_or_else(|| vec![Vec::new()])
                        });
                    // 束縛が trait を取り込み得るか、同じスコープの glob が同じ名前の trait を持ち込み得る束縛名。名前の
                    // 束縛は同じ名前の glob の束縛を隠し、rustc は勝った束縛からスコープの trait を集めるので、名前の
                    // 束縛の追加・削除は、glob の trait をメソッドの解決から外し、戻す (束縛自身は trait でなくても)。
                    let trait_like = |candidates: Option<Vec<Candidate>>| {
                        candidates
                            .is_none_or(|candidates| may_be_trait(candidates, placements, helpers))
                    };
                    let traits = bindings
                        .iter()
                        .filter_map(|binding| binding.name.as_ref())
                        .filter(|name| {
                            *name == "_"
                                || trait_like(resolver.resolve_type_binding(
                                    file,
                                    &imports.scope,
                                    name,
                                ))
                                || trait_like(resolver.resolve_type_glob_name(
                                    file,
                                    &imports.scope,
                                    name,
                                ))
                        })
                        .cloned()
                        .collect();
                    imports.traits = Some(traits);
                    // 外の crate から始まる経路 (`std::fmt::Write`・`::serde::Serialize`) の束縛は、crate の変化で
                    // 先頭の名前のほかの経路の名前が変わっても変わらない (外の crate の中の名前を引く)。経路は先頭の
                    // 名前だけにする。
                    if let Some(routes) = &mut declaration.routes {
                        let mut rebuilt: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                        for binding in bindings {
                            let outside = binding.route.first().is_some_and(|first| {
                                // extern prelude に入り得る crate の名前でなければ、外の crate と決めない。
                                if !externs.is_some_and(|externs| externs.contains(first)) {
                                    return false;
                                }
                                let first = std::slice::from_ref(first);
                                match binding.origin {
                                    UsePathOrigin::Anchored => false,
                                    UsePathOrigin::Bare => outside_crate(
                                        resolver.resolve_type_path(file, &imports.scope, first),
                                    ),
                                    UsePathOrigin::Global => {
                                        root.as_ref().is_some_and(|(resolver, root)| {
                                            outside_crate(resolver.resolve_type_path(
                                                root,
                                                &[],
                                                first,
                                            ))
                                        })
                                    }
                                }
                            });
                            let route = if outside {
                                &binding.route[..1]
                            } else {
                                &binding.route[..]
                            };
                            for segment in route {
                                rebuilt
                                    .entry(segment.clone())
                                    .or_default()
                                    .extend(binding.bound.iter().cloned());
                            }
                        }
                        *routes = rebuilt;
                    }
                }
                if !imports.globs {
                    continue;
                }
                // 宣言の glob ごとに、その先だけを引く (スコープの glob をまとめて引くと、glob の多いスコープで宣言の
                // 数との積になる)。束縛を展開できない宣言は、スコープの glob の先をまとめて引く。
                let mut references = BTreeSet::new();
                match (opened, &imports.bindings) {
                    (Some((file, resolver)), Some(bindings)) => {
                        for binding in bindings.iter().filter(|binding| binding.name.is_none()) {
                            let targets = resolver.glob_targets_of(
                                file,
                                &imports.scope,
                                &binding.route,
                                binding.origin,
                            );
                            glob_target_markers(targets.as_deref(), &mut references);
                        }
                    }
                    (Some((file, resolver)), None) => {
                        let targets = resolver.glob_targets(file, &imports.scope);
                        glob_target_markers(targets.as_deref(), &mut references);
                    }
                    (None, _) => glob_target_markers(None, &mut references),
                }
                declaration.references.extend(references);
            }
        }
    }
}

/// glob の先 `targets` の、メソッドの解決の印と束縛の印を `references` に足す (Issue #697)。先の module ごとの印に
/// し、外の crate・`::` の経路・項目 (enum) の先は足さない (外の crate は差分で変わらず、enum の変化は名前で届く)。
/// 先が分からなければ (None・ファイルの module の分からない先・ほかの識別)、置き場の分からない宣言の印を足す。
fn glob_target_markers(targets: Option<&[Target]>, references: &mut BTreeSet<String>) {
    let unknown = |references: &mut BTreeSet<String>| {
        references.insert(ANY_METHODS_SCOPE.to_owned());
        references.insert(ANY_EXPORTS_SCOPE.to_owned());
    };
    let Some(targets) = targets else {
        unknown(references);
        return;
    };
    for target in targets {
        match target {
            Target::Module(module) => match module.file.file_module() {
                Some(file_module) => {
                    let mut path = file_module.to_vec();
                    path.extend(module.scope.iter().cloned());
                    let key = module_key(&path).to_hex();
                    references.insert(format!("{METHODS_SCOPE}{key}"));
                    references.insert(format!("{EXPORTS_SCOPE}{key}"));
                }
                None => unknown(references),
            },
            Target::Identity(identity)
                if ["extern:", "global:", "item:"]
                    .iter()
                    .any(|prefix| identity.starts_with(prefix)) => {}
            Target::Identity(_) => unknown(references),
        }
    }
}

/// 旧新のどちらかの版で、置いた module に展開を確かめ切れない構成がある use 宣言に印を付ける (Issue #697)。展開が
/// module の束縛を名前で書かずに使い得るので、その module の use 宣言の変化を束縛ごとに比べず、取り込みの印で
/// module の全ての宣言に伝える。確かめ切れないのは、展開を確かめられない構成 ([`Expansions::unknown`]) があるか、
/// std の derive とマクロの名前を crate が別のマクロに当て得る (同じ名前の `macro_rules!`、std の外からの同じ名前の
/// 取り込み、crate の外への glob、std の外の `#[macro_use] extern crate`) module と、module か祖先に属性マクロが
/// 付くか、ファイルを文字列のパスで読み得る ([`Snapshot::confines`]) module。
fn mark_unseen(old: &mut Snapshot, new: &mut Snapshot, library: Option<&LibraryVersions<'_>>) {
    let mut unseen: BTreeSet<String> = BTreeSet::new();
    for snapshot in [&*old, &*new] {
        for (marker, expansions) in &snapshot.expansions {
            let shadowed = !expansions.known.is_empty()
                && (snapshot.sources.foreign_macros()
                    || expansions
                        .known
                        .iter()
                        .any(|name| snapshot.sources.macro_name(name)));
            if expansions.unknown || shadowed {
                unseen.insert(marker.clone());
            }
        }
    }
    // ソースの別の位置への取り込みや、展開が作る別名を排除できない場合は、非公開項目も名前だけで追う。
    let private_scopes_known = unseen.is_empty()
        && library.is_some_and(|library| {
            [(&*old, &library.old), (&*new, &library.new)]
                .into_iter()
                .all(|(snapshot, version)| {
                    snapshot.confinable(Some(version.placements())) && snapshot.included.is_empty()
                })
        });
    // 置いた module の範囲を確かめ切れない (ファイル, module)。
    let mut unconfined: BTreeSet<(String, Vec<String>)> = BTreeSet::new();
    for snapshot in [&*old, &*new] {
        for ((path, ..), declarations) in &snapshot.declarations {
            for imports in declarations.iter().filter_map(|d| d.imports.as_ref()) {
                if let Some(module) = &imports.module
                    && !(old.confines(path, module) && new.confines(path, module))
                {
                    unconfined.insert((path.clone(), module.clone()));
                }
            }
        }
    }
    for snapshot in [old, new] {
        for ((path, ..), declarations) in &mut snapshot.declarations {
            for declaration in declarations {
                declaration.private_item &= private_scopes_known;
                let Some(imports) = &mut declaration.imports else {
                    continue;
                };
                imports.unseen = imports.markers.iter().any(|marker| unseen.contains(marker))
                    || imports
                        .module
                        .as_ref()
                        .is_some_and(|module| unconfined.contains(&(path.clone(), module.clone())));
            }
        }
    }
}

fn incomplete(state: &mut DetectionState<'_>, path: Option<&str>, reason: &str) {
    state.buckets.parse_truncations.push(TruncationInfo::new(path.map(str::to_owned), TruncationReason::RustDependentsIncomplete,
        format!("Rust opaque return bodies and their declaration dependencies were not all compared: {reason}")));
}

/// ファイルの旧新の版の置き場と、集めた宣言。
struct Collected<'v> {
    path: String,
    package: String,
    placements: [FilePlacement<'v>; 2],
    /// 版の宣言。版に無いか比べないファイルは None、読めないファイルは Some(None)。
    snapshots: [Option<Option<Snapshot>>; 2],
    /// 作業ツリーにあるのに読めなかった。
    unread: bool,
}

impl<'v> Collected<'v> {
    /// ファイル `file` の旧新の版の宣言を集める。構文木はここで手放す (lib crate の版も使う木は版が持つ)。
    fn new(file: source_files::SourceFile, placements: [FilePlacement<'v>; 2]) -> Self {
        let versions = file.versions.unwrap_or_default();
        let [old_placement, new_placement] = &placements;
        let of_file = |version: &source_files::Version, placement: &FilePlacement<'_>| {
            Snapshot::of_file(&file.path, version, placement)
        };
        let snapshots = match (&versions.old, &versions.new) {
            // 旧新で中身も置き場も同じファイルは、1 度だけ集める。木に無いファイルは、比べるかを版ごとに決めるので
            // 旧新の両方に持つ。
            (Some(old), Some(new)) if old.same(new) && old_placement.same(new_placement) => {
                let mut old = of_file(old, old_placement);
                let new = if old_placement.in_library() {
                    old.as_mut().map(|old| old.share(&file.path))
                } else {
                    old.clone()
                };
                [Some(old), Some(new)]
            }
            (old, new) => [
                old.as_ref().map(|old| of_file(old, old_placement)),
                new.as_ref().map(|new| of_file(new, new_placement)),
            ],
        };
        Self {
            path: file.path,
            package: file.package,
            placements,
            snapshots,
            unread: versions.unread,
        }
    }
}

/// 隠れた型の変化は、呼び出しが差分内で追随していても外部の auto trait 契約の変更として残す。
pub(super) fn record(
    inputs: &DetectionInputs<'_>,
    state: &mut DetectionState<'_>,
    moved: &[MovedSymbol],
) {
    use rayon::prelude::*;

    let packages: BTreeSet<_> = inputs
        .diff_files
        .iter()
        .zip(inputs.prepared)
        .filter(|(_, prepared)| !matches!(prepared, PreparedDiffFile::Skip))
        .map(|(diff, _)| diff)
        .filter(|df| df.old_path.ends_with(".rs") || df.new_path.ends_with(".rs"))
        .flat_map(|df| [&df.old_path, &df.new_path])
        .filter(|path| path.ends_with(".rs") && crate::engine::impact::is_safe_diff_path(path))
        .filter(|path| {
            !is_binary_only_rust_crate(inputs.dir, path)
                || !is_binary_only_rust_crate_at_base(inputs.base_blobs, path)
        })
        .filter_map(|path| super::rust_dependencies::crates::crate_package(inputs.dir, path))
        .collect();
    if packages.is_empty() {
        return;
    }
    let Some(mut paths) = super::prepare::tracked_files(inputs.dir) else {
        incomplete(state, None, "the tracked source paths could not be listed");
        return;
    };
    paths.extend(
        inputs
            .diff_files
            .iter()
            .flat_map(|df| [df.old_path.clone(), df.new_path.clone()]),
    );
    paths.sort();
    paths.dedup();
    let mut listing = source_files::read(inputs, &packages, paths);
    listing.retain_compared();
    // package ごとの旧新の lib crate (開ける package だけ) と、テストの module の判定 (Issue #382)。
    let mut libraries: BTreeMap<String, (&LibraryVersions<'_>, TestScopes<'_, '_>)> =
        BTreeMap::new();
    // 解析した木を、lib crate の版と使い回す。
    let parsed = inputs.rust_crates.parsed_files();
    for file in &listing.files {
        let Some(library) = inputs.rust_crates.library_of(&file.package) else {
            continue;
        };
        if !libraries.contains_key(&file.package) {
            let tests = TestScopes::new(&library.old, &library.new);
            libraries.insert(file.package.clone(), (library, tests));
        }
        let versions = file.versions.as_ref();
        if let Some(old) = versions.and_then(|versions| versions.old.as_ref()?.kept()) {
            parsed.keep_base(&file.path, old);
        }
        if let Some(new) = versions.and_then(|versions| versions.new.as_ref()?.kept()) {
            parsed.keep_worktree(&file.path, new);
        }
    }
    // 旧新の版でファイルを置いた module (glob の範囲と宣言の位置。Issue #381)。一意に決まれば、
    // テストの module の宣言を比べない (Issue #382)。
    let placed: Vec<_> = std::mem::take(&mut listing.files)
        .into_iter()
        .map(|file| {
            let Some((library, tests)) = libraries.get(&file.package) else {
                return (file, [FilePlacement::unknown(), FilePlacement::unknown()]);
            };
            let versions = file.versions.as_ref();
            let placements = [
                (
                    &library.old,
                    versions.and_then(|versions| versions.old.as_ref()),
                ),
                (
                    &library.new,
                    versions.and_then(|versions| versions.new.as_ref()),
                ),
            ]
            .map(|(version, source)| {
                let inline = source
                    .and_then(source_files::Version::survey)
                    .map_or(&[][..], |survey| &survey.test_modules);
                FilePlacement::of(tests, version, &file.path, inline)
            });
            // 木に無いファイルは版が開かないので、宣言を集め終えたら構文木を手放せるようにする。
            if !placements.iter().any(FilePlacement::in_library) {
                parsed.forget(&file.path);
            }
            (file, placements)
        })
        .collect();
    // 大きいファイルが続いても 1 つのスレッドに片寄らないよう、1 つずつ配る。
    let collected: Vec<Collected<'_>> = placed
        .into_par_iter()
        .with_max_len(1)
        .map(|(file, placements)| Collected::new(file, placements))
        .collect();
    let mut snapshots: BTreeMap<String, (Snapshot, Snapshot)> = BTreeMap::new();
    // package ごと、旧新の版ごとの、lib crate の木に無いファイル (Issue #684)。
    let mut outside: BTreeMap<String, [Vec<outside_files::Outside>; 2]> = BTreeMap::new();
    for file in collected {
        let path = &file.path;
        let pair = snapshots.entry(file.package.clone()).or_default();
        for (version, ((snapshot, placement), collected)) in [&mut pair.0, &mut pair.1]
            .into_iter()
            .zip(&file.placements)
            .zip(file.snapshots)
            .enumerate()
        {
            // テストの module に置いたファイルは、テストのパスや生成物で飛ばしても読んだことにする (lib crate の
            // ファイルを全て読めたかの確かめ。Issue #381)。テストのパスのファイルは比べない。
            if placement.excludes(&[]) {
                snapshot.added.insert(path.clone());
            }
            let Some(collected) = collected else {
                continue;
            };
            // lib crate の木に無いファイルは別に読み、lib 側から取り込み得ると分かったときだけ比べる (Issue #684)。
            if !placement.in_library() {
                outside.entry(file.package.clone()).or_default()[version].push(
                    outside_files::Outside {
                        path: path.clone(),
                        snapshot: collected,
                    },
                );
                continue;
            }
            match collected {
                Some(collected) => snapshot.absorb(collected),
                None => {
                    // 読めないファイルがほかのファイルを取り込むかは分からない。
                    snapshot.sources.unresolve();
                    incomplete(
                        state,
                        Some(path),
                        "a source exceeds 2 MiB or could not be parsed",
                    );
                }
            }
        }
        if file.unread {
            incomplete(state, Some(path), "a current source could not be read");
        }
    }
    if let Some((package, reason)) = &listing.stopped {
        incomplete(state, Some(package), reason);
    }
    if let Ok(root) = std::fs::canonicalize(inputs.dir) {
        state.buckets.parse_truncations.extend(
            crate::engine::refs::generated_undetermined_truncations(&root, &listing.undetermined),
        );
    }
    for (package, (old, new)) in &mut snapshots {
        let library = libraries.get(package).map(|(library, _)| *library);
        // lib crate の木に無いファイルは、版ごとに lib 側から取り込み得るものだけを比べる (Issue #684)。
        let [old_outside, new_outside] = outside.remove(package).unwrap_or_default();
        for (snapshot, files, version) in [
            (&mut *old, old_outside, library.map(|library| &library.old)),
            (&mut *new, new_outside, library.map(|library| &library.new)),
        ] {
            for path in outside_files::settle(snapshot, files, version, package) {
                incomplete(
                    state,
                    Some(&path),
                    "a source exceeds 2 MiB or could not be parsed",
                );
            }
        }
    }
    // 不透明な戻り値の公開の関数が新しい版に 1 つも無い package は、比べても何も出さない (Issue #863)。
    snapshots.retain(|_, (old, new)| {
        paired(old, new).any(|(_, _, current)| !public_functions(current).is_empty())
    });
    // module の範囲の glob は、旧新の版の置き場で範囲を確かめ切れなければ package 全体に戻す (Issue #381)。
    for (package, (old, new)) in &mut snapshots {
        let library = libraries.get(package).map(|(library, _)| *library);
        // 前の部分を後から解く修飾パスは、比べるファイルを全てそろえてから旧新の版の crate で解く (Issue #696)。
        let dependencies = library.and_then(|_| {
            super::rust_dependencies::crates::manifest_dependency_names(
                inputs.dir,
                package,
                inputs.base_blobs,
            )
        });
        let externs = dependencies
            .as_ref()
            .map(super::rust_dependencies::crates::possible_extern_prelude);
        resolve_qualified(old, new, library, externs.as_ref(), dependencies.as_ref());
        mark_unseen(old, new, library);
        // use 宣言の束縛は、比べるファイルを全てそろえてから旧新の版の crate で解く (Issue #697)。
        classify_imports(old, new, library, package, externs.as_ref());
        clap_help::compare(old, new, library, inputs, package);
        confine(old, new, library);
        field_iterators::compare(old, new, library, dependencies.as_ref());
    }
    for (old, new) in snapshots.values() {
        let dependents = dependents(old, new);
        let mut changes = changed_names_with(old, new, &dependents);
        // module の範囲の glob の変化が、宣言を経ずに外へ効き得る構成に届けば、package 全体の変化にする
        // (Issue #381)。届くかは範囲の印から伝播した変化だけで決める。範囲の glob の変化が無ければ、今までどおり
        // 宣言の名前だけで比べる。
        if changes.keys().any(|name| name.starts_with(GLOB_SCOPE)) {
            let glob = glob_changes(&dependents, &changes);
            if old.transmits(&glob.changes, &glob.items)
                || new.transmits(&glob.changes, &glob.items)
            {
                remember(&mut changes, UNKNOWN_IMPORTS, &[], &Functions::No);
            }
        }
        for (key, _, current) in paired(old, new) {
            let after = public_functions(current);
            let Some(&new_function) = after.first() else {
                continue;
            };
            let previous = previous_declarations(old, key, new_function, moved);
            if previous.is_none()
                && !moved
                    .iter()
                    .any(|movement| matching_move(movement, &key.0, new_function))
            {
                continue;
            }
            let before =
                previous.map_or_else(Vec::new, |(_, declarations)| public_functions(declarations));
            let old_function = before.first().copied();
            let body_changed = before.is_empty() || bodies_changed(&before, &after);
            let dependency_changed = current
                .iter()
                .chain(
                    previous
                        .into_iter()
                        .flat_map(|(_, declarations)| declarations),
                )
                .any(|declaration| {
                    declaration.public.as_ref().is_some_and(|function| {
                        affected(
                            &function.references,
                            &declaration.local_names,
                            &declaration.path_only,
                            declaration
                                .function
                                .as_ref()
                                .and_then(|place| place.module.as_deref()),
                            &declaration.conditions,
                            &changes,
                        )
                    })
                });
            if !body_changed && !dependency_changed {
                continue;
            }
            let (path, _, _, _) = key;
            if rust_declaration_outside_public_api_surface(
                inputs.rust_crates,
                state.rust_public,
                inputs.dir,
                inputs.base_blobs,
                false,
                path,
                &new_function.name,
                Some(&new_function.context),
            ) && old_function.is_some_and(|old_function| {
                rust_declaration_outside_public_api_surface(
                    inputs.rust_crates,
                    state.rust_public,
                    inputs.dir,
                    inputs.base_blobs,
                    true,
                    previous.map_or(path.as_str(), |(path, _)| path),
                    &old_function.name,
                    Some(&old_function.context),
                )
            }) {
                continue;
            }
            let inline_module = super::rust_declarations::inline_module_of(&new_function.context);
            let same = |change: &ApiSymbolChange| {
                change.file == *path
                    && change.name == new_function.name
                    && change.inline_module == inline_module
            };
            if state.buckets.modified.iter().any(same) {
                continue;
            }
            state
                .buckets
                .modified_closed_in_diff
                .retain(|change| !same(change));
            state.buckets.compatible_modified.retain(|change| {
                !(change.file == *path
                    && change.name == new_function.name
                    && change.inline_module == inline_module)
            });
            state.buckets.modified.push(ApiSymbolChange {
                inline_module,
                unverified: Some(ApiModificationUnverified {
                    reason: ApiModificationUnverifiedReason::RustSignatureDependencyUnresolved,
                    first_unproven: None,
                }),
                ..ApiSymbolChange::new(
                    new_function.name.clone(),
                    new_function.kind.clone(),
                    path.clone(),
                    old_function.map(|function| function.signature.clone()),
                    Some(new_function.signature.clone()),
                )
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::tests::common::*;

    const CARGO: &str = "[package]\nname = \"opaque_demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[features]\nwide = []\n";

    fn changes(old: &[(&str, &str)], new: &[(&str, &str)]) -> ApiChanges {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let files: Vec<_> = std::iter::once(("Cargo.toml", CARGO))
            .chain(old.iter().copied())
            .collect();
        git_commit_files(repo, &files, "base");
        for (path, source) in new {
            let path = repo.join(path);
            // 新しいファイルは、無いディレクトリにも置く (`src/other/tests.rs` など)
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        detect_api_changes_from_worktree(repo)
    }

    fn modified(api: &ApiChanges, name: &str) -> bool {
        api.modified.iter().any(|change| change.name == name)
    }

    const BORROWED_FILTER: &str = "pub struct Span { pub n: usize }
pub struct Shelf { rows: Vec<String>, threshold: usize }
impl Shelf {
    pub fn selected(&self) -> impl Iterator<Item = &String> {
        self.rows.iter().filter(|row| row.len() < self.threshold)
    }
}
";

    fn filter_changes(old: &str, new: &str) -> ApiChanges {
        changes(&[("src/lib.rs", old)], &[("src/lib.rs", new)])
    }

    #[test]
    fn borrowed_filter_over_indices_preserves_only_proven_field_additions() {
        let source = "#[derive(Default)]
pub struct Board { taken: Vec<bool> }
impl Board {
    pub fn free(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.taken.len()).filter(|&slot| !self.taken[slot])
    }
}
";
        let added = source.replace(
            "taken: Vec<bool>",
            "taken: Vec<bool>, pub(crate) counts: [u16; 2]",
        );
        let root = "pub mod board;\n";
        let reported = |lib: &str, before: &str, after: &str| {
            let api = changes(
                &[("src/lib.rs", lib), ("src/board.rs", before)],
                &[("src/board.rs", after)],
            );
            modified(&api, "Board.free")
        };
        assert!(reported(
            root,
            source,
            &added.replace("[u16; 2]", "std::cell::Cell<u16>")
        ));
        assert!(reported(root, source, &added.replace("!self", "self")));
        let other = "pub mod board;\nunsafe impl Sync for board::Board {}\n";
        assert!(reported(other, source, &added));
        for body in ["!self.taken[0]", "std::mem::size_of::<Self>() > slot"] {
            let before = source.replace("!self.taken[slot]", body);
            let after = added.replace("!self.taken[slot]", body);
            assert!(reported(root, &before, &after), "{body}");
        }
        assert!(!reported(root, source, &added));
        assert!(!modified(&filter_changes(source, &added), "Board.free"));
    }

    #[test]
    fn borrowed_filter_preserves_auto_traits_after_plain_field_additions() {
        // 同じ型のレイアウトに依存する別の opaque return へは、従来通り変更を届ける。
        let layout = "pub fn layout() -> impl Iterator<Item = u8> {
    [0u8; std::mem::size_of::<Shelf>()].into_iter()
}
";
        let helpers = "impl Shelf {
    pub fn new(rows: Vec<String>, threshold: usize) -> Self { Self { rows, threshold } }
    pub fn count(&self) -> usize { 0 }
}
";
        for derives in ["", "#[derive(Debug, Copy, Clone, PartialEq, Eq)]\n"] {
            let old = format!("{derives}{BORROWED_FILTER}{helpers}{layout}");
            for (field, initializer, count) in [
                ("extra: usize", "extra: 0", "self.extra"),
                ("extra: Vec<Span>", "extra: Vec::new()", "self.extra.len()"),
            ] {
                let new = old
                    .replace(
                        "threshold: usize }",
                        &format!("{field}, threshold: usize }}"),
                    )
                    .replace(
                        "Self { rows, threshold }",
                        &format!("Self {{ rows, threshold, {initializer} }}"),
                    )
                    .replace("usize { 0 }", &format!("usize {{ {count} }}"));
                let api = filter_changes(&old, &new);
                assert!(!modified(&api, "Shelf.selected"), "{derives} {field}");
                assert!(modified(&api, "layout"), "{derives} {field}");
            }
        }
    }

    #[test]
    fn borrowed_filter_keeps_unproven_field_or_method_changes() {
        let old = BORROWED_FILTER;
        let added = old.replace("threshold: usize", "extra: usize, threshold: usize");
        for (before, after) in [
            (
                old.to_owned(),
                added.replace("extra: usize", "extra: std::cell::Cell<usize>"),
            ),
            (
                old.to_owned(),
                added.replace("extra: usize", "extra: std::rc::Rc<usize>"),
            ),
            (
                old.to_owned(),
                added
                    .replace("threshold: usize", "threshold: u32")
                    .replace("self.threshold)", "self.threshold as usize)"),
            ),
            (old.to_owned(), added.replace(" < ", " <= ")),
            (
                old.to_owned(),
                added.replace("pub struct Shelf", "#[derive(Debug)]\npub struct Shelf"),
            ),
        ] {
            assert!(
                modified(&filter_changes(&before, &after), "Shelf.selected"),
                "{after}"
            );
        }
        for prefix in [
            "type usize = std::primitive::usize;\n",
            "type Vec<T> = std::vec::Vec<T>;\n",
            "use std::vec::*;\n",
        ] {
            let before = format!("{prefix}{old}");
            let after = format!("{prefix}{added}");
            assert!(
                modified(&filter_changes(&before, &after), "Shelf.selected"),
                "{prefix}"
            );
        }
        for before in [
            old.replace("self.threshold)", "std::mem::size_of::<Self>())"),
            old.replace("pub struct Shelf {", "pub struct Shelf { retained: u16,"),
            old.replace(
                "Iterator<Item = &String>",
                "Iterator<Item = &String> + Send",
            ),
        ] {
            let after = before
                .replace("threshold: usize", "extra: usize, threshold: usize")
                .replace("retained: u16", "retained: u32");
            assert!(
                modified(&filter_changes(&before, &after), "Shelf.selected"),
                "{after}"
            );
        }
        let generic = old
            .replace(
                "struct Shelf {",
                "struct Shelf<T> { marker: std::marker::PhantomData<T>,",
            )
            .replace("impl Shelf {", "impl<T> Shelf<T> {");
        let after = generic.replace("threshold: usize", "extra: T, threshold: usize");
        assert!(modified(
            &filter_changes(&generic, &after),
            "Shelf.selected"
        ));
    }

    #[test]
    fn tuple_vec_receiver_skips_unrelated_inherent_methods() {
        let source = "pub struct Source {\n    pub value: usize,\n}\npub struct Table(pub Vec<Source>);\nimpl Table {\n    pub fn get(&self, i: usize) -> Option<&Source> { self.0.get(i) }\n}\n";
        let agenda = "pub struct Agenda(Vec<i32>);\nimpl Agenda {\n    pub fn of_entry(&self, i: usize) -> impl Iterator<Item = &i32> + '_ {\n        self.0.get(i).into_iter()\n    }\n}\n";
        let with_trait = format!(
            "trait Lookup {{ fn get(&self, i: usize) -> Option<&crate::source::Source>; }}\nimpl Lookup for Vec<i32> {{ fn get(&self, _: usize) -> Option<&crate::source::Source> {{ None }} }}\n{}",
            agenda.replace("impl Iterator<Item = &i32>", "impl Sized")
        );
        let hidden = agenda
            .replace("Vec<i32>", "crate::source::Table")
            .replace("impl Iterator<Item = &i32>", "impl Sized");
        let shadowed = format!(
            "struct Vec<T>(T);\nimpl<T> std::ops::Deref for Vec<T> {{ type Target = crate::source::Table; fn deref(&self) -> &Self::Target {{ &crate::source::Table }} }}\n{}",
            agenda.replace("impl Iterator<Item = &i32>", "impl Sized")
        );
        // 対照例では get の戻り値だけが Source を含む。Table 自身のフィールド経由では伝わらない。
        let empty_table = source
            .replace("Table(pub Vec<Source>)", "Table")
            .replace("self.0.get(i)", "None");
        for (reader, source, reported) in [
            (agenda, source, false),
            (&with_trait, empty_table.as_str(), true),
            (&hidden, empty_table.as_str(), true),
            (&shadowed, empty_table.as_str(), true),
        ] {
            for after in [
                source.replace("    pub value", "    #[allow(dead_code)]\n    pub value"),
                source.replace("value: usize", "value: std::rc::Rc<usize>"),
            ] {
                let api = changes(
                    &[
                        ("src/lib.rs", "pub mod agenda;\npub mod source;\n"),
                        ("src/agenda.rs", reader),
                        ("src/source.rs", source),
                    ],
                    &[("src/source.rs", &after)],
                );
                assert_eq!(
                    modified(&api, "Agenda.of_entry"),
                    reported,
                    "{reader}: {api:?}"
                );
            }
        }
    }

    #[test]
    fn iterator_closure_distinguishes_inherent_methods_of_named_field_elements() {
        let canvas = "pub(crate) struct Canvas { pub width: usize }\nimpl Canvas { pub fn is_open(&self) -> bool { self.width > 0 } }\n";
        let shelf = "pub struct Label { pub open: bool }\nimpl Label { pub fn is_open(&self) -> bool { self.open } }\npub struct Shelf { labels: Vec<Label> }\nimpl Shelf { pub fn shown(&self) -> impl Iterator<Item=&Label> { self.labels.iter().filter(|label| label.is_open()) } }\n";
        let check = |reader: &str, changed: &str, after: &str| {
            changes(
                &[
                    ("src/lib.rs", "mod canvas; pub mod shelf;\n"),
                    ("src/canvas.rs", canvas),
                    ("src/shelf.rs", reader),
                ],
                &[(changed, after)],
            )
        };
        let canvas_changed =
            canvas.replace("pub width: usize", "pub width: usize, pub height: usize");
        for (reader, blocking) in [
            (shelf.to_owned(), false),
            (
                shelf.replace("label.is_open()", "{ label.is_open() }"),
                false,
            ),
            (shelf.replace("Vec<Label>", "[Label; 2]"), false),
            (shelf.replace("Vec<Label>", "&'static [Label]"), false),
            (
                format!(
                    "fn current() -> &'static crate::canvas::Canvas {{ loop {{}} }}\n{}",
                    shelf.replace(
                        "label.is_open()",
                        "{ let label = current(); label.is_open() }"
                    )
                ),
                true,
            ),
            (
                format!(
                    "trait Check {{ fn is_open(self) -> bool; }}\nimpl Check for &&Label {{ fn is_open(self) -> bool {{ true }} }}\n{shelf}"
                ),
                true,
            ),
        ] {
            let api = check(&reader, "src/canvas.rs", &canvas_changed);
            assert_eq!(modified(&api, "Shelf.shown"), blocking, "{reader}: {api:?}");
        }
        let changed = shelf.replace(
            "pub open: bool",
            "pub open: bool, pub tag: std::cell::Cell<usize>",
        );
        let api = check(shelf, "src/shelf.rs", &changed);
        assert!(modified(&api, "Shelf.shown"), "{api:?}");
        let mapped = shelf
            .replace("Iterator<Item=&Label>", "Iterator")
            .replace(".filter(", ".map(");
        let changed = mapped.replace("-> bool { self.open }", "-> u8 { u8::from(self.open) }");
        let api = check(&mapped, "src/shelf.rs", &changed);
        assert!(modified(&api, "Shelf.shown"), "{api:?}");
    }

    #[test]
    fn generated_items_depend_on_bindings_at_the_include_site() {
        let script = r#"fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("rows.rs"), "pub const ROWS: [u8; 0] = [];").unwrap();
}"#;
        let before = "pub(crate) type Scalar = core::primitive::u8;";
        let after = "pub(crate) type Scalar = std::rc::Rc<()>;";
        for (bindings, reported) in [
            ("use crate::engine::Scalar as u8;", true),
            ("mod other { use crate::engine::Scalar as u8; }", false),
            ("type u8 = crate::engine::Scalar;", true),
            ("mod other { type u8 = crate::engine::Scalar; }", false),
        ] {
            let library = format!(
                "mod engine;\n{bindings}\ninclude!(concat!(env!(\"OUT_DIR\"), \"/rows.rs\"));\npub fn values() -> impl std::fmt::Debug {{ ROWS.into_iter() }}\npub mod consumer {{ pub fn forwarded() -> impl std::fmt::Debug {{ super::ROWS.into_iter() }} }}\n"
            );
            let api = changes(
                &[
                    ("src/lib.rs", &library),
                    ("src/engine.rs", before),
                    ("build.rs", script),
                ],
                &[("src/engine.rs", after)],
            );
            for name in ["values", "forwarded"] {
                assert_eq!(modified(&api, name), reported, "{bindings}: {api:?}");
            }
        }
    }

    #[test]
    fn opaque_returns_report_direct_body_and_private_alias_changes() {
        let before = "type Hidden = ();\npub fn indirect() -> impl Copy { Hidden::default() }\npub fn direct() -> impl Copy { 0u8 }\npub fn ordinary() -> u8 { 0 }\n";
        let after = "type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\npub fn indirect() -> impl Copy { Hidden::default() }\npub fn direct() -> impl Copy { core::marker::PhantomData::<std::rc::Rc<()>> }\npub fn ordinary() -> u8 { 1 }\n";
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
        assert!(modified(&api, "indirect"), "{api:?}");
        assert!(modified(&api, "direct"), "{api:?}");
        assert!(!modified(&api, "ordinary"), "{api:?}");
        assert!(
            api.modified_closed_in_diff
                .iter()
                .all(|change| !matches!(change.name.as_str(), "indirect" | "direct")),
            "{api:?}"
        );
    }

    #[test]
    fn opaque_returns_distinguish_an_imported_function_body_from_its_return_type() {
        let root = "pub mod helpers;\npub mod lists;\n";
        let helpers = "pub fn letter(c: char) -> char { c }\npub fn items() -> impl Iterator<Item = u8> { std::iter::once(1) }\n";
        let lists = r#"use crate::helpers::{items as make, letter};
pub fn normalize(c: char) -> char { letter(c) }
pub fn independent(xs: &[u8]) -> impl Iterator<Item = &u8> { xs.iter() }
pub fn forwarded() -> impl Iterator<Item = u8> { make() }
"#;
        let files = [
            ("src/lib.rs", root),
            ("src/helpers.rs", helpers),
            ("src/lists.rs", lists),
        ];
        let changed = helpers.replace("{ c }", "{ c.to_ascii_uppercase() }");
        let api = changes(&files, &[("src/helpers.rs", &changed)]);
        assert!(!modified(&api, "independent"), "{api:?}");
        assert!(!modified(&api, "forwarded"), "{api:?}");

        let non_send = changed.replace(
            "std::iter::once(1)",
            "let value = std::rc::Rc::new(1); std::iter::once_with(move || *value)",
        );
        let api = changes(&files, &[("src/helpers.rs", &non_send)]);
        assert!(modified(&api, "forwarded"), "{api:?}");
    }

    #[test]
    fn opaque_returns_distinguish_path_qualifiers_from_value_items() {
        let root = "pub mod scan;\npub mod report;\nmod worker;\n";
        let scan = "pub struct Options(pub u32);\npub fn area(w: u32) -> u32 { w }\n";
        let report = r#"use crate::scan::Options;
pub fn through_use(a: &[Options]) -> impl Iterator<Item = &Options> { a.iter() }
pub fn through_path(a: &[u32]) -> impl Iterator<Item = u32> + '_ {
    a.iter().map(|w| crate::scan::area(*w))
}
pub mod nested {
    mod scan { pub(super) fn area(w: u32) -> u32 { w } }
    pub fn through_local(a: &[u32]) -> impl Iterator<Item = u32> + '_ {
        a.iter().map(|w| scan::area(*w))
    }
}
"#;
        let worker = "struct Job { id: u32 }\nfn scan(job: &Job) -> u32 { job.id }\npub(crate) fn run(id: u32) -> u32 { scan(&Job { id }) }\n";
        let files = [
            ("src/lib.rs", root),
            ("src/scan.rs", scan),
            ("src/report.rs", report),
            ("src/worker.rs", worker),
        ];
        let changed = worker
            .replace("id: u32 }", "id: u32, weight: u32 }")
            .replace("Job { id }", "Job { id, weight: 1 }");
        let api = changes(&files, &[("src/worker.rs", &changed)]);
        for name in ["through_use", "through_path", "through_local"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }

        // module の宣言自体に有効な条件を足すと経路を解決できなくなり得る。
        let gated = root.replace("pub mod scan;", "#[cfg(feature = \"extra\")] pub mod scan;");
        let api = changes(&files, &[("src/lib.rs", &gated)]);
        assert!(modified(&api, "through_use"), "{api:?}");
        assert!(modified(&api, "through_path"), "{api:?}");
    }

    #[test]
    fn opaque_returns_keep_value_uses_alongside_path_qualifiers() {
        let root =
            "pub mod scan { pub fn area() -> u32 { 1 } }\npub mod worker;\npub mod report;\n";
        let worker = "pub fn scan() -> impl Iterator<Item = u32> { std::iter::once(1) }\n";
        let report = r#"pub use crate::worker::scan as source;
pub fn mixed() -> impl Iterator<Item = u32> { crate::worker::scan().map(|n| n + crate::scan::area()) }
pub fn forwarded() -> impl Iterator<Item = u32> { source() }
"#;
        let files = [
            ("src/lib.rs", root),
            ("src/worker.rs", worker),
            ("src/report.rs", report),
        ];
        let changed = worker.replace(
            "std::iter::once(1)",
            "let v = std::rc::Rc::new(1); std::iter::once_with(move || *v)",
        );
        let api = changes(&files, &[("src/worker.rs", &changed)]);
        for name in ["mixed", "forwarded"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
    }

    #[test]
    fn opaque_returns_keep_const_generics_and_macro_arguments_as_value_uses() {
        let root =
            "pub mod CAP { pub fn length() -> usize { 2 } }\npub mod worker;\npub mod report;\n";
        let worker = "pub const CAP: usize = 1;\n";
        let report = r#"pub fn through_path() -> impl Iterator<Item = usize> { std::iter::once(crate::CAP::length()) }
fn bytes<const N: usize>() -> [u8; N] { [0; N] }
pub fn through_const() -> impl Iterator<Item = u8> {
    bytes::<{ crate::worker::CAP }>().into_iter().map(|n| n + crate::CAP::length() as u8)
}
macro_rules! size { ($value:expr) => { $value } }
pub fn through_macro() -> impl Iterator<Item = u8> {
    [0u8; size!(crate::worker::CAP)].into_iter()
}
"#;
        let files = [
            ("src/lib.rs", root),
            ("src/worker.rs", worker),
            ("src/report.rs", report),
        ];
        let api = changes(&files, &[("src/worker.rs", "pub const CAP: usize = 2;\n")]);
        assert!(!modified(&api, "through_path"), "{api:?}");
        for name in ["through_const", "through_macro"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #683 の再現の crate。`lists` は、`a` の `items` を別名 `make` で、`Other` と `b` の `Token` を
    /// 取り込み、それぞれを使う不透明な戻り値の公開の関数と、どれも使わない `independent` を持つ。
    const ROUTED_ROOT: &str = "pub mod a;\npub mod b;\npub mod lists;\n";
    const ROUTED_A: &str = "pub struct Other;\n\npub fn items() -> impl Iterator<Item = u8> {\n    std::iter::once(1)\n}\n";
    const ROUTED_B: &str = "pub struct Token {\n    pub size: usize,\n}\n";
    const ROUTED_LISTS: &str = "use crate::a::{items as make, Other};\nuse crate::b::Token;\n\npub fn forwarded() -> impl Iterator<Item = u8> {\n    make()\n}\n\npub fn independent(xs: &[u8]) -> impl Iterator<Item = &u8> {\n    xs.iter()\n}\n\npub fn sized(token: &Token) -> impl Copy {\n    token.size\n}\n\npub fn other() -> impl Sized {\n    Other\n}\n";
    const ROUTED_OPAQUE: [&str; 5] = ["items", "forwarded", "independent", "sized", "other"];

    /// `items` を `Send` でない反復子に変える。
    fn non_send_items(source: &str) -> String {
        let changed = source.replace(
            "std::iter::once(1)",
            "let value = std::rc::Rc::new(1);\n    std::iter::once_with(move || *value)",
        );
        assert_ne!(changed, source);
        changed
    }

    /// [`ROUTED_ROOT`] などの crate を、`overrides` で差し替えたファイルでコミットし、`edits` を加えたとき、
    /// [`ROUTED_OPAQUE`] のうち modified に出たもの。
    fn routed_reported(overrides: &[(&str, &str)], edits: &[(&str, &str)]) -> Vec<&'static str> {
        let mut files = BTreeMap::from([
            ("src/lib.rs", ROUTED_ROOT),
            ("src/a.rs", ROUTED_A),
            ("src/b.rs", ROUTED_B),
            ("src/lists.rs", ROUTED_LISTS),
        ]);
        files.extend(overrides.iter().copied());
        let files: Vec<_> = files.into_iter().collect();
        let api = changes(&files, edits);
        ROUTED_OPAQUE
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect()
    }

    /// Issue #683: 文面の変わらない use 宣言に取り込む名前の変化が届いても、変化に入るのはその名前を通る束縛
    /// (別名も) だけ。置いたスコープの取り込みの印と、同じ use 宣言と別の use 宣言のほかの束縛は入れない。
    #[test]
    fn opaque_returns_follow_only_import_bindings_routed_through_changed_names() {
        // Issue の再現: `items` の型の変化は、`make` を使う `forwarded` にだけ届く
        let non_send = non_send_items(ROUTED_A);
        assert_eq!(
            routed_reported(&[], &[("src/a.rs", &non_send)]),
            ["items", "forwarded"]
        );
        // module の名前の変化 (`mod a` の宣言に付けた属性) は、`a` を通る束縛 (`make` と `Other`) だけに届く
        let root = ROUTED_ROOT.replace("pub mod a;", "#[allow(unused)]\npub mod a;");
        assert_eq!(
            routed_reported(&[], &[("src/lib.rs", &root)]),
            ["forwarded", "other"]
        );
        // 文面の変わった use 宣言は束縛ごとに比べ、同じものを取り込む束縛は変化にしない (Issue #697)
        let lists = ROUTED_LISTS.replace("use crate::b::Token;", "use crate::b::{Token};");
        assert!(routed_reported(&[], &[("src/lists.rs", &lists)]).is_empty());
        // crate の中を指す `_` の trait import を含む use 宣言は、束縛の経路を狭めない (メソッドの解決を変え得る)
        let marked = format!("{ROUTED_A}pub trait Marker {{}}\n");
        let lists = ROUTED_LISTS.replace(
            "use crate::a::{items as make, Other};",
            "use crate::a::{items as make, Marker as _, Other};",
        );
        assert_eq!(
            routed_reported(
                &[("src/a.rs", &marked), ("src/lists.rs", &lists)],
                &[("src/a.rs", &non_send_items(&marked))],
            ),
            ROUTED_OPAQUE
        );
    }

    /// Issue #683 のコメントの経路: 文面の変わらない use 宣言から取り込みの印が同じスコープの非公開の glob に
    /// 届くと、範囲の印が外へ効き得る構成 (derive) に届き、package 全体の変化になっていた。変化した名前を通る
    /// 束縛だけを伝えれば、glob の use 宣言には届かない。
    #[test]
    fn opaque_returns_keep_routed_import_changes_out_of_private_globs() {
        let root = "pub mod a;\npub mod elsewhere;\npub mod lists;\n";
        let a = "pub fn items() -> impl Iterator<Item = u8> {\n    std::iter::once(1)\n}\n\npub mod shapes {\n    pub struct Square;\n}\n";
        let lists = "use crate::a::items as make;\nuse crate::a::shapes::*;\n\n#[derive(Clone)]\npub struct Local;\n\npub fn forwarded() -> impl Iterator<Item = u8> {\n    make()\n}\n\npub fn square() -> impl Sized {\n    Square\n}\n";
        let elsewhere = "pub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/a.rs", a),
            ("src/lists.rs", lists),
            ("src/elsewhere.rs", elsewhere),
        ];
        let api = changes(&files, &[("src/a.rs", &non_send_items(a))]);
        let reported: Vec<_> = ["items", "forwarded", "square", "unrelated"]
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect();
        assert_eq!(reported, ["items", "forwarded"], "{api:?}");
        // 対照: glob の経路の module (`shapes`) の名前の変化は、今までどおり範囲の glob の変化になる
        let api = changes(
            &files,
            &[(
                "src/a.rs",
                &a.replace("pub mod shapes {", "#[allow(unused)]\npub mod shapes {"),
            )],
        );
        assert!(modified(&api, "square"), "{api:?}");
    }

    #[test]
    fn opaque_returns_follow_const_function_bodies_through_aliases() {
        let root = "mod sizes;\nuse sizes::width as count;\npub fn bytes() -> impl AsRef<[u8]> { [0u8; count()] }\n";
        let before = "pub const fn width() -> usize { 2 }\n";
        let after = "pub const fn width() -> usize { 3 }\n";
        let api = changes(
            &[("src/lib.rs", root), ("src/sizes.rs", before)],
            &[("src/sizes.rs", after)],
        );
        assert!(modified(&api, "bytes"), "{api:?}");
    }

    /// Issue #682 の公開ファイル群: 戻り値の型を宣言した `spell` を、use で取り込んで本体で呼ぶ関数と、無関係な
    /// 反復子を同じファイルに置く。
    const DECLARED_ROOT: &str = "pub mod kana;\npub mod meta;\npub mod numeric;\n";
    const DECLARED_KANA: &str = "pub type Reading = std::sync::Arc<str>;\n\npub(crate) fn spell(surface: &str) -> Option<Reading> {\n    if surface.is_empty() {\n        return None;\n    }\n    Some(surface.into())\n}\n";
    const DECLARED_META: &str = "pub struct Meta {\n    pub values: Vec<u8>,\n}\n";
    const DECLARED_NUMERIC: &str = r#"use crate::kana::spell;
use crate::meta::Meta;

pub fn literal(surface: &str) -> usize {
    spell(surface).map_or(0, |reading| reading.len())
}

pub fn entries(meta: &Meta) -> impl Iterator<Item = &u8> {
    meta.values.iter()
}

pub fn counted(surface: &str) -> impl Copy {
    literal(surface)
}

pub fn spelled(surface: &str) -> impl Iterator<Item = char> {
    spell(surface).into_iter().flat_map(|reading| reading.chars().collect::<Vec<_>>())
}

pub async fn fetched(surface: &str) -> usize {
    spell(surface).map_or(0, |reading| reading.len())
}

pub fn chained(surface: &str) -> impl std::future::Future<Output = usize> + '_ {
    fetched(surface)
}
"#;

    /// Issue #682 のファイル群で、`src/kana.rs` を `kana` から `changed` に変えたときの API の変化。
    fn declared_changes(kana: &str, changed: &str) -> ApiChanges {
        changes(
            &[
                ("src/lib.rs", DECLARED_ROOT),
                ("src/kana.rs", kana),
                ("src/meta.rs", DECLARED_META),
                ("src/numeric.rs", DECLARED_NUMERIC),
            ],
            &[("src/kana.rs", changed)],
        )
    }

    /// Issue #682: 戻り値の型を宣言した自由関数の本体だけの変更は型を変えないので、use 宣言や呼び出し元の本体を
    /// 経て無関係な不透明な戻り値へ広げない (`fetched` の future も変わらないので `chained` にも届かない)。
    /// 直接参照する不透明な関数には残す。
    #[test]
    fn opaque_returns_keep_body_only_changes_of_declared_returns_local() {
        let guard = "    if surface.is_empty() {\n";
        let api = declared_changes(
            DECLARED_KANA,
            &DECLARED_KANA.replace(guard, "    if surface.trim().is_empty() {\n"),
        );
        for name in ["entries", "counted", "chained"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
        for name in ["spelled", "fetched"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }

        // 対照: 戻り値の型の別名が `Send` でない型になれば、呼び出しを経て隠れた型に届く (`fetched` の future を
        // 経て `chained` まで)。
        let api = declared_changes(
            DECLARED_KANA,
            &DECLARED_KANA.replace("std::sync::Arc<str>", "std::rc::Rc<str>"),
        );
        for name in ["spelled", "fetched", "chained"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }

        // 対照: マクロを含む本体は展開を確かめないので、本体の変更を従来どおり型の変化として伝える (`fetched` の
        // future を経て `chained` まで)。
        let api = declared_changes(
            DECLARED_KANA,
            &DECLARED_KANA.replace(
                guard,
                "    if !matches!(surface.chars().next(), Some('a'..='z')) {\n",
            ),
        );
        assert!(modified(&api, "chained"), "{api:?}");
    }

    /// Issue #682: 本体の変更を型の変化として伝える関数 (マクロを含む) を呼ぶ、戻り値の型を宣言した未変更の関数で
    /// 伝播が止まり、その関数を取り込む use 宣言と同じファイルの無関係な不透明な戻り値には広げない。足した関数を
    /// 本体で呼ぶように変えても同じ。
    #[test]
    fn opaque_returns_stop_at_declared_returns_of_unchanged_callers() {
        let root = "pub mod fill;\npub mod kana;\npub mod meta;\npub mod numeric;\n";
        let fill = "pub(crate) fn fill(slot: &mut Option<std::sync::Arc<str>>, surface: &str) {\n    *slot = crate::kana::spell(surface);\n}\n";
        let numeric = "use crate::fill::fill;\nuse crate::meta::Meta;\n\npub fn entries(meta: &Meta) -> impl Iterator<Item = &u8> {\n    meta.values.iter()\n}\n\npub fn filled(surface: &str) -> impl Sized {\n    let mut slot = None;\n    fill(&mut slot, surface);\n    slot\n}\n";
        let kana = "pub(crate) fn spell(surface: &str) -> Option<std::sync::Arc<str>> {\n    let mut reading = String::new();\n    for c in surface.chars() {\n        reading.push(c.to_ascii_uppercase());\n    }\n    Some(reading.into())\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/fill.rs", fill),
            ("src/kana.rs", kana),
            ("src/meta.rs", DECLARED_META),
            ("src/numeric.rs", numeric),
        ];
        let guarded = kana.replace(
            "    let mut reading",
            "    if !matches!(surface.chars().next(), Some('a'..='z')) {\n        return None;\n    }\n    let mut reading",
        );
        // 足した関数 `letters` (不透明な戻り値) を、戻り値の型を宣言した `spell` が本体で呼ぶ。
        let added = kana.replace(
            "pub(crate) fn spell",
            "fn letters(surface: &str) -> impl Iterator<Item = char> + '_ {\n    surface.chars().map(|c| c.to_ascii_uppercase())\n}\n\npub(crate) fn spell",
        )
        .replace(
            "    let mut reading = String::new();\n    for c in surface.chars() {\n        reading.push(c.to_ascii_uppercase());\n    }\n    Some(reading.into())\n",
            "    Some(letters(surface).collect::<String>().into())\n",
        );
        for changed in [&guarded, &added] {
            let api = changes(&files, &[("src/kana.rs", changed)]);
            for name in ["entries", "filled"] {
                assert!(!modified(&api, name), "{name}: {api:?}");
            }
        }
    }

    /// Issue #692 の公開ファイル群: 非公開の定数 `CHARS` を本体で読むメソッド `of` と、同じ名前の別の型の
    /// メソッド `Level::of` を呼ぶ不透明な戻り値の `levels`。`anchored` は `Anchors::of` を呼ぶ。
    const METHOD_ROOT: &str = "pub mod anchors;\npub mod levels;\n";
    const METHOD_LEVELS: &str = "pub struct Level(pub u8);\n\nimpl Level {\n    pub fn of(x: u8) -> Self {\n        Self(x)\n    }\n}\n\npub fn levels(xs: &[u8]) -> impl Iterator<Item = Level> + '_ {\n    xs.iter().map(|&x| Level::of(x))\n}\n";
    /// `CHARS` を読むメソッド `of` の置き方 (inherent impl、trait の impl、trait の既定の本体)。
    const METHOD_HOLDERS: [(&str, &str); 3] = [
        (
            "inherent impl",
            "impl Anchors<Unit> {\n    pub fn of(c: char) -> Self {\n        Self(CHARS.iter().filter(|&&x| x == c).count())\n    }\n}\n",
        ),
        (
            "trait impl",
            "pub trait Of {\n    fn of(c: char) -> Self;\n}\n\nimpl Of for Anchors<Unit> {\n    fn of(c: char) -> Self {\n        Self(CHARS.iter().filter(|&&x| x == c).count())\n    }\n}\n",
        ),
        (
            "trait default body",
            "pub trait Of {\n    fn of(c: char) -> usize {\n        CHARS.iter().filter(|&&x| x == c).count()\n    }\n}\n\nimpl Of for Anchors<Unit> {}\n",
        ),
    ];

    /// `CHARS` の値 `chars` と型別名 `Unit` の値 `unit` で、`of` を `holder` に置いた `src/anchors.rs`。
    fn method_anchors(holder: &str, chars: &str, unit: &str) -> String {
        format!(
            "const CHARS: &[char] = {chars};\n\npub type Unit = {unit};\n\npub struct Anchors<T>(pub T);\n\n{holder}\npub fn anchored(text: &str) -> impl Sized + '_ {{\n    text.chars().map(Anchors::of).collect::<Vec<_>>()\n}}\n"
        )
    }

    /// Issue #692 のファイル群で、`src/anchors.rs` を (`old`) から (`new`) に変えたときの API の変化。組は
    /// `of` の置き方、`CHARS` の値、`Unit` の値。
    fn method_changes(old: (&str, &str, &str), new: (&str, &str, &str)) -> ApiChanges {
        changes(
            &[
                ("src/lib.rs", METHOD_ROOT),
                ("src/anchors.rs", &method_anchors(old.0, old.1, old.2)),
                ("src/levels.rs", METHOD_LEVELS),
            ],
            &[("src/anchors.rs", &method_anchors(new.0, new.1, new.2))],
        )
    }

    /// Issue #692: impl・trait の中のメソッドの型も、宣言と囲む impl・trait の見出しで決まる。本体が読む定数の値の
    /// 変化はメソッドの名前の変化にせず、同じ名前の別の型のメソッドを呼ぶ `levels` にも、そのメソッドを呼ぶ
    /// `anchored` にも広げない (inherent impl・trait の impl・trait の既定の本体のどれでも)。
    #[test]
    fn opaque_returns_keep_method_bodies_local() {
        for (case, holder) in METHOD_HOLDERS {
            let api = method_changes(
                (holder, "&['a', 'b']", "usize"),
                (holder, "&['a', 'b', 'c']", "usize"),
            );
            for name in ["levels", "anchored"] {
                assert!(!modified(&api, name), "{case}: {name}: {api:?}");
            }
        }
    }

    /// Issue #692 の対照: メソッドの宣言の分 (囲む impl の見出しの名前を含む) の変化は今までどおり伝える。展開の
    /// 見えない属性の付く impl (`#[async_trait]` など、中のメソッドを書き換え得る) と、`const`・`async` の
    /// メソッドは候補にせず、本体に届いた変化をメソッドの名前で伝える。メソッドの本体そのものを変えれば、名前で
    /// 直接参照する不透明な関数には残す (Issue #682 と同じ)。
    #[test]
    fn opaque_returns_follow_method_headers_and_rewritable_methods() {
        let inherent = METHOD_HOLDERS[0].1;
        // 囲む impl の見出しだけが名指す型別名を `Send` でない型にすると、`Anchors::of` の戻り値が変わる
        let api = method_changes(
            (inherent, "&['a', 'b']", "usize"),
            (inherent, "&['a', 'b']", "std::rc::Rc<usize>"),
        );
        assert!(modified(&api, "anchored"), "{api:?}");
        for (case, holder) in [
            (
                "impl with an attribute macro",
                inherent.replace("impl Anchors<Unit>", "#[helper::rewrite]\nimpl Anchors<Unit>"),
            ),
            (
                "const method",
                inherent.replace(
                    "pub fn of(c: char) -> Self {\n        Self(CHARS.iter().filter(|&&x| x == c).count())",
                    "pub const fn of(c: char) -> Self {\n        Self(CHARS.len() + c as usize)",
                ),
            ),
            (
                "async method",
                inherent.replace("pub fn of", "pub async fn of"),
            ),
        ] {
            let api = method_changes(
                (&holder, "&['a', 'b']", "usize"),
                (&holder, "&['a', 'b', 'c']", "usize"),
            );
            assert!(modified(&api, "levels"), "{case}: {api:?}");
        }
        // 本体そのものの変更は、名前で直接参照する `anchored` に残す
        let api = method_changes(
            (inherent, "&['a', 'b']", "usize"),
            (
                &inherent.replace("x == c", "x != c"),
                "&['a', 'b']",
                "usize",
            ),
        );
        assert!(modified(&api, "anchored"), "{api:?}");
        // 本体と囲む impl の見出しが一緒に変わった版の組は、本体だけの変更として扱わず、戻り値の型が本体で決まる
        // 非公開の関数 (`helper`) を経て `indirect` にも伝える。対照: 本体だけの変更は `helper` に伝えない
        let caller = "fn helper(c: char) -> impl Sized {\n    Anchors::of(c)\n}\n\npub fn indirect(text: &str) -> impl Sized + '_ {\n    text.chars().map(helper).collect::<Vec<_>>()\n}\n";
        let with_caller = format!("{inherent}\n{caller}");
        let body = with_caller.replace("x == c", "x != c");
        let header = body.replace(
            "impl Anchors<Unit> {",
            "impl Anchors<Unit>\nwhere\n    Unit: Copy,\n{",
        );
        for (case, after, reported) in [
            ("body only", &body, false),
            ("body and header", &header, true),
        ] {
            let api = method_changes(
                (&with_caller, "&['a', 'b']", "usize"),
                (after, "&['a', 'b']", "usize"),
            );
            assert_eq!(modified(&api, "indirect"), reported, "{case}: {api:?}");
        }
    }

    /// Issue #682: 別の module に足した非公開の関数と同名の局所変数は、その関数を指さないので、本体が型に効く
    /// 関数 (不透明な戻り値・async) でも依存にしない。引数を持つクロージャが捕捉して読む位置と `if let` の値
    /// (let chain の中も) も同じ。足した関連関数も同じ。展開の見えない属性の付く関数 (局所変数を足した関数の呼び出しに
    /// 書き換え得る) と、同じ関数が足した関数も呼ぶときは、従来どおり伝える。名指せる module の広い関数の追加
    /// (glob の定数を隠し得る) と、展開の見えない属性の付いた関数の追加 (展開が項目を作り得る) も伝える。
    #[test]
    fn opaque_returns_ignore_new_functions_named_like_locals() {
        let root = "pub mod kana;\npub mod numeric;\n";
        let kana = "pub struct Kana;\n\npub(crate) fn letters(surface: &str) -> usize {\n    surface.len()\n}\n";
        let numeric = r#"pub fn counted(n: usize) -> impl Copy {
    let spelling = n + 1;
    spelling
}

pub async fn awaited(n: usize) -> usize {
    let spelling = n + 2;
    spelling
}

pub fn captured<'a>(words: &'a [&'a str]) -> impl Iterator<Item = usize> + 'a {
    let spelling = words.len();
    words.iter().map(move |word| word.len() + spelling)
}

pub fn optional(n: Option<usize>) -> impl Copy {
    let spelling = n;
    if let Some(value) = spelling { value } else { 0 }
}

pub fn bounded(n: Option<usize>, limit: usize) -> impl Copy {
    let spelling = n;
    if let Some(value) = spelling && value < limit.min(9) { value } else { 0 }
}

#[trace::instrument]
pub fn traced(n: usize) -> impl Copy {
    let spelling = n + 3;
    spelling
}
"#;
        let spelling = "\npub(crate) fn spelling(surface: &str) -> impl Iterator<Item = char> + '_ {\n    surface.chars()\n}\n";
        let locals = ["counted", "awaited", "captured", "optional", "bounded"];
        let files = [
            ("src/lib.rs", root),
            ("src/kana.rs", kana),
            ("src/numeric.rs", numeric),
        ];
        let hidden = spelling.replace("pub(crate) fn", "fn");
        let method = "\nimpl Kana {\n    pub fn spelling(&self) -> impl Iterator<Item = char> {\n        \"\".chars()\n    }\n}\n";
        for added in [hidden.as_str(), method] {
            let api = changes(&files, &[("src/kana.rs", &format!("{kana}{added}"))]);
            for name in locals {
                assert!(!modified(&api, name), "{name}: {api:?}");
            }
            assert!(modified(&api, "traced"), "{api:?}");
        }

        // 対照: crate 全体で名指せる関数と、展開の見えない属性の付いた関数の追加は、局所変数のパターンの意味を
        // 変え得るので伝える。
        let attributed = hidden.replace("\nfn spelling", "\n#[trace::instrument]\nfn spelling");
        for added in [spelling, attributed.as_str()] {
            let api = changes(&files, &[("src/kana.rs", &format!("{kana}{added}"))]);
            for name in locals {
                assert!(modified(&api, name), "{name}: {api:?}");
            }
        }

        // 対照: 局所変数と同名の関数の呼び出しが同じ関数に並べば、呼び先の反復子が `Send` でなくなる変化を伝える。
        let calling = format!(
            "{numeric}\npub fn skipped(surface: &str) -> impl Iterator<Item = char> + '_ {{\n    let spelling = surface.len() / 2;\n    crate::kana::spelling(surface).skip(spelling)\n}}\n"
        );
        let held = spelling.replace(
            "    surface.chars()\n",
            "    let held = std::rc::Rc::new(());\n    surface.chars().inspect(move |_| {\n        let _ = &held;\n    })\n",
        );
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/kana.rs", &format!("{kana}{spelling}")),
                ("src/numeric.rs", &calling),
            ],
            &[("src/kana.rs", &format!("{kana}{held}"))],
        );
        assert!(modified(&api, "skipped"), "{api:?}");
        for name in locals {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #698: クロージャの引数 (`|id| *id`・`|&id| id`・`|(id, _)| *id`・関数の引数の呼び出し) は、同じ名前の
    /// 関数の中身の変化を受けない。関数の引数と `let` (Issue #682) と同じ。
    #[test]
    fn opaque_returns_keep_closure_parameters_local() {
        let root = r#"pub mod a;

pub fn param(id: u8) -> impl Copy {
    id
}

pub fn closure(v: &[u8]) -> impl Iterator<Item = u8> + '_ {
    v.iter().map(|id| *id)
}

pub fn reference(v: &[u8]) -> impl Iterator<Item = u8> + '_ {
    v.iter().map(|&id| id)
}

pub fn tuple(v: &[(u8, u8)]) -> impl Iterator<Item = u8> + '_ {
    v.iter().map(|(id, _)| *id)
}

pub fn called(v: &[fn() -> u8]) -> impl Iterator<Item = u8> + '_ {
    v.iter().map(|id| id())
}

pub fn named(v: &[u8]) -> impl Iterator<Item = u8> + '_ {
    v.iter().map(|x| *x + a::id() as u8)
}
"#;
        let locals = ["param", "closure", "reference", "tuple", "called"];
        let old = [
            ("src/lib.rs", root),
            (
                "src/a.rs",
                "pub fn id() -> u8 {
    1
}
",
            ),
        ];
        let api = changes(
            &old,
            &[(
                "src/a.rs",
                "pub fn id() -> u16 {
    1
}
",
            )],
        );
        for name in locals {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
        // 対照: 関数を名指す呼び出しには届く。
        assert!(modified(&api, "named"), "{api:?}");

        // 対照: 関数を同じ名前の定数に替えると、パターンの意味を変え得る (定数のパターンになり得る) ので伝える。
        let api = changes(
            &old,
            &[(
                "src/a.rs",
                "pub const id: u8 = 1;
",
            )],
        );
        for name in ["closure", "reference", "tuple", "called"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #682: ブロックの glob が取り込む module に足した公開の関数は、外側の module の同名の定数を隠し、
    /// `let` のパターンを定数から束縛に変える (クロージャが値を捕捉して `Send` でなくなる)。局所の値の束縛に
    /// 見えても伝える。この構成では、同じ名前の定数の宣言を経ても変化が届く。関数の追加を局所の束縛で
    /// 止めない扱いそのものは、`opaque_returns_ignore_new_functions_named_like_locals` の対照 (pub(crate) の
    /// 関数の追加) で確かめる。
    #[test]
    fn opaque_returns_follow_new_functions_that_rebind_patterns() {
        let root = "pub mod consts;
pub mod held;
pub mod kana;
";
        let consts = "use core::marker::PhantomData;

#[derive(PartialEq, Eq)]
pub struct Marker(pub PhantomData<*const ()>);
";
        let held = "use crate::consts::Marker;

#[allow(non_upper_case_globals)]
const spelling: Marker = Marker(core::marker::PhantomData);

pub fn held() -> impl Fn() -> usize {
    use crate::kana::*;
    let spelling = Marker(core::marker::PhantomData);
    move || core::mem::size_of_val(&spelling)
}
";
        let kana = "pub fn other() {}
";
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/consts.rs", consts),
                ("src/held.rs", held),
                ("src/kana.rs", kana),
            ],
            &[(
                "src/kana.rs",
                &format!(
                    "{kana}
pub fn spelling() {{}}
"
                ),
            )],
        );
        assert!(modified(&api, "held"), "{api:?}");
    }

    /// Issue #682: impl の見出しの const generics の式が呼ぶ関数の変更は、局所変数が同名でも、見出しの型を経て
    /// メソッドの隠れた型を変える (`&Ring<32>` は `Send` でない)。
    #[test]
    fn opaque_returns_follow_impl_headers_named_like_locals() {
        let ring = "pub struct Ring<const N: usize>(pub *const u8);\nunsafe impl Sync for Ring<16> {}\n\nconst fn capacity() -> usize {\n    16\n}\n\nimpl Ring<{ capacity() }> {\n    pub fn view(&self) -> impl Copy + '_ {\n        let capacity = self;\n        capacity\n    }\n}\n";
        let api = changes(
            &[("src/lib.rs", "pub mod ring;\n"), ("src/ring.rs", ring)],
            &[("src/ring.rs", &ring.replace("    16\n", "    32\n"))],
        );
        assert!(modified(&api, "Ring.view"), "{api:?}");
    }

    #[test]
    fn opaque_returns_keep_local_calls_when_only_helper_visibility_changes() {
        let before = r#"
mod keys {
    fn drop(_: ()) -> std::rc::Rc<u8> { std::rc::Rc::new(1) }
    pub fn value() -> std::rc::Rc<u8> { drop(()) }
}
pub fn items() -> impl Sized { keys::value() }
pub mod consumer {
    use super::keys::*;
    pub fn selected() -> impl Sized { drop(()) }
}
"#;
        let visible = before.replace("fn drop(", "pub(super) fn drop(");
        for (old, new) in [(before, visible.as_str()), (visible.as_str(), before)] {
            let api = changes(&[("src/lib.rs", old)], &[("src/lib.rs", new)]);
            assert!(!modified(&api, "items"), "{api:?}");
            // glob から見えるようになった drop と prelude の drop では戻り値が違う。
            assert!(modified(&api, "selected"), "{api:?}");
        }
    }

    #[test]
    fn opaque_returns_resolve_private_helpers_in_their_own_module() {
        let root = "pub mod landing;\npub mod warehouse;\n";
        let other = "fn limit() -> u8 { 1 }\npub fn preview() -> u8 { limit() }\n";
        let warehouse = "fn r#limit() -> u8 { 20 }\npub async fn inventory() -> u8 { limit() }\npub fn count() -> impl Copy { limit() }\npub async fn from_self() -> u8 { self::limit() }\npub async fn from_crate() -> u8 { crate::warehouse::limit() }\n";
        let files = [
            ("src/lib.rs", root),
            ("src/landing.rs", other),
            ("src/warehouse.rs", warehouse),
        ];
        let local_change = warehouse.replace("20", "30");
        let unrelated_change = other.replace("1", "2");
        for (update, expected) in [
            (("src/landing.rs", unrelated_change.as_str()), false),
            (("src/warehouse.rs", local_change.as_str()), true),
        ] {
            let api = changes(&files, &[update]);
            for name in ["inventory", "count", "from_self", "from_crate"] {
                assert_eq!(modified(&api, name), expected, "{name}: {api:?}");
            }
        }
    }

    #[test]
    fn opaque_returns_distinguish_private_types_in_sibling_modules() {
        let draft = "type Count = u8;\npub(self) struct Tally { count: Count }\n\
            pub struct Parcel(Tally);\npub type Published = Parcel;\n\
            pub fn value() -> impl Sized { None::<Tally> }\n\
            pub mod child { pub fn item() -> impl Sized { None::<super::Tally> } }";
        let ledger = "struct Tally { rows: Vec<u32> }\n\
            pub fn totals() -> impl Iterator<Item = u32> {\n\
                None::<Tally>.into_iter().flat_map(|tally| tally.rows)\n\
            }";
        let root = "pub mod draft;\npub mod ledger;\n\
            pub fn exported() -> impl Sized { draft::value() }\n\
            pub fn aliased() -> impl Sized { None::<draft::Published> }";
        let files = [
            ("src/lib.rs", root),
            ("src/draft.rs", draft),
            ("src/ledger.rs", ledger),
        ];
        for changed in [
            draft.replace("count: Count", "count: Count, extra: std::rc::Rc<u8>"),
            draft.replace("type Count = u8", "type Count = std::rc::Rc<u8>"),
        ] {
            let api = changes(&files, &[("src/draft.rs", &changed)]);
            assert!(!modified(&api, "totals"), "{api:?}");
            for name in ["value", "item", "exported", "aliased"] {
                assert!(modified(&api, name), "{name}: {api:?}");
            }
        }
        let changed = ledger.replace("rows: Vec<u32>", "guard: std::rc::Rc<u8>, rows: Vec<u32>");
        let api = changes(&files, &[("src/ledger.rs", &changed)]);
        assert!(modified(&api, "totals"), "{api:?}");
        for name in ["value", "item", "exported", "aliased"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
    }

    #[test]
    fn opaque_returns_keep_private_types_reached_through_included_files() {
        let draft = "struct Tally { count: u8 }\n\
            pub mod included { include!(\"ledger/stored.rs\"); }";
        let stored = "pub fn held() -> impl Sized { None::<super::Tally> }";
        let api = changes(
            &[
                ("src/lib.rs", "pub mod draft;\npub mod ledger;"),
                ("src/draft.rs", draft),
                ("src/ledger.rs", "struct Tally;\npub mod stored;"),
                ("src/ledger/stored.rs", stored),
            ],
            &[(
                "src/draft.rs",
                &draft.replace("count: u8", "count: std::rc::Rc<u8>"),
            )],
        );
        assert!(modified(&api, "held"), "{api:?}");
    }

    #[test]
    fn opaque_returns_keep_shadowed_and_transitive_helper_calls() {
        let root = "pub mod landing;\npub mod warehouse;\n";
        let helper = "pub(super) async fn limit() { let held = (); std::future::pending::<()>().await; drop(held); }";
        let api_source = r#"async fn limit() {}
pub async fn local() { limit().await }
pub async fn qualified() { crate::landing::limit().await }
pub async fn alias() { use crate::landing::limit as run; run().await }
pub async fn imported() { use crate::landing::limit; limit().await }
pub async fn glob() { use crate::landing::*; limit().await }
pub async fn mixed() { limit().await; crate::landing::limit().await }
pub async fn by_macro() { macro_rules! call { () => { crate::landing::limit() }; } call!().await }
pub mod bridge {
    async fn limit() { crate::landing::limit().await }
    pub async fn indirect() { limit().await }
}
pub mod conditional {
    #[cfg(feature = "wide")] async fn limit() {}
    #[cfg(not(feature = "wide"))] use crate::landing::limit;
    pub async fn choose() { limit().await }
}
"#;
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/landing.rs", helper),
                ("src/warehouse.rs", api_source),
            ],
            &[(
                "src/landing.rs",
                &helper.replace("held = ()", "held = std::rc::Rc::new(())"),
            )],
        );
        for name in [
            "qualified",
            "alias",
            "imported",
            "glob",
            "mixed",
            "by_macro",
            "indirect",
            "choose",
        ] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
        assert!(!modified(&api, "local"), "{api:?}");
    }

    #[test]
    fn opaque_returns_follow_other_file_helpers_and_async_bodies() {
        let root = "mod hidden;\npub fn produce() -> impl Copy { hidden::make() }\npub async fn future() { hidden::wait().await; }\npub fn ordinary() -> u8 { hidden::plain() }\n";
        let before = "type Hidden = ();\npub fn make() -> Hidden { Hidden::default() }\npub async fn wait() { let held = (); std::future::ready(()).await; drop(held); }\npub fn plain() -> u8 { 0 }\n";
        let after = "type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\npub fn make() -> Hidden { Hidden::default() }\npub async fn wait() { let held = std::rc::Rc::new(()); std::future::ready(()).await; drop(held); }\npub fn plain() -> u8 { 1 }\n";
        let api = changes(
            &[("src/lib.rs", root), ("src/hidden.rs", before)],
            &[("src/hidden.rs", after)],
        );
        assert!(modified(&api, "produce"), "{api:?}");
        assert!(modified(&api, "future"), "{api:?}");
        assert!(!modified(&api, "ordinary"), "{api:?}");
        assert!(!modified(&api, "make"), "{api:?}");
        for (imported, name) in [
            ("Hidden", "crate::Hidden"),
            ("Hidden as Selected", "crate::Selected"),
            ("*", "Hidden"),
        ] {
            let root = format!(
                "mod a {{ pub type Hidden = (); }}\nmod b {{ pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>; }}\nuse a::{imported};\npub mod api;\n"
            );
            let api_source = format!(
                "{}pub fn produce() -> impl Copy {{ {name}::default() }}\n",
                if imported == "*" {
                    "use super::*;\n"
                } else {
                    ""
                },
            );
            let changed = root.replace("use a::", "use b::");
            let api = changes(
                &[("src/lib.rs", &root), ("src/api.rs", &api_source)],
                &[("src/lib.rs", &changed)],
            );
            assert!(modified(&api, "produce"), "{imported}: {api:?}");
        }
        let root = "mod a { pub type Other = (); }\nmod b { pub type Other = u8; }\nuse a::Other;\npub mod api;\n";
        let changed = root.replace("use a::", "use b::");
        let api = changes(
            &[
                ("src/lib.rs", root),
                (
                    "src/api.rs",
                    "type Hidden = ();\npub fn produce() -> impl Copy { Hidden::default() }\n",
                ),
            ],
            &[("src/lib.rs", &changed)],
        );
        assert!(!modified(&api, "produce"), "{api:?}");
    }

    #[test]
    fn opaque_returns_propagate_reverse_order_dependency_chains() {
        let mut source = String::new();
        for index in 0..512 {
            source.push_str(&format!("type A{index:04} = A{:04};\n", index + 1));
        }
        source.push_str("type A0512 = ();\ntype Unrelated = ();\npub fn produce() -> impl Copy { A0000::default() }\n");
        let after = source.replace("type A0512 = ();", "type A0512 = u8;");
        let strip = ts_strip_internal::StripInternal::disabled();
        let mut old = Snapshot::default();
        let mut new = Snapshot::default();
        old.add(
            "src/lib.rs",
            source.as_bytes(),
            &strip,
            &FilePlacement::unknown(),
        )
        .unwrap();
        new.add(
            "src/lib.rs",
            after.as_bytes(),
            &strip,
            &FilePlacement::unknown(),
        )
        .unwrap();
        let changed = changed_names(&old, &new);
        assert!(changed.contains_key("A0000"));
        assert!(changed.contains_key("produce"));
        assert!(!changed.contains_key("Unrelated"));
        assert!(changed_names(&old, &old).is_empty());
    }

    /// Issue #381: 宣言は自分の module の範囲の印だけを参照し (入れ子の深い module で、祖先の全ての印を宣言ごとに
    /// 持たない)、外側の module の範囲の glob の変化は、範囲の印の子へのつながりで内側の宣言に届く。
    #[test]
    fn opaque_returns_mark_only_their_own_module_scope() {
        let depth = 64;
        let mut source = String::from("use crate::a::*;\n");
        for index in 0..depth {
            source.push_str(&format!(
                "pub mod m{index:04} {{\npub fn f{index:04}() -> impl Copy {{ 0u8 }}\n"
            ));
        }
        source.push_str(&"}\n".repeat(depth));
        let after = source.replace("use crate::a::*;", "use crate::b::*;");
        let strip = ts_strip_internal::StripInternal::disabled();
        let placement = FilePlacement {
            modules: Some(vec![Vec::new()]),
            tests: None,
            index: None,
        };
        let mut old = Snapshot::default();
        let mut new = Snapshot::default();
        old.add("src/lib.rs", source.as_bytes(), &strip, &placement)
            .unwrap();
        new.add("src/lib.rs", after.as_bytes(), &strip, &placement)
            .unwrap();
        for declaration in new.declarations.values().flatten() {
            let markers = declaration
                .references
                .iter()
                .filter(|name| name.starts_with(GLOB_SCOPE))
                .count();
            assert_eq!(markers, 1, "{}", declaration.name);
        }
        let changed = changed_names(&old, &new);
        let innermost = format!("f{:04}", depth - 1);
        let declaration = new
            .declarations
            .values()
            .flatten()
            .find(|declaration| declaration.name == innermost)
            .unwrap();
        let function = declaration.public.as_ref().unwrap();
        assert!(affected(
            &function.references,
            &declaration.local_names,
            &declaration.path_only,
            None,
            &[],
            &changed
        ));
        assert!(changed_names(&old, &old).is_empty());
    }

    #[test]
    fn opaque_returns_keep_deep_private_module_dependencies_local() {
        let modules: Vec<_> = (0..512).map(|index| format!("m{index:04}")).collect();
        let mut source = String::new();
        for name in &modules {
            source.push_str(&format!("mod {name} {{\n"));
        }
        source.push_str("type Hidden = ();\npub fn produce() -> impl Copy { Hidden::default() }\n");
        source.push_str(&"}\n".repeat(modules.len()));
        let after = source.replace("type Hidden = ();", "type Hidden = u8;");
        let strip = ts_strip_internal::StripInternal::disabled();
        let mut old = Snapshot::default();
        let mut new = Snapshot::default();
        old.add(
            "src/lib.rs",
            source.as_bytes(),
            &strip,
            &FilePlacement::unknown(),
        )
        .unwrap();
        new.add(
            "src/lib.rs",
            after.as_bytes(),
            &strip,
            &FilePlacement::unknown(),
        )
        .unwrap();
        let changed = changed_names(&old, &new);
        assert!(changed.contains_key("produce"));
        assert!(!changed.contains_key("m0000"));
        let declaration = new
            .declarations
            .values()
            .flatten()
            .find(|declaration| declaration.public.is_some())
            .unwrap();
        let function = declaration.public.as_ref().unwrap();
        assert!(affected(
            &function.references,
            &declaration.local_names,
            &declaration.path_only,
            None,
            &[],
            &changed
        ));
        assert_eq!(
            super::super::rust_declarations::inline_module_of(&function.context).as_deref(),
            Some(modules.join("::").as_str()),
        );
        assert!(changed_names(&old, &old).is_empty());
    }

    #[test]
    fn opaque_returns_keep_format_comments_unrelated_and_inactive_changes_outside() {
        let before = "type Hidden = ();\nfn helper() -> Hidden { Hidden::default() }\nfn unrelated() -> u8 { 0 }\npub fn produce() -> impl Copy { helper() }\npub fn ordinary() -> u8 { 0 }\n";
        let after = "type Hidden = /* same */ ( );\nfn helper() -> Hidden { /* same */ Hidden :: default ( ) }\nfn unrelated() -> u8 { 1 }\npub fn produce() -> impl Copy {\n helper() // same\n}\npub fn ordinary() -> u8 { 1 }\n";
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
        assert!(api.modified.is_empty(), "{api:?}");
        let before = "#[cfg(feature = \"wide\")]\ntype Hidden = ();\n#[cfg(not(feature = \"wide\"))]\ntype Hidden = u8;\n#[cfg(feature = \"wide\")]\npub fn produce() -> impl Copy { Hidden::default() }\n";
        let after = before.replace("type Hidden = u8;", "type Hidden = u16;");
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(!modified(&api, "produce"), "{api:?}");
        for header in [
            "#[cfg(feature = \"wide\")]\npub mod nested {\n",
            "pub mod nested {\n#![cfg(feature = \"wide\")]\n",
        ] {
            let before = format!(
                "{header}#[cfg(feature = \"wide\")]\ntype Hidden = ();\n#[cfg(not(feature = \"wide\"))]\ntype Hidden = u8;\npub fn produce() -> impl Copy {{ Hidden::default() }}\n}}\n"
            );
            let after = before.replace("type Hidden = u8;", "type Hidden = u16;");
            let api = changes(&[("src/lib.rs", &before)], &[("src/lib.rs", &after)]);
            assert!(!modified(&api, "produce"), "{header}: {api:?}");
            let after = before.replace("type Hidden = ();", "type Hidden = u32;");
            let api = changes(&[("src/lib.rs", &before)], &[("src/lib.rs", &after)]);
            assert!(modified(&api, "produce"), "{header}: {api:?}");
        }
        let before = "#[cfg(feature = \"wide\")]\npub fn produce() -> impl Copy { 0u8 }\n";
        let after = before.replace("cfg(feature = \"wide\")", "cfg(all(feature = \"wide\"))");
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(!modified(&api, "produce"), "{api:?}");
    }

    /// Issue #382 のテストの root。不透明な戻り値の公開の関数 ([`TEST_MODULE_OPAQUE`]) と、テストの module
    /// を置く `other`。
    const TEST_MODULE_ROOT: &str = "pub mod other;\npub fn opaque() -> impl Copy { 0u8 }\npub async fn future() {}\npub fn items(values: &[u8]) -> impl Iterator<Item = &u8> { values.iter() }\npub struct Client;\nimpl Client {\n    pub async fn get(&self) -> u8 { 0 }\n}\n";
    const TEST_MODULE_OTHER: &str = "pub fn helper() -> u8 { 1 }\n";
    /// テストの helper (テストでない build にもある) とテストの関数を持つ、glob で取り込む module のファイル。
    const GLOB_TESTS: &str = "use super::*;\n\npub(crate) fn shown() -> String {\n    format!(\"{}\", helper())\n}\n\n#[test]\nfn helper_is_one() {\n    assert_eq!(helper(), 1);\n}\n";
    const TEST_MODULE_OPAQUE: [&str; 4] = ["opaque", "future", "items", "Client.get"];

    /// `src/other.rs` の末尾に `extra` を足したソース。
    fn other_with(extra: &str) -> String {
        format!("{TEST_MODULE_OTHER}{extra}")
    }

    /// `old` をコミットし、`new` に書き換えたとき、[`TEST_MODULE_OPAQUE`] のうち modified に出たものと、
    /// 解析の打ち切り。
    fn opaque_reported(
        old: &[(&str, &str)],
        new: &[(&str, String)],
    ) -> (Vec<&'static str>, Vec<TruncationInfo>) {
        let new: Vec<_> = new
            .iter()
            .map(|(path, source)| (*path, source.as_str()))
            .collect();
        let api = changes(old, &new);
        let reported = TEST_MODULE_OPAQUE
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect();
        (reported, api.parse_truncations)
    }

    /// テストでない build の `Hidden = outside` を返す `produce` と、テストの module の中の同じ名前の型
    /// `Hidden = inside` を持つ root。
    fn hidden_root(outside: &str, inside: &str) -> String {
        format!(
            "{TEST_MODULE_ROOT}type Hidden = {outside};\npub fn produce() -> impl Copy {{ Hidden::default() }}\n#[cfg(test)]\nmod tests {{\n    type Hidden = {inside};\n}}\n"
        )
    }

    /// Issue #382: テストの module (旧新の両方でテストの build にだけある宣言の module か、その中) の変化は、
    /// テストでない build の公開の契約に関わらないので、依存の変化の起点にも伝播の中継にもしない
    /// (`rust_dependencies/dependents.rs` と同じ約束)。`#[cfg(test)]` のほか、`test` を `all(..)` の引数に書いた
    /// 条件の module も同じ (Issue #693)。
    #[test]
    fn opaque_returns_ignore_test_module_changes() {
        let base = [
            ("src/lib.rs", TEST_MODULE_ROOT),
            ("src/other.rs", TEST_MODULE_OTHER),
        ];
        let existing = [
            ("src/lib.rs", TEST_MODULE_ROOT.to_owned()),
            ("src/other.rs", other_with("#[cfg(test)]\nmod tests;\n")),
            (
                "src/other/tests.rs",
                GLOB_TESTS.replace("use super::*;", "use super::helper;"),
            ),
        ];
        let existing: Vec<_> = existing
            .iter()
            .map(|(path, source)| (*path, source.as_str()))
            .collect();
        for (case, old, new) in [
            // 誤検出の再現: 別ファイルのテストの module を、glob の import ごと足す
            (
                "test module file with a glob",
                &base[..],
                vec![
                    ("src/other.rs", other_with("#[cfg(test)]\nmod tests;\n")),
                    ("src/other/tests.rs", GLOB_TESTS.to_owned()),
                ],
            ),
            // インラインのテストの module
            (
                "inline test module with a glob",
                &base[..],
                vec![(
                    "src/other.rs",
                    other_with(
                        "#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn t() {\n        assert_eq!(helper(), 1);\n    }\n}\n",
                    ),
                )],
            ),
            // 既にあるテストの module の import を glob に変える
            (
                "existing test module gains a glob",
                &existing[..],
                vec![("src/other/tests.rs", GLOB_TESTS.to_owned())],
            ),
            // `test` を `all(..)` の引数に書いたテストの module (Issue #693)
            (
                "inline test module conditioned on all(test, ..)",
                &base[..],
                vec![(
                    "src/other.rs",
                    other_with(
                        "#[cfg(all(test, feature = \"wide\"))]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn t() {\n        assert_eq!(helper(), 1);\n    }\n}\n",
                    ),
                )],
            ),
            (
                "test module file conditioned on all(.., test)",
                &base[..],
                vec![
                    (
                        "src/other.rs",
                        other_with("#[cfg(all(feature = \"wide\", test))]\nmod tests;\n"),
                    ),
                    ("src/other/tests.rs", GLOB_TESTS.to_owned()),
                ],
            ),
            // `#[path]` で置いたテストの module (ファイルの名前によらない)
            (
                "test module placed with #[path]",
                &base[..],
                vec![
                    (
                        "src/lib.rs",
                        format!(
                            "{TEST_MODULE_ROOT}#[cfg(test)]\n#[path = \"testing/support.rs\"]\nmod tests;\n"
                        ),
                    ),
                    ("src/testing/support.rs", "use super::*;\n".to_owned()),
                ],
            ),
        ] {
            let (reported, truncations) = opaque_reported(old, &new);
            assert!(reported.is_empty(), "{case}: {reported:?}");
            assert!(truncations.is_empty(), "{case}: {truncations:?}");
        }
        // テストの module の中の同じ名前の型の変化を、テストでない build の宣言へ伝えない
        let api = changes(
            &[
                ("src/lib.rs", &hidden_root("()", "()")),
                ("src/other.rs", TEST_MODULE_OTHER),
            ],
            &[("src/lib.rs", &hidden_root("()", "std::rc::Rc<()>"))],
        );
        assert!(!modified(&api, "produce"), "{api:?}");
    }

    /// Issue #382 の対照: テストでない module と、置き場を一意に決められないファイルは、今までどおり比べる。
    #[test]
    fn opaque_returns_keep_comparing_non_test_and_ambiguous_modules() {
        let base = [
            ("src/lib.rs", TEST_MODULE_ROOT),
            ("src/other.rs", TEST_MODULE_OTHER),
        ];
        for (case, new) in [
            // `#[cfg(test)]` の無い module は、テストの module ではない
            (
                "module without cfg(test)",
                vec![
                    ("src/other.rs", other_with("mod tests;\n")),
                    ("src/other/tests.rs", GLOB_TESTS.to_owned()),
                ],
            ),
            // `cfg_attr` の中の `cfg(test)` は、テストでない build にも module を残し得る (Issue #380)
            (
                "cfg(test) inside cfg_attr",
                vec![
                    (
                        "src/other.rs",
                        other_with("#[cfg_attr(feature = \"wide\", cfg(test))]\nmod tests;\n"),
                    ),
                    ("src/other/tests.rs", GLOB_TESTS.to_owned()),
                ],
            ),
            // `test` が偽でも有る設定のある条件の module は、テストの module ではない (Issue #693 の対照)
            (
                "cfg(any(test, ..))",
                vec![
                    (
                        "src/other.rs",
                        other_with("#[cfg(any(test, feature = \"wide\"))]\nmod tests;\n"),
                    ),
                    ("src/other/tests.rs", GLOB_TESTS.to_owned()),
                ],
            ),
            // 同じファイルをテストの module とテストでない module の両方に置く
            (
                "file placed in a test module and another module",
                vec![
                    (
                        "src/lib.rs",
                        format!(
                            "{TEST_MODULE_ROOT}#[cfg(test)]\nmod tests;\n#[path = \"tests.rs\"]\nmod also;\n"
                        ),
                    ),
                    ("src/tests.rs", "use super::*;\n".to_owned()),
                ],
            ),
        ] {
            let (reported, _) = opaque_reported(&base, &new);
            assert_eq!(reported, TEST_MODULE_OPAQUE, "{case}");
        }
        // テストでない build の同じ名前の型を変えれば、今までどおり変化
        let api = changes(
            &[
                ("src/lib.rs", &hidden_root("()", "()")),
                ("src/other.rs", TEST_MODULE_OTHER),
            ],
            &[("src/lib.rs", &hidden_root("std::rc::Rc<()>", "()"))],
        );
        assert!(modified(&api, "produce"), "{api:?}");
    }

    /// Issue #381: 可視性の修飾の無い glob の変化は、置いた module と子孫の宣言だけを起点にする。範囲に名前を
    /// 経ずに外へ効く構成が無ければ、範囲の宣言を名前で使わない不透明な戻り値の公開の関数を modified にしない。
    #[test]
    fn opaque_returns_scope_private_globs_to_their_modules() {
        let base = [
            ("src/lib.rs", TEST_MODULE_ROOT),
            ("src/other.rs", TEST_MODULE_OTHER),
        ];
        let helper = "mod inner {\n    use super::helper;\n    pub(crate) fn twice() -> u8 {\n        helper() + helper()\n    }\n}\n";
        let existing = [
            ("src/lib.rs", TEST_MODULE_ROOT.to_owned()),
            ("src/other.rs", other_with(helper)),
        ];
        let existing: Vec<_> = existing
            .iter()
            .map(|(path, source)| (*path, source.as_str()))
            .collect();
        for (case, old, new) in [
            // Issue の再現: inline の module に glob だけを足す
            (
                "inline module with only a glob",
                &base[..],
                vec![(
                    "src/other.rs",
                    other_with("mod inner {\n    #[allow(unused_imports)]\n    use super::*;\n}\n"),
                )],
            ),
            // glob だけの子のファイルを足す
            (
                "child file with only a glob",
                &base[..],
                vec![
                    ("src/other.rs", other_with("pub mod extra;\n")),
                    ("src/other/extra.rs", "use super::*;\n".to_owned()),
                ],
            ),
            // 範囲の中の helper の import を glob に変える (helper を使う公開の関数は無い)
            (
                "existing import becomes a glob",
                &existing[..],
                vec![(
                    "src/other.rs",
                    other_with(&helper.replace("use super::helper;", "use super::*;")),
                )],
            ),
            // `pub(self)` は修飾の無い glob と同じ範囲
            (
                "pub(self) glob",
                &base[..],
                vec![(
                    "src/other.rs",
                    other_with(
                        "mod inner {\n    #[allow(unused_imports)]\n    pub(self) use super::*;\n}\n",
                    ),
                )],
            ),
        ] {
            let (reported, truncations) = opaque_reported(old, &new);
            assert!(reported.is_empty(), "{case}: {reported:?}");
            assert!(truncations.is_empty(), "{case}: {truncations:?}");
        }
        // 範囲の中のテストの module (Issue #382) の impl・derive・マクロは、外へ効き得る構成に数えない
        let tests = "#[cfg(test)]\nmod tests {\n    use super::*;\n    #[derive(Clone)]\n    struct Local;\n    impl Local {}\n    #[test]\n    fn t() {\n        assert_eq!(helper(), 1);\n    }\n}\n";
        let old = [
            ("src/lib.rs", TEST_MODULE_ROOT.to_owned()),
            ("src/other.rs", other_with(tests)),
        ];
        let old: Vec<_> = old
            .iter()
            .map(|(path, source)| (*path, source.as_str()))
            .collect();
        let (reported, truncations) = opaque_reported(
            &old,
            &[(
                "src/other.rs",
                format!(
                    "#[allow(unused_imports)]\nuse super::*;\n{}",
                    other_with(tests)
                ),
            )],
        );
        assert!(reported.is_empty(), "{reported:?}");
        assert!(truncations.is_empty(), "{truncations:?}");
        let inner = other_with("mod inner {\n    #[allow(unused_imports)]\n    use super::*;\n}\n");
        // 範囲の glob で意味の変わる宣言が無ければ、展開の見えない構成 (crate の外の derive・マクロ) にも届かない
        let root = format!(
            "{TEST_MODULE_ROOT}#[derive(serde::Serialize)]\npub struct Wire;\npub fn wire() -> u8 {{\n    helper::value!()\n}}\n"
        );
        let (reported, truncations) = opaque_reported(
            &[("src/lib.rs", &root), ("src/other.rs", TEST_MODULE_OTHER)],
            &[("src/other.rs", inner.clone())],
        );
        assert!(reported.is_empty(), "{reported:?}");
        assert!(truncations.is_empty(), "{truncations:?}");
        // 範囲の glob と関係の無い変更が trait の impl に届いても、package 全体に戻さない
        let root = format!(
            "{TEST_MODULE_ROOT}pub struct Other(pub u8);\npub trait Marker {{}}\nimpl Marker for Other {{}}\npub fn other() -> impl Copy {{\n    Other(0).0\n}}\n"
        );
        let api = changes(
            &[("src/lib.rs", &root), ("src/other.rs", TEST_MODULE_OTHER)],
            &[
                (
                    "src/lib.rs",
                    &root.replace("Other(pub u8)", "Other(pub u16)"),
                ),
                ("src/other.rs", &inner),
            ],
        );
        assert!(modified(&api, "other"), "{api:?}");
        let reported: Vec<_> = TEST_MODULE_OPAQUE
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect();
        assert!(reported.is_empty(), "{reported:?}");
        // どの設定にも無い `mod` に付いた属性マクロは、同じ名前の有効な module の範囲を広げない
        let twins = |glob: &str| {
            format!(
                "{TEST_MODULE_ROOT}#[cfg(any())]\n#[unavailable::attr]\nmod twin {{}}\nmod twin {{\n{glob}}}\n"
            )
        };
        let (reported, truncations) = opaque_reported(
            &[
                ("src/lib.rs", &twins("")),
                ("src/other.rs", TEST_MODULE_OTHER),
            ],
            &[(
                "src/lib.rs",
                twins("    #[allow(unused_imports)]\n    use super::*;\n"),
            )],
        );
        assert!(reported.is_empty(), "{reported:?}");
        assert!(truncations.is_empty(), "{truncations:?}");
        // 生成物のテストの module のファイルも、テストの module として読んだことにする
        let root =
            format!("{TEST_MODULE_ROOT}#[cfg(test)]\n#[path = \"support.rs\"]\nmod tests;\n");
        let (reported, truncations) = opaque_reported(
            &[
                ("src/lib.rs", &root),
                ("src/other.rs", TEST_MODULE_OTHER),
                ("src/support.rs", "use super::*;\n#[test]\nfn t() {}\n"),
                (".gitattributes", "src/support.rs linguist-generated\n"),
            ],
            &[("src/other.rs", inner)],
        );
        assert!(reported.is_empty(), "{reported:?}");
        assert!(truncations.is_empty(), "{truncations:?}");
    }

    /// Issue #381 の対照の root。`m` の glob の先 (`a`・`b`) と、`m` の宣言を範囲の外で使う公開の関数
    /// (子の module の helper・impl の receiver・引数の型) と、使わない公開の関数 (`unrelated`)。
    const SCOPE_ROOT: &str = "pub mod a {\n    pub type Hidden = ();\n}\npub mod b {\n    pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\n}\npub mod m;\npub fn outer() -> impl Copy {\n    m::child::make()\n}\nimpl m::Client {\n    pub async fn get(&self) {}\n}\npub async fn take(client: m::Client) {\n    drop(client);\n}\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
    /// `m` の中身。glob で取り込む `Hidden` を、フィールドと子の module の helper に使う。
    const SCOPE_MODULE: &str = "use crate::a::*;\npub struct Client {\n    pub inner: Hidden,\n}\npub mod child {\n    pub fn make() -> super::Hidden {\n        Default::default()\n    }\n}\n";
    const SCOPE_OPAQUE: [&str; 4] = ["outer", "Client.get", "take", "unrelated"];

    /// `src/lib.rs` を `root`、`src/m.rs` を `module` (と `extra`) でコミットし、`m.rs` の glob の先を `a` から
    /// `b` に変えたとき、[`SCOPE_OPAQUE`] のうち modified に出たもの。
    fn scope_reported(root: &str, module: &str, extra: &[(&str, &str)]) -> Vec<&'static str> {
        let old: Vec<_> = [("src/lib.rs", root), ("src/m.rs", module)]
            .into_iter()
            .chain(extra.iter().copied())
            .collect();
        let changed = module.replace("crate::a::*", "crate::b::*");
        assert_ne!(changed, module);
        let api = changes(&old, &[("src/m.rs", &changed)]);
        SCOPE_OPAQUE
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect()
    }

    /// Issue #381 の対照: 範囲の中の宣言 (子の module の helper・フィールドの型) の変化は、名前で範囲の外へ
    /// 伝わる (impl の receiver・引数の型も依存に入る)。位置の分からないファイルの宣言は、どの範囲の glob の
    /// 変化でも起点に入る。
    #[test]
    fn opaque_returns_follow_private_glob_scopes_outward() {
        let precise = ["outer", "Client.get", "take"];
        assert_eq!(scope_reported(SCOPE_ROOT, SCOPE_MODULE, &[]), precise);
        // 子の module のファイルを、範囲の外の module にも置く
        let root = format!("{SCOPE_ROOT}#[path = \"shared.rs\"]\npub mod elsewhere;\n");
        let module = SCOPE_MODULE.replace(
            "pub mod child {\n    pub fn make() -> super::Hidden {\n        Default::default()\n    }\n}\n",
            "#[path = \"shared.rs\"]\npub mod child;\n",
        );
        let shared = "pub fn make() -> super::Hidden {\n    Default::default()\n}\n";
        assert_eq!(
            scope_reported(&root, &module, &[("src/shared.rs", shared)]),
            precise
        );
        // 範囲の中の inherent impl の項目は宣言として範囲に入る (見出しの外の型の trait は変えない)
        let module = format!(
            "{SCOPE_MODULE}impl Client {{\n    pub fn new() -> Self {{\n        Client {{ inner: Default::default() }}\n    }}\n}}\n"
        );
        assert_eq!(scope_reported(SCOPE_ROOT, &module, &[]), precise);
        // 範囲の宣言の名前を参照しない trait の impl、組み込みの不活性な属性、関数の中のどの設定にも無い構成は
        // 範囲を広げない
        let root = format!(
            "{SCOPE_ROOT}pub struct Other;\nimpl Clone for Other {{\n    fn clone(&self) -> Self {{\n        Other\n    }}\n}}\n#[inline]\n#[allow(dead_code)]\nfn formatted() {{}}\nfn disabled() {{\n    #[cfg(any())]\n    {{\n        unavailable::install!();\n    }}\n}}\n"
        );
        assert_eq!(scope_reported(&root, SCOPE_MODULE, &[]), precise);
        // どの設定にも無い構成と、テストの module に付いた属性は数えない
        let module = format!(
            "{SCOPE_MODULE}#[cfg(any())]\nimpl Clone for Client {{\n    fn clone(&self) -> Self {{\n        Client {{ inner: Default::default() }}\n    }}\n}}\n#[cfg(test)]\n#[some_attribute]\nmod tests {{}}\n"
        );
        assert_eq!(scope_reported(SCOPE_ROOT, &module, &[]), precise);
        // glob を消す (旧い版の範囲の宣言が起点に入る)
        let explicit = SCOPE_MODULE.replace("use crate::a::*;", "use crate::a::Hidden;");
        let api = changes(
            &[("src/lib.rs", SCOPE_ROOT), ("src/m.rs", SCOPE_MODULE)],
            &[("src/m.rs", &explicit)],
        );
        let reported: Vec<_> = SCOPE_OPAQUE
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect();
        assert_eq!(reported, precise);
    }

    /// Issue #381 の対照: 範囲の glob の変化が宣言を経ずに外へ効き得る構成 (範囲の中か、範囲の宣言の名前を
    /// 参照する範囲の外の trait の impl・マクロ・属性) に届くか、範囲を確かめ切れない glob は、今までどおり
    /// package 全体の変化にする。
    #[test]
    fn opaque_returns_keep_private_globs_package_wide_when_unconfined() {
        let nested = format!(
            "pub mod inner {{\n    use crate::a::*;\n}}\n{}",
            SCOPE_MODULE.replace("use crate::a::*;\n", "use crate::a::Hidden;\n")
        );
        let outside = |extra: &str| format!("{SCOPE_ROOT}{extra}");
        for (case, root, module, extra) in [
            (
                "trait impl in the scope",
                SCOPE_ROOT.to_owned(),
                format!(
                    "{SCOPE_MODULE}impl Clone for Client {{\n    fn clone(&self) -> Self {{\n        Client {{ inner: Default::default() }}\n    }}\n}}\n"
                ),
                vec![],
            ),
            (
                "trait impl outside the scope",
                outside(
                    "pub struct State<T>(core::marker::PhantomData<T>);\nunsafe impl Send for State<m::Client> {}\n",
                ),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "empty trait impl outside the scope",
                outside(
                    "pub trait Make<T> {\n    fn build(self) -> impl Copy\n    where\n        Self: Sized,\n    {\n        core::marker::PhantomData::<T>\n    }\n}\nimpl Make<m::Client> for () {}\n",
                ),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "item macro outside the scope",
                outside("macro_rules! install {\n    ($ty:ty) => {};\n}\ninstall!(m::Client);\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "derive outside the scope",
                outside("#[derive(Clone)]\npub struct Wrapper(m::Client);\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "expression macro outside the scope",
                outside("fn helper() -> usize {\n    stringify!(m::Client).len()\n}\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            // 展開の見えない構成 (マクロの呼び出しと derive を含む属性) は、範囲の glob で意味の変わる宣言を
            // 名指さなくても届き得る
            (
                "external macro outside the scope",
                outside("pub fn helper() -> u8 {\n    external::install!()\n}\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "standard macro outside the scope",
                outside("fn printed() {\n    println!(\"{}\", 1);\n}\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "standard derive outside the scope",
                outside("#[derive(Clone, Debug)]\npub struct Unrelated;\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "macro imported through the crate root",
                outside("extern crate helper;\nuse crate::helper::format;\nformat!();\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "local macro expanding an include",
                outside(
                    "macro_rules! load {\n    () => {\n        include!(\"state.rs\");\n    };\n}\nload!();\n",
                ),
                SCOPE_MODULE.to_owned(),
                vec![(
                    "src/state.rs",
                    "unsafe impl Send for State<crate::m::Client> {}\n",
                )],
            ),
            (
                "external macro inside an impl in a function",
                outside(
                    "pub struct Anchor;\nfn setup() {\n    impl Anchor {\n        fn unused() {\n            helper::format!();\n        }\n    }\n}\n",
                ),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            // `test` は同じ名前の取り込みに隠れ得るので、テストの関数の属性と中身も数える
            (
                "macro in a test function in the scope",
                SCOPE_ROOT.to_owned(),
                format!("{SCOPE_MODULE}#[test]\nfn check() {{\n    helper::verify!(Client);\n}}\n"),
                vec![],
            ),
            (
                "derive renamed to test outside the scope",
                outside("use core::prelude::v1::derive as test;\n#[test(Clone)]\nstruct Anchor;\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "external derive outside the scope",
                outside("#[derive(serde::Serialize)]\npub struct Wire;\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            // ツールの属性の名前は、同じ名前の取り込み (`use helper as rustfmt;`) で属性マクロを指し得る
            (
                "tool attribute outside the scope",
                outside(
                    "use core::prelude::v1 as clippy;\n#[clippy::derive(Clone)]\nstruct Marker;\n",
                ),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "tool attribute on the module",
                SCOPE_ROOT.replace("pub mod m;", "#[rustfmt::skip]\npub mod m;"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "include of an unparsed file outside the scope",
                outside("include!(\"send.inc\");\n"),
                SCOPE_MODULE.to_owned(),
                vec![("src/send.inc", "unsafe impl Send for State<m::Client> {}\n")],
            ),
            (
                "include of a parsed file outside the scope",
                outside(
                    "pub struct State<T>(core::marker::PhantomData<T>);\ninclude!(\"send.rs\");\n",
                ),
                SCOPE_MODULE.to_owned(),
                vec![("src/send.rs", "unsafe impl Send for State<m::Client> {}\n")],
            ),
            (
                "item macro in the scope",
                SCOPE_ROOT.to_owned(),
                format!("{SCOPE_MODULE}macro_rules! local {{\n    () => {{}};\n}}\nlocal!();\n"),
                vec![],
            ),
            (
                "expression macro in the scope",
                SCOPE_ROOT.to_owned(),
                format!("{SCOPE_MODULE}fn count() -> usize {{\n    stringify!(x).len()\n}}\n"),
                vec![],
            ),
            (
                "derive in the scope",
                SCOPE_ROOT.to_owned(),
                SCOPE_MODULE.replace(
                    "pub struct Client",
                    "#[derive(Clone, Copy)]\npub struct Client",
                ),
                vec![],
            ),
            (
                "attribute macro in the scope",
                SCOPE_ROOT.to_owned(),
                format!("{SCOPE_MODULE}#[some_attribute]\nfn local() {{}}\n"),
                vec![],
            ),
            (
                "extern block in the scope",
                SCOPE_ROOT.to_owned(),
                format!("{SCOPE_MODULE}extern \"C\" {{\n    fn ext() -> u8;\n}}\n"),
                vec![],
            ),
            (
                "attribute macro on the module",
                SCOPE_ROOT.replace("pub mod m;", "#[some_attribute]\npub mod m;"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "attribute macro on an ancestor",
                SCOPE_ROOT.replace("pub mod m;", "#[some_attribute]\npub mod m;"),
                nested.clone(),
                vec![],
            ),
            (
                "glob with a visibility",
                SCOPE_ROOT.to_owned(),
                SCOPE_MODULE.replace("use crate::a::*;", "pub(crate) use crate::a::*;"),
                vec![],
            ),
            (
                "glob placed in two modules",
                format!("{SCOPE_ROOT}#[path = \"m.rs\"]\nmod again;\n"),
                SCOPE_MODULE.to_owned(),
                vec![],
            ),
            (
                "unparsed file in the scope",
                SCOPE_ROOT.to_owned(),
                format!("{SCOPE_MODULE}pub mod broken;\n"),
                vec![("src/m/broken.rs", "pub fn (\n")],
            ),
        ] {
            assert_eq!(
                scope_reported(&root, &module, &extra),
                SCOPE_OPAQUE,
                "{case}"
            );
        }
    }

    /// Issue #683 の対照: 文面の変わらない glob の use 宣言に経路の module の名前の変化が届くと、今までどおり範囲の
    /// glob の変化になる。範囲を確かめ切れず束縛名の印を package 全体の印に替えた glob は、package 全体の変化になる。
    #[test]
    fn opaque_returns_keep_unconfined_globs_package_wide_through_module_names() {
        let root = SCOPE_ROOT.replace("pub mod a {", "#[allow(unused)]\npub mod a {");
        assert_ne!(root, SCOPE_ROOT);
        let reported = |module: &str, extra: &[(&str, &str)]| -> Vec<&'static str> {
            let old: Vec<_> = [("src/lib.rs", SCOPE_ROOT), ("src/m.rs", module)]
                .into_iter()
                .chain(extra.iter().copied())
                .collect();
            let api = changes(&old, &[("src/lib.rs", &root)]);
            SCOPE_OPAQUE
                .into_iter()
                .filter(|name| modified(&api, name))
                .collect()
        };
        // 範囲を確かめ切れる glob は、範囲の中の宣言の名前で外へ伝わる
        assert_eq!(reported(SCOPE_MODULE, &[]), ["outer", "Client.get", "take"]);
        // 範囲に読めないファイルがあると範囲を確かめ切れない (外へ効き得る構成は置かない)
        let module = format!("{SCOPE_MODULE}pub mod broken;\n");
        assert_eq!(
            reported(&module, &[("src/m/broken.rs", "pub fn (\n")]),
            SCOPE_OPAQUE
        );
    }

    /// Issue #685: `_` (名前のない定数・推論させる型・匿名のライフタイム `'_`) は名前で項目を指さない。名前のない
    /// 定数を足しても本体を変えても、`'_` や `_` を書いた不透明な戻り値の関数には届かない。
    #[test]
    fn opaque_returns_do_not_follow_underscore_names() {
        let root = "pub mod checks;\npub mod lists;\n";
        let checks = "pub const LIMIT: usize = 4;\nconst _: () = assert!(LIMIT > 0);\n";
        let lists = "pub struct List(pub Vec<u8>);\n\nimpl List {\n    pub fn every(&self) -> impl Iterator<Item = &u8> + '_ {\n        self.0.iter()\n    }\n\n    pub fn collected(&self) -> impl Iterator<Item = u8> {\n        self.0.iter().copied().collect::<Vec<_>>().into_iter()\n    }\n}\n\npub fn limited(xs: &[u8]) -> impl Iterator<Item = &u8> + '_ {\n    xs.iter().take(crate::checks::LIMIT)\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/checks.rs", checks),
            ("src/lists.rs", lists),
        ];
        let reported = |edited: &str| -> Vec<&'static str> {
            assert_ne!(edited, checks);
            let api = changes(&files, &[("src/checks.rs", edited)]);
            ["every", "collected", "limited"]
                .into_iter()
                .filter(|name| modified(&api, name))
                .collect()
        };
        // 名前のない定数を足す
        let added = format!("{checks}const _: () = assert!(LIMIT < 8);\n");
        assert!(reported(&added).is_empty());
        // 既にある名前のない定数の本体を変える
        assert!(reported(&checks.replace("LIMIT > 0", "LIMIT > 1")).is_empty());
        // 対照: 名前で参照する定数の変化は届く
        assert_eq!(
            reported(&checks.replace("LIMIT: usize = 4", "LIMIT: usize = 5")),
            ["limited"]
        );
    }

    /// Issue #687: auto trait の impl の追加・削除・変更は、対象の型を隠れた型に含む不透明な戻り値に届く
    /// (module 直下と、名前のない定数・関数の本体の中。対象の型を含む型を経ても届く)。impl の有る条件 (impl
    /// 自身と、囲む宣言の条件) と両立しない関数には届かない。ほかの型の impl は、その型を含む戻り値にだけ届く。
    /// 対照: 置いた位置だけの移動・書式だけの変更・auto trait でない trait の impl は届かない。
    #[test]
    fn opaque_returns_follow_auto_trait_impls() {
        let root = "pub mod wrap;\n";
        let wrap = "pub struct Wrapper(pub *const u8);\npub struct Outer(pub Wrapper);\npub struct Holder<T>(pub *const T);\npub struct Plain(pub u8);\n\npub fn wrapped(w: Wrapper) -> impl Sized {\n    w\n}\n\npub async fn outer(o: Outer) {\n    drop(o);\n}\n\n#[cfg(not(feature = \"wide\"))]\npub fn narrow(w: Wrapper) -> impl Sized {\n    w\n}\n\npub fn held(h: Holder<u8>) -> impl Sized {\n    h\n}\n\npub fn plain(p: Plain) -> impl Sized {\n    p\n}\n\npub fn generic<T>(t: T) -> impl Sized {\n    t\n}\n";
        let reported = |before: &str, after: &str| -> Vec<&'static str> {
            assert_ne!(before, after);
            let api = changes(
                &[
                    ("src/lib.rs", root),
                    ("src/wrap.rs", &format!("{wrap}{before}")),
                ],
                &[("src/wrap.rs", &format!("{wrap}{after}"))],
            );
            ["wrapped", "outer", "narrow", "held", "plain", "generic"]
                .into_iter()
                .filter(|name| modified(&api, name))
                .collect()
        };
        let send = "unsafe impl Send for Wrapper {}\n";
        let in_const = "const _: () = {\n    unsafe impl Send for Wrapper {}\n};\n";
        let in_function = "fn assert_send() {\n    unsafe impl Send for Wrapper {}\n}\n";
        let conditional_const = format!("#[cfg(feature = \"wide\")]\n{in_const}");
        for (label, before, after) in [
            ("module: added", "", send),
            ("module: removed", send, ""),
            ("const _: added", "", in_const),
            ("const _: removed", in_const, ""),
            ("function body: added", "", in_function),
            ("function body: removed", in_function, ""),
            ("trait changed", send, "unsafe impl Sync for Wrapper {}\n"),
            (
                "cfg added",
                send,
                "#[cfg(feature = \"wide\")]\nunsafe impl Send for Wrapper {}\n",
            ),
            (
                "cfg of the enclosing constant",
                in_const,
                conditional_const.as_str(),
            ),
            (
                "paths",
                "",
                "unsafe impl core::marker::Send for self::Wrapper {}\n",
            ),
            ("Unpin", "", "impl Unpin for Wrapper {}\n"),
            (
                "UnwindSafe",
                "",
                "impl std::panic::UnwindSafe for Wrapper {}\n",
            ),
            (
                "RefUnwindSafe",
                "",
                "impl std::panic::RefUnwindSafe for Wrapper {}\n",
            ),
            ("negative", "", "impl !Sync for Wrapper {}\n"),
        ] {
            assert_eq!(
                reported(before, after),
                ["wrapped", "outer", "narrow"],
                "{label}"
            );
        }
        // feature = "wide" のときだけある impl は、cfg(not(feature = "wide")) の関数には届かない (impl 自身の条件・
        // 囲む名前のない定数の条件・名前のない定数の本体の中の impl 自身の条件)
        for (label, after) in [
            (
                "module",
                "#[cfg(feature = \"wide\")]\nunsafe impl Send for Wrapper {}\n",
            ),
            ("enclosing constant", conditional_const.as_str()),
            (
                "inside a constant",
                "const _: () = {\n    #[cfg(feature = \"wide\")]\n    unsafe impl Send for Wrapper {}\n};\n",
            ),
        ] {
            assert_eq!(reported("", after), ["wrapped", "outer"], "{label}");
        }
        // ほかの型の impl (generics の型・パスで書いた型)。generics の引数の名前 (`T`) は対象にしない
        assert_eq!(
            reported("", "unsafe impl<T: Sync> Send for Holder<T> {}\n"),
            ["held"]
        );
        assert_eq!(
            reported("", "unsafe impl Sync for crate::wrap::Plain {}\n"),
            ["plain"]
        );
        for (label, before, after) in [
            ("moved out of const _", in_const, send),
            ("moved into a function body", send, in_function),
            (
                "formatting",
                send,
                "unsafe impl Send for Wrapper {\n    // 中身は無い\n}\n",
            ),
            (
                "not an auto trait",
                "",
                "impl Clone for Wrapper {\n    fn clone(&self) -> Self {\n        Self(self.0)\n    }\n}\n",
            ),
        ] {
            assert!(reported(before, after).is_empty(), "{label}");
        }
    }

    /// Issue #687: lib に取り込むファイル (#684 で比べるファイル) の auto trait の impl は届き、lib crate の木に無い
    /// 単独のスクリプトの impl は届かない。
    #[test]
    fn opaque_returns_follow_auto_trait_impls_only_in_library_files() {
        let wrap = "pub struct Wrapper(pub *const u8);\n\npub fn wrapped(w: Wrapper) -> impl Sized {\n    w\n}\n";
        let included = changes(
            &[
                ("src/lib.rs", "pub mod wrap;\ninclude!(\"impls.rs\");\n"),
                ("src/wrap.rs", wrap),
                (
                    "src/impls.rs",
                    "unsafe impl Send for crate::wrap::Wrapper {}\n",
                ),
            ],
            &[("src/impls.rs", "\n")],
        );
        assert!(modified(&included, "wrapped"), "{included:?}");
        let script = changes(
            &[
                ("src/lib.rs", "pub mod wrap;\n"),
                ("src/wrap.rs", wrap),
                (
                    "scripts/probe.rs",
                    "unsafe impl Send for opaque_demo::wrap::Wrapper {}\n",
                ),
            ],
            &[("scripts/probe.rs", "\n")],
        );
        assert!(!modified(&script, "wrapped"), "{script:?}");
    }

    /// Issue #687: 条件の付いた変化は、条件の無い宣言 (再公開の use 宣言) を経ても、その条件と両立しない関数には
    /// 届かない (届いた宣言の名前は、宣言と変化の両方の条件で変わる)。
    #[test]
    fn opaque_returns_keep_conditions_through_unconditional_declarations() {
        let before = r#"pub mod inner {
    #[cfg(feature = "wide")]
    pub type Hidden = ();
    #[cfg(not(feature = "wide"))]
    pub type Hidden = ();
}
pub use inner::Hidden as Alias;
#[cfg(not(feature = "wide"))]
pub fn narrow() -> impl Copy {
    Alias::default()
}
#[cfg(feature = "wide")]
pub fn wide() -> impl Copy {
    Alias::default()
}
"#;
        let after = before.replacen(
            "pub type Hidden = ();",
            "pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;",
            1,
        );
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(modified(&api, "wide"), "{api:?}");
        assert!(!modified(&api, "narrow"), "{api:?}");
    }

    /// Issue #381: 公開の関数は、本体に書かれていない引数の型と、囲む impl の見出し (receiver の型) にも依存
    /// する (async の future と不透明な戻り値が取り込む)。
    #[test]
    fn opaque_returns_follow_parameter_and_receiver_types() {
        let module = "pub type Hidden = ();\npub struct Client {\n    pub inner: Hidden,\n}\n";
        let root = "pub mod m;\nimpl m::Client {\n    pub async fn get(&self) {}\n}\npub async fn take(client: m::Client) {\n    drop(client);\n}\npub fn items(clients: &[m::Client]) -> impl Iterator<Item = &m::Client> {\n    clients.iter()\n}\npub async fn unrelated() {}\npub fn plain(client: &m::Client) -> u8 {\n    0\n}\n";
        let changed = module.replace(
            "pub type Hidden = ();",
            "pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;",
        );
        let api = changes(
            &[("src/lib.rs", root), ("src/m.rs", module)],
            &[("src/m.rs", &changed)],
        );
        for name in ["Client.get", "take", "items"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
        for name in ["unrelated", "plain"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #381: 文字列のパスで取り込み得るファイルの glob は、取り込んだ先の module の束縛も変えるので範囲に
    /// 絞らない。`include!` (別名・raw 識別子・`macro_rules!` の中も) は取り込むファイルを確かめ切れないので、
    /// あればどの glob も絞らない (ビルドの生成物 (`OUT_DIR`) も、追跡中のファイルを取り込み得る)。解けない
    /// 絶対パスの文字列も同じ。マクロの引数に範囲の module の名前があれば、そのマクロにも届く。どの設定にも無い
    /// `include!` は妨げない。
    #[test]
    fn opaque_returns_keep_globs_in_included_files_package_wide() {
        let head = "pub mod a {\n    pub type Hidden = ();\n}\npub mod b {\n    pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\n}\n";
        let tail = "pub fn produce() -> impl Copy {\n    Hidden::default()\n}\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let module = "use crate::a::*;\n";
        for (case, reuse) in [
            (
                "the same file as a module and an include",
                "mod m;\ninclude!(\"m.rs\");\n",
            ),
            (
                "include in a macro definition",
                "mod m;\nmacro_rules! load {\n    () => {\n        include!(concat!(\"m\", \".rs\"));\n    };\n}\nload!();\n",
            ),
            (
                "renamed include",
                "mod m;\nuse core::include as load;\nload!(concat!(\"m\", \".rs\"));\n",
            ),
            (
                "raw include",
                "mod m;\nr#include!(concat!(\"m\", \".rs\"));\n",
            ),
            (
                "absolute include",
                "mod m;\ninclude!(\"/demo/src/m.rs\");\n",
            ),
            (
                "include out of the build output",
                "mod m;\ninclude!(concat!(env!(\"OUT_DIR\"), \"/../../../../../src/m.rs\"));\n",
            ),
            // ほかの crate が別の名前で公開する `include!` は名前で分からないので、文字列の値 (エスケープを解く)
            // でファイルを読み得るかを確かめる
            (
                "macro reading the module file",
                "mod m;\nhelper::embed!(\"m.rs\");\n",
            ),
            (
                "include renamed in another crate with an escaped path",
                "mod m;\nuse helper::load;\nload!(\"m\\u{2e}rs\");\n",
            ),
            (
                "macro reading the module file through a raw string",
                "mod m;\nhelper::embed!(r\"m.rs\");\n",
            ),
        ] {
            let root = format!("{head}{reuse}{tail}");
            let api = changes(
                &[("src/lib.rs", &root), ("src/m.rs", module)],
                &[("src/m.rs", &module.replace("crate::a::*", "crate::b::*"))],
            );
            assert!(modified(&api, "produce"), "{case}: {api:?}");
            assert!(modified(&api, "unrelated"), "{case}: {api:?}");
        }
        // マクロの引数に範囲の module の名前があれば、展開がその中身を使い得る
        let root = format!("{head}mod m {{\n    use crate::a::*;\n}}\nhelper::expose!(m);\n{tail}");
        let api = changes(
            &[("src/lib.rs", &root)],
            &[("src/lib.rs", &root.replace("crate::a::*", "crate::b::*"))],
        );
        assert!(modified(&api, "produce"), "{api:?}");
        let inner = other_with("mod inner {\n    #[allow(unused_imports)]\n    use super::*;\n}\n");
        for (case, include, expected) in [
            (
                "include of an unknown file",
                "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/extra.rs\"));\n",
                &TEST_MODULE_OPAQUE[..],
            ),
            (
                "include of a generated file",
                "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
                &TEST_MODULE_OPAQUE[..],
            ),
            (
                "macro reading a file spelled in another case",
                "helper::embed!(\"Other.Rs\");\n",
                &TEST_MODULE_OPAQUE[..],
            ),
            (
                "include of an unknown file in no configuration",
                "#[cfg(any())]\ninclude!(concat!(env!(\"UNAVAILABLE\"), \"/unused.rs\"));\n",
                &[][..],
            ),
        ] {
            let root = format!("{TEST_MODULE_ROOT}{include}");
            let (reported, _) = opaque_reported(
                &[("src/lib.rs", &root), ("src/other.rs", TEST_MODULE_OTHER)],
                &[("src/other.rs", inner.clone())],
            );
            assert_eq!(reported, expected, "{case}");
        }
    }

    /// Issue #684 の root。`LEVEL` を参照しない不透明な戻り値の公開の関数 `entries` と、参照する `levels`。
    const OUTSIDE_ROOT: &str = "pub const LEVEL: u8 = 1;\n\npub fn entries(xs: &[u8]) -> impl Iterator<Item = &u8> {\n    xs.iter()\n}\n\npub fn levels() -> impl Iterator<Item = u8> {\n    std::iter::once(LEVEL)\n}\n";
    /// lib crate の module の木に無い単独のスクリプト。lib の `LEVEL` を取り込む。
    const OUTSIDE_SCRIPT: &str =
        "use opaque_demo::LEVEL;\n\nfn main() {\n    println!(\"{}\", LEVEL);\n}\n";
    /// `OUT_DIR` に生成物を書く build script (スクリプトを名指さない。書き込む中身の空の文字列は、どこも名指さない)。
    const OUTSIDE_BUILD: &str = "fn main() {\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    std::fs::write(out.join(\"version.rs\"), \"\\\"1\\\"\").unwrap();\n    std::fs::write(out.join(\"items.rs\"), \"\").unwrap();\n}\n";
    /// `OUT_DIR` の生成物を取り込む lib の構成 (式の位置と項目の位置)。
    const OUTSIDE_GENERATED: &str = "pub fn version() -> &'static str {\n    include!(concat!(env!(\"OUT_DIR\"), \"/version.rs\"))\n}\ninclude!(concat!(env!(\"OUT_DIR\"), \"/items.rs\"));\n";

    /// `src/lib.rs` を [`OUTSIDE_ROOT`] と `extra` で、`scripts/probe.rs` を [`OUTSIDE_SCRIPT`] で、`files` も
    /// コミットし、`LEVEL` の値を変えたとき、`entries` と `levels` のうち modified に出たもの。
    fn outside_reported(extra: &str, files: &[(&str, &str)]) -> Vec<&'static str> {
        let root = format!("{OUTSIDE_ROOT}{extra}");
        let old: Vec<_> = [
            ("src/lib.rs", root.as_str()),
            ("scripts/probe.rs", OUTSIDE_SCRIPT),
        ]
        .into_iter()
        .chain(files.iter().copied())
        .collect();
        let changed = root.replace("LEVEL: u8 = 1", "LEVEL: u8 = 2");
        assert_ne!(changed, root);
        let api = changes(&old, &[("src/lib.rs", &changed)]);
        ["entries", "levels"]
            .into_iter()
            .filter(|name| modified(&api, name))
            .collect()
    }

    /// Issue #684: lib crate の module の木に無いファイル (`scripts/` の単独のスクリプトなど) は lib の型を変えない
    /// ので比べない。そのファイルの use 宣言が取り込む名前の変化は、package 全体に広がらない (対照: 名前を参照する
    /// `levels` には届く)。木に無いファイルの中の取り込みは lib に入らない。`OUT_DIR` の生成物の取り込みは、build
    /// script が名指さないファイルを取り込まない。マクロの引数の空・`.` の文字列 (書式に多い) は、書いたファイルの
    /// ディレクトリ (ここでは `#[path]` で木に入れた `scripts/shared.rs` の `scripts/`) を名指さない。
    /// `$CARGO_MANIFEST_DIR` で始まるマクロの引数は、package root からのパスだけを名指す。ディレクトリを列挙しない
    /// build script の package root の参照 (`CARGO_MANIFEST_DIR` につなぐファイルを読む) は、つないだパスだけを名指す。
    /// 別のディレクトリを列挙する build script の、空・`/` だけの文字列 (書き込む中身など) は package root を指さない。
    #[test]
    fn opaque_returns_ignore_files_outside_the_library_tree() {
        let joining = "fn main() {\n    let manifest = std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap());\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    let table = std::fs::read_to_string(manifest.join(\"data/table.txt\")).unwrap();\n    std::fs::write(out.join(\"version.rs\"), format!(\"{:?}\", table.len().to_string())).unwrap();\n    std::fs::write(out.join(\"items.rs\"), \"\").unwrap();\n}\n";
        let listing = "fn main() {\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    let mut names = String::new();\n    for entry in std::fs::read_dir(\"data\").unwrap() {\n        names.push_str(&entry.unwrap().file_name().to_string_lossy());\n        names.push_str(\"/\");\n    }\n    std::fs::write(out.join(\"version.rs\"), format!(\"{:?}\", names)).unwrap();\n    std::fs::write(out.join(\"items.rs\"), \"\").unwrap();\n}\n";
        for (case, extra, files) in [
            ("script", "", vec![]),
            (
                "build script joining the manifest directory",
                OUTSIDE_GENERATED,
                vec![("build.rs", joining)],
            ),
            (
                "build script listing another directory",
                OUTSIDE_GENERATED,
                vec![("build.rs", listing)],
            ),
            (
                "macro reading another directory of the manifest directory",
                "helper::modules!(\"$CARGO_MANIFEST_DIR/assets\");\n",
                vec![],
            ),
            (
                "build output",
                OUTSIDE_GENERATED,
                vec![("build.rs", OUTSIDE_BUILD)],
            ),
            (
                "include in another script",
                "",
                vec![("scripts/loader.rs", "include!(\"probe.rs\");\n")],
            ),
            (
                "format strings beside the script",
                "#[path = \"../scripts/shared.rs\"]\npub mod shared;\n",
                vec![(
                    "scripts/shared.rs",
                    "pub fn label() -> String {\n    format!(\"{}{}\", \"\", \".\")\n}\n",
                )],
            ),
        ] {
            assert_eq!(outside_reported(extra, &files), ["levels"], "{case}");
        }
    }

    /// Issue #684: lib 側から取り込み得る木に無いファイル (`include!` とマクロの引数の文字列が名指すファイルと
    /// ディレクトリの中。`$CARGO_MANIFEST_DIR` で始まる引数は package root からのパスで、package root そのものも
    /// 名指し得る) は、今までどおり比べる (スクリプトの use 宣言に届いた変化は package 全体に広がる)。取り込み得る
    /// ファイルを決め切れない版 (取り込み先の決まらない `include`、比べないファイル (テストのパスなど) の
    /// `include`、組み込みのマクロを隠し得る名前と `OUT_DIR` の取り込み、build script が無いか、スクリプトを名指すか
    /// ディレクトリを列挙して package root (`.`・`CARGO_MANIFEST_DIR`・作業ディレクトリ) を読む、マクロの中の
    /// `mod`、lib のファイルを全て読めない) も、全てのファイルを比べる。
    #[test]
    fn opaque_returns_keep_files_the_library_may_include() {
        let built = |extra: &str| -> (String, Vec<(&str, &str)>) {
            (
                format!("{OUTSIDE_GENERATED}{extra}"),
                vec![("build.rs", OUTSIDE_BUILD)],
            )
        };
        let copying = "fn main() {\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    std::fs::copy(\"scripts/probe.rs\", out.join(\"items.rs\")).unwrap();\n}\n";
        let listing = "fn main() {\n    for entry in std::fs::read_dir(\"./scripts/\").unwrap() {\n        println!(\"{:?}\", entry.unwrap().path());\n    }\n}\n";
        // package root のディレクトリを列挙する build script (`.`・`CARGO_MANIFEST_DIR`・作業ディレクトリから読む)
        let [from_dot, from_manifest, from_working] = [
            "std::path::PathBuf::from(\".\")",
            "std::env::var(\"CARGO_MANIFEST_DIR\").unwrap()",
            "std::env::current_dir().unwrap()",
        ]
        .map(|root| {
            format!(
                "fn main() {{\n    for entry in std::fs::read_dir({root}).unwrap() {{\n        println!(\"{{:?}}\", entry.unwrap().path());\n    }}\n}}\n"
            )
        });
        for (case, (extra, files)) in [
            (
                "literal include",
                ("include!(\"../scripts/probe.rs\");\n".to_owned(), vec![]),
            ),
            (
                "include spelled in another case",
                ("include!(\"../Scripts/Probe.rs\");\n".to_owned(), vec![]),
            ),
            (
                "include through an included script",
                (
                    "include!(\"../scripts/loader.rs\");\n".to_owned(),
                    vec![("scripts/loader.rs", "include!(\"probe.rs\");\n")],
                ),
            ),
            (
                "macro reading the script from the package root",
                ("helper::embed!(\"scripts/probe.rs\");\n".to_owned(), vec![]),
            ),
            (
                "macro reading the directory",
                ("helper::modules!(\"scripts/\");\n".to_owned(), vec![]),
            ),
            (
                "macro reading the directory of the manifest directory",
                (
                    "helper::modules!(\"$CARGO_MANIFEST_DIR/scripts\");\n".to_owned(),
                    vec![],
                ),
            ),
            (
                "macro reading the manifest directory",
                ("helper::modules!(\"${CARGO_MANIFEST_DIR}\");\n".to_owned(), vec![]),
            ),
            (
                "build output out of the output directory",
                built(
                    "include!(concat!(env!(\"OUT_DIR\"), \"/../../../../../scripts/probe.rs\"));\n",
                ),
            ),
            (
                "escaped parent directory",
                built("include!(concat!(env!(\"OUT_DIR\"), \"/\\x2e\\x2e/probe.rs\"));\n"),
            ),
            (
                "backslashed parent directory",
                built("include!(concat!(env!(\"OUT_DIR\"), \"\\\\..\\\\probe.rs\"));\n"),
            ),
            (
                "include from the manifest directory",
                (
                    "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/scripts/probe.rs\"));\n"
                        .to_owned(),
                    vec![],
                ),
            ),
            (
                "absolute include",
                ("include!(\"/work/demo/scripts/probe.rs\");\n".to_owned(), vec![]),
            ),
            (
                "include of a file not compared",
                (
                    "include!(\"../tests/common.rs\");\n".to_owned(),
                    vec![("tests/common.rs", "include!(\"../scripts/probe.rs\");\n")],
                ),
            ),
            (
                "include of an unparsed file",
                ("include!(\"generated.in\");\n".to_owned(), vec![]),
            ),
            (
                "renamed include",
                built("use core::include as load;\nload!(concat!(env!(\"OUT_DIR\"), \"/more.rs\"));\n"),
            ),
            (
                "include of another crate",
                built("helper::include!(concat!(env!(\"OUT_DIR\"), \"/more.rs\"));\n"),
            ),
            (
                "local env macro",
                built("macro_rules! env {\n    ($name:literal) => {\n        \"/work/demo\"\n    };\n}\n"),
            ),
            (
                "macro imports of another crate",
                built("#[macro_use]\nextern crate helper;\n"),
            ),
            (
                "glob of another crate",
                built("#[allow(unused_imports)]\nuse helper::*;\n"),
            ),
            (
                "build output without a build script",
                (OUTSIDE_GENERATED.to_owned(), vec![]),
            ),
            (
                "build script naming the script",
                (OUTSIDE_GENERATED.to_owned(), vec![("build.rs", copying)]),
            ),
            (
                "build script naming the directory",
                (OUTSIDE_GENERATED.to_owned(), vec![("build.rs", listing)]),
            ),
            (
                "build script reading the package root",
                (
                    OUTSIDE_GENERATED.to_owned(),
                    vec![("build.rs", from_dot.as_str())],
                ),
            ),
            (
                "build script reading the manifest directory",
                (
                    OUTSIDE_GENERATED.to_owned(),
                    vec![("build.rs", from_manifest.as_str())],
                ),
            ),
            (
                "build script reading the working directory",
                (
                    OUTSIDE_GENERATED.to_owned(),
                    vec![("build.rs", from_working.as_str())],
                ),
            ),
            (
                "module in a macro",
                (
                    "cfg_if::cfg_if! {\n    if #[cfg(unix)] {\n        mod sys;\n    }\n}\n"
                        .to_owned(),
                    vec![("src/sys.rs", "")],
                ),
            ),
            (
                "module in a macro definition",
                (
                    "macro_rules! declare {\n    ($name:ident) => {\n        mod $name;\n    };\n}\ndeclare!(sys);\n"
                        .to_owned(),
                    vec![("src/sys.rs", "")],
                ),
            ),
            (
                "unparsed library file",
                (
                    "pub mod broken;\n".to_owned(),
                    vec![("src/broken.rs", "pub fn (\n")],
                ),
            ),
            (
                "module spelled in another case",
                ("pub mod Sys;\n".to_owned(), vec![("src/sys.rs", "")]),
            ),
        ] {
            assert_eq!(
                outside_reported(&extra, &files),
                ["entries", "levels"],
                "{case}"
            );
        }
    }

    /// Issue #684: 木に無いファイルを比べるかは版ごとに決める。中身の変わらないファイルを lib に取り込み始める
    /// (やめる) 変更は、そのファイルの宣言が片方の版にだけあるので変化になる。
    #[test]
    fn opaque_returns_compare_files_included_in_one_version() {
        let included = format!("{OUTSIDE_ROOT}include!(\"../scripts/probe.rs\");\n");
        for (case, before, after) in [
            ("include added", OUTSIDE_ROOT, included.as_str()),
            ("include removed", included.as_str(), OUTSIDE_ROOT),
        ] {
            let api = changes(
                &[("src/lib.rs", before), ("scripts/probe.rs", OUTSIDE_SCRIPT)],
                &[("src/lib.rs", after)],
            );
            assert!(modified(&api, "entries"), "{case}: {api:?}");
        }
    }

    /// Issue #684: 木に無いファイルの中の `include!` は lib に入らないので、範囲の glob を確かめ切れなくしない
    /// (Issue #381)。
    #[test]
    fn opaque_returns_keep_globs_confined_beside_includes_outside_the_library() {
        assert_eq!(
            scope_reported(
                SCOPE_ROOT,
                SCOPE_MODULE,
                &[("scripts/expand.rs", "include!(\"generated.rs\");\n")]
            ),
            ["outer", "Client.get", "take"]
        );
    }

    /// `mod` の中の取り込みの変化は、マクロが作る見えない項目の代わりに module の名前で伝える (Issue #381 の
    /// レビューで、`mod` の宣言を親の取り込みに結ぶと見落とすと分かった)。
    #[test]
    fn opaque_returns_follow_module_names_through_imports_inside_modules() {
        let before = "pub mod a {\n    pub type Hidden = ();\n}\npub mod b {\n    pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\n}\nmacro_rules! install {\n    () => {\n        pub fn made() -> impl Copy {\n            Hidden::default()\n        }\n    };\n}\nmod m {\n    use crate::a::Hidden;\n    install!();\n}\npub fn produce() -> impl Copy {\n    m::made()\n}\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let after = before.replace("use crate::a::Hidden;", "use crate::b::Hidden;");
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(modified(&api, "produce"), "{api:?}");
        assert!(!modified(&api, "unrelated"), "{api:?}");
        // ファイルの module (`mod m;`) の宣言も、中の module の取り込みの印を参照する (Issue #697 の批評 B6)
        let root = "macro_rules! install {\n    () => {\n        pub fn made() -> impl Copy {\n            Hidden::default()\n        }\n    };\n}\npub mod a {\n    pub type Hidden = ();\n}\npub mod b {\n    pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\n}\nmod m;\npub fn produce() -> impl Copy {\n    m::made()\n}\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let module = "use crate::a::Hidden;\ninstall!();\n";
        let changed = module.replace("use crate::a::", "use crate::b::");
        let api = changes(
            &[("src/lib.rs", root), ("src/m.rs", module)],
            &[("src/m.rs", &changed)],
        );
        assert!(modified(&api, "produce"), "{api:?}");
        assert!(!modified(&api, "unrelated"), "{api:?}");
    }

    /// extern ブロックの中の static は宣言として持ち、型の変化を参照する関数へ伝える (Issue #381 の
    /// レビューで、extern ブロックを外へ効き得る構成として飛ばすと見落とすと分かった)。
    #[test]
    fn opaque_returns_follow_extern_statics() {
        let before = "type Hidden = ();\nextern \"C\" {\n    static VALUE: Hidden;\n}\npub fn produce() -> impl Copy {\n    unsafe { VALUE }\n}\npub fn ordinary() -> impl Copy {\n    0u8\n}\n";
        let after = before.replace(
            "type Hidden = ();",
            "type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;",
        );
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(modified(&api, "produce"), "{api:?}");
        assert!(!modified(&api, "ordinary"), "{api:?}");
    }

    #[test]
    fn opaque_return_moves_compare_the_verified_source_body() {
        let root = "pub mod a;\npub mod b;\npub use a::produce;\n";
        let destination_root = root.replace("a::produce", "b::produce");
        let before = "pub fn produce() -> impl Copy { 0u8 }\n";
        for (body, changed) in [
            ("0u8", false),
            ("core::marker::PhantomData::<std::rc::Rc<()>>", true),
        ] {
            let after =
                format!("pub fn anchor() {{}}\npub fn produce() -> impl Copy {{ {body} }}\n");
            let api = changes(
                &[
                    ("src/lib.rs", root),
                    ("src/a.rs", before),
                    ("src/b.rs", "pub fn anchor() {}\n"),
                ],
                &[
                    ("src/lib.rs", &destination_root),
                    ("src/a.rs", "// moved\n"),
                    ("src/b.rs", &after),
                ],
            );
            assert!(
                api.moved.iter().any(|movement| movement.name == "produce"),
                "{api:?}"
            );
            assert_eq!(modified(&api, "produce"), changed, "{body}: {api:?}");
        }
    }

    #[test]
    fn opaque_returns_keep_cfg_conditions_paired_with_each_body() {
        let before = "#[cfg(feature = \"wide\")]\npub fn produce() -> impl Copy { 0u8 }\n#[cfg(not(feature = \"wide\"))]\npub fn produce() -> impl Copy { core::marker::PhantomData::<std::rc::Rc<()>> }\n";
        let after = "#[cfg(feature = \"wide\")]\npub fn produce() -> impl Copy { core::marker::PhantomData::<std::rc::Rc<()>> }\n#[cfg(not(feature = \"wide\"))]\npub fn produce() -> impl Copy { 0u8 }\n";
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
        assert!(modified(&api, "produce"), "{api:?}");
    }

    #[test]
    fn opaque_returns_follow_trait_headers_and_module_path_attributes() {
        let before = "trait Marker: Send {}\ntype Hidden = core::marker::PhantomData<Box<dyn Marker>>;\npub fn produce() -> impl Copy { Hidden::default() }\n";
        let after = before.replace("Marker: Send", "Marker");
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(modified(&api, "produce"), "{api:?}");
        // 中身を変えない trait のコメント・整形は、指紋を変えない。
        let after = before.replace("Marker: Send", "Marker : /* same */ Send");
        let api = changes(&[("src/lib.rs", before)], &[("src/lib.rs", &after)]);
        assert!(!modified(&api, "produce"), "{api:?}");
        let root = "#[path = \"first.rs\"]\nmod selected;\npub fn produce() -> impl Copy { selected::make() }\n";
        let after = root.replace("first.rs", "second.rs");
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/first.rs", "pub fn make() -> impl Copy { () }\n"),
                (
                    "src/second.rs",
                    "pub fn make() -> impl Copy { core::marker::PhantomData::<std::rc::Rc<()>> }\n",
                ),
            ],
            &[("src/lib.rs", &after)],
        );
        assert!(modified(&api, "produce"), "{api:?}");
    }

    /// Issue #696 の再現の crate。`codec` に非公開の module `varint` を足して `encode` から呼ぶと、足した関数 `push`
    /// と同じ名前は、`lib.rs` ではフィールド (`Buf::push` の宣言・参照・構造体の式とパターン)、メソッドの呼び出し
    /// (`Vec::push`・`Stack::push`) の名前と、同じ名前のメソッド (`Stack::push`) の宣言の名前にだけ現れる。
    const MEMBER_ROOT: &str = "pub mod codec;\n\npub struct Buf {\n    pub push: u8,\n}\n\npub fn items(b: &Buf) -> impl Copy {\n    b.push\n}\n\npub fn pushed(v: &mut Vec<u8>) -> impl Copy {\n    v.push(1);\n    0u8\n}\n\npub fn rebuilt(b: Buf) -> impl Copy {\n    let Buf { push: p } = b;\n    Buf { push: p }.push\n}\n\npub struct Stack(Vec<u8>);\n\nimpl Stack {\n    pub fn push(&mut self, value: u8) {\n        self.0.push(value);\n    }\n}\n\npub fn stacked(s: &mut Stack) -> impl Copy {\n    s.push(1);\n    0u8\n}\n\npub struct Queue(Vec<u8>);\n\nimpl Queue {\n    pub fn push(&mut self, value: u8) -> impl Copy {\n        self.0.push(value);\n        value\n    }\n}\n\npub fn queued(q: &mut Queue) -> impl Copy {\n    q.push(1)\n}\n";
    const MEMBER_CODEC: &str =
        "pub fn encode(out: &mut Vec<u8>, value: u8) {\n    out.push(value);\n}\n";

    /// Issue #696: 足した自由関数 `push` は、メソッドの呼び出しの名前とフィールドの位置の名前からは指せないので、
    /// それらを読むだけの不透明な戻り値の関数に伝えない。同じ名前のメソッドの宣言も、名前の位置では変化を受けない:
    /// 型が本体に依存しない `Stack::push` も、不透明な戻り値で型が本体の参照にも依存する `Queue::push` も、それを
    /// 呼ぶ関数も報告しない。
    #[test]
    fn opaque_returns_ignore_new_functions_named_like_members_and_fields() {
        let codec = format!(
            "mod varint;\n\n{}",
            MEMBER_CODEC.replace("out.push(value);", "varint::push(out, value);")
        );
        let api = changes(
            &[("src/lib.rs", MEMBER_ROOT), ("src/codec.rs", MEMBER_CODEC)],
            &[
                ("src/codec.rs", &codec),
                (
                    "src/codec/varint.rs",
                    "pub(crate) fn push(out: &mut Vec<u8>, value: u8) {\n    out.push(value);\n}\n",
                ),
            ],
        );
        for name in [
            "items",
            "pushed",
            "rebuilt",
            "stacked",
            "Queue.push",
            "queued",
        ] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #696 の対照: 関連項目の変化は、メソッドの呼び出し (`p.method()`) と型の後ろの名前 (`Plain::assoc()`・
    /// `Self::hidden()`・generics の引数の `T::shape(t)`) に届く。自由関数の変化は、module を前に書いた呼び出し
    /// (`make::helper()`) と名前だけの呼び出し (`inner()`) に届く。enum の変化は、variant のパス (`Mode::Quick`) の
    /// 前の型の名前で届く。届くのは変わった項目を指し得る関数だけ。
    #[test]
    fn opaque_returns_follow_members_and_qualified_items() {
        let root = "pub mod kinds;\npub mod make;\n\nuse kinds::{Mode, Plain, Shape};\n\npub fn by_method(p: &Plain) -> impl Sized {\n    p.method()\n}\n\npub fn by_type() -> impl Sized {\n    Plain::assoc()\n}\n\npub fn by_generic<T: Shape>(t: &T) -> impl Sized {\n    T::shape(t)\n}\n\npub fn by_module() -> impl Sized {\n    make::helper()\n}\n\npub fn by_variant() -> impl Sized {\n    Mode::Quick\n}\n";
        let kinds = "pub struct Plain;\n\nimpl Plain {\n    pub fn method(&self) -> impl Sized {\n        1u8\n    }\n\n    pub fn assoc() -> impl Sized {\n        2u8\n    }\n\n    fn hidden() -> impl Sized {\n        3u8\n    }\n\n    pub fn by_self() -> impl Sized {\n        Self::hidden()\n    }\n}\n\npub trait Shape {\n    fn shape(&self) -> impl Sized {\n        4u8\n    }\n}\n\npub enum Mode {\n    Quick,\n    Slow,\n}\n";
        let make = "pub(crate) fn helper() -> impl Sized {\n    5u8\n}\n\nfn inner() -> impl Sized {\n    6u8\n}\n\npub fn by_bare() -> impl Sized {\n    inner()\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/kinds.rs", kinds),
            ("src/make.rs", make),
        ];
        let non_send = |literal: &str| format!("std::rc::Rc::new({literal})");
        for (path, from, to, reported, untouched) in [
            (
                "src/kinds.rs",
                "1u8",
                non_send("1u8"),
                "by_method",
                "by_type",
            ),
            (
                "src/kinds.rs",
                "2u8",
                non_send("2u8"),
                "by_type",
                "by_method",
            ),
            (
                "src/kinds.rs",
                "3u8",
                non_send("3u8"),
                "Plain.by_self",
                "by_type",
            ),
            (
                "src/kinds.rs",
                "4u8",
                non_send("4u8"),
                "by_generic",
                "by_method",
            ),
            (
                "src/make.rs",
                "5u8",
                non_send("5u8"),
                "by_module",
                "by_bare",
            ),
            (
                "src/make.rs",
                "6u8",
                non_send("6u8"),
                "by_bare",
                "by_module",
            ),
            (
                "src/kinds.rs",
                "Slow,",
                "Slow(std::rc::Rc<u8>),".to_owned(),
                "by_variant",
                "by_method",
            ),
        ] {
            let source = files.iter().find(|(file, _)| *file == path).unwrap().1;
            let api = changes(&files, &[(path, &source.replace(from, &to))]);
            assert!(modified(&api, reported), "{from}: {reported}: {api:?}");
            assert!(!modified(&api, untouched), "{from}: {untouched}: {api:?}");
        }
    }

    /// Issue #696: 型の後ろの名前 (enum の variant のパス・`Self::name`、取り込んだ型 (`Meta::default()`・
    /// `use super::SectionId;` の後の `SectionId::Meta`)・prelude の型 (`Vec::new()`・`u8::MAX`)・generics の引数
    /// (`T::default()`) の後ろの名前) は、同じ名前の自由な項目 (構造体 `Meta`、足した関数 `new`・`default` と定数
    /// `MAX`) を指さない。`derive` の付いた型も、item 位置のマクロ (`thread_local!`) を呼ぶ module で定義した型
    /// (`Meta`) も、cfg の付いた `mod` の中から取り込んだ型も、型と決める (`derive` は型を消さず、マクロは明示の定義
    /// と同じ名前の項目を足せず、`sections` を置かない設定では使う側も無い)。enum の variant の宣言の名前も参照に
    /// しない。対照:
    /// 構造体 `Meta` を使う `read_meta` と `Meta::default()` を返す `fresh` には、`Meta` の変化が届く。
    #[test]
    fn opaque_returns_ignore_free_items_named_like_type_members() {
        let root = "pub mod meta;\n#[cfg(feature = \"wide\")]\npub mod sections;\npub mod tools;\n";
        let meta = "#[derive(Default)]\npub struct Meta {\n    pub entries: Vec<u8>,\n}\n\nthread_local! {\n    static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };\n}\n";
        let sections = "pub mod kinds;\n\nuse crate::meta::Meta;\n\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum SectionId {\n    Meta,\n    Body,\n}\n\nimpl SectionId {\n    pub fn all() -> impl Sized {\n        [Self::Meta, Self::Body]\n    }\n}\n\npub fn first() -> impl Sized {\n    SectionId::Meta\n}\n\npub fn read_meta(m: &Meta) -> impl Sized + '_ {\n    &m.entries\n}\n\npub fn fresh() -> impl Sized {\n    Meta::default()\n}\n\npub fn empty() -> impl Sized {\n    let made: Vec<u8> = Vec::new();\n    made\n}\n\npub fn made<T: Default>() -> impl Sized {\n    T::default()\n}\n\npub fn top() -> impl Sized {\n    u8::MAX\n}\n";
        let kinds =
            "use super::SectionId;\n\npub fn kind() -> impl Sized {\n    SectionId::Meta\n}\n";
        let tools = "pub fn tool() {}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/meta.rs", meta),
            ("src/sections.rs", sections),
            ("src/sections/kinds.rs", kinds),
            ("src/tools.rs", tools),
        ];
        let api = changes(
            &files,
            &[("src/meta.rs", &meta.replace("Vec<u8>", "std::rc::Rc<u8>"))],
        );
        for name in ["read_meta", "fresh"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
        for name in ["SectionId.all", "first", "kind"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
        let added = format!(
            "{tools}\nfn new() -> u8 {{\n    0\n}}\n\nfn default() -> u8 {{\n    0\n}}\n\nconst MAX: u8 = 0;\n"
        );
        let api = changes(&files, &[("src/tools.rs", &added)]);
        for name in ["fresh", "empty", "made", "top"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #696: 後から解く修飾パスの後ろの名前 (`a::id()`・impl の見出しの `consts::capacity()`) は、同じ名前の
    /// 局所の束縛があっても局所の名前にしない。関数の中身だけの変化 (戻り値の型) は、その出現を経て届く。
    #[test]
    fn opaque_returns_follow_qualified_items_named_like_locals() {
        let root = "pub mod a;\npub mod consts;\n\npub fn pair() -> impl Sized {\n    let id = 3u8;\n    (id, a::id())\n}\n\npub struct Ring<const N: usize>;\n\nimpl Ring<{ consts::capacity() }> {\n    pub fn ring(&self) -> impl Sized {\n        let capacity = 1u8;\n        capacity\n    }\n}\n";
        let a = "pub fn id() -> u8 {\n    1\n}\n";
        let consts = "pub const fn capacity() -> usize {\n    4\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/a.rs", a),
            ("src/consts.rs", consts),
        ];
        let api = changes(
            &files,
            &[(
                "src/a.rs",
                "pub fn id() -> std::rc::Rc<u8> {\n    std::rc::Rc::new(1)\n}\n",
            )],
        );
        assert!(modified(&api, "pair"), "{api:?}");
        let api = changes(&files, &[("src/consts.rs", &consts.replace('4', "8"))]);
        assert!(modified(&api, "Ring.ring"), "{api:?}");
    }

    /// Issue #696: 前の部分が型と決められない修飾パスの後ろの名前は名前のまま (自由な項目も指し得る): crate root の
    /// `extern crate self as root;` の別名 (`root::push()`)、ブロックの use 宣言が型を隠す名前 (`use crate::codec as
    /// Codec;` の後の `Codec::push()`)、extern prelude に入れた別名が prelude の型を隠す名前 (`extern crate self as
    /// Vec;` の後の `Vec::new()`)。対照: 隠されない `Codec::push()` は構造体の関連関数だけを指す。
    #[test]
    fn opaque_returns_keep_qualified_items_behind_aliases_and_shadows() {
        let root = "extern crate self as root;\nextern crate self as Vec;\n\npub mod codec;\npub mod users;\n\npub struct Codec;\n\nimpl Codec {\n    pub fn push() -> u8 {\n        0\n    }\n}\n\npub fn push() -> u8 {\n    1\n}\n\npub fn new() -> u8 {\n    2\n}\n";
        let codec = "pub fn push() -> u8 {\n    3\n}\n";
        let users = "use crate::Codec;\n\npub fn through_root() -> impl Sized {\n    root::push()\n}\n\npub fn shadowed() -> impl Sized {\n    use crate::codec as Codec;\n    Codec::push()\n}\n\npub fn typed() -> impl Sized {\n    Codec::push()\n}\n\npub fn aliased() -> impl Sized {\n    Vec::new()\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/codec.rs", codec),
            ("src/users.rs", users),
        ];
        for (from, to, reported) in [
            (
                "pub fn push() -> u8 {\n    1\n}",
                "pub fn push() -> std::rc::Rc<u8> {\n    std::rc::Rc::new(1)\n}",
                ["through_root", "shadowed"].as_slice(),
            ),
            (
                "pub fn new() -> u8 {\n    2\n}",
                "pub fn new() -> std::rc::Rc<u8> {\n    std::rc::Rc::new(2)\n}",
                ["aliased"].as_slice(),
            ),
        ] {
            let api = changes(&files, &[("src/lib.rs", &root.replace(from, to))]);
            for name in reported {
                assert!(modified(&api, name), "{name}: {api:?}");
            }
            assert!(!modified(&api, "typed"), "{api:?}");
        }
    }

    /// Issue #696: 前の部分を型と確かめられない修飾パスの後ろの名前は名前のまま (自由な項目も指し得る): 項目を
    /// 置き換え得る属性 (属性マクロ) の付いた構造体 (`Marked::default()`) と型別名 (`Alias::default()`。prelude の
    /// 型と同じ名前の `Box::default()` も。resolver が足す prelude の候補は型でも、型別名は型と確かめられない)、
    /// manifest の依存の別名が prelude の型を隠す名前 (`Vec = { package = .. }` の後の `Vec::new()`)。足した自由な
    /// `default`・`new` は、これらに届く。対照: 属性の無い構造体 (`Meta::default()`) と、依存の別名に無い prelude の
    /// 型 (`String::new()`) には届かない。
    #[test]
    fn opaque_returns_keep_free_names_behind_unproven_types() {
        let cargo = format!(
            "{CARGO}\n[dependencies]\nmarker = {{ path = \"marker\" }}\nVec = {{ package = \"vecs\", path = \"vecs\" }}\n"
        );
        let root = "pub mod marked;\npub mod meta;\npub mod tools;\npub mod users;\n";
        let meta = "#[derive(Default)]\npub struct Meta;\n";
        let marked = "#[marker::mark]\n#[derive(Default)]\npub struct Marked;\n\n#[marker::mark]\npub type Alias = crate::meta::Meta;\n\n#[marker::mark]\npub type Box = crate::meta::Meta;\n";
        let users = "use crate::marked::{Alias, Box, Marked};\nuse crate::meta::Meta;\n\npub fn by_marked() -> impl Sized {\n    Marked::default()\n}\n\npub fn by_alias() -> impl Sized {\n    Alias::default()\n}\n\npub fn by_prelude_alias() -> impl Sized {\n    Box::default()\n}\n\npub fn by_dependency() -> impl Sized {\n    Vec::new()\n}\n\npub fn by_type() -> impl Sized {\n    Meta::default()\n}\n\npub fn by_prelude() -> impl Sized {\n    String::new()\n}\n";
        let tools = "pub fn tool() {}\n";
        let files = [
            ("Cargo.toml", cargo.as_str()),
            ("src/lib.rs", root),
            ("src/marked.rs", marked),
            ("src/meta.rs", meta),
            ("src/tools.rs", tools),
            ("src/users.rs", users),
        ];
        let added =
            format!("{tools}\nfn new() -> u8 {{\n    0\n}}\n\nfn default() -> u8 {{\n    0\n}}\n");
        let api = changes(&files, &[("src/tools.rs", &added)]);
        for name in ["by_marked", "by_alias", "by_prelude_alias", "by_dependency"] {
            assert!(modified(&api, name), "{name}: {api:?}");
        }
        for name in ["by_type", "by_prelude"] {
            assert!(!modified(&api, name), "{name}: {api:?}");
        }
    }

    /// Issue #696: trait の必須の関数と extern ブロックの関数も宣言にする。必須の関数の型の変化はメソッドの呼び出し
    /// (`s.get()`) に、extern ブロックの関数の型の変化は呼び出し (`ext()`) に届く (どちらも今までは宣言に無く、届かな
    /// かった)。
    #[test]
    fn opaque_returns_follow_required_trait_functions_and_extern_functions() {
        let before = "pub trait Source {\n    fn get(&self) -> u8;\n}\n\npub fn read(s: &dyn Source) -> impl Sized {\n    s.get()\n}\n\nunsafe extern \"C\" {\n    fn ext() -> u8;\n}\n\npub fn called() -> impl Sized {\n    unsafe { ext() }\n}\n";
        for (from, to, reported, untouched) in [
            (
                "fn get(&self) -> u8;",
                "fn get(&self) -> std::rc::Rc<u8>;",
                "read",
                "called",
            ),
            ("fn ext() -> u8;", "fn ext() -> *mut u8;", "called", "read"),
        ] {
            let api = changes(
                &[("src/lib.rs", before)],
                &[("src/lib.rs", &before.replace(from, to))],
            );
            assert!(modified(&api, reported), "{from}: {api:?}");
            assert!(!modified(&api, untouched), "{from}: {api:?}");
        }
    }

    /// Issue #696: 型の引数の並びの関連型の境界 (`Iterator<Item: Clone>`) は型の引数と見分けられないので名前に、
    /// 型の束縛 (`Iterator<Item = …>`) の名前と `<Wrap as Iterator>::Item` の後ろの名前は関連項目の名前にする。
    /// どちらにも関連型 (`type Item`) の変化は届く。
    #[test]
    fn opaque_returns_follow_associated_type_bounds_and_bindings() {
        for bound in ["Item: Clone", "Item = <Wrap as Iterator>::Item"] {
            let before = format!(
                "pub struct Wrap;\n\nimpl Iterator for Wrap {{\n    type Item = u8;\n    fn next(&mut self) -> Option<Self::Item> {{\n        None\n    }}\n}}\n\npub fn items() -> impl Iterator<{bound}> {{\n    Wrap\n}}\n"
            );
            let after = before.replace("type Item = u8;", "type Item = std::rc::Rc<u8>;");
            let api = changes(&[("src/lib.rs", &before)], &[("src/lib.rs", &after)]);
            assert!(modified(&api, "items"), "{bound}: {api:?}");
        }
    }

    /// Issue #697 の再現の crate。`a` は `b` の定数 `LIMIT` を取り込み、`items` は `a::keep` を呼ぶ。
    const IMPORT_ROOT: &str = "pub mod a;\npub mod b;\n\npub fn items(v: &[u8]) -> impl Iterator<Item = u8> + '_ {\n    v.iter().copied().filter(|&x| a::keep(x))\n}\n";
    const IMPORT_A: &str =
        "use crate::b::LIMIT;\n\npub fn keep(x: u8) -> bool {\n    x < LIMIT\n}\n";
    const IMPORT_B: &str = "pub const LIMIT: u8 = 10;\npub const OTHER: u8 = 3;\n";
    const IMPORT: [(&str, &str); 3] = [
        ("src/lib.rs", IMPORT_ROOT),
        ("src/a.rs", IMPORT_A),
        ("src/b.rs", IMPORT_B),
    ];

    /// `base` の crate を `overrides` で差し替えてコミットし、`edits` を加えたとき、`names` のうち modified に
    /// 出たもの。
    fn import_reported<'a>(
        base: &[(&'a str, &'a str)],
        overrides: &[(&'a str, &'a str)],
        edits: &[(&str, &str)],
        names: &[&'static str],
    ) -> Vec<&'static str> {
        let mut files: BTreeMap<&str, &str> = base.iter().copied().collect();
        files.extend(overrides.iter().copied());
        let files: Vec<_> = files.into_iter().collect();
        let api = changes(&files, edits);
        names
            .iter()
            .copied()
            .filter(|name| modified(&api, name))
            .collect()
    }

    #[test]
    fn opaque_returns_follow_item_macro_outputs_in_the_calling_module() {
        let root = "macro_rules! install { () => { pub fn made() -> impl Copy { Hidden::default() } }; }\n";
        let callers = "pub fn outside() -> impl Copy { m::made() }\npub fn unaffected() -> impl Copy { 4u8 }\n";
        let inside = "install!();\npub fn inside() -> impl Copy { made() }\n";
        let hidden = "pub type Hidden = ();";
        let changed = "pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;";
        let names = ["outside", "inside", "unaffected"];
        let local = format!("{root}pub mod m {{\n{hidden}\n{inside}}}\n{callers}");
        let imported = format!(
            "{root}pub mod a {{ {hidden} }}\npub mod m {{\nuse crate::a::Hidden;\n{inside}}}\n{callers}"
        );
        for source in [&local, &imported] {
            assert_eq!(
                import_reported(
                    &[("src/lib.rs", source)],
                    &[],
                    &[("src/lib.rs", &source.replace(hidden, changed))],
                    &names
                ),
                ["outside", "inside"]
            );
        }
        let external = format!(
            "{root}pub mod a {{ {hidden} }}\npub mod b {{ {changed} }}\npub mod m;\n{callers}"
        );
        let module = format!("use crate::a::Hidden;\n{inside}");
        let files = [
            ("src/lib.rs", external.as_str()),
            ("src/m.rs", module.as_str()),
        ];
        for (path, edit) in [
            ("src/m.rs", module.replace("crate::a", "crate::b")),
            ("src/lib.rs", external.replace(hidden, changed)),
        ] {
            assert_eq!(
                import_reported(&files, &[], &[(path, &edit)], &names),
                ["outside", "inside"]
            );
        }
    }

    #[test]
    fn item_macro_arguments_follow_private_functions_visible_at_the_call() {
        let root = "macro_rules! install { ($f:ident) => { pub fn made() -> impl Clone { $f() } }; }\npub mod m;\nmod other;\npub fn outside() -> impl Clone { m::made() }\n";
        let helper = "fn value() -> impl Clone { 1u8 }\n";
        let module = format!("{helper}install!(value);\n");
        let files = [
            ("src/lib.rs", root),
            ("src/m.rs", &module),
            ("src/other.rs", helper),
        ];
        for (path, source, expected) in [
            ("src/m.rs", module.as_str(), vec!["outside"]),
            ("src/other.rs", helper, vec![]),
        ] {
            let edit = source.replace("1u8", "std::rc::Rc::new(1u8)");
            assert_eq!(
                import_reported(&files, &[], &[(path, &edit)], &["outside"]),
                expected
            );
        }
    }

    /// Issue #697: 文面の変わった use 宣言は束縛ごとに比べる。同じものを取り込む束縛 (`LIMIT`) は変化にせず、足した
    /// 束縛 (`OTHER`) の名前だけを変化に入れるので、`a` のほかの宣言を経る `items` に届かない。
    #[test]
    fn opaque_returns_compare_changed_imports_per_binding() {
        // Issue の再現
        let a = "use crate::b::{LIMIT, OTHER};\n\npub fn keep(x: u8) -> bool {\n    x < LIMIT\n}\n\npub fn other() -> u8 {\n    OTHER\n}\n";
        assert!(import_reported(&IMPORT, &[], &[("src/a.rs", a)], &["items"]).is_empty());
        // 書き方を変えた・組み込みの属性を付けた束縛も、同じものを取り込むので変化にしない
        for a in [
            IMPORT_A.replace("use crate::b::LIMIT;", "use crate::b::{LIMIT};"),
            IMPORT_A.replace(
                "use crate::b::LIMIT;",
                "#[allow(unused_imports)]\nuse crate::b::LIMIT;",
            ),
        ] {
            let reported = import_reported(&IMPORT, &[], &[("src/a.rs", &a)], &["items"]);
            assert!(reported.is_empty(), "{a}");
        }
        // 宣言の間を移った束縛も変化にしない
        let split = IMPORT_A.replace(
            "use crate::b::LIMIT;",
            "use crate::b::LIMIT;\nuse crate::b::OTHER;",
        );
        let joined = IMPORT_A.replace("use crate::b::LIMIT;", "use crate::b::{LIMIT, OTHER};");
        let reported = import_reported(
            &IMPORT,
            &[("src/a.rs", &split)],
            &[("src/a.rs", &joined)],
            &["items"],
        );
        assert!(reported.is_empty());
        // std の derive (展開が束縛を名前で書かずに使わない) がある module も束縛ごとに比べる
        let derived = format!("{IMPORT_A}\n#[derive(Clone, Debug)]\npub struct Pair;\n");
        let joined = derived.replace("use crate::b::LIMIT;", "use crate::b::{LIMIT, OTHER};");
        let reported = import_reported(
            &IMPORT,
            &[("src/a.rs", &derived)],
            &[("src/a.rs", &joined)],
            &["items"],
        );
        assert!(reported.is_empty());
        // 対照: 経路の変わった束縛 (`LIMIT` を別の定数にする) と、有る条件の変わった束縛 (`#[cfg]` を付けた) は、
        // その名前を参照する宣言 (`limit`) に届く
        let a = format!("{IMPORT_A}\npub fn limit() -> impl Copy {{\n    LIMIT\n}}\n");
        for to in [
            "use crate::b::OTHER as LIMIT;",
            "#[cfg(feature = \"wide\")]\nuse crate::b::LIMIT;",
        ] {
            let edited = a.replace("use crate::b::LIMIT;", to);
            let reported = import_reported(
                &IMPORT,
                &[("src/a.rs", &a)],
                &[("src/a.rs", &edited)],
                &["items", "limit"],
            );
            assert_eq!(reported, ["limit"], "{to}");
        }
        // 対照: `self` の取り込み (型の名前空間だけ) に変えた束縛は、値の名前空間の同じ名前の関数を参照する宣言に届く
        let b = format!("{IMPORT_B}pub mod helper {{}}\n\npub fn helper() -> u8 {{\n    1\n}}\n");
        let a = format!(
            "use crate::b::helper;\n{IMPORT_A}\npub fn helped() -> impl Copy {{\n    helper()\n}}\n"
        );
        let narrowed = a.replace("use crate::b::helper;", "use crate::b::helper::{self};");
        let reported = import_reported(
            &IMPORT,
            &[("src/a.rs", &a), ("src/b.rs", &b)],
            &[("src/a.rs", &narrowed)],
            &["items", "helped"],
        );
        assert_eq!(reported, ["helped"]);
        // 対照: 置いた module が 1 つに決まらないファイル (`#[path]` で 2 度使う) の use 宣言は、束縛ごとに比べない
        let root = IMPORT_ROOT.replace(
            "pub mod a;\n",
            "pub mod a;\n#[path = \"a.rs\"]\npub mod again;\n",
        );
        let joined = IMPORT_A.replace("use crate::b::LIMIT;", "use crate::b::{LIMIT, OTHER};");
        let reported = import_reported(
            &IMPORT,
            &[("src/lib.rs", &root)],
            &[("src/a.rs", &joined)],
            &["items"],
        );
        assert_eq!(reported, ["items"]);
        // 対照: 展開の見えない属性の付いた use 宣言は束縛ごとに比べず、今までどおり module の全ての宣言に伝える
        let attributed = IMPORT_A.replace(
            "use crate::b::LIMIT;",
            "#[visible::trace]\nuse crate::b::LIMIT;",
        );
        let reported = import_reported(&IMPORT, &[], &[("src/a.rs", &attributed)], &["items"]);
        assert_eq!(reported, ["items"]);
    }

    /// メソッドを呼ぶ不透明な戻り値の関数 (`doubled`) と、書いた trait の関連項目だけを呼ぶ関数 (`named`) と、
    /// どちらも呼ばない関数を経る `items` を持つ crate (Issue #697)。
    const METHOD_IMPORT_ROOT: &str = "pub mod a;\npub mod b;\npub mod ext;\n\npub fn items(v: &[u8]) -> impl Iterator<Item = u8> + '_ {\n    v.iter().copied().filter(|&x| a::keep(x))\n}\n";
    const METHOD_IMPORT_A: &str = "use crate::b::LIMIT;\nuse crate::ext::Ext;\n\npub fn keep(x: u8) -> bool {\n    x < LIMIT\n}\n\npub fn doubled(v: &[u8]) -> impl Iterator<Item = u8> + '_ {\n    v.iter().map(|&x| x.twice())\n}\n\npub fn named() -> impl Sized {\n    <u8 as Ext>::twice(1)\n}\n";
    const METHOD_IMPORT_B: &str = "pub const LIMIT: u8 = 10;\npub const OTHER: u8 = 3;\npub struct Plain;\npub fn helper() {}\npub type Alias = u8;\n";
    const METHOD_IMPORT_EXT: &str = "pub trait Ext {\n    fn twice(self) -> u8;\n}\n\nimpl Ext for u8 {\n    fn twice(self) -> u8 {\n        self * 2\n    }\n}\n";
    const METHOD_IMPORT: [(&str, &str); 4] = [
        ("src/lib.rs", METHOD_IMPORT_ROOT),
        ("src/a.rs", METHOD_IMPORT_A),
        ("src/b.rs", METHOD_IMPORT_B),
        ("src/ext.rs", METHOD_IMPORT_EXT),
    ];
    const METHOD_IMPORT_OPAQUE: [&str; 3] = ["items", "doubled", "named"];

    /// [`METHOD_IMPORT`] の crate (`overrides` で差し替える) の、`src/a.rs` の最初の use 宣言を `to` に書き換えた
    /// とき、[`METHOD_IMPORT_OPAQUE`] のうち modified に出たもの。
    fn method_import_reported(overrides: &[(&'static str, &str)], to: &str) -> Vec<&'static str> {
        let a = overrides
            .iter()
            .find(|(path, _)| *path == "src/a.rs")
            .map_or(METHOD_IMPORT_A, |(_, source)| source);
        let edited = a.replacen("use crate::b::LIMIT;", to, 1);
        assert_ne!(edited, a);
        import_reported(
            &METHOD_IMPORT,
            overrides,
            &[("src/a.rs", &edited)],
            &METHOD_IMPORT_OPAQUE,
        )
    }

    /// Issue #697: trait を取り込み得る束縛 (crate の外の項目・解けない経路) の変化は、置いた module のメソッドの
    /// 解決の印で、メソッドを呼ぶ宣言 (`doubled`) に届く。trait でないと確かめた束縛 (定数・構造体・関数・module・
    /// 型別名) の変化は届かない。書いた trait の関連項目 (`<u8 as Ext>::twice`) はスコープの trait で解決しないので、
    /// 印を参照しない。外の crate を指すと決められない `_` の取り込みと glob は従来どおり広く伝える。
    #[test]
    fn opaque_returns_follow_import_changes_that_may_bring_traits() {
        for to in [
            "use crate::b::{LIMIT, OTHER};",
            "use crate::b::{LIMIT, Plain};",
            "use crate::b::{LIMIT, helper};",
            "use crate::b::{self, LIMIT};",
            "use crate::b::{LIMIT, Alias};",
        ] {
            assert!(method_import_reported(&[], to).is_empty(), "{to}");
        }
        for to in [
            "use crate::b::LIMIT;\nuse std::fmt::Write;",
            "use crate::b::LIMIT;\nuse std::fmt::Write as _;",
            "use crate::b::LIMIT;\nuse serde::Serialize;",
            "use crate::b::LIMIT;\nuse crate::missing::Thing;",
        ] {
            assert_eq!(method_import_reported(&[], to), ["doubled"], "{to}");
        }
        // 解けない束縛 (cfg の枝ごとの候補が多すぎて resolver が解くのをやめる名前): 全て構造体でも、解けなければ
        // trait を取り込み得るとする
        let many: String = (0..65)
            .map(|index| format!("#[cfg(feature = \"f{index}\")]\npub struct Many;\n"))
            .collect();
        let b = format!("{METHOD_IMPORT_B}{many}");
        assert_eq!(
            method_import_reported(&[("src/b.rs", &b)], "use crate::b::{LIMIT, Many};"),
            ["doubled"]
        );
        for to in [
            "use crate::b::LIMIT;\nuse crate::b::Plain as _;",
            "use crate::b::*;",
        ] {
            assert_eq!(
                method_import_reported(&[], to),
                METHOD_IMPORT_OPAQUE,
                "{to}"
            );
        }
        // 前の部分を版の crate で解く修飾パスは、module と確かめた前の部分 (`tools`) の後ろの名前なら印を参照せず、型の
        // 前の部分 (`u8`) の後ろの名前なら印を参照する。std のマクロの呼び出し (`write!` は `write_fmt` を呼ぶ) も印を
        // 参照する
        let a = format!(
            "{METHOD_IMPORT_A}\nuse crate::b as tools;\n\npub fn moduled() -> impl Sized {{\n    tools::helper()\n}}\n\npub fn typed() -> impl Sized {{\n    u8::twice(1)\n}}\n\npub fn written(text: &mut String) -> impl Sized {{\n    write!(text, \"x\")\n}}\n"
        );
        let edited = a.replacen(
            "use crate::b::LIMIT;",
            "use crate::b::LIMIT;\nuse std::fmt::Write;",
            1,
        );
        let reported = import_reported(
            &METHOD_IMPORT,
            &[("src/a.rs", &a)],
            &[("src/a.rs", &edited)],
            &["doubled", "moduled", "typed", "written"],
        );
        assert_eq!(reported, ["doubled", "typed", "written"]);
    }

    /// Issue #697: std・core の安定した module を crate の名前から書いた前の部分 (`std::mem`・`core::future`) の後ろの
    /// 名前は module の項目で、スコープの trait では解決しないので、メソッドの解決の印を参照しない。型の前の部分
    /// (`std::rc::Rc`)、std・core でない crate の module (`tokio::task`)、一覧に無い unstable の module
    /// (`std::random`) の後ろの名前と、`std` が sysroot の crate と確かめられないとき (manifest の依存に `std` の名前を
    /// 付けた・crate root の `extern crate … as std;`・スコープの解けない glob が持ち込み得る) は印を参照する。
    #[test]
    fn opaque_returns_keep_std_module_paths_out_of_method_markers() {
        /// `files` で差し替えた [`METHOD_IMPORT`] の crate で、`src/a.rs` に trait を取り込み得る束縛を足したとき、
        /// modified に出た関数。
        fn reported(files: &[(&str, &str)]) -> Vec<&'static str> {
            let a = files
                .iter()
                .find(|(path, _)| *path == "src/a.rs")
                .map(|&(_, source)| source)
                .expect("src/a.rs");
            let edited = a.replacen(
                "use crate::b::LIMIT;",
                "use crate::b::LIMIT;\nuse std::fmt::Write;",
                1,
            );
            assert_ne!(edited, a);
            import_reported(
                &METHOD_IMPORT,
                files,
                &[("src/a.rs", &edited)],
                &["doubled", "taken", "ready", "shared", "spawned", "drawn"],
            )
        }
        let a = format!(
            "{METHOD_IMPORT_A}\npub fn taken(v: &mut u8) -> impl Sized {{\n    std::mem::take(v)\n}}\n\npub fn ready() -> impl Sized {{\n    core::future::ready(0)\n}}\n\npub fn shared() -> impl Sized {{\n    std::rc::Rc::new(1)\n}}\n\npub fn spawned() -> impl Sized {{\n    tokio::task::yield_now()\n}}\n\npub fn drawn() -> impl Sized {{\n    std::random::random::<u8>()\n}}\n"
        );
        assert_eq!(
            reported(&[("src/a.rs", &a)]),
            ["doubled", "shared", "spawned", "drawn"]
        );
        // manifest の依存に `std` の名前を付けた crate では、`std::mem` は別の crate の項目
        let cargo =
            format!("{CARGO}[dependencies]\nstd = {{ package = \"watch\", version = \"1\" }}\n");
        assert_eq!(
            reported(&[("src/a.rs", &a), ("Cargo.toml", &cargo)]),
            ["doubled", "taken", "shared", "spawned", "drawn"]
        );
        // crate root の `extern crate … as std;` も extern prelude の `std` を付け替える (`core` はそのまま)
        let root = format!("#![no_std]\nextern crate watch as std;\n{METHOD_IMPORT_ROOT}");
        assert_eq!(
            reported(&[("src/a.rs", &a), ("src/lib.rs", &root)]),
            ["doubled", "taken", "shared", "spawned", "drawn"]
        );
        // スコープの解けない glob は `std`・`core` の名前を持ち込み得る
        let globbed = a.replacen(
            "use crate::ext::Ext;",
            "use crate::ext::Ext;\nuse watch::*;",
            1,
        );
        assert_eq!(
            reported(&[("src/a.rs", &globbed)]),
            ["doubled", "taken", "ready", "shared", "spawned", "drawn"]
        );
    }

    /// derive の補助の属性 (`#[serde(..)]`) の付いた構造体 `Settings` を子の module (`config`) に置き、取り込む crate
    /// (Issue #697)。`open` は `Settings` を名指し、`names` はメソッドを呼ぶだけ。
    const HELPER_ROOT: &str = "pub mod api;\n";
    const HELPER_API: &str = "pub mod config;\n\nuse self::config::Settings;\n\npub fn open(settings: Settings) -> impl Sized {\n    settings.limit\n}\n\npub fn names() -> impl Iterator<Item = usize> {\n    [1usize].into_iter()\n}\n";
    const HELPER_CONFIG: &str = "#[derive(serde::Serialize)]\n#[serde(rename_all = \"camelCase\")]\npub struct Settings {\n    pub limit: u16,\n}\n";
    const HELPER: [(&str, &str); 3] = [
        ("src/lib.rs", HELPER_ROOT),
        ("src/api.rs", HELPER_API),
        ("src/api/config.rs", HELPER_CONFIG),
    ];

    /// [`HELPER`] の crate を `overrides` で差し替え、`src/api/config.rs` の `Settings` のフィールドの型を変えたとき、
    /// `open`・`names` のうち modified に出たもの (Issue #697)。`Settings` の変化は、`src/api.rs` の use 宣言に経路の
    /// 名前で届く (批評 B5)。
    fn helper_reported(overrides: &[(&str, &str)]) -> Vec<&'static str> {
        let config = overrides
            .iter()
            .find(|(path, _)| *path == "src/api/config.rs")
            .map_or(HELPER_CONFIG, |&(_, source)| source);
        let edited = config.replacen("u16", "u32", 1);
        assert_ne!(edited, config);
        import_reported(
            &HELPER,
            overrides,
            &[("src/api/config.rs", &edited)],
            &["open", "names"],
        )
    }

    /// Issue #697: 構造体に付いた derive の補助の属性 (std の外の derive の後ろの名前 1 つの属性で、置いたスコープと
    /// crate root でほかの属性マクロに当たり得ないもの) は構造体を置き換えないので、構造体は trait でない。構造体の
    /// 変化が経路で届いた use 宣言 (批評 B5) と、文面の変わった use 宣言に足した構造体の束縛は、メソッドの解決の印を
    /// 入れない (`names`・`doubled` に届かない)。`cfg_attr` (入れ子も) の中の補助の属性と derive、同じ module の
    /// ほかの構造体の補助の属性も同じ。
    #[test]
    fn opaque_returns_keep_derive_helper_structs_out_of_method_markers() {
        let other = "#[cfg_attr(feature = \"wide\", derive(clap::Args), command(about = \"other\"))]\npub struct Other {\n    #[arg(long)]\n    pub wide: bool,\n}\n";
        for config in [
            HELPER_CONFIG.to_owned(),
            HELPER_CONFIG.replace(
                "#[serde(rename_all = \"camelCase\")]",
                "#[cfg_attr(feature = \"wide\", serde(rename_all = \"camelCase\"))]",
            ),
            HELPER_CONFIG.replace(
                "#[serde(rename_all = \"camelCase\")]",
                "#[cfg_attr(feature = \"wide\", cfg_attr(all(), serde(rename_all = \"camelCase\")))]",
            ),
            format!("{HELPER_CONFIG}{other}"),
        ] {
            assert_eq!(
                helper_reported(&[("src/api/config.rs", &config)]),
                ["open"],
                "{config}"
            );
        }
        let b = format!(
            "{METHOD_IMPORT_B}#[derive(serde::Serialize)]\n#[serde(transparent)]\npub struct Shown(u8);\n"
        );
        assert!(
            method_import_reported(&[("src/b.rs", &b)], "use crate::b::{LIMIT, Shown};").is_empty()
        );
    }

    /// Issue #697: 構造体に付いた属性が属性マクロであり得る形 (std の外の derive より前・std の derive だけの後ろの
    /// 属性、経路の属性 (`cfg_attr` の中も)、`unsafe(..)` の中の名前) か、構造体を囲む inline module に属性マクロが
    /// 付いていれば、構造体は trait であり得るので、経路で届いた use 宣言はメソッドの解決の印を入れる。
    #[test]
    fn opaque_returns_follow_structs_with_attributes_that_may_be_macros() {
        let api = HELPER_API.replace("self::config::Settings", "self::config::inner::Settings");
        for config in [
            HELPER_CONFIG.replace(
                "#[derive(serde::Serialize)]\n#[serde(rename_all = \"camelCase\")]",
                "#[serde(rename_all = \"camelCase\")]\n#[derive(serde::Serialize)]",
            ),
            HELPER_CONFIG.replace("serde::Serialize", "Debug"),
            HELPER_CONFIG.replace("#[serde(rename_all = \"camelCase\")]", "#[visible::trace]"),
            HELPER_CONFIG.replace(
                "#[serde(rename_all = \"camelCase\")]",
                "#[cfg_attr(feature = \"wide\", visible::trace)]",
            ),
            HELPER_CONFIG.replace("#[serde(rename_all = \"camelCase\")]", "#[unsafe(visible)]"),
            format!("#[visible::wrap]\npub mod inner {{\n{HELPER_CONFIG}}}\n"),
        ] {
            let mut overrides = vec![("src/api/config.rs", config.as_str())];
            if config.contains("pub mod inner") {
                overrides.push(("src/api.rs", &api));
            }
            assert_eq!(helper_reported(&overrides), ["open", "names"], "{config}");
        }
    }

    /// Issue #697: 構造体を置いたスコープに、補助の属性の名前か `derive` を取り込む use 宣言、glob (crate の中の
    /// module への glob も)、item 位置のマクロ、属性マクロの付いた兄弟の項目があれば、補助の属性の名前が属性マクロに
    /// 当たり得るので、構造体は trait であり得る。
    #[test]
    fn opaque_returns_follow_scopes_that_may_bind_helper_names() {
        let mut configs: Vec<String> = [
            "use visible::serde;\n",
            "use visible::derive;\n",
            "use visible::*;\n",
            "use crate::*;\n",
        ]
        .into_iter()
        .map(|prefix| format!("{prefix}{HELPER_CONFIG}"))
        .collect();
        configs.extend(
            ["make_others!();\n", "#[trace]\npub fn traced() {}\n"]
                .into_iter()
                .map(|suffix| format!("{HELPER_CONFIG}{suffix}")),
        );
        // crate の中の glob (`use crate::*;`) は、crate root が再公開した属性マクロを持ち込む
        let root = format!("{HELPER_ROOT}pub use visible::serde;\n");
        for config in configs {
            let mut overrides = vec![("src/api/config.rs", config.as_str())];
            if config.starts_with("use crate::*;") {
                overrides.push(("src/lib.rs", &root));
            }
            assert_eq!(helper_reported(&overrides), ["open", "names"], "{config}");
        }
    }

    /// Issue #697: crate root に、名前 1 つの属性を属性マクロに当て得る構成 (`#[macro_use] extern crate` の macro_use
    /// prelude、`macro_rules!`・`macro` の属性マクロと内側の属性マクロの feature、それらを作り得る item 位置の
    /// マクロ) があれば、補助の属性の付いた構造体は trait であり得る。
    #[test]
    fn opaque_returns_follow_crate_roots_that_may_bind_helper_names() {
        for root in [
            "#[macro_use]\nextern crate visible;\npub mod api;\n",
            "#![feature(macro_attr)]\npub mod api;\n",
            "#![feature(decl_macro)]\npub mod api;\n",
            "#![feature(custom_inner_attributes)]\npub mod api;\n",
            "pub mod api;\nmake_root!();\n",
        ] {
            assert_eq!(
                helper_reported(&[("src/lib.rs", root)]),
                ["open", "names"],
                "{root}"
            );
        }
    }

    /// Issue #697 (批評 B8): 束縛の識別には経路の起点も入れる。`use crate::ext::Ext` と 2018 の外の crate の
    /// `use ext::Ext` は同じ経路に展開されるが、別のものを取り込む。
    #[test]
    fn opaque_returns_follow_import_origins() {
        let a = METHOD_IMPORT_A.replace("use crate::ext::Ext;", "use ext::Ext;");
        let reported = import_reported(
            &METHOD_IMPORT,
            &[],
            &[("src/a.rs", &a)],
            &METHOD_IMPORT_OPAQUE,
        );
        assert_eq!(reported, ["doubled", "named"]);
    }

    /// Issue #697 (批評 B9): trait でないと言えるのは、型の名前空間の全ての候補 (cfg の枝も) が、項目を置き換え得る
    /// 属性の無い構造体・enum・union と module のときだけ。同じ名前の関数と trait、cfg の枝の trait、属性マクロの
    /// 付いた構造体、マクロが作り得る項目は trait であり得る。消した束縛は旧い版で、足した束縛は新しい版で解く。
    #[test]
    fn opaque_returns_resolve_import_bindings_in_each_version() {
        for twice in [
            "#[allow(non_snake_case)]\npub fn Twice() {}\npub trait Twice {}\n",
            "#[cfg(feature = \"wide\")]\npub struct Twice;\n#[cfg(not(feature = \"wide\"))]\npub trait Twice {}\n",
            "#[visible::trace]\npub struct Twice;\n",
            "make_twice!();\n",
        ] {
            let b = format!("{METHOD_IMPORT_B}{twice}");
            let reported =
                method_import_reported(&[("src/b.rs", &b)], "use crate::b::{LIMIT, Twice};");
            assert_eq!(reported, ["doubled"], "{twice}");
        }
        // 対照: 構造体だけなら届かない (同じ module の item 位置のマクロも、同じ名前の型の定義を隠せない)
        for twice in [
            "pub struct Twice;\n",
            "pub struct Twice;\nmake_others!();\n",
        ] {
            let b = format!("{METHOD_IMPORT_B}{twice}");
            let reported =
                method_import_reported(&[("src/b.rs", &b)], "use crate::b::{LIMIT, Twice};");
            assert!(reported.is_empty(), "{twice}");
        }
        // 消した束縛は旧い版で解く: 旧い版の trait `Twice` の取り込みを消し、同時に `Twice` を構造体に変える
        let old_b = format!("{METHOD_IMPORT_B}pub trait Twice {{}}\n");
        let new_b = format!("{METHOD_IMPORT_B}pub struct Twice;\n");
        let old_a =
            METHOD_IMPORT_A.replace("use crate::b::LIMIT;", "use crate::b::{LIMIT, Twice};");
        let reported = import_reported(
            &METHOD_IMPORT,
            &[("src/a.rs", &old_a), ("src/b.rs", &old_b)],
            &[("src/a.rs", METHOD_IMPORT_A), ("src/b.rs", &new_b)],
            &METHOD_IMPORT_OPAQUE,
        );
        assert_eq!(reported, ["doubled"]);
    }

    /// trait を取り込み直す crate (Issue #697 の批評 B1・B4・B5)。`plain` の構造体 `Plain` を `ext` の trait `Ext`
    /// (`twice`) に替えると、`1u8.twice()` の解決が変わる。
    const TRAIT_SWAP_EXT: &str = "pub trait Ext {\n    fn twice(self) -> std::rc::Rc<u8>;\n}\n\nimpl Ext for u8 {\n    fn twice(self) -> std::rc::Rc<u8> {\n        std::rc::Rc::new(self * 2)\n    }\n}\n";
    const TRAIT_SWAP_PLAIN: &str = "pub struct Plain;\n";
    const TRAIT_SWAP_GET: &str = "pub fn get() -> impl Sized {\n    1u8.twice()\n}\n\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";

    /// Issue #697 (批評 B1): impl の中のメソッドも、囲む module のメソッドの解決の印を参照する (impl の鍵の印は
    /// どの use 宣言も変えない)。
    #[test]
    fn opaque_returns_follow_trait_imports_into_impl_methods() {
        let root = "pub mod client;\npub mod ext;\npub mod plain;\npub mod types;\n";
        let client = "use crate::plain::Plain;\n\nimpl crate::types::Client {\n    pub fn get(&self) -> impl Sized {\n        1u8.twice()\n    }\n}\n";
        let files = [
            ("src/lib.rs", root),
            ("src/client.rs", client),
            ("src/ext.rs", TRAIT_SWAP_EXT),
            ("src/plain.rs", TRAIT_SWAP_PLAIN),
            ("src/types.rs", "pub struct Client;\n"),
        ];
        let changed = client.replace("use crate::plain::Plain;", "use crate::ext::Ext;");
        let api = changes(&files, &[("src/client.rs", &changed)]);
        assert!(modified(&api, "Client.get"), "{api:?}");
    }

    /// Issue #697: lib に取り込むファイル (どの module にも置かず、取り込んだ先の module が分からない) の use 宣言の
    /// 変化は、package 全体の印でメソッドを呼ぶ宣言に届く。
    #[test]
    fn opaque_returns_follow_trait_imports_in_included_files() {
        let root = "pub mod ext;\npub mod plain;\ninclude!(\"imports.rs\");\n\npub fn get() -> impl Sized {\n    1u8.twice()\n}\n";
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/ext.rs", TRAIT_SWAP_EXT),
                ("src/plain.rs", TRAIT_SWAP_PLAIN),
                ("src/imports.rs", "use crate::plain::Plain;\n"),
            ],
            &[("src/imports.rs", "use crate::ext::Ext;\n")],
        );
        assert!(modified(&api, "get"), "{api:?}");
        // 外の crate の trait (trait の名前もメソッドの名前も crate の中の宣言に届かず、package 全体の印でだけ届く)
        let root = "include!(\"imports.rs\");\n\npub fn written() -> impl Sized {\n    let mut text = String::new();\n    let _ = text.write_str(\"x\");\n    text\n}\n";
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/imports.rs", "use std::fmt::Write;\n"),
            ],
            &[("src/imports.rs", "use std::fmt::{Debug, Write};\n")],
        );
        assert!(modified(&api, "written"), "{api:?}");
    }

    /// Issue #697: 名前の取り込みは、同じスコープの glob が持ち込む同じ名前の trait を隠す (rustc は名前の勝った
    /// 束縛からスコープの trait を集める)。trait でない構造体 `Ext` の取り込みを足す・消すと、glob の trait `Ext` が
    /// メソッドの解決から外れ・戻り、`get` の戻り値の型が変わる (`Rc<u8>` と `u8`。子の `use super::*;` も同じ)。
    /// glob が同じ名前の trait を持ち込まない名前の取り込みは、メソッドの解決に届かない。
    #[test]
    fn opaque_returns_follow_imports_that_shadow_glob_traits() {
        let api = "use crate::ext::*;\n\npub trait Fallback {\n    fn twice(&self) -> u8 {\n        0\n    }\n}\n\nimpl Fallback for u8 {}\n\npub fn get() -> impl Sized {\n    1u8.twice()\n}\n\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let shadowed = api.replace(
            "use crate::ext::*;\n",
            "use crate::ext::*;\nuse crate::shapes::Ext;\n",
        );
        let other = api.replace(
            "use crate::ext::*;\n",
            "use crate::ext::*;\nuse crate::shapes::Other;\n",
        );
        let shapes = "pub struct Ext;\npub struct Other;\n";
        let files = [
            (
                "src/lib.rs",
                "pub mod api;\npub mod ext;\npub mod shapes;\n",
            ),
            ("src/api.rs", api),
            ("src/ext.rs", TRAIT_SWAP_EXT),
            ("src/shapes.rs", shapes),
        ];
        // 足す・消す
        for (before, after) in [(api, shadowed.as_str()), (shadowed.as_str(), api)] {
            let reported = import_reported(
                &files,
                &[("src/api.rs", before)],
                &[("src/api.rs", after)],
                &["get", "unrelated"],
            );
            assert_eq!(reported, ["get"], "{after}");
        }
        // glob が同じ名前の trait を持ち込まない名前
        let reported = import_reported(
            &files,
            &[],
            &[("src/api.rs", other.as_str())],
            &["get", "unrelated"],
        );
        assert!(reported.is_empty(), "{reported:?}");
        // 子の `use super::*;` (親の取り込みが隠した glob の trait は、子のスコープの trait にも入らない)
        let child = api.replace("use crate::ext::*;", "use super::*;");
        let files = [
            (
                "src/lib.rs",
                "pub mod api;\npub mod ext;\npub mod shapes;\n",
            ),
            ("src/api.rs", "use crate::ext::*;\n\npub mod child;\n"),
            ("src/api/child.rs", child.as_str()),
            ("src/ext.rs", TRAIT_SWAP_EXT),
            ("src/shapes.rs", shapes),
        ];
        let reported = import_reported(
            &files,
            &[],
            &[(
                "src/api.rs",
                "use crate::ext::*;\nuse crate::shapes::Ext;\n\npub mod child;\n",
            )],
            &["get", "unrelated"],
        );
        assert_eq!(reported, ["get"]);
        // 外の crate の glob (`use std::fmt::*;` の trait `Write`)。glob が持ち込む名前を引けないので、同じ名前の
        // trait を持ち込み得るとする
        let api = "use std::fmt::*;\n\npub trait Fallback {\n    fn write_str(&self, _: &str) -> u8 {\n        0\n    }\n}\n\nimpl Fallback for str {}\n\npub fn written() -> impl Sized {\n    let mut text = String::new();\n    text.write_str(\"x\")\n}\n\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let shadowed = api.replace(
            "use std::fmt::*;\n",
            "use std::fmt::*;\nuse crate::shapes::Write;\n",
        );
        let files = [
            ("src/lib.rs", "pub mod api;\npub mod shapes;\n"),
            ("src/api.rs", api),
            ("src/shapes.rs", "pub struct Write;\n"),
        ];
        let reported = import_reported(
            &files,
            &[],
            &[("src/api.rs", shadowed.as_str())],
            &["written", "unrelated"],
        );
        assert_eq!(reported, ["written"]);
    }

    /// Issue #697: `macro_rules!` の本体の名前は呼び出しの位置で引くので、crate root のマクロの本体の
    /// `super::Thing` は、`p::c` で呼べば `p` の非公開の取り込みを指す。`p` の取り込みの先を `Rc` を持つ型に替えると、
    /// マクロの定義を経て、呼ぶ関数 `f` に届く (Send でなくなる)。
    #[test]
    fn opaque_returns_follow_private_imports_into_macro_bodies() {
        let files = [
            (
                "src/lib.rs",
                "macro_rules! make {\n    () => {\n        super::Thing::default()\n    };\n}\n\npub mod a;\npub mod b;\npub mod p;\n",
            ),
            (
                "src/a.rs",
                "#[derive(Default)]\npub struct Thing(pub u8);\n",
            ),
            (
                "src/b.rs",
                "#[derive(Default)]\npub struct Thing(pub std::rc::Rc<u8>);\n",
            ),
            ("src/p.rs", "use crate::a::Thing;\n\npub mod c;\n"),
            (
                "src/p/c.rs",
                "pub fn f() -> impl Sized {\n    make!()\n}\n\npub fn unrelated() -> impl Copy {\n    0u8\n}\n",
            ),
        ];
        let reported = import_reported(
            &files,
            &[],
            &[("src/p.rs", "use crate::b::Thing;\n\npub mod c;\n")],
            &["f", "unrelated"],
        );
        assert_eq!(reported, ["f"]);
    }

    /// Issue #697 (批評 B4・B5): 取り込む module の use 宣言の変化は、glob の取り込み (inline の module も
    /// ファイルの module も) と、経路の名前で届いた use 宣言を経て、取り込む側の module のメソッドの解決に届く。
    /// glob で取り込まない module の変化は届かない。
    #[test]
    fn opaque_returns_follow_trait_imports_through_globs_and_routes() {
        let prelude = "pub use crate::plain::Plain;\n";
        for (import, rewritten) in [
            ("use crate::prelude::*;", "pub use crate::ext::Ext;\n"),
            (
                "use crate::prelude::Plain;",
                "pub use crate::ext::Ext as Plain;\n",
            ),
        ] {
            let api_source = format!("{import}\n\n{TRAIT_SWAP_GET}");
            let inline = format!(
                "pub mod api;\npub mod ext;\npub mod plain;\npub mod prelude {{\n    {prelude}}}\n"
            );
            let files = [
                ("src/lib.rs", inline.as_str()),
                ("src/api.rs", &api_source),
                ("src/ext.rs", TRAIT_SWAP_EXT),
                ("src/plain.rs", TRAIT_SWAP_PLAIN),
            ];
            let rewritten_inline = inline.replace(prelude, rewritten);
            let reported = import_reported(
                &files,
                &[],
                &[("src/lib.rs", &rewritten_inline)],
                &["get", "unrelated"],
            );
            assert_eq!(reported, ["get"], "inline {import}");
            // ファイルの module
            let root = "pub mod api;\npub mod ext;\npub mod plain;\npub mod prelude;\n";
            let files = [
                ("src/lib.rs", root),
                ("src/api.rs", &api_source),
                ("src/ext.rs", TRAIT_SWAP_EXT),
                ("src/plain.rs", TRAIT_SWAP_PLAIN),
                ("src/prelude.rs", prelude),
            ];
            let reported = import_reported(
                &files,
                &[],
                &[("src/prelude.rs", rewritten)],
                &["get", "unrelated"],
            );
            assert_eq!(reported, ["get"], "file {import}");
        }
        // 外の crate の trait を足した module を glob で取り込む module (trait の名前もメソッドの名前も crate の中の
        // 宣言に届かず、取り込む module のメソッドの解決の印でだけ届く)
        let api = "use crate::prelude::*;\n\npub fn written() -> impl Sized {\n    let mut text = String::new();\n    let _ = text.write_str(\"x\");\n    text\n}\n\npub fn unrelated() -> impl Copy {\n    0u8\n}\n";
        let files = [
            ("src/lib.rs", "pub mod api;\npub mod prelude;\n"),
            ("src/api.rs", api),
            ("src/prelude.rs", "pub use std::fmt::Write;\n"),
        ];
        let reported = import_reported(
            &files,
            &[],
            &[("src/prelude.rs", "pub use std::fmt::{Debug, Write};\n")],
            &["written", "unrelated"],
        );
        assert_eq!(reported, ["written"]);
        // 匿名で再公開した trait も glob で取り込む。Display のほかに Debug が入ると fmt の解決が変わる。
        let formatter_api = "use crate::prelude::*;\n\npub fn rendered(value: u8, f: &mut std::fmt::Formatter<'_>) -> impl Sized {\n    value.fmt(f)\n}\n\npub fn unrelated() -> impl Copy { 0u8 }\n";
        let reported = import_reported(
            &files,
            &[
                ("src/api.rs", formatter_api),
                ("src/prelude.rs", "pub use std::fmt::Display as _;\n"),
            ],
            &[(
                "src/prelude.rs",
                "pub use std::fmt::{Display as _, Debug as _};\n",
            )],
            &["rendered", "unrelated"],
        );
        assert_eq!(reported, ["rendered"]);
        // glob で取り込まない module (`other`) の trait の取り込みの変化は、glob で取り込む module (`api`) のメソッドの
        // 解決に届かない (glob の use 宣言は、その glob で取り込む module の印だけを参照する。束縛を展開できない use
        // 宣言も)
        let root = "pub mod api;\npub mod other;\npub mod prelude;\n";
        for import in [
            "use crate::prelude::*;",
            "use crate::prelude::{*, Write as _};",
        ] {
            let api = api.replace("use crate::prelude::*;", import);
            let files = [
                ("src/lib.rs", root),
                ("src/api.rs", api.as_str()),
                ("src/other.rs", "use std::fmt::Write;\n"),
                ("src/prelude.rs", "pub use std::fmt::Write;\n"),
            ];
            for (path, rewritten, expected) in [
                (
                    "src/prelude.rs",
                    "pub use std::fmt::{Debug, Write};\n",
                    &["written"][..],
                ),
                ("src/other.rs", "use std::fmt::{Debug, Write};\n", &[]),
            ] {
                let reported =
                    import_reported(&files, &[], &[(path, rewritten)], &["written", "unrelated"]);
                assert_eq!(reported, expected, "{import} {path}");
            }
        }
    }

    /// Issue #697 (批評 B6): 展開を確かめられない構成 (item 位置のマクロ、std の外のマクロの呼び出し、std の名前を
    /// 当て得るマクロ、文や式に付いた属性) のある module と、module か祖先に属性マクロが付く module の use 宣言は、
    /// 束縛ごとに比べず module の全ての宣言に伝える。展開は module の束縛を名前で書かずに使い得る。glob で取り込む
    /// module の束縛の変化 (経路の名前で届いた use 宣言の変化も) も、取り込む側の module の全ての宣言に伝える。束縛
    /// ごとに比べない use 宣言の変化は、glob で取り込む module のメソッドの解決にも伝える。std のマクロの書式の文字列が
    /// 名指す名前は、識別子の参照として数える。
    #[test]
    fn opaque_returns_keep_import_markers_for_unseen_expansions() {
        let root = "pub mod a;\npub mod b;\npub mod m;\n\npub fn produce() -> impl Sized {\n    m::made()\n}\n";
        let a = "pub type Hidden = ();\npub const LEVEL: u8 = 1;\n";
        let b = "pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\npub const LEVEL: u8 = 2;\n";
        let made = "pub fn made() -> impl Copy {\n    0u8\n}\n";
        let asserted = "use crate::a::Hidden;\n\npub fn made() -> impl Copy {\n    assert!(true);\n    0u8\n}\n";
        let glob_root = format!("#[allow(unused_imports)]\nuse helpers::*;\n{root}");
        let macro_root = format!("#[macro_use]\nextern crate checks;\n{root}");
        let attributed_root = root.replace("pub mod m;", "#[other::trace]\npub mod m;");
        for (root, module, reported) in [
            // ファイルの module の item 位置のマクロ (inline の module は
            // `opaque_returns_follow_module_names_through_imports_inside_modules`)
            (root, format!("use crate::a::Hidden;\ninstall!();\n{made}"), true),
            // std の外のマクロの呼び出し
            (
                root,
                "use crate::a::Hidden;\n\npub fn made() -> impl Copy {\n    other::hidden!()\n}\n"
                    .to_owned(),
                true,
            ),
            // 文に付いた展開の見えない属性
            (
                root,
                "use crate::a::Hidden;\n\npub fn made() -> impl Copy {\n    #[other::trace]\n    let x = 0u8;\n    x\n}\n"
                    .to_owned(),
                true,
            ),
            // std のマクロは展開が束縛を名前で書かずに使わない
            (root, asserted.to_owned(), false),
            // std のマクロの名前を std の外のマクロに当て得る (同じ名前の取り込み・`macro_rules!`、crate の外への
            // glob、std の外の `#[macro_use] extern crate`)
            (
                root,
                asserted.replace(
                    "use crate::a::Hidden;\n",
                    "use crate::a::Hidden;\nuse checks::assert;\n",
                ),
                true,
            ),
            (
                root,
                format!("macro_rules! assert {{\n    ($e:expr) => {{}};\n}}\n\n{asserted}"),
                true,
            ),
            (glob_root.as_str(), asserted.to_owned(), true),
            (macro_root.as_str(), asserted.to_owned(), true),
            // 属性マクロの付いた module
            (attributed_root.as_str(), asserted.to_owned(), true),
            // 書式の文字列が名指す名前
            (
                root,
                "use crate::a::LEVEL;\n\npub fn made() -> impl Sized {\n    format!(\"{LEVEL}\")\n}\n"
                    .to_owned(),
                true,
            ),
        ] {
            let files = [
                ("src/lib.rs", root),
                ("src/a.rs", a),
                ("src/b.rs", b),
                ("src/m.rs", module.as_str()),
            ];
            let changed = module.replace("use crate::a::", "use crate::b::");
            let api = changes(&files, &[("src/m.rs", &changed)]);
            assert_eq!(
                modified(&api, "produce"),
                reported,
                "{root}{module}: {api:?}"
            );
        }
        // glob で取り込む module (`a`) の束縛の変化 (足した束縛と、可視性の変わった束縛) は、展開を確かめられない
        // 取り込む側の module (`m`) の全ての宣言に伝える
        let b = "pub const LEVEL: u8 = 2;\npub const OTHER: u8 = 3;\n";
        for (before, after) in [
            (
                "pub use crate::b::LEVEL;\n",
                "pub use crate::b::{LEVEL, OTHER};\n",
            ),
            ("use crate::b::LEVEL;\n", "pub use crate::b::LEVEL;\n"),
            (
                "pub use crate::b::LEVEL;\n",
                "pub use crate::b::{LEVEL, OTHER as EXTRA};\n",
            ),
        ] {
            for (module, reported) in [
                (format!("use crate::a::*;\ninstall!();\n{made}"), true),
                (format!("use crate::a::*;\n{made}"), false),
            ] {
                let files = [
                    ("src/lib.rs", root),
                    ("src/a.rs", before),
                    ("src/b.rs", b),
                    ("src/m.rs", module.as_str()),
                ];
                let api = changes(&files, &[("src/a.rs", after)]);
                assert_eq!(
                    modified(&api, "produce"),
                    reported,
                    "{before}{module}: {api:?}"
                );
            }
        }
        // glob で取り込む module (`a`) の use 宣言に経路の名前で届いた変化 (`b` の型別名 `Hidden` の変更) も、展開を
        // 確かめられない取り込む側の module (`m`) の全ての宣言に伝える
        let module = format!("use crate::a::*;\ninstall!();\n{made}");
        let api = changes(
            &[
                ("src/lib.rs", root),
                ("src/a.rs", "pub use crate::b::Hidden;\n"),
                ("src/b.rs", "pub type Hidden = ();\n"),
                ("src/m.rs", &module),
            ],
            &[(
                "src/b.rs",
                "pub type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;\n",
            )],
        );
        assert!(modified(&api, "produce"), "{api:?}");
        // 展開を確かめられない module (crate root) の use 宣言の変化 (束縛ごとに比べない) も、glob で取り込む module
        // (経路の名前の無い `use super::*;` の `m`) のメソッドの解決に伝える
        let b = "pub const LEVEL: u8 = 2;\npub trait Ext {\n    fn twice(self) -> u8;\n}\n";
        let root = "install!();\npub use crate::b::LEVEL;\npub mod b;\npub mod m;\n";
        let module = "use super::*;\n\npub fn made() -> impl Copy {\n    0u8.twice()\n}\n";
        for imports in ["{Ext, LEVEL}", "{Ext as Twice, LEVEL}"] {
            let api = changes(
                &[("src/lib.rs", root), ("src/b.rs", b), ("src/m.rs", module)],
                &[(
                    "src/lib.rs",
                    &root.replace("LEVEL;", &format!("{imports};")),
                )],
            );
            assert!(modified(&api, "made"), "{imports}: {api:?}");
        }
    }

    /// Issue #697 (批評 B7): 展開の見えない属性の名前 (derive の並びも) は、付いた項目と impl の中の項目の参照に
    /// 入れる。別の module の取り込みの変化が経路の名前で届いても、属性の名前で付いた項目に届く。
    #[test]
    fn opaque_returns_follow_attribute_names_through_imports() {
        let root = "pub mod attrs;\npub mod model;\npub mod other_attrs;\npub mod reexports;\n";
        for (model, name) in [
            (
                "use crate::reexports::tracing;\n\n#[tracing::instrument]\npub fn get() -> impl Sized {\n    0u8\n}\n",
                "get",
            ),
            (
                "use crate::reexports::tracing;\n\n#[derive(tracing::Builder)]\npub struct Event;\n\npub fn get() -> impl Sized {\n    Event\n}\n",
                "get",
            ),
            (
                "use crate::reexports::tracing;\n\npub struct Event;\n\n#[tracing::instrument]\nimpl Event {\n    pub fn get(&self) -> impl Sized {\n        0u8\n    }\n}\n",
                "Event.get",
            ),
        ] {
            let files = [
                ("src/lib.rs", root),
                (
                    "src/attrs.rs",
                    "pub use instrumenting::{Builder, instrument};\n",
                ),
                (
                    "src/other_attrs.rs",
                    "pub use counting::{Builder, instrument};\n",
                ),
                ("src/model.rs", model),
                ("src/reexports.rs", "pub use crate::attrs as tracing;\n"),
            ];
            let api = changes(
                &files,
                &[(
                    "src/reexports.rs",
                    "pub use crate::other_attrs as tracing;\n",
                )],
            );
            assert!(modified(&api, name), "{model}: {api:?}");
        }
        // 展開の見えない属性の付いた項目と、展開の見えない属性を中に持つ宣言は、置いた module のメソッドの解決の印も
        // 参照する (展開がスコープの trait でメソッドを解決し得る)
        let traits = "pub trait Plain {}\npub trait Fancy {}\n";
        for model in [
            "use crate::reexports::Plain;\n\n#[instrumenting::instrument]\npub fn get() -> impl Sized {\n    0u8\n}\n",
            "use crate::reexports::Plain;\n\npub fn get() -> impl Sized {\n    #[instrumenting::instrument]\n    let x = 0u8;\n    x\n}\n",
        ] {
            let api = changes(
                &[
                    (
                        "src/lib.rs",
                        "pub mod model;\npub mod reexports;\npub mod traits;\n",
                    ),
                    ("src/model.rs", model),
                    ("src/reexports.rs", "pub use crate::traits::Plain;\n"),
                    ("src/traits.rs", traits),
                ],
                &[(
                    "src/reexports.rs",
                    "pub use crate::traits::Fancy as Plain;\n",
                )],
            );
            assert!(modified(&api, "get"), "{model}: {api:?}");
        }
        // 同じ module の取り込みの変化は、展開の見えない derive がある module なので module の全ての宣言に伝える
        let model = "use derive_builder::Builder;\n\n#[derive(Builder)]\npub struct Event;\n\npub fn get() -> impl Sized {\n    Event\n}\n";
        let changed = model.replace(
            "use derive_builder::Builder;",
            "use other_builder::Builder;",
        );
        let api = changes(
            &[("src/lib.rs", "pub mod model;\n"), ("src/model.rs", model)],
            &[("src/model.rs", &changed)],
        );
        assert!(modified(&api, "get"), "{api:?}");
    }

    /// Issue #863: 宣言の指紋は、字面を比べるトークンの並び ([`push_tokens`]) の識別子の `r#` を外したものと、同じ違いを
    /// 見る。
    #[test]
    fn token_hashes_follow_the_token_sequence() {
        let rows: String = (0..2_000)
            .map(|row| format!("    ({row}, 0x{row:X}),\n"))
            .collect();
        let source = format!(
            "/// 宣言の doc は比べない\n#[derive(Clone)]\npub struct r#Row<'a, T: ?Sized> {{\n    /* 比べない */ pub r#type: &'a T,\n    cafe\u{301}: [u8; 4],\n}}\n\nfn build(r#type: &str) -> Row<'_, str> {{\n    let _raw = r#\"a \"b\" c\"#;\n    let _text = \"a  b\\n\";\n    Row {{ r#type, cafe\u{301}: *b\"abcd\" }}\n}}\n\nmacros! {{\n    /// 渡る doc\n    // 渡らない\n    pub struct Made {{ /** 中の doc */ r#type: u8 }}\n}}\n\npub static ROWS: &[(u32, u32)] = &[\n{rows}];\n"
        );
        let tree = parser::parse_source(source.as_bytes(), crate::language::LangId::Rust).unwrap();
        assert!(!tree.root_node().has_error());
        let expected = |node: tree_sitter::Node<'_>| {
            let mut tokens = Vec::new();
            push_tokens(node, source.as_bytes(), &mut tokens);
            let mut hash = blake3::Hasher::new();
            for token in tokens {
                let token = match token.split_once(':') {
                    Some((
                        kind @ ("identifier" | "type_identifier" | "field_identifier"),
                        name,
                    )) => {
                        let name = crate::language::normalize_identifier(
                            crate::language::LangId::Rust,
                            name,
                        );
                        format!("{kind}:{name}")
                    }
                    _ => token,
                };
                hash.update(&(token.len() as u64).to_le_bytes());
                hash.update(token.as_bytes());
            }
            hash.finalize()
        };
        let mut nodes = 0;
        let _: ControlFlow<()> = walk_preorder(tree.root_node(), Children::Named, |node, _| {
            let mut tokens = TokenHasher::default();
            tokens.node(node, source.as_bytes());
            assert_eq!(tokens.finish(), expected(node), "{}", node.kind());
            nodes += 1;
            // 表の行は同じ形なので、全体の指紋だけで確かめる
            ControlFlow::Continue(if node.kind() == "static_item" {
                Walk::Skip
            } else {
                Walk::Descend
            })
        });
        assert!(nodes > 60, "{nodes}");
    }

    /// Issue #697 (批評 B2・B3): メソッドの解決の印は、スコープの trait で解決が変わり得る出現 (メソッドの呼び出し、
    /// 型の後ろの名前、module と確かめられない修飾パスの後ろの名前) を持つ宣言だけが参照する。型が本体に依存しない
    /// 関数は出現のある分 (宣言の分か本体の分) に入れ、公開の不透明な戻り値の関数は自身の参照にも入れる。
    #[test]
    fn method_markers_follow_their_occurrences() {
        let source = "pub struct Wide;\n\nimpl Wide {\n    pub fn header(&self) -> [u8; Self::N] {\n        [0; 2]\n    }\n\n    pub fn body(&self) -> u8 {\n        1u8.twice()\n    }\n}\n\npub fn plain(v: &[u8]) -> usize {\n    v[0] as usize\n}\n\npub fn opaque(v: &[u8]) -> impl Sized + '_ {\n    v.iter()\n}\n\npub fn qualified() -> u8 {\n    Wide::make()\n}\n\npub fn module() -> u8 {\n    crate::make()\n}\n\npub fn global() -> u8 {\n    ::helpers::Wide::make()\n}\n\npub fn global_function() -> u8 {\n    ::helpers::make()\n}\n";
        let strip = ts_strip_internal::StripInternal::disabled();
        let placement = FilePlacement {
            modules: Some(vec![Vec::new()]),
            tests: None,
            index: None,
        };
        let mut snapshot = Snapshot::default();
        snapshot
            .add("src/lib.rs", source.as_bytes(), &strip, &placement)
            .unwrap();
        resolve_qualified(&mut snapshot, &mut Snapshot::default(), None, None, None);
        let marked = |references: &BTreeSet<String>| {
            references
                .iter()
                .any(|name| name.starts_with(METHODS_SCOPE))
        };
        let declaration = |name: &str| {
            snapshot
                .declarations
                .values()
                .flatten()
                .find(|declaration| declaration.name == name)
                .unwrap()
        };
        let header = declaration("header");
        assert!(header.stable.is_some() && marked(&header.references));
        let body = declaration("body");
        assert!(body.stable.is_some() && !marked(&body.references));
        assert!(marked(&body.body_references));
        let plain = declaration("plain");
        assert!(!marked(&plain.references) && !marked(&plain.body_references));
        let opaque = declaration("opaque");
        assert!(marked(&opaque.public.as_ref().unwrap().references));
        // 前の部分を版の crate で解けない修飾パス (`Wide::make`) は module と確かめられないので印を参照し、
        // `crate::make` は module の項目なので参照しない
        let qualified = declaration("qualified");
        assert!(marked(&qualified.references) || marked(&qualified.body_references));
        let module = declaration("module");
        assert!(!marked(&module.references) && !marked(&module.body_references));
        // 先頭の `::` の後ろは crate の名前で、その後ろは型かもしれないので印を参照する
        let global = declaration("global");
        assert!(marked(&global.references) || marked(&global.body_references));
        let global_function = declaration("global_function");
        assert!(!marked(&global_function.references) && !marked(&global_function.body_references));
    }

    /// Issue #697: 書式の文字列が暗黙に取り込む名前は、名前の引数と幅・精度の引数 (`width$`・`.prec$`)。`{{` の中と
    /// 位置の引数と `_` は名前にしない。
    #[test]
    fn format_captures_follow_named_arguments() {
        let captured = format_captures("{a} {{b}} {{{z}}} {c:>w$} {:.p$} {0} {_}");
        assert_eq!(
            captured,
            BTreeSet::from(["a", "c", "p", "w", "z"].map(str::to_owned))
        );
    }

    /// 束縛の範囲を確かめる crate (Issue #697)。`a` と子の `a::inner` は `a` の非公開の束縛 `LIMIT` を名指せる
    /// (`inner` は `super::LIMIT` で)。`c` は自分の束縛 `LIMIT` を持つ。`d` は別の定数 `LIMIT` を持つ。
    const SCOPED_IMPORT_ROOT: &str = "pub mod a;\npub mod b;\npub mod c;\npub mod d;\n";
    const SCOPED_IMPORT_A: &str = "use crate::b::LIMIT;\n\npub mod inner;\n\npub fn keep(x: u8) -> bool {\n    x < LIMIT\n}\n";
    const SCOPED_IMPORT_INNER: &str = "pub fn bounded(v: &[u8]) -> impl Iterator<Item = u8> + '_ {\n    v.iter().copied().filter(|&x| x < super::LIMIT)\n}\n";
    const SCOPED_IMPORT_C: &str = "use crate::b::LIMIT;\n\npub fn limited(v: &[u8]) -> impl Iterator<Item = u8> + '_ {\n    v.iter().copied().filter(|&x| x < LIMIT)\n}\n";
    const SCOPED_IMPORT: [(&str, &str); 6] = [
        ("src/lib.rs", SCOPED_IMPORT_ROOT),
        ("src/a.rs", SCOPED_IMPORT_A),
        ("src/a/inner.rs", SCOPED_IMPORT_INNER),
        ("src/b.rs", IMPORT_B),
        ("src/c.rs", SCOPED_IMPORT_C),
        ("src/d.rs", "pub const LIMIT: u8 = 3;\n"),
    ];

    /// Issue #697: 変わった use の束縛名は、束縛を名指せる module の範囲の宣言にだけ届く。可視性の修飾の無い束縛は
    /// 置いた module と子孫 (`a::inner::bounded`) に、`pub(super)` の束縛は親の module と子孫 (`a::wide`) に届き、
    /// ほかの module の同じ名前の束縛を参照する宣言 (`c::limited`・`c::capped`) には届かない。経路に同じ名前を持つ
    /// use 宣言に届いて束縛名を伝え直しても、範囲を保つ。`pub(crate)` の束縛と、置いた module の展開を確かめ切れない
    /// use 宣言と、展開の見えない属性の付いた use 宣言の変化 (経路の名前で届いた変化も) は crate 全体に届く。同じ名前の
    /// crate 全体の変化が同時にあれば範囲を広げ、置いた module の決まらない宣言には範囲の限られた変化も届き得るとする。
    #[test]
    fn opaque_returns_keep_private_import_changes_in_their_modules() {
        let names = ["bounded", "limited", "wide", "capped"];
        // 経路の変わった非公開の束縛 (新しい経路も `LIMIT` を通り、use 宣言自身に届く) と、別名に変えた束縛
        for to in ["use crate::d::LIMIT;", "use crate::b::OTHER as LIMIT;"] {
            let edited = SCOPED_IMPORT_A.replace("use crate::b::LIMIT;", to);
            let reported = import_reported(&SCOPED_IMPORT, &[], &[("src/a.rs", &edited)], &names);
            assert_eq!(reported, ["bounded"], "{to}");
        }
        // `pub(super)` の束縛は、親の module と子孫からだけ名指せる
        let a = format!(
            "{SCOPED_IMPORT_A}\npub fn wide(v: &[u8]) -> impl Iterator<Item = u8> + '_ {{\n    v.iter().copied().filter(|&x| x < inner::CAP)\n}}\n"
        );
        let inner = format!("pub(super) use crate::b::LIMIT as CAP;\n\n{SCOPED_IMPORT_INNER}");
        let c = format!(
            "use crate::b::OTHER as CAP;\n{SCOPED_IMPORT_C}\npub fn capped(v: &[u8]) -> impl Iterator<Item = u8> + '_ {{\n    v.iter().copied().filter(|&x| x < CAP)\n}}\n"
        );
        let edited = inner.replace("crate::b::LIMIT as CAP", "crate::d::LIMIT as CAP");
        let reported = import_reported(
            &SCOPED_IMPORT,
            &[
                ("src/a.rs", &a),
                ("src/a/inner.rs", &inner),
                ("src/c.rs", &c),
            ],
            &[("src/a/inner.rs", &edited)],
            &names,
        );
        assert_eq!(reported, ["wide"]);
        // 対照: crate 全体から名指せる束縛、置いた module に確かめられない展開 (item 位置のマクロ) がある use 宣言、
        // 展開の見えない属性の付いた use 宣言は、範囲に絞らない
        for (from, to) in [
            (
                "pub(crate) use crate::b::LIMIT;",
                "pub(crate) use crate::d::LIMIT;",
            ),
            (
                "use crate::b::LIMIT;\ninstall!();",
                "use crate::d::LIMIT;\ninstall!();",
            ),
            (
                "#[visible::trace]\nuse crate::b::LIMIT;",
                "#[visible::trace]\nuse crate::d::LIMIT;",
            ),
        ] {
            let a = SCOPED_IMPORT_A.replace("use crate::b::LIMIT;", from);
            let edited = SCOPED_IMPORT_A.replace("use crate::b::LIMIT;", to);
            let reported = import_reported(
                &SCOPED_IMPORT,
                &[("src/a.rs", &a)],
                &[("src/a.rs", &edited)],
                &names,
            );
            assert_eq!(reported, ["bounded", "limited"], "{to}");
        }
        // 経路の名前 (`b` の定数 `OTHER` の型の変更) で届いた、展開の見えない属性の付いた use 宣言と、置いた module に
        // 確かめられない展開がある use 宣言の束縛名も、範囲に絞らない
        let b = IMPORT_B.replace("pub const OTHER: u8", "pub const OTHER: u16");
        for import in [
            "#[visible::trace]\nuse crate::b::OTHER as LIMIT;",
            "use crate::b::OTHER as LIMIT;\ninstall!();",
        ] {
            let a = SCOPED_IMPORT_A.replace("use crate::b::LIMIT;", import);
            let reported = import_reported(
                &SCOPED_IMPORT,
                &[("src/a.rs", &a)],
                &[("src/b.rs", &b)],
                &names,
            );
            assert_eq!(reported, ["bounded", "limited"], "{import}");
        }
        // 同じ名前の crate 全体の変化 (`b` の定数 `LIMIT` の型) が同時にあれば、範囲を広げて全ての宣言に伝える
        let b = IMPORT_B.replace("pub const LIMIT: u8", "pub const LIMIT: u16");
        let edited = SCOPED_IMPORT_A.replace("use crate::b::LIMIT;", "use crate::d::LIMIT;");
        let reported = import_reported(
            &SCOPED_IMPORT,
            &[],
            &[("src/a.rs", &edited), ("src/b.rs", &b)],
            &names,
        );
        assert_eq!(reported, ["bounded", "limited"]);
        // 置いた module が 1 つに決まらない宣言 (`#[path]` で 2 度使う `c.rs`) には、範囲の限られた変化も届き得るとする
        let root = SCOPED_IMPORT_ROOT.replace(
            "pub mod c;\n",
            "pub mod c;\n#[path = \"c.rs\"]\npub mod again;\n",
        );
        let reported = import_reported(
            &SCOPED_IMPORT,
            &[("src/lib.rs", &root)],
            &[("src/a.rs", &edited)],
            &names,
        );
        assert_eq!(reported, ["bounded", "limited"]);
    }

    /// Issue #697: 外の crate から始まる経路 (`std::fmt::Write`・`::std::fmt::Write`) の束縛は、経路の先頭の名前の
    /// ほかの名前の変化 (crate の関数 `fmt` の変更) では変わらないので、届かない (メソッドの解決の印も伝えない)。
    /// 先頭の名前が crate の中の module の束縛に解ける経路 (`use crate::tools;` の後の `tools::Write`) は、経路の
    /// 後ろの名前の変化 (`tools` の再公開の変更) で変わり得る。
    #[test]
    fn opaque_returns_route_external_imports_through_their_crate_names() {
        let root = "pub mod m;\npub mod tools;\nstruct Write { n: u8 }\n\npub fn fmt() -> u8 {\n    1\n}\n";
        let tools = "pub use std::fmt::Write;\n";
        let m = |imports: &str| {
            format!(
                "{imports}\n\npub fn written() -> impl Sized {{\n    let mut text = String::new();\n    let _ = text.write_str(\"x\");\n    text\n}}\n"
            )
        };
        let changed = root.replace("-> u8", "-> u16");
        for imports in [
            "use std::fmt::Write;",
            "use ::std::fmt::Write;",
            "use std::fmt::Write as _;",
            "use ::std::fmt::{Debug, Write as _};",
        ] {
            let m = m(imports);
            let files = [
                ("src/lib.rs", root),
                ("src/tools.rs", tools),
                ("src/m.rs", m.as_str()),
            ];
            for changed in [&changed, &root.replace("n: u8", "n: u8, m: u8")] {
                let reported =
                    import_reported(&files, &[], &[("src/lib.rs", changed)], &["written"]);
                assert!(reported.is_empty(), "{imports}: {changed}");
            }
        }
        // 別のスコープでも同じソースを取り込める場合、そこにある std の束縛は確定しない。
        let unknown = format!("{root}mod generated {{ include!(env!(\"RUST_SOURCE_PATH\")); }}\n");
        let anonymous = m("use std::fmt::Write as _;");
        let files = [
            ("src/lib.rs", unknown.as_str()),
            ("src/tools.rs", tools),
            ("src/m.rs", anonymous.as_str()),
        ];
        let edited = unknown.replace("-> u8", "-> u16");
        assert_eq!(
            import_reported(&files, &[], &[("src/lib.rs", &edited)], &["written"]),
            ["written"],
        );
        // 対照: 先頭の名前が crate の中の module に解ける経路 (extern prelude に入り得る名前 (build の依存) と同じでも、
        // 置いたスコープの束縛で決める)
        let manifest = format!("{CARGO}[build-dependencies]\ntools = \"1\"\n");
        for imports in [
            "use crate::tools;\nuse tools::Write;",
            "use crate::tools as std;\nuse std::Write as _;",
        ] {
            let m = m(imports);
            let files = [
                ("Cargo.toml", manifest.as_str()),
                ("src/lib.rs", root),
                ("src/tools.rs", tools),
                ("src/m.rs", m.as_str()),
            ];
            let reported = import_reported(
                &files,
                &[],
                &[("src/tools.rs", "pub use std::io::Write;\n")],
                &["written"],
            );
            assert_eq!(reported, ["written"], "{imports}");
        }
    }

    /// Issue #697: 経路を先頭の名前だけにするのは、edition が 2018 以降の版で、先頭の名前が外の crate だけに解け、
    /// extern prelude に入り得る crate の名前でもあるときだけ。2015 の use の経路は crate root から読み (依存と同じ
    /// 名前の crate root の module も指す)、`extern crate self as demo;` の `demo` は crate 自身を指すので、経路の
    /// 全ての名前で届ける。
    #[test]
    fn opaque_returns_keep_import_routes_into_the_crate() {
        let shapes = "pub fn make() -> u8 {\n    0\n}\n";
        let changed = shapes.replace("-> u8", "-> u16");
        let lists = |imports: &str| {
            format!("{imports}\n\npub fn items() -> impl Copy {{\n    build()\n}}\n")
        };
        // 2015: `shapes` は依存の名前でもあるが、crate root の module を指す
        let manifest = "[package]\nname = \"opaque_demo\"\nversion = \"0.1.0\"\nedition = \"2015\"\n[dependencies]\nshapes = \"1\"\n";
        let old = lists("use shapes::make as build;");
        let files = [
            ("Cargo.toml", manifest),
            ("src/lib.rs", "pub mod shapes;\npub mod lists;\n"),
            ("src/shapes.rs", shapes),
            ("src/lists.rs", old.as_str()),
        ];
        let reported = import_reported(&files, &[], &[("src/shapes.rs", &changed)], &["items"]);
        assert_eq!(reported, ["items"]);
        // 2018 以降: `extern crate self as demo;` の `demo` は crate 自身
        for imports in [
            "use demo::shapes::make as build;",
            "use ::demo::shapes::make as build;",
        ] {
            let old = lists(imports);
            let files = [
                (
                    "src/lib.rs",
                    "extern crate self as demo;\n\npub mod shapes;\npub mod lists;\n",
                ),
                ("src/shapes.rs", shapes),
                ("src/lists.rs", old.as_str()),
            ];
            let reported = import_reported(&files, &[], &[("src/shapes.rs", &changed)], &["items"]);
            assert_eq!(reported, ["items"], "{imports}");
        }
    }
}
