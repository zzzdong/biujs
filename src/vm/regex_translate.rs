//! JS 正则 → `regex` / `fancy-regex` 的翻译层（B7，主计划 §9）。
//!
//! 分层设计：
//! 1. `translate` 先按 ES2015 语法对整个模式做单遍校验与翻译：
//!    - 非法转义（`\q` 等受限 IdentityEscape、unicode 模式下的 `\t` 误把当
//!      IdentityEscape 等）、非法量词（孤立 `*+?`、`a**`、`a{2,1}`、`{2147483648}`
//!      等）、反向/非法字符类范围、`[z-a]`、`[\d-a]`、`\p{...}` 等在编译前被拒绝。
//!    - 非 unicode 模式保留 Annex B 的八进制/IdentityEscape 宽松规则。
//! 2. 翻译出 `regex` 兼容的模式字符串，**不引入额外捕获组**，组号与 `source` 一致。
//! 3. 含 lookahead `(?=)/(?!)` 或反向引用 `\1` 的模式走 `fancy-regex`；
//!    lookbehind（ES2018）明确拒绝。
//!
//! 恒以 unicode 语义编译底层，JS 的差异全部由本模块显式表达。只用 `(?:…)`
//! 与字符类，**不引入额外的捕获组**，保证 `exec` 的组号与 `source` 一致。

/// 十进制量词的上限（ES 实现限制，2^31-1）。
const QUANTIFIER_LIMIT: u64 = 2_147_483_647;

/// ES2015 白空格（比 Rust `\s` 多 U+FEFF、U+1680 等）。
const JS_SPACE_CLASS: &str =
    r"\t\n\x0B\f\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

/// 翻译结果。`deviations` 是已登记但无法用 `regex` 表达的 ES 语义差异。
pub struct Translated {
    pub pattern: String,
    pub deviations: Vec<&'static str>,
    /// 是否包含反向引用（`\1`–`\9`），需要用 `fancy-regex` 编译。
    pub has_backrefs: bool,
    /// 是否包含前瞻 `(?=...)` / `(?!...)`，需要用 `fancy-regex` 编译。
    pub has_lookahead: bool,
}

/// 翻译上下文，单遍扫描时携带状态。
struct Ctx {
    unicode: bool,
    multiline: bool,
    dot_all: bool,
    out: String,
    deviations: Vec<&'static str>,
    has_backrefs: bool,
    has_lookahead: bool,
    /// 整个模式中的捕获组总量（用于 `\1`–`\9` 的越界判定，允许前向引用）。
    capturing_groups: usize,
}

/// 翻译一条 JS 正则。失败信息直接作为 `RuntimeError::SyntaxError` 抛出。
pub fn translate(source: &str, flags: &str) -> Result<Translated, String> {
    let chars: Vec<char> = source.chars().collect();
    let unicode = flags.contains('u');
    let mut ctx = Ctx {
        unicode,
        multiline: flags.contains('m'),
        dot_all: flags.contains('s'),
        out: String::with_capacity(source.len() + 16),
        deviations: Vec::new(),
        has_backrefs: false,
        has_lookahead: false,
        capturing_groups: count_capturing_groups(&chars),
    };

    let end = translate_seq(&mut ctx, &chars, 0, None)?;
    debug_assert_eq!(end, chars.len());
    Ok(Translated {
        pattern: ctx.out,
        deviations: ctx.deviations,
        has_backrefs: ctx.has_backrefs,
        has_lookahead: ctx.has_lookahead,
    })
}

/// 单遍翻译/校验一段序列。
///
/// `stopper` 决定在哪个字符处停止并消耗它：
/// - `None`：顶层，处理到字符串末尾。
/// - `Some(']')`：字符类内部，在 `]` 处停止。
/// - `Some(')')`：分组/前瞻内部，在 `)` 处停止。
fn translate_seq(
    ctx: &mut Ctx,
    chars: &[char],
    mut i: usize,
    stopper: Option<char>,
) -> Result<usize, String> {
    // quantifiable：前一个解析出的“原子”是否可被量词修饰。断言（^$ \b\B
    // 前瞻）、`|`、`(` 之后均为 false。
    let mut quantifiable = false;
    while i < chars.len() {
        let c = chars[i];
        if let Some(s) = stopper {
            if c == s {
                return Ok(i + 1);
            }
        }

        if c == '\\' {
            let n = *chars
                .get(i + 1)
                .ok_or_else(|| "trailing backslash in regular expression".to_string())?;
            let (nxt, q) = handle_escape(ctx, chars, i, n, false)?;
            i = nxt;
            quantifiable = q;
            continue;
        }

        match c {
            '[' => {
                i = translate_class(ctx, chars, i)?;
                quantifiable = true;
            }
            '(' => match chars.get(i + 1) {
                Some('?') => match chars.get(i + 2) {
                    Some('=') => {
                        ctx.has_lookahead = true;
                        ctx.out.push_str("(?=");
                        i = translate_seq(ctx, chars, i + 3, Some(')'))?;
                        ctx.out.push(')');
                        // Annex B allows a quantified lookahead; Unicode
                        // mode explicitly disallows QuantifiableAssertion.
                        quantifiable = !ctx.unicode;
                    }
                    Some('!') => {
                        ctx.has_lookahead = true;
                        ctx.out.push_str("(?!");
                        i = translate_seq(ctx, chars, i + 3, Some(')'))?;
                        ctx.out.push(')');
                        quantifiable = !ctx.unicode;
                    }
                    Some('<') => {
                        // (?<= / (?<! / (?< 均不属于 ES2015，明确拒绝。
                        return Err("lookbehind is not supported (ES2018)".to_string());
                    }
                    Some(':') => {
                        ctx.out.push_str("(?:");
                        i = translate_seq(ctx, chars, i + 3, Some(')'))?;
                        ctx.out.push(')');
                        quantifiable = true;
                    }
                    _ => return Err("unsupported group syntax".to_string()),
                },
                _ => {
                    ctx.out.push('(');
                    i = translate_seq(ctx, chars, i + 1, Some(')'))?;
                    ctx.out.push(')');
                    quantifiable = true;
                }
            },
            '|' => {
                ctx.out.push('|');
                quantifiable = false;
                i += 1;
            }
            '^' | '$' => {
                if ctx.multiline {
                    ctx.out.push(c);
                } else {
                    ctx.out.push_str(if c == '^' { "\\A" } else { "\\z" });
                }
                quantifiable = false;
                i += 1;
            }
            '.' => {
                if ctx.dot_all {
                    ctx.out.push_str("[\\s\\S]");
                } else {
                    ctx.out.push_str("[^\\n\\r\\u{2028}\\u{2029}]");
                }
                quantifiable = true;
                i += 1;
            }
            '*' | '+' | '?' => {
                if !quantifiable {
                    return Err(format!(
                        "invalid quantifier: `{c}` is not preceded by an atom"
                    ));
                }
                ctx.out.push(c);
                i += 1;
                if chars.get(i) == Some(&'?') {
                    // 懒惰量词 *? +? ??
                    ctx.out.push('?');
                    i += 1;
                }
                quantifiable = false;
            }
            '{' => {
                if quantifiable {
                    match try_brace_quantifier(ctx, chars, i)? {
                        Some(nxt) => {
                            i = nxt;
                            quantifiable = false;
                        }
                        None => {
                            if ctx.unicode {
                                return Err(
                                    "invalid extended pattern character `{` in Unicode mode"
                                        .to_string(),
                                );
                            }
                            // `{` 后面不是数字，当作字面量 `{`。
                            ctx.out.push('{');
                            quantifiable = true;
                            i += 1;
                        }
                    }
                } else {
                    let before = ctx.out.len();
                    if try_brace_quantifier(ctx, chars, i)?.is_some() {
                        ctx.out.truncate(before);
                        return Err(
                            "invalid quantifier: braced quantifier has no preceding atom"
                                .to_string(),
                        );
                    }
                    if ctx.unicode {
                        return Err(
                            "invalid extended pattern character `{` in Unicode mode".to_string(),
                        );
                    }
                    ctx.out.push('{');
                    quantifiable = true;
                    i += 1;
                }
            }
            '}' if ctx.unicode => {
                return Err(
                    "invalid extended pattern character `}` in Unicode mode".to_string(),
                );
            }
            ']' if ctx.unicode => {
                return Err(
                    "invalid extended pattern character `]` in Unicode mode".to_string(),
                );
            }
            _ => {
                ctx.out.push(c);
                quantifiable = true;
                i += 1;
            }
        }
    }

    match stopper {
        Some(']') => Err("unterminated character class".to_string()),
        Some(')') => Err("unterminated group".to_string()),
        // None（顶层走到末尾）或其它不应出现的 stopper：已到序列结束。
        _ => Ok(i),
    }
}

/// 解析 `{m}` / `{m,}` / `{m,n}` 量词（可跟随 `?` 懒惰）。
///
/// 成功则向 `ctx.out` 写入量词文本并返回新索引；`{` 后不构成量词时返回
/// `Ok(None)`（交由调用器作为字面量 `{` 处理，ES2015 把非量词 `{` 当字面量）；
/// 真正构成量词但数值非法（越界或下界大于上界）才返回 `Err`。
fn try_brace_quantifier(
    ctx: &mut Ctx,
    chars: &[char],
    i: usize,
) -> Result<Option<usize>, String> {
    // chars[i] == '{'
    let mut k = i + 1;
    while k < chars.len() && chars[k].is_ascii_digit() {
        k += 1;
    }
    if k == i + 1 {
        return Ok(None); // `{` 后不是数字，不是量词
    }
    let m_str: String = chars[i + 1..k].iter().collect();
    let m_opt: Option<u64> = m_str.parse().ok(); // 位数过多当作越界处理

    let mut nxt: usize;
    match chars.get(k) {
        Some(&'}') => {
            // {m}
            let _ = require_value(ctx, &m_str, m_opt, "quantifier")?;
            ctx.out.push('{');
            ctx.out.push_str(&m_str);
            ctx.out.push('}');
            nxt = k + 1;
        }
        Some(&',') => {
            let k2 = k + 1;
            match chars.get(k2) {
                Some(&'}') => {
                    // {m,}
                    let _ = require_value(ctx, &m_str, m_opt, "quantifier")?;
                    ctx.out.push('{');
                    ctx.out.push_str(&m_str);
                    ctx.out.push_str(",}");
                    nxt = k2 + 1;
                }
                Some(d) if d.is_ascii_digit() => {
                    let mut k3 = k2;
                    while k3 < chars.len() && chars[k3].is_ascii_digit() {
                        k3 += 1;
                    }
                    if chars.get(k3) != Some(&'}') {
                        return Ok(None); // `{m,xx` 未闭合，整段当字面量
                    }
                    let n_str: String = chars[k2..k3].iter().collect();
                    let n_opt: Option<u64> = n_str.parse().ok();
                    let m = require_value(ctx, &m_str, m_opt, "quantifier")?;
                    let n = require_value(ctx, &n_str, n_opt, "quantifier")?;
                    if m > n {
                        return Err(format!(
                            "invalid quantifier: lower bound {m} exceeds upper bound {n}"
                        ));
                    }
                    ctx.out.push('{');
                    ctx.out.push_str(&m_str);
                    ctx.out.push(',');
                    ctx.out.push_str(&n_str);
                    ctx.out.push('}');
                    nxt = k3 + 1;
                }
                _ => return Ok(None), // `{m,x` 不是量词，整段当字面量
            }
        }
        _ => return Ok(None), // `{mX` 不是量词，整段当字面量
    }

    // 可选的懒惰 `?`
    if chars.get(nxt) == Some(&'?') {
        ctx.out.push('?');
        nxt += 1;
    }
    Ok(Some(nxt))
}

/// 解析并校验量词边界值；越界或非法数字返回早期错误。
fn require_value(
    _ctx: &mut Ctx,
    text: &str,
    value: Option<u64>,
    what: &str,
) -> Result<u64, String> {
    let v = value.ok_or_else(|| format!("{what} value {text} is too large"))?;
    if v > QUANTIFIER_LIMIT {
        return Err(format!("{what} value {v} exceeds 2^31-1"));
    }
    Ok(v)
}

/// 处理字符类外的转义 `\n`。返回（新索引，是否可被量化）。
fn handle_escape(
    ctx: &mut Ctx,
    chars: &[char],
    i: usize,
    n: char,
    _in_class: bool,
) -> Result<(usize, bool), String> {
    match n {
        't' => {
            ctx.out.push_str("\\x09");
            Ok((i + 2, true))
        }
        'n' => {
            ctx.out.push_str("\\x0a");
            Ok((i + 2, true))
        }
        'v' => {
            ctx.out.push_str("\\x0b");
            Ok((i + 2, true))
        }
        'f' => {
            ctx.out.push_str("\\x0c");
            Ok((i + 2, true))
        }
        'r' => {
            ctx.out.push_str("\\x0d");
            Ok((i + 2, true))
        }
        'b' => {
            // 类外 \b 是 ASCII 单词边界（断言，不可量化）。
            ctx.deviations.push(
                "\\b/\\B use the regex crate's Unicode word boundary, not ES's ASCII \\w boundary",
            );
            ctx.out.push_str("\\b");
            Ok((i + 2, false))
        }
        'B' => {
            ctx.deviations.push(
                "\\b/\\B use the regex crate's Unicode word boundary, not ES's ASCII \\w boundary",
            );
            ctx.out.push_str("\\B");
            Ok((i + 2, false))
        }
        'u' => {
            if ctx.unicode {
                if let Some((value, next)) = parse_code_point_escape(chars, i)? {
                    ctx.out.push_str(&format!("\\x{{{value:x}}}"));
                    return Ok((next, true));
                }
            }
            let hex: String = chars.get(i + 2..i + 6).unwrap_or(&[]).iter().collect();
            if hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                if ctx.unicode {
                    return Err("invalid Unicode escape in regular expression".to_string());
                }
                // Annex B：非 unicode 模式下 `\u` 退化为 IdentityEscape。
                ctx.out.push('u');
                return Ok((i + 2, true));
            }
            let value = u32::from_str_radix(&hex, 16)
                .map_err(|_| "invalid Unicode escape in regular expression".to_string())?;
            if (0xD800..=0xDFFF).contains(&value) {
                if let Some((codepoint, next)) = parse_surrogate_pair_escape(chars, i, value) {
                    ctx.out.push_str(&format!("\\x{{{codepoint:x}}}"));
                    if !ctx.unicode {
                        ctx.deviations.push(
                            "non-Unicode surrogate-pair escapes are matched as one Unicode scalar value",
                        );
                    }
                    return Ok((next, true));
                }
                // The Rust regex backend cannot represent a lone surrogate.
                // The JS string boundary already maps lone surrogates to
                // U+FFFD, so use the same replacement and record the
                // deviation instead of rejecting a legal Annex B pattern.
                ctx.deviations.push(
                    "a lone surrogate in a non-Unicode pattern is matched as U+FFFD",
                );
                ctx.out.push_str("\\x{fffd}");
                return Ok((i + 6, true));
            }
            ctx.out.push_str(&format!("\\x{{{value:x}}}"));
            Ok((i + 6, true))
        }
        'x' => {
            let hex: String = chars.get(i + 2..i + 4).unwrap_or(&[]).iter().collect();
            if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                if ctx.unicode {
                    return Err("invalid hex escape in regular expression".to_string());
                }
                ctx.out.push('x');
                return Ok((i + 2, true));
            }
            let value = u32::from_str_radix(&hex, 16)
                .map_err(|_| "invalid hex escape in regular expression".to_string())?;
            ctx.out.push_str(&format!("\\x{{{value:x}}}"));
            Ok((i + 4, true))
        }
        'c' => {
            let letter = *chars
                .get(i + 2)
                .ok_or_else(|| "invalid control escape in regular expression".to_string())?;
            if !letter.is_ascii_alphabetic() {
                return Err("invalid control escape in regular expression".to_string());
            }
            let value = (letter.to_ascii_uppercase() as u32 - b'A' as u32 + 1) % 32;
            ctx.out.push_str(&format!("\\x{{{value:x}}}"));
            Ok((i + 3, true))
        }
        '0' => {
            // `\0` 不跟十进制数字时是空字符转义。`\0` 后跟数字的是 Annex B
            // 遗留八进制：unicode 模式下禁止，否则翻译成对应码点。
            if chars.get(i + 2).is_some_and(|d| d.is_ascii_digit()) {
                if ctx.unicode {
                    return Err(
                        "legacy octal escape is not allowed in a Unicode regular expression".to_string(),
                    );
                }
                let (value, consumed) = scan_octal(&chars[i + 2..]);
                if consumed == 0 {
                    // `\08` / `\09`：`\0` 仍是空字符，数字本身保持字面。
                    ctx.out.push_str("\\x00");
                    return Ok((i + 2, true));
                }
                ctx.out.push_str(&code_unit_escape(value));
                return Ok((i + 2 + consumed, true));
            }
            ctx.out.push_str("\\x00");
            Ok((i + 2, true))
        }
        '1'..='9' => {
            // 消费所有紧随其后的十进制数字：`\12` 是一个 DecimalEscape。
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

            if n <= ctx.capturing_groups as u64 {
                // 反向引用（允许前向引用：组号可在模式中稍后出现）。
                ctx.has_backrefs = true;
                ctx.out.push('\\');
                ctx.out.push_str(&digits);
                return Ok((j, true));
            }

            // N 大于捕获组数量：unicode 模式下是早期错误；
            // 非 unicode 模式下回退到 Annex B 八进制转义。
            if ctx.unicode {
                return Err(format!(
                    "decimal escape \\{n} references a non-existent capturing group"
                ));
            }
            emit_octal(&digits, &mut ctx.out);
            Ok((j, true))
        }
        'k' if chars.get(i + 2) == Some(&'<') => {
            // ES2015 没有命名组：非 unicode 模式下 `\k` 是 Annex B 的
            // IdentityEscape（`/\k<x>/` 等价于 `/k<x>/`），unicode 模式下
            // 才是非法转义。命名反向引用本身（ES2018）仍不支持。
            if ctx.unicode {
                return Err("named backreferences are not supported".to_string());
            }
            ctx.out.push('k');
            Ok((i + 2, true))
        }
        'p' | 'P' if chars.get(i + 2) == Some(&'{') => {
            Err("Unicode property escapes are not supported".to_string())
        }
        'd' | 'D' | 'w' | 'W' | 's' | 'S' => {
            emit_shorthand(ctx, n, false);
            Ok((i + 2, true))
        }
        _ => {
            // Annex B：非 unicode 模式下未知转义是 IdentityEscape
            // （`\X` → `X`）；unicode 模式下则是早期错误。
            if ctx.unicode {
                if !unicode_identity_escape_allowed(n, false) {
                    return Err(format!("invalid escape sequence in regular expression: \\{n}"));
                }
                ctx.out.push_str(&regex_identity_text(n));
                return Ok((i + 2, true));
            }
            // IdentityEscape denotes the literal character.  Rust's regex
            // dialect still needs metacharacters escaped, but it treats
            // escapes such as `\<` differently, so only real metacharacters
            // keep a backslash.
            ctx.out.push_str(&regex_identity_text(n));
            Ok((i + 2, true))
        }
    }
}

/// 字符类中的一个条目：单字符（带数值，可用于范围）或缩写类（不可作范围端点）。
enum ClassItem {
    Single(u32, String),
    Shorthand(String),
}

/// 翻译字符类 `[...]`（含 `[` 与 `]`），返回 `]` 之后的索引。
fn translate_class(ctx: &mut Ctx, chars: &[char], mut i: usize) -> Result<usize, String> {
    // chars[i] == '['
    i += 1; // 跳过 `[`

    // `[]` 永不匹配，`[^]` 匹配任意字符：整段直接替换，不再保留 `[`。
    if i < chars.len() && chars[i] == ']' {
        ctx.out.push_str(r"[^\s\S]");
        return Ok(i + 1);
    }
    if i + 1 < chars.len() && chars[i] == '^' && chars[i + 1] == ']' {
        ctx.out.push_str(r"[\s\S]");
        return Ok(i + 2);
    }

    ctx.out.push('[');
    if i < chars.len() && chars[i] == '^' {
        ctx.out.push('^');
        i += 1;
    }

    // 上一个已输出条目，用于在遇到 `-` 时判断是否构成范围。
    let mut last: Option<ClassEnd> = None;
    let mut previous_was_dash = false;
    while i < chars.len() {
        let c = chars[i];
        if c == ']' {
            ctx.out.push(']');
            return Ok(i + 1);
        }

        if c == '\\' {
            let n = *chars
                .get(i + 1)
                .ok_or_else(|| "trailing backslash in character class".to_string())?;
            let (item, nxt) = class_escape(ctx, chars, i, n)?;
            match item {
                ClassItem::Single(val, text) => {
                    ctx.out.push_str(&text);
                    last = Some(ClassEnd::Single(val));
                    previous_was_dash = false;
                }
                ClassItem::Shorthand(text) => {
                    ctx.out.push_str(&text);
                    last = Some(ClassEnd::Shorthand(text));
                    previous_was_dash = false;
                }
            }
            i = nxt;
            continue;
        }

        if c == '-' {
            if chars.get(i + 1) == Some(&'-')
                && matches!(last, Some(ClassEnd::Single(value)) if value != '-' as u32)
            {
                return Err("invalid character class range".to_string());
            }
            if previous_was_dash
                && last.is_none()
                && i + 1 < chars.len()
                && chars[i + 1] != ']'
                && chars[i + 1] != '-'
                && ctx.unicode
            {
                return Err("invalid character class range in Unicode mode".to_string());
            }
            let has_endpoint = i + 1 < chars.len()
                && chars[i + 1] != ']'
                && chars[i + 1] != '-';
            if has_endpoint {
                let (end, nxt) = parse_class_item(ctx, chars, i + 1)?;
                match (last, end) {
                    (Some(ClassEnd::Single(start)), ClassItem::Single(end_val, end_text)) => {
                        if start > end_val {
                            return Err(format!(
                                "invalid character class range: {start} > {end_val}"
                            ));
                        }
                        ctx.out.push('-');
                        ctx.out.push_str(&end_text);
                        last = None;
                        previous_was_dash = false;
                        i = nxt;
                        continue;
                    }
                    (Some(ClassEnd::Shorthand(start_text)), ClassItem::Single(_, end_text)) => {
                        if ctx.unicode {
                            return Err(
                                "shorthand escape cannot be a character class range endpoint in Unicode mode"
                                    .to_string(),
                            );
                        }
                        // Annex B treats a multi-character endpoint as a union
                        // with a literal '-' instead of a range.
                        let _ = start_text;
                        ctx.out.push_str("\\-");
                        ctx.out.push_str(&end_text);
                        last = None;
                        previous_was_dash = false;
                        i = nxt;
                        continue;
                    }
                    (Some(ClassEnd::Shorthand(start_text)), ClassItem::Shorthand(end_text)) => {
                        if ctx.unicode {
                            return Err(
                                "shorthand escape cannot be a character class range endpoint in Unicode mode"
                                    .to_string(),
                            );
                        }
                        let _ = start_text;
                        ctx.out.push_str("\\-");
                        ctx.out.push_str(&end_text);
                        last = None;
                        previous_was_dash = false;
                        i = nxt;
                        continue;
                    }
                    (Some(ClassEnd::Single(_)), ClassItem::Shorthand(end_text)) => {
                        if ctx.unicode {
                            return Err(
                                "shorthand escape cannot be a character class range endpoint in Unicode mode"
                                    .to_string(),
                            );
                        }
                        ctx.out.push_str("\\-");
                        ctx.out.push_str(&end_text);
                        last = None;
                        previous_was_dash = false;
                        i = nxt;
                        continue;
                    }
                    (None, _) => {}
                }
            }
            // 字面量 `-`（类首/类尾或不构成范围）。
            ctx.out.push('-');
            last = None;
            previous_was_dash = true;
            i += 1;
            continue;
        }

        // 普通字面量字符。
        let val = c as u32;
        ctx.out.push(c);
        last = Some(ClassEnd::Single(val));
        previous_was_dash = false;
        i += 1;
    }

    Err("unterminated character class".to_string())
}

/// 字符类范围端点的记录。
enum ClassEnd {
    Single(u32),
    Shorthand(String),
}

/// 解析字符类中位于 `i` 处的一个条目（字符或转义），不包含 `-`/`]`。
fn parse_class_item(ctx: &mut Ctx, chars: &[char], i: usize) -> Result<(ClassItem, usize), String> {
    let c = chars[i];
    if c == '\\' {
        let n = *chars
            .get(i + 1)
            .ok_or_else(|| "trailing backslash in character class".to_string())?;
        class_escape(ctx, chars, i, n)
    } else {
        Ok((ClassItem::Single(c as u32, c.to_string()), i + 1))
    }
}

/// 处理字符类内的转义 `\n`，返回条目与新索引（不直接写入 `out`，由调用者写入）。
fn class_escape(
    ctx: &mut Ctx,
    chars: &[char],
    i: usize,
    n: char,
) -> Result<(ClassItem, usize), String> {
    match n {
        't' => Ok((ClassItem::Single(0x09, "\\x09".to_string()), i + 2)),
        'n' => Ok((ClassItem::Single(0x0a, "\\x0a".to_string()), i + 2)),
        'v' => Ok((ClassItem::Single(0x0b, "\\x0b".to_string()), i + 2)),
        'f' => Ok((ClassItem::Single(0x0c, "\\x0c".to_string()), i + 2)),
        'r' => Ok((ClassItem::Single(0x0d, "\\x0d".to_string()), i + 2)),
        'b' => {
            // 类内 \b 是退格（backspace）。
            Ok((ClassItem::Single(0x08, "\\x08".to_string()), i + 2))
        }
        'u' => {
            if ctx.unicode {
                if let Some((value, next)) = parse_code_point_escape(chars, i)? {
                    return Ok((ClassItem::Single(value, format!("\\x{{{value:x}}}")), next));
                }
            }
            let hex: String = chars.get(i + 2..i + 6).unwrap_or(&[]).iter().collect();
            if hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                if ctx.unicode {
                    return Err("invalid Unicode escape in regular expression".to_string());
                }
                return Ok((ClassItem::Single('u' as u32, "u".to_string()), i + 2));
            }
            let value = u32::from_str_radix(&hex, 16)
                .map_err(|_| "invalid Unicode escape in regular expression".to_string())?;
            if (0xD800..=0xDFFF).contains(&value) {
                if let Some((codepoint, next)) = parse_surrogate_pair_escape(chars, i, value) {
                    if !ctx.unicode {
                        ctx.deviations.push(
                            "non-Unicode surrogate-pair escapes are matched as one Unicode scalar value",
                        );
                    }
                    return Ok((
                        ClassItem::Single(codepoint, format!("\\x{{{codepoint:x}}}")),
                        next,
                    ));
                }
                ctx.deviations.push(
                    "a lone surrogate in a non-Unicode pattern is matched as U+FFFD",
                );
                return Ok((ClassItem::Single(0xFFFD, "\\x{fffd}".to_string()), i + 6));
            }
            Ok((ClassItem::Single(value, format!("\\x{{{value:x}}}")), i + 6))
        }
        'x' => {
            let hex: String = chars.get(i + 2..i + 4).unwrap_or(&[]).iter().collect();
            if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                if ctx.unicode {
                    return Err("invalid hex escape in regular expression".to_string());
                }
                return Ok((ClassItem::Single('x' as u32, "x".to_string()), i + 2));
            }
            let value = u32::from_str_radix(&hex, 16)
                .map_err(|_| "invalid hex escape in regular expression".to_string())?;
            Ok((ClassItem::Single(value, format!("\\x{{{value:x}}}")), i + 4))
        }
        'c' => {
            let letter = *chars
                .get(i + 2)
                .ok_or_else(|| "invalid control escape in regular expression".to_string())?;
            if !letter.is_ascii_alphabetic() {
                return Err("invalid control escape in regular expression".to_string());
            }
            let value = (letter.to_ascii_uppercase() as u32 - b'A' as u32 + 1) % 32;
            Ok((ClassItem::Single(value, format!("\\x{{{value:x}}}")), i + 3))
        }
        '0' => {
            if chars.get(i + 2).is_some_and(|d| d.is_ascii_digit()) {
                if ctx.unicode {
                    return Err(
                        "legacy octal escape is not allowed in a Unicode regular expression".to_string(),
                    );
                }
                let (value, consumed) = scan_octal(&chars[i + 2..]);
                if consumed == 0 {
                    return Ok((ClassItem::Single(0, "\\x00".to_string()), i + 2));
                }
                return Ok((
                    ClassItem::Single(value, code_unit_escape(value)),
                    i + 2 + consumed,
                ));
            }
            Ok((ClassItem::Single(0, "\\x00".to_string()), i + 2))
        }
        '1'..='9' => {
            // 类内的数字转义从来不是反向引用。
            if ctx.unicode {
                return Err(
                    "decimal escape inside a character class is not allowed in a Unicode regular expression"
                        .to_string(),
                );
            }
            let mut j = i + 2;
            while let Some(d) = chars.get(j) {
                if d.is_ascii_digit() {
                    j += 1;
                } else {
                    break;
                }
            }
            let digits: String = chars[i + 1..j].iter().collect();
            if digits.chars().all(|d| d.is_ascii_digit() && d <= '7') {
                let value = u32::from_str_radix(&digits, 8).unwrap_or(0) & 0xFF;
                Ok((ClassItem::Single(value, code_unit_escape(value)), j))
            } else {
                // 含 8/9：不是八进制，数字串保持字面（不可作范围端点）。
                Ok((ClassItem::Shorthand(digits), j))
            }
        }
        'k' if chars.get(i + 2) == Some(&'<') => {
            if ctx.unicode {
                return Err("named backreferences are not supported".to_string());
            }
            Ok((ClassItem::Single('k' as u32, "k".to_string()), i + 2))
        }
        'p' | 'P' if chars.get(i + 2) == Some(&'{') => {
            Err("Unicode property escapes are not supported".to_string())
        }
        'd' | 'D' | 'w' | 'W' | 's' | 'S' => {
            let (positive, body) = shorthand_body(n);
            let text = if positive {
                body.to_string()
            } else {
                ctx.deviations.push(
                    "negated shorthand inside a character class uses the regex crate's Unicode definition",
                );
                format!("[^{body}]")
            };
            Ok((ClassItem::Shorthand(text), i + 2))
        }
        _ => {
            if ctx.unicode {
                if !unicode_identity_escape_allowed(n, true) {
                    return Err(format!("invalid escape sequence in regular expression: \\{n}"));
                }
                return Ok((
                    ClassItem::Single(n as u32, class_identity_text(n)),
                    i + 2,
                ));
            }
            Ok((
                ClassItem::Single(n as u32, class_identity_text(n)),
                i + 2,
            ))
        }
    }
}

/// 缩写字符类的展开体：(是否正数, 成员文本)。
fn shorthand_body(n: char) -> (bool, &'static str) {
    match n {
        'd' => (true, "0-9"),
        'D' => (false, "0-9"),
        'w' => (true, "0-9A-Za-z_"),
        'W' => (false, "0-9A-Za-z_"),
        's' => (true, JS_SPACE_CLASS),
        'S' => (false, JS_SPACE_CLASS),
        _ => unreachable!(),
    }
}

fn unicode_identity_escape_allowed(ch: char, in_class: bool) -> bool {
    matches!(
        ch,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/'
    ) || (in_class && ch == '-')
}

fn class_identity_text(ch: char) -> String {
    if matches!(ch, '\\' | ']' | '-' | '^' | '[') {
        format!("\\{ch}")
    } else {
        ch.to_string()
    }
}

fn regex_identity_text(ch: char) -> String {
    if matches!(
        ch,
        '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
    ) {
        format!("\\{ch}")
    } else {
        ch.to_string()
    }
}

/// 在字符类外输出缩写类（`\d` → `[0-9]`，`\D` → `[^0-9]`，等等）。
fn emit_shorthand(ctx: &mut Ctx, n: char, in_class: bool) {
    let (positive, body) = shorthand_body(n);
    if in_class && positive {
        ctx.out.push_str(body);
    } else if in_class {
        ctx.deviations.push(
            "negated shorthand inside a character class uses the regex crate's Unicode definition",
        );
        ctx.out.push('[');
        ctx.out.push('^');
        ctx.out.push_str(body);
        ctx.out.push(']');
    } else {
        ctx.out.push('[');
        if !positive {
            ctx.out.push('^');
        }
        ctx.out.push_str(body);
        ctx.out.push(']');
    }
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

/// Parse the Unicode-mode `\u{...}` code-point escape.
fn parse_code_point_escape(chars: &[char], i: usize) -> Result<Option<(u32, usize)>, String> {
    if chars.get(i + 2) != Some(&'{') {
        return Ok(None);
    }
    let mut cursor = i + 3;
    let mut digits = String::new();
    while let Some(ch) = chars.get(cursor) {
        if *ch == '}' {
            break;
        }
        if !ch.is_ascii_hexdigit() {
            return Err("invalid Unicode code point escape".to_string());
        }
        digits.push(*ch);
        cursor += 1;
    }
    if digits.is_empty() || chars.get(cursor) != Some(&'}') {
        return Err("invalid Unicode code point escape".to_string());
    }
    let value = u128::from_str_radix(&digits, 16)
        .map_err(|_| "invalid Unicode code point escape".to_string())?;
    if value > 0x10_FFFF || (0xD800..=0xDFFF).contains(&value) {
        return Err("invalid Unicode code point escape".to_string());
    }
    Ok(Some((value as u32, cursor + 1)))
}

/// Combine an adjacent lead/trail surrogate escape pair in Unicode mode.
fn parse_surrogate_pair_escape(
    chars: &[char],
    i: usize,
    lead: u32,
) -> Option<(u32, usize)> {
    if !(0xD800..=0xDBFF).contains(&lead)
        || chars.get(i + 6) != Some(&'\\')
        || chars.get(i + 7) != Some(&'u')
    {
        return None;
    }
    let hex: String = chars.get(i + 8..i + 12)?.iter().collect();
    if hex.len() != 4 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let trail = u32::from_str_radix(&hex, 16).ok()?;
    if !(0xDC00..=0xDFFF).contains(&trail) {
        return None;
    }
    let codepoint = 0x1_0000 + ((lead - 0xD800) << 10) + (trail - 0xDC00);
    Some((codepoint, i + 12))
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

/// 编译结果：普通模式用 `regex`，含反向引用或前瞻的模式用 `fancy-regex`。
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
/// 含反向引用或前瞻的模式用 `fancy-regex`，其余用 `regex`。
pub fn build(source: &str, flags: &str) -> Result<CompiledRegex, String> {
    let translated = translate(source, flags)?;

    if translated.has_backrefs || translated.has_lookahead {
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
            .nest_limit(256);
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

    // ── 控制字符与类内 \b（bug 修复）──
    #[test]
    fn control_escapes_are_explicit_control_characters() {
        assert_eq!(ok(r"\t", ""), "\\x09");
        assert_eq!(ok(r"\n", ""), "\\x0a");
        assert_eq!(ok(r"\v", ""), "\\x0b");
        assert_eq!(ok(r"\f", ""), "\\x0c");
        assert_eq!(ok(r"\r", ""), "\\x0d");
        assert_eq!(ok(r"\t", "u"), "\\x09");
        assert_eq!(ok(r"\n", "u"), "\\x0a");
        assert_eq!(ok(r"\u{1f600}", "u"), "\\x{1f600}");
        assert!(translate(r"\u{d800}", "u").is_err());
    }

    #[test]
    fn backspace_inside_class_word_boundary_outside() {
        // 类内 \b = backspace；类外 \b = 单词边界（保留 deviation）。
        assert_eq!(ok(r"[\b]", ""), "[\\x08]");
        assert_eq!(ok(r"[\b]", "u"), "[\\x08]");
        // 类外 \b / \B 不变（断言）。
        assert_eq!(ok(r"\b", ""), "\\b");
        assert_eq!(ok(r"\B", ""), "\\B");
        assert!(translate(r"\b", "").is_ok());
        assert!(translate(r"\B", "u").is_ok());
    }

    // ── 量词校验 ──
    #[test]
    fn invalid_quantifiers_are_rejected() {
        // 孤立量词、量词后接量词、断言后量词。
        for pat in ["*", "+", "?", "|*", "(+", "a**", "a+*", "a?*", "a**?"] {
            assert!(translate(pat, "").is_err(), "{pat} 应被拒绝");
        }
        assert!(translate("(?=a)*", "").is_ok());
        // 真正构成量词但数值非法：下界大于上界、超过 2^31-1。
        assert!(translate(r"a{2,1}", "").is_err(), "a{{2,1}} 范围反向应被拒绝");
        assert!(translate(r"a{2147483648}", "").is_err()); // 2^31
        assert!(translate(r"a{2147483648,}", "").is_err());
        assert!(translate(r"a{2147483648,3}", "").is_err());
        // 2^31-1 是合法上限。
        assert!(translate(r"a{2147483647}", "").is_ok());
        assert!(translate(r"a{2147483647,}", "").is_ok());
        assert!(translate(r"a{2147483647,2147483647}", "").is_ok());
        for pat in [r"{2}", r"{2,}", r"{2,3}"] {
            assert!(translate(pat, "").is_err(), "{pat} has no preceding atom");
        }
        // ES2015 把非量词 `{...}` 当字面量，不报 SyntaxError（例如 `{2,x}`、`{}`）。
        for pat in [r"a{}", r"a{2,x}", r"a{,}", r"a{2", r"a{2,", r"a{x}"] {
            assert!(translate(pat, "").is_ok(), "{pat} 应为字面量而非错误");
        }
    }

    #[test]
    fn valid_lazy_quantifiers_are_accepted() {
        for pat in ["a*?", "a+?", "a??", "a{2,3}?", "a{2,}?", "a{2}?"] {
            assert!(translate(pat, "").is_ok(), "{pat} 应合法");
            assert!(build(pat, "").is_ok(), "{pat} 应可编译");
        }
        assert!(build(r"^a*?$", "").unwrap().is_match(""));
        assert!(build(r"^a+?$", "").unwrap().is_match("a"));
        assert!(!build(r"^a{2,3}?$", "").unwrap().is_match("aaaaa"));
    }

    // ── 前瞻（ES2015 范围）──
    #[test]
    fn lookahead_is_supported_and_uses_fancy_regex() {
        for pat in ["(?=a)", "(?!a)", "a(?=b)c", "a(?!b)c", "(?=a)(?!b)"] {
            let t = translate(pat, "").unwrap();
            assert!(t.has_lookahead, "{pat} 应标记 has_lookahead");
            assert!(!t.has_backrefs, "{pat} 不应标记 has_backrefs");
            assert!(build(pat, "").is_ok(), "{pat} 应可编译");
        }
        let re = build(r"^(?=a)a", "").unwrap();
        assert!(re.is_match("a"));
        assert!(!re.is_match("b"));
        let re = build(r"^(?!b)a", "").unwrap();
        assert!(re.is_match("a"));
        assert!(!re.is_match("ba"));
    }

    #[test]
    fn lookbehind_is_rejected() {
        for pat in ["(?<=a)", "(?<!a)"] {
            assert!(translate(pat, "").is_err(), "{pat} 应被拒绝（lookbehind）");
            assert!(build(pat, "").is_err(), "{pat} 应不可编译");
        }
    }

    // ── 反向引用 ──
    #[test]
    fn backreference_validates_group_existence_in_unicode() {
        // 组不存在：unicode 模式 SyntaxError；非 unicode 回退八进制。
        assert!(translate(r"\1", "u").is_err());
        assert!(translate(r"\8", "u").is_err());
        assert!(translate(r"\10", "u").is_err());
        assert!(build(r"\1", "u").is_err());
        // 非 unicode：`\1` 无组时是八进制 U+0001。
        let t = translate(r"\1", "").unwrap();
        assert!(!t.has_backrefs);
        assert_eq!(t.pattern, "\\x{1}");
        // 有组时是反向引用。
        let t = translate(r"(a+)\1", "").unwrap();
        assert!(t.has_backrefs);
        assert_eq!(t.pattern, "(a+)\\1");
        assert!(build(r"^(a+)\1$", "").unwrap().is_match("aaaa"));
        assert!(!build(r"^(a+)\1$", "").unwrap().is_match("aaab"));
    }

    #[test]
    fn forward_reference_is_allowed_when_group_exists() {
        let t = translate(r"\1(a)", "u").unwrap();
        assert!(t.has_backrefs);
        assert_eq!(t.pattern, "\\1(a)");
        // fancy-regex 在组定义前的反向引用属于运行时编译限制，非早期错误。
        assert!(build(r"\1(a)", "u").is_err());
    }

    // ── unicode 模式限制 ──
    #[test]
    fn unicode_mode_rejects_restricted_escapes_and_ranges() {
        for pat in [r"\q", r"\z", r"\l"] {
            assert!(translate(pat, "u").is_err(), "\\{pat} 应在 unicode 模式被拒绝");
        }
        // 非 unicode 模式下同类转义保留为 IdentityEscape。
        assert_eq!(ok(r"\q", ""), "q");
        assert_eq!(ok(r"\z", ""), "z");

        // 反向/非法范围。
        assert!(translate(r"[z-a]", "u").is_err());
        assert!(translate(r"[z-a]", "").is_err());
        assert!(translate(r"[\d-a]", "u").is_err());
        assert!(translate(r"[a-\d]", "u").is_err());
        // Annex B 的非 Unicode 模式允许缩写类作范围端点。
        assert!(translate(r"[\d-a]", "").is_ok());
        assert!(translate(r"[a-\d]", "").is_ok());
        // 正常范围保持。
        assert_eq!(ok(r"[a-z]", "u"), "[a-z]");
        assert_eq!(ok(r"[0-9]", ""), "[0-9]");

        // 属性转义被拒绝。
        assert!(translate(r"\p{L}", "u").is_err());
        assert!(translate(r"\p{L}", "").is_err());
        // 孤立代理位在 JS 语法中合法；Rust 后端以 U+FFFD 近似。
        assert!(translate(r"\uD800", "u").is_ok());
        assert!(translate(r"\uD800", "").is_ok());
    }

    #[test]
    fn unicode_mode_rejects_decimal_escape_in_character_class() {
        assert!(translate(r"[\1]", "u").is_err());
        assert!(translate(r"[\8]", "u").is_err());
    }

    // ── 非 unicode Annex B 行为保持 ──
    #[test]
    fn non_unicode_annex_b_octal_and_identity() {
        assert_eq!(translate(r"\1", "").unwrap().pattern, "\\x{1}");
        assert_eq!(translate(r"\8", "").unwrap().pattern, "8");
        assert_eq!(translate(r"\9", "").unwrap().pattern, "9");
        assert_eq!(translate(r"\07", "").unwrap().pattern, "\\x{7}");
        assert_eq!(translate(r"\010", "").unwrap().pattern, "\\x{8}");
        assert_eq!(translate(r"\377", "").unwrap().pattern, "\\x{ff}");
        assert_eq!(translate(r"[\1]", "").unwrap().pattern, "[\\x{1}]");
        assert_eq!(translate(r"[\8]", "").unwrap().pattern, "[8]");
        assert_eq!(translate(r"\k<x>", "").unwrap().pattern, "k<x>");
        assert_eq!(translate(r"\X", "").unwrap().pattern, "X");
    }

    // ── 空类与不引入额外捕获组 ──
    #[test]
    fn empty_and_full_classes() {
        assert_eq!(ok("[]", ""), r"[^\s\S]");
        assert_eq!(ok("[^]", ""), r"[\s\S]");
        assert!(build("[]", "").is_ok());
        assert!(!build("[]", "").unwrap().is_match("x"));
        assert!(build("[^]", "").unwrap().is_match("x"));
    }

    #[test]
    fn no_extra_capturing_groups() {
        assert_eq!(ok("(?:a)", ""), "(?:a)");
        assert!(!ok(".", "").contains('('));
        assert_eq!(ok(r"(?=a)", ""), "(?=a)");
        assert_eq!(ok(r"(?!a)", ""), "(?!a)");
        // 组号与 source 一致。
        let t = translate(r"(a)(b)c", "").unwrap();
        assert!(!t.has_backrefs);
        assert_eq!(t.pattern, "(a)(b)c");
    }

    // ── 基础匹配语义 ──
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
    }

    // ── 综合：前瞻 + 反向引用走 fancy-regex ──
    #[test]
    fn lookahead_and_backref_use_fancy_backend() {
        let t = translate(r"(?=a)(b)\1", "u").unwrap();
        assert!(t.has_lookahead);
        assert!(t.has_backrefs);
        assert!(build(r"(?=a)(b)\1", "u").is_ok());
        // 前瞻与反向引用各自可匹配（分开验证，避免 fancy-regex 对两者组合的边界行为）。
        assert!(build(r"^(?=a)a", "u").unwrap().is_match("a"));
        assert!(!build(r"^(?=a)a", "u").unwrap().is_match("b"));
        assert!(build(r"^(a)\1$", "u").unwrap().is_match("aa"));
        assert!(!build(r"^(a)\1$", "u").unwrap().is_match("ab"));
    }

    #[test]
    fn invalid_pattern_is_a_syntax_error() {
        assert!(build("[", "").is_err());
        assert!(build("(", "").is_err());
        assert!(build(r"\", "").is_err());
    }
}
