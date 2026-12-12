//! tsconfig / jsconfig などの JSONC を、JSON として読める形に整える。

/// U+2028 (LINE SEPARATOR) と U+2029 (PARAGRAPH SEPARATOR) の UTF-8。TypeScript は行の終わりとして
/// 扱い、`//` のコメントもそこで終わる。
const LINE_SEPARATORS: [&[u8]; 2] = [&[0xE2, 0x80, 0xA8], &[0xE2, 0x80, 0xA9]];

fn starts_with_line_separator(bytes: &[u8]) -> bool {
    LINE_SEPARATORS
        .iter()
        .any(|separator| bytes.starts_with(separator))
}

/// コメントと末尾の comma だけを空白へ置き換え、文字列と escape は JSON の解釈に任せる。
/// 文字列の外の U+2028・U+2029 は、TypeScript と同じく行の終わりとして空白にする。
/// 閉じていないブロックコメントは None。
pub(crate) fn json_bytes(source: &str) -> Option<Vec<u8>> {
    let mut bytes = source.as_bytes().to_vec();
    let mut index = 0;
    let mut quoted = false;
    while index < bytes.len() {
        if quoted {
            if bytes[index] == b'\\' {
                index += 2;
                continue;
            }
            if bytes[index] == b'"' {
                quoted = false;
            }
            index += 1;
            continue;
        }
        if bytes[index] == b'"' {
            quoted = true;
            index += 1;
            continue;
        }
        if starts_with_line_separator(&bytes[index..]) {
            bytes[index..index + 3].fill(b' ');
            index += 3;
            continue;
        }
        if bytes[index..].starts_with(b"//") {
            while index < bytes.len()
                && !matches!(bytes[index], b'\n' | b'\r')
                && !starts_with_line_separator(&bytes[index..])
            {
                bytes[index] = b' ';
                index += 1;
            }
        } else if bytes[index..].starts_with(b"/*") {
            bytes[index] = b' ';
            bytes[index + 1] = b' ';
            index += 2;
            loop {
                if index + 1 >= bytes.len() {
                    return None;
                }
                if bytes[index..].starts_with(b"*/") {
                    bytes[index] = b' ';
                    bytes[index + 1] = b' ';
                    index += 2;
                    break;
                }
                bytes[index] = b' ';
                index += 1;
            }
        } else {
            index += 1;
        }
    }
    let mut quoted = false;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if quoted => {
                index += 2;
                continue;
            }
            b'"' => quoted = !quoted,
            b',' if !quoted => {
                let next = bytes[index + 1..]
                    .iter()
                    .copied()
                    .find(|byte| !byte.is_ascii_whitespace());
                if matches!(next, Some(b'}' | b']')) {
                    bytes[index] = b' ';
                }
            }
            _ => {}
        }
        index += 1;
    }
    Some(bytes)
}

/// JSON の object のどこかに、同じキーが 2 度以上あるか。解析できなければ None。
pub(super) fn has_duplicate_keys(bytes: &[u8]) -> Option<bool> {
    use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

    struct Duplicates(bool);

    impl<'de> Deserialize<'de> for Duplicates {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(DuplicatesVisitor)
        }
    }

    struct DuplicatesVisitor;

    impl<'de> Visitor<'de> for DuplicatesVisitor {
        type Value = Duplicates;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON value")
        }

        fn visit_bool<E>(self, _: bool) -> Result<Duplicates, E> {
            Ok(Duplicates(false))
        }

        fn visit_i64<E>(self, _: i64) -> Result<Duplicates, E> {
            Ok(Duplicates(false))
        }

        fn visit_u64<E>(self, _: u64) -> Result<Duplicates, E> {
            Ok(Duplicates(false))
        }

        fn visit_f64<E>(self, _: f64) -> Result<Duplicates, E> {
            Ok(Duplicates(false))
        }

        fn visit_str<E>(self, _: &str) -> Result<Duplicates, E> {
            Ok(Duplicates(false))
        }

        fn visit_unit<E>(self) -> Result<Duplicates, E> {
            Ok(Duplicates(false))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Duplicates, A::Error> {
            let mut duplicate = false;
            while let Some(Duplicates(inner)) = items.next_element()? {
                duplicate |= inner;
            }
            Ok(Duplicates(duplicate))
        }

        fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Duplicates, A::Error> {
            let mut keys = std::collections::HashSet::new();
            let mut duplicate = false;
            while let Some(key) = entries.next_key::<String>()? {
                duplicate |= !keys.insert(key);
                let Duplicates(inner) = entries.next_value()?;
                duplicate |= inner;
            }
            Ok(Duplicates(duplicate))
        }
    }

    serde_json::from_slice::<Duplicates>(bytes)
        .ok()
        .map(|Duplicates(duplicate)| duplicate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonc_comments_and_trailing_commas_become_whitespace() {
        let source = "{ // line\n \"a\": \"x // y\", /* block */ \"b\": [1, 2,], }";
        let value: serde_json::Value =
            serde_json::from_slice(&json_bytes(source).unwrap()).unwrap();
        assert_eq!(value["a"], "x // y");
        assert_eq!(value["b"], serde_json::json!([1, 2]));
        assert!(json_bytes("{ /* unterminated").is_none());
    }

    #[test]
    fn jsonc_line_separators_end_line_comments_like_typescript() {
        for separator in ['\u{2028}', '\u{2029}'] {
            let source = format!(
                "{{ // note{separator}\"files\": [\"a.ts\"], \"text\": \"x{separator}y\" }}"
            );
            let value: serde_json::Value =
                serde_json::from_slice(&json_bytes(&source).unwrap()).unwrap();
            assert_eq!(value["files"], serde_json::json!(["a.ts"]), "{source:?}");
            assert_eq!(value["text"], format!("x{separator}y"), "{source:?}");
        }
    }
}
