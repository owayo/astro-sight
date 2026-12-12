//! 代入・削除の対象を取り出し、メソッドの呼び出し先を変え得る書き換えを見分ける。

use super::*;

/// `file` の中に、`owner` のインスタンスの `method` の呼び出し先を変え得る属性の書き換えがあるか。
///
/// メソッドと同じ名前の属性 (インスタンスの属性はクラスのメソッドより先に引かれる)・所有する
/// クラスの名前 (`alias.Loader = ...` はモジュールの属性のクラスを差し替える)・`__class__`
/// (インスタンスのクラスを替える)・生成と属性の取得のフック (`__new__`・`__getattribute__`・
/// `__init__`)・`names` (モジュールの別名が `import pkg.impl as m` なら、親のパッケージの属性
/// `impl`) への代入と削除を、別名を含むどの受け手を通したものでも数える。クラスの中で書いた
/// `x.__name` は `x._クラス名__name` に変換されるので、変換を受け得る名前は書き換え得るとする。
/// `keywords` (呼び出し側のファイル) なら、呼び出しのキーワードにしたフック (`patch.object` の代わりに
/// 書いた `__new__=...` など) も数える。`__dict__`・`vars()`・`setattr()` などの反射的な操作は
/// `reflective_names` が見る。
pub(super) fn rebinds_call_target(
    file: PyFile<'_>,
    method: &str,
    owner: &str,
    names: &[&str],
    keywords: bool,
    caches: &mut ApiClosureCaches,
) -> bool {
    if [method, owner]
        .iter()
        .chain(names)
        .any(|name| mangling_sensitive(name))
    {
        return true;
    }
    let stored = match caches.python_classes.stored_members.get(file.path) {
        Some(stored) => Rc::clone(stored),
        None => {
            let stored = Rc::new(stores(file.root, file.source));
            caches
                .python_classes
                .stored_members
                .insert(file.path.to_owned(), Rc::clone(&stored));
            stored
        }
    };
    [
        "__class__",
        "__new__",
        "__getattribute__",
        "__init__",
        method,
        owner,
    ]
    .iter()
    .chain(names)
    .any(|member| {
        stored.attributes.contains(*member) || keywords && stored.hook_keywords.contains(*member)
    })
}

/// 名前空間・インスタンス・クロージャ・フレーム・モジュールの探索・クラスの生成の中身を、名前を
/// 書かずに読み書きできる操作。静的な束縛の突き合わせでは追えない。キーワード引数の名前で属性を
/// 差し替える `patch.multiple` (別名や `**kwargs` でも渡せる) も含める。`setattr`・`delattr` と同じく
/// 文字列の名前で属性を書き換える `object.__setattr__`・`type.__setattr__`・`super().__delattr__` などは
/// `__setattr__`・`__delattr__` で数える。
const REFLECTIVE: [&str; 25] = [
    "__dict__",
    "__closure__",
    "cell_contents",
    "__globals__",
    "f_globals",
    "f_locals",
    "_getframe",
    "currentframe",
    "__builtins__",
    "__import__",
    "__path__",
    "__spec__",
    "__loader__",
    "globals",
    "locals",
    "vars",
    "setattr",
    "delattr",
    "__setattr__",
    "__delattr__",
    "exec",
    "eval",
    "builtins",
    "__build_class__",
    "multiple",
];

/// `file` の識別子 (属性の名前を含む) に、反射的な操作の名前 (`REFLECTIVE`) か、NFKC で同じ名前に
/// なり得る ASCII 以外の名前があるか。
pub(super) fn reflective_names(file: PyFile<'_>, caches: &mut ApiClosureCaches) -> bool {
    if let Some(found) = caches.python_classes.reflective_names.get(file.path) {
        return *found;
    }
    let mut found = false;
    let mut stack = vec![file.root];
    while let Some(node) = stack.pop() {
        if node.kind() == "identifier"
            && node_text(node, file.source)
                .is_none_or(|name| !name.is_ascii() || REFLECTIVE.contains(&name))
        {
            found = true;
            break;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    caches
        .python_classes
        .reflective_names
        .insert(file.path.to_owned(), found);
    found
}

/// 部分木の中の書き換えの名前。
#[derive(Default)]
pub(super) struct Stores {
    /// 代入・削除の対象になる属性の名前。添字の対象 (`x.y[0] = ...`) は属性そのものを書き換え
    /// ないので数えない。
    pub(super) attributes: HashSet<String>,
    /// 呼び出しのキーワードにした特殊な名前 (`__new__=...` など)。
    pub(super) hook_keywords: HashSet<String>,
}

/// `root` の部分木の書き換えの名前を集める。
pub(super) fn stores(root: Node<'_>, source: &[u8]) -> Stores {
    let mut found = Stores::default();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        for target in store_targets(node) {
            if target.kind() == "attribute"
                && let Some(member) = target
                    .child_by_field_name("attribute")
                    .and_then(|member| node_text(member, source))
            {
                found.attributes.insert(member.to_owned());
            }
        }
        if node.kind() == "call"
            && let Some(arguments) = node.child_by_field_name("arguments")
        {
            let mut cursor = arguments.walk();
            for keyword in arguments
                .named_children(&mut cursor)
                .filter(|argument| argument.kind() == "keyword_argument")
                .filter_map(|argument| argument.child_by_field_name("name"))
                .filter_map(|name| node_text(name, source))
                .filter(|keyword| keyword.starts_with("__") && keyword.ends_with("__"))
            {
                found.hook_keywords.insert(keyword.to_owned());
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    found
}

/// `node` が代入・拡張代入・`for` の対象・代入式・`del`・`as` で書き換える対象を、タプルやリストの
/// パターンから取り出した葉 (識別子・属性・添字など)。
pub(super) fn store_targets(node: Node<'_>) -> Vec<Node<'_>> {
    let mut targets: Vec<Node<'_>> = match node.kind() {
        "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
            node.child_by_field_name("left").into_iter().collect()
        }
        "named_expression" => node.child_by_field_name("name").into_iter().collect(),
        "delete_statement" => {
            let mut cursor = node.walk();
            node.named_children(&mut cursor).collect()
        }
        // `with ... as x.y` と `except ... as` の対象は最後の子。
        "as_pattern" => u32::try_from(node.named_child_count().saturating_sub(1))
            .ok()
            .and_then(|index| node.named_child(index))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    };
    let mut leaves = Vec::new();
    while let Some(target) = targets.pop() {
        match target.kind() {
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "list_splat_pattern"
            | "parenthesized_expression"
            | "expression_list"
            | "tuple"
            | "list"
            | "as_pattern_target" => {
                let mut cursor = target.walk();
                targets.extend(target.named_children(&mut cursor));
            }
            _ => leaves.push(target),
        }
    }
    leaves
}
