# 設定

`astro-sight init` は TOML 形式の設定ファイルを生成する。既定の保存先は `~/.config/astro-sight/config.toml` で、`--path` で変えられる。同じパスにファイルがあると確認なしで上書きするので、既存の設定を残したい場合は先に退避する。

```toml
# デバッグログをファイルに出力する (デフォルト: false)
debug = false

# ログディレクトリのパス (デフォルト: ~/.config/astro-sight/logs)
# log_path = "~/.config/astro-sight/logs"

# 既定の出力フォーマット: "json" | "toon" | "auto" (デフォルト: json)
format = "json"

# 生成ファイルをディレクトリ走査から除外する (デフォルト: true)
skip_generated = true
```

トップレベルのキーを省略すると、そのキーの既定値を使う。未知のキーがあると、astro-sight はキー名を含むエラーを返して終了する。たとえば `format` を `formt` と書き間違えると、エラーに `formt` と表示する。

`log_path` を省略した場合は、読み込んだ config ファイルと同じディレクトリの `logs/` を使う。`--config /path/to/config.toml` でカスタム config を使う場合も同じ。`log_path` を明示した場合は、その値が既定のパスと同じでも明示指定として尊重する。

## Swift のプロトコル要件

`dead-code` と `review` は、外部プロトコルの要件を満たすメソッドを `dead_symbols`、`test_only_symbols`、hook の `test_only` から除く。組み込みの表には 5 つのプロトコルの 59 件の要件がある。

| プロトコル | 件数 | メソッドの例 |
| --- | ---: | --- |
| `NSWindowDelegate` | 30 | `windowShouldClose(_:)`、`windowWillClose(_:)`、`windowDidResize(_:)` |
| `NSApplicationDelegate` | 22 | `applicationDidFinishLaunching(_:)`、`applicationShouldTerminateAfterLastWindowClosed(_:)` |
| `NSMenuDelegate` | 4 | `menuWillOpen(_:)`、`menuDidClose(_:)`、`menuNeedsUpdate(_:)`、`numberOfItems(in:)` |
| `Hashable` | 1 | `hash(into:)` |
| `NSViewRepresentable` | 2 | `makeNSView(context:)`、`updateNSView(_:context:)` |

たとえば `windowShouldClose(_ sender: NSWindow) -> Bool` を除くには、宣言した型が `NSWindowDelegate` に準拠している必要がある。型自体や要件に含まれないメソッドは候補に残る。API 差分と `refs` の出力は変わらない。

表にない要件は `[[swift_protocol_methods]]` で追加できる。プロトコル名はモジュール名を付けて書く。メソッド名、引数ラベルと型、戻り値の型、インスタンスメソッドかどうかを照合する。複数の import や同名の型宣言で短い型名の意味が曖昧になる場合は、型名にもモジュール名を付ける。

```toml
[[swift_protocol_methods]]
protocol = "Acme.RefreshDelegate"
method = "refresh"
labels = ["_"]
parameter_types = ["Swift.String"]
return_type = "Swift.Void"
static = false
```

## キャッシュ

単一ファイル `ast` / `symbols` の compact 出力を BLAKE3 ベースで保存するキャッシュ。ファイル内容または astro-sight のバージョンが変わるとハッシュが変わり、キャッシュは自動的に無効になる。キーにバージョンを含めるのは、内容が同じでも解析ロジックや出力スキーマの変更で結果が変わる場合に、古い結果を返さないため。

- **対象コマンド**: `ast`, `symbols`（単一ファイルモードのみ）
- **キャッシュキー**: `BLAKE3(astro-sight バージョン + canonical path + BLAKE3(ファイル内容))` + コマンド固有サフィックス（オプション組み合わせ別）
- **path/lang の分離**: `ast` / `symbols` の応答には `path` と `lang` が含まれるため、同じ内容でも別ファイル・別拡張子なら別キャッシュとして扱う
- **保存先**: `~/.cache/astro-sight/v<バージョン>/`
- **ディレクトリシャード**: ハッシュの先頭 2 文字でサブディレクトリを分割（例: `v26.9.100/ab/cdef1234....symbols.json`）
- **世代 GC**: キャッシュキーにバージョンが混ざるため、リリースのたびに全エントリが失効する。失効しただけではエントリは消えないため、放っておくと更新のたびに到達できないデータが積み上がる（実測: 開発機で 176MB、そのほぼ全量が到達不能）。そこで世代ごとにディレクトリを分け、新しい世代の初回起動で旧世代を削除する。削除するのは、旧バージョンの世代ディレクトリ（`v26.8.111`）と、世代で分けていないフラットな 2 桁 hex シャード（`00`〜`ff`）だけ。**それ以外の名前は消さない**（利用者の `~/.cache` 配下なので、astro-sight が作ったと確証が持てないものは残す）。削除の失敗は無視する（掃除に失敗しても解析は続けられるべきなので）
- **`--pretty` 時はキャッシュをスキップ**（compact 出力のみキャッシュ）
- **`--no-cache`** で無効化可能
