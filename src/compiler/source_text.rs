//! oxc 字符串常量的解码（B6 §8.4）。
//!
//! oxc 0.132 把 cooked 值里的孤立代理位编码成 U+FFFD + 4 位十六进制
//! （见 `oxc_ast/src/ast/literal.rs`）：`"\uD800"` 在 AST 里是
//! `"\u{FFFD}d800"`，字面 U+FFFD 则是 `"\u{FFFD}fffd"`。直接把
//! `lit.value.as_str()` 当最终内容会把十六进制数字写进字符串（长度变 5）。
//! 本模块是唯一的解码入口，所有字面量、模板 cooked/raw、属性键与 directive
//! 都必须经过它。

use crate::vm::wtf8::Wtf8Buf;

/// 把 oxc 的 cooked 字符串还原为 JS 码元序列。
pub(crate) fn decode_oxc_string(atom: &str, lone_surrogates: bool) -> Wtf8Buf {
    if !lone_surrogates {
        return Wtf8Buf::from_str(atom);
    }
    let marker = '\u{FFFD}';
    let mut out = Wtf8Buf::empty();
    let mut rest = atom;
    while !rest.is_empty() {
        if let Some(after_marker) = rest.strip_prefix(marker) {
            let hex: String = after_marker.chars().take(4).collect();
            if hex.len() == 4 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                if let Ok(unit) = u16::from_str_radix(&hex, 16) {
                    out.push_unit(unit);
                    rest = &after_marker[4..];
                    continue;
                }
            }
        }
        let ch = rest.chars().next().expect("rest is non-empty");
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            out.push_unit(*unit);
        }
        rest = &rest[ch.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_strings_are_unchanged() {
        assert_eq!(
            decode_oxc_string("hello", false).as_str(),
            Some("hello")
        );
        assert_eq!(
            decode_oxc_string("hello", true).as_str(),
            Some("hello")
        );
    }

    #[test]
    fn lone_surrogate_is_decoded_to_one_code_unit() {
        for (escaped, unit) in [
            ("\u{FFFD}d800", 0xD800u16),
            ("\u{FFFD}dbff", 0xDBFF),
            ("\u{FFFD}dc00", 0xDC00),
            ("\u{FFFD}dfff", 0xDFFF),
        ] {
            let w = decode_oxc_string(escaped, true);
            assert_eq!(w.len_units(), 1);
            assert_eq!(w.unit_at(0), Some(unit));
        }
    }

    #[test]
    fn literal_replacement_char_is_preserved() {
        let w = decode_oxc_string("\u{FFFD}fffd", true);
        assert_eq!(w.as_str(), Some("\u{FFFD}"));
    }

    #[test]
    fn flag_false_keeps_the_oxc_encoding() {
        let w = decode_oxc_string("\u{FFFD}d800", false);
        assert_eq!(w.as_str(), Some("\u{FFFD}d800"));
    }

    #[test]
    fn mixed_content_round_trips() {
        let w = decode_oxc_string("a\u{FFFD}d83d\u{FFFD}de00b", true);
        assert_eq!(w.as_str(), Some("a\u{1F600}b"));
        assert_eq!(w.len_units(), 4);
    }
}
