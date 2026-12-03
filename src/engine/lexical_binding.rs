//! impact 専用の束縛証拠。出現検索と参照件数には適用しない。

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LexicalBinding {
    #[default]
    Unknown,
    FunctionLocal,
    /// Rust の値束縛または定数等のパターン。関数・メソッドだけを除外できる。
    RustValueBinding,
    /// 字句スコープで確かめた束縛。囲む属性の書き換えを impact 側で確認する。
    RustScopedValue,
    /// クロージャ引数のプリミティブ型名の解決を impact 側で確認する。
    RustCapturedClosure,
    /// 同名のデータ引数をそのまま再束縛した let。型の由来は impact 側で確かめる。
    RustReboundParameter,
    /// 標準マクロの再束縛検査が必要な値束縛候補。
    RustMacroValueBinding,
    /// 字句スコープでだけ確かめた、標準マクロの再束縛検査が必要な値束縛候補 (Issue #700)。impact 側は、
    /// 標準マクロを普通の式に書き換えた写しで束縛を確かめ直したときだけ値束縛とする (写しは囲む属性の
    /// 書き換えも確かめる)。
    RustScopedMacroValue,
}
