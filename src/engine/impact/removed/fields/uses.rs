//! ファイルに書いた、メンバーの利用と、残っている宣言。

use std::collections::BTreeSet;

use tree_sitter::{Node, Point};

use super::super::Site;
use super::{c_family, zig};
use crate::engine::impact::member_types::{Owner, Path, Receiver, members_and_values, type_key};
use crate::engine::type_members::{self, Access, Kind, Member};
use crate::language::LangId;

/// 同じ名前を置いても、別のものになる組。PHP の `$max` と `MAX`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Namespace {
    Variable,
    Constant,
}

impl Namespace {
    pub(super) fn of(lang: LangId, member: &Member<'_>) -> Self {
        match (lang, member.kind) {
            (LangId::Php, Kind::Constant | Kind::Enumerator) => Self::Constant,
            _ => Self::Variable,
        }
    }
}

/// 受け手。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Holder {
    /// この型か、下位の型の値。
    Type(String),
    /// 変数として宣言していない名前。同じ名前の型があれば、その型。
    Named(String),
    /// 型の名前らしい綴り。値の名前かもしれないので、型の名前で指すメンバーだけを確かとする。
    Likely(String),
    /// 宣言を読むと型の決まる値。
    Path(Path),
    /// 型に属さない名前として使う (C の列挙子)。
    Global,
    Unknown,
}

impl Holder {
    /// 型 `ty` の値から、`steps` を末尾から順にたどった値。
    pub(super) fn followed(ty: Option<String>, steps: Vec<String>) -> Self {
        match ty {
            None => Self::Unknown,
            Some(ty) if steps.is_empty() => Self::Type(ty),
            Some(ty) => Self::Path(Path {
                ty,
                steps,
                is_bare: false,
            }),
        }
    }
}

/// 変数の型を決めるもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Written<'t> {
    Type(String),
    /// 型を書かずに入れた値。
    Value(Node<'t>),
}

/// 値としての利用 1 つ。
#[derive(Clone, Debug)]
pub(super) struct Found {
    pub(super) name: String,
    pub(super) site: Site,
    pub(super) holder: Holder,
    /// 引数を付けて呼んだか。
    pub(super) is_call: bool,
    pub(super) namespace: Namespace,
    /// 構文エラーのために、読み違えているかもしれないか。
    pub(super) is_doubtful: bool,
}

impl Found {
    pub(super) fn value(name: Node<'_>, source: &[u8], holder: Holder) -> Self {
        Self {
            name: name.utf8_text(source).unwrap_or_default().to_owned(),
            site: Site::of(name),
            holder,
            is_call: false,
            namespace: Namespace::Variable,
            is_doubtful: false,
        }
    }
}

/// 探す名前の、残っている宣言。
#[derive(Clone, Debug)]
pub(super) struct Held {
    /// 宣言した型。型に属さなければ空。
    pub(super) ty: String,
    pub(super) name: String,
    /// 宣言したファイルの中だけで使えるか。
    pub(super) is_hidden: bool,
    /// 関数か。値として使う所では、代わりにならないことがある。
    pub(super) is_function: bool,
}

impl Held {
    pub(super) fn value(ty: String, name: String) -> Self {
        Self {
            ty,
            name,
            is_hidden: false,
            is_function: false,
        }
    }
}

/// 名前の現れたファイル 1 つ。
#[derive(Default)]
pub(super) struct File {
    pub(super) path: String,
    pub(super) holders: Vec<Held>,
    pub(super) uses: Vec<Found>,
    /// 消したメンバーの持ち主か、その下位の型のうち、名前の現れるもの。
    pub(super) mentioned: BTreeSet<String>,
}

pub(super) fn read(
    lang: LangId,
    root: Node<'_>,
    source: &[u8],
    is_wanted: &dyn Fn(&str) -> bool,
) -> Option<File> {
    match lang {
        LangId::C | LangId::Cpp => return Some(c_family::read(lang, root, source, is_wanted)),
        LangId::Zig => return Some(zig::read(root, source, is_wanted)),
        _ => {}
    }
    let mut file = File::default();
    let declared = type_members::read(lang, root, source);
    for member in &declared.members {
        if is_wanted(&member.name) {
            let owner = member.owner.last().map_or("", String::as_str);
            file.holders.push(Held {
                is_hidden: member.access == Access::Hidden,
                ..Held::value(type_key(lang, owner), member.name.clone())
            });
        }
    }
    for (owner, name) in &declared.extensions {
        if is_wanted(name) {
            file.holders.push(Held::value(owner.clone(), name.clone()));
        }
    }
    let members = members_and_values(root, source, lang, is_wanted)?;
    let holder = |receiver: &Option<Receiver>| match receiver {
        Some(Receiver::Named(name)) => Holder::Named(name.clone()),
        Some(Receiver::Value(value)) => Holder::Type(value.ty.clone()),
        Some(Receiver::Likely(name)) => Holder::Likely(name.clone()),
        Some(Receiver::Path(path)) => Holder::Path(path.clone()),
        Some(Receiver::None) | None => Holder::Unknown,
    };
    for (at, one) in &members.accessed {
        file.uses.push(Found {
            name: one.name.clone(),
            site: Site::at(*at),
            holder: holder(&one.receiver),
            is_call: false,
            namespace: match one.is_constant {
                true => Namespace::Constant,
                false => Namespace::Variable,
            },
            is_doubtful: false,
        });
    }
    // Ruby の `rate.percent` は、値としての利用と呼び出しの両方に入る。
    let called = members.called.iter();
    for (at, one) in called.filter(|(at, _)| !members.accessed.contains_key(at)) {
        file.uses.push(Found {
            name: one.name.clone(),
            site: Site::at(*at),
            holder: holder(&one.receiver),
            is_call: true,
            namespace: Namespace::Variable,
            is_doubtful: false,
        });
    }
    let name_at = |at: Point| {
        let node = root.descendant_for_point_range(at, at)?;
        node.utf8_text(source).ok()
    };
    for (at, one) in &members.declared {
        if let (Owner::Type(ty), Some(name)) = (&one.owner, name_at(*at)) {
            file.holders.push(Held {
                is_function: true,
                ..Held::value(ty.clone(), name.to_owned())
            });
        }
    }
    file.uses.sort_by_key(|one| one.site.at);
    Some(file)
}
