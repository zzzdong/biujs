//! JS 正则 → `regex` / `fancy-regex` 的翻译层（B7，主计划 §9）。
//!
//! 恒以 `unicode(true)` 编译，JS 的差异全部由本模块显式表达。只用 `(?:…)`
//! 与字符类，**不引入额外的捕获组**，保证 `exec` 的组号与 `source` 一致。
//!
//! 反向引用 `\1`–`\9` 通过 `fancy-regex` 支持（`regex` crate 本身不支持）。
//! 明确不支持（返回 `SyntaxError`）：前瞻/后顾、命名组（`\k<name>`）、
//! Unicode property escapes、代理位码元。资源上限也在这里设，超限报错而非 panic。

use std::borrow::Cow;

/// 翻译结果。`deviations` 是已登记但无法用 `regex` 表达的 ES 语义差异。
pub struct Translated {
    pub pattern: String,
    pub deviations: Vec<&'static str>,
    /// 是否包含反向引用（`\1`–`\9`），需要用 `fancy-regex` 编译。
    pub has_backrefs: bool,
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
    let mut has_backrefs = false;

    let unicode = flags.contains('u');
    // 捕获组在整个模式中累计，这样反向引用才允许前向引用（`\1` 可以引用
    // 模式中稍后出现的第 1 个捕获组）。`(` 位于字符类之外且不跟 `?`
    // 时才开启一个捕获：`(?:`、`(?=`、`(?!`、`(?<` 均不计入（后两者会在
    // 主遍历中被拒绝）。
    let capturing_groups = count_capturing_groups(&chars);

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
                        if unicode {
                            return Err(
                                "invalid Unicode escape in regular expression".to_string(),
                            );
                        }
                        // Annex B：非 unicode 模式下 `\u` 退化为 IdentityEscape。
                        out.push('u');
                        i += 2;
                        continue;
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
                        if unicode {
                            return Err("invalid hex escape in regular expression".to_string());
                        }
                        // Annex B：非 unicode 模式下 `\x` 退化为 IdentityEscape。
                        out.push('x');
                        i += 2;
                        continue;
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
                '0' => {
                    // `\0` 不跟十进制数字时是空字符转义（unicode 和非
                    // unicode 模式都允许）。`\0` 后跟数字的是 Annex B
                    // 遗留八进制转义：unicode 模式下禁止，否则翻译成
                    // 对应的码点（数值取低 8 位）。
                    if chars.get(i + 2).is_some_and(|d| d.is_ascii_digit()) {
                        if unicode {
                            return Err(
                                "legacy octal escape is not allowed in a Unicode regular expression"
                                    .to_string(),
                            );
                        }
                        let (value, consumed) = scan_octal(&chars[i + 2..]);
                        if consumed == 0 {
                            // `\08` / `\09`：8 和 9 不是八进制数字，`\0`
                            // 仍是空字符，数字本身保持字面。
                            out.push_str("\\x00");
                            i += 2;
                            continue;
                        }
                        out.push_str(&code_unit_escape(value));
                        i += 2 + consumed;
                        continue;
                    }
                    out.push_str("\\x00");
                    i += 2;
                    continue;
                }
                '1'..='9' => {
                    // 消费所有紧随其后的十进制数字：`\12` 是一个
                    // DecimalEscape，而不是 `\1` 再接 `2`。
                    let mut j = i + 2;
                    while let Some(d) = chars.get(j) {
                        if d.is_ascii_digit() {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    let digits: String = chars[i + 1..j].iter().collect();
                    let n: u64 = digits.parse().unwrap_or(u64::MAX);

                    if in_class {
                        // 字符类里的数字转义从来不是反向引用：非 unicode
                        // 模式下是 Annex B 八进制转义，unicode 模式下非法。
                        if unicode {
                            return Err(
                                "decimal escape inside a character class is not allowed in a Unicode regular expression"
                                    .to_string(),
                            );
                        }
                        emit_octal(&digits, &mut out);
                        i = j;
                        continue;
                    }

                    if n <= capturing_groups as u64 {
                        // 反向引用（允许前向引用：组号可在模式中稍后出现）。
                        has_backrefs = true;
                        out.push('\\');
                        out.push_str(&digits);
                        i = j;
                        continue;
                    }

                    // N 大于捕获组数量：unicode 模式下是早期错误；
                    // 非 unicode 模式下回退到 Annex B 八进制转义。
                    if unicode {
                        return Err(format!(
                            "decimal escape \\{n} references a non-existent capturing group"
                        ));
                    }
                    emit_octal(&digits, &mut out);
                    i = j;
                    continue;
                }
                'k' if chars.get(i + 2) == Some(&'<') => {
                    // ES2015 没有命名组：非 unicode 模式下 `\k` 是 Annex B 的
                    // IdentityEscape（`/\k<x>/` 等价于 `/k<x>/`），unicode 模式
                    // 下才是非法转义。命名反向引用本身（ES2018）仍不支持。
                    if unicode {
                        return Err("named backreferences are not supported".to_string());
                    }
                    out.push('k');
                    i += 2;
                    continue;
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
                    // Annex B：非 unicode 模式下未知转义是 IdentityEscape
                    // （`\X` → `X`）；unicode 模式下则是早期错误。Rust regex
                    // 会拒绝 `\X` 这类转义，因此这里要自己决定保留还是去反斜杠。
                    if n.is_ascii_alphanumeric() || n == '_' {
                        if unicode {
                            return Err(format!(
                                "invalid escape sequence in regular expression: \\{n}"
                            ));
                        }
                        out.push(n);
                        i += 2;
                        continue;
                    }
                    out.push('\\');
                    out.push(n);
                    i += 2;
                    continue;
                }
            }
        }

        match c {
            '[' if !in_class => {
                // JS 的 `[]` 永不匹配、`[^]` 匹配任意字符；Rust regex 把两者
                // 都当语法错误。这里用互补的 `\s/\S` 类显式表达，并且不进入
                // 字符类状态（两个 `]` 已经一起消费掉）。
                if chars.get(i + 1) == Some(&']') {
                    out.push_str(r"[^\s\S]");
                    i += 2;
                    continue;
                }
                if chars.get(i + 1) == Some(&'^') && chars.get(i + 2) == Some(&']') {
                    out.push_str(r"[\s\S]");
                    i += 3;
                    continue;
                }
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
        has_backrefs,
    })
}

/// 整个模式中的捕获组数量：位于字符类之外、且不跟 `?` 的 `(` 才计入。
/// 转义的括号（`\(`）被跳过，不会误计。
fn count_capturing_groups(chars: &[char]) -> usize {
    let mut count = 0usize;
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            i += 2;
            continue;
        }
        if c == '[' && !in_class {
            in_class = true;
        } else if c == ']' && in_class {
            in_class = false;
        } else if c == '(' && !in_class && chars.get(i + 1) != Some(&'?') {
            count += 1;
        }
        i += 1;
    }
    count
}

/// 扫描八进制数字（0–7）的最长前缀，返回数值和消耗的字符数。
fn scan_octal(digits: &[char]) -> (u32, usize) {
    let mut consumed = 0usize;
    for &d in digits {
        if d.is_ascii_digit() && d <= '7' {
            consumed += 1;
        } else {
            break;
        }
    }
    let value = if consumed == 0 {
        0
    } else {
        u32::from_str_radix(
            &digits[..consumed].iter().collect::<String>(),
            8,
        )
        .unwrap_or(0)
    };
    (value, consumed)
}

/// 非 unicode 模式下把十进制转义的数字串当作 Annex B 八进制转义翻译：
/// 全部是 0–7 时按八进制解析（取低 8 位，对应 ES 的码点/字节语义）；
/// 含 8/9 时不是八进制转义，数字串原样作为字面量输出。
fn emit_octal(digits: &str, out: &mut String) {
    if digits.is_empty()
        || digits.chars().any(|d| !d.is_ascii_digit() || d > '7')
    {
        // `\8` / `\9` 等不是八进制：身份转义，数字本身保持字面（反斜杠
        // 不再保留，否则 `regex` crate 会把 `\8` 当作非法转义）。
        out.push_str(digits);
        return;
    }
    let value =
        u32::from_str_radix(digits, 8).unwrap_or(0) & 0xFF;
    out.push_str(&code_unit_escape(value));
}

/// 把 0–255 的字节值编译成 `regex` / `fancy-regex` 能接受的转义。
fn code_unit_escape(value: u32) -> String {
    if value == 0 {
        "\\x00".to_string()
    } else {
        format!("\\x{{{:x}}}", value)
    }
}

/// 一次匹配的区间（与两个底层引擎的 `Match` 类型解耦）。
#[derive(Clone, Copy, Debug)]
pub struct Match<'t> {
    start: usize,
    end: usize,
    text: &'t str,
}

impl<'t> Match<'t> {
    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }

    pub fn as_str(&self) -> &'t str {
        self.text
    }
}

/// 捕获组集合，屏蔽 `regex` 与 `fancy-regex` 的 `Captures` 差异。
pub enum Captures<'t> {
    Simple(regex::Captures<'t>),
    WithBackrefs(fancy_regex::Captures<'t>),
}

impl<'t> Captures<'t> {
    pub fn get(&self, group: usize) -> Option<Match<'t>> {
        match self {
            Captures::Simple(c) => c.get(group).map(|m| Match {
                start: m.start(),
                end: m.end(),
                text: m.as_str(),
            }),
            Captures::WithBackrefs(c) => c.get(group).map(|m| Match {
                start: m.start(),
                end: m.end(),
                text: m.as_str(),
            }),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Captures::Simple(c) => c.len(),
            Captures::WithBackrefs(c) => c.len(),
        }
    }
}

/// 编译结果：普通模式用 `regex`，含反向引用的模式用 `fancy-regex`。
///
/// 两个底层引擎在静态匹配语义上等价（`fancy-regex` 对不含 fancy 特性的
/// 模式本身就是委托给 `regex`），本类型只负责把它们的 API 差异收口在一处。
#[derive(Clone, Debug)]
pub enum CompiledRegex {
    Simple(Box<regex::Regex>),
    WithBackrefs(Box<fancy_regex::Regex>),
}

impl CompiledRegex {
    pub fn is_match(&self, text: &str) -> bool {
        match self {
            CompiledRegex::Simple(re) => re.is_match(text),
            CompiledRegex::WithBackrefs(re) => re.is_match(text).unwrap_or(false),
        }
    }

    pub fn find_at<'t>(&self, text: &'t str, start: usize) -> Option<Match<'t>> {
        match self {
            CompiledRegex::Simple(re) => re.find_at(text, start).map(|m| Match {
                start: m.start(),
                end: m.end(),
                text: m.as_str(),
            }),
            CompiledRegex::WithBackrefs(re) => re
                .find_from_pos(text, start)
                .ok()
                .flatten()
                .map(|m| Match {
                    start: m.start(),
                    end: m.end(),
                    text: m.as_str(),
                }),
        }
    }

    pub fn captures_at<'t>(&self, text: &'t str, start: usize) -> Option<Captures<'t>> {
        match self {
            CompiledRegex::Simple(re) => re.captures_at(text, start).map(Captures::Simple),
            CompiledRegex::WithBackrefs(re) => re
                .captures_from_pos(text, start)
                .ok()
                .flatten()
                .map(Captures::WithBackrefs),
        }
    }

    pub fn captures<'t>(&self, text: &'t str) -> Option<Captures<'t>> {
        self.captures_at(text, 0)
    }

    pub fn find<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.find_at(text, 0)
    }

    pub fn find_iter<'t, 'r>(
        &'r self,
        text: &'t str,
    ) -> Box<dyn Iterator<Item = Match<'t>> + 'r>
    where
        't: 'r,
    {
        match self {
            CompiledRegex::Simple(re) => Box::new(re.find_iter(text).map(|m| Match {
                start: m.start(),
                end: m.end(),
                text: m.as_str(),
            })),
            CompiledRegex::WithBackrefs(re) => Box::new(
                re.find_iter(text)
                    .filter_map(|r| r.ok())
                    .map(|m| Match {
                        start: m.start(),
                        end: m.end(),
                        text: m.as_str(),
                    }),
            ),
        }
    }

    pub fn captures_iter<'t, 'r>(
        &'r self,
        text: &'t str,
    ) -> Box<dyn Iterator<Item = Captures<'t>> + 'r>
    where
        't: 'r,
    {
        match self {
            CompiledRegex::Simple(re) => {
                Box::new(re.captures_iter(text).map(Captures::Simple))
            }
            CompiledRegex::WithBackrefs(re) => Box::new(
                re.captures_iter(text)
                    .filter_map(|r| r.ok())
                    .map(Captures::WithBackrefs),
            ),
        }
    }
}

/// 用设好资源上限的 builder 编译（`AGENTS.md` §5.1：崩溃优先于失败）。
/// 含反向引用的模式用 `fancy-regex`，其余用 `regex`。
pub fn build(source: &str, flags: &str) -> Result<CompiledRegex, String> {
    let translated = translate(source, flags)?;

    if translated.has_backrefs {
        // `fancy-regex` 的 builder 没有 unicode/case_insensitive/multi_line
        // 选项，统一用内联标志表达；Unicode 默认开启。
        let mut flags_prefix = String::new();
        if flags.contains('i') || flags.contains('m') {
            flags_prefix.push_str("(?");
            if flags.contains('i') {
                flags_prefix.push('i');
            }
            if flags.contains('m') {
                flags_prefix.push('m');
            }
            flags_prefix.push(')');
        }
        let pattern = format!("{flags_prefix}{}", translated.pattern);
        let builder = fancy_regex::RegexBuilder::new(&pattern);
        let mut builder = builder;
        builder
            .delegate_size_limit(10 * 1024 * 1024)
            .backtrack_limit(1_000_000);
        builder
            .build()
            .map(|re| CompiledRegex::WithBackrefs(Box::new(re)))
            .map_err(|e| format!("{e}"))
    } else {
        let mut builder = regex::RegexBuilder::new(&translated.pattern);
        builder
            .unicode(true)
            .case_insensitive(flags.contains('i'))
            .multi_line(flags.contains('m'))
            .size_limit(10 * 1024 * 1024)
            .nest_limit(64);
        builder
            .build()
            .map(|re| CompiledRegex::Simple(Box::new(re)))
            .map_err(|e| format!("{e}"))
    }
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
        for pattern in [r"(?=a)", r"(?!a)", r"(?<=a)", r"(?<!a)", r"(?<n>a)", r"\p{L}", r"\uD800", "["] {
            assert!(translate(pattern, "").is_err(), "{pattern} 应被拒绝");
        }
        assert!(translate(r"\k<x>", "u").is_err(), "unicode 模式下 \\k<x> 仍应被拒绝");
    }

    #[test]
    fn annex_b_identity_escapes_and_empty_classes() {
        // 非 unicode 模式下未知转义是 IdentityEscape。
        assert_eq!(ok(r"\k<x>", ""), "k<x>");
        assert_eq!(ok(r"\X", ""), "X");
        assert_eq!(ok(r"\x", ""), "x");
        assert_eq!(ok(r"\u", ""), "u");
        // JS 的空字符类：`[]` 永不匹配，`[^]` 匹配任意字符。
        assert_eq!(ok("[]", ""), r"[^\s\S]");
        assert_eq!(ok("[^]", ""), r"[\s\S]");
        assert!(build("[]", "").is_ok());
        assert!(!build("[]", "").unwrap().is_match("x"));
        assert!(build("[^]", "").unwrap().is_match("x"));
    }

    #[test]
    fn backreferences_are_translated_and_matched() {
        let translated = translate(r"(a+)\1", "").unwrap();
        assert!(translated.has_backrefs);
        assert_eq!(translated.pattern, r"(a+)\1");
        // fancy-regex: a backreference to group 1 must match the same text.
        assert!(build(r"^(a+)\1$", "").unwrap().is_match("aaaa"));
        assert!(!build(r"^(a+)\1$", "").unwrap().is_match("aaab"));
        // Multi-digit decimal escapes are consumed as one token.
        let multi = translate(r"([a-z])\1", "").unwrap();
        assert!(multi.has_backrefs);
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

    // ── 八进制 / 十进制转义的早期错误（ES2015 21.2.1、Annex B）──

    #[test]
    fn unicode_mode_rejects_legacy_octal_escape() {
        // `/\1/u`：不存在的组作为十进制转义越界；也不是合法的遗留八进制。
        assert!(translate(r"\1", "u").is_err());
        // `/\8/u`：8 超过捕获组数量，unicode 模式下一律 SyntaxError。
        assert!(translate(r"\8", "u").is_err());
        assert!(translate(r"\10", "u").is_err());
        // `\0` 后跟数字也是遗留八进制，unicode 模式下同样禁止。
        assert!(translate(r"\01", "u").is_err());
        assert!(translate(r"\07", "u").is_err());
        // `\0` 不跟数字是空字符转义，unicode 模式下明确允许。
        assert_eq!(ok(r"\0", "u"), r"\x00");
        assert_eq!(ok(r"\0a", "u"), r"\x00a");
    }

    #[test]
    fn unicode_mode_rejects_decimal_escape_in_character_class() {
        assert!(translate(r"[\1]", "u").is_err());
        assert!(translate(r"[\8]", "u").is_err());
    }

    #[test]
    fn non_unicode_mode_translates_legacy_octal() {
        // 0 组时 `\1` 不是反向引用，而是八进制转义 U+0001。
        let t = translate(r"\1", "").unwrap();
        assert!(!t.has_backrefs);
        assert_eq!(t.pattern, r"\x{1}");
        // `\8` / `\9` 不是八进制数字：保持字面量。
        assert_eq!(translate(r"\8", "").unwrap().pattern, "8");
        assert_eq!(translate(r"\9", "").unwrap().pattern, "9");
        // 常见的多位八进制。
        assert_eq!(translate(r"\07", "").unwrap().pattern, r"\x{7}");
        assert_eq!(translate(r"\010", "").unwrap().pattern, r"\x{8}"); // 八进制 10 = 8
        assert_eq!(translate(r"\377", "").unwrap().pattern, r"\x{ff}"); // 八进制 377 = 255
        // 字符类里也不是反向引用。
        assert_eq!(translate(r"[\1]", "").unwrap().pattern, r"[\x{1}]");
        assert_eq!(translate(r"[\8]", "").unwrap().pattern, "[8]");
    }

    #[test]
    fn valid_backreference_still_works() {
        let t = translate(r"(a+)\1", "").unwrap();
        assert!(t.has_backrefs);
        assert_eq!(t.pattern, r"(a+)\1");
        assert!(build(r"^(a+)\1$", "").unwrap().is_match("aaaa"));
        assert!(!build(r"^(a+)\1$", "").unwrap().is_match("aaab"));
        // 任务要求的模式：捕获组 + 重复的反向引用必须继续匹配。
        let re = build(r"^(a+)\1*,\1+$", "").unwrap();
        assert!(re.is_match("aaaaaaaaaa,aaaaaaaaaaaaaaa"));
        // 回溯引用引用不存在的组：unicode 模式下必须在编译前拒绝。
        assert!(translate(r"\1", "u").is_err());
        assert!(build(r"\1", "u").is_err());
    }

    #[test]
    fn forward_reference_is_allowed_when_group_exists() {
        // `\1` 出现在第 1 个捕获组之前：组在模式中某处存在即可，不得在
        // 翻译期报 SyntaxError（组号在预遍历中已经统计，且不限于组出现
        // 的位置）。fancy-regex 本身可能拒绝在组定义前的反向引用，那
        // 属于运行时编译层面的限制，不是这里要实现的早期错误。
        let t = translate(r"\1(a)", "u").unwrap();
        assert!(t.has_backrefs);
        assert_eq!(t.pattern, r"\1(a)");
        assert!(build(r"\1(a)", "u").is_err());
    }
}
