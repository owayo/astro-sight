# 設計判断の記録

[開発ガイド](../development.ja.md)

| 番号 | 題名 | 状態 |
|---|---|---|
| [0001](0001-python-module-resolution.md) | Python のモジュール名は、候補のファイルが 1 つだけのときに解決する | 採用 |
| [0002](0002-impact-visibility.md) | 影響先を探す範囲は、公開 API かどうかではなく、別のファイルから見えるかで決める | 採用 |
| [0003](0003-callable-contract.md) | 関数の見出しの変更は、文字列ではなく、呼び出し方と戻り値の契約で比べる | 採用 |
| [0004](0004-removed-internal-declarations.md) | 公開 API でない宣言の削除は、残った利用だけを影響として出す | 採用 |
| [0005](0005-optional-parameters-by-uses.md) | 末尾に省略できる引数を足した変更は、宣言と使い方の両方で互換を決める | 採用 |
| [0006](0006-stale-imports-by-both-versions.md) | 移動と改名の直し忘れは、変更前と変更後の両方で名前を解いて見つける | 採用 |
| [0007](0007-same-name-members-by-written-types.md) | 同じ名前のメソッドは、書いた型と、名前でたどった継承だけで見分ける | 採用 |
| [0008](0008-type-headers-and-members.md) | 型の変更は、見出しは部品で比べ、メンバーは残った利用だけで決める | 採用 |
| [0009](0009-required-method-implementations.md) | 必須メソッドの変更は実装の宣言までたどる | 採用 |
