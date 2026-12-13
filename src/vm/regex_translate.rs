//! JS 正则 → `regex` crate 的翻译层（B7，主计划 §9）。
//!
//! 恒以 `unicode(true)` 编译，JS 的差异全部由本模块显式表达。只用 `(?:…)`
//! 与字符类，**不引入捕获组**，保证 `exec` 的组号与 `source` 一致。
//!
//! 明确不支持（返回 `SyntaxError`）：反向引用、前瞻/后顾、命名组、
//! Unicode property escapes、代理位码元。资源上限也在这里设，超限报错而非 panic。

/// 翻译结果。`deviations` 是已登记但无法用 `regex` 表达的 ES 语义差异。
pub struct Translated {
    pub pattern: String,
    pub deviations: Vec<&'static str>,
}

/// ES2015 白空格（比 Rust `\s` 多 U+FEFF、U+1680 等）。
const JS_SPACE_CLASS: &str =
    r"\t\n\x0B\f\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

/// 翻译一条 JS 正则。失败信息直接作为 `RuntimeError::SyntaxError` 抛出。
pub fn translate(source: &str, flags: &str) -> Result<Translated, String> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len() + 16);
    let mut deviations = Vec::new();
    let mut i = 0;
    let mut in_class = false;

    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            if i + 1 >= chars.len() {
                return Err("trailing backslash in regular expression".to_string());
            }
            let n = chars[i + 1];
            match n {
                'u' => {
                    let hex: String = chars.get(i + 2..i + 6).unwrap_or(&[]).iter().collect();
                    if hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("invalid Unicode escape in regular expression".to_string());
                    }
                    let value = u32::from_str_radix(&hex, 16).map_err(|_| {
                        "invalid Unicode escape in regular expression".to_string()
                    })?;
                    if (0xD800..=0xDFFF).contains(&value) {
                        return Err("surrogate code unit in regular expression is not supported"
                            .to_string());
                    }
                    out.push_str(&format!("\\u{{{value:x}}}"));
                    i += 6;
                    continue;
                }
                'x' => {
                    let hex: String = chars.get(i + 2..i + 4).unwrap_or(&[]).iter().collect();
                    if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("invalid hex escape in regular expression".to_string());
                    }
                    let value = u32::from_str_radix(&hex, 16).map_err(|_| {
                        "invalid hex escape in regular expression".to_string()
                    })?;
                    out.push_str(&format!("\\x{{{value:x}}}"));
                    i += 4;
                    continue;
                }
                'c' => {
                    let letter = *chars.get(i + 2).ok_or_else(|| {
                        "invalid control escape in regular expression".to_string()
                    })?;
                    if !letter.is_ascii_alphabetic() {
                        return Err("invalid control escape in regular expression".to_string());
                    }
                    let value = (letter.to_ascii_uppercase() as u32 - b'A' as u32 + 1) % 32;
                    out.push_str(&format!("\\x{{{value:x}}}"));
                    i += 3;
                    continue;
                }
                '0' if !chars.get(i + 2).is_some_and(|c| c.is_ascii_digit()) => {
                    out.push_str("\\x00");
                    i += 2;
                    continue;
                }
                '1'..='9' => {
                    return Err("backreferences are not supported".to_string());
                }
                'k' if chars.get(i + 2) == Some(&'<') => {
                    return Err("named backreferences are not supported".to_string());
                }
                'p' | 'P' if chars.get(i + 2) == Some(&'{') => {
                    return Err("Unicode property escapes are not supported".to_string());
                }
                'd' | 'D' | 'w' | 'W' | 's' | 'S' => {
                    let (positive, body) = match n {
                        'd' | 'D' => (n == 'd', "0-9"),
                        'w' | 'W' => (n == 'w', "0-9A-Za-z_"),
                        's' | 'S' => (n == 's', JS_SPACE_CLASS),
                        _ => unreachable!(),
                    };
                    if in_class && positive {
                        // 类内只能写成员，不能写取反类；正数展开为成员。
                        out.push_str(body);
                    } else if in_class {
                        // 罕见：类内的 \D/\W/\S 无法精确表达为成员列表。
                        deviations.push("negated shorthand inside a character class uses the regex crate's Unicode definition");
                        out.push('\\');
                        out.push(n);
                    } else {
                        out.push('[');
                        if !positive {
                            out.push('^');
                        }
                        out.push_str(body);
                        out.push(']');
                    }
                    i += 2;
                    continue;
                }
                'b' | 'B' if !in_class => {
                    deviations.push(r"\b/\B use the regex crate's Unicode word boundary, not ES's ASCII \w boundary");
                    out.push('\\');
                    out.push(n);
                    i += 2;
                    continue;
                }
                _ => {
                    out.push('\\');
                    out.push(n);
                    i += 2;
                    continue;
                }
            }
        }

        match c {
            '[' if !in_class => {
                in_class = true;
                out.push(c);
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            '.' if !in_class => {
                if flags.contains('s') {
                    out.push_str("[\\s\\S]");
                } else {
                    out.push_str("[^\\n\\r\\u{2028}\\u{2029}]");
                }
            }
            '^' | '$' if !in_class && !flags.contains('m') => {
                out.push_str(if c == '^' { r"\A" } else { r"\z" });
            }
            '^' | '$' if !in_class => {
                deviations.push("multiline ^/$ recognise only \\n; ES also uses \\r, U+2028 and U+2029");
                out.push(c);
            }
            '(' if !in_class && chars.get(i + 1) == Some(&'?') => {
                match chars.get(i + 2) {
                    Some('=') | Some('!') => return Err("lookahead is not supported".to_string()),
                    Some('<') => {
                        match chars.get(i + 3) {
                            Some('=') | Some('!') => {
                                return Err("lookbehind is not supported".to_string());
                            }
                            _ => {
                                return Err("named groups are not supported".to_string());
                            }
                        }
                    }
                    _ => out.push('('),
                }
            }
            _ => out.push(c),
        }
        i += 1;
    }

    if in_class {
        return Err("unterminated character class".to_string());
    }
    Ok(Translated {
        pattern: out,
        deviations,
    })
}

/// 用设好资源上限的 builder 编译（`AGENTS.md` §5.1：崩溃优先于失败）。
pub fn build(source: &str, flags: &str) -> Result<regex::Regex, String> {
    let translated = translate(source, flags)?;
    let mut builder = regex::RegexBuilder::new(&translated.pattern);
    builder
        .unicode(true)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .size_limit(10 * 1024 * 1024)
        .nest_limit(64);
    builder.build().map_err(|e| format!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(pattern: &str, flags: &str) -> String {
        translate(pattern, flags).unwrap().pattern
    }

    #[test]
    fn dot_excludes_line_terminators() {
        assert_eq!(ok(".", ""), r"[^\n\r\u{2028}\u{2029}]");
        assert_eq!(ok(".", "s"), r"[\s\S]");
    }

    #[test]
    fn shorthands_use_ascii_classes() {
        assert_eq!(ok(r"\d", ""), "[0-9]");
        assert_eq!(ok(r"\D", ""), "[^0-9]");
        assert_eq!(ok(r"\w", ""), "[0-9A-Za-z_]");
        assert_eq!(ok(r"\W", ""), "[^0-9A-Za-z_]");
    }

    #[test]
    fn space_class_includes_feff() {
        let pattern = ok(r"\s", "");
        assert!(pattern.contains(r"\u{FEFF}"));
        assert_eq!(ok(r"\S", ""), format!("[^{}]", &JS_SPACE_CLASS));
    }

    #[test]
    fn anchors_are_absolute_without_multiline() {
        assert_eq!(ok("^a$", ""), r"\Aa\z");
        assert_eq!(ok("^a$", "m"), "^a$");
    }

    #[test]
    fn escapes_are_normalised() {
        assert_eq!(ok(r"\u0061", ""), r"\u{61}");
        assert_eq!(ok(r"\x41", ""), r"\x{41}");
        assert_eq!(ok(r"\cA", ""), r"\x{1}");
        assert_eq!(ok(r"\0", ""), r"\x00");
    }

    #[test]
    fn unsupported_syntax_is_rejected() {
        for pattern in [r"\1", r"\k<x>", r"(?=a)", r"(?!a)", r"(?<=a)", r"(?<!a)", r"(?<n>a)", r"\p{L}", r"\uD800", "["] {
            assert!(translate(pattern, "").is_err(), "{pattern} 应被拒绝");
        }
    }

    #[test]
    fn no_capturing_groups_are_introduced() {
        assert!(!ok("(?:a)", "").contains('(') || ok("(?:a)", "").contains("(?:"));
        assert!(!ok(".", "").contains('('));
    }

    #[test]
    fn built_regex_matches_es_semantics() {
        let re = build(r"\d", "").unwrap();
        assert!(re.is_match("5"));
        assert!(!re.is_match("٥"));
        let re = build(r"\s", "").unwrap();
        assert!(re.is_match("\u{FEFF}"));
        let re = build(".", "").unwrap();
        assert!(re.is_match("a"));
        assert!(!re.is_match("\n"));
        let re = build("[^a]", "").unwrap();
        assert!(re.is_match("b"));
        let re = build(r"\D", "").unwrap();
        assert!(re.is_match("x"));
    }

    #[test]
    fn invalid_pattern_is_a_syntax_error() {
        assert!(build("[", "").is_err());
    }
}
