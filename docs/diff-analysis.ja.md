# diff の解析

`review.rename_candidates` は改名の対応候補を示す補助情報で、`review --hook` も同じキーに出力する。変更ファイルの旧新から、言語・kind が同じで名前が異なり、宣言名とコメント以外の AST 構造・トークンが等しい公開宣言を候補にする。staged は index のスナップショットを読む。各候補には `old`・`new` のファイル・名前・kind・0 始まりの行とバイト列、`status: "candidate"`、`evidence: ["name_independent_ast_equal"]` がある。競合する組もすべて候補に残し、`ambiguous`・`new_candidates_for_old`・`old_candidates_for_new` で多対一や候補競合を区別する。名前の行を差分で新しい位置に写し、バイト列、ファイル、kind、正規化した名前、名前以外の構造が一致する宣言を一対一に候補から除く。名前より前に行を追加・削除しても対応を取れる。名前の行自体を書き換えた場合や、同じ構造の宣言の前後関係が変わって別の改名も考えられる場合は、候補に残る。別ファイルに同じ名前が残っても候補を消さない。本体が異なる削除と追加、別 kind、正規化した名前が同じ組（単純なファイル移動を含む）は改名の辺にしない。対応できない宣言の形は `rename_candidate_diagnostics` に申告する。

旧名の公開経路は別の `old_api_presence` で示す。同じファイルの一意な新宣言を指す、無条件の root Rust `pub use new as old`・`pub use self::new as old` は `direct_reexport_present` と位置を出す。非公開・条件付き・別経路の再公開、その他の alias、証拠不足は `unverified` とし、旧名が無いと断定しない。直接の再公開があっても `compatibility` は `unverified` のまま。候補と診断は、既存の API 分類・impact の `change_type`・hook の `blocking_categories`・終了コードを変えない。

候補の解析上限はソースの片側ごとに 2 MiB、旧新合計 64 MiB、片側ごとに AST 100,000 訪問（fingerprint の再訪を含む）、候補 1,000 組とする。読取・構文解析の失敗、未対応の宣言や上限は `rename_candidate_diagnostics` に出し、出力上限による省略には正確な `omitted` 件数を添える。候補数は解析できた在庫内の値で、ソースの診断があれば在庫は不完全である。順序と上限内に残す部分集合は決定的で、通常 JSON・TOON・hook JSON のすべてで補助情報を保持する。

`review` の API 変更と `context` / `impact` の affected symbol に、旧新 AST の構文を比較した `change_evidence` を追加する。分類・blocking・終了コードは変えない。Python の `-> bool` だけの追加なら `{"analysis":"known","changed_parts":["return_annotation"],"annotation_only":true,"call_shape_unchanged":true}` となる。本体や decorator も変われば `annotation_only` は false になる。

unknown または変更箇所が空の known な証拠は通常 JSON と既存の hook 通知に残し、単独では hook 通知を発生させない。

`changed_parts` は次の固定語彙を列挙順で返し、複数を同時に持てる。

| 項目 | 比較する構文 |
| --- | --- |
| `return_annotation` | 戻り値の明示的な型注釈と区切り |
| `param_annotation` | 引数の型注釈と区切り |
| `params` | 注釈・既定値を除く引数の名前、順序、パターン、省略/rest の印、区切り |
| `default_value` | 引数の既定値の式と `=` |
| `visibility` | 宣言の明示的な可視性と export |
| `referenced_type` | 変数・定数の明示的な型注釈、または TypeScript の review で変更を確認した同一ファイルの型依存 |
| `initializer` | 変数・定数の初期化式 |
| `body` | 関数本体。内側のコードも含む |
| `decorator` | Python の decorator と Rust の宣言属性 |
| `other_declaration` | 修飾子・束縛種別など、それ以外の宣言トークンすべて |

TypeScript の review では、変更した型を引数や戻り値の注釈が参照していると、`referenced_type` に `param_annotation` または `return_annotation` を添える。`Promise<Alias | undefined>` にだけ使う非公開のオブジェクト型別名から省略可能なプロパティを削除した場合、差分が宣言ファイルだけに収まり、関数が従来どおり残ったキーだけを持つリテラルまたは `undefined` を `Promise.resolve` に渡し、すべての呼び出しが直接 await して残ったスカラー型のキーにアクセスすると証明できれば、`modified_closed_in_diff` として報告する。hook には `api.mod_closed` として現れ、呼び出し元は `impact_info` に入る。消したキーの読み取り、`keyof` による型の観測、戻り値全体の受け渡しは blocking に残す。import で関数名に別名を付けた場合や、参照をすべて走査できない場合も同様。

空白・コメントは比較せず、リテラルの内容は保つ。`annotation_only` が true になるのは、空でない変更が上記の型注釈 3 種類だけの場合。`call_shape_unchanged` は、型注釈・本体を除くソース上の引数構文（既定値の式も含む）の比較で、型検査・実行時の互換性の保証ではない。decorator・属性がある宣言、その他の宣言トークンも変わる場合、呼び出せない宣言では null とする。変更のない decorator も呼び出し形を変える可能性があるため断定しない。引数・既定値の構文が変われば false。`analysis: "unknown"` では両 boolean を明示的な null とし、`unknown_reason` は `source_unavailable`、`parse_error`、`unsupported_language`、`unsupported_declaration_kind`、`unsupported_syntax`、`declaration_pairing_ambiguous`、`declaration_pairing_unavailable`、`resource_limit` のいずれか。unknown の空の `changed_parts` は「変更なし」の証拠ではない。

旧側か新側に同名・同種の宣言が複数あれば `declaration_pairing_ambiguous` とする。TypeScript の interface や型別名など、構文比較の対象外の種類には、同名・同種の候補が複数なければ `unsupported_declaration_kind` を返す。対応する宣言を見つけられない比較対象の種類は `declaration_pairing_unavailable`、旧新で一意に対応しても構文を比較できなければ `unsupported_syntax` を返す。

初期の証明範囲は、既存のシンボル抽出器で取得できる Python・JavaScript・TypeScript/TSX・Rust の、一意なファイル直下の関数と単一束縛の変数・定数。Python では、ファイル直下のクラスの本体に直接書いたメソッドも比べる。クラスとメソッドに decorator が付いていてもよい。このメソッドは所有するクラスごと (`クラス名.メソッド名`) にだけ対応付け、別のクラスの同じ名前のメソッドやファイル直下の同じ名前の関数とは対応付けない。Python では文字列の中身と、字下げが作るブロックの入れ子・文の区切りも比べる。字下げの幅とコメントは比べない。それ以外の入れ子の owner (別のクラス・関数・条件の中のクラスなど)、未対応の構文・言語、同名の複数宣言、ソース取得失敗、parse error のあるファイルは unknown のまま残す。追加 AST 比較は旧新ソースそれぞれ 1 MiB を上限とし、超えた場合は `unknown_reason: "resource_limit"` と明示して既存の解析を保つ。宣言外のコードや import 先の型の意味は比較しない。本体だけ・初期化式だけの変更は API 変更がなくても証拠を持つ。通常 JSON と TOON に同じフィールドを残す。`review --hook` は情報提供を含む API 変更の各要素に同じ証拠を付け、impact の起点はトップレベルの `change_evidence: [{f,n,k,change_evidence}]` に残す。呼び出し側がゼロでも落とさず、この配列のために停止カテゴリを増やすことはない。

Swift の関数・メソッドでは、既定値の式だけが変わっても、既定値のある引数の位置が同じなら `call_shape_unchanged` は true になる。同じファイルで同名の関数が一つだけあり、関数宣言の外側と本体が変わっていなければ、引数リストの折り返しや末尾のカンマは API 変更に含めない。既定値の式だけの変更は `compatible_modified` に `swift_default_value_changed` として記録し、どちらも呼び出し元の修正を求めない。ラベル・型・戻り値の変更や既定値の削除にはこの判定を使わない。

JavaScript・TypeScript・TSX の同一パスの編集では、削除行を含む hunk でも、新側で一意で旧側に名前の無い宣言を `added` と判定する。複数ファイルの差分では、削除されたファイルを含む、ほかの対象ソースの旧側も調べる。同名・同種の宣言がある、差分区間が不完全、旧ソースの読取や構文解析ができない、のいずれかなら保守的な判定を保つ。ソースごとの上限は上記と同じ 1 MiB。staged 解析は index と差分から旧側を復元する。

TypeScript / TSX のモジュールがローカルの `const` を削除し、同じ差分で追加した `const` を同名で直接 import する場合がある。相対 import の解決先が一意で、型注釈のない両方の定数が同一のリテラルを持つなら、その束縛を読む参照を情報として報告する。リテラルの値が変わっても種類が同じ場合は、型注釈なしの `const` に直接代入したタグなしテンプレートの `${SERVER}` のような単純な置換だけが対象になる。呼び出し引数や型注釈付きの初期化子では、旧リテラル型を要求する可能性があるため従来の影響判定を保つ。

unified diff (`--git` なら作業ツリーの `git diff`) を受け取り、変更の影響を調べるコマンドをまとめる。`context` が影響範囲を返し、`impact` は未解決の影響があれば exit 1 で止め、`review` は影響・共変更・公開 API の差分・死蔵シンボルを 1 回で返す。`dead-code` と `cochange` は diff が無くても使える。

Rust で LF/CRLF の変換に巻き込まれただけの宣言は、旧新 AST で宣言全体・所属・属性が同じと確認できれば影響起点から外す。物理的な CRLF だけを LF と同一視し、文字列内の空白・空行・`\r` / `\n` のエスケープなどの実変更は残す。同名複数、別パス、復元・解析の失敗、大きい入力や深い所属は従来の保守的な判定を残す。通常・staged・外部 diff と、review の影響分析に適用する。

`--git` では、同じディレクトリで `.ts` ↔ `.tsx` と拡張子を変えた場合、Git が削除と追加に分けても同じモジュールとして比較できる。静的な相対 import の解決先が継続すると確認できた場合に限り、既存の署名比較で省略可能引数の追加を互換変更、必須引数の追加を caller 付きの影響として報告する。通常と staged の両方に適用する。旧拡張子の明示参照、曖昧な解決、未対応の設定や loader、escape、読取・解析の未完了があれば保守的な判定を残す。外部 diff は補正しない。

TS/TSX の拡張子の検証では、祖先の `tsconfig*.json`・`jsconfig*.json` に一致する設定を調べる。論理パスと実パスの同じディレクトリは一度だけ読み、無関係なエントリは設定の予算に数えない。staged review は元の場所で証明を再確認し、証明できたファイルの対応を index のスナップショットへ引き継ぐ。一時ディレクトリの祖先の設定は代用しない。リポジトリ内の設定は base と index から読み、`--dir` でサブディレクトリを選んだ場合も、その祖先の設定を含める。本当の入力変化は、スナップショットの差分比較で引き続き拒否する。

ソース・設定の証拠を読み切れない場合や解析の予算を超えた場合は、`truncations` に `ts_extension_proof_unavailable`（hook では `trunc[].r`）を出し、証明できないファイル変更は従来の保守的な分類に残す。外部の設定の上限は、名前が一致するファイル10,000件、1ファイル2 MiB、合計64 MiB、祖先128段とする。

Python の公開クラスから直接定義した通常メソッドを外しても、同じ diff で追加した単一のローカル基底に同じ callable の束縛が残ると証明できれば `api.rm` にしない。対象はファイル直下の一意で無条件のクラス、構文と文字列内容が等しいメソッド、単純な位置引数、本体に自由なモジュール名を含まない形に限る。プリミティブな戻り値注釈の名前は、両方のモジュールとクラスで隠されていないことを確かめる。基底は同じファイルか、workspace 直下・`src` の正確な通常モジュールから直接 import し、パッケージ初期化に作用がない場合を扱う。所有クラスの変更と影響は残り、維持された束縛を dead な削除には分類しない。

所有モジュールも workspace 直下から正確に解決し、包含パッケージの初期化ファイルが固定した base と新しい版の両方で作用を持たないことを確かめる。`src` 配下の所有クラスは、`src` 自体がパッケージとなる別のモジュール名との曖昧さがあるため未対応とする。decorator、metaclass、複数・不明な基底、alias、文字列の前方参照注釈、future annotations、動的な名前空間、無関係な import、曖昧な root・設定、取得・構文解析に失敗したソースは削除を残す。証明用のソース情報は解析内でキャッシュし、1ソース1 MiB・名前付き AST 100,000ノード、旧新合計8 MiB・32ソース、32モジュール解決・64ディレクトリ・各4,096エントリを上限とする。証拠の予算を超えた場合も既存の API 削除を blocking に残し、出力を省かない。staged は index のソースを使い、異なる作業ツリーの内容に影響されない。

Python のメソッド変更で全 caller が同じ diff 内に追随したかを判定するとき、文字列リテラル、安定した外部 import の名前空間、一意な局所関数、関数直下で空リストから一度だけ初期化した受け手への呼出しは、参照位置ごとに別の束縛と証明する。メソッド名の除外リストは使わず、生の `refs` は保持する。内包表記・引数・再代入・global / nonlocal による shadow、動的な名前空間、ローカルモジュールや未対応の source root、構文・読取の失敗は保守的に残す。外部名前空間の確認は1ソース1 MiB、祖先と `src` の合計4,096ディレクトリエントリに制限し、証拠不足は blocking のままとする。

追随した真のメソッド呼出しは引数契約と実変更行を確認し、少なくとも1件必要とする。内包表記内の受け手は、同じ関数直下の一意な通常コンストラクタ代入から来ており、内包表記で再束縛されていない場合だけ扱う。型不明の受け手や未更新の呼出しは閉じない。staged review は index の解析木と名前空間を使う。外部名前空間の不存在は snapshot の固定 tree も確認し、検査 scope の symlink・gitlink・不明 mode、metadata 取得失敗や1 MiBのmode一覧上限超過では証明しない。通常のリテラル・局所関数・空リストの証明は維持する。

同じ名前のメソッドを持つ別のクラスへの呼び出しは、受け手のクラスが分かるときだけ別の束縛と証明する。受け手のクラスは、ファイル直下のクラス、from-import したクラス（`from stages import Loader`）、ファイル直下の1項目だけの `import モジュール`（`as` の別名も）の属性（`stages.Loader()`）、関数の本体に直接書いたクラス（`class FakeLoader:`）から作ったインスタンスで決める。from-import は、ファイルの中でその名前を束縛する文がその文だけであることを確かめ、同じ文のほかの項目もその名前を束縛する（`from stages import Loader, Joiner as Loader` の `Loader` は `Joiner`）なら受け手を信用しない。モジュールの別名は、ほかで束縛せず `別名.属性` の読み取りにしか使わないこと（特殊な名前の別名は、メソッドの中の暗黙の `__class__` に隠れ得るので扱わない）と、呼び出し側のファイルがそのモジュールや親のパッケージをほかの名前で import していないこと（別名の無い `import pkg.sibling` は `pkg` を束縛する）を確かめる。from-import とモジュールの属性のどちらも、モジュールを workspace から正確に解決でき、親のパッケージの初期化が作用を持たないこと（`__init__.py` がコードを実行するパッケージと namespace package は決めない）、隣にスタブ・バイトコード・拡張モジュール（`.pyi`・`.pyc`・`.so`・`.pyd`）や大文字小文字だけが違う名前の項目が無いこと（大文字小文字を区別しないファイルシステムでは `HELPERS.PYI` も `helpers` のスタブになるので、大文字小文字を区別せずに比べる）、staged の snapshot が書き出さなかった symlink・gitlink が解決を変え得ないこと（書き出さなかった `helpers/__init__.py` の symlink は、実際の checkout では `helpers` をパッケージにする）、root と `src` の直下以外の場所（スクリプトのディレクトリや pytest の basedir として `sys.path` の先頭に入り得る）に同じ名前のモジュール・パッケージ・namespace package になり得るディレクトリ・symlink が無いこと（refs と同じ ignore・隠しファイルの規則で workspace を走査し、staged の snapshot が書き出さなかった symlink とそれを初期化子に持つパッケージの名前も数え、gitlink があれば決めない）、`__main__` のような特殊な名前のモジュール（実行中のスクリプトを指し得る）でないことを確かめる。別のモジュールの同じ名前のクラスは、定義したファイルで変更対象のクラスと区別する。関数の中のクラスは、その関数の中にほかの束縛が無く、基底・メタクラス・デコレータを持たず、本体が docstring・`pass`・デコレータの無いメソッドの定義・名前へのリテラルの代入だけで、特殊な名前が `__init__` の定義と `__slots__`・`__doc__` への代入に限られる場合だけ扱う。

どの経路で決めたクラスでも、またメソッドの先頭の引数（`self`）と分かっているクラスの型注釈を付けた引数の受け手でも、呼び出し側のファイル（from-import・モジュールの属性・from-import したクラスの型注釈を付けた引数は定義元のファイルも）に、メソッドと同じ名前・クラスの名前・`__class__`・`__new__`・`__getattribute__`・`__init__`（`import pkg.impl as m` なら親のパッケージの属性 `impl` も）の属性への代入や削除が別名を通したもの（`alias.__class__ = Joiner`）でもあるか（呼び出し側のファイルでは、どの呼び出しでもキーワードにした `__new__` などのフックも数える）、名前を書かずに名前空間やインスタンス・クロージャ・フレーム・モジュールの探索・クラスの生成を読み書きする操作（`__dict__`・`vars()`・`globals()`・`locals()`・`setattr()`・`delattr()`・`object.__setattr__(alias, "__class__", Joiner)` のような `__setattr__`・`__delattr__`・`exec`・`eval`・`__closure__`・`cell_contents`・`f_locals`・`f_globals`・`_getframe`・`currentframe`・`__globals__`・`__builtins__`・`__import__`・`__path__`・`__spec__`・`__loader__`・`builtins`・`__build_class__`、キーワードの名前で属性を差し替える `patch.multiple`）の名前か、NFKC で同じ名前になり得る ASCII 以外の識別子（`Ｌoader = Joiner` は `Loader` を、`ｊ = Joiner` は引数 `j` を束縛し直す）があれば、受け手を信用しない。from-import とモジュールの属性は、呼び出し側のファイル（`from helpers import Loader` の前の `sys.modules["helpers"] = ...`）と定義元のファイル（`sys.modules[__name__] = ...`）がモジュールの探索を動的に変えないことも確かめる。受け手をクラスの本体（メソッドの引数の既定値とデコレータを含む）で評価する場合も、メタクラスの `__prepare__` が名前を用意し得るので信用しない。`_クラス名__x` に変換され得る名前（`__x` と `_C__x`。末尾に `__` の付く名前は変換されない）は、クラスの中では決めず、その形のクラスやメソッドの名前はどこでも信用しない。クラスの外の受け手の変数も、変換後の綴り（`_C__x`）なら内側のクラスの `nonlocal __x` が束縛し直し得るので信用せず、モジュールの属性と関数の中のクラスの受け手は `__x` も信用しない。`self` と型注釈を付けた引数の受け手は、囲むクラスや注釈のクラス、または同じファイルで基底の名前をたどれるクラスが `__getattr__`・`__getattribute__` を束縛する（`getattr(Joiner, name)` のように変更対象のメソッドを素の関数として返し得る）か、注釈のクラスが本体にメソッドを定義しない場合も信用しない。`__init_subclass__`・`__class_getitem__`・`__new__` と、メタクラス（基底に `type`・`ABCMeta`・`EnumMeta`・`EnumType` か、同じファイルのそうしたクラスを持つクラス）のメソッドの先頭の引数はクラスを受け取るので、インスタンスとして決めない。こうした書き換えがあると、受け手がクラスそのものやほかのクラスのインスタンスになり、メソッドがインスタンスの属性の素の関数に替わり得るので、信用しない受け手の呼び出しは、別のクラスへの呼び出しとして除外も、変更対象の引数の契約（`staticmethod`・`classmethod` を含む）での照合もしない。受け手の式がクラスを名指すのにそのクラスを決めきれない場合も信用しない。クラスの名前か from-import した名前（`Loader`）、コンストラクタの呼び出し（`Loader()` と、import した名前の属性の `stages.Loader()`）、同じ関数の本体（関数の外ならファイル直下）で受け手より前にそれらを代入した変数がこれに当たる。別のクラスのメソッドの呼び出しかもしれず、`staticmethod` の契約に見かけの引数が合うだけで変更対象の呼び出しと数えると、ほかに呼び出しの無い変更まで閉じ得る（たとえば、クラスを定義した `__init__.py` のパッケージから import したクラスは、初期化子がコードを実行するので決めない）。分からない受け手として契約で照合するのは、型注釈の無い引数のように、こうした手掛かりの無い受け手だけに限る。クラスを確かめていない受け手（分からない受け手・`self`・型注釈を付けた引数）の呼び出しも、受け手によらない `staticmethod`・`classmethod` の契約を含めて、呼び出し側のファイルと変更したメソッドを定義したファイルのどちらにも上の反射的な操作や属性の書き換えが無いときだけ、変更対象の契約で照合する（呼び出し側の `setattr(obj, "step", partial(getattr(obj, "step"), 0))` や、変更対象のクラスの `__init__` の `setattr(self, "step", getattr(type(self), "step"))` は、呼び出しの束縛を変える）。別のクラスの受け手がメソッドを直接定義しなければ、`__getattr__` などが変更対象のメソッドを素の関数として返し得るので、変更対象の引数の契約でも照合しない。名前で決めたクラスは、変更対象と同じ名前でも、別のファイルで定義していればここでは別のクラスとして扱う。クラスの本体のスコープで `__new__`・`__getattribute__` を束縛する（定義・代入・連鎖した代入・`if` の中・引数の既定値の代入式を含む。内包表記の変数と、添字・`match` の対象・値の pattern での読み取りは含まない）クラスと、属性の `__class__` に代入するクラスは、どの経路でも証明しない。`from sys import path`・`import sys as s`・`os.sys`・`sys` を import した（`from os import sys` も含む）ファイルの `runtime = sys` のような `sys` の別名、`sys.meta_path` などの import hook も、モジュールの探索を動的に変えるものとして扱う。名前を引く位置を本体に含む関数の引数がクラス名を隠す場合（引数の既定値は関数の外で評価する）も決めず、逆に引数の既定値や注釈の中の受け手には、その関数の引数や本体の代入を使わない。前後に `__` の付く名前の識別子は、メソッドの中の `__class__` が同じ名前のファイル直下のクラスではなく囲むクラスの暗黙のセルを指すので、クラスの受け手として決めない。変更したメソッドの位置専用でない引数の名前が変換を受ける（`__x`。`_` だけの名前のクラスでは変換されない）場合は、キーワード引数を書いた綴りで照合できないので、引数の契約を決めない。確かめるのは呼び出し側のファイルと解決した定義元のファイルだけで、別のファイル（先に読み込まれる `conftest.py` など）が import の前に `stages.Loader` を `stages.Joiner` に差し替える場合は、`Loader` を通した古い呼び出しも `Loader` のメソッドの呼び出しとして除外するので、`mod_closed` になり、hook が終了コード 0 で通り得る。クラスを通した `stages.Loader.step(obj)` の形と、文字列による monkey patch も対象外とする。

## context - スマートコンテキスト（diff → 影響分析）

`review` の新規公開名の参照状況は、[追加 export の参照サマリ](added-reference-summary.md)
を参照。同一 diff の他ファイルですでに使われる追加も表示する。既存の `api.add` の
抽出範囲・分類と blocking の判定は維持する。

unified diff を受け取り、変更の影響範囲を分析する。AI コードレビュー支援機能。関数シグネチャ変更は識別子境界で照合するため、`foo` と `foo_bar` のように名前の先頭だけが一致する別関数を混同しない。

```bash
# git diff を自動取得して影響分析（推奨）
astro-sight context --dir . --git

# ステージ済み変更を分析
astro-sight context --dir . --git --staged

# カスタムベースを指定
astro-sight context --dir . --git --base HEAD~3

# stdin からパイプ
git diff HEAD~1 | astro-sight context --dir .

# インライン diff 文字列
astro-sight context --dir . --diff "$(git diff HEAD~1)"

# diff ファイルから読み込み
git diff HEAD~1 > /tmp/changes.diff
astro-sight context --dir . --diff-file /tmp/changes.diff
```

`context` / `impact` / `review` の `--base` は `git diff` / `git show` / `git blame` にそのまま渡るため、`-` で始まる値・NUL を含む値・空文字を `INVALID_REQUEST` で拒否する（`--output=/path` などのオプション誤認識を防ぐ）。

出力例:
```json
{
  "changes": [
    {
      "path": "src/engine/symbols/mod.rs",
      "hunks": [{ "old_start": 10, "old_count": 5, "new_start": 10, "new_count": 8 }],
      "affected_symbols": [
        { "name": "extract_symbols", "kind": "function", "change_type": "modified" }
      ],
      "signature_changes": [
        { "name": "extract_symbols", "old_signature": "fn extract_symbols(...)", "new_signature": "fn extract_symbols(..., include_refs: bool)" }
      ],
      "impacted_callers": [
        { "path": "src/commands.rs", "name": "cmd_symbols", "line": 166, "symbols": ["extract_symbols"] }
      ]
    }
  ]
}
```

名前のある関数・メソッド内の呼び出しでは、`name` に呼び出し元の名前、`symbols` にその行が参照する変更シンボルが入る。たとえば Python の `plain()` が `total(1)` を呼ぶと、`name` は `"plain"`、`symbols` は `["total"]` になる。モジュール直下など、囲む呼び出し元がない行では変更シンボルの名前を使う。同じ行にある2つの関数がそれぞれ影響を受ける場合、`name` はその項目に最初に記録した参照を囲む関数名になり、`symbols` には両方の変更シンボルが入る。

Rust では、構造体と関数を同じ行に書ける。たとえば `pub struct Stable; pub fn update(_: u8) {}` で `update` の引数型だけを変えた1行の差分では、`Stable` の利用行は影響先に含まれない。`Stable` 自体を名前付きフィールドのある構造体に変えれば、ユニット構造体の値として使っていた行が影響先に入る。

Rust の `affected_symbols[].kind` は、impl ヘッダの変更・メソッドのない impl の追加・メソッド宣言を削除した可能性のある差分では `impl` になる。行削除を伴わないメソッド追加はメソッドだけを報告し、所有型の宣言変更としては報告しない。削除行がある場合は変更後の構文木だけではメソッド削除を否定できないため、`impl` の記録を残す。属性だけの変更もメソッドシンボルの範囲外なので `impl` として残す。`symbols` コマンドには、メソッドの所有元を解決するための impl owner を引き続き含める。

Rust のファイル直下の宣言 (とファイル直下の inherent メソッド) で宣言の行を書き換えたものは、旧い版のファイルにその名前の宣言も `use` の束縛も無く、差分のほかの場所でその名前を消していなければ、閉じ括弧のように置き換えた宣言と同じ字面の行が文脈に残っても、`affected_symbols[].change_type` を `added` にする (#298)。追加した宣言はほかのファイルの呼び出し元を探さないので、型を別の型に置き換えても、新しい名前の無関係な利用を報告しない。

Python でも、既存の同一パスのファイル 1 つだけを変更し、旧 AST に import・代入を含めてクラス名と同じ識別子が無ければ、ファイル直下の新規クラスとその直下の一意なメソッドを、削除と追加が混ざる hunk でも `added` にする。メソッドは所有クラス込みで対応付けるので、追加クラスの同名メソッドが、既存の変更メソッドの所有元を曖昧にしない。クラス・メソッドの同一性の重複、間接的な宣言、反射・動的な束縛、非 ASCII 識別子の同一性が不明な場合、解析・旧ソース復元の失敗、証明のソース量上限の超過は保守的な分類を維持する。通常の `refs` の出現一覧と、既存の実際の呼び出し元の検出は変えない。

Python の呼び出し元は、別ファイルに同名宣言があることや、参照ファイルに所有クラス名が無いことだけでは捨てない。一意で再束縛の無い局所関数、文字列リテラルのメンバー、root/alias の束縛が安定した厳密な import 先の外部 module 名前空間の呼び出しを区別する。module の証明では、参照ファイルのディレクトリから workspace root までの各祖先と、標準の workspace `src` root に、同名のローカルソース・bytecode・native module・package が無いことを調べる。観測した import path・cwd の変更、import hook、反射的なアクセス、再束縛があれば証明しない。観測した workspace 内の名前空間の帰属を調べるもので、外部依存を実行・解析したり、任意の実行時の別名を否定したりはしない。`builtins` には利用者が関数を足せるので証明しない。標準ライブラリの module (Python 3.9〜3.14 のどの版にもある公開名) は packaging 設定では置き換わらない。`myapp/logging.py` のような同名のファイルがほかのディレクトリにあっても、`logging` は標準ライブラリを指すとみなし、ここまでの条件で証明する。ほかの module は、`sys.path` や pytest の `pythonpath` に足したディレクトリからも読まれるので、workspace のどこにも、その名前で読まれうるファイルが無いことも求める。`import a.b` なら `a` と `a.b` の両方を調べる。数えるファイルは[絶対 import の解決](#python-の-import-束縛)と同じで、拡張 module・スタブ・大文字小文字だけが違うファイル・symlink も含む。ファイルの一覧を作れないとき、確認するディレクトリに `pyproject.toml`・`setup.cfg`・`setup.py` があるとき、ほかのディレクトリの packaging 設定がその名前を付けうるときは証明しない。packaging 設定の独自 root は解決しない。リテラルと局所関数の証明は引き続き使える。不明な受け手とローカル module の別名は blocking に残す。証明は参照ファイルごとにソース 1 MiB、確認する root のディレクトリエントリ合計 4096 件までとし、照合・解析の失敗も参照を消す根拠にしない。直接の staged impact は呼び出し元を作業ツリーから読むため、この追加の束縛証明を使わない。staged review は index snapshot を使う。

Python で `from producer import total as calculate` と書くと、`producer.total` のシグネチャ変更に対して `impacted_callers` は `calculate` を読む行を示す。`calculate(1)` のような呼び出しのほか、`map(calculate, prices)` のように値として使う行も載る。既定値、代入の右辺、辞書の値、`return`、デコレーター、型注釈も同じ。`calculate` を束縛するだけの代入先と引数、`obj.calculate` と `f(calculate=1)` の名前、`del calculate` は、読む行に数えない。`from rates import Rates as R` のように取り込んだクラスも、`class Rates(Base):` の行を変えると、`R()`・`class Report(R)`・型注釈の `R` を読む行が載る。クラスのメソッドだけを変えたときは載せない。import の宣言行は、別名をどう使っても `informational_callers` に載る。複数行に分けて書いた import も同じ。`refs --name total` と `refs --name calculate` はそれぞれ指定した綴りの出現を返す。

別名を読む行を影響先から外すのは、変更した関数かクラスを指さないと分かるときに限る。次の点を確かめ、決められなければ載せる。

- 変更した関数をモジュールから import できるか。ファイル直下の関数なら、デコレーターが付いていても、`if` や `try` の中で定義していても、同名の変数や `globals()` などの操作が同じファイルにあっても対象にする。同名のメソッドだけ、または関数の中で定義した関数だけを変えたときは載せない。
- import に書いたモジュールが、変更したファイルを指しうるか。1 つのファイルに解決できなければ、モジュール名を、変更したファイルの経路の末尾と比べる。`from rates import convert as c` は `tools/rates.py` と、`from shop.rates import convert as c` は `shop/rates.py` や `services/a/shop/rates.py` と合う。相対 import の経路は、参照ファイルの位置から数える。変更したファイルが複数合えば、それぞれの影響先に載せる。
- 別のファイルを読むと分かるか。root か `src` の 1 つのファイルに解決できたときと、`__init__.py` の無いフォルダで隣に同じ名前のモジュールがあるときは、隣・root・`src` 以外の場所にある同名のモジュールを変えても載せない。隣・root・`src` のどれを読むかは、スクリプトとして実行するか、root から `python -m` で実行するかで変わるので、この 3 か所の変更は載せる。参照ファイルに `sys.path` という字面か `from sys import path` があれば、モジュールを探す場所が変わりうるので、経路の合うファイルをすべて対象にする。
- import に書いたモジュールが、変更した関数を再公開しているか。`from .rates import convert` や `from .rates import *` があれば、その取り込み元を同じ規則でたどる。自分で `convert` を定義しているモジュールや、workspace に無い外部のパッケージに行き着けば載せない。`convert = rates.convert` のような代入、モジュールの `__getattr__`、構文エラーのあるファイル、64 ファイルを超える連鎖は、たどり切れないので載せる。`from .rates import convert as convert_rate` のように名前を変えた再公開はたどらない。
- 読む位置で、別名がその import を指しうるか。`try` と `except ImportError` の両方や `if` の中で import していても、どれかが変更した関数を取り込みうるなら載せる。引数・ローカル変数・内側の関数に隠れた名前と、必ず先に実行される別の代入の後で読む名前は載せない。型注釈は後で評価されることがある (Python 3.14) ので、後ろに書いた import も指しうるとみなす。`c = cached(c)` のように右辺で別名自身を使う代入は、変更した関数を包んでいることがあるので、外す理由にしない。

宣言を複数行に折り返している場合、`signature_changes` の署名は本体を除いたヘッダ全体を正規化した文字列になる (新旧の宣言を 1 つずつ確認でき、契約も違うときに限る)。行の差分だけでは宣言の名前がある行しか取れず、`def f(` のように途中で切れるため。1 行の宣言は従来どおり差分の行をそのまま載せる。

Rust の `extern` ブロックにある関数宣言は `symbols` に出る。公開宣言を `pub fn translate(x: u8);` から `pub fn translate();` に変えると、`review` は変更前後の署名を、`impact` は別クレートの `api::translate(1)` などの呼び出し元を報告する。 関数の ABI は所属するブロックが決める。`extern "C"` を `extern "C-unwind"` に変更すると、宣言行を編集していなくてもそのブロックの各関数の契約が変わり、従来の `unsafe extern "C" fn(u8)` 型のポインタには代入できなくなる。ABI の省略と `"C"` の明記は同じ扱いになる。外部の `static` には呼び出し規約がない。 `unsafe extern` ブロックでは、`pub safe fn value(x: i32);` のように `safe` または `unsafe` を明記した関数と `static` も `ast`・`symbols` で解析できる。

Rust の署名の帰属は、AST の関数宣言の名前で確認する。`apply(text: &str)` の引数名 `text` を、別の `text` メソッドの署名として扱わない。削除と追加が混ざる hunk でも、ファイル直下の inherent impl に直接属する一意な callable の全行が追加され、旧 AST に同名の callable・関連項目・import が無いと確認できれば、新規メソッドを `added` にする。同名の旧項目、trait / nested impl、生成可能な macro / attribute、Unicode 名の同一性が不明な場合、解析・旧ソース復元の失敗、他ファイルでの削除の可能性があれば保守的な分類を維持する。本体だけの変更・互換性・private メソッドの既存の証明条件は変えない。

Rust の自由関数が変わると、impact は同名の識別子がどの束縛を参照するか調べます。タプルで受けたクロージャ引数をメソッドのレシーバーや比較に使う場合と、参照位置より前に宣言したローカル変数を識別します。呼び出しや関数値、出所が分からないマクロの引数は、変更した関数を参照し得るため影響候補に残します。Cargo の結合テストでは、テストモジュールと標準アサーションマクロの出所を特定できる場合、その引数内のローカル変数も識別します。

Cargo パッケージの `src/main.rs` に `use menu::order::pick;` があるとします。`menu` が同じパッケージのライブラリで、`order` に定義された `pick` を呼んでいると確認できれば、別のクレートで同名の関数を公開しても、その呼び出しは影響先から外れます。関数内の `use` も、その有効範囲で調べます。ワイルドカードによる取り込みや再公開で呼び出し先を特定できない場合は、影響候補に残します。

非公開の自由関数 `collect` の引数を変えた場合、同じファイル内の `collect(3)` は呼び出し元に残ります。`iter.collect()`、`other::collect()`、`other::Batch::collect()` がそれぞれ別のメソッドや関数を呼ぶと確認できれば、その行は影響先から外します。`other` が変更した関数を再公開していれば、`other::collect(3)` は影響先に残ります。

Rust のソースで `mod brush;` または `mod brush { ... }` を宣言し、`brush::render()` がその子モジュールで定義した関数を呼ぶと確認できれば、別のモジュールの `render` を変更しても、その呼び出しは影響先から外れます。ブロック内の `use` で `brush` が別のモジュールを指す場合や、子モジュールが変更した関数を再公開する場合は影響先に残ります。

別のモジュールで `#[cfg]` ごとに `render` を定義していても、`mod brush;` が指すファイルで呼び出し先を確認できます。同じブロックに `println!` などがあれば、標準マクロと確認できた呼び出しを通常の式に置き換えて再判定します。独自のマクロが `use` で `brush` の参照先を変え得る場合は、候補に残します。

`mod beam;` が非公開なら、`beam` の中の `pub(crate) fn decode` を親モジュールの外から直接呼ぶことはできません。変更前後のモジュール配置を確認でき、親からの再公開や別名での参照の可能性もなければ、親の外にある `Error::decode` などの同名の呼び出しを影響先から外します。親自身やその子孫からの呼び出しは引き続き調べます。別クレートのマクロ引数がどこで展開されるか不明な場合は、変更元からそのクレートへの依存経路がないと確認できたときだけ除外します。

Rust モジュール直下の `pub(super)` 関数については、呼び出せるモジュールの範囲と、修飾パスが指す宣言を調べます。`Type::collect`、`Self::collect`、ブロック内の同名関数の呼び出しが別の宣言を指すと分かれば、影響行から外します。import の別名を通じて変更した関数を呼ぶ行は残ります。モジュールの配置やマクロの展開先を確かめられない場合も候補に残します。staged 解析では、index の展開時に省いた項目があり、同名のマクロ定義を除外できないときは、マクロの引数を影響候補に残します。

Rust で別のモジュールの構造体を変更しても、参照側のファイル直下で無条件に宣言した同名の型を指す `impl Pixel` や `Pixel::gray()` は影響先から外す。同じモジュールに一括インポートやマクロ呼び出しがあっても、この宣言が優先される。内側のブロックでマクロが別の型を持ち込める場合など、参照先が定まらないときは候補に残す。

Rust の同名参照は、参照先ファイル直下の一意な関数・定数・static への修飾なしの束縛を確認できれば、別ファイルの変更から除外する。初期化式や別の入れ子スコープに名前が現れるだけでは再束縛と見なさない。直接 import した enum の variant も、宣言元と通常の Cargo モジュール配置を確認できれば区別する。enum 型の変更では、`Site::Member` が別の enum の variant を指すと確認できれば、そのパターンを影響先から外す。型注釈や構造体リテラルの `Member` が同じファイルで宣言した別の型を指す場合も、束縛を一意に確認できれば影響先から外す。標準と確認できたマクロの引数にも、マクロの外と同じ証明を使う。Cargo の標準配置の `src/main.rs` に `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` がある場合も、別モジュールの書式マクロとその引数を同じ手順で確認する。`"console"` も扱う。`matches!(E, P)` (`if` のガード付きも) は `match E { P => true, _ => false }`、`assert!` 系・書式マクロ (`format!`・`println!`・`write!` など)・`panic!` 系・`dbg!` は普通の引数の呼び出し、`vec!` は配列として読む。このため `matches!` の中の `RefKind::Definition` のような別の enum の variant や、参照ファイル自身が宣言した型も `match` と同じく区別し、そこで証明できなかった参照も、行にマクロがあるだけで `impacted_callers` に残さず、マクロの外と同じ import の証拠 (引数の中の `use` も含む) で振り分ける。入れ子の標準マクロはどの段も確認できたときに読み、式とパターンの区切りが 1 通りに決まらない `matches!` は証明しない。書式文字列の暗黙キャプチャ (`{NAME}`・`{NAME:?}` など) も、標準の書式マクロの呼び出しと確認できれば、その位置の識別子と同じ束縛で判定する。パスで書いた呼び出し (`std::format!`) と、標準と確認できないマクロの中の呼び出しは証明しない。`#[macro_export]` などを付けた同名の `macro_rules!` がプロジェクトのどこかにある場合 (crate root の名前を差し替える)、参照ファイル・祖先の module・インラインの module・外側の block (別のマクロの引数の中の block も) がその名前を定義・import する場合、`#[macro_use]` や未知の属性で別のマクロが入り得る場合、外側の block に標準の式マクロ以外のマクロの文 (`include!` など) がある場合、`use super::*;` で持ち込まれる祖先の import が名前を差し替える場合、package が `std`・`core`・`alloc` という名前の crate に依存する場合は、標準とはみなさない。標準と確認した書式マクロ自体は、文や末尾式の位置にあっても再束縛の障壁にしない。未証明の名前は従来どおり残す。`refs` の出現一覧は変えず、直接の staged 解析ではこの追加証明を使わない。

Rust の `match` の値の式では、外側の引数やローカルの束縛を確認する。arm の束縛はこの式には届かない。`crate::resolve::Item` の `resolve` のようなパスの途中の名前も自由関数と区別する。通常の `refs` の出現一覧は維持する。

`AppPaths::resolve()` のような 2 区間の関連パスは、通常の `src/lib.rs` または `src/main.rs` の一意な named import が、曖昧さのない path 依存の既定の library の型へ解決される場合も、自由関数と区別する。依存の別名と workspace から継承した edition に対応する。ワークスペースのソースの取り込み・マクロの束縛、module と import の宣言が旧新で安定していること、Cargo の設定を確認する。同じ依存の別名が異なる先を指す場合、局所での隠蔽、module や未証明の型の別名、独自の library 設定、不明なコンパイル設定は保留する。block 内の標準と確認できた式マクロはこの証明を妨げないが、未知または上書きされたマクロは保留する。直接の staged 解析と、Cargo の設定を観測できない snapshot は保守的な判定を維持する。

Rust の二つのインラインモジュールが、同じ Rust 名と異なるリンク名を持つ外部関数を宣言しているとき、関数ポインタの参照先をモジュールパスで区別する。`a::api::translate` だけを変更し、`a::other::translate` が独立した宣言に解決するなら、後者を指すポインタは変更先の影響に含めない。`a::api::translate` を指すポインタは候補に残す。

旧新ともファイル直下の非公開自由関数を変更した場合、別モジュールにある `Sha256::digest(bytes)` のような呼び出しも、修飾名が一意な named import で通常の registry 依存に束縛されると確かめられれば影響先から除く。モジュールの連鎖、名前の隠蔽、Cargo の依存の取得元を確認する。別の Git リポジトリの下に置いた独立 Cargo パッケージにも、これらの条件を満たせば適用する。

Rust の自由関数 `imports` を変更したとき、`debug!(imports = result.imports.len())` のマクロがレジストリ依存の `tracing` 0.1 に解決できれば、この行をその関数の影響先から除く。左辺はログ項目の名前で、右辺は構造体のフィールド参照である。`debug!(count = crate::producer::imports(1))` のように関数を呼ぶ行は影響先に残る。

呼び出し元は、確信度と破壊性によって 3 系統に分かれる。ここでの blocking 対象とは、`impact` や `review --hook` が exit 1 を返す原因になる検出を指す。

- `impacted_callers`: 実際の呼び出し位置。diff 外に残るか、[引数の合わない古い呼び出し](#差分のファイルに残った古い呼び出し)なら、`impact` の blocking 対象になる。引数個数が変わったシンボルへの参照や、判定不能な参照もここに残す
- `low_confidence_callers`: owner（メソッドが属するクラスや型）を確定できない汎用名や、直接 import の証拠がない TS/Rust の同名参照
- `informational_callers`: 名前と引数個数が変わっていないシンボルへの関数値参照や、名前が変わっていない modified シンボルの import 行。blocking 対象にしない

import かどうかは構文木で決める。折り返した import や、`import a; convert(1)` のようにほかの文と並ぶ行も、名前ごとに見分ける。構文エラーのあるファイルでは、その言語の import の書き方に合う行だけを import とみなす (Rust・JavaScript・TypeScript の import 文と、[別名を付けた import](#別名を付けた-import) は `impacted_callers` に残す)。Kotlin の `require(convert(1) > 0)`、PHP の `require convert('a')`、Zig の `@import("rates.zig").convert(1)` のように、名前をその場で使う参照は `impacted_callers` に残る。C# の `using Alias = Demo.Rates;` も、`Alias` での利用を名前で探せないので `impacted_callers` に残す。

Rust では、`#[cfg(test)]` のインラインモジュール直下にある非公開の `use super::*;` は、親の名前をそのテストモジュールに取り込みます。ファイル中で同名の参照に対する根拠がこの glob だけの場合、`context` と `review` は、次の両方を確認できたときにモジュール外の参照を `low_confidence_callers` に分類します。

- 参照の位置が自由関数を指しえない。たとえば、受け手の後ろのフィールド名、呼び出しを伴わないフィールド参照の基部 (`run.id` の `run`)、パターンの束縛が該当します。二項演算の左辺 (`&&` と `||` は両辺)、`*`・`-`・`!`・`?`・`.await` の対象、添字を取る値、代入の左辺も調べます。標準と確認できたマクロの引数には、書き換えた構文木で同じ判定を適用します。裸の関数呼び出し、値として渡す関数、関数の値に対するメソッド呼び出し、未確認のマクロの引数、属性マクロが書き換えうる項目の参照は blocking のままです。
- 差分全体が、Cargo パッケージの `src`・`tests`・`examples`・`benches` にある Rust ファイルの、通常の自由関数の変更で説明できる。パスが同じことを確認し、関数のシグネチャと本体に含まれる項目・マクロ呼び出しも含めて、旧新の宣言・属性・順序を比べます。内側属性を含む関数は全体を比べます。`line!`・`column!`・`Location::caller`・引数を `$p!()` として呼ぶマクロなどは、行や列の移動だけで宣言の展開結果が変わりうるため、参照を blocking に保ちます。別ファイルにある関数も呼び出し位置を取得できるので、定数評価での呼び出しは行番号と列も比較します。列には Rust が返す Unicode 文字単位の値も使います。自由関数が import した定数を隠す場合があるため、定数式が変更した名前を使う場合も blocking に保ちます。Cargo がビルドスクリプトや手続きマクロを実行する場合、そのルートから通常のモジュールとして変更ファイルに届きうる場合、ビルド時に取り込むコードを単独で確認できることを求めます。読み込み可能なライブラリはビルド依存として実行されうるため、その変更も blocking に保ちます。ビルド時にモジュールのパス指定やリンク、中間ソースのモジュール宣言を経由して変更ファイルを取り込む可能性も確認します。

マクロやビルドスクリプトは、文字列リテラルのパスを使って、変更したファイルや参照元のファイルを読むことがあります。Rust ソースと Cargo のターゲットを起点として、シンボリックリンクを含むパスをたどります。マクロの引数・定義内のリテラルが指すファイルは、Rust の項目列・式・トークン列として調べます。`#[path]` や Cargo で指定されたソースに構文エラーがあれば、字面に含まれる名前も調べます。マクロが生成した import で名前が差し替わる場合もあるため、`include_str!`・`include_bytes!` の引数もコードの候補です。通常の式にあるパスは、指す先が Rust として構文解析できるときに中のリテラルも調べます。マクロに渡る doc コメントもパスのリテラルになり得ます。リテラルを読む前にソースの改行を正規化します。先頭の UTF-8 BOM が旧新で違う場合は位置を比較できないため blocking に保ちます。Windows ではボリュームが割り当てた短縮名も調べます。複数のリンクを通るパスと、末尾の点などを含む Unix のファイル名も照合します。制御文字のあるファイル名や非 ASCII のファイル名はボリュームによって別の Unicode 表記でも開けるため、該当する名前があれば blocking に保ちます。1 MiB を超えるファイルは字面の名前で照合し、読み取りエラーや入力上限の超過があれば参照を blocking に保ちます。読み手の探索には ignore 設定を適用しません。隠しディレクトリ内の Rust ソースと、リテラルが指す隠しファイルも調べます。`.git`・`target`・`vendor`・`node_modules` は対象外です。変更したファイルや参照元にハードリンクがある場合は blocking に保ちます。既存のソースでは、各モジュールの自由関数の名前・可視性・修飾子・属性が一致することも確かめます。関数を別のモジュールに移すと、glob import で参照する宣言が変わるためです。変更対象と同名の関数が `impl Trait` を返す場合、配列型の長さが整数リテラル以外の場合、波括弧付きの const ジェネリック引数がある場合も blocking に保ちます。別名を経て変更した関数のシグネチャに型が依存することがあるためです。`--staged` では index のスナップショットを読み、省略された項目がある場合や、参照位置を取得した版が index と異なる場合も blocking に保ちます。

この解析は安定版の Rust と解析ディレクトリ内のソースを対象とします。ファイルの読み取りにはリテラルのパスを使い、別ファイルで定義されたマクロは呼び出し位置を宣言の型に使わないと仮定します。字面が変わっていない宣言が、別途変更された型別名や定数関数に依存する場合は、その依存先の変更として影響を扱います。

テストモジュール内の参照、明示的な import・パス・再公開・その他の glob は従来どおり扱います。テストモジュールの判定には単独の `#[cfg(test)]` が必要で、モジュールや import の意味を変えうる属性がある場合や構文解析に失敗した場合は保守的に判定します。Rust 2015 の `use run;` のような単独の名前の import も根拠に数えます。

### 公開 API でない宣言の影響

`context`・`impact`・`review` は、変えた宣言が別のファイルから見えるなら、公開 API でなくても影響先を探す。Go の小文字の関数や、Swift で公開範囲を書かない関数の引数を変えると、ほかのファイルに残った古い呼び出しが載る。見える範囲は言語の規則で決める。

| 言語 | 影響先を探す宣言 | 探さない宣言 |
| --- | --- | --- |
| Go | すべての関数とメソッド。小文字の名前は、同じディレクトリにあってパッケージ句の名前も同じファイルだけを探す | なし |
| Swift | 公開範囲を書かない宣言、`internal`・`package`・`public`・`open` | `private`・`fileprivate` の宣言とその中のメンバー、関数の中の宣言 |
| Python | ファイル直下の関数とクラス（`_convert` や `__all__` に無い名前も）、メソッド（`_load` も） | 関数の中の宣言、クラスの中の `__convert`（名前修飾される）、`__init__` のような特殊メソッド |
| PHP | 関数、`public`・`protected` のメソッド、抽象メソッド、インターフェースのメソッド、トレイトの `private` メソッド | トレイト以外の `private` メソッド |
| C / C++ | `static` の付かない関数、ヘッダーに書いた `static` 関数 | ソースに書いた `static` 関数（同じ翻訳単位に入りうるファイルは探す） |
| JavaScript / TypeScript | 宣言とは別の文で公開した関数と、公開したクラスのメソッド（[別の文で公開した JavaScript の関数](#別の文で公開した-javascript-の関数)） | 公開していない関数、関数でない値 |

ほかの言語では、公開 API と同じ宣言を対象にする。Java の `private` でないメソッドや、Kotlin と C# の `internal` も入る。Rust の非公開の宣言は、[impact](#impact---未解決の影響検出stop-hook-用) の節にあるとおり、モジュールの配置を確かめて探す。変更で見えなくなった宣言は、[変更前の範囲](#公開範囲を狭めた宣言の残った利用)で探す。この範囲は影響の分析だけに使い、API の差分（`api.mod`・`api.rm`）と dead-code の対象や、`refs`・`symbols` の結果は変えない。

Go の小文字の名前は変数やフィールドと重なりやすい。そこで、変えた関数やメソッドを指さないと分かる行を外す。大文字の名前にも同じ規則を使う。

- 関数を変えたときは、ローカルの宣言に隠れた名前を外す。`:=`・`var`・`const`・引数・名前付きの戻り値・`range`・型 `switch`・関数リテラルの引数・型引数を調べる。宣言はその文の終わりから有効になるので、`total := total(xs)` の右辺は呼び出しとして載り、その後の `total` は載らない。
- 関数を変えたときは、同じパッケージの `r.convert` のような選択式、構造体のフィールドの宣言、`Row{convert: 1}` のキーも外す。別のパッケージの `shop.Convert(1)` は、`shop` が変えたパッケージの import のときに載せる（[import の経路](#同じ名前の別のメソッドと関数)で調べる）。
- 参照のあるファイルが同じ名前の関数を自分で宣言していれば、裸の名前はその関数を指すので外す。`import . "example.com/shop"` のあるファイルに裸で書いた `Convert(1)` は載る。
- メソッドを変えたときは、選択式と、インターフェースに書いた同じ名前のメソッドだけを載せる。受け手が[関係の無い型](#同じ名前の別のメソッドと関数)だと読み取れる呼び出しは外す。
- 関数をメソッドに書き換えたとき（その逆も）は、変更前の形の呼び出しも載せる。
- 構文エラーのあるファイルでは、名前の使われ方による絞り込みをしない。

Swift で公開範囲を書かない宣言と `internal` の宣言は、宣言したモジュールの外から使えない。そこで、SwiftPM の別のターゲット（`Sources/<名前>`）に入ると分かるファイルの参照は載せない。型の `init` を変えたときも同じ。次のときは、別のターゲットと言い切れないか、外から見えるので載せる。

- 参照のあるファイルに `@testable import` がある。
- `Package.swift` が無いか、`path:` でターゲットの置き場所を変えている（`.package(path: …)` と `.binaryTarget(…, path: …)` は数えない）。
- 宣言か参照のファイルが、`Sources/<名前>` のフォルダの中に無い。
- 変更の前か後の宣言に、`package`・`public`・`open` が付いている。

Swift と PHP のメソッドは、公開かどうかによらず、所有する型の名前が現れるファイルだけを探す。Python のメソッドは受け手の型が分からなくても載せる。`__init__` のような特殊メソッドは、どのクラスにもあって名前では区別できないので、影響先を探さない。公開 API でない Python の関数やメソッドの末尾に省略できる引数を足しただけなら、呼び出しは `informational_callers` に載る。

Python で `A._draw` の引数を変えても、別ファイルの `B` が自分で定義した `_draw` を `self._draw()` と呼ぶ箇所は影響先から外す。変更前後で定義元が同じで、両クラスがモジュール直下にあり、継承やデコレータがなく、呼び出し元の先頭の引数が `self` の場合に限る。`self` やメソッドの再代入、入れ子の関数などで呼び先が不明な場合は残す。同じ行の `other._draw()` は別に判定する。`refs` にはすべての出現が残る。

C / C++ のソース（`.c`・`.cc`・`.cpp`・`.cxx`）に書いた `static` 関数を変えても、別のソースにある同名の `static` 関数の呼び出しは載らない。`#include "rates.c"` のようにソースを取り込むファイルがあれば、そのファイルと、一緒に取り込まれるファイルの参照は載せる。取り込みはファイルの名前だけで辿る。`#include CONFIG_HEADER` のようなマクロの取り込みは先が分からないので、取り込まれうるヘッダーの参照も残す。関数に `static` を付けた変更では、変更前に見えていた別のファイルの呼び出しも載せる。

### 別の文で公開した JavaScript の関数

JavaScript と TypeScript では、宣言に `export` を付けたもののほかに、次の書き方で公開した関数も影響先を探す。クラスを公開していれば、そのメソッドと、継承した公開していないクラスのメソッドも対象になる。

| 公開の書き方 | 例 |
| --- | --- |
| 名前を付けて公開する | `module.exports = { convert }`、`exports.convert = convert`、`module.exports = { convert(value) {…} }`、`exports.convert = function (value) {…}` |
| モジュール全体にする | `module.exports = convert`、`module.exports = function (value) {…}`、TypeScript の `export = convert` |
| 既定の公開にする | `export default convert;`、`export default (value) => value` |
| 式に包んで公開する | `module.exports = { convert: deprecate(convert) }`、`module.exports[name] = convert`、`Object.assign(module.exports, { convert })` |
| 別の文でクラスを公開する | `export { Rates };`、`export default Rates;`、`module.exports = { Rates }` |

利用は、`require` と import で受けた名前から、実際のファイルまでたどれたものを数える。`const { convert: toYen } = require('./rates')` の `toYen(1)`、`require('./rates').convert(1)`、`const toYen = require('./rates')` の `toYen(1)` のほか、`module.exports = { ...require('./rates') }` や `exports.rates = require('./rates')` のような公開し直しも、何段でもたどる。公開し直すだけの行は `informational_callers` に入る。取り込む先の決め方は [TypeScript の import](#typescript-の-named-import-の別名)と同じ。たどれない利用は `low_confidence_callers` に入れて止めない。クラスのメソッドは受け手の型を調べないので、変えたファイルを取り込むファイルの `value.convert(1)` を載せる。

これまでの呼び出しがそのまま使える変更は、`informational_callers` に載せて止めない。引数の名前を変える、既定値や残余引数を足す、省略できる引数を足す、といった変更が当たる。JavaScript では、末尾の引数を消す変更も当たる。

`api.mod` には出さない。リポジトリの中の呼び出しを全部直した変更と、使う側が無い変更は止まらない。

次のものは対象外。

- `Rates.prototype.convert = function (value) {…}` で足したメソッド
- 公開したオブジェクトの、関数でない値（`{ LIMIT: 1 }`）
- `exports` か `module` を引数やローカル変数で受けた関数の中の公開（`define(function (require, exports) {…})` など）

### 変えた関数と同じ綴りの名前

関数の引数を変えたとき、同じ綴りの変数・引数・メンバーを使うだけの行と、そのファイル自身の関数を呼ぶだけの行は、影響に載せない。`context`・`impact`・`review` の影響と、呼び出しを全部直したかを見る `api.mod_closed` の判定で外す。`refs` の結果は変えない。

参照元の言語をファイル名から判定できないときは、先頭行の shebang を使う。たとえば Rust の関数 `install` の引数を変えても、`#!/bin/bash` で始まる拡張子のないスクリプトの `./helper.sh install` は影響に載らない。`refs` では引き続きこの行も見つかる。

外すのは、変えた関数を指さないと構文だけで言い切れる行に限る。

| 言語 | 外す行 | 残す行 |
| --- | --- | --- |
| C / C++ | メンバー（`r->convert`）、引数や変数に隠れた名前。C では、同じファイルの `static` 関数の呼び出し | `&convert`・`run(convert)`、`#ifndef` の中に `static` 関数があるときの呼び出し、C++ の自前の関数の呼び出し（多重定義と、引数の型の名前空間を探す規則があるため） |
| Java | 変数・フィールド・引数 | `convert(1)`、`Rates::convert` |
| C# | 引数や変数に隠れた名前、プロパティの宣言、名前付き引数、代入や計算の相手（`row.Convert * 2`） | 値として渡す `Rates.Convert` や `row.Convert`（どちらもメソッドのことがあるため） |
| Kotlin | 呼び出しと `::convert` のほかの名前、変えた関数を import していない別のパッケージの `convert("a")` | `val convert` のあるところの `convert(1)` |
| PHP | `$convert`・`->convert`・`convert: 1`、変えた関数を `use function` していない別の名前空間の `convert("a")` | `$convert` のあるところの `convert(1)` |
| Ruby | 代入の後の裸の `convert`、`attr_reader :convert`、`convert: 1`、`row.convert`、同じクラスのインスタンスメソッドの呼び出し | 変数のあるところの `convert(1)`・`convert 1`・`self.convert`（どれもメソッドを呼ぶため）、値を省いた `convert:` |
| Zig | 引数、フィールド、同じファイルの `fn convert` の呼び出し | `rates.convert(1)`、`const convert = @import("rates.zig").convert;` の後の `convert(1)` |
| JavaScript / TypeScript | 数や文字列の型の引数と変数、リテラルや計算の結果・自前の関数を入れた変数に隠れた名前、計算の相手（`row.convert * 2`）、リテラルを書いたキー（`{ convert: 1 }`）、同じファイルの型から数と分かる `row.convert` | 型の無い引数の `convert`（変えた関数を渡されることがあるため）、関数かもしれない値を後から代入する変数（`convert = pick()`）、`{ convert }`・`xs.map(convert)`・`row.convert(1)` |
| Swift | 引数のラベル、enum の case、呼び出しでない `.open`、変数や引数に隠れた名前、`let convert = row.convert`、`self.convert("a")` | `map(convert)`、`Shop.convert(1)` |
| Rust（マクロと属性の引数の `default`・`gen`・`union`） | 属性の項目の名前（`#[serde(default)]`）、`default impl`・`union Raw {}`・`gen {}`、`select!` の `default => …`、`macro_rules!` の規則の左辺。自由関数を変えたときの `left.union(right)` | `assert_eq!(union(1, 2), 3)`・`vec![Bag::default()]`、属性の `=` の後の `Bag::default()` |

- メンバーの利用と、そのファイル自身の関数の呼び出しを外すのは、変えたのが型に属さない関数のときだけにする。メソッドを変えたときは、受け手の型を調べないので `row.convert(1)` を残す。
- 構文エラーのあるファイルと、変更の前か後のどちらかで関数でなかった名前（プロパティを関数に書き換えた変更など）では、何も外さない。
- `context` と `impact` の `--staged` は参照を作業ツリーから読むので、Swift のほかでは外さない。`review --staged` は index の内容を解析するので外す。

Go の規則は前の節に、Python は[同名の変数と引数の名前](#python-の同名の変数と引数の名前)に、Rust は [context](#context---スマートコンテキストdiff--影響分析) の節にある。

### 必須メソッドと実装の照合

`Sink` に必須の `close()` を追加すると、`impact` は実装が足りない `FileSink` の宣言行を示します。`review --hook` は `Sink` を `api.mod` に載せ、`Sink.close` を `api.add` から外します。既定の実装がある場合や実装側にも同時に追加した場合、実装が見つからない場合は、この判定だけでは止まりません。TypeScript の公開 interface に対する既存の API 判定は変わりません。

引数の数を変えると、変更前の形が残った実装やオーバーライドの行も調べます。`review` の `api_changes.implementations`（hook では `api.implementations`）に、変更した型とメソッド、実装のファイル・名前・行（0 始まり）、理由が出ます。`missing` は実装の不足、`stale_signature` は古い引数のままの実装です。外部の基底型（`external_base`）、同名の型（`ambiguous_type`）、マクロや分割された宣言（`incomplete_body`）で判断がつかない場合は情報として出します。

Java のメソッドでは、独自の `@meta.Override` や、同じパッケージで宣言された `@Override` を標準の `@java.lang.Override` と区別する。独自のアノテーションが付いていても、変更前の引数で呼ぶ行は影響先に残る。単純名の `@Override` では、明示的な import と同じパッケージの宣言を調べ、解決先を確認できない場合も影響先に残す。

Java・Kotlin・C#・Swift・Rust・Python・PHP・TypeScript・C++ では、継承や実装を明記した型をたどります。Go では同じディレクトリの `var _ Sink = (*FileSink)(nil)` という宣言だけを調べます。PHP の interface と抽象メソッドは API 差分に含め、未使用の判定からは引き続き外します。照合には名前と引数の数を使います。型の互換性、暗黙の実装、別名やマクロが作る関係は判定できません。

### フィールドや変数に入れた関数の変更

`impact` は、JavaScript・TypeScript のクラスの `onTick = (step) => step`、TypeScript の `declare function`、Go のパッケージ直下の `var Scale = func(…)`、Python の `convert = lambda value: value` でも、引数を変えた後に残る呼び出しを探す。Python の式本体だけを変えたときは、呼び出しに影響を出さない。従来どおり `review` の API 比較には式本体も含む。

TypeScript のオーバーロードに実装があるときは、実装を一つの関数として扱う。宣言だけを変えたときの呼び出しは `impact` の対象外。JavaScript・TypeScript の `#` で始まるメンバーは別ファイルで探さない。クラスの関数フィールドや本体のない関数は、登録先や実装先からの利用を追えないため、未使用と判定しない。

### ファイル直下の宣言の変更

別のファイルで使う定数・変数・型別名・マクロ・C# のデリゲート・Java の注釈型や要素を削除または改名すると、`impact` は古い名前を使う行を示す。`review` はその削除を `api.rm` に載せる。明示した型や型別名の参照先を変えた場合は、利用が残ると `api.mod` に載せる。例えば Go の `const Limit int = 10` で、整数の値だけを変えてもこの判定では止めない。型推論や代入の可否の検査は行わない。

マクロは C・C++ の引数部と、Rust の `#[macro_export]` を付けた規則の左辺を比べる。展開結果だけの変更は対象外。利用先は同じパッケージ・名前空間や、直接の import・include など、ソースで宣言と結び付く範囲を調べる。同じ名前を直下で宣言しているファイルは除く。動的な読み込みや間接的な再公開までは追わない。

### 消した宣言の残った利用

公開 API でない宣言を消すか改名し、別のファイルに古い名前を使う行が残っていれば、その行を `impact` の未解決の影響と `review` の `impacts` に出す。関数・メソッド・型・定数・変数が対象になる。変更の側では、`affected_symbols` に `change_type: "removed"` で載る。利用が 1 つも残っていない削除は出さない。

| 言語 | 対象の宣言 | 利用を探す範囲 |
| --- | --- | --- |
| Go | 小文字の名前 | 同じパッケージ（ディレクトリとパッケージ句が同じ） |
| Swift | 公開範囲を書かない宣言、`internal`・`package` | 同じモジュール。SwiftPM の `Sources/<名前>` で別のターゲットと分かるファイルは探さない |
| Rust | `pub` の無い宣言、`pub(crate)`・`pub(super)`、非公開のモジュールや bin crate の `pub` | `use` と経路を解いて、消した宣言に着くファイル |
| Python | `_convert` や `__all__` に無い名前、モジュールの変数、`_load` のようなメソッド | import を解いて、消した宣言に着くファイル |
| PHP | `protected` のメソッド、トレイトの `private` メソッド | 継承か `use` で、宣言した型につながるクラス |
| JavaScript / TypeScript | CommonJS の公開名（`module.exports = { round }` のキー、`exports.round`） | `require` と import を解いて、公開名を消したファイルから `round` を読む行 |

公開 API の削除は、これまでどおり `review` の `api.rm` に出す。ほかの言語の、別のファイルから見える宣言も `api.rm` に出る。`review` では、`api.rm` に出した宣言の利用を `impacts` に重ねない。

残った利用は、差分で触れた行やファイルにあっても、直し忘れとして出す。同じファイルの中に残った利用と、テストの中の利用は出さない。これは引数を変えたときと同じ。

同じ範囲の別のファイルへ移しただけで、名前も引数も変わらなければ出さない。Rust は、元のモジュールから再公開してあるときに限る。引数も変えて移した関数は、移した先の引数の変更として、直していない呼び出しを出す。

次の利用は、消した宣言を指すと言い切れないので、`low_confidence_callers` に入れて止めない。

- 受け手の型が分からないメソッドの呼び出しで、ほかの型にも同じ名前のメソッドがあるか、`append` や `load` のように標準の型にもある名前のとき。
- 消した名前が、組み込みや標準ライブラリーの関数にもあるとき（Go の `max` など）。
- 同じ名前の宣言が、ビルド条件の付いた別のファイルに残っているとき。
- マクロ・derive・`Deref`・モジュールの `__getattr__` が、同じ名前を与えうるとき。
- 利用のあるファイルか、変えたファイルに構文エラーがあるとき。
- CommonJS のモジュールが、`module.exports[name] = …` や `module.exports = createApp()` のように、ほかの公開名も持ちうるとき。

フィールドや列挙子は、[次の節](#型のメンバーの残った利用)で扱う。マクロ、Go の大文字の定数と変数、PHP のクラスの外の定数は対象にしない。

### 型のメンバーの残った利用

型の中のフィールド・プロパティ・定数・列挙子を消すか改名し、別のファイルに古い名前を使う行が残っていれば、その行を `impact` の未解決の影響と `review` の `impacts` に出す。メンバーの型を変えたときと、`static` を付け外ししたときも、そのメンバーを使う行を出す。公開でも非公開でも、別のファイルから使えるメンバーはすべて調べる。

使う行が残っていなければ何も出さず、`review` の `api.mod`・`api.rm` にも入れない。Rust と TypeScript の公開のメンバーは、これまでどおり `api.mod` に出す。

出すのは、受け手の型が、変えたメンバーを宣言していた型か、その下位の型だと分かる利用だけである。型は、次の受け手から読み取る。

| 言語 | 型を読み取る受け手 |
| --- | --- |
| Java・Kotlin・C#・PHP・Go | 型を書いた変数・引数・フィールド、その場で作った値（`new Rate()`）、`this`、型の名前。そこからフィールドやメソッドをたどった先（`order.rate.percent`、`order.find()?.percent`）と、それを入れた変数（`val rate = order.rate`） |
| C・C++・Zig | 型を書いた変数・引数・フィールドと、そこからフィールドをたどった先（`self->lexer.data`）。C と C++ では、関数に書いた戻り値の型、`auto`、`{ .percent = 1 }` で初期化する値も読む |
| Swift・Python・Ruby・JavaScript | 型を書いた変数と引数、その場で作った値、`self`・`this`、型の名前。Swift の `.blue` は、文脈から決まる型を読む |

受け手の型が分からない利用は、その型の名前も現れるファイルにあれば `low_confidence_callers` に入れて、止めない。配列や `List` の要素、繰り返しの変数、ラムダの `it` は、型を読み取らない。

次の変更では出さない。

- 同じ名前のメンバーが、同じ型か基底に残っている。別のファイルの基底・トレイト・`partial` の宣言へ移したときや、フィールドをプロパティに変えたときが当たる。
- 型ごと消した。型の名前を使う行だけを出す。
- 既定値や、プロパティの中の処理だけを変えた。

列挙子を足したときは、列挙子が足りない場合分けをコンパイルエラーにする言語で、足した列挙子を扱っていない場合分けを出す。Kotlin の `when`、Swift と Zig の `switch`、値を返す Java の `switch` のうち、前の列挙子を全部並べたものが対象で、`else` や `default` があれば出さない。

構文エラーのある関数の中の利用は、低い確信度にする。C と C++ は、展開しないマクロがエラーになりやすいので、受け手の変数がエラーの中に現れるときだけにする。`.c`・`.cpp` に書いた型は、そのファイルの中だけで使うものとみなす。

### 公開範囲を狭めた宣言の残った利用

宣言を残したまま `private` にする、`pub` や `export` を外すといった変更で、別のファイルから使えなくなったのに、使う行が残っていれば、その行を `impact` の未解決の影響と `review` の `impacts` に出す。狭めた後も使える所の利用は出さない。

| 言語 | 狭めたとみなす変更 | 狭めた後も使えるので出さない利用 |
| --- | --- | --- |
| Java・Kotlin・Swift・Zig | `private`・`fileprivate` にする、`pub` を外す | 同じファイル |
| PHP | `private` にする | 同じクラス。派生クラスの利用は出す |
| TypeScript・JavaScript | メンバーを `private` にする、`export` をやめる | 同じファイル |
| C++ | メンバー関数の上の `public:` を `private:`・`protected:` に変える、`struct` を `class` にする | 同じクラスと入れ子のクラスのメンバー関数、friend。`protected` は、ほかのクラスのメンバー関数も |
| Ruby | `private`・`protected` の行、`private :round`、`private_class_method :make`。別のファイルで開き直したクラスに書いたものも | 受け手を書かないか `self` を書いた呼び出し、`send`。`protected` は、メソッドの中の呼び出しも |

C++ と Ruby は、公開範囲を宣言とは別の行に書く。同じ名前のメソッドは組み込みの型やほかのクラスにもあるので、受け手の型が分かる利用だけを出す。

- C++: 型を書いた変数と引数（`Rates& rates`、`std::unique_ptr<Rates>`）、`auto rates = Rates()`、`Rates().convert(1)`、`Rates::make(1)`
- Ruby: `Rates.new.round(1)`、`Rates.new` だけを入れた変数とインスタンス変数、`Rates.make`

同じ型の同じ名前の宣言が 1 つでも見えるまま残っていれば（オーバーロード）、残った利用はそちらを指しうるので出さない。Java のクラスを同じ `package` の中だけに狭める、TypeScript のメンバーを `protected` にするといった、別のファイルの一部からは使える変更は、宣言の変更として、これまでどおり参照を載せる。

`review` では、公開 API でなくなった宣言が `api.rm` にも出る。Ruby は公開範囲を API の差分に数えないので、`impacts` だけに出る。

### 別名を付けた import

`import demo.convert as conv` のように別名で取り込んだ宣言を変えると、別名を使う行が、元の名前 `convert` の影響先になる。`refs --name convert` は書いてある綴りの出現を返すので、別名の行は出ない。

| 言語 | 別名の付け方 | 影響先になる行 | 影響先にしない import |
|---|---|---|---|
| JavaScript・TypeScript | `import { convert as conv } from "./rates"` | 別名を読む行 | 相対パスの先が、変えたファイルでも、その再公開でもない ([TypeScript の named import の別名](#typescript-の-named-import-の別名)) |
| Python の関数とクラス | `from rates import convert as conv` | 別名を読む行 | 変えたファイルを読まないと分かる (前に挙げた `calculate` の例の 5 項目) |
| Kotlin の関数・クラス・`object` | `import demo.convert as conv` | 関数は `conv(1)` と `::conv`。`fun Int.convert(...)` のように受け手の型があれば、`price.conv(1)` と `price conv 1` も含む。型は、名前を書いたすべての位置 | 変えたファイルの `package` と、宣言を囲む型の名前に、import の経路が合わない |
| PHP の関数と、クラス・インターフェース・トレイト・enum | `use function Demo\convert as conv;`、`use Demo\Rates as R;`、`use Demo\{Rates as R};` | 関数は `conv(1)` と `conv(...)`。型は `new R`・`R::make()`・型宣言・属性など | 名前空間が違う。または、`use function` で型を、`use` で関数を取り込んでいる |
| Zig の `pub` の宣言 | `const conv = @import("rates.zig").convert;` | 別名を読む行 | `@import` をたどると、別のファイルの宣言に着く |
| Rust | `use crate::rates::convert as conv;` | `use` の行 | 標準のクレートか、registry の依存から取り込んでいる |
| C# | `using R = Demo.Rates;` | `using` の行 | なし |

別名を付ける import の行は `informational_callers` に入る。別名を使う行が 1 つも無ければ、`impact` は終了コード 0 を返す。ただし、構文エラーのあるファイルでは使う行を見落としうるので、変えた宣言を取り込みうる import の行を `impacted_callers` に入れる。Rust と C# では別名を使う行を探さないので、別名を付ける行が `impacted_callers` に残る。

別名と同じ綴りでも、メンバー (`book.conv`)、名前付き引数 (`report(conv = 1)`)、宣言した名前は影響先にしない。

Kotlin の import は、次の規則で変えた宣言と比べる。Java で宣言したクラスと static メソッドの別名も同じ。

- ファイル直下の関数と型は、`package` の直後に名前を書いた経路とだけ合う。`package demo` の `convert` を変えても、`demo.web.convert` と `other.convert` の別名は影響先にしない。
- `object` のメンバーと入れ子の型は、`demo.Registry.lookup` のように、囲む型の名前まで合うときに限る。
- クラスのメンバーは、そのクラスを継いだ `object` の名前で取り込める。`package` の後ろに名前が続き、利用する側のファイルにクラスの名前も書いてあれば、合うとみなす。
- `fun <R> first(x: R)` の `R` は型引数なので、`import demo.Rates as R` があっても影響先にしない。
- 同じ名前の引数やローカル変数に関数を入れて `conv(1)` と呼ぶ行は、型しだいで取り込んだ関数を呼ぶことになるので、影響先に残す。

PHP では、名前空間と、関数・型の名前の大文字と小文字を区別しない。別名は、書いた `namespace` の中でだけ探す。

Zig では、`pub const convert = @import("rates.zig").convert;` のように値をそのまま渡すファイルの先もたどる。`@import("shop")` のようなモジュール名は、同じフォルダか外側のフォルダの `build.zig` に書いた `.zig` のファイルから調べ、`build.zig` が無ければ影響先に残す。

PHP のクラスの外の定数と、Kotlin のファイル直下のプロパティは、別名の有無によらず変更の検出の対象に入らない。

次の形は追わないので、使う行は影響先に出ない。

- Kotlin の `typealias Rates = demo.internal.Rates` を、別名を付けて取り込む。
- Zig の `pub const conv = @import("rates.zig").convert;` や、Python の `from rates import convert as conv` で名前を変えた宣言を、別のファイルから新しい名前で使う。
- `package` か `namespace` の名前も同じ差分で変え、利用する側には古い名前の import が残っている。`review` は、その行を [`api.rm`](#元の場所から取り込めなくなった名前) に出す。

#### 別名の呼び出しも同じ差分で直した変更

関数の引数を変え、別名の呼び出しも同じ差分で全部直した変更は、別名の無い呼び出しと同じように `api.mod_closed` に数えられる。別名を使う行が 1 つでも元のまま残っていれば、`api.mod` のまま blocking にする。TypeScript の条件は [TypeScript の named import の別名](#typescript-の-named-import-の別名)にあり、ほかの言語の条件は次のとおり。

| 言語 | 直っていることを確かめる行 | ほかのファイルからも使える別名 |
|---|---|---|
| Python | 別名を読む行。どれも直接の呼び出しで、新しい引数に合うことも求める | モジュールかクラスの直下の import で付けた別名 |
| Kotlin・PHP | 前の表の「影響先になる行」 | なし |
| Rust | 別名と同じ綴りの名前がある行。import と、`price.conv(1)` のようなメソッド呼び出しは除く | `pub` を付けた別名と、別のファイルに子のモジュールを持つモジュールの別名 |
| Zig | 別名と同じ綴りの名前がある行。import は除く | `pub` を付けた別名 |

ほかのファイルからも使える別名では、リポジトリ全体から別名の名前も探す。`from report import conv` や `crate::report::conv(1)` のように、別名を使うかもしれない行がほかのファイルにあれば閉じない。

別名を付けただけで使わないファイルは、閉じる妨げにならない。ただし、直した呼び出しがリポジトリに 1 件も無ければ閉じない。

同じ名前の別の関数に付けた別名は、直していなくてよい。Python・Kotlin・PHP・Zig では、import の先が変えた関数かどうかを、前の表と同じ規則で確かめる。Python で同じ名前の関数がほかにもあり、import の先を 1 つに決められなければ閉じない。Rust では、`use` で同じ名前に付けた別名を、すべて変えた関数のものとみなす。Kotlin・PHP・Rust・Zig では、同じ名前の定義がリポジトリにほかにもあれば、別名の有無によらず閉じない。

別名の利用を全部は見られない次の形も、閉じずに blocking に残す。

- 別名を付けたファイルに構文エラーがある。
- Python の別名を付けたファイルに、`import *`・`eval`・`globals()`・`__dict__`・`sys.modules` のように、名前を書かずに変数を読める書き方がある。
- Rust の別名に `use super::conv as c2;` でさらに別名を付けている。別のファイルのマクロの定義に `conv` と書いてある。または、別名を付けたファイルを別のファイルが `include!` で取り込み、そこに `conv` がある。
- Kotlin・PHP・Zig で、同じ差分で変えたファイルも改名したか、`package` か `namespace` の行も変えていて、今の場所に合わない別名の import が残っている。前の場所で、変えた関数を指していたかもしれないため。
- クラスや型のように、関数でないものの別名の import がある。

Zig の `const convert = @import("rates.zig").convert;` は、同じ名前の別の定義ではなく、import とみなす。

### Cargo のビルド条件を指定して Rust のメソッドとローカル変数を確かめる

自由関数の引数を変えると、同名メソッド `task.run()` にも影響することがあります。たとえば、拡張トレイトが自由関数の型を使って戻り値の型を選んでいる場合です。通常の解析では、受け手の型とメソッドのシグネチャが確定しない呼び出しを未解決に残します。

特定のバイナリとターゲットを調べる場合は、基準コミットと作業ツリーをコンパイルして型情報を作り、解析時に指定できます。以下のスクリプトは astro-sight のソースから実行します。旧新のビルドでは対象プロジェクトのビルドスクリプトと手続きマクロが実行されます。使用するツールチェーンと Cargo 依存はあらかじめ用意してください。

```bash
python tools/rust-type-evidence/prepare.py --dir /work/example --base HEAD --package app --bin app --target x86_64-unknown-linux-gnu --toolchain nightly --out /tmp/app-methods.json
astro-sight impact --dir /work/example --git --rust-type-evidence /tmp/app-methods.json
```

ライブラリ内の参照を検証するときは、Cargo パッケージを `--package`、そのライブラリを `--lib` で選びます。コンパイラドライバーは `[lib] name` の独自名も Cargo メタデータから取得します。スナップショットに Cargo.lock がなければ、Cargo は隔離した旧新版の中でオフラインキャッシュから依存を解決します。結果には解決した lockfile のハッシュが入ります。作業ツリーに Cargo.lock がある場合はハッシュの一致が必要です。

```bash
python tools/rust-type-evidence/prepare.py --dir /work/example --base HEAD --package model --lib --target x86_64-unknown-linux-gnu --toolchain 1.100.0 --bootstrap --compiler-driver /opt/tools/astro-sight-rustc --out /tmp/model-library.json
astro-sight impact --dir /work/example --git --rust-type-evidence /tmp/model-library.json
```

対象は、共有参照の引数からプリミティブのフィールドを読むローカル関数へ、識別子を単独の実引数として渡す位置です。コンパイラが両版で同じローカル束縛を確認し、ライブラリ全体の crate hash と THIR が一致したときに適用します。関数ポインタを渡す位置や、呼び出し先で別のユーザーコードが動く場合は通常の判定を続けます。

`context --git` と `review --git` にも同じ型情報を渡せます。`--features` で追加の Cargo feature を、`--build-input` で両版のビルドに必要な Git 管理外の無視ファイルを指定します。結果にはコンパイラ、ターゲット、feature、プロファイルと、選択した Cargo ターゲット名が表示されます。型情報の `scope` と結果の `rust_type_evidence` では、バイナリなら `binary`、ライブラリなら `library` に名前が入り、もう一方のキーは省略されます。メソッドの判定は、隔離した Git のスナップショットと指定したビルド入力に対する結果です。ビルドスクリプトが Git で無視されたファイルを読む場合は、そのファイルも `--build-input` に指定してください。基準コミット、作業ツリー、追加のビルド入力を変えたときは型情報を作り直してください。このオプションは staged 差分と外部から渡した diff には使えません。

`--compiler-driver` を省略した場合も、旧新で受け手の型と呼び出し先が一致すると確かめられるメソッドは判定できます。たとえば、ローカルの列挙型や Cargo 依存の型に対するメソッド呼び出しが該当します。

#### バイナリデータに埋もれた関数名を確かめる

1 MiB を超える非 UTF-8 データの中に、変更した関数名が別の単語の一部として現れることがあります。この部分一致だけが参照を blocking に残す理由であれば、追加のコンパイラドライバーで、その位置が旧新とも同じローカル変数やメソッドを指すかを確かめられます。確認できた位置は `low_confidence_callers` に分類します。ドライバーは各版で、型付きの関数本体 (THIR) とマクロ展開後の宣言を同じコンパイルから取得します。参照を含む関数と入れ子のクロージャ、そこから間接的に参照するローカル定義まで照合し、rustc が読み込んだ全依存クレートの識別子とハッシュも比較します。これには sysroot のクレートも含まれます。証拠に不足や相違がある位置、関数値を渡しうる位置、解決できないマクロ、変更ソースを読み込めるパスがある場合は blocking に残ります。

たとえば `let run = engine.run(input);` では、左右の `run` を別々に照合します。右辺が同じ上流クレートの `async fn` で、その Future を左辺が直接受け取ると確認できれば、両方を低確信度に分類できます。ローカルの `Drop` 実装の署名や、そこで使う関数・定数の変化が見つかったときは判定を保留します。

CLI のビルドには `mise.toml` で指定した Rust を使います。任意のドライバーは Rust 1.100.0 のコンパイラ ABI を使うため、公式の 1.100.0 ツールチェーンで astro-sight のソースからビルドします。最初に、その版のコンパイラライブラリを追加します。

```bash
rustup component add --toolchain 1.100.0 rustc-dev llvm-tools
```

Linux・macOS では、ドライバーがツールチェーンの共有ライブラリを読み込めるよう、ビルド時に検索パスを指定します。次の例はホスト向けのバイナリを解析します。

```bash
driver="$(mktemp -d)/astro-sight-driver"
syslib="$(rustup run 1.100.0 rustc --print sysroot)/lib"
hostlib="$(rustup run 1.100.0 rustc --print target-libdir)"
RUSTC_BOOTSTRAP=astro_sight_driver ASTRO_SIGHT_RUSTC_VERSION="$(rustup run 1.100.0 rustc -vV)" \
  rustup run 1.100.0 rustc --crate-name astro_sight_driver --edition=2024 -Cprefer-dynamic \
    -C "link-arg=-Wl,-rpath,$syslib" -C "link-arg=-Wl,-rpath,$hostlib" \
    tools/rust-type-evidence/driver.rs -o "$driver"
target="$(rustup run 1.100.0 rustc --print host-tuple)"
python3 tools/rust-type-evidence/prepare.py --dir /work/example --base HEAD --package app --bin app \
  --target "$target" --toolchain 1.100.0 --bootstrap --compiler-driver "$driver" --out /tmp/app-methods.json
```

Windows では PowerShell で次を実行します。`rustup run` を通すと、準備スクリプトとその子プロセスがツールチェーンの DLL を読み込めます。 長い一時パスで MSVC が依存ライブラリに `LNK1104` を返す場合は、`TEMP` と `TMP` にワークツリー外の短いディレクトリを指定してから実行してください。

```powershell
$driver = Join-Path $env:TEMP 'astro-sight-driver.exe'
$env:ASTRO_SIGHT_RUSTC_VERSION = (rustup run 1.100.0 rustc -vV) -join "`n"
$env:RUSTC_BOOTSTRAP = 'astro_sight_driver'
rustup run 1.100.0 rustc --crate-name astro_sight_driver --edition=2024 -Cprefer-dynamic tools/rust-type-evidence/driver.rs -o $driver
$target = rustup run 1.100.0 rustc --print host-tuple
rustup run 1.100.0 python tools/rust-type-evidence/prepare.py --dir C:/work/example --base HEAD --package app --bin app `
  --target $target --toolchain 1.100.0 --bootstrap --compiler-driver $driver --out "$env:TEMP/app-methods.json"
```

出力した JSON は、`impact --git`・`context --git`・`review --git` の `--rust-type-evidence` に指定します。

### C++ の内部メソッド変更

C++ のシグネチャ変更は、旧新の実 AST に対する限定した証明に通る場合だけ省く。解析ルートが実際の Git repository root と一致し、submodule でないことを求める。部分ディレクトリからの解析は外側の利用を確認できないため blocking に残す。対象は、無名 namespace 1 つの中の単純な struct 1 つ、`int`/`bool` の値フィールドと値引数、変わらない primitive 戻り型、`int main()` の直下で宣言したローカル実体への直接 dot 呼出しである。旧新それぞれの全呼出しが、その版の引数契約に boolean literal または 0〜32767 の十進整数 literal で適合することを求める。フィールド、実体の束縛、出現順の受け手一覧も旧新で一致する必要がある。無関係な Python の同名メソッドはこの証明を妨げず、通常の `refs` の出現一覧は維持する。

メソッド本体は primitive の算術・条件・代入・return に限る。`main` の追加の呼出しは、`int` フィールドを値渡しする厳密な `printf("%d\n", instance.field)` の形だけを認める。include は `<cstdio>` だけとし、ほかの `printf` の束縛や利用があれば証明しない。公開 owner、登録、型・実体・`this`・フィールドの流出、別名、メンバ関数ポインタ、継承、template、constructor、overload、属性、ほかの call/include、preprocessor の条件、parse 不完全、未証明の引数は blocking な `api.mod` に残す。証明の予算は各版 1 MiB・AST 100,000 ノード・フィールド/引数/実体それぞれ 64 件であり、超過時も API 変更を残す。さらに、base の追跡ファイルと、新側の追跡ファイル・通常の未追跡ファイルを ignore や生成物設定による絞り込みと別に確認する。対象以外の C/C++ ソースがあれば include・macro 経由を証明せず blocking に残し、既知の解析未対応 source 拡張子も、検索名の生文字列が無くても旧新とも拒否する。他ファイルの owner 型名参照は言語を問わず拒否する。member 名の他ファイル参照は、完全に解析できた Python だけを区別できる。各版の外部ファイル一覧は 256 件・一覧 1 MiB・1 ファイル 1 MiB・内容合計 8 MiB までとし、読めないファイル・不明なソース・リンクや予算超過も省略の根拠にしない。C++ 全般のソース互換性や ABI の互換性を判定するものではない。staged review は index snapshot を使う。

### JS / TS のシグネチャに依存しない参照

JS / TS / TSX のトップレベル関数について、別ファイルの同名の出現がシグネチャに依存しないと確認できれば、`modified_closed_in_diff` (`api.mod_closed`) の判定から外す。旧新とも一意なトップレベルの直接関数宣言がある変更に限り、宣言種別が変わる変更には適用しない。対象は、非 computed な `property_signature` の名前と、用途が真偽判定だけの引数である。プロパティ型は、直接書いた `boolean`・`string`・`number` などの非 callable な組み込み型、リテラル型、その union に限る。型の別名・関数型・method signature・モックのキーは除外しない。

引数の証拠には、ファイル全体が strict mode だと確認できることが必要である。static import/export 文、またはファイル先頭の正しい `"use strict"` directive prologue で確認する。動的 import、関数内の directive、class 内だけの strict mode は証拠に使わない。sloppy mode や strictness が不明な入力は、関数の外からの反射的な引数取得も否定できないため保留する。プロパティ宣言の証拠には strict mode を要求しない。

引数は単純な識別子か、object pattern 直下の shorthand に限る。同じ関数内の入れ子の closure も含め、すべての同名の用途を調べる。括弧を除き、三項演算子や `if`・`while`・`do`・`for` の条件、または前置 `!` の対象だけなら除外できる。呼び出し・値の受け渡し・返却・代入・同名の再宣言・型への言及が一つでもあれば、引数全体を未証明のまま残す。default・rest・名前を変える分割代入・constructor parameter property も対象外である。`arguments` を参照する関数も、引数への別経路を否定できないため対象外とする。

解析エラー、`with`、`eval` の手掛かり、ambient 宣言、宣言ファイルではこの証拠を使わない。識別子系のいずれかの AST kind に Unicode escape があれば、名前の同一性を推測せず保留する。API の降格には、対象関数の実呼び出しを一つ以上確認する必要がある。同じ差分で引数の個数と変更行が追随していることも確かめる。別名 import は後述の独立した証拠で判定する。単一・バッチの `refs` と dead-code の件数は変えない。

`context` と `impact` も、この証拠を持つ別ファイルの参照を `low_confidence_callers` に分ける。対象は旧新とも一意な直接関数宣言で、変更された宣言自身がトップレベル関数だと確認できるシグネチャ変更に限る。同名の変更対象にメソッドや別種の宣言が混ざれば適用しない。削除・追加・宣言種別の変更、import の位置も対象外とする。確信度フィルタを無効にした場合は使わない。直接の `impact --staged` や、review の staged snapshot を作れなかった場合も適用しない。`review --staged` が index 全体の snapshot を使う場合は、その中の参照だけで判定する。

### JavaScript・TypeScript の引用符付きプロパティ名

単一引用符または二重引用符で囲んだプロパティ名に、生の LF や CR が入るとモジュールを読み込めなくなる。他のプロパティを読む利用側も影響を受けるため、変更したプロパティを誰も読んでいなくても、`review` は変更を blocking に残す。バックスラッシュの直後の改行は有効な行継続になる。2文字のエスケープ `\n` も有効で、プロパティ名に改行文字が入る。

プロパティの宣言と角括弧による読み取りでは、エスケープを復号した後のキーを照合する。たとえば `"end\u0070oint"` を削除すると、`ob.endpoint` と `ob["end\x70oint"]` のどちらも影響を受ける。行継続はキーに文字を追加しない。静的なオブジェクトでキーの綴りだけが変わり、キーの順序と値が同じだと確認できると、`api.mod_compat` の理由は `equivalent_object_property_keys` になる。

### JavaScript・TypeScript の公開オブジェクトへの書き込み

別のモジュールで `SETTINGS.label = SETTINGS.endpoint` と代入していると、`endpoint` の初期値を変えたときに `label` の読み取り結果も変わる。宣言元が自分自身を名前空間 import して書き込んだ場合や、CommonJS の公開値を差し替えた場合も、`impact` と `review` は `label` を読む行を影響候補に残す。

### TypeScript の型で使うオブジェクトのプロパティ

公開したオブジェクトリテラルのプロパティを変えたとき、変更していないプロパティを直接読む行は情報提供に分けられる場合がある。たとえば `type Out = typeof SETTINGS.other` を戻り値型に使う関数で `SETTINGS.label` を返すと、`other` を文字列から数値に変えただけで return 文の型検査が失敗する。`as const` で値そのものが型になる場合も同様。別ファイルでも `Out` を使えるため、`impact` と `review` はファイルをまたいでこのオブジェクトを読む行を影響候補に残す。候補には型検査を通る読み取りも含まれる。

`SETTINGS.label` を未変更のメンバーとして扱うときは、読み取り位置の `SETTINGS` がどの宣言を指すかを確かめる。クラス内では同名クラスの静的プロパティを、ループ内では同名のローカル変数を読んでいることがある。名前の束縛や import 先を特定できなければ、その行を影響候補に残す。`--staged` では、読み取り側のコードと import 先の解決に index の内容を使う。

既存のプロパティ値の途中に行を足すと、削除行がない差分でも読み取り側を検索する。オブジェクトの直下に別のキーを足しただけと確かめられる場合は、従来どおり検索を省く。

### TypeScript の named import の別名

`import { format as other } from "./layout"` で取り込んだ関数に必須引数を足すと、`context` と `impact` は未修正の `other("a")` の行を `format` の影響先として報告する。`import { "format" as other }` のように公開名を引用符で囲んだ場合も同じ扱いになる。別のモジュールが `export { format as pretty } from "./layout"` として再公開しており、相対パスの解決先が一意なら、`import { pretty as other }` を経由して呼んだ行も `format` の影響先になる。

宣言と違う名前で受け取る書き方は、ほかにもある。次のどれも、使った行が影響先になる。作業ツリーと `--staged` で同じ結果になる。

| 公開の仕方 | 受け取り方と利用 |
|---|---|
| `export default function convert`、`export { convert as default }` | `import toYen from './rates'` の `toYen(1)` |
| `export { convert as toYen } from './rates'`、`export { default as toYen } from './rates'` | `import { toYen } from './index'` の `toYen(1)` |
| `export * as rates from './rates'`、`import * as rates` をしてからの `export { rates }` | `import { rates } from './index'` の `rates.convert(1)`・`rates['convert']`・`const { convert } = rates` |
| `export * from './rates'` | `import * as api from './index'` の `api.convert(1)` |
| クラスを既定で公開するか、名前を変えて再公開する | `new R(1)`・`new rates.Rates(1)`・`class X extends R` の `super(1)` |

再公開は何段でもたどる。`export *` は既定の公開を運ばないので、その先の既定の公開は数えない。取り込む先は、相対パスに拡張子と `index` を補うか、ルートの `tsconfig.json`・`jsconfig.json` の `paths` で決める。`extends` や `references` のある設定でも、書いてあるとおりのパスにファイルがあれば、それを取り込む先とみなす。

次のときは追わない。`low_confidence_callers` に入るか、出ない。

- `values.ts` の隣に `values.ios.ts` のような端末ごとの版がある
- 2 つの `export *` の先に、別々の同じ名前の宣言がある
- 名前空間を別の変数に入れてから使う (`const api = rates`)
- 構文エラーのあるファイルを通る

`import { palette as palette }` や `import { "palette" as palette }` は、公開名と手元で使う名前が同じなので、`import { palette }` と同じく宣言行を情報提供に分ける。変更したプロパティの読み取りや、引数を変えた関数の呼び出しは引き続き影響先になる。利用側の識別子が Unicode エスケープで書かれ、参照検索でその行を特定できない場合は、import 行を影響候補に残すことがある。

`export const VALUE` の型や値を変更すると、`import { VALUE as TMP } from './values'` を通して `TMP` を読む行も `VALUE` の影響先に含まれる。相対パスの再エクスポートで名前が変わっても、元の定数を特定できれば追跡する。`import type` の別名を使う `typeof TMP` も対象になる。同名の引数を読む行や `obj.TMP` のプロパティ名は、この定数の利用には数えない。

TS/TSX の一意な通常直下関数では、直接の相対 `import { total as sum } from './pricing'` を通した呼び出しも `api.mod_closed` に数えられる。解決先は変更した宣言ファイル1つに限り、競合する候補があれば証明しない。別名の全利用が同じ import に束縛される直接 call であることを求める。内側で同名の引数やローカルを宣言した利用は別束縛として除く。元の名前と別名の両方について、変更後の引数数と既存の実変更行の条件を照合する。複数行の call も扱い、`review --staged` は完全な index snapshot の中の証拠だけを使う。

再 export、type-only import、関数値の持ち出し、`typeof`、値をさらに別名へ束縛する形、未対応の call、不確定な解決は blocking に残す。さらに同じ範囲の JS/TS/TSX を監査し、元名の索引に現れない escaped identifier と module object 経由の輸送を確かめる。namespace/default import、export star、直接の require・動的 import は、別の相対ファイルへ一意に到達する場合だけ許す。無関係でも解決不能な輸送があれば閉じない。rootDirs/moduleSuffixes/extends、config の escape、読取・解析失敗、リンク、動的コードの手掛かりでも保留する。名前は ASCII の単純な識別子に限り、型メンバー変更の義務は従来の方針を維持する。

inventory はソース10,000件・1件2MiB・合計64MiB・100,000 ASTノード・100,000 walk entry に限る。別名参照の走査には別途、別名64件と100,000ノードの上限がある。config は1件1MiB、ディレクトリ10,000 entry、祖先128階層まで調べ、上限を超えれば blocking に残す。ファイルの選択は既存の ignore・生成物の方針に従い、外部利用者や任意の runtime reflection は証明しない。`refs`・dead-code の件数と通常の出現一覧は変えない。

### TypeScript の関数値の受け渡し

export した関数の明示戻り型と、その関数を受け取る interface の callback 戻り型を同じ差分で変えた場合、無変更の `execute({ clone: cloneText })` を証明して両 API 変更を `mod_closed` にできる。三者は直接 export した一意な root 宣言に限り、interface は必須の function-type property を一つだけ持ち、consumer は同じファイルの interface を唯一の必須引数として受け取る。旧新それぞれで callback への代入を照合し、producer の引数、consumer の明示戻り契約など、それ以外のヘッダは不変であることを求める。

型は void・primitive・mutable/readonly 配列に限る。consumer 本体は callback 結果を捨てる呼び出し、primitive literal の return、配列 callback 結果の `.length` を number として返す形だけを証明する。producer の直接呼び出し、受取 interface の未更新、callback の変更・抽出・外部への受け渡し、consumer の推論戻り型、未知の用途は保留する。三者の全出現と module 輸送を旧新で確認してから両方を閉じる。standalone `impact --git` も同じ差分限定証拠を使い、通常の refs と context の出現は維持する。

inventory の上限は TS/TSX 512ファイル、旧新合計8MiB、AST 100,000ノード、深さ128、候補照合2,048回である。別名/default/namespace import、再 export、動的 loader、JS・埋込 source、JSDoc、解析・読取失敗、リンク、不確定な設定 (extends/rootDirs/moduleSuffixes/paths/baseUrl) があれば証明しない。相対の import は 1 つのファイルに決まることも求める。ディレクトリに `package.json` がある場合、入口や解決先を変え得る設定が含まれていれば保留する。同じ指定子で TypeScript がほかのファイル (宣言ファイル、`proxy.js.ts` のような完全な名前、大文字小文字だけが違う名前) を読み得るときと、設定の監査が成り立たないときも同じである。観測した内部の手渡しと限定した consumer の依存を確認するもので、一般的な API 互換性や TypeScript 全体の型検査を保証しない。

### TypeScript の公開型への任意プロパティ追加

interface のメソッドを `notify?(private value: string): void` のように宣言すると、変更は blocking に残る。省略可能なプロパティの内側にあるオブジェクト型でも、プライベート名や getter・setter の引数と戻り型を確認する。追加したメンバー内のオブジェクト型では、同じ名前の getter と setter はそれぞれ1つまでとし、getter の戻り型か setter の引数型からもう一方の型を推論できることを確認する。単独の無注釈アクセサーは、暗黙の `any` を許可するプロジェクトでも blocking に残す。getter の戻り型には型述語やアサーションシグネチャを指定できない。索引署名とアクセサーを同じオブジェクト型に置いた場合や、通常のメンバーとアクセサーが同名の場合も blocking に残す。setter の分割代入では、`{name}: {name: string}` のように束縛するプロパティが引数の型に直接宣言されているか確認する。

追加したオブジェクト型に `[key: string]: number` がある場合は、同じ型内のプロパティをインデックスの値型と照合する。`value: number` は互換だが、`value: string` は blocking に残る。任意プロパティは `undefined` も考慮する。

公開した型や interface に `emphasis?: boolean` を足しても、既存の `const item: Options = { label: "a" }` は引き続き型検査を通る。一方、`keyof Options` には `"emphasis"` が加わるため、`label` だけを持つ `Record<keyof Options, number>` は必須キーが足りなくなる。キー集合の利用やモジュール拡張の互換性を確認できなければ、`review` は公開型の変更を `api.mod` に残す。型検査を通るキー集合の利用も、この判定に含まれることがある。

値を作る箇所として数えるのは、その型を注釈した `const` (`const item: Options = { label: "a" }`) と、要素の型がその型の配列 (`Options[]`・`readonly Options[]`・`Array<Options>`・`ReadonlyArray<Options>`) を注釈し、要素を省略しない配列リテラルで初期化した `const` である。どの object リテラルも、変更前の型が宣言したキーだけを持ち、spread を含まないことを求める。メンバーの無い型に最初の任意プロパティを足すと余剰プロパティの検査が始まり、キーを持つリテラルが型検査を通らなくなるので、互換にしない。関数式のプロパティ値が `this` を使う場合も、`keyof typeof this` などで追加したキーを観測できるので互換にしない。

TypeScript は、オブジェクトリテラルが大域の `Object` から受け継ぐプロパティも、追加されたプロパティと照合する。たとえば、インストール済みの型宣言が `Object` に `label: number` を足していれば、既存のリテラルに対して `label?: string` を追加する変更は互換にならない。`review` はリポジトリ内の宣言とインストール済みの型を確認する。`should` のように追加したプロパティと名前が違うメンバーは証明を妨げない。

対象はプロジェクトの配下と祖先にある `node_modules` で、ステージ済みの差分では元のチェックアウトも調べる。TypeScript のソースと宣言ファイルに加え、`allowJs` と `maxNodeModuleJsDepth` に応じて JavaScript も読む。リンクされたパッケージ、パッケージの入口、reference、import、モジュール拡張を確認し、宣言やプロパティ名、依存から到達するモジュールを決められなければ `api.mod` に残す。たとえば、走査範囲外への参照、標準以外の `typeRoots`、`preserveSymlinks`、Plug'n'Play が該当する。classic の探索を使い得る場合も、インストール済みの宣言の相対パスでない指定子が、パッケージの祖先にあるソースを指し得るため、`api.mod` に残す。ファイルを読み取れない場合や構文解析に失敗した場合、上限（エントリ100万件、読み取り1 GiB、解析64 MiB、解析するファイル1件につき8 MiB）を超えた場合も同様に扱う。

配列の型注釈では、そのファイルで `Array` / `ReadonlyArray` を束縛し直しておらず、リポジトリがそれらを大域に宣言し直していないことも確かめる。宣言ファイルの初期化子は、`skipLibCheck` で型検査されず `export as namespace` の大域から読まれ得るので、値を作る箇所に数えない。単独の object リテラルでも、JS のファイル (`.js`・`.mjs`・`.cjs`・`.jsx`) の JSDoc は、値を受けた束縛の名前も型の名前も書かずに、モジュールの型からキーの集合を観測できる (`/** @typedef {typeof import("./reader")} M */` と `Record<keyof M[keyof M], true>`、`/** @import * as M from "./reader" */` など)。TypeScript は `checkJs` が無くても、`// @ts-check` を書いたファイルや、TS のファイルが使う JS の typedef を通してこの JSDoc を型検査するので、設定によらず、解析するディレクトリのどれかの JS のファイル (ignore したファイルと隠しファイルを含み、`node_modules`・`.git` の中を除く) の JSDoc のコメント (`/** … */`) に単語の `import` か escape の `\u` があるとき、またはそれを含み得る JS のファイルを上限の中で読めない・解析できないときは、証明を見送って `api.mod` に残す。無関係なモジュールを読む JSDoc の import でも見送る。通常の `//` コメントや、`/** @type {number} */` のような import を含まない JSDoc は証明を妨げない。読み込まれる型定義と、TypeScript のプログラムに入るファイルの全体はまだ確かめられないので、配列の型注釈を使う証明は、解析するディレクトリのソースだけで閉じた TypeScript のプロジェクトに限る。次の `Pick` の証明と同じく依存を持たずコンパイラ同梱の lib だけを使い、`package.json` は直下にだけ置いて入口 (`types`・`exports` など) を持たず、配下と祖先に `node_modules` が無く、祖先に `tsconfig.json`・`jsconfig.json` が無いこと。ソースがすべて走査の対象で TS 系だけ (JS のファイルがあれば、JSDoc の `typeof import("…")` が名前を書かずに要素の型を観測し得る) で、triple-slash の指示、相対でないモジュールの指定子、TS の拡張子を書いた指定子を持たず、大文字小文字やファイルとディレクトリの違いだけのパスの組が無いこと。

リポジトリの相対の import が読むファイルも確かめる。ディレクトリへの相対の import (`"./proxy"`・`"."`・`".."`・`"./proxy/"`) を、TypeScript はそのディレクトリの `package.json` の入口 (`types`・`typings`・`main`・`typesVersions`) で解き、`moduleResolution: "node10"` では同名の JavaScript のファイル (`proxy.js` など) よりその入口を選ぶ。入口が値を作る箇所のモジュールを指すと、`(typeof M)[keyof typeof M]` は値の名前も型の名前も書かずにキー集合を観測する。そのため、ディレクトリの `package.json` に入口、読めない値や重複キー、解釈できない設定、宣言の転送に使われ得るパッケージ名と版の組があれば、変更を `api.mod` に残す。`{}` や `private`・`description` などのメタデータだけなら、一意な index に解決できる。classic になり得る設定の裸の import は、checkout の祖先のファイルを読める。祖先に候補がある場合や、staged の写しで元の探索先を確かめられない場合は保留する。同じ指定子で TypeScript が読み得るほかのファイルは、走査の対象かどうかによらず、解いたファイルと競合する。`proxy.d.ts` のような宣言ファイルと、完全な名前に拡張子を補ったもの (`moduleResolution: "node10"` は `"./proxy.js"` を `proxy.js.ts` としても読む) がそうである。大文字小文字を区別しないファイルシステムでは、大文字小文字だけが違う名前も競合する (`"./READER"` は `reader.ts` を読む)。リンクと、staged の写しが書き出さなかった要素も blocking に残す。相対 import の判定では、tsconfig / jsconfig と `references` の参照先、`extends` の継承先を読む。プロジェクト内にインストールした設定パッケージも継承先に含む。設定を読めない場合や、継承後の設定に 2 つ以上の `rootDirs` または `[""]` 以外の `moduleSuffixes` がある場合は、相対 import の解決を保留する。pnpmfile などのパッケージマネージャーのフックだけではこの判定は変わらない。staged の解析では、index のルートに設定がなく、元の checkout の祖先にある設定が効き得る場合も証明を保留する。`"./proxy/index.js"` のようにファイルを指す指定子は、従来どおり `proxy/index.ts` に解く。リポジトリの全ての利用を確かめるほかの証明 (末尾の省略可能引数の削除など) も同じ規則に従う。

これらの証明は、解析するディレクトリとその祖先の `tsconfig*.json`・`jsconfig*.json` で決まるビルドを前提にする。設定の重複したキーや、走査しない `node_modules`・`.git` を指し得るパス (glob・`${configDir}`・`typeRoots`・8.3 の別名を含む) があれば監査を作らない。`tsc -p` で別の名前の設定を選ぶビルドやコマンドラインの指定、Unicode の小文字化と違う規則で名前を同一視するファイルシステム、symlink や junction の先は確かめない。

`Pick<Entry, "name"> & { pending?: boolean }` のような型別名では、元の `Pick` と参照先の型が変わっていないことを確かめる。追加した任意のスカラープロパティが選択済みの文字列キーと重ならず、既存の利用を検証できれば互換と判定する。トップレベルの `const` に代入したアロー関数が `entry.name` を直接返す場合も扱う。パッケージ依存は TypeScript の標準ライブラリを差し替えられるため、コンパイラ同梱の `Pick` やパッケージ外の利用を確認できない場合はブロックを維持する。 自動読込される `@types` と `@typescript` の有無を、元の checkout の配下と祖先でも確認する。オブジェクトの型に依存する初期化式は、`this` を通して追加キーを観測しうるため、値を作るオブジェクトのプロパティはスカラーリテラルに限る。

### Java の型宣言

`class`、`interface`、`enum`、`record` は、本体の直前までを API 差分で比較します。注釈とコメントを除くため、`@SuppressWarnings` を足すだけでは `api.mod` に出ません。変更前後の宣言が一意に対応するときは、影響解析でも同じ宣言を比較します。注釈の下で `public` を外す変更や、別の行にある `extends` や `implements` の変更も参照元に伝わります。

Java のトップレベル型の影響先を調べるときは、完全修飾名や単一型 import で別パッケージの型を指す参照を除く。単純名については、同じパッケージの宣言、次に単独のオンデマンド import の順で、型名と同じ名前の Java ファイルにある宣言を確かめる。複数のオンデマンド import で候補が絞れないときは参照を残す。

### 同じ名前の別のメソッドと関数

`put`・`get`・`run` のような名前は、関係の無い型にもよくある。変えたか消したメソッドと同じ名前のメソッドが別の型にあっても、型がつながらなければ `api.mod`・`api.rm` を残す理由にせず、その呼び出しを `impact` の未解決の影響にも数えない。対象は TypeScript・JavaScript・Kotlin・C#・Swift・Go・PHP・Java・Ruby。`refs` の出現一覧は変わらない。

同じ名前の宣言は、次のすべてに当てはまるときに関係ないとみなす。

- 宣言した型と変えた型が、継承・実装・ミックスイン・埋め込みでつながらない。間に入る型と型の別名もたどり、両方を継承する型があればつながるとみなす。
- 継承の相手を全部読み取れる。`extends mixin(Cache)` のような式と、既定の export を取り込んだ名前の継承は読み取れない。
- TypeScript・JavaScript・Go では、クラスか構造体に書いたメソッドである。interface と、オブジェクトに直に書いたメソッドは、継承を書かなくても同じ形なら使われうる。
- TypeScript・JavaScript・PHP・Ruby では、型の名前が変えた型の名前を含まない。`Cache` に対する `FakeCache` は、代わりに渡すための型かもしれない。

直していない呼び出しは、受け手が上のような関係の無い型だと読み取れるときだけ外す。

| 言語 | 型を読み取る受け手 |
| --- | --- |
| Kotlin・C#・Swift・Java | 型を書いた変数・引数・フィールド・プロパティ、`Log()` や `new Log()` を入れた変数、キャストした値、`this`・`self`、型の名前。型の中の、受け手を書かない呼び出し |
| TypeScript・JavaScript | `new Log()` を入れたきり変えない変数と、`readonly`・`private`・`#` のフィールド、`this`、クラスの名前 |
| Go | 型を書いた変数と引数、`Log{}`・`&Log{}`・`new(Log)` を入れた変数、同じファイルに書いた構造体のフィールド |
| PHP | 型を書いた引数とプロパティ、`new Log()` を入れたきり変えない変数、`$this`、`Log::put()` |
| Ruby | クラスの中の、受け手を書かない呼び出しと `self`、`before_action :load` のように自分のメソッドの名前を渡すもの |

TypeScript の型を書いただけの変数（`log: Log`）には、同じ形の別の型の値も入るので、型を読み取ったことにしない。Ruby の、変える前から `private` のメソッドは、受け手を書いた呼び出しも外す。リポジトリに宣言の無い型（標準ライブラリの `Map` など）は、変えた型の継承元をすべてリポジトリの中でたどれるときに、関係ない型とみなす。

受け手の型が分からない呼び出しは、変えたメソッドの呼び出しとみなす。戻り値の型（`val log = makeLog()`）と、ほかのファイルに書いたフィールドの型は調べない。型は修飾を除いた名前で見分けるので、別の package にある同じ名前の型とは見分けない。

同じ名前のメソッドがほかの型にもあるときは、差分で変えた行の呼び出しも、変えた後の引数に合わなければ直したことにしない。

消したメソッドでは、残った呼び出しの引数の数も見る。消した宣言が受け付けない呼び出しは、残したオーバーロードか、別のメソッドの呼び出しである。引数の数が同じオーバーロードと、`Calc::total` のように引数を書かない参照は見分けず、`api.rm` に残す。

Go の関数は、別の package にある同じ名前の関数と、import の経路で見分ける。変えた package の経路は、`go.mod` のモジュール名とフォルダから決める。別名を付けた import と `import .` もたどり、`cmd.Run()` のような値のメソッドは関数の呼び出しに数えない。`go.mod` が無ければ見分けない。

### コンストラクタの引数の変更

`__init__` や `constructor` のような名前は、呼び出す側には現れない。そこで、コンストラクタを消すか引数の並びを変えると、変更前の引数に合う生成の呼び出しを探し、クラスの名前で影響先に挙げる。型の注釈・`isinstance`・import・継承の宣言のように、クラスを作らない参照は挙げない。

| 言語 | 比べる宣言 | 影響先に挙げる呼び出しの例 |
|---|---|---|
| Java | 明示的なコンストラクタ | `new Rates(1)`、`this(1)`、`super(1)`、書かずに行う `super()` |
| Python | `__init__` (無ければ `__new__`)、`dataclasses` から import した `@dataclass` のフィールド | `Rates(1)`、`rates.Rates(1)`、`cls(1)`、`super().__init__(1)`、`Rates.__init__(self, 1)` |
| JavaScript / TypeScript | `constructor` | `new Rates(1)`、`new ns.Rates(1)`、`super(1)` |
| PHP | `__construct` | `new Rates(1)`、`new self(1)`、`new static(1)`、`parent::__construct(1)` |
| C# | 本体に書いたコンストラクタ | `new Rates(1)`、宣言した型から決まる `new(1)`、`this(1)`、`base(1)`、書かずに行う `base()` |
| Swift | `init`、構造体のプロパティから作られる `init` | `Rates(1)`、`Rates.init(1)`、宣言した型から決まる `.init(1)`、`super.init(1)` |
| Ruby | `initialize` | `Rates.new(1)`、クラスメソッドの中の `new(1)`、`super(1)`、引数を書かない `super` |
| Kotlin | 副コンストラクタ (`constructor(...)`) | `Rates(1)`、`::Rates`、`this(1)`、`super(1)` |

C++ のコンストラクタを変えたときは、この表によらず、クラスへの参照をすべて挙げる。Kotlin と C# の見出しに書く主コンストラクタと、Java の `record` の成分は、[型の見出しの書き換え](#型の見出しの書き換え)で扱う。

#### Java 以外の言語

呼び出しに書いた引数を、変更前と変更後の宣言に当てはめ、変更後に合わなくなったものだけを挙げる。

- 末尾に省略できる引数を足す、受け取る引数の数を広げる、本体だけを直す変更は、今までの呼び出しがそのまま通るので挙げない。
- 引数を並べ替えるか途中に足し、位置で渡した値が別の引数に当たるようになった呼び出しは挙げる。
- `Rates(*args)` やスプレッド構文のように引数の数が分からない呼び出しは、合わなくなる渡し方があれば挙げる。
- TypeScript・PHP・C#・Swift・Kotlin で引数の型だけを変えたときは、関数の引数の型を変えたときと同じく挙げる。PHP では、`int` を `?int` に変えるように、前の型をすべて受ける型にしたものは挙げない。
- JavaScript の省いた引数は、変更前から省いていたなら数えない。JavaScript と PHP で、宣言より多く渡して捨てられていた引数も数えない。
- オーバーロードがあるときは、消えたか変わったものに合う呼び出しだけを調べる。

クラスが自分ではコンストラクタを書かず、同じファイルの基底から継承しているときは、基底の名前で挙げる。変更後のコンストラクタが別のファイルの基底に移るなどして読み取れなければ、変更前の引数に合う呼び出しを残す。変更したクラスの名前が現れないファイルにある、間のクラスを経た生成の呼び出しは追わない。

同じ名前の別のクラスは、import・名前空間・ファイルの中の宣言から別のものと分かれば外し、分からなければ残す。JavaScript / TypeScript で、変更したファイルを取り込んでいると確かめられない呼び出しは `low_confidence_callers` に入れる。

#### Java

明示的なコンストラクタは `symbols` ではクラスに属する `method`、API 差分では `ReportScreen.ReportScreen` のような名前で表す。削除や引数変更があると、変更前の引数の数に合う `new`、`this(...)`、`super(...)` を影響先に挙げる。サブクラスの暗黙の `super()` も引数なしの呼び出しとして扱う。可変長引数は固定部分の個数を下限とする。

旧宣言に合う呼び出しが残らなければ、削除は `api.rm_dead` に分ける。引数変更では新しい個数の呼び出しを差分内で確認できた場合に `api.mod_closed` に分ける。引数の数が同じオーバーロードの型による選択や、`ReportScreen::new` がどの宣言を指すかは推測せず、候補を残す。

### TypeScript の型への必須プロパティ追加

export した TS / TSX の interface か object 型の type alias へ、必須プロパティや引数なしの void コールバックを足した変更を扱う。その型の値を作る箇所と受け取る関数が同じ差分で追随していれば、`modified_closed_in_diff` (`api.mod_closed`) に分ける。型への参照は、それぞれ次のどれかでなければならない。

- 関数・メソッドの戻り値の型 (型注釈がちょうどその型)。すべての `return` が、後述の「証明できる値」を返すこと。async 関数は次の限定した形だけを扱い、generator は対象外
- ファイル直下の通常関数宣言の戻り値が `Row[]`・`Array<Row>`・`readonly Row[]`、または async 関数宣言の戻り値が `Promise<Row[]>`・`Promise<Array<Row>>`・`Promise<readonly Row[]>`・`Promise<Row>`。配列を返す全 `return` は、配列型の必須引数か配列 literal に対する `.map` で、引数1つの無注釈 inline arrow が証明できる値だけを返すこと。callback の式本体とブロック本体を扱い、callback と外側の関数の両方で fallthrough がないことも確かめる。`Promise<Row>` は証明できる値を直接返す形だけを扱う。receiver の別名・書き換え・持ち出し、callback 引数の書き換え、任意オブジェクトの同名メソッド、`filter`・`flatMap`・spread・型アサーション・`await` は証明しない。`Array` / `ReadonlyArray` / `Promise` の宣言・import・prototype への参照や別名への持ち出しが解析範囲内にあっても証明しない。外部コードによる prototype の変更は解決しない
- `const x: Row = <値>` と `<値> satisfies Row`。値が証明できること
- 必須追加では、非公開の `const rows: Row[] = [...]` と `readonly Row[]`・組み込み `Array<Row>` / `ReadonlyArray<Row>`、固定長タプルの配列 (`Array<[Row, string]>`・`[Row, Row][]`)。型注釈の各 `Row` に対応する全要素が証明でき、同じ束縛への書き込み・別名・持ち出し・`typeof` が無いこと。ネストした配列も8段まで扱う。配列 literal の穴・spread、可変長・省略可能なタプル、未知の初期化子は証明しない。長さの読み出しは許すが、配列のメソッド呼び出しは保留する
- ファイル直下の関数宣言の、既定値の無い必須引数 (`function label(row: Row)`)。本体でその引数へ代入せず、値を別の名前へ束縛したりオブジェクト・配列へ入れたりせず、`typeof` で型を取り出さないこと。メンバーの読み出し (`row.id`) と呼び出しへの受け渡しは妨げない。関数名で別に検索し、直接の呼び出しが 1 件以上あり、すべての参照が import・別名なしの export・その位置へ証明できる値を渡す直接の呼び出しのどれかであること
- 組み込みの `Partial<Row>` を、既定値が空 object の引数として持ち、戻り値がちょうど `Row` であるファイル直下の通常関数。追加したメンバーは入力側では省略可能なので、構築箇所と、観測した直接呼び出しで値が渡される場合の型を確認する
- 別名なしの `export { Row }`。値の名前空間の出現 (同名の変数・JSX のコンポーネント・プロパティ名) は型を指さないので数えない

証明できる値は次の 3 つ。追加した各プロパティを 1 つずつ持ち、そのプロパティが変更行にあり、値の型が追加したメンバーの型に合う object literal。ファイル直下で宣言した関数のうち、戻り値の型がちょうど対象の型であるものの呼び出し (名前空間を通した `rows.toRow()` は数えない)。型注釈がちょうど対象の型の必須引数と変数。object literal のキーに escape を含む名前 (`n\u006fte`) があれば証明しない。表記と違う名前のキーを作るためである。`__proto__: 値` はプロトタイプを決めるだけで自分のプロパティを作らないので、追加したプロパティの値として数えない (短縮形の `{ __proto__ }` は数える)。値の型は `string`・`number`・`boolean`・`bigint`・`null`・`undefined`・リテラル型 (bigint のリテラルを含む)・それらの union と配列・`any` / `unknown` で照合する。プロパティの値に使う型注釈の無い変数は、primitive のリテラルで初期化した `const` だけを型付けする。object や配列のリテラルは型が広がる (widening) ため。型注釈付きの必須引数のプロパティの読み出し (`source.tags`) は、宣言されたメンバーの型で型付けする。引数の型注釈はインラインの object 型か、同じファイルか相対 import の先のファイル直下にある interface・object 型の別名に限り、optional のメンバーには `undefined` を足す。`extends` や型引数を持つ型と、宣言したファイルに同じ名前の宣言 (宣言のマージ) や `declare` がある型は型付けしない。プロパティ以外のメンバー (index signature・getter・メソッド) を含む型、読み出すキーが重複する型、要素まで含めて `any` / `unknown` を持つメンバーも型付けしない。ほかのファイルからの拡張 (`declare module`) は、既存のプロパティの型を変えられないので調べない。optional chain・ブラケット・2 段の読み出し、`Object.prototype` から継承する名前 (`toString` など) の読み出しも型付けしない。型の名前が注釈の位置で型引数 (クラスのものを含む) やクラス式の名前に隠れるとき、引数の名前がクラス式・関数式の名前に隠れるとき、読み出すファイルか宣言したファイルに escape で綴った識別子があるときも型付けしない (文字列やコメントの escape は数えない)。束縛の解決は名前を表記のまま比べるので、escape で綴った束縛の影を見落とすためである。import の先のファイルが同じ名前を別に書き出している (再 export・`export =`・default の宣言) ときも型付けしない。プロパティの値に `satisfies` や `as const` (primitive のリテラルへのものを除く) を書くと、リテラルの型付けが変わるので証明しない。ファイルの中で `undefined` という名前を束縛し直していれば、値の `undefined` を組み込みの値とみなさない。

新しいメンバーが `reset(): void` や `readonly reset: () => void` の場合、変更行の関数リテラル、短縮メソッド、または同じファイルで束縛を証明できる関数値を確かめる。getter、型アサーション、未解決の関数参照はブロックに残る。

新しい必須プロパティには、対応する要素型の `readonly T[]` と組み込みの `ReadonlyArray<T>` も指定できる。TypeScript と同じく、`readonly T[] | undefined` の `readonly` は `T[]` だけに掛かるので、読み取り専用の配列か `undefined` として読む (タプル型は扱わない)。配列リテラルはどちらにも渡せる。読み取り専用の配列型を持つ値は、書き換え可能な配列型には渡せない。`ReadonlyArray` の別定義や拡張が見つかれば、組み込みの型としては証明しない。

必須追加では、factory が `overrides.newMember ?? []` のように既定値を埋める値も照合する。入力は組み込みの `Partial<Row>`、または明示した省略可能なプロパティを持つ型リテラルで、既定値は `{}` に限る。読み出したメンバーから null / undefined を除き、右辺の型を合わせて追加したプロパティの型と比べる。組み込みの `Partial<Row>` の入力は、既定値を並べた object literal で 1 回だけ広げる形 (`{ size: 1, tags: [], ...overrides }`) も扱う。この spread は追加したメンバーを宣言どおりの型でしか上書きしないので、追加したメンバーの明示の値を変更行と型で確かめる。明示の値は spread の前でも後ろでもよい。ほかの spread は置けず、関数がその object literal をそのまま返す場合に限る。factory は、ファイル直下の関数宣言か、ファイル直下で `const` に 1 つだけ宣言し、変数に型注釈を付けない矢印関数に限る。入力への書き込み・別名への持ち出し・本体の呼び出し・戻り値を返さない経路・未知の式、組み込み `Partial` の隠蔽・宣言の追加では証明しない。ほかの引数は単純な名前に限り、既定値は副作用の無い literal (primitive と空の `{}` / `[]`) だけを認める。引数の既定値と分割代入は本体より先に評価され、メンバーの読み出しも getter を動かして入力を書き換えうるためである。本体で `arguments` を使うとき (引数の名前を使わずに入力を書き換えうる) と、factory の関数の中に escape で綴った識別子があるときも証明しない。観測した呼び出しは、引数の省略か object literal に限り、追加した名前が存在すれば値の型を、`const` の初期化子と配列の要素まで辿って確認する。`any` / `unknown` と型アサーションを含む値は証明しない。値が名前を含み、呼び出し側のファイルに escape で綴った識別子があるときと、実引数の `__proto__: 値` (入力のプロトタイプを決め、継承した値を読ませうる) も証明しない。配列の共変性を使った書き換え (`const alias: (string | number)[] = tags` を通した `push`) は TypeScript 自体が許すので追わない。spread の形で既定値を消す `{ tags: undefined }` も、`exactOptionalPropertyTypes` が無効のときを含めてここで止まる。`??` の形と同じく、解析するディレクトリの外からの呼び出しは確かめない。`Readonly<Row>`・`Required<Row>` などの型引数や、関数自体の別の契約変更は従来の判定を保つ。

必須追加で `const x: Row = <値>` が関数・ブロック内のローカル変数なら、字句束縛がその宣言へ解決する利用だけを調べる。別ファイルや別スコープの同名の変数・引数は含めない。同じ束縛への `typeof`・別名への代入・入れ物への格納と、同一スコープの重複宣言は証明しない。内側の別束縛を受け取る関数へ渡す場合は、その値を独立に確かめる。型縮小・プロパティ削除の監査は従来の範囲を維持する。

必須追加では `const picked = makeRow(); label(picked)` も、TS/TSX の単純な const で、宣言が参照より前にあり、初期化子が明示戻り型を持つ一意なファイル直下の関数の直接呼び出しなら証明できる。関数の戻り型はちょうど対象の型でなければならず、別名なしの相対 import も既存の解決条件で確かめる。変数の利用を同じ字句束縛で監査し、`typeof`・別名への代入・格納・重複・書込みを認めない。ローカル変数と module 内の非公開な直下変数を扱い、変数の export/import、JS、script global、`let`・分割代入・alias 連鎖・型アサーション・generic/overload・明示型引数・spread・名前空間経由・async/nullable 戻り型は証明しない。括弧で包んだ呼び出しは同じ値として扱う。

必須追加は `{ ...snapshot, title }` のようなコピーも扱う。すべての spread 元が、対象の型と証明できる必須引数・変数 (上記の直接呼び出し結果の const を含む)、または対象の型を明示して返す一意な通常直下関数の直接呼び出しでなければならない。コピーされた追加プロパティに変更行は求めず、後ろの明示値で上書きする場合は、その値の型と変更行を従来どおり確かめる。最後の確実な spread が前の明示値を上書きする順序も照合する。不明な spread は前後の位置によらず保留し、`any`・`Partial` (上の factory の末尾の spread を除く)・型アサーション・generic/overload・明示型引数・spread 引数・配列/Promise の元は扱わない。computed/escape key、重複した明示追加キー、メソッドを持つコピーも保留する。

引数・変数の値を spread で格納する際の例外は、コピー先が明示した対象型の戻り値を持つ直下の通常関数か、ファイル直下で `const` に 1 つだけ宣言した型注釈の無い矢印関数の戻り値 (return と式の本体)、`const x: Row` の初期化子、または `satisfies Row` の位置に限る。その型の所属・コピー先の値・caller・束縛名の `typeof` と別名利用は、他の型参照と同様に全て確認する。無注釈のコピー用変数や入れ物は例外にしない。型縮小・プロパティ削除はこのコピーの証明を使わない。

別ファイルの参照は、別名なしの named import で、相対 specifier の解決先として存在するファイルがちょうど宣言ファイル 1 つのときだけ数える。参照元から解析 root までの `tsconfig*.json` / `jsconfig*.json` に、`extends` で継いだ設定と `references` の先の設定も含めて `rootDirs` か `moduleSuffixes` があれば証明しない。指定子が `package.json` のあるディレクトリを指すときも証明しない (TypeScript はその `types` の先へ解く)。作った値を束縛する名前 (関数・変数・`satisfies` で初期化した変数と、その値を入れた外側のオブジェクトや配列) も検索する。次のどれかがあれば証明しない。

- `typeof` の利用。`ReturnType<typeof toRow>` のように、型の名前を出さずに型を写す
- その名前の別名での import や再 export
- 値の別名への束縛や、オブジェクト・配列への格納 (`const make = toRow`・`{ toRow }`)。条件式・`&&` / `||` / `??`・カンマ式を挟む場合も含む
- 入れ物から中身を取り出して別の名前へ束縛すること (`const it = box.item`・`const [first] = list`)。識別子で書いていないキーでの分割代入 (`const { "item": picked } = box`・`{ [key]: picked }`・`{ 0: picked }`) も含む
- 名前の無い入れ物から中身を取り出す値 (`[<値> satisfies Row][0]`)。行き先を名前で追えない
- これらの名前や受け取る関数の名前を、値の添字・分割代入のキー・型の添字に文字列で書いた箇所 (`rows["toRow"]`・`(typeof rows)["toRow"]`)。名前空間オブジェクトから、名前を出さずに取り出す。`as const`・括弧・条件式・computed key (`{ ["toRow"]: make }`)・型の union (`["toRow" | "makeRow"]`) を挟む場合も含み、無関係な辞書の添字 (`labels["toRow"]`) でも止める。escape を含む文字列は解いて比べ、解けなければ同じ名前とみなす
- `.vue` などの埋め込みソースへの出現
- JS 系のファイルの JSDoc (`/** ... */`) への、型の名前やこれらの名前の出現。checkJs では JSDoc も型として検査されるが、コメントなので参照に現れない。型は `{...}` で囲まなくても読まれる。型として読まれない普通のコメントは見ない
- 必須プロパティを追加したときは、JS 系の JSDoc に単語 `import` か Unicode escape があれば blocking に残す。取り込んだモジュールの型を `M` とすると、利用側は `keyof ReturnType<M[keyof M]>` で新しいキーを取得できる。`checkJs` の設定にかかわらず、隠しファイルと ignore したソースも調べる
- escape で綴った識別子のうち、解くと型の名前やこれらの名前 (受け取る関数の名前を含む) と同じになるもの。名前の参照の検索は escape を解かないので、呼び出しや型の参照として数えられない。解けない escape は同じ名前になり得るとみなす。文字列やコメントの escape は見ない

値を作る関数・変数を default export や別名で公開している場合と、値を作るのがクラスのメンバーの場合も、利用者を名前で探せないので証明しない。クラスのメンバーの型は、クラスの型 (`Repo["find"]` や `implements Repo`) を通じて写る。変数に入れた文字列や関数に渡した文字列での取り出し (`rows[key]`・`get(rows, "toRow")`) と、コールバックとして渡したとき (`ids.map(toRow)`) に推論で伝わる型は追わない。

この種の変更では、参照の行が変更行にあることを証拠にしない。次の形の必須追加は、参照の行がすべて変わっていても blocking に残す。

- generic な宣言、`extends` や index signature のある宣言
- 引数なしの void 以外の必須メソッド、オーバーロード、call / construct signature の追加
- 上の一覧にないメンバーの型、文字列名のプロパティ
- メンバー名の衝突 (同時に足した optional メンバーとの衝突を含む)、表記で比べられない名前 (数値の `1` と `0x1`、escape)、自分自身を参照する型

ほかの位置の参照 (上の戻り値以外の `Row[]`・`Promise<Row>`・ほかの型のプロパティ型・`implements`・`as Row`・型引数・callback・メソッド・arrow 関数・optional 引数) も blocking に残す。この証明を入れる前は、参照の行がすべて変わっていれば、位置によらず閉じていた。

証明が及ぶのは、型の名前の参照と、値を作る関数・変数・入れ物の名前の参照を、上に挙げた構文の範囲で確かめるところまでである。上の限定した const の証明以外では、呼び出しの結果・引数・return を通って推論で伝わる型は追わない。たとえば `note` の型が衝突する別の型で注釈した変数に `toRow()` を代入する場合や、`const r = toRow("a")` の `typeof r` である。

### TypeScript の既存プロパティ型の縮小

ファイル直下で export した interface / object 型の type alias で、既存の必須プロパティの scalar union から型を除く変更も、限定した証明によって `api.mod_closed` にする。たとえば `string | null` から `string`、`string | undefined` から `string`、`"ready" | "done"` から `"ready"` である。型の要素を表記のまま比較し、新しい要素の集合が元の集合の真部分集合であることを求める。型全体のプロパティが単純なscalar型で、名前・宣言ヘッダ・ほかのメンバーが不変である場合だけを扱う。generic・継承・index signature・関数値や未知の型のメンバー・名前の曖昧性・optional の型変更・同時のメンバー追加・引用名や数値名の変更は証明しない。未対応の既存メンバー変更や、一意性・解析を確かめられないobject型を、参照行が変更行にあるだけで閉じない。

値を作る位置はファイル直下の通常関数の `Row` 戻り値と `const x: Row` に限り、全ての値が変更後の型に合い、対象プロパティが変更行にあることを求める。関数のfallthrough、メソッドやgetterを持つobject literal、`any`・`unknown`・型アサーション・非nullアサーションに依存する値を証明しない。明示した型注釈付きのconstも、直接の初期化子の型が注釈に合うことを確認して先行constの連鎖を16段まで確かめ、循環・後方参照・再代入可能な変数を保留する。配列のリテラルは、要素ごとに同じ連鎖を確かめる。通常の型付き引数は、その本体で再代入されていなければ注釈を使う。引数に渡されたprimitive値の由来までは追わない。配列・Promiseのproducer、`satisfies`、arrowやクラスメンバーは、この縮小の証明には含めない。

受け取る関数には明示した戻り値型を求め、型の注釈が対象型の変数・引数とproducerの直接呼出し結果を調べる。縮小対象プロパティへの代入・複合代入・update・delete・分割代入・forの代入を保留する。**縮小後の型と重ならないリテラルとの比較を保留する方針**も適用する。これは比較に対するTypeScriptの診断を再現する処理ではない。対象値を渡せるのは、同じ証明で呼出し側と本体を確かめる関数だけである。未知の呼出し、値や対象プロパティの別名への束縛、文字列キーによる利用、未証明のメンバー呼出しや戻り値の推論は保留する。既存の `typeof`・別名import/export・JSDoc等のガードも維持する。

これは全プログラムの型検査や実行時の書込みの解決ではない。型やproducerの名前が現れない推論、外部コード・reflectionによる変更、別の型として渡された値の由来は追わない。`refs` とdead-codeの出現契約は変えない。

### TypeScript のプロパティ削除

inline object 型の引数からキーを消した通常関数では、変更された呼び出しにも削除キーを渡さない証明を課す。JSX の明示属性と直接の object 引数を調べ、spread・計算キー・引用名・変数の引数・暗黙の children は未証明とする。名前付き型の削除で値の構築・利用の証明に失敗した参照も含め、これらは hook の `impacts` に残し、ファイルや呼び出し行が変わっただけでは解決済みにしない。削除キーを渡さないと証明できた呼び出しには、既存の実変更行などの閉包条件も引き続き求める。

ファイル直下で export した interface や object 型の type alias から property signature を削除した変更は、観測した値の作成箇所と利用箇所がすべて追随したと証明できれば `api.mod_closed` にする。宣言ヘッダと残るメンバーが不変で、旧新の全メンバーが一意な識別子名を持つことを求める。削除するメンバーは scalar 型に限り、必須・optional のどちらも扱う。generic・継承・index signature・対応外の型・自己参照・曖昧または解析不能な宣言・既存プロパティの型変更との混在は blocking に残す。

残るプロパティがすべて scalar 型なら、削除と同じ差分で別名の必須 scalar プロパティを足す置き換えも扱う。新しいキーごとに、変更行に型が合う値があることを確かめる。削除時と同じ参照監査で、作成箇所や利用箇所に古いキーが残っていないかを調べる。

残るメソッドシグネチャと関数型のプロパティは、引数・戻り値が単純な組み込みの型で、generic・rest・`this` 引数を持たない場合に、不変性の証明で扱う。値は外の値や receiver を読まず、式本体でリテラルだけを返す非 async のアロー関数に限る。型宣言と削除キーを除いたファイル全体のトークン列が旧新で一致し、残る必須メンバーが全て存在することも求める。実装の変更、削除キーの参照、対応外の関数値は blocking のまま残す。

値を作る箇所は、ちょうど`Row`を返す直下の通常関数と、同ファイルの`const x: Row`に限る。残る必須プロパティがあり、値の型が合うことを確かめる。追加・縮小と違い、そのプロパティが変更行にある必要はない。any・unknown・assertion・不適切な初期化子に依存する値、spread・computed key・メソッド・getterやfallthroughは保留し、先行constの初期化子を追う既存の上限付き検査を使う。consumerには明示戻り型と直接呼出しの証明を求める。型付きRowの値とproducerの直接呼出し結果も調べ、`const key = "extra"; row[key]`等の動的/文字列キー、分割代入、別名、未知の呼出しや持出しはblockingに残す。satisfies・arrowによるproducer・クラスメンバー・importしたRow定数・戻り型の推論は、この削除の証明には含めない。追加・縮小の既存契約は維持する。

残るメンバーがscalar型だけの削除では、明示した戻り型が`Row[]`・`Array<Row>`・`readonly Row[]`の一意な直下の通常関数も扱う。async関数の`Promise<Row[]>`にも対応する。returnは配列の`.map`を直接呼び、callbackはobject literalを式本体で返す形に限る。既存の配列・組み込み名の監査を通し、値の型と削除キーの不在を確かめる。callback引数を値に使えるのは、入力配列が型付きの必須引数であり、書換えや持出しがない場合だけ。

配列の利用は`toRows(...).map(label)`、Promiseは`(await toRows(...)).map(label)`に限る。生成関数の宣言と配列・Promiseの形を記録し、consumerの参照と生成結果の参照を同じ検証器で確認する。consumerは必須の`Row`引数1つと明示したprimitive/void戻り型を持つ通常関数とし、型引数・overload・async/generatorは保留する。別名・`typeof`・配列の持出し、thisArg・spread・optional chain・型引数、callbackのブロック本体、転送arrow、`.then`や非直結のawaitは扱わない。非scalarメンバーの不変証明との組合せと、追加・縮小の既存判定は広げない。

残るメンバーにscalarの配列型、`readonly T[]`、`Array<T>`、`ReadonlyArray<T>`、`Record<string, scalar>`があれば、旧新の値が変わらないことを別の証拠にする。残る型注釈のgeneric表記に現れる組み込み型名だけを監査し、同名宣言・import・別名への持出し・書換えがあれば証明しない。`Array.isArray`などの通常の値参照は許し、`T[]`と`readonly T[]`だけならこの監査は行わない。値を作る位置は一意な直下の通常関数のreturnと、直下の`const x: Row`のobject literalに限る。対象の型宣言と削除キーの項目だけを除き、ファイル全体のトークン列が旧新で一致することを求める。これにより、引数・束縛・残る全キーの値の変更も保留する。optionalなキーも、値を書いてあれば比較する。値はliteral、配列・object literal、型と束縛を確かめたproducer引数に限り、call・外側の変数・名前付き型・assertionは扱わない。引数の型はscalarか`T[]`・`readonly T[]`に限り、generic表記は保留する。新しいproducerやliteral引数、ローカルconst、map、satisfiesもこの証拠には含めない。1ファイル2MiB・100,000ノード・値の入れ子8段の上限、対応付けの失敗、同じファイルでのほかの変更でも保留する。scalarだけの経路と追加・縮小の判定は変えない。

別の走査で、削除名がプロパティ/メンバー名、objectや分割代入のキー、文字列の添字、文字列literal型に残っていないことを求める。`Pick<Row, "extra">`・`Row["extra"]`も含み、無関係なobjectや型の同名キーでもblockingに残す。通常の文字列値やコメントはキーとしないが、型を供給するJSのJSDocは保留する。生の削除名が無くてもescapeを含むファイルを解析し、escapeで書いた識別子やキーは証明しない。削除名かescapeを含む未解析の埋め込みソース、読取失敗、関係する解析失敗、keyof Row、typeof・別名や隠れたimport/exportも保留する。stagedはindex snapshotを使う。この限定検査は一般の推論・外部コード・reflectionを追わず、refs/dead-codeの出現契約も変えない。

### TypeScript の型宣言の書式

`review` は、型別名や interface の union の先頭にある `|` と交差型の先頭にある `&` を省いて比較する。たとえば `Array<| T | null>` を `Array<T | null>` に整形しても、hook は API の変更を報告しない。要素間の区切り、文字列リテラルの中身、型パラメーターの既定値は引き続き比較する。

### TypeScript の文字列 union の要素削除

ファイル直下で直接 export した、文字列 literal だけの type alias から要素を削除した変更も、観測した値の流れを証明できれば `api.mod_closed` にする。宣言ヘッダと残る要素の順序・表記を保持し、重複・escape・型引数・別名の展開・追加との混在は扱わない。対象と判断した形を証明できないときは、参照行が変更されていても blocking に残す。並べ替えだけの変更と、後述の判別 union 以外で旧側が純粋な文字列型でない変更は既存の判定に返す。旧文字列要素が失われて `string` 等の一般型になる変更も、この証明では保留する。同一パス・同名の候補だけを扱い、rename は既存判定に任せる。旧入力の上限超過や ERROR に包まれた alias など、旧宣言そのものを認識できない場合も、この追加証明は適用しない。

型の参照は、直下の `const X: Record<Mode, primitive>`、`const X: Mode[]` / `readonly Mode[]`、明示した primitive/void 戻り型を持つ関数の必須 `Mode` 引数に限る。関数は、ファイル直下の関数宣言と、ファイル直下の `const` に直接代入した矢印関数、関数の本体の直下にある同じ 2 つの形を扱う。呼び出しは字句の束縛でその関数に解決できるものだけを数え、関数の再代入・持ち出し・`arguments` の読み出し・関数名への `for` ループの書き込み、関数の中の関数名と同名の束縛 (引数とその既定値の式を含む) があれば保留する。メソッドの計算名・デコレータ・`for` の見出し・`for-of` の左辺と右辺・catch の引数・引数の型注釈と既定値に追跡中の名前があるときも、ここで使う名前の解決がそのスコープを区別しないので保留する。primitive は `string`・`number`・`boolean`・`bigint` の keyword とし、戻り型だけ `void` も扱う。ほかの引数も型付きの必須 primitive 引数に限り、optional・既定値・rest・分割代入・generic は扱わない。Record のキーは残る集合と一致し、配列の要素は残る文字列 literal だけとする。直接の相対 named import は別名なしで一意に対象へ到達する場合だけ扱う。同名の別型は束縛で区別し、解析や所属が不明なら保留する。許可した受け口と値の実利用が少なくとも1件必要で、無参照・型位置だけの利用では閉じない。

配列は単一引数の inline arrow による `.filter(...)` の連鎖と終端 `.map(...)` に限る。filter は既知の boolean consumer 呼出しか残る literal との比較、map はこの比較・既知の primitive consumer 呼出し・Record の添字読出しのいずれかを証明する。consumer 引数と添字へ入る値は、残る文字列 literal、証明済み consumer 引数、配列 callback 引数だけ。Mode の値の利用も、その呼出し・添字・既知 literal との比較・switch の判別に限る。別名・持出し・書込み・typeof/keyof・再 export・未知の引数・assertion・optional/spread/type-argument/thisArg は保留する。

補助の残存走査では、削除文字列と同じ cooked 値の string・静的 template・型 literal・property key を調べる。無関係な同一値も blocking とし、部分一致や無関係な置換付き template は妨げない。通常の JS escape と Unicode escape を解釈する。削除値が数値としても読める場合は生の名前の事前フィルタを使わず、数値・computed の静的キーを保留する。JavaScript の数値から文字列への変換は再実装しない。対象の名前や削除値を含む JSDoc・埋め込みソース・JSON も監査する。ignore・hidden・生成物の扱いは既存の参照走査にそろえる。この削除候補を認めた後の読取・解析・走査失敗、ソースを隠し得るリンク、走査上限では保留する。上限は100,000 entry・10,000ファイル・1件2MiB・合計64MiB・解析512ファイル・100,000 ASTノード。解析数とノード数は同一の API 変更検出全体で共有する。

相対 import の解決前には、caller の論理上・実体上の祖先をファイルシステムの root まで監査する。ignore に関係なく tsconfig / jsconfig の解決設定を読み、不明な設定・project references・読取失敗は保留する。directory import の先に package.json がある場合も保留する。候補列挙より先に解決され得る別ソースも監査する。明示した宣言ファイルより優先される実装ソースや、古い解決方式の JS suffix に付く宣言・directory entry も含む。config の entry・読取量・深さにも共有上限を設ける。祖先でない config をコマンドラインで指定した場合や、外部 bundler 独自の platform suffix などの解決規則は証明対象外とする。

`createRequire`・member の `require`・`require.context`・`import.meta.glob` 等の既知loaderも保留する。JSX の HTML entity は補助走査で復元せず、対象型の JSX 利用は未対応として保留する。生成物として選択から外れたソースや、任意の loader 別名・動的な名前合成は証明対象に含めない。

保証は観測範囲内の限定した静的な流れまで。外部利用者・runtime データ・reflection は証明しない。Record 定数の `const_value` と strict const の方針、standalone impact・refs・dead-code の出現契約は変えない。

### TypeScript の文字列 union の要素追加

同じ形式の type alias に要素を足した場合、観測した利用箇所が追加後の全要素に対応していれば `api.mod_closed` にする。宣言ヘッダと既存要素の順序・表記は旧新で一致することを求める。ソースの選択方法、import の解決、解析の上限は削除の証明と共通で、staged review では index snapshot を読む。

型を指定した関数引数の `switch` は、要素ごとに一つの `case` があり、それぞれ宣言した primitive 型の値を返す場合に扱う。`default` での `const exhaustive: never = value; return exhaustive;` も網羅性検査として扱う。`Record<Alias, primitive>` の型注釈または `satisfies Record<Alias, primitive>` がある直下の `const` には、全要素と一致する静的キーと、宣言した型の literal 値が必要。case やキーの不足、所属判定、型アサーション、対象ファイルでの型検査の抑制、値の流れが分からない利用は blocking に残す。

戻り型が `Alias[]` の関数は、literal 配列を返す形か、既知の要素を `.push()` で加えたローカルの `const` 配列を返す形を扱う。push は型付きの primitive 引数と literal の比較で条件付きにできる。呼び出し側にも推論で広がった型が伝わるため、観測した生成関数の参照は、宣言・別名なしの import とローカルの export、直接の呼び出しに限る。呼び出しの結果は、直接の `.length` の読み出しか、引数 1 つのコールバックによる `.filter(...)` の連鎖と最後の `.map(...)` にだけ使える。最後の `.map(...)` には、引数で証明済みの読む関数を呼ぶ・証明済みの Record を引く・literal と比べる矢印関数か、引数が 1 つの証明済みの読む関数をそのまま渡す (`filter` と `map` に thisArg は渡さない)。`filter` のコールバックは引数と literal を比較してよいが、読む関数には全要素の case を求める。読む関数をほかの場所で値として渡せば保留する。標準の配列の動作を前提にする。

引数が1つで、その任意プロパティの型が対象の union なら、`switch (shuttle.pattern)` も検査する。プロパティを宣言した interface が一意に特定でき、すべての文字列リテラルと組み込みの `undefined` にそれぞれ primitive 値を返す case が必要になる。case の欠落、`default` での代替、追跡できない interface の利用は blocking に残す。

### TypeScript の判別 union の要素削除

object 型リテラルの union も、全要素で一意な文字列リテラルを持つ共通の判別プロパティが1つなら、純粋な要素削除を証明する。残る要素の順序・型のトークン列・宣言ヘッダを保持し、必須プロパティだけを扱う。payload の型は primitive keyword または string/number/boolean/bigint のリテラルに限る。型の escape・重複・曖昧な判別名・optional・名前付き型やネストした型、256要素を超える入力は証明しない。

受け口は、上記と同じ関数の必須引数に限る。渡す値は残る要素に合う object literal か証明済み引数だけで、全プロパティの有無と値の型を確認する。判別プロパティの直接の読み出しによる比較・switch と、既知の consumer への受け渡しを扱う。配列・Record・payload の利用・computed access・別名・持ち出し・書き込み・assertion は保留する。補助走査は文字列 union と共有し、削除した判別値が比較・case・値の構築などに残れば blocking を保つ。通常・hook・staged に同じ証明を適用する。

### 関数の見出しの書き換え

関数やメソッドの見出しを書き換えても、呼び出し方と戻り値が変わらなければ、`impact` の未解決の影響と `review` の `api.mod` には出ない。折り返し、空白、コメント、末尾のカンマ、`{` の位置、修飾子の順だけの変更が当たる。宣言と同じ行に書いた本体だけの変更（Kotlin と C# の式の本体や、Ruby の endless def を含む）も出ない。変えた宣言は、これまでどおり `affected_symbols` に残る。

次の書き換えも、呼び出し方を変えないとみなす。

| 書き換え | 言語 |
| --- | --- |
| 呼び出す側が書けない引数の名前 | TypeScript・JavaScript・Go・Java・C・C++・Zig・Rust、Ruby の位置引数、Swift の内側の名前 |
| 同じ型の引数をまとめる書き方（`a, b int`）と、受け手・戻り値の名前 | Go |
| 書かないときと同じ公開範囲 | TypeScript・Kotlin・PHP の `public`、C# の `private`、Swift の `internal`、Java と C# のインターフェースの `public` |
| 呼び出しに効かない修飾子 | Java の `synchronized`・`strictfp` と引数の `final`、TypeScript と C++ の `override`、C と C++ の値で渡す組み込み型の引数の `const` |
| 呼び出しに効かない注釈と属性 | 下の一覧 |

付け外ししても出さない注釈と属性は次のとおり。

- Java: `@SuppressWarnings`・`@Override`
- Kotlin: `@Suppress`
- C#: 最適化を指定する `[MethodImpl]`、`[SuppressMessage]`・`[ExcludeFromCodeCoverage]`・`[DebuggerStepThrough]`・`[DebuggerHidden]`・`[DebuggerNonUserCode]`
- PHP: `#[\Override]`・`#[\ReturnTypeWillChange]`・`#[\SensitiveParameter]`
- Swift: `@inlinable`・`@inline(…)`
- C・C++: `[[maybe_unused]]`

Swift の `@discardableResult` と Java の `@SafeVarargs` は、呼び出す側の警告を止めるので、足したときだけ出さない。外すと警告が出るので、変更として出す。`@Deprecated`・`[Obsolete]`・`#[\Deprecated]`・`[[nodiscard]]`・`[[deprecated]]`・`@available(*, deprecated)` のように、呼び出す側に警告を出すものも、変更として出す。警告をエラーにするビルドでは、呼び出しが通らなくなるため。

ほかの違いは、すべて契約の変更として出す。引数の数・並び・型・既定値・可変長・参照渡し、戻り値、型引数、`throws`、`static`・`async`・`abstract`・`final` などの修飾子と、上に無い注釈・デコレーターが入る。Python・Kotlin・C#・PHP の引数の名前、Ruby のキーワード引数、Swift の外側のラベル、JavaScript の分割代入のキーは、呼び出す側が書くので比べる。C++ の `noexcept` は関数の型とオーバーライドの条件を変え、後置の戻り値の型は型の名前を探す範囲を変えるので、どちらも比べる。

TypeScript の関数や Kotlin の `= a * 2` のように、戻り値の型を書かない関数では、本体が型を決める。見出しと一緒に本体も変えたときは、引数の名前を付け替えただけなら出さず、ほかは出す。

契約が同じだと確かめられないときも、変更として出す。

- 旧新のどちらかのファイルに構文エラーがある。ファイルのパスも変えた。
- 同じ名前の宣言を足したか消した。同じ名前のメソッドがいくつかあれば、囲む型と並ぶ順で対応づける。
- 見出しに書いた型の import・別名・宣言を同時に変えた。`#include` や `import a.*` のように名前を書かない import は、足しただけでも指す先が変わりうるので、見出しに型の名前があれば出す。
- 上に無い注釈の付いた関数で、引数の名前を変えた。`@RequestParam` のように、引数の名前を使う注釈があるため。

### 型の見出しの書き換え

クラス・構造体・enum・インターフェースなどの宣言も、文字列ではなく部品で比べる。部品は、種類と名前、修飾子、注釈、型引数、主コンストラクタの引数、基底、`where` などの制約である。折り返し、空白、コメント、末尾のカンマ、`{` の位置だけの変更は、`impact` の未解決の影響と `review` の `api.mod` に出ない。2 行目より後ろに書いた引数や基底の変更は、1 行に書いたときと同じに出る。`review` の `old_signature` と `new_signature` には、見出しの全体を 1 行にして載せる。

Go の型別名は、等号と右辺全体を含めて字句を比べる。`type Loaves = int` の空白を増やしても報告しない。`int` を `string` に変えたり、等号を外して型定義に変えたりした場合は報告する。構造体タグの中の空白や、改行によるフィールドの区切りも区別する。

| 変更 | 扱い |
| --- | --- |
| 主コンストラクタの引数の既定値、基底に渡す式、型引数の名前。型に足した注釈（C# の `[Obsolete]` のように、使う側に警告を出すものを除く） | 出さない |
| 基底やインターフェースを足す、`final`・`abstract` を外す、`open`・`public` を足す、主コンストラクタの末尾に省略できる引数を足す（C# の `record` で従来の分解ができなくなる場合を除く） | `api.mod_compat`。影響には出さない |
| 主コンストラクタの引数を変える（Kotlin・C#、Java の `record` の成分） | 引数の合わなくなる `Rate(1)`・`new Rate(1)` と、C# の `record` で個数の合わなくなる分解を影響に出す。残っていなければ `api.mod_closed`。型の名前だけを使う行は出さない |
| 基底を外すか変える、型引数・種類・制約を変える、公開範囲を狭める | `api.mod`。型を使う行をすべて影響に出す |

C# の位置指定 `record` に引数を足すと、省略できる引数でも、自動生成される `Deconstruct` の出力が増える。`var p = new Pixel(3, 5, 1);` に直しても、`var (x, y) = p;` が残れば、その行を影響に出し、`review` は `api.mod` にする。`var (x, y, _) = p;` に直すか、元と同じ型の `out` 引数を同じ順に並べた `public void Deconstruct` を本体に書けば、その分解は出さない。分解する値の型は、同じファイルの宣言や `new` から読み取れる範囲で確かめる。

分解の確認には、`item is Pixel(var x, var y)` や `switch` の位置パターン、`Pixel[]` を列挙する `foreach (var (x, y) in pixels)`、`p?.Deconstruct(out var x, out var y)` も含む。`foreach` では配列の要素型が分かる場合に限る。分解が有効な場合も、公開 API の変更は別に判定する。

元の位置指定プロパティの名前と型を保ったまま引数を末尾に足した場合、従来の分解を拡張メソッドで補えることがある。`record` と同じファイル・同じ名前空間に公開の拡張メソッドが一つあり、受け手と `out` 引数の組み込み型が一致すれば、同じ名前空間からの分解を影響先から外す。別ファイルの候補だけでは、同じプロジェクトで使えると判断しない。

Rust と TypeScript では、書き方だけの変更かどうかだけをこの方法で見分け、中身の変更は公開の形で比べる。

壊れるかどうかを決められない変更は、宣言の先頭の行が変わったときだけ出す。インターフェースに基底を足した、型の注釈を外した、展開しないマクロのために見出しを読み取れない、といったものが当たる。

### 末尾に省略できる引数を足した変更

関数の末尾に省略できる引数を足しただけなら、足した引数に届かない呼び出しは、直さなくてもそのまま動く。そうと言い切れる行は `informational_callers` に入れて止めない。リポジトリの中の使い方がどれもそうなら、API の差分は `api.mod_compat`（`trailing_optional_params`）にする。

言い切るのは、変更前の引数の数までの実引数をそのまま並べた、直接の呼び出しだけにする。1 つでもほかの使い方が残っていれば `api.mod` に残し、その行だけを影響に出す。

| 言語 | 影響に残す使い方 |
| --- | --- |
| 共通 | 関数を値として渡す（`run(convert)`・`::convert`・`&convert`・`method(:convert)`）、引数の展開（`convert(...xs)`・`convert(*xs)`）、別名の import |
| JavaScript | 変更前より多い実引数（`convert(1, 2)`）。余った実引数は黙って捨てられていたので、足した引数に入る |
| Ruby | 名前で渡す引数を初めて足したときの、`convert(a: 1)` のような波かっこの無いハッシュ |
| Kotlin・Swift | 末尾のラムダとクロージャ、同じ名前の関数の多重定義、Java からの呼び出し |
| C# | 式だけのラムダとクエリ式の中の呼び出し（式木では、引数の省略がエラーになる） |
| C++ | ヘッダーの宣言と定義が分かれている関数、同じ名前の関数の多重定義 |

- 引数の並びのほか（修飾子・型引数・戻り値の型）も変えたときと、変更前に残りの引数をまとめて受け取る引数（`...rest`・`*rest`・`vararg` など）があるときは、これまでどおりすべての呼び出しを出す。
- 別の宣言が代わりになりうるメソッド（Kotlin の `open`・`override`、C# の `virtual`、Swift のプロトコルの要件、C++ の `virtual` など）も、すべての呼び出しを出す。引数を足すと、子の型の宣言が合わなくなる。
- 同じ差分の別の所で、同じ名前の宣言も変えたか消したときは、すべての呼び出しを影響に出す。参照は名前で探すので、どちらの呼び出しかを決められない。構文を読めないソースを変えた差分でも同じ。
- 見出しに書いた型の宣言を同じ差分で変えたときも、すべての呼び出しを影響に出す（`type Label = string` を `number` に変えた `convert(value: Label)` など）。同じファイルの中では、型の宣言に書いた別の型もたどる。
- Kotlin で戻り値の型を書かずに `= 式` とした関数は、本体を変えると戻り値の型が変わりうるので、この扱いをしない。
- TypeScript は宣言だけで互換とする。ただし、`rows.map(convert)` のように、足した引数に値を渡す標準のメソッドへ関数を渡した行があれば `api.mod` に残し、その行を影響に出す。`map`・`forEach`・`filter`・`some`・`every`・`find` の類・`flatMap`・`reduce`・`sort`・`Array.from`・`replace` を見る。`register(convert)` のように、渡す引数の数が分からない利用では止めない。
- Python は、余った実引数が必ず `TypeError` になるので、値として渡す利用があっても、宣言だけで互換とする。
- PHP は、`array_walk($rows, 'convert')` のように関数を文字列で指せるので、この扱いをしない。
- ソースの互換だけを調べる。組み立て直さない利用者（Kotlin の JVM バイトコード、C# のアセンブリ、C++ の共有ライブラリーなど）の互換は調べない。関数を文字列やリフレクションで呼ぶ利用も見えない。

### Rust の引数パターン

Rust の型付き通常引数では、名前や分解パターンだけを変えても呼び出し方は変わりません。`fn double(_n: i32)` → `fn double(n: i32)` や、同じタプル型の分解パターンの名前変更は、新旧の宣言と import 環境を確認できれば `api.mod` と関数シグネチャの影響から外します。本体を同時に変更した場合も対象です。表示用のシグネチャには引数名を残します。

型・数・順序・戻り値・receiver・ジェネリクス・境界・ライフタイム・修飾子・ABI・可視性・外側の宣言ヘッダ・許可した属性の値は引き続き比較します。限定した組み込み属性の許可リストに含まれない属性、`cfg_attr`、`unsafe(...)` 属性、引数属性、ヘッダ内のマクロ、解析エラー、曖昧な宣言があれば従来の判定を保ちます。別ファイルの `mod` 宣言の属性と外部マクロの展開は解決しません。型名は構文上の表記で比較し、同時に変更したローカルな型定義や推移的な型エイリアスの実体までは解決しません。

この証明の対象は関数項目です。容器は従来の規則で判定するため、1 行で書いた trait は trait 自体の `api.mod` が残り、impl owner の影響も残る場合があります。`refs` と dead-code の出現件数は変わりません。

### Python の import 束縛

変更した関数と同名の参照でも、別のファイルの関数を指すと分かれば影響から除外する。対象は、モジュール直下の無条件の import 文で取り込んだ次の形。

| 取り込み方 | 参照 |
|---|---|
| `from .receipt import total`、`from shop.receipt import total` | `total(lines)` |
| `from . import receipt`、`from shop import receipt`、`import receipt` | `receipt.total(lines)` |
| `import shop.receipt` | `shop.receipt.total(lines)` |

モジュールは `import shop.receipt as r` のように別名で取り込んでもよい。`from shop.receipt import total as t` のような関数の別名は、この証明では扱わない。

除外するのは、次の条件をすべて満たす参照に限る。

- モジュール名を workspace 内の 1 つのファイルへ解決できる。
- そのファイルが、無装飾の関数をモジュール直下で 1 回だけ直接定義している。
- 呼び出す側で、関数かモジュールの名前を束縛しているのがその import 文だけで、参照がそれより後にある。`import shop.receipt` と `import shop.ledger` は同じ `shop` を束縛するので、両方あってもよい。
- モジュールの属性として読む形では、そのモジュールか親のパッケージを、同じファイルの中で値として渡す（`configure(receipt)`）、属性へ代入する（`receipt.total = other`）、関数や `if` の中で別に import する、のどれもしていない。

参照は、関数・メソッド・lambda・内包表記の中にあってもよい。型の位置、import 文の中、クラスの本体で直に評価する位置（メソッドの引数の既定値・デコレータ・注釈を含む）、クラスの中の `__x` のように名前が変換される識別子は証明しない。パッケージの `__init__.py` では、変数と同じ名前の子のモジュールがあるとき、その変数を受け手にした属性も証明しない。子のモジュールがどこかで import されると、変数がそのモジュールに置き換わる。

変更した関数そのものを指す参照、型スタブ `.pyi` の変更、import 文に現れる名前は、この証明で除外しない。`refs` の出現一覧と dead-code の参照件数も変えない。

相対 import は、参照するファイルの位置から解決する。staged の解析で、index の symlink か submodule が同じ名前のモジュールになりうるときは解決しない。

絶対 import は、そのモジュール名で読まれうるファイルが workspace の中に 1 つだけのときに解決する。どのディレクトリが `sys.path` に入っていても、workspace の中から読まれるならそのファイルになるからで、root や `src` の直下に限らない（[理由と見送った案](adr/0001-python-module-resolution.md)）。`import shop.receipt` なら、パスの末尾が `shop/receipt.py` か `shop/receipt/__init__.py` に一致するファイルを数える。ファイルは `refs` と同じ ignore・隠しファイルの規則で探し、差分で変えたファイルと、消した・移したファイルの元のパスは、そこに見つからなくても数える。

次のどれかに当たれば、絶対 import は解決せず、参照を影響に残す。

- 同じ名前の拡張モジュール・バイトコード・スタブ（`.so`・`.pyd`・`.pyc`・`.pyi`・`.pyw`）、大文字小文字だけが違うファイル、モジュール名のどれかと同じ名前の symlink がある。
- 途中のパッケージに `__init__.py` が無い（namespace package）。または、workspace のどこかに、途中のパッケージと同じ名前の `.py` か、作用のある `__init__.py` がある。`__init__.py` に書いてよいのは、コメント・通常の文字列リテラル・`pass` だけで、これは相対 import でも同じ。
- 参照するファイルと同じディレクトリに、先頭の名前を持つ別のモジュールかディレクトリがある。スクリプトとして実行すると、そちらを先に読む。
- `pyproject.toml`・`setup.cfg`・`setup.py` のどれかが、`package_dir` や `force-include` などでパッケージのディレクトリを付け替えうる。ただし、同じファイル名がほかに無く、その設定にモジュール名の末尾も現れなければ、付け替えても別のファイルにはならないので解決する。
- 参照するファイルが `sys.path`・`sys.modules`・import hook を使う。`sys.argv` や `sys.exit()` は妨げない。
- workspace の項目が 200,000 件を超える。staged の解析では、index に submodule がある場合も含む。

取り込んだモジュールが workspace の外のものだと証明できるときも、参照を影響から除外する。`from subprocess import total` の `total(lines)`、`import os` の `os.path.total(lines)`、値として渡す `map(subprocess.total, lines)` のどれでもよい。束縛の条件は上と同じで、さらに次をすべて求める。

- そのモジュールとして読まれうるファイルも、途中のパッケージも、`total` という名前の子のモジュールも、workspace のどこにも無い。標準ライブラリの名前でも、同じ名前のファイルがあれば残す。数えるファイルは絶対 import の解決と同じ。候補が 1 つも無いので、参照するファイルが `sys.path` に何を足していても妨げない。
- 標準ライブラリのほかは、モジュール名の末尾と同じ名前のモジュールやフォルダも無い。`server/invoice.py` を、配備先でフォルダの名前を変えて `app.invoice` として読むことがある。
- モジュールが `builtins` ではなく、参照するファイルが `sys.modules` や import hook を使わない。

`from flask import current_app` の `current_app` や `sys.stdout` のように、モジュールとは限らない値の属性 (`current_app.total(lines)`) は、変えたのがモジュール直下の関数だけなら除外し、メソッドなら残す。値が workspace のクラスのオブジェクトでありうるからである。`import` 文に書いたモジュールと `os.path` は、モジュールと分かる。

絶対 import・モジュールの属性・workspace の外のモジュールの証明は、参照を作業ツリーから読む `context --staged`・`impact --staged` では使わない。`review --staged` は index のスナップショットの中で使う。

再束縛、重複 import、star import、動的な名前空間操作（`__dict__` や frame の名前空間へのアクセスを含む）、解析失敗、モジュールの `__getattr__` があれば証明しない。別ファイルからの任意の実行時差し替え、独自 import hook、文字列による monkey patch はこの静的な証明の対象外。ファイルの一覧と、package・定義元の証拠は1回の解析内で再利用し、次の問い合わせには持ち越さない。変更シンボルと無関係な import 名は解決しない。

再束縛かどうかは、対象の関数かモジュールと同じ名前を束縛するかで決める。import 文が束縛するのは、`import shop.receipt` なら `shop`、`from invoice import total as invoice_total` なら `invoice_total` だけになる。代入・import・引数のほかに、代入式 `(size := len(lines))` と `match` の `case`、Python 2 の `except Error, name:` も調べる。引数の既定値は名前を読むだけなので数えない。`case` のパターンでは、クラス名やキーワードも含めて、書かれた名前をすべて束縛として数える。`list[str]` のような添字付きの型注釈は名前を束縛しないので、証明を妨げない。型引数の宣言（`def first[T](...)`、`class Box[T]`）、`type` 文、Python 2 の `exec` 文のどれかがあるファイルは証明しない。

`exec`・`eval`・`globals`・`locals`・`vars` は、属性（`model.eval()`）、キーワード引数（`train(eval=True)`）、関数やクラスの宣言（`def eval(self)`）の名前としてだけ現れるなら、名前空間の操作に数えない。同じファイルに `builtins`・`__builtin__`・`import_module` のどれかの名前もあれば、組み込み関数そのものを属性として呼べるので証明しない。`setattr` と `__import__` は属性でも、`__builtins__` はどこに現れても、そのファイルでは証明しない。

### Python の省略可能引数の削除

無装飾で一意なモジュール直下関数から、省略可能なキーワード専用引数、または末尾の既定値付き位置引数だけを削除した変更は、`api.mod_closed` として扱える。残存引数の順序・位置/keyword-only 区分・型注釈・既定値と、残りのヘッダを保持する。変更後の全観測参照が、新しい引数契約に適合する直接呼び出し・宣言・宣言元へ解決した別名なしの absolute import であることと、直接呼び出しが1件以上あることを求める。呼び出しの行が差分に含まれる必要はない。同じ名前の関数を自分で定義し、その直接の呼び出しだけを書いたファイルは、関係ないものとして数えない。hook の `impacts` は blocking にせず、通常の impact と refs の出現一覧は保持する。

別名・module 輸送・再 export・関数値・曖昧な束縛・動的名前空間・非 ASCII 識別子・可変長/位置専用引数・解析失敗は保留する。参照走査と同じ ignore/hidden 範囲を監査し、他言語/未対応ソース・リンク/junction・読取/走査失敗、512ソース・1件2MiB・合計8MiB・100,000ノード/entry・128階層の上限でも証明しない。staged review は index snapshot で確かめる。解析したリポジトリ内の呼び出しについての証拠であり、外部利用者や任意の runtime reflection は保証しない。

### Python の戻り値の注釈だけの変更

一意なモジュール直下の関数かメソッドで、戻り値の注釈だけを変えた変更 (`def entry():` から `def entry() -> int:`) では、呼び出し側は呼び出しの文 (`result = entry()`) を残し、結果を使う文を直すことが多い。このとき git diff は、変えていない呼び出しの行を旧版の別の場所 (書き換えたテスト関数など) にある同じ文字列の行と対応付けて、context 行にすることがある。そうした呼び出しも、結果の利用がすべて新しい型に合っていれば `api.mod_closed` に数える。

- 旧新の定義で、名前・`async`・型引数・引数・デコレータ (シグネチャに載る束縛デコレータに限らず全部) が同じで、戻り値の注釈だけが違う。新しい注釈は `int`・`float`・`str`・`bytes`・`bool`・`None` のどれかで、モジュールのどこにもその名前の束縛 (代入・star import を含む import・定義・引数・パターン) が無く、関数の本体に `yield` が無い。
- 呼び出し (`async def` なら `await` した呼び出し) が、関数の本体にある単純代入 `v = entry()` の右辺そのもの。
- その関数の中の、代入より後の `v` の読み取りがどれも次のどちらか。1 つは、`assert`・`if`・`elif`・`while` の条件そのものになる、新しい型のリテラルとの比較 (`==` と `!=`、数値・文字列・bytes の大小、`None`・`True`・`False` に限る `is`、`v` を左に置いてリテラルの tuple・list・set と比べる `in`)。もう 1 つは `assert` の message の中の読み取り。比較が 1 つ以上要る。
- それらの文が、呼び出し側のファイルの旧版のどの文とも一致しない (コメントを除いたトークン列で比べる)。改名・コピー・切り出しで旧版と同じ比較を持ち越しただけなら、証拠にしない。

再代入・別名・呼び出しや `return` への受け渡し・入れ子のスコープ・`locals()`・`vars()`・`globals()`・`eval()`・`exec()`・モジュール直下やクラス直下の代入・解析エラー・旧版を読めないときは、変更行で見る従来の判定のまま。引数の変更は、注釈だけの変更でも呼び出しそのものの追随が要る。staged review は index snapshot で確かめる。証明するのは、比較を新しい型に合わせて書き換えたことで、比較が成り立つことではない。

### Python の同名直下関数と属性代入

`total = globals()["total"]` で import 済みの関数を取り出した場合、その後の `total(1)` は変更した関数の呼び出し元に残る。名前空間へのアクセスが別名の代入を経由する場合も調べる。代入先の名前は書き込みとして扱い、通常のローカル関数の呼び出しには従来のスコープ判定を適用する。

参照ファイルの直下で直接定義された、無装飾で一意な通常関数も、宣言後の裸の参照の所有元として証明する。再束縛、重複・条件付き定義、decorator、動的な名前空間操作があれば保留する。再束縛と名前空間操作の条件、証明しない位置は、[import の証明](#python-の-import-束縛)と同じ。

変更対象が旧新とも通常のモジュール直下関数と証明できる場合は、属性への単純代入の左辺の属性名を caller から外す。属性呼び出し、関数値、複合代入、右辺の実参照、method/property の変更は従来の扱いを維持する。参照を作業ツリーから読む `context --staged`・`impact --staged` ではこの2種の証拠を適用しない。`review --staged` は index のスナップショット内で適用できる。`refs` の出現一覧と dead-code の件数は変えない。

#### Python の同名の変数と引数の名前

変えた関数と同じ綴りでも、次の名前は関数を指さないので影響から外す。

- 呼び出しの引数の名前（`render(total=n)` の `total`）。`render(total=total)` の右側の値は、変数として扱う。モジュールの属性を差し替える `patch.multiple(invoice, total=fake)` の名前は残す。
- 変えた関数を import していないファイルの、そのファイル自身の変数。名前を束縛する位置（`total = 0`、`for total in rows`、クラスの中の `total: int`）と、束縛した変数を読む位置（`print(total)`）の両方を外す。

外すのは、変えたファイルで、その名前の変更がモジュール直下の関数だけのときに限る。同じ名前のメソッドやクラスの変数も変えたときは、`Row(total=1)` の `total` がそれを指しうるので残す。変えたファイルに同じ名前の束縛がほかにもあり、差分がクラスに触れているときも、クラスの変数の変更を見分けられないので残す。型スタブ（`.pyi`）の関数を変えたときと、構文エラーのあるファイルの名前も残す。

変数は、変えた関数を値に持つことがある。次のどれかに当たれば残す。

- ファイルのどこかで、その名前を import している。関数や `if` の中の import、`from invoice import total as t`、`import *`、ノートブックの `%run` も数える。
- 名前空間を動的に操作する。条件は [import の証明](#python-の-import-束縛)と同じ。
- 変数を呼び出す（`total(1)`）か、デコレータに使う（`@total`）。
- 変数を読む位置で、同じ名前の属性の値をファイルのどこかで使っている（`total = invoice.total`）。属性を呼び出すだけ（`total = cart.total()`）なら数えない。`getattr(invoice, name)` や `attrgetter` のように、実行時に決まる名前で属性を引くファイルでも残す。
- 変数を読む位置から見える束縛が、ファイルの中に無い。実行する側が、名前を足してから動かすことがある。`open` のような組み込みの名前は、呼び出しも含めて外す。

別のモジュールが違う名前で渡した関数（`total = plugins.HANDLER`）は、名前からは分からないので追わない。参照を作業ツリーから読む `context --staged`・`impact --staged` では、この証拠を適用しない。

### Python の関数の変更と同名の別の定義

モジュール直下の関数の引数を変え、呼び出しも同じ差分で直した変更は、ほかのファイルに同じ名前の定義があっても `api.mod_closed` に数えられる。次の定義と参照は変えた関数のものではないので、直していなくてよい。

- 参照のあるファイルで定義した別の関数か、import した別の関数を指す名前と、別のモジュールの属性（`import receipt` の後の `receipt.total(lines)`）。証明の条件は[Python の import 束縛](#python-の-import-束縛)と[Python の同名直下関数と属性代入](#python-の同名直下関数と属性代入)のとおり
- 関数の中で定義した同名の関数、関数のローカル変数と引数
- ほかのファイルにある、呼び出しの引数の名前（`render(total=n)`）と、変えた関数を import していないファイル自身の変数・クラスの変数。変数を残す条件は[Python の同名の変数と引数の名前](#python-の同名の変数と引数の名前)のとおり
- 文字列リテラルのメソッドと、外部モジュールの属性（`numpy.total(a)`）
- Python の定義を識別子で指せない言語の定義と参照（Rust の `fn total`、JavaScript の `cart.total(1)`）

ほかの参照は変えた関数の呼び出しかもしれないので、どれも同じ差分の変更行にあり、新しい引数に合うことを求める。`from invoice import total` や `from invoice import *` の後の `total(lines)`、受け手の分からない `backend.total(x)`、代入の `invoice.total = fake` のどれかが元のまま残っていれば、`api.mod` のまま blocking にする。

同じ名前の Python の関数・クラス・メソッドがほかにもあるときは、直した呼び出しがそちらのものかもしれない。そこで、変えた関数のものと証明できる呼び出しが 1 件以上直っていることも求める。数えるのは、変えた関数を定義したファイルの中の呼び出し（関数自身の再帰を除く）と、import の証明で変えた関数のものと分かる呼び出し（`from invoice import total` の後の `total(lines, 2)`、`import invoice` の後の `invoice.total(lines, 2)`）である。

同じ名前の定義が型スタブ（`.pyi`）にあるときと、ほかの言語の定義のファイルに Python へ公開する印（`#[pyfunction]`・`pybind11`・`extern "C"`・`#[no_mangle]` など）があるときは、見分けずに blocking のまま残す。変えた関数を名前を書かずに取り出し、同じ名前のローカル変数に入れて呼ぶ形（`total = load("invoice:total")`）は追えない。staged review は index のスナップショットで確かめる。`refs` の出現一覧は変わらない。

## impact - 未解決の影響検出（Stop hook 用）

`context` の結果から、まだ直していない影響先を「未解決」と判定する。diff に含まれないファイルの呼び出し元と、diff に含まれるファイルに残った[引数の合わない古い呼び出し](#差分のファイルに残った古い呼び出し)が当たる。AI エージェントの Stop hook で使用し、未対応の影響先があればブロックして続行を促す。公開 API の削除は検出しない（呼び出しが残っていても exit 0）。宣言を残したまま[公開範囲を狭めた](#公開範囲を狭めた宣言の残った利用)ときは、残った利用を出す。公開 API の削除まで止めたい場合は、`api.rm` として検出する `review --dir . --git --hook` を使う。公開 API でない宣言の削除と改名は、[残った利用](#消した宣言の残った利用)を出す。

シグネチャ変更の判定は `context` と同じく識別子境界での一致を使うため、テストヘルパーや派生名の変更が基底名の関数変更として波及しない。関数内で宣言されたローカルシンボルはファイル間影響の起点から除外する。公開 API でない宣言をどこまで探すかは、[公開 API でない宣言の影響](#公開-api-でない宣言の影響)に書いた。TypeScript/JavaScript、Rust、Python、Go、Java、Kotlin に対応し、Kotlin のネスト関数もトップレベルの同名関数と区別する。

対象は、inline object 型の引数を一つ持つ TypeScript/TSX の一意な root 関数。旧新とも optional なプロパティの型変更だけなら、個々の JSX caller を情報提供に分ける。タグは直接の識別子で、変更した prop をすべて省略する必要がある。`undefined` を含む prop の指定、JSX spread、型引数、開始・終了タグの不一致、変更した `children` への暗黙の子要素は証明しない。対応するタグ間に byte があれば、空白・タブ・改行だけでも children として扱う。既存の低確信度の判定を優先する。

宣言側はヘッダ・pattern・明示した戻り値型が不変で、引数全体にも pattern 内にも既定値がないことを条件とする。prop 型と明示した戻り値型は、primitive・リテラル・静的な inline object に限る。戻り値型が無注釈なら、外側の全 return が直接 JSX か string・number・boolean・null のリテラルを返す必要がある。式の括弧は除いて判定する。本体末尾はトップレベルの return で終わり、旧新の戻り値カテゴリ集合も一致しなければならない。入れ子の関数・class は走査しない。ファイルに JSX pragma コメントがあれば、この無注釈の証明を使わない。名前付きの型など未知の形式、required な変更、overload、トップレベル prop の追加・削除は対象外。証拠は変更元ファイルと関数名ごとに保持する。その他の本体の意味は検証せず、全体の `api.mod` も降格しない。Rust は識別子を NFC で比較するため、別表記との同一性を否定できない非 ASCII の import・ブロック item の束縛は未証明のまま残す。`refs` と dead-code の出現一覧は変えない。

Rust ではファイル直下の private 宣言を別ファイルの子モジュールから使えるため、その参照を影響先に含める。外部の子モジュールを持たない葉モジュールでは、ソースの別ファイルへの展開がないことを確かめ、無関係なファイルの同名参照を除外する。workspace の別の場所に `include!` があっても、文字列リテラルが指すファイルの中身を確かめられ、取り込み先が変更元のファイルとその部分木の外にある場合は、同名参照を除外できる。子モジュールがある場合も、旧新の可視性と通常のモジュールパス・ソース配置を証明できれば、宣言モジュールの部分木の外にある参照を除外する。モジュール配置やソース生成マクロが曖昧なら候補を残す。ただし、参照ファイル直下の `use crate::...::NAME;` が別ファイルの宣言を指すと確かめられる参照は、変更元などの関数の本体に標準でないマクロがあっても除外する。関数の本体のマクロは別のファイルを block の中へ取り込めても、crate 起点の import の解決は変えないからである。import の先には、参照と同じ名前空間 (値・型) の、`cfg` や未知の属性の付かない宣言を求める。型だけを import すると、取り込まれた先の値の参照は外側の宣言へ解決され得る。取り込み先は別の crate (binary など) のこともあるので、import のパスの module 名を `use` で別名に束縛する宣言 (`use crate::store as source;` など) が関数の本体の外のどこかにあれば証明しない。関数の本体の外のマクロ、未知の属性、`extern crate`、標準の属性名 (`test`・std の derive) の import や外部の glob による差し替えがリポジトリのどこかにある場合も、この証明は使わない。`impl` 内の private メソッドは別の規則で扱う。旧新で同一所有型の一意な private inherent メソッドと証明できた場合、子孫モジュールからのメソッド呼び出しを影響先に含め、証明できる兄弟モジュールの同名参照は除外する。素の関数呼び出しと import は対象外。たとえば子モジュールの `super::S::translate(1)` は、同一クレートの `mod` 宣言をたどって変更元の型 `S` に解決できれば、参照側に同名の自由関数があっても影響先に含める。`crate::S` や `use super::S as Owner` の `Owner` も解決できる。所有型のパスを特定できず、同名宣言、所有型の不一致、部分木の不明点が残る参照は低確信度とする。`review --staged` は index のスナップショットでこの呼び出しを検証できる。直接の `context --staged` と `impact --staged` は参照先を作業ツリーから読むため、この参照は低確信度に残す。

同じモジュールの直下で `include!("units.rs")` を使い、取り込んだファイルにある非公開関数を `weigh(4)` のように呼ぶ場合も、取り込み先を特定できれば影響先に含める。別のモジュールで同名のファイルを取り込んだ場合や、独自に定義した `include!` には、この判定を使わない。

Rust でファイル直下の `use crate::beta;` と `beta::serve(2)` があるとき、`beta` のモジュール宣言と `serve` の定義を確認できれば、別のモジュールの `serve` を変更してもその呼び出しを影響先から外す。呼び出し位置で `beta` が別の名前に束縛されていれば、この判定は使わない。別の Git リポジトリの中でも、解析の起点に独立した `.git` ディレクトリがあり、祖先に `Cargo.toml` がなく、通常の Cargo の配置とソースの取り込み先を確認できれば、この判定を使う。

ファイル直下の非公開の関数・定数・`static`・型・trait（`pub(crate)` など、クレートの中だけに見せるものを含む）を変更した場合、依存でつながらない別のパッケージにある同名の参照は、変更元に子モジュールがあっても除外する。参照元のパッケージから変更元のパッケージへ Cargo の依存でたどり着けないことと、変更元と参照元のファイルがどちらも自分のパッケージの中だけでコンパイルされることを確かめられた場合に限る。変更元のパッケージに `include!` があっても、取り込み先の中身を確かめられれば妨げにならない。たとえば `shop/src/prices.rs` が `include!("prices_table.rs")` で表を取り込むワークスペースで、`shop/src/stock.rs` の非公開の `count` に引数を足しても、`shop` に依存しない `tally` の `Shelf::count(&[1, 2])` や `vec![["a", "b"].iter().count(), 3]` は影響先に出ない。`stock.rs` の非公開の `const LIMIT: usize = 2;` の型を変えたときの、`tally` が自分で宣言した `LIMIT` の参照も同じである。

マクロの引数の中の関数の参照は、`vec!` や `assert_eq!` のような標準のマクロの呼び出しだけを除外する。定数・`static`・型・trait の参照は、知らないマクロや derive、属性の引数にあっても除外する。ただし、参照元がライブラリで、変更元か、変更元に依存するパッケージがそのライブラリにも依存しているときは、どちらもマクロや derive が標準のものだと確かめられた場合に限る。trait を変更したときに除外するのは trait の名前の参照で、メソッドの参照はこの判定の対象にしない。

次の構成ではこの判定を使わない。ほかの証明で区別できない参照は、影響先に残る。

- 変更元か参照元のファイルを、`#[path]` や `include!` で読み込んでいる
- 変更した宣言を使えるモジュールが `include!` で取り込むファイルに、その名前か `use` がある（列挙型と trait では、列挙子やメソッドの名前も数える）
- 変更元のパッケージに、変更した列挙型か trait の名前を `use` にしか書かず、列挙子やメソッドだけを使うファイルがある（差分で直したファイルを除く）
- 変更した定数か `static` に、`#[no_mangle]` や属性マクロが付いている
- 変更元のファイルに、同じ名前のほかの宣言（`pub` の項目や関連定数など）がある
- `include!(concat!(env!("OUT_DIR"), "/table.rs"))` のように、中身を確かめられない `include!` がリポジトリのどこかにある
- リポジトリに `macro_rules!` の定義か、proc-macro のパッケージがある
- リポジトリの外を指す `path` の依存がある
- `include!` のあるリポジトリで、差分が `mod`・`use`・属性・Cargo の設定も変えている

`--staged` でも同じ条件で判定する。直接の `context --staged` と `impact --staged` は参照元を作業ツリーから読むため、参照元のファイルが index と同じ場合に限って除外する。

Rust の非公開の関連関数を変更した場合、子モジュールの参照元が index と一致し、モジュールの接続も確認できれば、`impact --git --staged` は古い引数で呼んでいる行を報告する。直接実行した `context` と `impact` は作業ツリーで参照を探す。参照元をステージ後に編集・削除した場合、index にある呼び出しを調べるには `review --git --staged` を使う。

Rust のライブラリで変更が1ファイルに収まり、引数の型を `nodes::Node<'_>` から `Node<'_>` に短縮した場合、影響分析は明示的な `use nodes::Node` と Cargo のローカルパス依存をたどる。変更前後で同じ型宣言を指し、型引数とライフタイムも同じなら、呼び出し元の修正は不要になる。短い名前がローカルの別の `Node` を指す場合は影響先に残る。

Rust の非公開定数を `pub(super)` にすると、兄弟モジュールからもその定数を参照できる。兄弟モジュールが独自に宣言した `const LIMIT` を非修飾名で読む行は、変更元の定数の影響先から除ける。変更元から import した定数や、修飾パスでその定数を読む行は候補に残す。

Rust の関連関数に `self` 引数がなければ、`ptr.add(n)` のようなドット呼び出しをその関数の影響先から除ける。変更前後の同名宣言の引数と、参照位置の呼び出し構文を確かめる。差分全体の変更が固有の関連関数 `Item::add` の引数リストに収まり、同じファイルのトレイトメソッド `add(self, …)` に変更がなければ、`Item.add(settings)` も影響先から除ける。`Item::add(n)` のような修飾呼び出しや、関数値として渡す `Item::add` は候補に残す。変更した宣言が旧新どちらかで receiver を取る場合や、属性やマクロの展開によって呼び出し構文が変わり得る場合も候補に残す。たとえば属性マクロは `target.add(settings)` を `Item::add(settings)` に書き換えられる。この場合は、ソース上の `target` が別の型でも、その呼び出し行を候補に残す。

別々の Rust モジュールがそれぞれ `struct Names` と `Names::collect()` を定義している場合、片方の関連関数に `pub(super)` を付けても、もう片方の型を使う呼び出しには影響しない。型の定義元を特定できれば、その呼び出しを影響先から除く。子モジュールが `use super::Names` で変更元の型を取り込んで呼ぶ行は影響先に残る。逆に `pub(super)` を外すと、以前この関数を呼べた兄弟モジュールでは `Names::collect()` がコンパイルエラーになることがある。同名の trait 関数が見えていれば呼び先が変わるため、その場合も影響先に残る。`<Names as Gather>::collect()` と trait を明示した呼び出しは、固有の関数の可視性を広げても呼び先が変わらない。この可視性だけを変更した差分では、明示的な trait の参照を影響先から除く。同じ行に `Names::collect()` もあり、その呼び先が変わる場合は行を影響先に残す。

Rust の `Bell::ring` を非公開にしたとき、呼び出し元のファイルで `struct Phone;` と `Phone::ring` を定義していれば、`let phone = Phone;` に続く `phone.ring("abc")` は影響先から外せる。テスト用の子モジュールが `Bell` を取り込んでいても、この呼び出し先は変わらない。変数の再定義や別名の取り込みで受け手の型を特定できない場合は、候補に残す。

Rust のファイル直下にある固有 impl の非公開メソッドを変更すると、`context` と `review` は同じファイル内のドット呼び出しの受け手を調べる。たとえば `Item::get` を変えた場合、`item.get(i)` は影響を受け得るが、スライスに対する `bytes.get(i)` はスライスのメソッドを呼ぶ。両方の呼び出しが同じ行にあれば、その行は `impacted_callers` に残る。呼び出し先を特定できない場合も候補に残す。同名の出現をすべて調べるには `refs` を使う。同じファイルに `Other::get` があっても、`Item::get` の `&self` を `&mut self` に変えると、定義元と子モジュールにある `&Item` 経由の呼び出しはコンパイルできなくなり、影響先に残る。

`Palette` を型注釈のために import したファイルで、標準の `Vec::new()` と `new` というローカル変数を使うことがある。それぞれの束縛を特定できれば、`Palette::new` の変更の影響先から該当行を外す。`Palette::new()` の呼び出しや、`Palette::new` を使って初期化した関数ポインタは候補に残す。

見かけ上は別クレートにあるファイルも、同じソースを複数のクレートが取り込むと、各クレートの非公開宣言を参照する。たとえばマクロが属性のトークンを組み直して `#[path]` を作る場合や、Cargo の `[patch]`・`[source]` 設定が `target/` の下のソースを選ぶ場合は、配置を確定できないため同名参照を影響候補に残す。

Cargo workspace の member が `target/` 配下にあり、両方のクレートからソースを取り込む場合もある。たとえば Cargo の glob では `targ[^e]t/level/*` が `target/level/probe` に一致する。入れ子の workspace でも、その `Cargo.toml` からの相対パスで同じパッケージを選べる。どちらも `impact` は参照を候補に残す。

利用側が関数ポインタを `translate` として import すると、別クレートの `macro_rules!` 本体に書いた `translate(1)` からそのポインタを呼べる。ポインタの引数が増えると、マクロの展開先でコンパイルエラーになる。定義ファイルの位置から呼び先を確定できない場合、`impact` はマクロ本体の行を候補に残す。ステージ済み変更と作業ツリーが食い違うときは、`review --staged` で参照元も含めて index の内容を検査できる。

`macro_rules!` の定義で `=>` の右側に書く `$crate::translate` は、マクロを定義したクレートを起点に `translate` を探す。別クレートにある別の関数に解決できれば、`impact` はその行を変更元の呼び出し候補から外す。再エクスポートや、同じソースを複数クレートでコンパイルする構成では、呼び先を区別できないことがある。[Rust のマクロの名前解決](https://doc.rust-lang.org/reference/macros-by-example.html#hygiene)。

マクロの展開で `translate!(1)` が指すのはマクロであり、その名前と `macro_rules! translate` の宣言名は値名前空間の関数を参照しない。`translate!(translate(1))` の内側の `translate(1)` など、引数の中にある関数の利用は影響候補に残る。[Rust の名前空間](https://doc.rust-lang.org/reference/names/namespaces.html)。

Rust ソースの変更がファイル直下の private 宣言への `pub(crate)` または `pub` の追加だけなら、旧 private 範囲内の未変更参照を情報提供に分ける。範囲外の参照は旧宣言を指せなかったため除外する。通常の Cargo モジュール配置が変わらず、glob によって変更名の束縛が増えないと証明できる場合に限る。所有元が曖昧な場合や同じ diff に別の変更がある場合は、従来の blocking 判定を保つ。

ファイル直下の宣言を `pub(super)` や `pub(in path)` のような制限付きの範囲へ広げた場合は、旧範囲と新しい範囲の両方で判定する。旧側は修飾子なし (private) でも明示の `pub(...)` でもよいが、新しい範囲は旧範囲より厳密に広くなければならない。旧範囲の中の未変更参照は情報提供に分ける。新しい範囲の外の参照は除外する。新しい範囲の外からは、変更の前も後もその宣言を指せないからである。新しい範囲で初めて届く参照は、従来の blocking 判定を保つ。同じファイルで複数の宣言の可視性を同時に変えてもよいが、可視性の修飾子のほかは旧新で一致していなければならない。縮小や解釈できない修飾子が混ざれば、そのファイルでは従来の判定を保つ。同じ名前の宣言を 2 つ書き換えた場合は、その名前の参照に従来の判定を使う。宣言と参照が通常の Cargo モジュールで同じ crate root に属し、前段と同じ glob の条件を満たす場合に限る。新しい範囲の中の glob が宣言を取り込むと、範囲の外のパスまで曖昧になり得る (rustc の E0659) ためである。private 宣言への `pub(crate)` / `pub` の追加は前段のとおり扱う。

glob がない場合に加え、非公開の直接の `use super::*;` だけがあり、package 内に公開の glob や変更した名前を含む named import がない場合も証明する。親 glob だけでは、別の module の中の項目を新たに運べないためである。再公開・別名・その他の glob の経路は推測せず保留する。標準の式マクロと属性の名前が置換されないことも全体で確かめる。未知の構文・マクロ、非 ASCII の import、読み取りや解析の失敗でも保留する。

Rust の自由関数に `pub(super)` を付けて親から見えるようにした場合、別モジュールを明示した呼び出しは、その参照先を特定できれば影響先から除く。同名のクロージャ引数、ループ変数、ローカルのクロージャを使う行も同様に判定する。glob import によって関数の呼び出しやパターン内の名前が曖昧になる行は影響先に残る。親モジュールが glob で再公開している場合は、その外からの呼び出しも曖昧になり得る。ステージ済み差分では、展開時に省いたシンボリックリンクのためにマクロの出所が分からない場合、その引数内の参照も残る。同じ差分で README を編集しても、参照先が同じなら影響行は変わらない。新しい子モジュールから変更した関数を呼ぶ行は影響先に加わる。

Rust の型と自由関数の参照では、通常の Cargo モジュール配置に限り、名前付き import・`pub use` の連鎖・glob import をたどって宣言元を確認する。参照が別ファイルの同名宣言を指し、解決に使った束縛が差分の前後で変わらない場合だけ影響候補から除外する。別名 import が利用・公開されるか、子モジュールからの利用があり得る場合は、元の名前が現れる import 行を blocking に残す。標準 crate または registry 依存と証明できる別名 import は情報提供に保つ。registry 依存と見なすのは、Cargo がそのパッケージで読む設定 (パッケージの祖先の `.cargo/config(.toml)` と、プロジェクトの置き場所に関係なく読む `$CARGO_HOME/config(.toml)`) と環境変数に、依存の取得元 (`[patch]`・`[source]`・`paths`)・コンパイラ (`rustc`・wrapper・`[env]` で rustc に渡す差し替え)・`--extern` を変えうるものが無く、どれも読めて解析できる場合に限る。`cargo --config` で渡す設定と、パッケージの根より下のディレクトリで cargo を動かしたときにだけ読む設定は見えない。その他の外部 import、条件付き束縛、曖昧な glob、束縛変更、特殊なソース配置、ステージ済みの解析では従来の保守的な判定を維持する。`review --staged` は index を展開したディレクトリを解析し、展開で書き出さなかった symlink と gitlink を記録する。所有元の証明 (module の配置・標準クレートの由来) は、ディレクトリの走査とファイルの有無の確認で、それらを実際の checkout の symlink・gitlink と同じく扱い、記録を読めなければ使わない。ファイルの有無は展開したディレクトリで開いて確かめる。書き出さなかった symlink と同じディレクトリで開けない名前は、その symlink の別名 (大文字小文字や 8.3 の短い名前の違い) でありうるので決めず、gitlink の下も決めない。名前の別名は展開先のファイルシステムの規則で解決するため、checkout のファイルシステムと規則が違えば、通常のファイルと同じく結果が違いうる。`refs` と dead-code の出力は変えない。

`Type::function` という Rust のパスも、先頭の名前をローカルの型の宣言まで解決できれば、別 module の自由関数の caller から除外する。通常の Cargo 配置では named import・再公開の連鎖も解決する。無関係な関数のジェネリクスやテスト module、値の式として使う標準マクロは証明を妨げない。組み込みの derive は同名の import・マクロ定義による置換がないことも確認する。参照を囲む型引数・ローカル item・import、item や文の位置のマクロ、未知の属性・束縛があれば保留する。`refs` と dead-code の出現一覧は変えない。

Cargo の依存で変更元の package に届かない別 package の同名参照も、到達性を証明できた場合だけ除外する。この走査では、修飾なしの標準の式マクロと組み込みの derive・属性を許す。ワークスペース全体のマクロ定義・import と、`std` / `core` / `alloc` の名前を差し替える宣言・依存・library 名を調べ、使った標準名を上書きし得る場合は証明しない。依存は `dev-dependencies` / `build-dependencies` と従来の `dev_dependencies` / `build_dependencies` を、target 別の表も含めて同じ条件で調べる。マクロの引数内は token tree なので、そこに `use`・`extern`・マクロ定義・属性があれば保留する。glob は標準クレート起点のものと、`crate` / `self` / `super` だけを通るものに限る。テスト内の `use super::*` は許すが、`use crate::facade::*` は `facade` が外部クレートの別名を何段でも経由し得るため保留する。

`include_str!` で読んだ Rust ソースは、別の package の doctest としてコンパイルされることがある。字面のパスを解析対象のツリーで解決できた場合、impact はそのファイルの呼び出しを候補に残す。動的なパスではワークスペース全体で package の帰属を保留する。Markdown のガイドを字面のパスで読む場合は、従来どおり Cargo の到達性を判定する。

作業ツリーの `impact` は、`--dir` 直下に `Cargo.toml` がなくても、走査したすべての Cargo マニフェストと Rust ソースがサブディレクトリの単一のワークスペースに収まれば、その依存関係を調べる。メンバーと `[workspace.dependencies]` の相対パスはワークスペースを基準に解決する。

ファイル直下の `#[path = "platform.rs"] mod platform;` のように、`path` 属性が同じディレクトリの走査済みの Rust ファイルを指定する場合も、`impact` はパッケージ間の依存関係を調べる。対象は拡張子 `.rs` の前が英数字（ASCII）・ハイフン・アンダースコアだけのファイル名に限る。たとえば、あるパッケージで `Meter::new` の引数を変えても、そのパッケージに依存しない別のパッケージの `Fixed::new()` は影響先から外れる。削除した関数の API 差分には、この属性とサブディレクトリの例外を適用しない。

未知のマクロ・独自の derive・属性マクロ・修飾したマクロ呼び出し（`std::println!` も含む）は保留する。未知マクロの定義元クレートと依存の解決は行わない。`include!`・上記以外の `path` 属性、package の外や走査していないファイルを指す target・build script のパス、ソースの読み取り・解析失敗、LFS のポインタなどがあれば、到達性を判定しない。`[[bin]]` の `path = "src/main.rs"` のように、target・build script に明示したパスが、manifest のディレクトリからの `..` を含まない相対パスで自分の package の中の Rust ソースを指すだけなら、証明を止めない。

作業ツリーの `Cargo.toml` で `[package]` の `description` だけを追加・変更・削除した場合、`impact` は引き続きパッケージ間の依存関係を調べる。差分から変更前のファイルを復元し、新旧の TOML を比較して、説明文以外の設定が一致することを確かめる。依存先やビルド対象なども変わった場合、比較できない場合、Rust ソースの置き場所が変わった場合は、作業ツリーの依存グラフを使って候補を除外しない。binary と扱われる manifest の変更、submodule (gitlink) の更新や submodule の中だけの変更、symlink・directory など通常ファイル以外の mode の変更、内容が同じ rename・copy (Rust でないファイルも含む。diff に mode が出ず gitlink と区別できない)、読み切れない diff も同じく扱う。staged の解析（`impact --staged`・`review --staged`）でも使わない。index を展開した解析用のディレクトリは symlink を書き出さないので、package をまたぐソースの取り込みを確かめられない。この到達性の検査は削除した Rust 自由関数の API 判定と共有し、`refs` と dead-code の出現一覧を変えない。

```bash
# git diff を自動取得して未解決影響を検出（推奨）
astro-sight impact --dir . --git

# ステージ済み変更を検査
astro-sight impact --dir . --git --staged

# カスタムベースを指定
astro-sight impact --dir . --git --base HEAD~3

# stdin からパイプ
git diff HEAD~1 | astro-sight impact --dir .
```

- 未解決なし → exit 0（出力なし）
- 未解決あり → stderr にテキスト出力 + exit 1
- `--dir` が git 管理外 → exit 0（出力なし。`--hook` の有無は問わない。下記「git 管理外ディレクトリでのスキップ」参照）
- `--base` を省略していて、まだコミットが無い（HEAD が unborn）→ exit 0（出力なし。同じく下記参照）

出力例（exit 1 時）:
```text
Unresolved impacts found:

src/engine/symbols/mod.rs changed [extract_symbols]:
  → src/service.rs:284 [extract_symbols]
  → src/commands/api_changes/exported.rs:45 [extract_symbols]
```

テキスト出力の行番号は、エディタでそのまま開けるよう 1 始まりで表示する（JSON 出力の `line` / `ln` は 0 始まり）。

claw-hooks との連携例（グローバル設定の `~/.config/claw-hooks/config.toml` に書く。プロジェクトの `.claw-hooks.toml` に書いた `stop_hooks` は claw-hooks が無視する）:
```toml
[[stop_hooks]]
commands = ["astro-sight impact --git --dir ."]
condition = { command_exists = "astro-sight" }
```

検出時の exit 1 は、Claude Code の hooks 設定に直接登録すると非ブロッキングなエラーとして扱われ、Claude は止まらない。上の例のように `condition` を付けた `stop_hooks` では、コマンドの失敗を claw-hooks が block として Claude に返すので止まる。

### 差分のファイルに残った古い呼び出し

変更したシンボルのあるファイルの呼び出し元は、同じ差分で見直したものとして未解決から外す。ただし、次の 3 つがそろう呼び出しは直し忘れなので、`impact` と `review --hook` の `impacts` に出して止める。宣言と同じファイルの呼び出し、再帰、関数の外に書いた呼び出しも調べる。

1. 変えた関数・メソッド・コンストラクターを指すと、構文と import で決まる
2. 書いた引数が、変える前の宣言には合い、変えた後の同じ名前の宣言のどれにも合わない
3. 名前から引数の終わりまでの行を、差分で変えていない（引数に渡した関数の本体は数えない）

Rust の自由関数では、変更した関数を呼んでいると一意に決まれば、3 の条件を外す。たとえば `scale::weigh` に必須の引数を 1 つ増やしたとき、`scale::weigh(4)` を `scale::weigh(8)` に書き換えてもフックは止まる。`scale::weigh(8, 1)` のように引数を両方渡すと警告は消える。

```python
# rates.py
def convert(value, rate):    # rate を足した
    return value * rate


def show():
    return convert(1)        # rates.py:7 [convert]
```

Python、JavaScript、TypeScript、Ruby、Go、Java、Kotlin、C#、PHP、C、Rust、Swift、Zig で働く。C++ は対象にしない（同じ変更は `review` の `api.mod` で止まる）。

指す先が決まるのは、次の書き方である。

| 書き方 | 例 |
|---|---|
| 修飾の無い名前 | `convert(1)`、`from rates import convert as conv` の後の `conv(1)` |
| 自分自身のメンバー | `self.total(1)`、`this.total(1)`、`$this->total(1)`、Java・Kotlin・C#・Swift・Ruby の `total(1)` |
| 型かモジュールの名前 | `Rates.convert(1)`、`Rates::make(1)`、`import rates` の後の `rates.convert(1)` |
| 生成 | `Rates(1)`、`new Rates(1)`、`Rates.new(1)` |

壊れると言い切れない次の形は、見直したものとして扱う。

- 受け手の型が分からないメソッド（`rates.total(1)`）と、値として渡した関数（`map(convert, rows)`）
- 引数の展開（`convert(*args)`、`convert(...rest)`）
- デコレーター・属性マクロ・`override` のように、呼び方を変えうるものが付いた宣言。`staticmethod` や `functools.lru_cache` のように引数を変えないものは調べる
- 引数の型だけの変更と、並べ替え
- 引数の合う同じ名前の宣言がリポジトリのほかの所にあり、そちらを指すかもしれない呼び出し
- テストの中の呼び出し、`#if` の中の呼び出し、構文エラーのあるファイル
- JavaScript で、渡さなくてもよい引数。値のあることを前提に使い（`value * rate`、`options.mode`）、無いときの扱い（`rate || 1`、`if (!rate)`、`typeof rate`、`arguments`）を書いていない引数だけを必須とみなす

### git 管理外ディレクトリでのスキップ

`--git` を受け付けるコマンド（`context` / `impact` / `review` / `dead-code` / `cochange`）を git 管理外ディレクトリで実行した場合は、内部の `git diff` の失敗をエラーにしない。「解析対象なし」としてスキップし、**exit 0** で正常終了する。`~/.config` のような git 管理外ディレクトリで編集しているときに、Claude Code の Stop hook をブロックしないための挙動である。

- `--hook`（`review` / `impact`）→ stdout / stderr ともに無出力で exit 0
- 通常 CLI → 空の正常結果に機械可読な `skipped` フィールドを付けて exit 0。「差分なし」と「git 管理外」を区別できる（構造化出力を持たない `impact` は無出力）

```json
{ "...": "...", "skipped": { "reason": "not_git_repository", "source": "git", "message": "--git was requested but --dir is not inside a git worktree" } }
```

判定には `git rev-parse --is-inside-work-tree`（`LC_ALL=C`）を使うので、worktree / submodule / bare repo でも正しく判定できる。**真のエラー**（`--base` 不正・base がコミットに解決できない・git 実行不能・壊れた repo・権限不足）は `exit 1` を返す。

コミットが 1 つも無いリポジトリでも、`--base` を省略した場合は同じくスキップする。`git init` の直後や `git checkout --orphan` の直後は HEAD がまだコミットを指しておらず、比較の基点が無いためである。`skipped.reason` は `unborn_head` になる。`--base` を明示した場合はスキップせず、その base との差分を解析する。base がコミットに解決できなければ、`--base HEAD` でも従来どおり exit 1 を返す。`cochange` で `--paths` / `--paths-file` を明示した場合は、git 管理外のときと同じく、明示したファイルだけで続行する。HEAD が unborn かどうかは `git show-ref --exists`（git 2.43 以降）で確かめるので、それより前の git ではスキップせず exit 1 のままになる。`--diff` / `--diff-file` / stdin で diff を渡す経路は、この判定を通らない。

`review --git` は解析中の入力変化を検出すると、最大 3 回まで試行する。対象は index・作業ツリーの変化と、`git diff` がファイルの取り込み中に返す short read。各試行で差分取得からやり直し、base をコミット ID に解決する。その ID を試行内の差分・cochange・API 解析で共有するため、HEAD の移動だけでは試行を無効にしない。失敗した結果と一時 snapshot は破棄する。

3 回とも入力が定まらなければ、通常の review と `--hook` は `REVIEW_INPUT_CHANGED` を返し、**exit 2** で終了する。stdout には JSON エラーを 1 件出力し、`--hook` では stderr に再実行を促す短い案内も出す。他のエラーと hook の blocking 指摘は exit 1 を維持する。明示した `--diff`・`--diff-file`・stdin の入力は再試行しない。

`--staged` は index の内容を一時ディレクトリに書き出し、影響・API 差分・dead-code をすべてその内容で解析する。作業ツリーにある未ステージの編集は結果に入らない (大きなリポジトリの扱いは「staged review の書き出しの上限」を参照)。

### 未追跡ファイルの取り込み上限

`--git`（非 `--staged`）は未追跡のソースファイルを「新規ファイル」として解析対象に含める（同一作業で作った未追跡ファイルへの参照が「diff 外の未解決影響」と誤報されるのを防ぐため）。ただし **1 ファイル 256KB または 5,000 行を超える未追跡ファイルは対象外**にする。上限を設けるのは、コード生成器の出力や巨大 fixture のような生成物を取り込むと、その全 exported symbol が API 差分の候補になるため。そうなると `review` に数十分かかり、Stop hook がタイムアウトする。実測では、未追跡ファイルがなければ 1.75 秒で終わる `review` が、`pub fn` を計 22,000 個持つ未追跡ファイルを置いただけで 10 分を超えても終わらなかった。

未追跡ファイルの一覧を取得できない場合や、対象のソースを読めない場合は `IO_ERROR` で終了する。`--staged` では未追跡ファイルを差分に含めない。

追跡済み（tracked）のファイルには、この上限を適用しない。commit / add 済みのファイルは、意図的にレビュー対象に入れたものと見なせる。一方、未追跡のファイルは「まだ add していない」ものなので、コミット対象かどうかが分からず、巨大なら生成物の可能性が高い。

対象外にしたファイルは黙って落とさず `truncations` に出力する（「レビュー済み」と誤読させないため）:

```json
{ "...": "...", "truncations": [{ "path": "generated.rs", "reason": "untracked_file_too_large", "message": "untracked file excluded from --git analysis: lines 80000 exceeds limit 5000" }] }
```

`--hook` では `trunc: [{"f": "generated.rs", "r": "untracked_file_too_large"}]` として出力する（検出ではなく解析範囲の申告なので exit 1 にはしない）。`impact` は構造化 JSON を持たないため stderr の `note:` 行で出す。`--staged` / `--diff` / `--diff-file` は明示された範囲を尊重するため未追跡の取り込み自体を行わない。

未追跡ファイルを 1 件加えると差分全体が 100 MiB を超える場合、そこで追加を止める。そのファイル以降の追加対象について、拡張子ごとの件数と代表パス（各 3 件まで）を `truncations` の `untracked_diff_size_limit` に記録する。フックの `trunc` にも同じ内訳を出す。すでにリネームとして処理したファイルと個別上限で申告したファイルは重複して数えない。

Git が `.gitignore` を読めなかったと警告した場合、未追跡ファイルの一覧には除外対象が含まれる可能性がある。その回は未追跡ファイルの一覧を使わず、`truncations` に `source_analysis_failed` と理由を記録する。追跡済みの変更は引き続き解析する。

### 呼び出し元の走査が完了しなかった場合

変更した宣言の呼び出し元を調べる途中でソースを読めない場合、`context` と `review` は `truncations` に `impact_scan_incomplete` と対象のパスを記録する。読み込めたファイルの結果は残る。`impact` はパスと原因を標準エラーに出し、`review --hook` は `blocking_categories` に `impacts.incomplete` を加える。どちらも終了コードは 1 になる。

### staged review の書き出しの上限

`review --git --staged` は通常、index 全体を一時ディレクトリに書き出す。通常ファイルが 50,000 件または合計 512 MiB を超えると、`truncations` に `staged_snapshot_unavailable` が出る。API 判定に使う変更ファイルと関連するソース・設定は、作業ツリーと index の一致にかかわらず index から読む。たとえば、関数の削除をステージした後に作業ツリーの宣言を元に戻しても、ステージした削除が報告される。この書き出しにも同じ件数・容量の上限を適用し、収まらなければエラーを返す。

```json
{ "...": "...", "truncations": [{ "reason": "staged_snapshot_unavailable", "message": "staged snapshot was not created: 61234 files / 734003200 bytes exceed the limit (50000 files / 536870912 bytes); API sources were read from the index and the working tree matched the index" }] }
```

切り替えた経路では、作業ツリーに未ステージの編集があると、参照の検索結果はコミットされる内容と一致しない。そこで、作業ツリーが index と違うときは、参照が無いことを根拠に非 blocking へ分ける判定 (`mod_closed` / `mod_compat` / `rm_dead`) を使わず、blocking のまま残す。`--hook` では `trunc: [{"r": "staged_snapshot_unavailable"}]` として出る (解析範囲の申告なので、これだけでは exit 1 にしない)。

### 解析できないソースの申告

`dead-code` / `review` は、ディレクトリ内に存在するが**どのバックエンドでも解析できなかったソースファイル**も同じ `truncations` に出す。読めないファイル内の参照を数えないまま dead と断定すると、生きているシンボルを dead と報告してしまう（`.vue` の `<script>` からしか使われていない TypeScript 関数など）。そこで、「参照がない」のか「観測できなかった」のかを利用者が区別できるようにしている。

```json
{ "...": "...", "truncations": [{ "reason": "unanalyzable_source", "message": "1 \".vue\" file(s) were not analyzed (no parser for this language); references inside them are not counted (e.g. src/App.vue)" }] }
```

対象は**プログラム / テンプレート言語だと確実に言える拡張子**に限る（`.vue` / `.svelte` / `.astro` / `.erb` / `.razor` / `.scala` / `.dart` / `.lua` など）。走査対象外のファイルには画像・アーカイブ・データも含まれるため、全件を申告すると本当に見落としているソースがノイズに埋もれる。出力は拡張子単位に 1 件へ畳み、拡張子 10 種 / 代表パス 3 件を上限とする。該当ファイルがなければ `truncations` 自体を出力しない。

`dead-code` は参照を数えた範囲（ディレクトリ全体）の解析できないソースを申告する。`--glob` や `--git` で dead の候補を絞っても参照はディレクトリ全体から数えるので、申告の範囲も狭めない。

### 既定の除外

`context` / `impact` / `review` の影響分析は、ファイル間の参照検索でサードパーティ依存と build artifact を既定で除外する。`new` / `save` / `find` / `update` などの汎用メソッド名がサードパーティや生成コードから大量に流入し、影響先を万件単位の偽陽性で埋めるのを防ぐ。

- vendor / package manager: `vendor`, `node_modules`, `bower_components`, `.venv`, `venv`, `.tox`, `Pods`, `Carthage`
- build artifact: `target`, `build`, `dist`, `out`, `.build`, `DerivedData`, `bin`, `obj`, `coverage`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `CMakeFiles`
  - `bin` のうち Cargo パッケージの `src/bin/`（直上が `src` で、その親に `Cargo.toml` がある）はバイナリターゲットのソースなので除外しない。`--exclude-dir bin` を明示した場合はすべての `bin` を除外する

この既定の除外を解除する場合:

```bash
ASTRO_SIGHT_INCLUDE_VENDOR_FOR_IMPACT=1 astro-sight impact --dir . --git
```

`.gitignore` と隠しファイルの除外は、この既定の除外とは別の仕組みで常に効く。生成ファイル（先頭の生成宣言コメントなどで判定したもの）は除外せず、dead-code の参照の集計と同じく通常のソースとして呼び出し元を探す。生成コードは手書きの宣言に実行時に依存し（tree-sitter の `parser.c` は `scanner.c` の外部スキャナの関数を宣言して呼ぶ）、その型を変えると生成コードは再生成が必要になるためである。`refs` や `symbols` と違い、`--include-generated` / `skip_generated` はこの検索を変えない。

### ユーザー指定の追加除外

固定リストに含まれない名前のディレクトリ（`pjproject-2.15`, `openssl_64_1.1.1c`, `third_party` など）を除外したい場合や、より細かい glob パターンで impact 解析の対象を絞りたい場合は、`--exclude-dir` / `--exclude-glob` を使う。`context` / `impact` / `review` で同じオプションが利用でき、固定リストに**追加**される（既定の除外を上書きするものではない）。

```bash
# vendored C library を除外
astro-sight impact --dir . --git \
  --exclude-dir pjproject-2.15 \
  --exclude-dir openssl_64_1.1.1c

# glob で複数バージョンをまとめて
astro-sight impact --dir . --git \
  --exclude-glob '**/openssl_*1.1.1*/**'

# review でも同じオプションが impact + dead_symbols 両方に作用
astro-sight review --dir . --git \
  --exclude-dir pjproject-2.15 \
  --exclude-glob '**/openssl_*/**'
```

`--exclude-glob` は `ignore::overrides` の negative pattern として扱う（先頭の `!` は不要、ワークスペース相対）。不正な glob 構文は実行前に `INVALID_REQUEST` で弾く。

## review - 構造化 diff レビュー

`review --hook` は、同じレビューの `test_only_symbols` にファイル・名前・種別が一致し、宣言行も分かる `api.mod` と `api.const_value` を停止対象から外す。`--strict-public-const-values` 指定時も同じで、API の表示と通常出力の分類は維持する。レビューまたは impact に解析範囲の欠落があれば、この根拠は使わない。本体の利用・再 export がある記号、無参照の export、別ファイルの同名記号はテスト専用として扱わず、同じ一覧に本体用の変更があれば停止する。削除・callback・型注釈の policy は変更しない。これは観測したリポジトリ内の参照に基づく停止方針であり、外部の利用者がいないという保証ではない。

`context` の影響分析に加えて、`cochange` による変更漏れ候補、公開 API 差分、死蔵シンボルを 1 回の実行でまとめて返す。PR レビューや pre-merge チェック向け。

### TypeScript の互換性が未証明の変更

TS / TSX の `function Panel({ label = '' })` では、呼び出し側は `label` を省略するか、文字列を渡せる。引数に型注釈がないため、`review` は分割代入から推論されるプロパティをシグネチャに含める。既定値を数値に変える、既定値を外す、必須のプロパティを足すと、通常出力の `api_changes.modified` と hook の `api.mod` に関数が載る。

単純な単一引数では、文字列の既定値を別の文字列に変えても同じ型として扱う。入れ子の分割代入や複数引数では束縛名も比較するため、ローカルな別名だけの変更が確認対象に残ることがある。

blocking に残る TS / TSX の `api_changes.modified` と hook の `api.mod` は、`unverified` を持つ。分類・blocking・終了コードは変えず、型検査で非互換だと断定するものではない。

| `unverified.reason` | 意味 |
|---|---|
| `unsupported_type_change` | この入力の型変更に適用できる専用の証明を選べなかった (文字列 union の値追加など) |
| `type_member_proof_failed` | 型メンバー変更の証明を選んだが、参照・値・利用のすべてを証明できなかった |
| `literal_union_proof_failed` | union 要素削除の証明を選んだが、残る値・利用の証明を完了できなかった |
| `compatibility_unverified` | その他の変更で互換・追随の証明を完了できなかった。staged の参照証拠を使えない場合も含む |

型メンバーの証明が直接の型参照で止まった場合は、`first_unproven` に変更後ソースの `file`・0始まりの `line` と、AST で確認できた `symbol` を付ける。位置を確定できない保留では省略する。スナップショットを作れず未ステージの参照を使う縮退時は、その位置を残さず `compatibility_unverified` にする。表示された位置は証明を止めた箇所であり、型エラーが確定した箇所とは限らない。

```json
{"n":"Item","f":"src/item.ts","unverified":{"reason":"type_member_proof_failed","first_unproven":{"file":"src/make.ts","line":4,"symbol":"makeDraft"}}}
```

たとえば値の `as Item` も証明の対象外なので、型検査が通るコードでも同じ理由になり得る。位置のコードを確認し、必要に応じて TypeScript の型検査で判断する。互換・追随を確認できたエントリは引き続き情報提供のバケットへ入り、この項目を付けない。

### TypeScript の公開名が指す値の変更

関数の宣言に付けた `export` を同じファイルの `export { f }` に移しても、公開名と関数の値を保てる。逆向きの書き換えも同様。差分がこのファイルだけで、両側の関数、ほかの文、値の公開順が一致すると確認できた場合、`f` の呼び出しは情報提供に回る。別のファイルを同時に変えた場合は、関数の引数が参照する型なども変わり得る。宣言には公開構文が変わったことを記録する。

`export { f }` を `export { other as f } from './provider.js'` に変えると、`f` を import した側には `provider.other` が渡る。元の関数を同じファイルに残して `export { f as legacy }` で公開しても、`review` は公開名 `f` の変更を報告する。たとえば `other` が `false` なら、利用側に残った `f()` は型検査でエラーになる。

元の関数を別ファイルへ移しても、利用側は以前のモジュールから `f` を import し続けることがある。たとえば `export { other as "f" } from './provider.js'` と `export * from './provider.js'` は、どちらも別の値を `f` として公開できる。元の公開名がその値を指すようになった場合、`review` は変更を blocking に残す。

### TypeScript の宣言を既存のモジュールへ移す場合

組み込みの `Date` を返す関数 `read()` があるモジュールへ `export const Date = 1` を移すと、従来の `return Date` は数値を返すようになる。それまで `new (read())()` で日付を生成していた呼び出しは型検査でエラーになる。移動先の既存の参照が同じ束縛を保つと確認できない場合、`review` はその移動を未検証の `api.mod` として報告する。`globalThis.Date` のようにオブジェクトを明示したプロパティ参照は、移動後も同じ値を指す。

### TypeScript のシグネチャが参照する型

同じファイルのクラスを返す公開関数では、添字シグネチャ `[key: Key]: Value` の `Key` と `Value` の両方が戻り値の契約に含まれる。`Key` の変更で従来のキーが使えなくなると、その関数も `api.mod` に入る。`E['keep']` が単純なローカルのオブジェクト型のプロパティを指す場合は、`keep` の型とその依存先をたどる。`key` は添字の引数名なので、同名のクラスメソッドがあっても、そのメソッドには変更を結び付けない。

`review` は、明示された公開契約が参照する、同じファイルの非公開型宣言をたどる。`type Label = string` から `number` への変更や、非公開 interface のメンバー型の変更は、その型に依存する export 済みの関数・クラス・型注釈付き変数を `api_changes.modified`（hook では `api.mod`）に出す。公開宣言のヘッダに変更行が無くても対象にする。参照先は通常の影響解析で調べ、言語・import の所属・別名・除外の規則を共用する。staged review も index のスナップショットから同じ判定を行う。

型の依存グラフは、型エイリアスの連鎖、統合した interface、クラスのメンバー型注釈と継承、リテラルで定まる enum をたどる。循環参照とジェネリックの束縛も扱い、型引数 `Label` を同名のローカル型エイリアスと混同しない。本体・コメント・リテラルの外の空白だけの変更は明示契約の変更にしない。型自身を export している場合は、既存の公開型の分類と追随の証明を使う。

旧新の契約に共通する型依存が変われば、省略可能引数の追加・削除や inline object の省略可能プロパティ追加も互換変更にしない。追加・削除した省略可能メンバーだけが参照する型の変更は、既存の証明を妨げない。import や動的な型が未解決であることだけを理由に、ヘッダが不変の API 変更を追加することはない。互換判定に未解決の型が不変である証明が要る場合は、相対 import を証明せず、registry の型とリポジトリが宣言していない大域の型は既存の環境検査と単独ファイルの差分という条件を使う。明示契約を構文で確認する処理であり、TypeScript 全体の型推論やファイルをまたぐ型解決は行わない。

### TypeScript の名前空間と同名の宣言

別の名前空間が、ファイル直下で直接exportされた関数・interface・type alias・単純な変数と同名の項目をexportしている場合、TS/TSXのAPI比較はAST上の位置で直下宣言の署名変更を回復する。旧新が同じTS/TSX文法で解析でき、直下の束縛が一意と確認できる場合に限る。新しい直下署名が旧名前空間の署名と一致するときも、変更された重複名を参照検索へ残す。名前空間だけの変更を直下APIの変更にはしない。

回復した候補には既存の互換性・引数個数・型メンバー検査を適用する。必須引数を足していない呼出しは、その行を整形していてもblockingに残す。既存の複数定義ガードにより、変数や型の利用箇所を変更してもblockingに残る場合がある。overload・宣言merge・再束縛・分割代入の変数・間接/default export・解析失敗は、この回復の対象外。他言語とrefs/dead-codeの出現契約は変えない。

### JavaScript / TypeScript のリテラル定数値変更

型注釈がなく、それ以外の宣言が不変の公開 `const` では、正規表現リテラル同士の変更も `api_changes.const_value_changes`（hook では `api.const_value`）に分類する。pattern・flags が変わっても種類は `RegExp` として比較する。置換を含まない template は、空の template や escape を含むものも既存の文字列リテラルと同じ種類にし、文字列との相互変更にもこの値変更ポリシーを適用する。JS / TS / TSX と staged review で同じ扱いになる。

TS / TSX では、型注釈のない `const` にタグなしのテンプレート文字列を直接代入し、固定文字の部分だけを変えた場合も値変更として扱う。旧版と新版の `${...}` は、個数、順序、各式の原文がすべて一致する必要がある。タグなしテンプレートの固定部分に `\8` や `\u{110000}` などの無効なエスケープがあると、置換の有無にかかわらず `api.mod` に残る。hook は値変更を `api.const_value`、参照元を `impact_info` に出す。

既定の hook は値変更を情報として報告する。`--strict-public-const-values` 指定時は blocking とし、影響を受ける利用側も `impacts` に出る場合がある。たとえば正規表現の `g`・`y` などのフラグの変更は、利用側での動作を変えうる。タグ付きテンプレート、型アサーション、`satisfies`、初期化子の種類が変わる場合には、宣言と初期化子に応じた判定を使う。静的な object / array の中のスカラー値は別に判定する。

オブジェクトにプロパティを追加したときは、既存プロパティの値も照合する。たとえば `endpoint: "a b"` を `endpoint: "a  b"` に変えると、追加プロパティが未使用でも `ob.endpoint` を読む行に影響する。文字列リテラルの外側に空白を足しただけなら、読み取る値は変わらない。

TS と TSX のテンプレートリテラル型では、固定文字列に含まれる空白の数も公開型の一部になる。たとえば `` `a b${string}` `` の空白を2個にして `` `a  b${string}` `` にし、公開 `const` の初期化子も変えた場合、hook は `api.mod` を出し、影響を受ける参照を `impacts` に載せる。型注釈だけを変えた場合は `api.type_annotation` に入り、`--strict-public-type-annotations` を指定すると blocking になる。

### 元の場所から取り込めなくなった名前

TypeScript・JavaScript・Python で、再公開を消す・宣言を別のファイルへ移す・ファイルを改名する変更をして、古い import を直し忘れると、`review` は `api.rm` に出して hook を止める。宣言そのものは残っているので、宣言を比べるだけでは気付けない変更になる。

差分の前と後の両方で import の先をたどり、前だけ取り込めるものを直し忘れとみなす。

| 変更 | 残った import | 結果 |
| --- | --- | --- |
| `export { convert, round } from './rates'` から `round` を消す、名前を変える | `import { round } from './index'` | `api.rm` の `round` |
| `export * from './rates'` を消す、`export { convert } from` に絞る | `import { round } from './index'` | `api.rm` の `round` |
| `shop/__init__.py` の `from .rates import convert, to_int` から `to_int` を消す | `from shop import to_int` | `api.rm` の `to_int` |
| 関数やクラスを別のファイルへ移す | `import { round } from './rates'`、`from shop.rates import to_int` | `api.moved` でなく `api.rm` |
| ファイルを改名する、`index.ts` を消す | `import './rates'`、`from shop import rates` | `api.rm` に、モジュールの名前（`rates`・`shop.rates`）で 1 件 |

`api.rm` の項目には、残った行を `stale_imports` で添える。`api_changes.removed[]` と hook の `api.rm[]` で同じ形になる。`line` は 0 始まりで、`sites` は先頭の 5 件まで、`omitted` は省いた数。

```json
{"name":"round","kind":"function","file":"rates.ts","stale_imports":{"observed":1,"omitted":0,"sites":[{"file":"report.ts","line":0}]}}
```

import を全部直してあれば、移動は `api.moved` のままで、改名は何も出さない。元のファイルに `export { round } from './money'` や `from .money import to_int` を置いたときも同じになる。移動に合わせて `export { round } from './rates'` を `'./money'` に変えただけの再公開は、同じ宣言を公開し続けるので `api.mod` に出さない。使う側の残っていない再公開を消したときは `api.rm_dead` に分ける。Python では、`__init__.py` に書いた相対の import だけを再公開とみなす。

- 名前空間で受けた `rates.round`、`require` と `await import()` で受けた名前、Python のモジュールの属性も数える。`export * from` と `from … import *` は何段でもたどる。
- TypeScript の import の先は、相対のパスと、`tsconfig*.json`・`jsconfig*.json` に書いた `paths`・`baseUrl` で決める。入っていないパッケージの設定を `extends` していても、自身に書いてあるとおりに読む。`Button.ts` を `Button.ios.ts` と `Button.android.ts` に分けたときは、別の仕組みで取り込めるので数えない。
- Python の絶対 import は、取り込む側のフォルダとその上のフォルダ、`src` から探す。どこにも無ければ、経路の合うファイルが 1 つだけのときにそれとみなす。
- テストだけが古い import を残しているときも、宣言を直に消したときと同じく `api.rm` に出す。テストのファイルに置いた宣言の移動は、公開 API でないので出さない。

次のものは直し忘れに数えない。

- `catch` のある `try` の中の `require`、`.catch()` を付けた `import()`、`ImportError` に備えた `try` の中と `if TYPE_CHECKING:` の中の import
- `import('./rates').then((m) => m.round(1))` の `m.round`、`from shop.rates import *` で受けた名前、`mock.patch("shop.rates.to_int")` のような文字列
- 取り込む側のファイルだけを移して、その中の相対のパスを直していない import

`@/rates` のような別名が設定に無いときと、リポジトリの中のパッケージを `package.json` の名前で取り込むときは、先を決められないので止めない。消えた名前を取り込んでいるように見えれば、`truncations` に `unresolved_imports` として行を載せる。

#### package・namespace・module の名前で指す言語

Java・Kotlin・C#・PHP・Go・Ruby・C++ では、宣言を別の package へ移すか、`package`・`namespace`・`module` の名前だけを変えたときも、元の名前のままの行を `api.rm` に出す。クラスを移しただけの変更は、宣言の名前と引数が変わらないので、宣言を比べるだけでは何も出ない。

| 言語 | 元の名前を書く形 |
| --- | --- |
| Java・Kotlin | `import shop.Rates`、`import shop.*`、`import static shop.Rates.one`、`shop.Rates.one()`、同じ package から import なしで使う `Rates` |
| C# | `using Lib;`、`global using Lib;`、`using C = Lib.Calc;`、`using static Lib.Calc;`、`Lib.Calc.One()`、囲む名前空間の `Calc` |
| PHP | `use Lib\Calc;`、`use Lib\{Calc};`、`use function Lib\total;`、`\Lib\Calc::one()`、同じ名前空間の `Calc` |
| Go | `import "example.com/m/calc"` と `calc.One()`、`import . "…"`、同じ package の `One()` |
| Ruby | `Shop::Rates.new`、`include Shop`、開き直した `module Shop` の中の `Rates` |
| C++ | `lib::total(1)`、`using lib::total;`、`using namespace lib;`、`int lib::total(int value) { … }`、囲む名前空間の `total(1)` |

宣言の名前は、使う側の書く修飾名（`shop.Rates`、`Lib\Calc`、`Shop::Rates`）で出す。`import shop.*;` と `using Lib;` は、その名前空間が無くなったときに、名前空間の名前で 1 件にまとめる。取り込みの行が壊れているときは、それを通した利用を重ねて出さない。Java と Kotlin は、互いの宣言を使えるので一緒に調べる。

元の名前で指せる宣言が 1 つでも残っていれば出さない。同じ package の中でファイルを分けた変更、Kotlin の `typealias`、C++ の `namespace lib = core;` と `using`、Ruby の `Shop = Money`、PHP の `class_alias` が当たる。Go で package の名前だけを変えたときは、別名を付けた import は壊れないので出さない。

次のものは数えない。

- PHP の、使わない `use` と、今の名前空間の関数や定数を修飾なしで使う行（無ければ組み込みのものを指すため）
- 別の名前の宣言が手元にあるファイルの、修飾していない同じ名前
- 文字列やコメントの中の名前、Ruby の `const_get` と `autoload`、C# の `[Calc]` のような属性
- C++ で、`using namespace lib;` をヘッダーに書き、それを取り込む側で使う `total(1)`
- 構文エラーのあるファイルの、取り込みの行を除いた利用
- Ruby の `require_relative`、PHP の `require`、C と C++ の `#include` のように、ファイルのパスで取り込む行

Swift には、ソースに書く package の名前が無いので対象にしない。Rust のモジュールの改名と移動は、`impact` の[消した宣言の残った利用](#消した宣言の残った利用)で追う。

### JavaScript / TypeScript の削除と相対でない import

消した export の名前の残った出現が、どれも別のものを指すと証明できれば (同じ名前を宣言する別のモジュールに解かれる import など)、`removed_dead`（hook では `api.rm_dead`）にする。相対でない指定子 (`@/net/transport` やパッケージの名前) は、リポジトリの `tsconfig*.json` / `jsconfig*.json` と、その `references` の先、解析するディレクトリに無ければ祖先のいちばん近い `tsconfig.json` / `jsconfig.json` で解く。設定は TypeScript と同じく読む。`extends` (相対パスと、package.json に `exports` の無い node_modules のパッケージ) を辿って `paths` と `baseUrl` を継承し、`${configDir}` も展開する。指定子には `paths` の完全一致のキーか、当たるパターンのうち接頭辞の最も長いものを使い、どのキーにも当たらないときだけ `baseUrl` を使う。既定の解決の方式は TypeScript 5 と 6 で違うので、候補は node10・bundler・classic (参照ファイルの祖先のディレクトリにある同名のファイルも探す) のどれで解いても入るように集める。宣言ファイル・拡張子の読み替え・ディレクトリの index・もう無いファイルも候補に入れる。どの設定でも候補に削除したファイルが無く、存在する候補がどれもその名前を export しているときだけ、import が別のものを指すと証明する。

パッケージの名前の import は、どの設定もローカルのファイルへ差し替えず、import するファイルのディレクトリから解析するディレクトリまでの祖先の `package.json` のどれかの registry の依存にあるときだけ外部パッケージとみなす。ワークスペースのパッケージの `package.json` の依存は、そのパッケージのファイルから数え、ほかのワークスペースのパッケージにだけ書いた依存は、hoisting で解決されても数えない。ワークスペースのパッケージ、`file:` / `link:` / `workspace:` の依存、ローカルのパスを指す `overrides` / `resolutions` / `pnpm.overrides`、`node_modules` の外に設定した `typeRoots` の下のパッケージ (宣言ファイルを消したものを含む)、依存に無いパッケージは証明しない。ほかにも次のときは blocking の `removed` (`api.rm`) のままにする。読めない・解けない設定がある (辿れない `extends`、`[""]` 以外の `moduleSuffixes`)。`node16` / `nodenext` の設定で指定子がローカルに解ける (ES module のファイルでは拡張子を補わない)。classic になり得る設定で、ディレクトリを経てしか解けない。当たるパターンの置換先にファイルが無く、`node_modules` や `package.json` の `imports` (`#` の指定子) へ解決が進む。候補のパスが symlink や `package.json` のあるディレクトリを通る。その先へ進む前の候補に、削除したファイルがある。どの設定も解かない別名は、バンドラーだけが解くものかもしれないので、これも証明しない。TypeScript の版で `paths` の読み方が違うところ (TypeScript 6 は空の捕獲で `*` を置き換えない) は、どちらの読み方でも成り立つことを求める。一覧を読めないディレクトリがあっても、これらの import は証明しない。バンドラーの別名・Jest の `moduleNameMapper`・`package.json` の外のパッケージマネージャの設定 (pnpmfile、`pnpm-workspace.yaml`) は、これらのファイルと一致するものとして扱う。パッケージの名前の後に `.` や `..` の区切りが続く指定子 (`pkg/../src/x`) は外部パッケージとみなさない。パスは大文字小文字と Unicode の正規化を区別せずに比べる。ASCII の文字は大文字小文字を区別せず、ASCII へ畳み込まれる文字 (KELVIN SIGN や `ß` など) は展開し、ほかの ASCII でない文字の並びどうしは、ファイルシステムの規則を正確には再現できないので、同じかもしれないものとして扱う。

相対の指定子は、TypeScript と Node が試し得る全てのファイルに展開する。指定子の拡張子と同じ種類の拡張子（`./x.ts` でも `x.d.ts` と `x.js` を試す）、宣言ファイル（`.d.ts`・`.d.mts`・`.d.cts`・`index.d.ts`・`name.d.css.ts`）、node10 の付け足した名前（`x.js.d.ts`）である。設定が相対の探索を変える（`[""]` 以外の `moduleSuffixes`、2 つ以上の `rootDirs`）とき、または指定子のディレクトリに `package.json` がある（`types`・`typesVersions` が別のファイルを指し得る）ときは、相対の import を証明に使わない。設定は `extends` の先まで確かめる。解析するディレクトリの外の設定と、入っていないパッケージの設定は探索を変えないと仮定する（信頼の境界）。中を指すのに読めない設定（symlink など）と、JSONC として解けずに `extends` を辿れない設定は、探索を変えうるとみなす。宣言ファイルの中の `declare` の宣言（`export declare class`・`declare const`・メソッドのシグネチャ）は、そのファイルの宣言として数える。

### TypeScript の `stripInternal`

TypeScript のファイルをコンパイルする設定が `stripInternal` を有効にすると、前のコメントに `@internal` のある宣言は、出力する宣言ファイルから消える。`api_changes` は、ファイルのディレクトリから祖先へ上り、ファイルを入力に含む `tsconfig*.json` / `jsconfig*.json`（`files`・`include`・`exclude` を TypeScript のワイルドカードの規則で読む。`extends` で継いだものも。`exclude` をどこにも書かなければ、TypeScript と同じく `outDir`・`declarationDir` を除く）のあるいちばん近いディレクトリで決め、そのどれかが `stripInternal` を有効にすれば消す（宣言は `tsconfig.build.json` のような別名の設定で出すことが多い）。設定は入力が import で取り込むファイルの宣言も出すので、入力から取り込みで届くファイルも入力と同じく数え、取り込みで届く近い設定は祖先の設定より先に決める（後述）。ファイルを含まず、取り込みでも届かない設定は、判定を止めず、数えもしない。設定は実効値で読む。設定自身の値が継いだ値より優先し、配列の `extends` は後ろの設定が優先し、`null` は既定に戻し、`extends` は解析するディレクトリの外も辿る。`api_changes` は、宣言ファイルを使う利用者から見た API として比べる。`@internal` の export・`export { name }` 文・クラスのメンバー・オーバーロードが全て `@internal` の関数を除き、シグネチャと互換の判定は、インタフェースと object 型の `@internal` のメンバーと、タプルの `@internal` の要素（メンバー・引数・戻り値の中も）を除いたソースで行う。除くのは宣言ファイルに型をそのまま写す位置だけで、式の中の型（型を書かない `const` に代入したアロー関数の引数など）は推論した型として出るので `@internal` のメンバーも残る。名前の無い `export default` のクラスと関数は宣言で、`typeof` の型の型引数はそのまま写す。mapped type の節は宣言ではないので残る。証明が読み込んだ内容（呼び出しの在庫）との照合は、元のソースで行う。そのため `@internal` の付け足しは、その宣言の削除と同じ区分になる。export はリポジトリの中の参照が残れば `api.rm`、残らなければ `api.rm_dead`、メンバーはそれを含む型や関数の変更である。TypeScript と同じく、JSDoc に限らず `@internal` を含むコメントを数え、leading comment は前のトークンの後の、コメントの外の最初の改行より後に始まるコメントとする（前の宣言の行のコメントと、その行から始まる複数行のコメントの後ろは数えない）。消えるメンバーは、区切りとその行のコメントも一緒に消える。手書きの宣言ファイルは出力しないので `@internal` の宣言も残り、読めない・解けない設定は、ファイルを含み `stripInternal` を有効にしない設定として扱う。`@internal` のクラスのメンバー (フィールド・メソッド・アクセサ・メソッドの宣言・index signature)・enum のメンバー・個々のオーバーロードの宣言も、クラス・enum・オーバーロードの signature から除く (残る enum のメンバーの値は、除く前の宣言から求める)。パラメータプロパティの `@internal` はまだ追わない。

設定が取り込みで届くファイルを求めるため、`api_changes` は設定の入力を TypeScript と同じく列挙し（`allowJs`。`jsconfig.json` は既定で有効にする。同じ名前の拡張子の優先。`a.d.ts` より `a.ts`。ワイルドカードは、パターンに書かなければ `.min.js` に当たらない）、入力から TypeScript がプログラムに足す取り込みを辿る。import・export の宣言（`import type`・副作用の import・`export … from` も）、`import x = require()`、式と型の `import()`、JavaScript の `require()`、先頭の `/// <reference path>` である（`declare module "./lib"` のようなモジュールの拡張は、名前を解くだけでファイルを足さない）。指定子ごとに、TypeScript が実際に選ぶ 1 つのファイルを、先の候補が無いことを確かめて決める。拡張子の置き換え（`./a.js` は `a.ts`・`a.tsx`・`a.d.ts` を先に試す）、拡張子の補い、ディレクトリの `index` を、実効の解決の方式の順で試す（`node10` はディレクトリも含めて TypeScript の候補を JavaScript より先に終え、`bundler` は一緒に試し、`node16` / `nodenext` は参照元の形式と構文で ESM（拡張子を補わず、ディレクトリを解かない）か CommonJS で解き、`classic` はファイルだけを解く）。既定の方式が TypeScript 5 と 6 で違う設定（`moduleResolution` の無い `module: "esnext"` など）は、あり得る方式のどれでも同じファイルを選ぶときだけ辿る。宣言ファイルと JavaScript のファイルも辿るが（JavaScript は `allowJs` のときだけ）、消すのは TypeScript のソースだけである。相対でない指定子は、TypeScript が `node_modules` を探す前に、`paths`（当たったパターンの置換先を順に。最初の `*` は TypeScript の `String.prototype.replace` と同じく置き換え、空の捕獲では置き換えない）か、当たらなければ `baseUrl` の下で解く。TypeScript が合成する取り込み（`importHelpers` の `tslib` と JSX の runtime）は、TypeScript がそれを足すファイル（JavaScript のファイルと、宣言ファイルでないモジュール。`import.meta` もモジュールの根拠になる。`isolatedModules` なら宣言ファイルでない全てのファイル）で辿り、`moduleDetection` でモジュールになり得るスクリプトか、`@jsxRuntime`・`@jsxImportSource` の pragma のあるファイルで合成の取り込みがファイルを足し得るなら、その設定は決められないものとする。TypeScript と同じく、同じ宣言ファイルで `declare module` で宣言したモジュールの名前の取り込みは、その ambient module に解かれ、ファイルを足さない。`allowJs` の無い JavaScript、`jsx` の無い `.tsx`、`node_modules` の下（外のライブラリ）は何も足さず、`node_modules` にしか解けない相対でない指定子も何も足さない。辿り切れない取り込み（`package.json` の自身の名前と `#` の imports、`package.json` のあるディレクトリ、パスの途中の symlink（TypeScript はリンクのパスのまま解くので、その先が取り込むファイルが変わる）、`node_modules` の外の `typeRoots`、project の `references`、読めない・解析できないソース、10,000 件を超えるファイル）がある設定は、届くと示せないファイルをコンパイルするかもしれないし、しないかもしれない。そうしたファイルは、どちらでも消えるときだけ消し、それ以外は判定を決められないものとして申告する（届くと示せたファイルは数える）。

差分の旧版は base の版の設定で、新版は今の設定で判定する。Git のルートの中の base の版の設定は base の tree から読み (base に無い設定を作業ツリーで補わない)、Git のルートの外と `node_modules` の下の設定は、旧新とも今のファイルシステムから読む。Windows と macOS では、大文字小文字だけが違うパスもファイルシステムと同じく解く。旧版の取り込みも base の tree で辿る (ソース・ある候補・`package.json`)。base の tree の symlink と submodule は判定できないものとする。差分が JSON (`tsconfig*.json` / `jsconfig*.json`、それが継ぐ設定、`package.json`) を変えるか rename するか、TypeScript・JavaScript のソースを足す・消す・rename するか (空のファイルも)、その取り込みを変えると (どれも設定が取り込みで届くファイルを変え得る)、差分に無い追跡した TypeScript のソースのうち `@internal` を含むものを旧新の設定と取り込みで判定し、判定が変わるソースを、変えたファイルとしては数えずに変更ファイルと同じく比べる (`stripInternal` を有効にするか、出力の設定の入口から取り込むと、消える宣言が `api.rm` / `api.rm_dead` / `api.mod` に出る)。内容が同じ rename も、旧新のパスで判定が違えば同じく比べる。生成物は通常どおり除き、比べ直すのは 10,000 件・1 つ 2 MiB・合計 64 MiB まで。base の版の設定は、そうしたソースが見つかってから読む。判定を決められないときは、判定の違いだけから変化を結論しない。差分に無いソースは比べず、変えたソースは項目ごとに当て方を決め、どちらの判定でも壊れ得るソースの変化を出す。新版は消し旧版を決められなければ、旧版も新版のソースで変わらない `@internal` の項目を消す (`@internal` の宣言を消したり変えたりした変化は出す)。旧版が消し新版を決められなければ、新版も消す。旧版が消さないか決められず新版も決められなければ、旧版は何も消さず、新版はこの差分で `@internal` を付けた項目だけを消す (付け足しを削除として出す)。判定を決められなかった変えたソースは `truncations` の `ts_strip_internal_unavailable` (hook では `trunc[].r`) で申告し、比べ直せなかった差分に無いソース・読めなかったソース・上限を超えた比べ直しは、それぞれ 1 件にまとめて申告する。

### TypeScript のクラスのメンバー・enum のメンバー・オーバーロード

TypeScript のクラスの宣言ファイル (`.d.ts`) にはクラスの公開の形が、enum の宣言ファイルにはメンバーと値が出る。`api_changes` はその形を signature にする。クラスは、見出し (デコレータを除く)、コンストラクタの可視性とシグネチャ、公開のフィールド (パラメータプロパティを含む)・アクセサ・index signature・実装の無いメソッドの宣言 (abstract のメソッドと ambient の宣言) を名前の順に並べたもの。enum は、見出しと、宣言順のメンバーと値 (暗黙の値も求めるので、`A` の後の `B` と `B = 1` は同じ)。通常のメソッドは従来どおり別のシンボルで、アクセサはクラスの形に入り、メソッドとしては報告しない。`private`・`#private` のメンバーと実装は入れない。型注釈の無いフィールドは初期値で型を決める。単純なリテラルはその型 (`readonly` のフィールドはリテラルそのもの)、ほかの初期値は字面で比べる。コンストラクタの引数は宣言ファイルの形で比べる (修飾子を除き、初期値のある引数は optional)。`private` のコンストラクタは引数を隠し、`extends` の無いクラスの引数の無い公開のコンストラクタは、コンストラクタが無いのと同じ。関数・メソッドにオーバーロードの宣言があれば、宣言ファイルと同じく、そのオーバーロードを宣言順に並べたものを signature にし、実装のシグネチャは入れない。

クラス・enum のメンバーの変更は、差分の中で閉じる判定と同じファイルの中だけとする判定より先に決める。リポジトリの外の利用 (フィールドの読み書き・`implements`・派生クラス・`Record<Mode, T>`・網羅的な `switch`) はその差分では直せないため。見出しとコンストラクタと既存のメンバーを変えずに optional のフィールドを足しただけなら、理由 `ts_class_optional_members_added` の `mod_compat` にする。ほかのメンバーの変更 (削除・型や修飾子の変更・必須のメンバーやメソッドの宣言の追加・コンストラクタの変更・enum のメンバーの追加・削除・並べ替え・値の変更) は blocking な `api.mod` にする。見出しだけの変更は従来どおりに判定する。変更の前後のどちらかでオーバーロードのある関数・メソッドは、単一のシグネチャを前提にする互換の判定と、呼び出し側が同じ差分で追随したとする判定を使わず、blocking な `api.mod` にする (同じファイルの中だけで使う関数は従来どおり除く)。オーバーロードの足し引きと並べ替えは、呼び出しが選ぶオーバーロードと、そこから推論する型を変え得るため。

### Rust の構造体のフィールド

Rust の構造体の `api_changes` の signature は、先頭行ではなく公開の形を示す。`#[repr]`・`#[non_exhaustive]`（`#[cfg_attr]` の中も）、可視性、型の引数、`where` と、フィールドである。名前付きの `pub` のフィールドは名前と `#[cfg]` の順（構造体の有る設定のどこかで `repr(C)` が効く構造体は宣言の順）に並べ、タプル構造体は最後の `pub` のフィールドまでの位置を並べ（`pub` でないフィールドは `_`）、残りの `pub` でないフィールドを `..`（`#[cfg]` と一緒に）で示す。コメントは捨て、続いた空白は 1 つにするが、トークンの切れ目の空白はソースにあったところにだけ残すので、`pick!(& &u8)` と `pick!(&&u8)` は別の表示になる。旧新の形は [Cargo の SemVer の手引き](https://doc.rust-lang.org/cargo/reference/semver.html) に沿って比べる。クレートの外の利用者を壊し得る変更は、同じ diff でリポジトリの中の利用を全て直しても、blocking な `api.mod` にする。クレートの外の構造体式・パターン・フィールドの読み書きは直らないためである。

- `pub` のフィールドの削除・改名・型の変更・制限（`pub` から `pub(crate)` など）と、`#[cfg]` の変更。名前付きのフィールドは名前と `#[cfg]` の組で対応させ、`#[cfg]` で分けた同じ名前のフィールドはそれぞれを比べる。同じ名前と `#[cfg]` の `pub` のフィールドが 2 つあれば、対応を決められないので blocking に残す
- クレートの外から構築できる構造体への `pub` のフィールドの追加
- タプル構造体の `pub` のフィールドの位置の移動（前のフィールドの `#[cfg]` の変更による移動も）
- 構築できた構造体を構築できなくする変更: 最初の `pub` でないフィールド、`#[cfg]` の付いた `pub` でないフィールド、`#[non_exhaustive]`（`#[cfg_attr]` の中も）の追加
- 形（ユニット・タプル・名前付き）と可視性の変更
- 型の引数の削除、既定値の無い型の引数や境界の付いた型の引数の追加、ライフタイムの引数の増減、既定値の変更と削除、トレイトの境界を強めること（`?Sized` を外すことを含む）、`where` の述語の追加、寿命の境界（`'b: 'a`・`T: 'a`）の付け外し。構造体を使う側は寿命の境界を暗黙に当てにしているため。`#[cfg]` の付かないフィールドから推論される境界（`&'a T` のフィールドがあるときの `T: 'a`。`pub` でないフィールドも）は、書いても書かなくてもあるものとして比べ、signature に `/* implied: T: 'a */` として示すので、`pub` でないフィールドの変更で無くなるときも報告する。`#[cfg]` の付いたフィールドから推論される境界は、条件と一緒に示して比べる。推論でたどるのは参照・ポインタ・タプル・配列・スライスだけで、名前の付いた型の中はたどらない。関連型の射影の別名かもしれず、射影の境界はその引数の境界にならないためである。見つけるのに型の検査が要る暗黙の境界（`&'a Vec<T>` のような名前の付いた型・関数ポインタ・トレイトオブジェクト・マクロを通るもの）は、自動トレイトや分散と同じく追わない。`?Sized` の型の引数に書いた寿命の境界は、その引数に渡す `dyn Trait` の既定の寿命も決めるので、フィールドから推論されても残すことを求める
- `#[repr]` を外すこと、`repr(packed)`・`repr(align)` の付け外し、`repr(C)` の構造体の `pub` のフィールドの並べ替えと、旧い `pub` のフィールドより前への `pub` のフィールドの追加（旧いフィールドの位置がずれる）。順は、`#[cfg]`・`#[cfg_attr]` の条件の設定のうち、構造体が有り `repr(C)` が効く (`align`・`packed` と一緒でも) 設定ごとに、同時に有るフィールドどうしで比べるので、`#[cfg]` で分けた同じ名前のフィールドの間の並べ替えや、`repr(C)` が効く設定に無いフィールドの並べ替えは変更にならない。`align`・`packed`・`transparent` だけでは、既定のレイアウト (か、唯一の大きさのあるフィールドのレイアウト) のままなので、順を約束しない。enum・union と同じく、`#[repr]` は構造体の有る設定ごとに、そこで効く項目で比べ、`repr(Rust)` は既定の表現とする

今の利用を壊さない変更は `mod_compat` の理由 `rust_struct_shape_compatible` にする。構築の制限を緩めること（最後の `pub` でないフィールドや `#[non_exhaustive]` を外す）、クレートの外から構築できない構造体への `pub` のフィールドの追加、トレイトの境界を緩めること、型の引数に既定値を付けること、境界が無く、既定値で置き換えても `pub` のフィールドの型が変わらず、既定値が見た目から大きさの決まった、今のどの利用でも正しい型である型の引数の追加（`Foo(pub u8)` から `Foo<T = u8>(pub T)`。既定値は `str` 以外の基本型・`()`・構造体の引数を含まない参照やポインタや関数ポインタ・それらのタプルと配列・大きさの決まっていることを求める今の型の引数に限り、`Box<T>` のような名前の付いた型とマクロを含む型は数えない。`?Sized` の引数は前の引数そのものを既定値にしてよい）、`#[repr]` の無い構造体への `repr(C)`・`repr(transparent)` の追加、全てのフィールドが `pub` でない構造体のタプルと名前付きの間の変更である。型の引数の改名（`for<'a>` が束縛するライフタイムも）、`::std::marker::Sized` を明示すること、整形、`r#` の表記、同じ `#[repr]` の項目の別の書き方（`packed` と `packed(1)`、最大のものが効く複数の `align`、既定の表現である `repr(Rust)`）、`repr(C)` の無い構造体 (`align`・`packed`・`transparent` だけを含む) の名前付きのフィールドの並べ替え、すでにクレートの外から構築できない構造体の `pub` でないフィールドの変更（手引きのとおり `repr(C)` でも）は報告しない。マクロの引数の中は、マクロが字面で照合するので字面のまま比べる（`r#T` と `T`、ドキュメントコメントと普通のコメントは別）。derive と構造体自体の `#[cfg]` は形に含めない (`#[cfg]` の変更は項目の有る設定として比べる。[Rust の項目の有る設定](#rust-の項目の有る設定) を参照)。`Send`・`Sync` などの自動トレイトと型の引数の分散は、`pub` でないフィールドや別の場所で定義した型まで含む全てのフィールドの型から決まるので、追うには型の検査が要り、対象外とする。形を読めない構造体（型の引数に属性があるなど）は宣言全体を signature にし、変われば blocking に残す。マクロが生成する構造体は解析しない。公開 API 面の外の構造体（bin だけのクレート、どこからも再公開しない private module）は、従来の規則のままである。

### Rust の enum の variant

Rust の enum の `api_changes` の signature は、先頭行ではなく公開の形を示す。`#[repr]`・`#[non_exhaustive]`（`#[cfg_attr]` の中も）、可視性、型の引数、`where`、variant のフィールドから推論される寿命の境界と、variant（`#[cfg]`・`#[non_exhaustive]`・形・フィールド・書いたとおりの discriminant）である。variant は discriminant の値を観測できるときは宣言の順、できないときは名前の順に示し、名前付きのフィールドは名前の順（`repr(C)`・`repr(<int>)` の enum は宣言の順）にする。

旧新の形は、Cargo の SemVer の手引きと Rust の参照に沿って、設定ごとに比べる。`#[cfg]` と `#[cfg_attr]` を述語（`all`・`any`・`not` と、`unix` や `feature = "x"` のような原子。`#[cfg_attr(P, cfg(Q))]` は `not(P) or Q`、入れ子の `#[cfg_attr]` は述語を合わせる）として読み、原子の真偽の組み合わせごとに、その設定で有る variant・フィールド・`#[non_exhaustive]`・`#[repr]` を作る。設定の中では、variant と名前付きのフィールドは名前、タプルのフィールドは位置で対応させる。どれかの設定を壊す変更は、同じ diff でリポジトリの中の利用を直しても blocking な `api.mod` にする。クレートの外の構築と `match` は直らないためである。

- variant の削除・改名・形（unit・タプル・名前付き）の変更。有った設定で無くすことも含む。フィールドの無い `#[non_exhaustive]` の variant は、クレートの外で構築できず照合も `V { .. }` だけなので、フィールドを持たせてよい
- `#[non_exhaustive]` の無い enum への variant の追加（網羅的な `match` を壊す）
- `#[non_exhaustive]` の無い variant へのフィールドの追加と、フィールドの削除・改名・型の変更・タプルのフィールドの位置の変更
- enum と variant への `#[non_exhaustive]` の追加
- `as` を使えなくすること（有る variant の全てにフィールドが無く、書いた discriminant が unit の variant にだけあり、`#[non_exhaustive]` の variant が無い設定では、クレートの外から `as` で変換できる）と、`as` か `repr(C)`・`repr(<int>)` のレイアウトでクレートの外から観測できる discriminant の値の変更。途中への variant の追加は後ろの暗黙の値をずらす
- `#[repr]` の削除と変更、`repr(C)`・`repr(<int>)` の enum の variant の名前付きのフィールドの並べ替え
- 可視性の変更と、構造体と同じ型の引数の変更

どの設定でも今の利用を壊さない変更は `mod_compat` の理由 `rust_enum_shape_compatible` とする。既存の値と `as` を保った `#[non_exhaustive]` の enum への variant の追加（variant から `#[cfg]` を外して、無かった設定に足すのも）、`#[non_exhaustive]` の variant への名前付きのフィールドとタプルの末尾のフィールドの追加、enum と variant の `#[non_exhaustive]` を外すこと、既定の表現の設定に `repr(C)`・`repr(<int>)`・`repr(C, <int>)`・`repr(transparent)` を付けること（無条件でも、`#[cfg_attr]` でも、`#[cfg_attr]` の条件を広げても）、互換な型の引数の変更である。整形・コメント・型の引数の改名・`r#`、どの設定も変えない `#[cfg]` の書き換え（`#[cfg(P)]` と `#[cfg(not(P))]` で分けた variant をまとめるなど）、値を観測できない enum の variant の並べ替え、`repr(C)`・`repr(<int>)` でない enum の名前付きのフィールドの並べ替え、同じ値の discriminant の書き方、derive・helper 属性（`#[serde(..)]`・`#[default]`）・`#[doc(hidden)]` は報告しない。

discriminant の値は、設定ごとに有る variant から求める。整数のリテラル（符号・接尾辞・`_` を許し、`repr(u128)` の enum の `i128` を超える値も）と、前に有る variant からの暗黙の `+ 1` である。リテラルでない discriminant は書いたとおりに比べ、同じ式から同じ数だけ後ろの variant を同じ値とみなす。式が名指す定数の変更は追わない。1 つの値しか取らない鍵（`target_os`・`target_arch`・`target_env`・`target_abi`・`target_endian`・`target_pointer_width`・`target_vendor`・`panic`）の原子は同時に真にせず、`cfg(true)`・`cfg(false)` は定数とし、文字列の値は Rust と同じくエスケープと行の継続を解いた中身で比べる（`"x"`・`r"x"`・`"\x78"` は同じ）。解けない値の原子は、同じ鍵のほかの値と同時に真になり得るものとする。推論される寿命の境界も、設定ごとに有るフィールドから求めて比べる。旧い enum が無いか、同じ名前の variant かフィールドが 2 つ有る組み合わせは比べず、旧い enum がビルドできる設定で新しい enum に名前が 2 つ有るのは blocking にし、新しい enum が無い設定も、同じファイルで旧新の宣言を 1 つずつ組にしたとき (その設定は有る設定の比較で削除として出す) を除いて blocking にする。述語の原子が 16 を超える enum は blocking にする。enum 自身と同じファイルの囲む項目の `#[cfg]` は比べる設定を絞るが、構造体と同じく signature には含めない。その変更は enum の有る設定として比べる ([Rust の項目の有る設定](#rust-の項目の有る設定) を参照)。フィールドの型で決まる自動トレイト（`Send`・`Sync`）と分散、派生したトレイト（`Ord`・`Default`）の振る舞いは比べない。

### Rust の union

`symbols` は Rust の `union` を種類 `union` で報告し、`refs` は宣言の名前を定義として数えるので、`dead-code` と `api_changes` は公開の union を公開の構造体と同じく扱う。union の `api_changes` の signature は公開の形を示す。`#[repr]`（`#[cfg_attr]` の中も）、可視性、型の引数、`where`、フィールドから推論される寿命の境界と、名前の順に並べた `pub` のフィールド（`#[cfg]` と一緒に）、`pub` でないフィールドを示す `..`（`#[cfg]` と一緒に）である。`repr(C)` では全てのフィールドが先頭（offset 0）に置かれ、既定の表現ではレイアウトが決まっていないので、フィールドの順は示さない。

union の値は 1 つのフィールドで作り（`Value { number: 1 }`）、パターンも 1 つのフィールドを書く（`Value { number }`）。そのため構造体と違い、`pub` のフィールドを足しても、`pub` でないフィールドが有っても、クレートの外の構築とパターンは壊れない。旧新の形は、Cargo の SemVer の手引きと Rust の参照に沿って、enum と同じく設定ごとに比べる。`#[cfg]` と `#[cfg_attr]` を述語として読み、設定の中で有るフィールドを名前で対応させる。旧い union にフィールドが無いか同じ名前が 2 つ有る設定はビルドできないので比べない。どれかの設定を壊す変更は、同じ diff でリポジトリの中の利用を直しても blocking な `api.mod` にする。

- `pub` のフィールドの削除・改名・型の変更・制限（`pub` から `pub(crate)` など）。有った設定で無くすことも含む
- `#[repr]` の削除と変更（`packed`・`align` の付け外しを含む）
- その設定で全てのフィールドが `pub` の、`#[repr]` の付いた union へのフィールドの追加（`pub` でないものも。旧いフィールドと同じ型のものを除く）。公開のフィールドの型が大きさ・アラインメント・値渡しの ABI を決めていたので、足したフィールドで変わり得る。`pub` でないフィールドも有る union は、手引きが `repr(C)` の型の非公開のフィールドに認めるとおり、レイアウトを公開していない
- クレートの外から作れる union（`pub` のフィールドが有るもの）への型・定数の引数の追加。値は 1 つのフィールドで作り、式の推論に既定値は使われないので、フィールドの型が新しい引数を書いていても `Value { number: 1 }` が E0282 になり得る（`ManuallyDrop<Option<T>>` の `T` は `ManuallyDrop::new(None)` から決まらず、型の別名が射影を隠すこともある）。推論が保たれることは構文からは確かめられない
- 可視性の変更と、構造体と同じ型の引数の変更。旧い union がビルドできる設定で、新しい union が無いか、フィールドが無いか同じ名前が 2 つ有るもの

どの設定でも今の利用を壊さない変更は `mod_compat` の理由 `rust_union_shape_compatible` とする。`pub` のフィールドの追加とフィールドを `pub` にすること（上の `#[repr]` の union を除く）、`pub` のフィールドの `#[cfg]` を外すこと、既定の表現の union に `repr(C)` を付けること（無条件でも `#[cfg_attr]` でも）、互換な型の引数の変更である。フィールドの並べ替え（`repr(C)` でも）、`pub` でないフィールドの変更（上の `#[repr]` の union への追加を除く）、整形・コメント・型の引数の改名・`r#`、同じ `#[repr]` の項目の別の書き方（`packed` と `packed(1)`、`align(0x8)` と `align(8)`、最大のものが効く複数の `align`）、どの設定も変えない `#[cfg]` の書き換え、derive とドキュメントは報告しない。`repr(transparent)` は union では不安定なので、付けてよい表現として扱わない。構造体・enum と同じく、全てのフィールドの型で決まり、見つけるのに型の検査が要る自動トレイト（`Send`・`Sync` と `Copy` を導出できるか）・分散・`#[repr(align)]` の型を含むか（`repr(packed)` の型には入れられない）は比べず、union 自身と囲む項目の `#[cfg]` は比べる設定を絞るが signature には含めない。その変更は union の有る設定として比べ、同じファイルで旧新の宣言を 1 つずつ組にしたときは、旧い union にだけ有る設定をその比較に任せる ([Rust の項目の有る設定](#rust-の項目の有る設定) を参照)。形を読めない union は宣言全体を signature にし、変われば blocking に残す。

### Rust の inherent impl の見出し

公開の Rust の型の inherent `impl` のメソッドと関連定数は、impl の見出しが成り立つ型でだけ使えるので、見出しも契約に含めます (#307)。impl の型の引数に境界や `where` を足す (`impl<T> S<T>` から `impl<T: Copy> S<T>`)・対象の型を狭める (`impl S<u8>`)・読めない見出しにする変更は、見出しを添えた signature の blocking な `api.mod` に、境界を緩めるだけの変更は `mod_compat` の理由 `rust_impl_header_compatible` にします。型の引数の改名・`where` への書き換え・整形は報告しません。`impl Trait for Type` のメソッドは別の API 項目にしません。

別のファイルへ移した項目も、移動元と移動先の見出しを比べます。`#[cfg]` の分岐に分けた・まとめた impl は、片側が 1 つならそれと他方の各分岐を、両側が複数なら有る条件の等しい分岐どうしを比べ、どの分岐どうしを比べるか決められなければ blocking にします。同じファイルの中で対象の型の経路を書き換えた impl (`impl a::S` から `impl b::S`) は、別の型の impl として扱います。

型の引数を改名・並べ替えた見出しは、メソッドの signature (本体と引数のパターンを除く部分) と関連定数の型・値も同じように名前を付け直して比べ、違えば blocking にします。どこにも使われない寿命の引数は比べません。次の場合は、旧新の対応を確かめられないので保守的に blocking にします。

- 見出し・境界・メソッドの signature にマクロの呼び出しがあり、型の引数を改名・並べ替えたとき (マクロは引数に書かない型の引数も名前で使える)
- 戻り値が `impl Trait`・`async`・マクロの型の関数で、見出しが変わったとき (隠れた型が本体と境界で決まる)
- 型の位置 (`S<N>`・`Bound<N>`) に書いた const の引数を改名したか、その引数の位置が変わったとき (同じ名前の型と区別できない。定数の値の中だけなら値の変更)
- 使われる寿命の引数の数が変わったとき (寿命の関係からの同値は確かめない)
- 対象の型を一般化したとき (`impl S<u8>` から `impl<T> S<T>`。型の照合と境界を満たすかは確かめない)

### Rust の公開シグネチャから届く型

private module の型も、公開関数の引数・戻り値、公開フィールド、enum のバリアント、trait のメソッド・関連型、impl の公開の関連定数の型、公開の項目を持つ impl の対象の型の引数 (`impl Public<S>` の `fn new() -> Self` から届く `S`) (#315) から届けば公開 API 面に含める。型ごとに module と名前を保持し、named import・別名・再公開・型別名をたどる。届いた型の公開メソッドが返す別の型にも伝播するため、名前を外から書けない型のメソッド変更も検出できる。

子 module と `pub use` の cfg が一致する場合は、祖先・宣言・子の内部属性を含め、use の有効時に子も存在することを確認して相対経路を解決する。cfg の式はトークン列を保った必要条件として比較し、Boolean 式の同値変形は行わない。同じスコープに glob があっても、すべての取り込み先とその先の glob に対象の型名が無いと示せれば、外部 crate の再公開をローカルの公開経路から除く。別名や条件付き宣言も調べ、未知の glob・マクロ・属性、`no_implicit_prelude`、self crate の別名などで証明できなければ公開面からの除外を保留する。

private フィールド・private メソッドの戻り値や、関数本体にだけ現れる `impl Trait` の具体型は公開経路に含めない。型マクロ、解決できない関連型や import の循環などで公開範囲を確定できない場合は、API 変更を保守側に残す。旧側と新側はそれぞれの snapshot から判定し、ステージ済みの解析にも適用する。

項目マクロや未知の属性が公開項目を生成し得る場合も、公開面からの除外を保留する。標準の derive・属性の名前は、同名のマクロ定義や named import、外部の glob で置換され得ないことを確認する。

### Rust の inherent impl の項目の公開範囲

inherent `impl` の公開の項目 (メソッド・関連関数・関連定数) は、impl を置いた module でなく、impl の対象の型を通して使う。impl を非公開の module に置いても (`mod impls;` の `impl crate::S { pub fn make() }`)、型 `S` が公開なら crate の外から `S::make()` と呼べる。そこで、置いたファイルの module の経路と再公開による判定が公開 API 面の外とする impl の項目も、impl のあるスコープで対象の型の経路 (`crate::S`・`super::S`・`use … as` の別名・glob) を旧新それぞれの lib crate で名前解決し、型が外と確かめられなければ公開 API 面の中とする。追加・削除・signature の変更・有る設定の変化と、module の宣言の変化による出入り (#314) のどれも、これで出す (#315)。

- 型を外と確かめるのは、型が `pub` でない (`pub(crate)`・`pub(super)` なども。`pub` でない型の値は、公開の関数が返しても crate の外では使えない) か、型そのものの公開 API 面の判定 (非公開の module の型で、再公開も、公開の signature からの到達も無い。[Rust の公開シグネチャから届く型](#rust-の公開シグネチャから届く型) を参照) が外とするとき。
- 型を決め切れない (経路で書かれていない型、型別名、項目を置き換え得る属性 (属性マクロなど。`derive` は項目を足すだけなので数えない) の付いた定義、impl の項目の有る設定 (宣言自身の条件と、impl のファイルを置く module の経路の条件) のどこかで無い定義や取り込み (経路の module の区切りの別名、glob の先の取り込み、条件付きのファイルを含む。無い設定では glob などの別の束縛に替わり得る)、impl か囲む項目に付いた属性マクロ (展開が対象の型を書き換え得る)、外の crate の経路、lib の root が旧新で違う) ときと、型そのものの公開 API 面を外と決めない (非公開の inline module の中の型など) ときは、公開として扱う (報告する)。設定は、Cargo の feature の間の関係 (`extra = ["base"]`) を使わず、feature をそれぞれ独立として数える。

置いた module の判定が公開とする impl の項目は、対象の型が外でも今までどおり出す (同じファイルに宣言した `pub` でない型の項目は、今までどおり公開の項目に入れない)。型を外と言い切るには、impl のファイルの全ての置き場 (`#[path]`・`include!`、別の crate からの `#[path]` を含む) と型が届く全ての経路を確かめる必要があるため。同じ理由で、非公開の module に置いた impl のファイルを `#[path]`・`include!` で別の module にも置く場合は、規約の置き場で対象の型を解く (今までと同じく、別の置き場の公開範囲は見ない)。型の公開範囲が変わっても、変えていない impl の項目を追加・削除として出すことはしない (型そのものの追加・削除として出る)。

### Rust の内部モジュールの定数値変更

Rust の `pub const` / 非 `mut` の `pub static` は、同一パスの通常変更で名前・型・可視性・binding kind が変わらず、初期値だけが変わった場合、既存の `api_changes.const_value_changes`（hook では `api.const_value`）へ分類する。Cargo のbin-only crateやlibraryのprivate moduleにある場合も、外部API面から除く処理より先にこの値変更の情報を保持する。既定のhookでは、この分類だけを理由に未更新参照で停止しない。`--strict-public-const-values` を付けると同じ分類をblockingとして扱う。

これは値変更のポリシー分類であり、互換性の証明や外部への公開の証明ではない。`added` / `removed` / `modified` の公開面の判定は維持し、型・可視性・`static mut`・曖昧な対応はこの補正で降格しない。移動やrenameは従来の検査経路を使う。通常出力とstagedのhookにも同じ分類を使い、`refs`の出現契約は変えない。

### Rust の非公開の定数の初期値だけの変更

API 差分の対象にならない Rust の const / 非 `mut` の static（可視性なし・`pub(crate)`・`pub(super)` など。ファイル直下か `mod` の直下に限る）は、impact が初期値だけの変更を旧新の宣言で確かめる。同じパスの旧新でその名前の宣言がそれぞれ 1 つだけあり、初期値を除いた宣言（可視性・`const` / `static`・名前・型）、外側の属性、囲む `mod`、ファイルと `mod` の内側の属性、型に現れる名前を束縛しうる同じスコープの `use`・グロブ `use`・宣言（比べる宣言に現れる名前もたどる。`use` の取り込み元、型別名の先、配列長の定数、構造体のフィールドの型、`const fn` が呼ぶ関数など）が同じなら、初期値だけの変更と扱う。同じファイルのほかの差分（テストの追加、テストのモジュールの `use` の追加、テストの外の関数の追加）には依らない。

ファイル直下の非公開定数の初期値を変えたとき、別パッケージのバイナリに同名の識別子があっても、ソースの配置と Cargo の依存関係から変更元に届かないと確認できれば、impact はその出現を除く。開発依存から変更元に届く場合や、ライブラリと共有するソースには、この除外を適用しない。

この定数の参照は、`const` の付かない関数の本体で値をそのまま消費するもの（関数やメソッドの呼び出しの引数・戻り値・本体の末尾・`ref` の無い変数の初期化・代入の右辺・二項演算・`-` / `!`・条件・キャストなど。フィールドの読み出し・括弧・タプル・配列・構造体・範囲・コンストラクタ（名前が大文字で始まる呼び出し）の引数・入れ子のブロックの末尾は外側へたどって判定する）を `informational_callers`（hook では `impact_info`）に分け、既定の hook を止めない。static は、借用・メソッド呼び出し・添字・`match` の対象のように場所として使う参照も情報提供にする（static の場所は値によらず `'static`）。値の使い方で壊れうる参照は blocking の `impacted_callers` に残す。パターン（網羅性・到達性の検査に値を使う）、配列の型と繰り返しの長さ、型引数・const パラメータ、`const` / `static` の初期化式、列挙子の判別子、`const` ブロック、`const fn` の本体、属性と、const を場所として使う参照（`&NAME`・`NAME.as_ref()`・`&NAME[0]`・`&(NAME,)`・`&Some(NAME)`・`&W { x: NAME }`・`let ref x = NAME`・`&*NAME` など。値が `'static` へ昇格できるかで参照の寿命が変わる）がこれに当たる。マクロの引数は構文木にならないので、引数を値の式として展開する標準のマクロ（`vec!`・`println!`・`assert_eq!` など。`matches!` は含まない）の、`&? パス (.名前)*` だけの引数に限って情報提供にする（const の `&` 付きと `format_args!` は場所として扱う）。参照ファイルが同じ名前のマクロを `macro_rules!` や `use ... as` で差し替える場合や、`#[macro_use]` がある場合も blocking に残す。

これは #140 と同じ値変更のポリシー分類で、参照側の互換の証明ではない。既定で deny の lint（`NAME + 1` の `arithmetic_overflow`、`1 / NAME` の `unconditional_panic`。ローカル変数を経由した定数の伝播を含む）と、別のファイルの `macro_rules!` や `#[macro_use]` による標準マクロの差し替えは見ない。次の場合は証明せず、従来どおり変更行に名前があれば参照を blocking にする: `static mut`、型・可視性・種類・属性の変更、同じ名前の宣言が複数ある、impl / trait / extern block / 関数の中の宣言、item やマクロを含む初期値、item 位置のマクロ呼び出しがあるスコープ、関連型・関連定数へのパス（`<S as Tr>::A`・`Sizes::N`・`<Sizes>::N`・`u8::MAX` など。意味はクレートのどこの `impl` でも変わる）、囲む `mod` があるときに型・たどった型別名・`use` が `super` / `crate` から始まる場合、rename。型に現れる名前（たどった名前を含む）と同じ名前の宣言を差分の Rust のファイル（同じファイルを含み、定数自身は除く）が変えた場合（`use crate::Note;` の先の構造体のフィールドの変更など）は、同じ字面でも型の意味が変わりうるので証明を取り消し、参照を blocking にする。型と関連の項目・コンストラクタの見分けは、先頭の `_` を除いて名前が大文字で始まるか（プリミティブ型の名前を含む）で行い、命名規約（型は UpperCamelCase、モジュールと関数は snake_case）に従うコードを前提にする。無修飾 `pub` の宣言は上の `api.const_value` の方針で扱い、`--strict-public-const-values` は非公開の定数には効かない。

### Rust の自由関数削除とパス付きの同名参照

未使用のモジュール自由関数を消したとき、残った同名の出現が別の項目を指すと証明できれば `removed_dead`（hook では `api.rm_dead`）へ分類する。同じモジュールが直接宣言する型の `Engine::run()`、`crate::engine::run()` などのモジュールパス、別の自由関数を同じモジュールで呼ぶ素の `run()` が対象になる。消した関数を指す `crate::launcher::run()` や、解決できない `use` が残れば blocking の `removed`（`api.rm`）を保つ。`refs` と dead-code の出現一覧は変えない。

ファイルをまたぐ証拠は、解析 root 内で発見した Cargo manifest と、workspace・member・path 依存の閉包を使う。任意の拡張子の明示 target、build script、標準の library/bin/test/example/bench root を列挙し、明示した `mod` 宣言ごとに親と子の探索ディレクトリを保持する。同じファイルに複数の所属があれば、すべてが同じ参照先を証明する場合だけ分類する。未知の所属があれば証明せず、条件付き・曖昧な mod の辺はすべて監査し、都合のよい一方を選ばない。

`beta::items::run()`・`::beta::items::run()` などの外部パスも、通常の非 optional なローカル path 依存の残存する直接関数を証明できる。依存の改名、lib 名、workspace 継承、明示 lib root を同じ Cargo 入力閉包で確認し、すべての所属で結果が一致する必要がある。パスは入力監査で記録した package の実体との対応を使い、大文字小文字を区別するディレクトリ名を一律に変換しない。型の名前空間に非 ASCII の宣言があれば、NFC 同値のローカル名を否定できないため依存への fallback を保留するが、既存の file-local 証明と明示した `::` パスは保つ。build script の所属、条件付き inner cfg を持つ依存 root、依存先の競合、再公開、不明な名前の隠蔽や生成 extern alias、未対応の依存フィールド、コンパイラ・取得元の差し替えがあれば blocking を保つ。この証明では registry/git 依存を解決せず、曖昧な移動の対応付けも変えない。

到達したソースの取り込み（`#[path]`・`include!`）、配置変更を否定できない宣言マクロのテンプレート、解析 root 自身や配下の symlink、読取・解析失敗、資源上限の超過があればファイル間の証拠を使わない。モジュール位置の未展開マクロは、その子の探索ディレクトリ以下を ignore なしで再帰的に監査する。祖先ディレクトリの alias は実体パスへ正規化して配置グラフを作るが、Cargo 入力は論理・実体の両祖先を監査する。Cargo の実行場所を解析 root として、root・祖先・有効な `CARGO_HOME` の config を読み、ソース差し替えや未対応の config include があれば証明しない。入力閉包外の無視された独立 package、解析 root 外の独立 crate、別の実行場所でだけ使う config、未展開 proc macro や解析入力外のマクロ定義が生成する配置変更は保証対象外とする。ファイル内で完結する証拠は、この配置証明に依存しない。

### Rust の同じファイルの同じ名前の項目

公開シンボルの名前は inline module の中でも裸の名前 (`run`・`Foo.run`) なので、1 つのファイルに同じ名前の項目が複数あり得る (`pub mod a { pub fn run() }` と `pub mod b { pub fn run() }`)。Rust では、`api_changes` は変更ファイルの旧新の宣言を、名前だけでなく、宣言を囲む inline module の経路・囲む `impl` の対象の型 (メソッド)・名前・種類で組にする。`a::run` の変更は旧い `a::run` とだけ比べ、`b::run` を残して `a::run` を消すのは削除、`a::run` と `b::run` の signature を入れ替えればどちらも変更になる。inline module の中の項目の出力には、ファイルの中の経路 (`a`・`a::b`) を `inline_module` (hook の出力では `m`) に、移動には `from_inline_module`・`to_inline_module` (`fm`・`tm`) に添える。`name` は裸の名前のままで、ファイルをまたぐ移動もこの名前で突き合わせる。移動先の複数の inline module に現れる宣言は、移動の組にしない。名前をファイルの複数の宣言が共有するときは、名前で宣言を引く判定 (同じファイルの中だけで使う、同じ差分で呼び出し側が追随した、透過的な型別名) を使わない。ファイルに同じ名前の関数・メソッド (非公開を含む) がほかにあれば、ファイルの中の呼び出しから同じファイルの中だけで使うとは言えない。そのため壊す変更は blocking な `api.mod` に残る。構造体・enum・union の形は、組にした宣言そのものから読み、`#[cfg]` の分岐に分けた項目は、同じ設定に有り得る旧新の分岐の組ごとに、両方が有る設定で比べる (#293)。同じ場所の複数の宣言 (`#[cfg]` の分岐など) は 1 対 1 に組にできない。新しい版の宣言が、旧い版では並ばなかった設定で同じ設定に並ぶ (二重の定義) なら、`unverified.reason` が `rust_declaration_pairing_ambiguous` の blocking な `api.mod` にする。どちらの側も宣言が 1 つか条件付きの分岐だけなら、各側の signature を 1 つの契約として比べる。signature がすべて同じで、囲む `impl`・trait の見出しが旧新を通じて 1 種類なら報告せず (分岐をまとめても分けても契約は同じ。項目がどの設定に有るかは別に比べる。[Rust の項目の有る設定](#rust-の項目の有る設定) を参照)、各側の signature がそれぞれ 1 種類ならその 2 つをその場の変更と同じく比べる。そうでなければ、`cfg`・`cfg_attr` の属性 (関数と trait の本体の内側の `#![cfg]` を含む) と signature の組が旧新で同じか、片方の組が全て他方にある (分岐を足した・消しただけ。項目の有る設定は別に比べる) なら、残った契約は変わっていないとし、それ以外は `unverified.reason` が `rust_declaration_pairing_ambiguous` の blocking な `api.mod` にする。

### Rust の項目の有る設定

`#[cfg(any())]` で旧版・新版とも無効な外部関数は、引数型を変えても API 差分に出ない。この無効な宣言は dead-code の候補からも除く。`#[cfg(feature = "wire")]` の外部関数は利用できる設定があるため、引数型の変更を報告する。宣言を有効または無効にした場合は、利用できる設定の変化を報告する。外部関数を囲むブロックやモジュールの属性マクロがその関数を公開する可能性があるときは、署名の変更も報告する。

項目の signature は項目自身の `#[cfg]` を含まないので、公開の項目に `#[cfg(feature = "x")]` を足す変更や、条件を狭める変更 (`#[cfg(unix)]` から `#[cfg(target_os = "linux")]`) では、signature は変わらないまま、その設定にない利用者から項目が消える。Rust では、`api_changes` は変更ファイルの公開の項目がどの設定に有るかを、signature とは別に比べる。宣言の有る条件は、宣言自身の `#[cfg]` と `#[cfg_attr]` の `cfg` の部分 (`cfg_attr(P, cfg(Q))` は `not(P) or Q`。`cfg_attr` の中のほかの属性は数えない)、関数と trait の本体の先頭の内側の `#![cfg]`、同じファイルの囲む `impl`・trait・inline module・`extern` ブロックの外側と内側の条件、ファイルの先頭の内側の `#![cfg]` の AND とする。同じ場所の宣言 (`#[cfg]` の分岐。上の組み方による) は OR でまとめる。旧新の条件は、原子の真偽の全ての組み合わせで、enum の variant と同じ規則 (1 つの値しか取らない鍵、`cfg(true)`・`cfg(false)`、文字列の値を解くこと) で比べる。加えて、`target_family = "unix"`・`"windows"` は `unix`・`windows` と同じとし、rustc の組み込みの target の関係を使う。Unix 系の `target_os` (`linux`・`android`・`macos`・`ios`・`tvos`・`watchos`・`visionos`・`freebsd`・`netbsd`・`openbsd`・`dragonfly`・`solaris`・`illumos`・`fuchsia`・`haiku`・`redox`・`aix`・`hurd`・`cygwin`・`emscripten`) は `unix` を含み、`target_os = "windows"` は `windows` を含み、`unix` と `windows` は同時に真にならない。ほかの値 (`wasi` など) には含意を置かない。同値な書き換え (`all(a, b)` と `all(b, a)`、`#[cfg(a)] #[cfg(b)]` と `#[cfg(all(a, b))]`、`target_family = "unix"` と `unix`、同じ設定を覆う分岐に分けること、まとめること) は報告しない。

旧い条件が成り立った設定のどこかで新しい条件が成り立たなければ、項目を削除と同じく報告し、`cfg_availability` (hook の出力では `cfg`) に宣言ごとの旧新の条件を添える (無条件の項目は `[[]]`)。repo に定義のほかにその名前の参照が残れば `removed` (blocking な `api.rm`)、残らなければ `removed_dead` である。同じ名前のほかの項目の参照も数え、参照を探せなければ `removed` に残す。項目は残っているので、移動で相殺しない。旧い条件が成り立たなかった設定で新しい条件が成り立つなら (条件を外す・広げる)、追加の絞り込み (ファイルの中から呼ばれず、差分のほかのファイルから使われない) を通れば、同じ `cfg_availability` を添えて `added` にする。関係の無い条件への付け替えは両方になる。構造体・enum・union の形は今までどおり比べる。enum と union は比べる設定を囲む項目の条件も含めた項目の有る設定に絞り、同じファイルで旧新の宣言を 1 つずつ組にしたときは、旧版にだけ有る設定を blocking な形の変更にせず、この比較に任せる (`#[cfg]` の分岐に分けた項目は、同じ設定に有り得る旧新の分岐の組ごとに、両方が有る設定で比べる)。条件を読めないか原子が 16 を超え、旧新の条件の字面が違うときは、`unverified.reason` が `rust_cfg_availability_unverified` の blocking な `api.mod` にする。字面が同じ条件は報告しない。別のファイルへ移した項目も、旧新のファイルの宣言の間で、`impl` の対象の型と signature の組ごとに (型の書き方だけを変えたときは signature だけで組にし、それでも組が曖昧で条件の付いた宣言があれば `unverified.reason` が `rust_cfg_availability_unverified` の blocking な `api.mod` にする。移動先で同じ `impl` の型の宣言が同じ設定に並び、移動元では並ばなかった (二重の定義) なら `rust_declaration_pairing_ambiguous` の blocking な `api.mod` にする) 同じく比べるので、条件を狭めて移すと `moved` と削除の両方に出る。

項目を別のファイルへ移したとき (移動と、内容の同じものも含む rename) は、ファイルを置く module の置き場の条件も足して比べる (#316)。crate root からそのファイルの module の宣言までの `#[cfg]`・`cfg` に絞った `#[cfg_attr]`・途中のファイルの先頭の `#![cfg]` (下の module の比べ直しと同じ置き場の節) を宣言の条件の前に足し、移動元の旧い置き場と移動先の新しい置き場で比べる。足すのは公開の経路の置き場 (経路の `mod` の宣言と、項目を囲む inline module が全て `pub`) だけで、非公開の経路の置き場は足さない (外から使えるのは `pub use` の再公開を通したときで、その条件は再公開の名前の比較 (#306) が比べる)。置き場は差分の中の全ての package の lib crate でたどり、同じ lib crate (crate root が同じもの) の中で、旧新に公開の経路の module が 1 つずつあり、移動元の経路を移動元のファイルだけが、移動先の経路を移動先のファイルだけが (旧新とも) 置くときだけ、同じ項目の移動として比べる (同じファイルを複数の module に置く、cfg で同じ経路に別のファイルを置くなら、経路ごとに別の項目になり得るので比べない)。条件の無い module から `#[cfg(feature = "x")]` の module へ移した項目は、`x` の無い設定から消えるものとして報告する。inherent impl・trait の項目は、置いた module ではなく対象の型・trait で外から使えるかが決まり、型が外から使える条件は設定と置き場で違い得るので、置き場の条件では比べない (impl ごと条件付きの module へ移しても消える設定を出さないのは今までどおり)。同じファイルの中の変化は、旧新とも同じ唯一の lib crate の同じ唯一の公開 module に置かれ、全ての module のファイルを解析でき、未知の配置や項目マクロ・置き換え得る属性が無いと確かめられる場合だけ、配置と宣言を合わせた実効条件で比べる。配置で既に必要な条件を項目に足す・外すだけなら変化にせず、本当に条件を狭めれば消える設定を報告する。曖昧・非公開の配置と impl・trait の項目は今までの比較を保つ。別のファイルへの移動では、置き場の条件を足した比較は、宣言自身の条件の比較の報告に変化を足すことにだけ使い、報告を減らさない (表示は、宣言自身の条件の比較が見つけた向き (消える・増える) は今までどおり、置き場の条件を足して初めて見つかる向きは、その向きを見つけた置き場の条件を含める)。ファイルを置き得る全ての場所 (マクロの展開が作る `mod`、ほかの crate の `#[path]`・`include!`、`Cargo.toml` の `path`、組み立てたパスなど) を調べ切ったと言えず、知らない置き場では項目が消え得るため。たどった lib crate のどれにも置かれない側 (bin の module、どこにも置かれないファイル、lib の root が旧新で違う package のファイル) との間は置き場の条件で比べない (lib の公開の項目からの出入りは、module の比べ直しとファイルごとの削除・追加が扱う)。場所を決められない `mod` の宣言のある lib crate のせいで、移動元か移動先の置き場が分からないまま別のファイルへ移した項目は、宣言自身の条件の比較が変化を見つけていればその報告のまま、見つけていなければ `unverified.reason` が `rust_cfg_availability_unverified` の blocking な `api.mod` にする。

module の宣言の条件も数える (#305)。lib crate の module のファイルの置き場に効く入力 (`mod m;` の宣言と、それを囲む inline module の `#[cfg]` と `#[cfg_attr]` の `cfg` の部分、宣言したファイルの先頭の `#![cfg]`、宣言と囲む inline module の `path` の属性 (`#[cfg_attr]` の中を含む)、宣言が `pub` か) が差分で変わると、`api_changes` は旧新の版で lib の root (`[lib] path`、無ければ `src/lib.rs`) から `mod` の宣言をたどる。module のファイルには経路の宣言の条件の下で着き、同じファイルへの別の宣言は OR とし、どの設定でも成り立たない条件 (`cfg(any())`) は捨てる (ファイルは宣言されたまま、どの設定でも着かず、中身は読まない)。ファイルかその条件が変わった module (`pub mod api;` に `#[cfg(feature = "x")]` を足す、`#[cfg]` で分けた module のファイルを入れ替える・片方を消す、inline module や別のファイルに書き換える、ファイルを残して `mod` の宣言を消す・足す (#314)。消した・足した module のファイルを差分が全て消した・足したか、差分の中の lib crate が module に置くファイルへ (から) 移したなら、#314 の前と同じくファイルごとの比較に任せ、配下の項目を削除・追加・移動として出す (ファイルごとの比較が公開の項目を出さないファイル、つまり lib の無い package のファイルや、別の lib の非公開の module のファイルは任せない) (`mod a;` を `mod b;` にして `a.rs` を `b.rs` へ移す、など)。消した・足した module の名前を、下の取り込みが作る名前の比較が、どこかの設定で型の名前空間の取り込みの束縛として比べたとき (`pub use detail as api;` のほか、制限付きの `use`、親の `#[cfg]` の片方の分岐の `use`、何段もの glob が持ち込む名前) は、その比較に任せる。同じ名前の宣言 (`pub fn api() {}`・`pub enum api {}`)、同じ名前の値の取り込み、名前を持ち込めない glob、どの設定でも成り立たない `use` は項目を残さない) ごとに、配下の公開の項目を、差分で変えていないファイルや、宣言したファイルの inline module のものも含めて比べる。項目は crate root からの module の経路・`impl` の対象の型・名前・種類で識別し、どれかのファイルに着く条件と項目自身の条件が成り立つ設定に有るとする。経路の `mod` の宣言が全て `pub` のファイルは項目に公開の経路を与える。そのファイルの非公開の inline module の項目は、同じファイルの `pub use` がその項目か囲む inline module を名指すか、ファイルに公開の glob・展開できない `use`・項目の位置のマクロがあるときに数え、ファイルが全て規約の場所に非公開の経路で着く module の項目は、ファイル単位の `pub use` の判定で再公開されていれば数え、公開のファイルもある module に非公開の経路で着くファイルと、規約の場所にないファイルは数えない。inherent `impl` の項目は、置き場の経路で外でも、impl の対象の型が外と確かめられなければ公開とする ([Rust の inherent impl の項目の公開範囲](#rust-の-inherent-impl-の項目の公開範囲))。変化は上と同じく報告する。片方の版にしか無い項目は、ファイルが項目を宣言したままの宣言 (module がそのファイルを失った・得た) でここで比べ、ファイルごとの比較が削除・追加として出す宣言はそれに任せる。旧新の両方で module の配下にある項目の、ファイルごとの削除・追加は出さない。消した (足した) module が置くファイルも差分で変えれば (ほかの module が旧新の両方で置くファイルでも)、上の削除 (追加) とは別に、ファイルごとの比較 (#291) が宣言自身の条件の変化を出す (module の経路についての事実と、宣言自身についての事実)。同じ設定で、ファイルごとの比較が組にしない別の宣言 (別のファイルか、同じファイルを別の module として読んだもの) に切り替わり、signature・`impl` の見出し・宣言全体 (右辺を含む型別名、フィールド・variant を含む構造体・enum・union、trait の見出しと関連型)・名指す名前の束縛 (それぞれの版の crate で解く) が違うか解けなければ、`unverified.reason` が `rust_declaration_pairing_ambiguous` の blocking な `api.mod` にする。これらの module を比べ切れなければ (条件か `path` が変わった宣言のファイルを決められない (`#[path]` の付いた inline module の中の `mod x;` など)、条件の変わった module の着くファイルを読めない・構文を解けない、条件の変わった module が項目の位置で (`impl`・trait・`extern` ブロックの中も) マクロを呼び出す (項目を生成し得る。ファイルに着く条件と合わせてどの設定でも成り立たない呼び出しは数えない。ただし、適用され得る属性マクロに囲まれた呼び出しは数える。属性マクロは `#[cfg]` を解く前の呼び出しを受け取る)、消した・足した module の名前を、親の項目の位置のマクロの呼び出し、先を決められない glob、読めないファイル (経路の条件、つまり経路のファイルの先頭の `#![cfg]` と、そこへ至る glob・取り込みの条件と合わせてどの設定でも成り立たない `#[cfg]` の、中身が別のファイルの `mod` の宣言は、そのファイルを開けなくても飛ばす)、同じ名前の定義か、crate root から親までの経路の module (次の module を宣言する `mod` も。ファイルをまたいでも) に付いた項目を置き換え得る属性 (属性マクロや `derive`。`#[link]` や `#[unsafe(no_mangle)]` のような組み込みの属性は数えない。`cfg_attr` の中なら、その述語が成り立つところで)、親の直下のそうした属性の付いた項目 (旧新で同じ字面でも、手続きマクロの展開は同じとは言えない)、名前を宣言した版で module か囲む module に付いたそうした属性、取り込みが作る名前の比較が比べ切れなかった `use` が作り得る (どれも、ファイルに着く条件と合わせてどこかの設定で成り立つ `#[cfg]` のものだけを数える)、消した module の中 (`impl`・trait・`extern` ブロックの中も) に、ファイルに着く条件と合わせてどこかの設定で有る (関数なら、本体の先頭の `#![cfg]` も合わせる) そうした属性の付いた項目がある (展開が作る項目は数えられない。見える項目の削除は出す)、module のファイルが 2 MiB を超える、module のファイル・比べるソースが 10,000 件・64 MiB を超える、lib の root を読めない・旧新で違う)、`review` は `truncations` に `rust_module_availability_incomplete` (hook では `trunc[].r`) を出し、hook は `api.rust_module_availability_incomplete` で止まる。

取り込みが作る名前も数える (#306・#318)。再公開 (`pub use detail::make;`) は自身のシンボルを持たずに公開の名前 `crate::make` を作るので、`#[cfg]` を足す・消す・`pub(crate) use` に狭めると、宣言は変わらないまま公開の API が変わる。glob の再公開 (`pub use detail::*;`) は持ち込む名前の全てについて同じで、非公開の項目が glob の持ち込む名前を隠すこともある。lib crate の名前を再公開し得るもの (見える範囲の指定のある `use`・`extern crate`・glob、項目の位置のマクロの呼び出しと `macro_rules!` の字面と条件、マクロを定義するか呼ぶか、`#[macro_use]` の module のあるスコープの、定義・呼び出し (字面も)・`mod` の宣言 (条件と、中の `#![macro_use]` も含む `#[macro_use]` も) の並び (同じ名前の後の定義が前の定義を隠し、呼び出しもマクロを定義し得る。同じ名前のマクロを 2 度以上定義するか、マクロを定義するマクロか `#[macro_use]` (`extern crate` と取り込むマクロのリストも) のある crate では、全ての呼び出しが全てのスコープの並び (置いたファイルの置き場も) に依る。呼び出しは、呼ぶ名前を作るマクロの名前空間の定義と取り込み、経路の名前を作る型の名前空間の module と取り込み (置き場も。取り込みの経路の名前と先の名前もたどる) と、引数をマクロの名前か経路に使うマクロ (`$callee!`。繰り返しで組み立てるものも) なら引数の名前 (本体から渡す名前も) のそれらと、呼ぶ名前が経路で取り込まれ得るなら全ての glob (経路の名前もたどる) と、edition に依り、それが旧新で違えば作り得る名前を比べ直す)、宣言の見える範囲、glob かマクロの呼び出しのあるスコープの宣言と非公開の `use` (glob の持ち込む名前を隠し得る)、package の `use` が名前を使う (経路の先頭か途中で。module の別名の後でも、自身の module を通っても、別の名前で取り込み直しても) か、module の位置のマクロの呼び出しと `macro_rules!` が名前を字面に持つ非公開の `use` (ソースの字面で読む。ソースが合計 64 MiB を超えれば使うとする)、extern prelude の crate (`std`・`core`・`alloc`・`proc_macro`・`test`、manifest の依存、crate root の `extern crate` が入れる名前) の名前のほかの宣言 (経路の先頭の crate を隠し得る。`pub enum std` は `use std::fmt` の `std` を隠す)、module のファイルの置き場 (`#[path]`)、lib target の edition (workspace から継承するものも。member は workspace の `members` の glob と `exclude` で探し、workspace の中の path 依存も (`[workspace.dependencies]` を通しても) member とする)。ほかの宣言の変化は宣言の報告に任せ、本体やシグネチャだけの変更は数えない) が差分で変わると、`api_changes` は旧新の版で lib crate の `mod` の宣言をたどり、変わった名前と、それを取り込む名前 (named の `use`・glob・それを通る経路) を集め、入力が旧新で同じ名前は除き (module の置き場が変われば、その `pub` の名前と、ほかの取り込みがその module から引く名前 (`pub` でなくてもよい。子の module の `use super::x::y;`) と、crate root へ export するマクロを比べ、中のマクロの定義とマクロの名前空間に入り得る取り込みに届き得るマクロの呼び出しも比べ直す)、残りを、依存する cfg の原子の真偽の組み合わせごとに rustc と同じく名前解決する: 名前空間 (型・値・マクロ) ごとに、宣言か named の `use` があればそれが名前を作り、無ければ glob が module から見える束縛を持ち込む (同じ項目は複数の glob から来ても 1 つ、違う項目なら曖昧)。named の `use` は、取り込む module から見える先の束縛だけを引き、解いている間はその `use` 自身を数えない (`pub use child::f;` は、子の非公開の glob (`use super::*;`・`use std::fmt::*;` など) しか `f` を持ち込み得ない名前空間には何も作らない。互いを待つ named の取り込みは、それぞれ自身を数えずに解く)。名前は、`pub` で、その module に module の `pub` の束縛 (`pub mod`、module の `pub use`、module を持ち込む `pub` の glob) を通って届くとき crate の外から使える。タプル構造体のコンストラクタの見える範囲は、いちばん狭いフィールドに合わせ、`#[non_exhaustive]` の構造体なら `pub(crate)` までにする。enum の variant は enum の名前の module の名前とし (`pub use E::V`・`pub use E::*`。`#[non_exhaustive]` の variant のコンストラクタは `pub(crate)` まで。別の enum への切り替えは、variant の条件の設定ごとに (再公開の無い設定も) 名前空間ごとの公開の variant を比べ (それを保つ移動や名前の変更は変化にしない)、enum とほかの型の間の切り替えは、別の module を指すようになった module の名前とする)、`pub use crate as api;` と `pub use super::super as api;` は crate root を束縛する。名前空間の分からないほかの crate の項目は、途中の別名を解いた経路で示し (`use ::std::io as source; pub use source::Error;` は `std::io::Error`)、同じ項目を束縛するなら旧新で同じとする (glob を通っても)。項目の位置のマクロの呼び出しは、引数と、呼び出す crate の `macro_rules!` (マクロを別の名前で取り込む `use` で呼んでも。別名の取り込む先を変えれば呼び出しが変わる) の規則の右辺 (その規則が呼び出すマクロも) に現れる名前を作り得る (glob の持ち込む名前を隠し得る。マクロ自身の名前は数えない) とし、そこに名前の現れる module を公開し得るとする (届かないとは決めない)。報告するのは取り込みが作る名前だけで、宣言の変化は上のとおり宣言の報告に出る (宣言とその再公開に同じ `#[cfg]` を足すと両方が出る)。一部の設定から消える名前は `cfg_availability` (設定は `cfg(..)`・`cfg(not(..))` の原子で示す) を添えて削除と同じく、新しい設定に増える名前は追加と同じく報告する。新版のどの設定にも無い名前は `cfg_availability` の無いふつうの削除、旧版のどの設定にも無かった名前はふつうの追加にする。移動では相殺しない。宣言を同じ名前で再公開した名前の削除は、宣言自身 (同じ種類のもの。`fn E` は `enum E` を覆わない) の削除が同じか強い区分で出るなら重ねない (別の名前の削除は、その名前の参照で区分して残す)。再公開した名前の追加は、先の宣言自身が追加なら重ねない。報告には、名前と、名前を作る `use`・glob のファイル・inline module、先の種類 (ほかの crate の項目は `reexport`) を添える。解けないもの (`pub` の取り込みの、ほかの crate の項目の値・マクロの名前空間、ほかの crate からか解けない経路の `pub` の glob、名前を作り得るマクロの呼び出し、場所を決められない module、マクロの呼び出しが作り得る名前 (module を作り得る) を通る経路、曖昧な glob (解けない名前でも、取り込みと glob をたどって `pub` で作り得るものが無ければ crate の外から使えない)、自身を数えずに解いても互いを待つ named の取り込み、読めない条件、`cfg_attr` で export するマクロ、別の module を指すようになった module の名前) に答えが依るときは、`unverified.reason` が `rust_cfg_availability_unverified` の blocking な `api.mod` にする。名前を列挙し切れなければ (列挙できない名前 (ほかの crate からの `pub` の glob、マクロの呼び出し、場所を決められない module) が `pub` の glob を通して出る、外から届く module の変化 (公開の module から別の公開の module へ移っても、公開のままであることでは相殺しない)、10,000 件を超える、解くのに 200,000 件を超える名前が要る、マクロの呼び出しが作り得る名前が 2,000,000 件を超える、名前が指し得る module が 1,000,000 件を超える、lib crate を開けない)、`review` は `truncations` に `rust_reexports_incomplete` (hook では `trunc[].r`) を出し、hook は `api.rust_reexports_incomplete` で止まる。名前で始まる経路は lib target の edition に従い (2015 は crate root から、2018 以降は今の module か extern prelude から)、crate root の外で edition が分からなければ解けない。一つの名前の `use` (`pub use serde;`) は名前空間ごとに、`use` の経路の先頭の名前は型の名前空間で、その `use` 自身を数えずに解く (`use log::log;` の最初の `log` は crate を指す)。2018 以降の extern prelude は、lib target の manifest (`std`・`core`、proc-macro の lib なら `proc_macro`、`[dependencies]` と `[target.*.dependencies]` の依存 (`-` は `_` と読む)) と crate root の `extern crate` (`extern crate self as my;` は crate root を指す) から読む。2018 以降の `::` で始まる経路は extern prelude の crate だけを指す (`extern crate self as my;` の後の `::my::sub::a` は crate の `sub::a`)。module の宣言と named の `use` が型の名前空間にその名前を作り得なければ、一つの名前の `use` も経路の先頭の名前も、型の名前空間では extern prelude の crate を指し (違う項目を持ち込む glob は rustc が曖昧さのエラーにする)、依存が変われば、extern prelude に加わるか外れる名前の取り込みと、その名前で始まる経路を比べ直し、crate root の `extern crate` の指す crate が変われば、その名前を指す取り込み (子の module の一つの名前の `use`、`pub use codec as format;` も) を比べ直す。manifest を読めなければ、rustc がビルドできる取り込みに求めること (どれかの名前空間で解け、そのどれかは `use` の見える範囲で再公開できる) から crate を指すかを決める。マクロの名前空間で、写していない textual scope の `macro_rules!` (rustc と同じく、`use` を置いた module か、祖先の module でそこへ向かう `mod` の宣言より前に定義したものと、そうした module に `#[macro_use]` で宣言した module のもの) か macro_use prelude のマクロ (`#[macro_use]` の `extern crate`) を指し得る一つの名前の `use` は解けず (それらの定義・宣言とその並びが変われば比べ直す)、どの名前空間にも解けない一つの名前の `use` も、写していないスコープ (std の prelude や、`md-5` の `md5` のように package の名前と lib の名前が違う依存の crate など) の名前を指すので解けない。`use` が作る束縛の見える範囲は、`use` と先の束縛の狭いほう (ほかの crate の項目も同じ)。互いを待つ named の取り込みを自身を数えずに解く間は、rustc と同じく、決まっていない取り込みの名前を、その module から glob でほかの module へ持ち込まない。この入れ子の解決は、版ごとに解く名前の数と繰り返しの回数の積の合計が 4,000,000 を超えれば打ち切り、残った取り込みは解けないものにする。マクロが作る `use` はたどらない。

`commands::register!(window, [Raise, Lower])` の隣に private な補助モジュールを追加しても、同じ `cfg` で3つの公開名を引き続き使える場合がある (#499)。Cargo の直接の path 依存にある `macro_rules!` が、引数の識別子から公開のユニット構造体を生成する場合、`review` はその定義を確かめて生成名を `api.mod` から省く。マクロがモジュールを作り、そこで定義した構造体を再公開する形式にも対応する。crate ルートで `use shapes::{colors::*, *};` と書いて `shape!(Square)` を呼ぶ場合も、取り込み元が一意で、追加した非公開モジュールに補助関数や定数しかなければ同様に判定する。追加したモジュールがマクロのパスを隠す場合や、生成型が呼び出し元の名前を参照する場合、展開で `line!()` を使う場合は、利用側のコードに影響し得る。

Rust 2018 以降のライブラリで、別ファイルのモジュールにある単独の `lazy_static::lazy_static!` 宣言の `vec![…]` に要素を加えても、そのモジュールの private import は変わりません (#678)。単独の Cargo パッケージが crates.io の `lazy_static` 1.5 に直接依存していれば、`review` は変更前後のマクロのパス・宣言・取得元を確かめ、初期値だけの変更を理由とする import の `api.mod` を省きます。path 依存や同名の別名がある場合は判定を保留します。

クレートルート直下のモジュールでは、ルートの先頭で `#[macro_use] extern crate lazy_static;` として取り込んだ `lazy_static!` も対象です。ルートにも非公開の `static ref` 宣言が 1 件ある場合、その宣言にだけ現れる `ref` やメソッド名などを公開 API の変更として報告しません。同名のマクロ定義がある場合や公開名の変更を伴う場合は従来どおり検査します (#1047)。

対象外: 識別子の Unicode の正規化 (別の正規化の形で書いた名前は別の名前とする)、別の API 項目にしない `impl Trait for Type` のメソッドと関連型、Cargo の feature の間の関係 (feature はそれぞれ独立の原子とする)。

### Rust の契約が名指す名前の束縛

公開シグネチャは、`use std::path::PathBuf as Text;` や非公開の `type Text = …;` のような別名を通して型を名指せる。別名が別の型を指すように変えると、シグネチャの字面は同じまま、利用者から見た型が変わる。Rust では、`api_changes` は宣言の契約 (関数の見出し、`pub` のフィールドの型、enum の variant の型、定数・static の型、型別名の右辺、trait の境界) が名指す名前を、ジェネリクスの引数と `Self` を除いて、宣言を囲む module のスコープで解き、旧新のファイルで比べる。囲む inline module、`self::`・`super::`・`crate::` のパス、`as` の別名を含む明示の `use`、型別名の右辺 (別名を宣言したスコープで解き、連鎖をたどる)、module への glob、item 位置のマクロの呼び出し (呼び出しとファイルのマクロ定義で識別する) を追う。`#[cfg]` の付いた束縛 (`use`・module の別名・glob) は条件ごとに解き、枝ごとに条件を添える。宣言の有る条件と両立しない条件の枝は、宣言から使われないので比べない (残る枝が覆うので残す型別名・定数の右辺の中も。下を参照。#312)。宣言の有る条件は [Rust の項目の有る設定](#rust-の項目の有る設定) と同じく読む (宣言自身・囲む項目の `#[cfg]` とファイルの `#![cfg]`) が、組み込みの cfg の関係 (1 つの値しか取らない鍵・`target_family`・target の含意) は `--cfg` で上書きでき得るので使わない。こう読んだ宣言の有る設定が旧新で変われば、枝を除かずに全て比べる (有る設定の変化そのものは、項目の有る設定として比べる)。枝を除くのは、残る枝が宣言の有る設定を全て覆うときだけである (覆う設定でしか、明示の束縛は glob と prelude を隠さない)。覆わないとき、または決められない (読めない属性がある、原子が 16 を超える) ときは、全ての枝を、右辺の中も除かずに比べる。覆いを証明できるのは、名前を引いたスコープか、`self::`・`super::`・`crate::` だけで名指す同じファイルの囲むスコープで見つけた定義 (型別名・定数・static・項目。名前付きのフィールドの構造体は値を作らないので型だけ) である。その条件は自身と囲む inline module の `#[cfg]` とする。定義か囲む module に、項目を置き換え得る属性 (`doc`・`allow`・`repr`・`inline` のような組み込みの属性でないもの。`cfg_attr` の中も) があれば、その定義は証明に使わない。`derive` と `rustfmt::skip` のようなツールの属性は、取り込みで別のマクロに隠れ得るので、置き換え得る属性とみなす。`use`・glob・module の経路・ほかのファイルを通る枝は、通る module の条件が欠け得るので、比べはするが覆いの証明には使わず、その右辺と、置き換え得る属性の付いた定義の右辺の中でも枝を除かない。宣言自身か宣言を囲む項目 (inline module・`impl`・trait・`extern` ブロック) にそのような属性があれば (trait なら、境界や型が契約に入る関連項目にあっても)、枝を除かない。マクロは宣言を別のスコープへ移し得て、囲む項目の中の `#[cfg]` は展開の後に評価されるためである。宣言に付いた `#[derive]` や `#[serde(...)]` のような derive の helper 属性も含む。ブロック・クロージャ・`match`・`let` の条件のような局所の束縛を作り得る式の中の名前 (配列の長さの `{ use a::LEN; LEN }` など)、その名前からたどる右辺、そのような式の中にある宣言 (`const _: () = { .. };` の中の `impl`) も、局所の `use` や項目が隠し得るのに module のスコープで解くので、枝を除かない。定数の右辺の `size_of::<T>()` のように値の式の中にある型の名前も、型として解く。スコープで宣言した構造体・enum・union・trait は、中身ではなく宣言した場所で識別する (型自身の変更は、その型の変更として出るため)。旧新の両方に現れる名前だけを比べるので、透過的な公開の別名の導入のように、シグネチャの字面の変更が説明する変更は束縛の変化として扱わない。束縛が変わっても、定義を移しただけなら変化にしない。旧新の束縛がそれぞれただ 1 つの定義 (このファイルか、差分で変えた同じ crate のファイルのもの) を指し、名前・種類・中身 (型別名と定数は右辺を解いたもの) が同じで、差分の中で元の場所から消して移した先に足したときに限る。別名を外の型の取り込みに差し替えるか、元からあった別の定義を指すように変えるのは変化とする。

lib crate のほかのファイルの束縛も追う (#300)。差分が、package の lib crate のソース (`src/lib.rs` と、それが宣言する module。`src/bin/` は含まない) で、この解決が読むもの (module のスコープの項目・型別名・定数・static・`use`・`extern crate`・glob・item 位置のマクロの呼び出し・`mod` の宣言) を変えるか、そのソースを足す・消す・rename すると、旧新の版の crate を `src/lib.rs` から `mod` の宣言 (inline の module、`name.rs` か `name/mod.rs`、`src/` の外も含む静的な `#[path = "…"]`。`#[cfg]` で分けた inline の module と別のファイルの module はどちらもたどる) をたどって開く。変わった束縛を名指すパスと、glob・item 位置のマクロの呼び出し・`mod` の宣言が変わった module を通るパスは、同じ版のほかのファイルで解き続ける: 再公開、ほかのファイルで宣言した型別名と定数、子のファイルからの `super::`、ほかのファイルの module への glob、crate の中の module への glob が持ち込む module (`use crate::names::*;` と `selected::T`)。glob は、先の宣言と `use` のうち取り込む module から見えるものだけを持ち込み (`pub(crate)`・`pub(super)`・`pub(in …)` は module の経路として読み、非公開のものは `use super::*;` のように先の module の中から見える)、経路が自分の名前で始まる `use` (`use anyhow::{Result, anyhow};`) は、その先頭を自分で解かない。ほかのパスと、外部 crate・prelude は字面で比べる。ほかのファイルの定義は crate root からの場所で識別する。差分で別の module へ移した定義 (ある module から消え、別の module に同じ名前・種類・中身で現れた定義) は、移す前の場所で識別するので、それを再公開を通して名指す型別名は変わらない。差分がこれらの束縛をどれも変えなければ、ファイルの外へ出るパスの束縛は旧新で同じなので、字面で比べる。

差分で変えていないファイルも、宣言が変わった束縛を名指し得れば比べる。束縛の変わった名前を、それを書いたソースを通して広げる: 変えていない型別名・定数・`use`・module の別名の解決が変われば、その名前を足し、先の変わった glob は旧新の先の名前を足す。無条件の `#[cfg(test)]` を付けた module の中の変化は、テストでない build の公開の API に関わらないので、ほかのファイルへ伝えない (`#[cfg_attr(述語, cfg(test))]` の module は、述語が成り立たない設定ではテストでない build にもあるので伝える)。async や `impl Trait` を返す公開の関数の隠れた型 (外に漏れる auto trait) の比較でも、旧新の両方でテストの module の中にある宣言は、依存の変化の起点にも伝播の中継にもしない。この比較では、関数の隠れた型は本体のほか、取り込む引数の型と、囲む impl・trait の見出し (receiver の型) にも依存するとみなす。可視性の修飾の無い glob の import (`use super::*;` など) の変化は、glob を置いた module と子孫の module の束縛しか変えないので、それらの宣言を変化の起点にして名前で伝える。ただし、glob に可視性の修飾がある、glob を置いた module を決められない、module の置き場をたどり切れない、lib crate のソースを全て読めない、glob の module か祖先の `mod` に組み込みでない属性が付く、のどれかか、範囲から伝わる変化が宣言を経ずに効き得る構成 (trait の impl、マクロの呼び出し、`derive` を含む組み込みでない属性、extern ブロック) に届けば、今までどおり package 中の全ての関数を変化にする。マクロの呼び出しと、`derive` やツールの属性 (`rustfmt::skip`。同じ名前の取り込みで属性マクロを指し得る) を含む組み込みでない属性は展開が見えないので、範囲の中の宣言の意味が変わるときは、名前を書いていなくても届くとみなす (範囲の module の名前を書いたものには、取り込みだけが変わるときも届く)。lib crate のソースに `include!` (別名・`macro_rules!` の中・`r#include` も) があるか、マクロの呼び出しか属性の文字列リテラル (エスケープを解いた値) のパスが glob のファイルを指し得る (大文字小文字を問わない) か、解けない絶対パスを書いたときも、package 中の全ての関数を変化にする (`include!` の取り込み先は、ビルドの生成物 `OUT_DIR` や別の綴りのパスを通して、追跡中のファイルにもなり得る)。マクロの展開が crate のソースファイルを読むことは、`include!` の名前と、1 つの文字列リテラルで書いたパスでだけ数える (文字列を組み立てる・名前から作る・マクロの定義に書いたパスで読むものは数えない)。宣言がこれらの名前を名指すソースと、変わった module の配下のソースのうち、契約の解決が旧新で変わるものは、変えたファイルとしては数えずに変更ファイルと同じく比べる。たとえば、変えていないファイルの `pub fn run() -> Result<()>` は、取り込んだ型別名 `crate::error::Result` を変えると報告する。中身を変えない rename も同じく比べる。ファイルの module を決められないか、crate が 1 つのファイルを 2 つ以上の module として読めば (規約の場所と `#[path]`、2 つの `#[path]`)、その中の変わった束縛に触れるパスは `rust_signature_dependency_unresolved` にする。これらのソースを探し切れなければ (10,000 件・64 MiB を超える、変わった名前を書いたソースの構文を解けない・module を決められない)、`review` は `truncations` に `rust_dependents_incomplete` (hook では `trunc[].r`) を出し、hook は `api.rust_dependents_incomplete` で止まる。

束縛が変わったら、シグネチャが同じでも、互換・値だけ・同じファイルの中だけ・呼び出し側が追随した変更と判定し得るときも、`unverified.reason` が `rust_signature_dependency_changed` の blocking な `api.mod` にする。束縛を解けなければ (別名の循環など) 理由は `rust_signature_dependency_unresolved`。右辺を変えた公開の別名は、別名自身と、それを名指す契約の宣言のどちらにも出す。同じ場所の `#[cfg]` の分岐は分岐ごとに比べ、`#[cfg]` で分けた同じ名前の inline module は条件を引き継ぐ。対象外: `[lib] path` で lib の crate root を変えた package、bin の target、`cfg_attr` の中の `#[path]` と `#[path]` の付いた inline module の中の `mod` (変化に触れるパスがそこを通れば解けない)、workspace のほかの crate の束縛、lib が package のディレクトリの外から `#[path]` で読むソース、enum の variant の判別値を使う配列の長さと const 引数 (`Packet as usize`)、ファイルを親から読む `mod` の宣言の条件 (`#[cfg(x)] mod m;`)、差分で変えていない構文エラーのソースを通る束縛 (変わらないとみなす)、glob からさらに glob でたどる名前、edition による識別子で始まる `use` の経路の読み方の違い (2018 以降の読み方で読む)、構文エラーのファイル。

公開の `async fn` や `impl Trait` を返す関数が非公開関数を呼ぶ場合、その呼び出しは戻り値の具体型に影響し得る。たとえば `.await` をまたいで保持する値によって、Future が `Send` を実装するかが変わる。`warehouse::inventory` の `limit()` が同じモジュールの非公開関数に解決できれば、別の `landing::limit` を編集しても `inventory` は `api.mod` に載らない。

ヘルパーを非公開から `pub(super)` に変えたときも、元に戻したときも、定義元のモジュールで同じ関数に解決できる直接呼び出しは保たれる。別のモジュールの glob import では、その名前が見える範囲が変わる。その取り込みに不透明な戻り値の型が依存し得る場合は引き続き報告する。

既存の `Vec` フィールドを `self.rows.iter().filter(...)` で借りるメソッドでは、構造体にフィールドを足しても反復子の具象型と標準ライブラリの auto trait が保たれる場合がある。review は旧新の版で、借りる要素の型、述語の比較式、構造体のフィールドを確認する。対象には整数などの基本型と、フィールドから auto trait を確認できる同じファイルの構造体を要素に持つ `Vec<Mark>` などがある。また、`(0..self.flags.len()).filter(|&i| !self.flags[i])` が同じ `Vec<bool>` の添字を返す場合も判定する。対象は型名の束縛が明確で、lib が単一ファイルで完結するか、`lib.rs` が子モジュールを 1 つ宣言するだけの場合に限る。`Cell`・`Rc`・解決できない型の追加や、構造体のメモリレイアウトに依存する戻り値は blocking の `api.mod` に残り得る。

crates.io の Clap 4 を使う構造体で、`#[derive(clap::Parser)]` に続く `#[command(about = "…")]` の文字列だけを編集すると、コマンドのヘルプ文が変わる。レビューは、構造体を引数に取る関数を含め、未変更の async 関数の公開契約をそのまま扱う。別の derive を併用した場合、または Cargo の設定で依存元を差し替えた場合は、同じ属性が生成する型に影響し得るため、従来の blocking 判定を使う。

### `pub use` の後ろへ移した Rust の項目

Rust の項目を別のファイルへ移し、元のファイルで `pub use` によって公開のパスを保つとき (`mod detail; pub use detail::greet;`)、旧い宣言は削除として報告しない。代わりに `api_changes` は再公開が指す宣言を解き、その場で変えた場合と同じく比べる (関数のシグネチャ、構造体・enum・union の形など)。旧いパスを使うコードを壊す変更は blocking な `api.mod` にし、互換な変更は `mod_compat` や `const_value` の区分のまま `moved` にも出し、変えずに移した項目は `added` ではなく `moved` にする。

再公開の先は、同じ名前の宣言から推測せず、経路から解く。旧い宣言がファイルの module の直下にあり、そこでその名前の唯一の宣言であること (inline module の中の同じ名前の宣言は別の項目で、どの宣言を消したかは宣言の場所で分かる)。ファイルの module の経路が変わらず (別の module への rename では旧いパスが消える)、crate がその module として読むファイルのままで (module を inline にして残ったファイルではない)、その module が `#[cfg]` の無い `pub mod` の鎖で公開されたままであること。その名前を公開する named な `pub use` がその module に 1 つだけで、`#[cfg]` が無いこと。経路 (`detail::`・`self::`・`crate::`・`super::`、先頭の名前は crate の edition に沿って子 module に束縛されたもの) が、`#[path]` の無い条件なしの crate の module に届き、その module が名前を 1 つだけ宣言し (関数・定数・static・構造体・enum・union・trait・型別名)、その名前を束縛し得るほかのもの (`use`・`extern crate`・同じ名前の module・item のマクロ) が無いこと。先の宣言を同じ差分で足したかは base で決める。module のファイルを rename していれば旧いパスで読み、ファイルが無かったときは、ファイルのあった近い祖先の module から辿る (無い module は、そのスコープに生成し得る item 位置のマクロの呼び出しが無いときだけ新しいとみなす。属性マクロや derive が生成する module は検出しない)。再公開の先が既にあった宣言か、ほかの旧い型も (別の再公開か通常の移動で) 来る宣言か、その名前の型としての束縛が変わったファイルに足した宣言なら (base のファイルで、同じ名前の構造体・enum・union・trait・型別名か、その名前か glob を挙げる公開の `use` でその名前を束縛し得た module ごとに、同じものが属性も含めて同じトークンの並びで残り (トークンの間の空白とコメントは問わない)、足したものも無いこと。base のファイルの item 位置のマクロの呼び出しは、展開がマクロの定義次第なので変わったとみなす)、構造体・enum・union・trait は別の型でなくなり得るので blocking な `api.mod` にし、既にあった関数・定数・型別名はシグネチャが同じなら報告しない。こうして解けない再公開 (外部 crate・glob・`pub use` や module の `#[cfg]`・`as` の改名・多段の再公開) は、旧いパスの先の項目を比べられないので、`unverified.reason` が `reexport_target_unresolved` の blocking な `api.mod` にする。ほかの移動と同じく、シグネチャの中の識別子と型のパスが何を指すかは比べない。同じ表記が別の型・trait・定数を指すようになる変更も、変更なしや `moved` として報告し得るので、`moved` は型の互換を保証しない。先のファイルに同じ名前の構造体・enum・union が複数あると、再公開の先を解けても形を比べられず、blocking な `api.mod` に残る。

### Kotlin data class のコンストラクタの既定値

`kotlin_trailing_default_constructor_params` は、トップレベルの `data class` の末尾に既定値付きの `val` / `var` 引数を足す変更について、範囲を限定してソース互換性を証明する。既存の引数の原文・順序・型・既定値と、宣言以外のファイルの内容を保つことが条件。本体・基底クラス・型引数・アノテーションのあるクラスは対象外。初版の型は `Byte`・`Short`・`Int`・`Long`・`Float`・`Double`・`Boolean`・`Char`・`String`（nullable・`kotlin.` 修飾も可）に限定し、既定値は型の有限な範囲に入る十進数、真偽値、エスケープと改行のない文字列、BMP の1文字、nullable の `null` を扱う。別の Kotlin ファイルの `Gauge(2)` や `Gauge(count = 2)` は、そのまま呼べるものとして扱う。この証明が成立すると、コンストラクタの変更だけに由来する impact も外す。staged review でも index のソースで確かめる。

証明する範囲は、通常の参照走査と同じ ignore・隠しファイルの規則で観測した Kotlin ソースの集合。任意の compiler classpath、外部から持ち込まれる宣言、JVM バイナリ、実行時の動作の互換性は保証しない。Gradle・Maven・Ant・Make・CMake・Bazel の既知のビルド定義がある場合は、依存構成が未検証のため証明しない。他言語・未対応ソース・リンク・読み取りや構文解析の失敗・未知の import・別名・拡張・callable reference・生成される `copy` / `componentN` の利用・分解宣言も未検証とする。直接のコンストラクタ呼び出しは変更前の引数名と個数で成立することを確かめ、末尾ラムダと spread は証明しない。import はローカルな対象クラスの別名なしの指定だけを扱う。

監査には生成物も含め、変更したソースは 1 ファイルに限定する。上限はソース 512 件、1 件 2 MiB、合計 8 MiB、10 万ノード、深さ 128。条件や走査の上限で証明できないときは、`unverified.reason: compatibility_unverified` を付けて blocking に残す。非互換だと断定するものではない。独立した構文変更の証拠は Kotlin 未対応の `unsupported_language` のまま残る。

### Python の import による再束縛

Python の関数定義を、無条件の明示的なローカル `from ... import ...` の束縛へ置き換えた変更は、`api_changes.import_rebindings` (hook は `api.import_rebindings`) に公開名・解決先のファイル/名前/0 始まりの行・同値性・同じファイルの同名出現を残します。`binding_verified: false` の出現は束縛先が未証明です。出現数の上限は設けません。名前が残るという分類の訂正だけなら、削除から blocking の変更へ移すだけで、互換とはしません。

`python_import_rebinding` の互換判定には別の狭い証明が必要です。通常の関数の AST が同じで、注釈・既定値が静的なプリミティブ型/値、戻り式が引数とリテラル・演算子だけ、module のグローバル値への依存がなく、ローカル import の経路に循環や初期化時の副作用がなく、リポジトリ全体で関数値の持ち出し・別名化・内省・動的な束縛がないと確かめられる場合に限ります。条件付き/関数内の import、デコレータ、未解決の import、名前空間の import、契約が未証明のものは blocking を保ちます。`refs` の出現は削りません。staged review は index のスナップショットを使い、作業ツリーで代用した証拠を index の事実として残しません。

同じモジュールで `def total(x)` を `def sum_values(x)` に改名し、その後の無条件の `total = sum_values` が最終的な束縛だと確認できる場合、旧名は引き続き import できる。`review` は `total` を `api.mod` に分類する。引数と戻り値が同じでも `total.__name__` は `"sum_values"` になるため、互換性は未確認とする。

### Python の削除判定でのモジュール別名

`u.total()` のような属性呼び出しでは、その参照位置から見える `u` の import を調べる。別の関数内に `import math as u` があっても、モジュール直下の `u` を使う呼び出しには影響しない。条件付きの import や同じスコープでの競合で参照先を特定できなければ、削除を blocking に残す。

`from bridge import u` は、`bridge` が公開する値を取り込む。その値が削除元のモジュールでありうる場合、`u.total()` が残っていれば `total` の削除は `api.rm` になる。`globals()['u']` への代入でモジュール直下の `u` が差し替わりうる場合も同じ扱いになる。Python は識別子の `ｕ` と `u` を同じ名前として扱うが、辞書の文字列キー `'ｕ'` と `'u'` は区別する。

### Python の関数名を文字列で参照する場合

モジュール直下の関数を削除すると、`review` は Python の文字列を介した名前の参照も調べる。`globals()["total"]`、`globals().get("total")`、`getattr(module, "total")`、`mock.patch("pkg.module.total")` などが残ると、削除は `api.rm` に入り、hook は終了コード 1 を返す。通常の辞書キーやログに同じ文字列があるだけなら `api.rm_dead` にできる。ソースの読み取りや解析が失敗した場合、または1ファイル 2 MiB・合計 64 MiB の上限を超えた場合は、未確認の候補を blocking に残し、理由を `truncations` に出す。

名前空間の辞書 (`globals()`・`vars(module)`・`module.__dict__`) から引く式は、`[名前]` のほか、`get`・`pop`・`setdefault`・`__getitem__` の呼び出しも調べる。`dict(globals())`・`{**globals()}`・`globals().copy()`・`globals() | extra` のように写した辞書も、同じに扱う。`names = globals()` のように変数に入れた辞書は、同じファイルの `names[名前]` と `names.get(名前)` も調べる。変数で追うのは、`globals()` と、import したモジュールの辞書だけになる。`args = vars(parser.parse_args())` のような辞書は、関数を持つモジュールとは分からないので数えない。`globals().items()` のように全部の関数を並べる式も、名前を指さないので数えない。

`eval`・`exec` に渡したコードも調べる。コードが文字列リテラルなら、その中の名前を参照に数える。実行時に決まるコードは、書いたファイルの関数をどれも呼びうるので、そのファイルから消した関数を `api.rm` に残す。`eval(text, {"x": 1})` のように、`globals()` などではない名前空間を渡す式は数えない。

関数を改名した場合も同じ参照を調べる。たとえば `total` を `sum_values` に改名して直接の呼び出しを直しても、`mock.patch("tools.util.total")` は旧名を探して `AttributeError` になる。`review` は改名を `rename_candidates` に記録した場合も、残った参照が指す旧名を `api.rm` に出す。

別のモジュールで `total = 7` と代入してから `assert total == 7` と書いた場合、その `total` は当該モジュールの整数を指す。`api.total` の呼び出し側が改名に追随していれば、この整数の読み取りだけで `api.rm` にはならない。旧名を取り込む `from api import total` が残れば、削除は引き続き `api.rm` に入る。

`getattr(target, name)` のように名前が実行時に決まる式は、どの関数を引くのか分からないので、消した関数をすべて `api.rm` に残す。ただし、次の式は消した関数を指せないので、参照に数えない。

- **名前の一部が文字列で決まっていて、関数の名前と合わない式**: `getattr(target, f"on_{event}")` と `getattr(target, "on_" + event)` は、`on_close` の参照には数え、`settle` の参照には数えない。読むのは f-string と `+` の連結だけで、`"on_%s" % event`・`"on_{}".format(event)`・`f"{name}"` は、どの関数も指しうる式として数える。`attrgetter(f"on_{event}")` も、`event` が `.` を含むと別の属性まで読むので、どの関数も指しうる。
- **点でつないだ名前になりえない `patch` の対象**: `mock.patch` は `ledger.settle` の形の文字列を受け取るので、`client.patch(f"/items/{item}")` や `@router.patch(f"/{PREFIX}/items")` は数えない。文字列の決まっている部分に `/` や `?` のような記号があり、その記号を名前に含む Python のファイルもフォルダも workspace に無いときに限る。`mock.patch(f"ledger.{name}")` は数える。`mock.patch` は `pkg:ledger.settle` の形も受け取るので、記号が `:` だけのときも数える。
- **`mock` ではない外部モジュールの `patch`**: `requests.patch(url)` は、受け手がモジュール直下の `import requests` (`import requests as r` も同じ) の束縛で、同名のファイルもフォルダも workspace に無ければ数えない。名前に `mock`・`test`・`fudge`・`dingus` を含むモジュールは、`mock.patch` と同じ関数を持ちうるので数える。受け手が引数の `client.patch(url)` は、`mocker.patch(target)` と区別できないので数える。
- **メソッドの `self`・`cls` から引く式**: `getattr(self, name)` や `setattr(self, key, value)` は、後に述べる条件で数えない。
- **自分のモジュールから引く式**: `getattr(sys.modules[__name__], name)` は、`globals()[name]` と同じく、そのファイルから消した関数の参照にだけ数える。消した関数のモジュールから今も import しているファイルでは、変更前にその関数も import していたかもしれないので、参照に数える。`__name__` を束縛し直すファイルでは、どの関数も指しうる式として数える。
- **外部モジュールから引く式**: `getattr(math, name)` は、名前がリテラルでも変数でも数えない。`math` や `os` は、消した関数を持たないからだ。

受け手による 3 つの規則の対象は、`getattr`・`hasattr`・`setattr`・`delattr`、`monkeypatch.setattr(os, name, value)`、`patch.object(os, name)`、`vars(math)[name]`、`math.__dict__[name]`、`vars(math).get(name)` である。

`self`・`cls` とみなすのは、クラスの本体に直接書いた `def` の最初の位置引数に限る。`@staticmethod` の付いた関数と、メソッドの中のどこかで同じ名前を束縛し直す場合 (代入・`for`・`with ... as`・入れ子の関数の引数など) は除く。`getattr(self.target, name)` のような属性の連鎖は数える。

インスタンスの属性に関数を入れる処理は、ふつう関数を名指しするか、モジュールから名前で引くので、その行を参照に数えられる。モジュールそのものを渡す処理では、どちらの式も残らない。そのため、workspace に次の式が 1 つでもあれば、`self`・`cls` から引く式も数える。

- 消した関数のモジュールを値として渡す式 (`vars(ledger)`・`load(ledger)`・`ledger.__dict__`・`ledger.py` の中の `globals()` など)。そのモジュールを含むパッケージと、そのモジュールから import しているモジュール (ほかのモジュールの `import *` を通すものも含む) も、変更前に関数を再公開していたかもしれないので同じ扱いにする。`ledger.opening()` や `getattr(ledger, "LIMIT")` は、モジュールを渡さない。
- 実行時に選んだモジュールを値として渡す式 (`load(import_module(name))`・`module = sys.modules[name]` など) と、名前空間を渡してコードを実行する `exec(code, namespace)`。
- クラスのインスタンスがモジュールになりうる式。識別子 `ModuleType`、`class Lazy(type(sys))` のように基底クラスを式で決めるクラス (`namedtuple(...)` は除く)、`__class__` への代入が当たる。

初めの 2 つの式は、関数を別のモジュールへ移すこともできる。どちらかがあれば、`sys.modules[__name__]` から引く式も数える。

関数の定義に付けたデコレータが関数を登録し、別の処理が `setattr(self, name, func)` で属性に移す場合は、見つけられない。

外部モジュールとみなす受け手は、モジュール直下の `import math` や `import numpy as np` で束縛し、ほかで束縛し直さない名前に限る。関数の引数、`from X import y` で取り込んだ値、`os.path` のような属性の連鎖から引く式は参照に数える。モジュールが外部にあることは、次の条件で確かめる。

- 標準ライブラリ (Python 3.9〜3.14 のどの版にもある公開モジュール。`builtins` を除く): 呼び出し側のディレクトリから workspace の root までと `src` に、同名のモジュール・パッケージ・ディレクトリが無い。`pyproject.toml` などの配布の設定があってもよい。
- `numpy` などのほかのモジュール: 上の条件に加えて、確認するディレクトリに `pyproject.toml`・`setup.cfg`・`setup.py` が無く、workspace のどこにも、その名前で読まれうるファイル (拡張モジュール・スタブ・symlink を含む) と、Python のファイルを含む同名のディレクトリ (workspace までのパスを含む) が無い。ほかのディレクトリの配布の設定がその名前を付けうるときも、外部とはみなさない。呼び出し側のファイルに識別子 `sys`・`chdir`・`fchdir`・`import_module` があれば、探索先を変えうるので外部とはみなさない。
- `builtins` と、`__main__` のように `_` で始まる名前のモジュール: 外部とはみなさない。

標準ライブラリとほかのモジュールのどちらでも、呼び出し側のファイルに識別子 `modules`・`meta_path`・`path_hooks`・`path_importer_cache`・`__builtins__` がある場合、確認するディレクトリに `.pth`・`sitecustomize.py`・`usercustomize.py` がある場合、項目が合計 4096 件を超える場合、`--staged` の index に symlink か submodule がある場合は、参照に数える。同じ差分で消したモジュールや移したモジュールは、まだ元の場所にあるものとして確かめる。

実行時に受け手を差し替える処理が別のファイルにあっても、この条件では見つけられない。たとえば `mock.patch("app.math", ledger)` で `app` の `math` を差し替えると、`getattr(math, name)` は `ledger` の関数を引ける。`PYTHONPATH` に標準ライブラリと同名のファイルを置く場合と、`--dir` の外のファイルが消した関数を再公開していた場合も同じである。

文字列の名前を理由に `api.rm` へ残した関数には、理由の行を `name_lookups` で添える。`api_changes.removed[]` と hook の `api.rm[]` で同じ形になる。

```json
{"name":"settle","kind":"function","file":"ledger.py","name_lookups":{"observed":1,"complete":true,"omitted":0,"sites":[{"file":"gauges.py","line":4,"kind":"dynamic"}]}}
```

| 欄 | 内容 |
|---|---|
| `observed` | 見つけた位置の数 (同じ行の同じ種類は 1 件) |
| `complete` | Python のファイルをすべて調べたか。どの関数も指しうる位置が 5 件以上集まって残りのファイルを調べなかった場合と、読み取りや解析に失敗した場合は `false` |
| `omitted` | 見つけた位置のうち、`sites` に載せなかった数 |
| `sites` | 先頭の 5 件。`literal` を先に、それぞれパスと行の順に並べる。`line` は 0 始まり |
| `sites[].kind` | `literal` は、文字列リテラルがその関数の名前を指すもの。`dynamic` は、名前の全部か一部が実行時に決まるもの。`__all__` に残った名前は `literal`、組み立てを決められない `__all__` は `dynamic` になる |

`globals()[name]`・`globals().get(name)`・`eval(text)` と `__all__` は、`import *` の無いファイルなら同じファイルの関数だけに届くので、そのファイルから消した関数にだけ添える。`sys.modules[__name__]` から引く式も、上に挙げた場合を除いて同じである。識別子の参照が残って `api.rm` に入る関数には付かない。その参照は `refs` で調べる。staged snapshot を作れず、作業ツリーが index と異なる場合も付かない。

### Python の受け手が未解決なメンバー削除

`api_changes.removed_unresolved`（hook では `api.rm_unresolved`）は、削除が確定していても、残った属性参照の受け手を特定できず、使用位置の型要求だけが分かる候補を報告する。`confidence: "low"` の情報提供として扱い、hook を止めない。削除メンバーへの参照の有無は未確定で、`removed_dead` の証明条件は変えない。シェルの解析エラーで削除自体を確定できない `uncertain_removals` / `rm_unverified` も別区分のまま維持する。

対象はデコレータのない通常のメソッドで、旧側に同名メンバーの再束縛や属性書き込みの手掛かりがなく、旧パスに所有クラスが残るものに限る。静的な参照入力が完全で、別クラスの同名フィールド宣言が少なくとも1件あることも必要になる。全出現が、既存の別フィールドへの帰属証明、または対応する型要求の位置での未解決な属性読み取りでなければならない。フィールド宣言は名前の衝突を説明する根拠であり、受け手の型の証明には使わない。別クラスのフィールド読み取りには、削除元の所有クラスについて、継承・別名化などを通じた利用がないと確認する既存の条件も適用する。対応付けが曖昧な移動は対象外とする。

型要求として扱うのは、単項 `+`・`-`・`~`、相手が整数・浮動小数点リテラルの算術・ビット演算（`%` を除く）と順序比較、再束縛のない `int`・`float`・`abs`・`round`・`range`・`len` への単一引数である。`sum` は生成式またはリスト内包1個を受け取り、start が無いか数値リテラルの場合に限る。値の伝播は括弧、条件式の分岐、`for` が1個の内包の本体だけを扱う。すべての外側の生成式は、上限付きの括弧だけを挟んで、再束縛のない`sum`へ直接渡されなければならない。外へ渡る生成式はblockingに残し、その場で評価されるリスト内包とは区別する。

受け手も注釈のない通常の引数と、その内包の変数に限定する。内包のiterableは、上限を設けて括弧を除いた後、注釈・再束縛のない引数か、呼び出しを含まず、再束縛のない関数引数を根とする属性連鎖でなければならない。属性連鎖の根となる引数に既定値がある場合は保留する。型付きの根は通常のクラスへ解決でき、最初のフィールドが注釈・再束縛のない`__init__`引数から一度だけ代入されている場合に限る。フィールドの明示型、型付きconstructor引数、装飾付きメンバー、不明な根の型は保留する。型付きiterable、局所の別名、明示的なconstructorやfactoryの結果は、既存のフィールド証明で読み取りを解決できる場合を除きblockingに残す。

呼び出し、所有クラスやインスタンスが分かる受け手、`self` / `cls`、外へ渡る bound method、property、staticmethod、classmethod は blocking に残す。真偽値・等値比較・文字列化、不明な消費先、`any`・`sorted`・`max`、対応する消費先のないコレクションも同様に扱う。外側に `try` / `with` がある場合、名前の再束縛、`builtins` へのアクセスの手掛かり、解析失敗、不完全な入力がある場合も、この区分へ移さない。単一・バッチの `refs` 出力は変えない。

この推論には、旧コードでその演算を評価した際、メソッド値による `TypeError` を意図して利用していなかったという前提がある。`sum`には通常の数値加算という前提も置き、旧候補ファイルか現在の解析範囲に`__add__`・`__radd__`の手掛かりがあれば`sum_element`へ分類しない。外部の独自数値型は判定できない。実行時の健全性は検証しない。関数をまたぐ例外捕捉、外部の利用者、観測した静的入力の外で行われる builtins やクラスの書き換えは未解決のままである。そのため、安全と断定せず、確認に使う型要求と位置を出力する。

```json
{"name":"Board.slot","kind":"method","file":"shop/board.py","refs_internal":0,"reason":"unresolved_receiver_type_demand","confidence":"low","references":[{"file":"shop/report.py","line":3,"column":20,"demand":"sum_element"}],"field_owners":[{"file":"shop/board.py","class":"Item","line":4,"column":4}]}
```

参照とフィールド宣言の位置は0始まり。hook では `n`・`f`・`r`、`refs: [{f,l,c,d}]`、`field_owners: [{f,n,l,c}]` を使い、`confidence: "low"` も残す。staged snapshot を作れず、作業ツリーが index と異なる場合は、ほかの参照に基づく降格とともに blocking の `removed` へ戻す。

`--git --base <rev>` を指定した場合、`missing_cochanges` の blame 解析にも同じ base を使う。複数コミット分の PR をまとめてレビューするときも、diff と共変更候補の解析範囲が揃う。

`missing_cochanges` は、共変更が 3 回以上あるペアだけを候補にする（`--cochange-min-samples`、既定 3）。変更行 blame では証拠コミットが 2 件だけの起点がよく現れ、「1 回だけ一緒に変わった」ペアが confidence 1.0 として上位に並ぶため。探索的に小標本まで見たい場合は `--cochange-min-samples 2` を指定する（単体の `cochange` コマンドは既定 2 のまま）。候補の重複排除と上位 10 件の選択には、単体コマンドと同じ平滑化済みの `score` を使う。3/3 の小標本が 30/40 のような十分な標本より機械的に上位へ来るのを防ぐためで、raw confidence は証拠の表示と閾値判定に使う。

ロックファイルと、ソースに対応する依存宣言ファイル（`Cargo.toml` / `package.json` / `pyproject.toml` など）は `missing_cochanges` の候補にしない。依存を追加するコミットでは、これらとソースが必ず一緒に変わるので、履歴相関は 100% になる。しかしその相関は「依存を追加したとき」に限ったもので、import を 1 行も増減させない本体変更とは因果関係がない。依存宣言ファイルを候補から外すのは、ソースと同じエコシステムで、そのソースから見て最も近いものとの組だけに限る（`Cargo.toml` と Python スクリプトのような別エコシステムの組は候補に残る）。単体の `cochange` コマンドは、「過去に一緒に変更された」事実として依存宣言ファイルを出し続ける（ロックファイルは生成物なので両方で除外）。

**外部 snapshot と生成元テストの関係は方向付きで扱う。** snapshot を更新しただけの差分に対して、「生成元テストも変更漏れでは」とは出さない。snapshot は被テスト対象の出力が変わったときにも更新されるので、「テストを変えたら snapshot も変わる」という期待は成り立っても、その逆は成り立たないためである。逆方向は残す。テストを変更したのに snapshot が欠けている場合は、候補に出る。抑制するのは次をすべて満たすペアだけで、1 つでも確認できなければ候補に残す:

- snapshot の直上ディレクトリが正確に `__snapshots__` で、ファイル名末尾の `.snap` を 1 回だけ除いたパスが欠落候補と完全一致する（Jest / Vitest / Bun が共有する標準規約。`tests/__snapshots__/widget.test.tsx.snap` → `tests/widget.test.tsx`）
- 生成元テストが実在する通常ファイルである
- snapshot の**先頭行が既知のランナーヘッダと完全一致**する（`// Vitest Snapshot v1, …` など）。パス規約だけでは手書き fixture や別用途の `.snap` を巻き込むため、生成出力であることをファイル自身で確認する

`.gitattributes` の `linguist-generated` とは判定経路が独立している（あちらは「生成物一般」の宣言で、指定すると両方向とも候補から消える）。カスタム snapshot resolver、inline snapshot、`.snap` 以外の形式は対象外で、いずれも履歴相関を情報として出す。グローバルの `--include-generated` を付けるとこの方向付けも無効化する。単体の `cochange` コマンドは探索的な用途なので方向付けしない。

なお、これは「テスト変更が不要だと証明した」ものではない（期待値だけ更新して必要なテストロジックの変更を忘れることはある）。標準の生成関係にあるペアについて、履歴相関だけを根拠に逆方向の変更を要求しないという推薦方針。

`api_changes.compatible_modified` には、シグネチャ文字列は変わるが既存の呼び出しとの互換性を保つ変更を出力する。次の変更は informational として扱い、`--hook` の blocking 対象にしない。

- React component の HOC ラップ
- Rust の一意な root 関数のヘッダを、非 generic・制限なしの `pub type` で書き直す変更と、その別名を展開した型へ戻す変更（`transparent_rust_type_alias`）。旧新それぞれのファイルの別名と import 環境を確かめる。
- 未参照の object member の削除
- TypeScript の引数に union の要素を追加しても、既存の呼び出しは互換になる場合がある。宣言または呼び出しに `@ts-expect-error` が掛かる場合は、この指示自体がコンパイルエラーになり得るため blocking に残す。[引数の union 拡大](nullable-input.md)。
- TS/TSX のトップレベル関数の末尾への optional / default 引数の追加（`trailing_optional_params`）。引数リスト中の行コメント・ブロックコメント・JSDoc で既存の引数や追加する引数を説明できる。変更前後のどちらかの引数リストのコメントに `@internal` や `@ts-expect-error` などの型検査指示があると、この互換判定を見送る
  - 関数を宣言するファイルだけを変更したときは、既存引数の型に `import type { Session } from './session.js'` のような名前付きの型 import を使える。変更前後で同じファイルを指し、そのファイルが `export type Session = { id: string }` のように右辺が自己完結した型別名を直接公開していることを確かめる。再 export、宣言をマージできる interface、解決先が不明な import は保留する。staged のスナップショットでシンボリックリンクやサブモジュールを省略した場合、または省略の記録を読めない場合も保留する
- TypeScript の inline object 引数型への optional プロパティ追加。リポジトリ内の呼び出しが追加キーを省略するか、渡す値の型を確認できる場合に限る。他の枝が変わらない union の、一意な object 枝も含む（`optional_object_props`）
  - 直接 export する関数の引数が一つで、その引数を分割代入する場合は、その引数だけが使う非公開のオブジェクト型の `type` や単独の `interface` も同じモジュールで解決する。たとえば `BadgeProps` に `emphasis?: boolean` を足し、`Badge` の引数に `emphasis = false` を加えても、既存の `<Badge label="a" />` はそのまま呼べる。利用箇所にも同じ互換性検査を適用する。宣言がマージされる場合や型の参照先を特定できない場合は保留する。
- export した TS/TSX のトップレベル関数の、唯一の引数の object 型からの optional プロパティの削除。型は inline またはこの props だけに使う同じファイルの非公開の別名とし、解析したリポジトリのどの JSX 要素・直接呼び出しも、削除したキーを渡さないことが条件（`optional_object_props_removed`）。リポジトリ内の証拠に基づく分類なので、リポジトリの外の利用者には破壊的な変更になり得る
- Python のトップレベル関数 / モジュール直下のクラスメソッドの末尾への、kwonly+default 引数または positional default 引数の追加（`trailing_optional_params`）。デコレータの差分がある場合や同名関数が複数定義されている場合は、保守的に blocking を維持する
- JavaScript・Ruby・Kotlin・Swift・C#・C++ の関数とメソッドの末尾への、省略できる引数の追加（`trailing_optional_params`）。リポジトリの中の使い方がどれも、足した引数に届かない直接の呼び出しのときに限る。条件は[末尾に省略できる引数を足した変更](#末尾に省略できる引数を足した変更)を参照
- 使う側を壊さない型の見出しの変更（`type_header_compatible`）。基底を足す、継承を許す、公開範囲を広げるといったもの。[型の見出しの書き換え](#型の見出しの書き換え)を参照
- Rust の関数・inherent impl のメソッドへの `const` の追加（`rust_const_fn_added`）。const の文脈の外からの呼び出しは変わらないので、呼び出し元は `impact_info` に残す。違ってよいのは `const` だけで、ほかの宣言・属性・外側のモジュールや `impl` のヘッダ・ファイルの import と、宣言に現れる名前の同じファイルの宣言（型別名・`use` の別名・配列長の定数など。それらが使う名前もたどる）は変わらないことが条件。戻り値が `impl Trait` の関数は、隠れた型と外に漏れる auto trait が本体で決まるので、本体と、その本体が参照する同じファイルの宣言も変わらないことが条件。マクロの token tree は原文を保ち、空の impl を含む impl ヘッダと、入れ子の `impl`・マクロ呼び出しは囲む宣言と属性も含めて比べ、そこに現れる名前も依存先として調べる。参照先が旧新とも一意な関数なら、既存のヘッダ正規化の下で const を足しただけで本体のトークンが不変な変更も許す。関数自身の `const` だけは除くので、関数内の未変更の `assert!` は証明を妨げない。位置依存または未証明のマクロ呼び出しは、行と Unicode 文字の列も不変であることを求める。別名と入れ子のマクロトークンも保留する。単純な assert と、入れ子のマクロ・属性・呼び出しを含まない一意な先行 root マクロ定義だけは位置を問わないが、同一ファイル内のマクロ束縛が不明ならこの例外は使わない。ヘッダのマクロは未対応のまま保守的に残す。`const` を外す変更や、引数・戻り値・ジェネリクス・`unsafe`・`async`・`extern`・公開範囲の同時の変更は blocking を維持する。同じファイルに同名の宣言（別の `impl` のメソッド、`cfg` で分けた関数）があると呼び出し元を区別できないので、`impacts` は残る

Rust の root 自由関数・定数を移すのと同時に互換な宣言変更をした場合は、`moved` と `const_value_changes`（初期化式の変更）、または `compatible_modified`（透過的な型別名・自由関数への const 追加）を報告できる。const 追加は #113 の宣言依存の完全な比較に加え、別ファイルでの型の名前解決も確かめる。`impl Trait` 戻り値と rename 差分の const 追加は証明しない。名前・種別・宣言・移動先が一意であることを求める。追加証明は、edition を明示した通常の Cargo モジュールと非 optional の直接 path dependency（依存キーの改名を含む）を扱い、全参照が移動先を指す直接パスか移動先ファイル内の素の名前であることを確かめる。旧パスの残存、import・再公開の別名、曖昧な所有元、可視性縮小、非互換変更は従来の削除判定に残す。初期化式の値は評価せず、`const_value` は宣言した型が変わらないことを表す。

移動の型の証明では primitive 名も束縛を照合し、raw 識別子は索引で正規化する。glob・未知属性が primitive 名を隠す可能性も保留する。移動の証明では、std / core / alloc 起点の import も、旧新の両ファイルで先頭名が束縛されていない場合だけ型の証拠にする。依存名の証明では raw identifier を正規化し、参照ファイルに非 ASCII 識別子があれば NFC 同値を否定できないため証明しない。旧新のソース構成を一度ずつ調べ、未知のマクロ・属性、derive、外部ソース取り込み、symlink、build script、Cargo 設定、custom target、参照入力の不完全性があれば証明しない。上限は各側の列挙 10,000 entries と、旧新の Rust 合計 512 ファイル / 8 MiB。生成コードや解析 root 外のコンパイル構成は解決しない。従来の厳密なシグネチャ一致の移動、移動した型のメンバー変更、`refs` と dead-code の出現契約は変えない。

同じシンボルに紐づく `impacts` も破壊的影響としては出さず、`mod_compat` の情報提供だけに留める。`rust_const_fn_added` の `impacts` は影響分析の判定に従い、同じファイルに同名の宣言があれば残す。未参照 object member の判定では、削除キーを 1 個ずつ全リポジトリで検索せずに Aho-Corasick で一括して事前抽出し、各 JS/TS ファイルを最大 1 回だけ parse する。ファイルの収集・読み込み・parse に失敗したときは互換扱いへ降格せず、blocking のままにする。

たとえば `Panel` の引数に `tone?: 'plain' | 'muted'` を足しても、`<Panel label="Name" />` と `Panel({ label: "Name" })` はそのまま呼べる。一方、`Panel(props)` や `<Panel {...props} />` の変数は、既に数値の `tone` を持っているかもしれない。このように引数を検証できない呼び出しがあれば、API 変更を blocking に残す。

呼び出しを検証する対象は、名前付き関数、`const` に直接代入した関数、`React.memo` の利用を確認できたコンポーネント。クラスメソッド、別名での export、参照を調べ切れない場合は blocking に残す。

`optional_object_props` では、同じ変更で型に足した optional プロパティを、分割代入の末尾にも追加できる。既存の要素は別名・既定値を含め、トークンが同じ順序で残ることが条件。追加できるのは shorthand 束縛と、リテラルの既定値を持つ shorthand 束縛だけである。既定値は文字列・数値・真偽値・null・置換のない template・負数に限る。引数の kind、引数全体の既定値、残りのシグネチャは変えない。

束縛を追加する場合、union の他の枝は `undefined` に限る。既定値は、`string`・`number`・`boolean`・null・スカラーのリテラル型、またはこれらだけの union 型に適合する必要がある。リテラルの表記は一致を求めるが、escape のない文字列では引用符の違いを許す。同じファイルの一意で型引数を持たない別名は、union や括弧を通してたどる。`import type { Tone }` のように文全体が型専用の名前付き import は、相対パスが一つの TypeScript モジュールに解決し、そこでスカラー型やその union の別名を直接公開していれば照合できる。同じファイルの `(typeof tones)[number]["value"]` のような別名では、トップレベルの `as const` 配列の各オブジェクトを調べ、そのキーのリテラルと既定値を照合する。循環、曖昧な束縛や型引数に隠れる束縛、不明な型、BigInt の既定値、旧式の 8 進数、文字列や template の数字 escape は証明しない。

rest・computed key・入れ子・キーや束縛の重複・新しい別名は、この証明の対象外となる。旧型に既にあるキーの束縛追加も扱わない。新しい束縛名が後続引数の既定値や、プロパティ型・戻り値型の `typeof` などに現れる場合も blocking を維持する。direct eval、escape を含む識別子、未対応のメンバー形式は証明しない。

新しい束縛は、関数本体直下の lexical 宣言・関数宣言と、同じ関数 scope の `var` 束縛に衝突してはならない。未知の宣言形式は blocking を維持する。戻り値型が推論される関数では、呼び出し元が省略できるプロパティを足す場合でも、戻り値の型を確かめる。たとえば本体が同じ `return tone` でも、分割代入に `tone` を足すと、外側の変数を返していた関数の公開契約が変わり得る。型注釈のない戻り値では、通常の JSX 要素を直接返す形を除き、本体の書き換えは保守的に blocking とする。整形だけの差分もこの判定に含む。

React の `memo()` で包んだ関数部品は、変更の前後で包み方が同じなら、包んだ関数で証明する (`export const Tag = memo(function Tag(props) { … })` や arrow 関数)。宣言は、型注釈の無い一意なトップレベルの `const` で、初期化子 (括弧は透過する) が `memo` (`memo as m` も) に function 式か arrow 関数を 1 つだけ渡すこと。関数の種類と、その前後のトークン (`export const Tag = memo(` と `);`) は変えない。比較関数・型引数・`React.memo`・`memo` の中の `forwardRef`・ほかの wrapper は、包んだ関数の新しい型に合うことを証明できないので、従来の分類を維持する。その名前は `"react"` からの値の named import の `memo` だけで束縛し (`import type`・`{ type memo }` は不可)、ファイルのどこにも module のほかの束縛・`var` 宣言・書き込みが無いこと。`react` は、相対でない import の解決器が、ファイルの祖先の `package.json`（ルートかワークスペースのパッケージのもの）の registry の依存に解決すること (`paths`・`baseUrl`・`typeRoots`・classic の解決・ワークスペースのパッケージ・registry でない上書きがあれば証明しない)。解析するディレクトリの全体も、後述の JSX の証明と同じ監査を通ること。この証明では、ignore に関係なくすべての TS/JS のソースを流して読み、在庫のファイル数の上限は掛けない。diff はその環境を変えないこと。`tsconfig*.json` / `jsconfig*.json`、`extends`・`references` で読む設定、`package.json`、パッケージマネージャの設定、ロックファイル、Yarn の PnP のファイル、`lerna.json` を変えず、変えた TS/JS のソースの変更前の中身も同じ監査を通ること。改名したファイルは証明しない。省略可能なプロパティを追加する場合は、包まない関数と同じく、呼び出し元で渡す値も確認する。

`optional_object_props_removed` では、旧新の宣言を AST のトークンで比べる。object 型から消えてよいのは、通常の名前の optional な `property_signature` と、その分割代入の束縛だけである。残りのメンバー、残りの束縛（別名・既定値を含む）とその順序、引数の kind、ヘッダ、戻り値型は変えない。method・call・construct・index signature、union、引数全体の既定値、rest、2 個目の引数は blocking を維持する。

inline object 型に加え、同じファイルの root 直下にある、一意で非公開の単純な型エイリアスも解決する。値は通常の object 型で、旧新の名前が同じであり、各版の識別子の出現が宣言名とこの関数の唯一の props 注釈だけであることを求める。公開・共有された別名、別名の連鎖、interface、交差型、ジェネリック型、import した別名は未証明のまま残す。`Args["hint"]` や `keyof Args` などの利用があれば、この局所的な証明は使わない。`ComponentProps<typeof Panel>`・`Parameters<typeof Panel>` は従来の利用の一覧で未証明となり、削除した属性の転送や JSX spread も証明しない。変更された呼び出しにも削除キーを渡さない証明を課すため、staged モードを含め、呼び出し行を変えただけでは解決済みにしない。

残ったプロパティと戻り値型が参照する型は、同じファイルの型別名と interface をたどり、旧新で一致することを確かめる。ほかのファイルの型はたどらない。相対パスで import した型は証明しない。宣言のファイルにある別の export を経由して、変わった型が戻ってくることがあるためである。registry の依存から import した型と、リポジトリで宣言していない大域の型（lib や `@types` のもの）は、diff が宣言のファイル以外を 1 つも変えていないときだけ受け入れる。lock ファイルと `package.json` の変更も、ほかのファイルの変更に数える。import 文が変わらないことも条件。リポジトリのどこか（ignore したファイルを含む）で宣言した大域の型（`declare global` の中や、module でない TS ファイルのトップレベル）は証明しない。`typeof`・`infer`・mapped type と、class・enum・namespace への参照は証明しない。

利用側では、リポジトリのソースを閉じた一覧として読み、名前の出現をすべて確かめる。出現は、宣言・通常の named import・削除したキーを渡さない利用のどれかに限る。利用として認めるのは、関数名を直接タグにした JSX 要素と、通常のキーと shorthand だけの object リテラル 1 個を渡す直接呼び出しである。JSX 要素の spread・名前空間付きの属性名・型引数・重複した属性は認めない。直接呼び出しは、明示の戻り値型が変わらないときだけ認める。`children` を消す場合は、開始と終了のタグの間に何か（空白を含む）がある要素も認めない。戻り値型の注釈が無い場合は、直接返す値の種類（JSX・文字列・数値・真偽値・null）が旧新で一致することを求める。

JSX の名前空間を差し替えると、属性を書かない要素でも型検査の結果が変わり得る。そのため、次のどれかがあれば証明しない。

- リポジトリのどれかの `tsconfig*.json` / `jsconfig*.json`、またはいちばん近い祖先の設定にある `jsxFactory`・`jsxFragmentFactory`・`react` 以外の `jsxImportSource`
- 同じ設定の、`react` やその配下（`react/jsx-runtime` など）に当たり得る `paths` のキー（`*` を含む）と、ローカルの `react` がある `baseUrl`
- tsconfig / jsconfig の `extends`・`references` が指す、パッケージの設定やディレクトリの外の設定と、読めない設定
- リポジトリのどれかの TS / JS / `.d.ts` のファイルにある、`JSX` という名前を作る宣言・公開（`export { Types as JSX }`・`import JSX = ...`・`declare global` や module の augmentation の中の `namespace JSX` など。`import type { JSX } from "react"` のように、React の `JSX` を同じ名前で束縛するだけの import は認める）
- 同じファイルの `@jsx`・`@jsxImportSource`・`@jsxFrag` などの pragma コメント（TypeScript は pragma の名前の大文字小文字を区別しない）
- 同じファイルの `declare module "react"`・`"react/jsx-runtime"`・`"react/jsx-dev-runtime"` の augmentation。`declare` を省いた module 宣言（`.d.ts` で書ける）、`@types/react` とその配下の augmentation、`node_modules` を通る相対・絶対の指定子（`"../node_modules/@types/react"` など）の augmentation も同じく数える
- `node_modules` の中か解析するディレクトリの外を指す `paths` の置き換え先と `baseUrl`、`\` を含む `baseUrl`。どの設定もプロジェクトとして、`extends` で引き継ぐ `baseUrl` と `paths`（自分の値、無ければ後に書いた `extends` の先の値）で解く。置き換え先は、その `baseUrl`（無ければ `paths` を書いた設定のディレクトリ）から、`*` に区切りの無い名前と空を入れて解く。`*` の隣の固定の `.` が捕獲と合わせて `..` になり得るもの（`.*`・`*.` など）も証明しない。`${configDir}` は、その値を実効値とする設定 (自分の値か、後に書いた `extends` の先の値が前のものを上書きする) のディレクトリに置き換える（`files`・`include`・`typeRoots`・相対の `types` と、ローカルの `react` を探す `baseUrl` も同じ）
- ディレクトリのどこかの `package.json` の `types`・`typings`・`main`・`module`・`exports`・`typesVersions`・`imports` が、ディレクトリの外を指すもの。ディレクトリの import・`types`・reference から、そのファイルが入口になり得る。ディレクトリの祖先の `package.json` で、`imports`（`#` の指定子）か、`name` と `exports`（自己参照）を持つものも同じ
- ディレクトリの外へ出る指定子。外のファイルは監査しないが、import で TypeScript のプログラムに入り得る。そのため、指定子を持つ TS のソース（どれかの設定が `allowJs`・`checkJs` を有効にすれば JS のソースも。`jsconfig.json` は既定で有効）を全て解析し、`import`・`export … from`・`import()`（型の位置を含む）・`require()`・`import x = require()`・`declare module` の指定子を調べる。外へ解かれる相対・絶対のパス、ほかのどこかに `..` を含む指定子と、`paths` の別名（実際の `*` の捕獲を入れて、使う設定ごとに解く）か `baseUrl` の下の解決が外へ出る指定子、escape と行の継続を含む文字列（復号しない）があれば証明しない。JS のソースでは、JSDoc の `@import … from "…"`・`import("…")` 型も依存になるので、コメントの中のそれらの指定子も数える。指定子でない文字列・ほかのコメントと、TypeScript が解決しない動的な指定子（`import(name)`・置換のある template）は数えない
- 同じファイルの `/// <reference no-default-lib="true" />`、取り込む先のファイルが無い `path`、registry の依存でない `types`

reference directive は TypeScript と同じく読む。タグと属性の名前の大文字小文字を区別せず、`=` の前後の空白（タブを含む）と、どちらの引用符も認める。

自動の runtime（`jsx: react-jsx` / `react-jsxdev`）の import はソースに現れない。そのため、`react` と `@types/react` が `npm:` の別名でない registry の依存であることも求める。次のどれかがあるときも証明しない。

- registry でない `@types/*`
- git・URL・ディレクトリの外のパスから中身を入れる依存
- registry の依存でないパッケージを指す `compilerOptions.types`

`@/*` のような React と無関係な `paths` と、`declare module "*.svg"` のようなワイルドカードの module は認める。ワイルドカードの module は、ファイルに解決できない指定子にだけ当たるので、どちらの一覧も止めない。

省略可能な引数・props の削除の証明（`trailing_optional_params_removed` と `optional_object_props_removed`）は、利用の一覧と信頼の境界を共有する。利用の一覧は、`.gitignore`・global ignore・隠しファイルの除外に従う走査のソースを全部解析する。この走査にほかの言語のソースや、`.vue` のような解析できないソースがあれば、従来どおりどちらの証明もしない。走査から外れたファイル（ignore したファイルと隠しファイル。`node_modules` と `.git` の中は除く）は、次のように扱う。

- TS / JS 系のファイル（`.ts`・`.tsx`・`.mts`・`.cts`・`.d.ts`・`.js`・`.jsx`・`.mjs`・`.cjs`）と、埋め込みのソース（`.vue`・`.svelte`・`.astro`・`.mdx`）だけを読む。ほかの言語のファイルは TypeScript の型検査に関わらないので読まない
- 1 回の検出で 1 度だけ、変えた全ての関数の名前をまとめて照合しながら流して読む。名前が識別子の単語として現れれば、現れたものとする。名前のどれかの文字を表す Unicode の escape（`\uXXXX`・`\u{...}`）も数える
- 名前が現れる TS / JS 系のファイルは一覧に加え、同じ規則で証明する。埋め込みのソースに現れるときは証明しない。TS のファイルと、ignore・hidden で除外した JS は、全ての出現がトップレベルの一意なローカル関数の宣言か直接呼び出しだと確認できる場合も認める。import と動的実行の検査を先に行い、代入・プロパティの参照・曖昧な束縛・変更した module からの輸送は保留する
- TS 系のファイル（宣言ファイルを含む）は解析して、依存を集める。対象は `import`・`export … from`・`import()`（`typeof import("…")` のような型の位置を含む）・`require()`・`import x = require()`・`declare module`・`/// <reference path|types>` である。一覧と同じ規則（相対パス・ディレクトリの index・`paths` と `baseUrl`・リポジトリの package の名前と自己参照）で解き、宣言のファイルに解決するものか、解決できず registry の依存とも決められないもの（動的な指定子・`import.meta`・`require` の別名・解決先の無い `paths` など）があれば一覧に加える。相対の指定子は、TypeScript と同じく、ファイル（拡張子の補完と `.js` → `.ts` の読み替えを含む）をディレクトリより先に、実際のファイルで解く。package.json のあるディレクトリ（`types`・`typings`・`main`・`typesVersions` でどのファイルも指せる）と、何も無いパスは、解決できないものとする。解析するディレクトリの外へ一度出て戻る相対パスは、最後に指す位置で決める。そのファイルを経由する運び出し（再 export・namespace import・値の別名）は一覧の規則で止まるので、推移的にはたどらない
- 設定が `allowJs` か `checkJs` を有効にするときは、JS 系のファイルも解析して同じ依存を集める。プログラムに入る JS は、通常の namespace import と JSDoc でモジュールの型を観測できる
- ほかのファイルに解決されるのに、宣言のファイルを読み得る依存もある。1 つ目は、同名のファイルがあるときの、package.json のあるディレクトリへの import と `/// <reference types>` である（`moduleResolution: "node10"` は同名の JavaScript のファイルよりディレクトリの入口を選ぶ）。2 つ目は、大文字小文字を区別しなければ宣言のファイルに当たる名前である。3 つ目は、完全な名前に拡張子を補ったもの（`./proxy.js` を `proxy.js.ts` として読む）である。こうした依存、JS 系のファイルの依存、宣言のファイルの名前の大文字小文字を区別しない出現だけで選んだファイルは、一覧のほかのファイルと同じく確かめる。ただし、ほかのファイルの import の解決先にはしないので、証明を止めることはあっても、証明を成り立たせることはない
- 宣言でない TS 系のファイル（`.ts`・`.tsx`・`.mts`・`.cts`）では、宣言のファイルの名前（`panel.tsx` なら `panel`、`index.tsx` ならディレクトリの名前）も、現れたものとして数える。JS 系のファイルとビルド出力は、関数名と、`allowJs`・`checkJs` のときは依存で選ぶ。それらの設定が無ければ、ignore した JS は TypeScript のプログラムに入らない
- 1 回の検出で、外のファイルを読む量は 1 GiB、解析する量は 64 MiB（1 ファイル 8 MiB）までとし、変えた全ての関数で共有する。ファイルの数には上限を掛けない。読めないファイルがあるときや、上限を超えるときは証明しない。一覧の上限（512 ファイル・8 MiB・検査対象 100,000 ノード・深さ 128）は、一覧に入れたファイルにだけ掛ける。union の各枝は同じ深さで検査し、文字列リテラル型の枝は文字列の原文を持つ 1 ノードとして数える

registry から入れた依存のパッケージ（`node_modules` の中身）は、リポジトリのソースに依存せず、React が定める標準の JSX の契約を変えないものとして信頼する。どちらとも決められないものは、従来の判定を維持する。

監査は、ignore に関係なく、`node_modules` と `.git` を除く全てのファイルを対象にする。対象はソース・`.d.ts`・`tsconfig*.json` / `jsconfig*.json`・`package.json` で、設定と `package.json` は全部読む。走査のソースは、解析した一覧で調べる。走査から外れたファイルは、同じ 1 回の読みで、依存を調べる TS 系のファイルと、印のある TS / JS 系のファイルだけを解析する。印は `JSX`・`declare`・`module`（宣言ファイルだけ）・`@jsx`・`<reference`（後の 2 つは大文字小文字を区別しない）と、ASCII の識別子の文字を表す Unicode の escape である。解析した量は、上の共有する上限に数える。大域の型は、大域の宣言を持ち得る外の TS のファイル（module でないものと `global` を含むもの）だけを読み直し、名前が現れるものを解析する。props の証明は、監査を確かめてから走査の外の利用を探す。権限が無くて開けないディレクトリは外す。同じ利用者が動かす型検査も、そのディレクトリを読めないためである。

次のどれかがあるときは、監査を作らない。監査が無ければ props の証明はせず、末尾の引数の証明は、解決できない import を 1 つも受け入れない。

- ディレクトリの symlink（Linux の `.venv` の `lib64 -> lib` も含む）と、名前から TS / JS 系のソース・埋め込みのソース・設定・`package.json` になり得る symlink（走査は symlink をたどらない）
- ディレクトリの外か `node_modules` を取り込む、tsconfig / jsconfig の `files`・`include`・`typeRoots`（祖先の設定の既定の include を含む。`typeRoots` の `node_modules/@types` は除く）
- ディレクトリの外か `node_modules` を取り込む `/// <reference path>` と、相対パスの `/// <reference types>`
- 読めない設定と `package.json`、読めないか解釈できない `pnpm-workspace.yaml`・`.yarnrc.yml`、解析するディレクトリの外のワークスペースの定義
- どの依存の指定も書き換えられる pnpmfile（`.pnpmfile.cjs`・`.pnpmfile.mjs`・`pnpmfile.js`、`pnpm-workspace.yaml` の `pnpmfile`、ディレクトリの中と祖先の `.npmrc` の `pnpmfile`・`global-pnpmfile`）と、読めない `.npmrc`
- 相対の import と `paths` の解決先を変える、tsconfig / jsconfig の `moduleSuffixes`（`[""]` 以外）と、2 つ以上の項目がある `rootDirs`
- 解釈できない overrides のキー。キーは npm・pnpm・yarn の文法で読み、キーに現れるパッケージ名をすべて数える（pnpm の親子の選択子 `親>子` と yarn のパスの区切りも含む）。`@`・空白・`|` の直後の `>` は、版の範囲（`bridge@>=1.0.0`）の一部とみなす
- 読めない外のファイル、印で選んだ外のファイルの構文エラー、読む量と解析の上限の超過

一覧の中で指定子を解決できない import は、通常の named import で、パッケージが registry の依存のときだけ受け入れる。named import の条件は、import する名前と束縛する名前が、どれも対象と違うことである。registry の依存と見なすのは、次のすべてを満たすパッケージである。

- 同じ名前の `package.json` がリポジトリにも祖先にも無い（ワークスペースのパッケージや自己参照ではない）
- `paths` のキーと `baseUrl` で、指定子の解決先を差し替えられない
- ディレクトリの中と祖先のどの `package.json` も、`file:`・`link:`・`workspace:`・`portal:`・`patch:`・`catalog:`・パス・git や URL の指定で、依存（4 つの欄）・`overrides`・`resolutions`・`pnpm.overrides`・パッチに入れていない。npm の overrides の `$名前` は、直接の依存 `名前` の指定を参照するので、その指定で判定する。参照先の依存が無ければ、決められないものとして扱う
- ディレクトリの中と祖先の `pnpm-workspace.yaml`（`overrides`・`packageExtensions`・`patchedDependencies`・`catalog`・`catalogs`）と `.yarnrc.yml`（`packageExtensions`）でも、registry でない指定で入れていない。pnpm の `catalog:` の参照はここで解き、解けない参照は決められないものとする

いちばん近い `package.json` だけでなく、すべての `package.json` を調べる。巻き上げで、別のパッケージが入れた依存もどこからでも解決され得るためである。

解析するディレクトリの外にワークスペースの定義（`pnpm-workspace.yaml`・`lerna.json`・祖先の `package.json` の `workspaces`）があるときは、決められないものとして扱う。default・namespace・`default as`・文字列の名前・対象と同じ名前の import、`export ... from`、`import()`、`require()` は、指定子を解決できなければ証明しない。副作用だけの import も証明を止める。

`export const` のような値バインディングは宣言全体（初期化子を含む）を比較するが、**値そのものが関数の場合は本体を比較から外す**（`export function` の本体変更が api.mod にならないのと揃える）。本体を比較から外すのは、次の関数の本体に限る。

- 値そのものであるアロー関数 / 関数式（括弧・`as`・`satisfies` 付きも含む）
- React の `memo` / `forwardRef` に包んだ関数
- オブジェクトリテラルのメンバーの関数（メソッド・`key: () => ...`）

引数・型注釈・キーの追加削除は比較する。それ以外の呼び出しに渡すコールバック（`create((set) => ({ ... }))` など）は、中身がストアの形や値そのものを決めるので本体も比較する。分割代入の束縛（`export const { a, b } = obj`）は「その名前へ至る経路 + 初期化子」で比較する（配列は位置を保つ）。同じ分割代入のほかの束縛を追加・削除しても、残った束縛が api.mod にならないようにするためである。default 値・computed key・rest を含むパターンは宣言全体で比較する。

Python の公開型契約を方向付きで分類できる変更には、`api_changes.modified[].contract_change`（hook では `api.mod[].contract`）として `{kind, breaks}` を付ける。対象は `TypedDict` の必須性変更と、モジュール直下の直接的な `Literal` 型エイリアスの値集合の変更である。`Literal` では、値集合の縮小を `literal_values_narrowed`（producer 側が壊れる）、拡大を `literal_values_widened`（consumer 側が壊れる）として報告する。`Literal` は `typing` / `typing_extensions` 由来と証明でき、値が escape / prefix を含まない文字列・10 進整数・真偽値・`None` だけの場合に限る。値の置換、動的な `__all__`、名前の shadow、star import など意味を静的に確定できない場合は方向を推測せず、通常の blocking な `api.mod` に残す。テストファイルは既存の公開 API 面規約どおり検出対象外。型エイリアスの項目は `kind = "type"` の疑似シンボルであり、`symbols` / `refs` / `dead-code` の解析対象には追加しない。

実行時に暗黙呼び出しされるシンボルの除外範囲は API 差分と dead-code で異なる。PHPUnit 規約、TS/JS の constructor、Flyway migration はどちらの公開面からも除外する。一方、Laravel relation や Angular lifecycle hook は dead-code では除外するが、外部公開シグネチャの変更を見逃さないよう API 差分には残す。`--framework` は dead-code 規約の選択であり、この API 差分境界を一律には変更しない。

```bash
# git diff を自動取得してレビュー（推奨）
astro-sight review --dir . --git

# ステージ済み変更をレビュー
astro-sight review --dir . --git --staged

# カスタムベースを指定
astro-sight review --dir . --git --base HEAD~3

# 既に生成済みの patch / PR diff を使う
astro-sight review --dir . --diff-file /tmp/pr.patch
```

出力例:
```json
{
  "impact": { "changes": [...] },
  "missing_cochanges": [
    { "file": "src/service.rs", "expected_with": "src/commands.rs", "confidence": 0.75 }
  ],
  "api_changes": {
    "added": [],
    "removed": [],
    "modified": [
      {
        "name": "greet",
        "kind": "function",
        "file": "src/new.rs",
        "old_signature": "pub fn greet() -> i32 {",
        "new_signature": "pub fn greet(name: &str) -> i32 {"
      }
    ]
  },
  "dead_symbols": []
}
```

## dead-code - デッドコード検出

エクスポートされているが参照されていないシンボルを検出する。diff 指定時は変更関連ファイルのみ、指定なしはプロジェクト全体をスキャン。

```bash
# プロジェクト全体をスキャン
astro-sight dead-code --dir .

# Rust ファイルのみスキャン
astro-sight dead-code --dir . --glob "**/*.rs"

# git diff に関連するファイルのみスキャン
astro-sight dead-code --dir . --git

# ステージ済み変更に関連するファイルのみ
astro-sight dead-code --dir . --git --staged
```

出力例:
```json
{
  "dir": "/path/to/project",
  "scanned_files": 48,
  "dead_symbols": [
    { "name": "unused_helper", "kind": "function", "file": "src/utils.rs", "line": 12 },
    { "name": "OldConfig", "kind": "struct", "file": "src/config.rs", "line": 40 }
  ]
}
```

`line` は名前を書いた行（0 始まり）で、`refs` の定義の行と同じ。`test_only_symbols` には、本番のファイルで定義され、観測した参照がすべてテストからのものだったシンボルを出す。テストファイルで定義した補助は、同じテストや別のテストから使われていれば一覧から外す。走査したテストファイル内の未参照の補助は `dead_symbols` の候補に残る。`--include-tests` を付けると、テストディレクトリも候補の走査に含める。

JavaScript・TypeScript では、`import * as api from "./lib.js"` の後の `api["f"]()` は、解決したモジュールの公開関数 `f` の参照として数える。`api["\u0066"]()` や `import { "f" as call } from "./lib.js"` でも、公開名を復号して同じ関数に対応付ける。

C・C++ の関数プロトタイプやクラス内のメソッド宣言は、`refs` では出現として返すが、`dead-code` では利用に数えない。Rust の `#[cfg(test)]` が付いた項目や `#[test]` 関数、Zig の `test` ブロック内での利用はテストからの参照に数える。参照位置の `test_rules` には `inline_test` が入る。

同名の関数が複数あっても、どれにも参照がないと確認できれば各定義を `dead_symbols` に出す。参照がどの関数を指すか絞れないときは `unverified_symbols` に出す。同名のクラスメンバーは所有者を安全に判別できる場合に限り個別に判定する。PHP では、`Owner::method()` と同一クラス内の `self::method()` を確定参照として扱う。`$obj->method()` や callable 文字列のように owner を確定できない参照がある場合は、スキップする。`static::` は遅延静的束縛によりサブクラスの override に到達し得るため、確定参照としては解決しない。trait を `use` する class / trait / enum 経由の静的呼び出しは、一意に到達する trait method に限り参照として数える。ただし合成先が同名の具象メソッドを持つ場合は、PHP の解決順に従って trait 側へは辿らない。

Ruby では `Builder.new`・`Demo::Builder.new`・`::Demo::Builder.new` のような静的な定数 receiver の呼び出しを、その class が直接定義する通常の instance `initialize` の潜在的な利用として加算する。字句的にネストした module と別ファイルの呼び出しを扱う。本番のファイルで定義した `initialize` をテストからしか呼ばない場合は `test_only_symbols` に分け、本番からの呼び出しがあれば両方の一覧から外す。候補から除外したテスト・生成ファイルも含む、全 Ruby 参照ファイルで所属を確認する。近い module や別の定数束縛がある場合、それを飛ばして外側の同名 class へ解決しない。

この証拠を使うには、通常の class と直接定義した instance initializer がそれぞれ一意である必要がある。継承・class の再オープン・修飾名での class/module 宣言・公開候補名の衝突・singleton の構築処理の上書き・refinement・attr 系の生成・alias/メソッド除去/可視性変更・動的な定数/メソッド変更・reflection・外部ソースの読み込みは証明しない。トップレベルの `Struct` のような既存の factory も通常の instance 構築として扱わない。`defined?` の被演算子内からは利用の証拠を返さない。同じファイルの即時呼び出しが initializer の定義より前にあれば、その呼び出しは加算せず、singleton method の receiver は定義時の評価位置で判定する。上限は参照ファイル10,000件、Ruby 1ファイル2MiB、合計64MiBで、構文の深さ・ノード数・保持する事実の量にも上限を設ける。読取/解析失敗や上限超過があれば、蓄積した構築呼び出しの証拠をすべて破棄する。その場合は既存の分類を維持するため、暗黙に使われる initializer の dead 誤検出が残り得る。証拠がないことは未使用の証明ではない。対応構文内の静的な潜在利用を調べるもので、実行順全般は解析しない。同名候補の扱い・公開 API の抽出・`refs` の出現一覧は変えず、未使用の initializer は候補に残す。

### 実行時規約の自動除外

言語の構文や外部ライブラリから呼ばれる宣言も調べる。呼び出しの可能性が残る場合は `unverified_symbols` に出し、未使用の警告を保留する。クラス内のほかのメソッドは個別に判定する。これらの規則は API 差分と `refs` の出力には適用しない。

- Go ではレシーバーと引数・戻り値の型を調べ、`ServeHTTP`、`MarshalJSON`、`Error`、`Len`、`Less`、`Swap` を判定する。戻り値に名前を付けた `MarshalJSON() (data []byte, err error)` も `MarshalJSON() ([]byte, error)` と同じ扱いになる。
- Python では基底クラスを調べ、Thread の `run`、Handler の `emit`、JSONEncoder の `default`、HTTP ハンドラーの `do_*` を判定する。
- Ruby では演算子、`[]`、`[]=`、`method_missing`、`respond_to_missing?` を引数の数と合わせて判定する。`obj.level = 3` は `level=` の利用に数える。PHP ではマジックメソッドと JsonSerializable の `jsonSerialize` を扱う。
- C# では `Dispose`、`Deconstruct`、拡張メソッドだけを持つクラス、Java では `toString` と Runnable の `run`、C++ では範囲 for の `begin` と `end`、`override` のあるメソッド、Zig では最上位の `main` と型内の `format` を扱う。
- JavaScript・TypeScript では `toJSON` と `toString`、React の Component と Web Components のライフサイクルメソッドを扱う。
- Spring の `@GetMapping` や `@Scheduled`、C# の `[ApiController]`、`[HttpGet]`、`[Fact]` などの登録先を除外する。未知の注釈、Python のデコレータや Rust の属性（`#[wasm_bindgen]` など）による登録の可能性が残る場合は判定を保留する。`@SuppressWarnings` や `#[inline]` は判定を変えない。

フレームワークやテストランナーが名前規約・リフレクションで動的に呼び出すシンボルは、識別子レベルのファイル間参照では呼び出し元を追跡できず誤検出になる。そのため、以下の規約は自動的に dead-code から除外される:

- **PHPUnit**: `*Test` / `*TestCase` / `*IntegrationTest` / `*FeatureTest` クラスと `testXxx` / `setUp` / `tearDown` / `setUpBeforeClass` / `tearDownAfterClass` メソッド
- **Python unittest**: `unittest.TestCase`（および `unittest.IsolatedAsyncioTestCase`）を継承するクラスと、そのクラスと MRO のすべての基底（mixin を含む）の `test*` メソッドと、標準のランナーが暗黙に呼ぶ `setUp` / `tearDown` / `setUpClass` / `tearDownClass` / `asyncSetUp` / `asyncTearDown` / `runTest` / `doCleanups` / `doClassCleanups` と、`enterContext` / `enterClassContext` / `enterAsyncContext` が呼ぶ `addCleanup` / `addClassCleanup` / `addAsyncCleanup`。継承は同じファイルの基底と、import した別ファイルの基底をたどる（`import unittest as ut` や `from unittest import TestCase as Base` の別名も root とする）。基底の名前がプロジェクトのクラスに解決できないときは、書き方が `TestCase` / `unittest.TestCase` などなら TestCase とみなす（`from django.test import TestCase` など）
- **Python pytest**: `test_*.py` / `*_test.py` ファイルで、pytest が既定の設定で集めるか名前で呼ぶもの。トップレベルの `test*` 関数、`Test*` クラス・`__test__ = True` のクラス・`Test*` の名前に束縛したクラス（`TestAlias = Mixin`）と、それらの `test*` メソッド（`@staticmethod` / `@classmethod` を含む）と入れ子の `Test*` クラス（基底クラスのものを含む）、`pytest_generate_tests`、xunit 形式の `setup_module` / `teardown_module` / `setUpModule` / `tearDownModule` / `setup_function` / `teardown_function` / `setup_method` / `teardown_method` / `setup_class` / `teardown_class`。`conftest.py` 内のすべての関数も除外する。pytest は `__init__` か `__new__` が `object` のものと違うクラスを飛ばすが、飛ばすクラスとして扱う（メンバーを候補に残す）のは、`object` 以外の基底・metaclass・デコレータを持たず、本体に素の `def` で `__init__` か `__new__` を定義したクラスだけで、それ以外のクラスは集めるとみなす。pytest の設定（`pytest.ini` や `pyproject.toml` などの `python_files` / `python_classes` / `python_functions`）・実行引数・収集プラグイン・`__test__ = False`・nose 形式の `setup` / `teardown`・実行時の書き換えは解析しない
- **Python のテストクラスの別ファイルの基底と import**: unittest と pytest が集めるクラスの基底が別のファイルにあっても、その `test*` メソッドと準備・後始末を除外する。pytest がテストモジュールの名前空間（と集めたクラスの本体）から集める、import した `Test*` のクラス（`from helpers import TestShared`、`from helpers import Shared as TestShared`、`from helpers import *`（静的な `__all__` と `_` で始まる名前の除外に従う））と `__test__ = True` のクラスも除外する。相対 import はファイルの位置から、絶対 import は importer の basedir（`__init__.py` の無い最初の祖先ディレクトリ。pytest が既定で `sys.path` に入れる）・`dir`・`dir/src` から引く。名前の束縛は、クラス定義・import・代入（アンパックは右辺の要素に束縛し、`*` の展開を含まない同じ数のリストかタプルの表示なら位置で対応させる。辞書はキー）・連鎖した代入・`for`・代入式・条件式・`or` をたどり、静的な束縛も `import *` も無い名前は組み込み（か未定義）とみなす。プロジェクトの外の関数の呼び出し（`declarative_base()` など）は、プロジェクトの外のクラスか、引数のクラスを基底にしたクラスとみなす（`collections.namedtuple`・`typing.NamedTuple`・`enum.Enum` などの標準ライブラリのクラスの作り方は、引数を基底にしない）。ふつうのプロジェクトのクラスの呼び出しは、そのインスタンスとみなす。import の先を確かめられない（経路の末尾だけが一致するファイル、第三者のモジュールの基底）ために集めるかどうか分からないテストメソッドとクラスは、dead と断定せず `unverified_symbols` に回す（第三者の基底を持つクラスの定義は、テストを探すモジュール（`test*.py` と pytest のテストモジュール）にあるか、自身か基底に `test*` / `Test*` / `runTest` の名前の束縛を持つか、基底を `TestCase` などと書いた（そう書いたクラスを継承する）ときだけ）。静的に見えない基底（module の `__getattr__`・プロジェクトの関数やインスタンスの呼び出しの結果・独自の `__new__`・metaclass・`type` の継承・プロジェクトの外の基底を持つクラスの呼び出しの結果・プロジェクトの入れ物やインスタンスの要素と属性（`registry["x"]`・`registry.pop()`）・演算子の多重定義の結果・独自の `__class_getitem__` か metaclass かふつうと分かっていないプロジェクトの外の基底（`typing.Generic` などは除く）を持つクラスの subscript・クラスでない値（`__mro_entries__`）・`with` / `except` の `as` や `match` の capture で束縛した名前・読めないファイル）を継承するクラスがあれば、そのクラスは TestCase の派生でもありうるので、どのクラスの `test*` と準備・後始末も `unverified_symbols` に回す。テストモジュールで静的に見えない値を `Test*` の名前に束縛したときは、テストを持ちうるクラス（テストを探すモジュールにあるか、自身か基底に `test*` / `Test*` / `runTest` の名前の束縛を持つ）の定義も回す（デコレータ・metaclass・`__init_subclass__`・`__set_name__`・`__subclasses__()` で、名前を書かずにクラスを取り出せるため。中身を見られないテストモジュールと、中身を見られないモジュールの `import *` は、どのクラスの定義も）。構文エラーのあるファイルでは、エラー回復でクラスの本体の文を入れた `ERROR` のメソッドもクラスのメンバーとし、そのファイルのクラスとテストランナーが名前で集めうる関数とメソッドは `unverified_symbols` に回す。祖先は和集合でたどり、C3 の順序と上書き（`test_x = None`）・`globals()` などの実行時の名前空間の書き換え・文字列で引く属性（`getattr(module, "Name")`）・デコレータが別のクラスを返す形・識別子の NFKC 正規化は見ない
- **Python フレームワーク登録デコレータ**: Typer / Click / FastAPI / Flask / Django / Celery / pytest などの登録デコレータが付いた関数・メソッド・クラス。別名で import したデコレータ（`from celery import shared_task as st`）も元の名前で照合する。Pydantic が検証とシリアライズのときに呼ぶ、クラス本体のメソッド（`@model_validator` / `@field_validator` / `@field_serializer` / `@model_serializer` / `@computed_field` / `@root_validator`）も除外する。v1 の `@validator` は、`pydantic` から import したと確かめられたときだけ除外する
- **Python 動的プロトコルメソッド**: `urllib.request.BaseHandler` 系の `*_open` / `*_request` / `*_response` / `http_error_*` と、watchdog の `FileSystemEventHandler` 系 `on_*` callback。いずれも既知の基底クラスを直接継承するメソッドだけを除外する
- **Python io の契約**: `io.IOBase` / `io.RawIOBase` / `io.BufferedIOBase` / `io.TextIOBase` の契約を実装するメソッドとプロパティの getter。直接・間接の継承と、同じファイルや別ファイルの基底・import の別名・代入した別名をたどる。`readinto` は Raw / Buffered、`readall` は Raw、`read1` / `readinto1` は Buffered、`detach` は Buffered / Text、`encoding` / `errors` / `newlines` は Text の契約として扱い、位置・状態・読み書きなどの IOBase 共通の契約も除外する。io 派生が継承する mixin の実装も対象。通常クラスの同名メソッドと `unused_helper` などは候補に残す。基底や import の先を確かめられない場合は、契約になりうるメソッドを `unverified_symbols` に回す。絶対 import の `io` とプロジェクトの `io.py` が競合する場合も、frozen の標準モジュールが先に読まれうるため保留する。相対 import はプロジェクトの所有権を保つ。C3 の順序・実行時の書き換えは解析しない。API 差分と `refs` には残す
- **Angular**: `@Component` / `@Directive` 装飾クラスのライフサイクルフック（`ngOnInit` / `ngOnDestroy` / `ngOnChanges` / `ngDoCheck` / `ngAfterContentInit` / `ngAfterContentChecked` / `ngAfterViewInit` / `ngAfterViewChecked`）は Angular ランタイムが change detection サイクルで自動呼び出しするため除外。`@Pipe` 装飾クラスの `transform`（テンプレートの `| name` から呼ばれる）と、`@Injectable` / `@Pipe` 装飾クラスの `ngOnDestroy`（service / pipe の破棄時に呼ばれる）も除外する。service / pipe の他のフック（`ngOnInit` など）は Angular が呼ばないので除外しない
- **PHP のアノテーションと属性**: docblock に大文字で始まるアノテーション（`@Route` / `@Entity` など）か PHPUnit の `@test` / `@dataProvider` などを書いたメソッド・クラスと、同じ名前の PHP 8 の属性（`#[Route]` / `#[Test]` など）を付けたもの
- **構文から呼ばれるメソッド**: Kotlin の `operator fun` と Swift の `callAsFunction`。演算子や関数呼び出しの構文から呼ばれ、名前では参照されない。API 差分には残す
- **Swift の外部プロトコルの要件を満たすメソッド**は、型の準拠とメソッドのシグネチャが確認できたときに除く。たとえば `NSWindowDelegate` の `windowShouldClose(_:)` が該当する。別の関数に付いた `@discardableResult` や、無関係な関数を囲む `#if` は判定を変えない。要件に合っていてもマクロや条件付きの型宣言で準拠の確認ができない場合は、判定を保留する。補助メソッドや型自体は候補に残す。対象のプロトコルと要件の追加方法は[設定](configuration.ja.md#swift-のプロトコル要件)を参照。API 差分と `refs` の出力は変わらない
- **プログラムのエントリポイント**: 次を除外する。API 差分には残す
  - C / C++: グローバルスコープの `main`、Windows CRT の入口 `wmain`・`WinMain`・`wWinMain`・`DllMain`、`<tchar.h>` のマクロ `_tmain`・`_tWinMain`
  - Kotlin: トップレベルの `fun main`、`object` / `companion object` 直下の `@JvmStatic fun main`
  - Java: private でない `void main`（引数なしか `String[]` 1 個。Java 25 の instance main を含む）
  - C#: `static Main`（引数なしか `string[]` 1 個）
  - Java / C# / Kotlin では、エントリポイントを宣言する型（ネストした型の外側の型を含む）も除外する
- **Rust の外へ名前で出す関数と static**: `#[no_mangle]`・`#[export_name = "..."]`・`#[used]` を付けたもの（Rust 2024 の `#[unsafe(..)]` と、`#[cfg_attr(..)]` で付けるものも。`cfg_attr` の述語は評価しない）。リンカやほかの言語が名前で呼ぶので、rustc も dead_code の対象にしない。API 差分（ABI の変更）には残す

### 生成ファイルの扱い

生成ファイルとして検出したファイル（`refs` と同じ判定で、`.gitattributes` の `linguist-generated`、ファイル名、先頭の生成宣言コメントの順。[生成ファイルの除外と申告](usage.ja.md#生成ファイルの除外と申告)）は、既定で dead 判定の**候補**から外す。ただし生成ファイルの中の参照は常に数える。gRPC の生成ハンドラ（`*_grpc.pb.go`）が手書きのサーバー実装を呼ぶ構成のように、生成コードは実行時に手書きコードを呼ぶため、その参照を捨てると生きているシンボルを dead と報告してしまう。

候補から外したファイルは `generated_candidates_skipped` に `refs` の `skipped` と同じ形で出す（0 件なら出力しない）。`--include-generated`（または `skip_generated = false`）を指定すると生成ファイルのシンボルも候補にする。

```json
{ "...": "...", "generated_candidates_skipped": { "generated": 1, "paths": ["api/greeter_grpc.pb.go"] } }
```

### 参照を数えられなかったファイル

参照を数える対象のファイルを読めなかった場合（100MB の上限を超えた、権限が無いなど）や、構文解析に失敗した場合は、そのファイルに名前が現れる候補を dead と断定しない。該当する候補は `unverified_symbols` に出し、`dead_symbols` には参照が無いと確かめたものだけを残す。数えられなかったファイルは、`truncations` の `source_analysis_failed` で申告する（dead を保留したかどうかに関わらず出す）。

```json
{ "...": "...", "unverified_symbols": [{ "name": "load_fixture", "kind": "function", "file": "src/fixtures.rs", "line": 3 }], "truncations": [{ "path": "data/huge.rs", "reason": "source_analysis_failed", "message": "references in this file were not counted (the file exceeds the read limit (115343360 bytes > 104857600 bytes)); 1 candidate name(s) appear in it, so they are not reported as dead (1 candidate(s) in total were withheld from dead/test-only)" }] }
```

上限を超えたファイルは、構文木を作らずに中身を一定の大きさずつ読み、候補の名前が現れるかだけを調べる。開けないファイルや 1GiB を超えるファイルは、どの名前が現れるか分からないので、すべての候補を保留する。テストのファイルを数えられなかった場合は、`test_only_symbols` の判定は保留しない（本番のファイルからの参照が無いことは、テストのファイルを読めなくても変わらないため）。`review --hook` では `trunc` に出るだけで、これだけでは exit 1 にしない。

### 大きいファイルの構文解析

dead-code は、候補のシンボルを取り出すために候補のファイルをすべて構文解析し、参照を数えるために候補の名前が現れるファイルを生成物も含めてすべて構文解析する。構文木はソースの約 20〜30 倍のメモリを使い（生成された 24 MB の `parser.c` で約 650 MiB）、数値の並ぶ表のような密なソースでは 100 倍を超える。どちらの段でも、64 KiB 以上のファイルは、同時に解析する大きさの合計が予算（既定 32 MiB）に収まる範囲でだけ並行して解析する。予算を超える 1 本は、ほかにその大きさのファイルを解析していないときに単独で解析する。それより小さいファイルは従来どおり並列に解析し、予算を待つファイルがワーカーを止めることもない。件数と出力は予算に依らず同じになる。`impact` と `review` で、`impl Trait` や `async fn` の戻り値の変化を調べるために Rust の crate の旧新のファイルを解析するときも、同じ予算を使う。

予算は `ASTRO_SIGHT_PARSE_BUDGET_MIB` に MiB 単位の非負の整数で指定して変えられる。`0` はそれらのファイルを 1 本ずつ解析し、大きい値ほどメモリを使って多くを同時に解析する。それ以外の値は、dead-code を行うコマンド (`dead-code`・`review`) では既定に戻さず `INVALID_REQUEST` で失敗させる。`impact` では既定の予算を使う。予算が抑えるのは解析中のソースの大きさで、ピークメモリそのものではない（予算を超える 1 本、小さいファイルの分（ワーカー 1 本あたり 64 KiB まで）、Parser の作業領域がこれに加わり、ソース 1 バイトあたりの木の大きさは内容で変わる）。

### フレームワーク自動検出

`--framework` 未指定時でも、`<dir>` 直下またはモノレポ配下の `package.json` の `dependencies` / `devDependencies` に `next` キーがあれば、自動で `nextjs` プリセットを適用する。自動検出した規約 glob は各 Next.js workspace からの相対パスへ限定するため、非 Next.js の兄弟 workspace にある `app/**/page.tsx` は除外しない。`node_modules`・生成物・symlink は探索対象外で、`peerDependencies` / `optionalDependencies` 経由も誤って適用されやすいため対象外。明示指定（`--framework laravel` など）は常に自動検出より優先される。

```bash
# ルートまたは配下 workspace の package.json に `next` があれば自動適用される
astro-sight dead-code --dir .
astro-sight review --dir . --git
```

### bin-only Rust crate の API 差分除外

`review` の `api_changes`（`added` / `removed` / `modified`）は、bin-only Rust crate（`src/lib.rs` がなく `Cargo.toml` に `[lib]` セクションもない）の `pub fn` 変更を自動的に除外する。bin-only crate の `pub fn` は crate 外から到達できないため、追加・削除・シグネチャ変更いずれも外部公開 API の互換性問題にはならない。`src/lib.rs` を削除する変更が同じ diff に含まれていても、base リビジョン側で library crate だった場合は、旧公開 API の削除を正しく `removed` に残す。

削除した Rust の自由関数では、既存の帰属証明を先に使い、未解決の同名の出現について、変更前と変更後の両方で Cargo の依存が削除元 package に届かないと証明できたものを除く。残りで既存の削除判定をやり直す。この証拠は起動時の環境、字句上と実体側の祖先、`CARGO_HOME` の設定も調べ、`--extern`・コンパイラの差し替えなどがあれば使わない。staged では元の Cargo 設定の場所を確定できないため、この証拠を使わない。標準マクロ・derive・属性の検査は上記の impact と共通で、`println!` や `#[derive(Debug)]` だけでは証明を止めない。属性付き・ABI 付きの削除関数や、変更後も削除元 package を指し得る参照は対象外。同じ差分で書き換えた参照ファイルでは、同じファイル直下の自由関数への修飾なしの束縛を証明できた出現だけを除く。

## cochange - 共変更パターン検出

git blame と diff-tree から、指定ファイルと一緒に変更されやすいファイルを検出する。`review --git --base <rev>` の `missing_cochanges` でも同じ解析を使う。

SHA-1 と SHA-256 のリポジトリで、blame のメタデータ、履歴 fallback、merge 除外を同じように扱う。

```bash
# git diff から起点ファイルを自動取得
astro-sight cochange --dir . --git --base HEAD~5

# 起点ファイルを明示
astro-sight cochange --dir . --paths src/service.rs

# rename / copy を追跡
astro-sight cochange --dir . --git --base HEAD~10 --rename --copy
```

`--paths-file` は 100MB 上限付きで読み込まれ、空リストは `INVALID_REQUEST` を返す。`--min-confidence` は有限な `0.0..=1.0`、`--smoothing-alpha` / `--smoothing-beta` は有限な非負値のみ受け付ける。`--paths` / `--paths-file` で渡すソースファイルは `--dir` 配下の相対パスである必要があり、`..` を含むパス・絶対パス・Windows のドライブ修飾パスは `PATH_OUT_OF_BOUNDS` で拒否される。

**生成物は起点・候補の両方から除外する。** バッチ処理・コード生成・ビルドが同時に書き出すファイル群は履歴上ほぼ必ず同一コミットに乗るため、そのままでは「機械的な同時更新」が高い confidence の共変更として提示されてしまう。判定は `refs` と同じで（[生成ファイルの除外と申告](usage.ja.md#生成ファイルの除外と申告)）、`.gitattributes` の `linguist-generated` を最優先する（指定と `false` 以外の値なら除外し、解除と `false` ならファイル名やヘッダマーカーを見ずに残す）。指定がなければ、minified / bundle / IDE helper のファイル名、ファイル先頭の生成マーカー（`@generated` / `DO NOT EDIT` など）の順に見る。どれでも決まらなければ候補に残す。拡張子や更新頻度では判定しないので、コメントを書けない生成 JSON / CSV は `.gitattributes` で宣言する。

```gitattributes
data/*.json linguist-generated=true
fixtures/hand-maintained.yaml -linguist-generated
```

除外しても**残った起点の分母は変わらない**（生成物が同居していたコミットを分母から抜くと `1/2` が `1/1` に化けて選択バイアスになるため）。除外件数は `diagnostics` の `excluded_generated_sources` / `filtered_generated_candidates` に出る。属性を解決できないファイルは、ファイル名やマーカーでも除外せず（`GeneratedAttrLookupFailed` を申告）、判定できないことを理由に候補を消さない。グローバルの `--include-generated`（`config.toml` の `skip_generated = false` も同義）で、生成物も対象にできる。この指定は単体の `cochange` だけでなく `review` の `missing_cochanges` にも効く。

## シェルの解析エラー

この分類は変更前・変更後の双方が Bash 文法のときだけ適用する。別言語の API をシェルへ置き換えた場合は、同名の関数ヘッダが残っても旧 API の削除判定を維持する。拡張子なしファイルは変更前の shebang も確認する。

Bash / zsh の関数が抽出結果から消えても、`ERROR` 内に同名の宣言ヘッダが残る場合、`review` は削除と断定せず `api_changes.uncertain_removals` に分類する。名前・ファイル・0 始まりの行番号・旧シグネチャ・`reason: "parse_error_region"` を返す。hook では `api.rm_unverified` の `{n,f,l,r}` となる。この項目自体は情報提供であり、同じファイルの確定した削除は引き続き blocking になる。同名の複数定義や、文字列・heredoc か判別できない内容では、従来の保守的な削除判定を維持する。

解析エラーを含む変更後の Bash / zsh ファイルは、`truncations`（hook: `trunc`）にも `parse_error_region` として申告する。その範囲の宣言・参照・シグネチャ変更は未検証であり、exit 0 は互換性の保証ではない。推測したシンボルは追加せず、正常に解析できた領域の検証は続ける。

明示 diff で対応言語のソースファイルを削除し、その旧内容が指定 base に無い、食い違う、または完全に照合できない場合、`review` は `truncations`（hook: `trunc`）へ `diff_base_mismatch` を出す。hook は `api.diff_base_mismatch` で停止する。抽出できた削除シンボルは blocking の `api.rm` に残し、旧ソース自体が無ければ打ち切りの申告だけを返す。文書や Git サブモジュールの削除は対象外。`--git` は `diff.submodule` の設定にかかわらず gitlink の短い差分を使う。可能なら削除前のリビジョンを `--base` に指定する。

### TypeScript の末尾の既定値付き型引数

`trailing_default_type_params` は、interface または object 型の別名で、既存の型引数とメンバーを保ち、制約や variance modifier のない静的な既定値付き型引数だけを末尾に足した変更を限定して証明する。追加した名前が旧宣言の中の外側の名前を隠す場合や、自己再帰する宣言は証明しない。本体が不変な場合も扱う。メンバーも足す場合は、追加した既定値を当てると型が `unknown` または `any` になる省略可能なプロパティだけに限り、既存の構造的な入力値に新たな型の制約を課さない。

観測した利用は、従来の型引数の個数による、静的に解釈できる明示した戻り値型を持つ一意なトップレベル関数の必須引数の直接の型注釈だけに限る。本体では、その引数の既存プロパティを読むだけとする。consumer の観測した呼び出し・別名・転送 export は、ignore の外も含めて証明しない。構造的な実引数の private メンバーなどが、新しい名前と衝突する可能性があるため。既存の閉じたソースの在庫、ignore の外の監査、module 解決、宣言の依存先と consumer の再束縛の検査を共用する。公開型への任意プロパティの追加と同じく、どれかの JS のファイルの JSDoc に `import` があれば証明しない。`typeof import("./reader")` と `Parameters<M[keyof M]>[0]` は、consumer の名前も型の名前も書かずに引数の型を読める。`keyof`・`Required`・mapped type・augmentation・別名や再 export・implements/extends・値の持出し・未知の外部 import は blocking に残す。未解析、escape、曖昧な束縛、在庫の上限超過でも証明しない。通常の `refs` の出現一覧は保つ。

## 参照と外部入口の証拠

`dead_symbols` と `test_only_symbols` の各項目、および既存の `no_resolved_internal_callers: true` を持つ `api_changes.modified` に `reference_evidence` を添えます。hook でも `dead`・`test_only`・`api.mod` に同じ証拠を出します。JS/TS のホスト入口は、下記の登録情報を確認して別の集合へ分けます。

`classification` は `no_references_in_scope` (走査範囲で参照ゼロ)、`test_references_only` (観測した参照がテストのみ)、`no_resolved_direct_callers` (直接呼び出しを解決できなかった)、`unverified` (既存の保留候補、または証拠の入力が不完全) を区別します。いずれも実行時に利用されないことの証明ではありません。`attribution` が示す名前照合の観測と、所有元・呼び出し元の解決は別です。

`scope.root` は解析ルートからの相対パス `.`、`selection` は既存の参照走査方針です。候補の glob・テスト除外は dead-code の参照走査を狭めません。参照元の `file` はルート相対の `/` 区切り、`line` とバイト単位の `column` は 0 始まりです。テストの判定には既存のファイル名規約と `test_directory:<区分>` を使い、該当する規則をすべて `test_rules` に残します。

参照と走査ファイルの代表パスは各 32 件まで表示します。`total`・`shown`・`omitted` と `total_files`・`omitted_files` に省略件数を残し、参照自体は全件を数えます。入力を読めなかった・解析できなかった場合は `scope.complete: false` と `diagnostics` を確認してください。件数ゼロだけで全体に参照が無いとは扱えません。

Python の `external_entry.status: proven` は、解析対象ファイルと callable を `[project.scripts]` の `module:callable` が正確に指す登録を確認した場合です。同じ callable への複数の script 登録はすべて保持します。対象は pyproject のディレクトリを起点に解ける通常の `.py` / `__init__.py` 配置と ASCII のドット区切り名です。現在は module 直下の一意な関数を、module 文が関数定義とコメントだけの場合に証明します。入れ子、class、decorator、import、代入、削除、定義時に評価される default や複雑な型注釈は証明しません。任意の import 設定、src 配置の推測、外部 Protocol、gui-scripts も対象外です。メタデータは 1 MiB まで読み、欠落・不正・読取不可・上限超過・対応範囲外は `unproven_reasons` を付けて `unproven` に残します。未証明は「未登録」を意味しません。Python の登録事実があっても dead/test_only/no_callers の既存判定は変わりません。

### JS/TS のホスト入口

VS Code 拡張機能は、最も近い `package.json` の `engines.vscode` と `main` / `browser` を確認します。直接指された JS ファイル、または同じパッケージの `tsconfig.json` の明示した `rootDir` / `outDir` から一意に対応する TS ソースの、名前付き `activate` / `deactivate` を対象にします。JSX の出力拡張子も区別します。直接の関数宣言・関数式・arrow の export と一意な束縛を確認し、名前だけでは除外しません。

確認できた候補は `external_entry_symbols`、hook では `external_entry` に出し、`dead` の blocking に数えません。`reference_evidence.classification: external_entry` と登録元のファイル・0始まり行・項目・対象を保持します。同名の別パッケージや対象外のファイル、規約外の export は通常の判定を続けます。API の互換性や未解決の呼び出し元の判定は変更しません。

ソース対応を確認できない候補は `unverified_symbols`、hook では `unverified` に理由付きで残します。例えば、`main` が `out/extension.js` を指す一方で tsconfig が無い場合、同じ basename の TS ファイルを候補として保留し、`out` → `src` を証明したとは扱いません。`extends`・project references・`outFile` などの未対応の出力設定、複数のソース候補や値の束縛が曖昧な場合も保留します。

未知のホストは、解析ルートの `.astro-sight/entrypoints.json` で対象のファイル・export・理由を宣言できます。Claude Code hooks のようなコマンド設定から、TypeScript の export 名を推測することはありません。

```json
{"entries":[{"file":"src/hooks.ts","export":"afterEdit","reason":"Editor host calls this registered export"}]}
```

`file` は解析ルート相対、`export` は直接の名前付き関数 export です。宣言を根拠として扱い、同じファイル・名前の候補だけに適用します。理由の空欄、不明な項目、存在しないファイル/export、default export、曖昧な束縛、ワークスペース外・symlink・1 MiB超過・不正なメタデータは明示的に失敗します。ファイルや export を移動・削除したら宣言も更新してください。

`review --staged` の解析ルートは既存の index snapshot です。snapshot を使えなかった場合は `reference_evidence` を省きます。走査・降格の制約は、review の既存 `truncations` も確認してください。JS/TS の変更を含む `dead-code --staged` も index snapshot から読み、snapshot を作れない場合は明示的に失敗します。証拠の追加によって作業ツリーの参照を index の参照と同一視することはありません。
