//! WTF-8 字符串容器（B6）。
//!
//! WTF-8 是 UTF-8 的放宽：除合法 UTF-8 外，还允许把 UTF-16 代理位编码成
//! 三字节序列 `ED A0 80 .. ED BF BF`。合法字符串的字节表示与 UTF-8 完全一致，
//! 只有含孤立代理位的串才会用到放宽部分。
//!
//! 三条不变量（由单测钉住）：
//! 1. **canonical**：同一码元序列只有一种字节形式（代理对合并成四字节，
//!    孤立代理才用三字节）⇒ 字节相等即码元相等，`Eq` / `Hash` 可用字节。
//! 2. **序**：字节序 ≠ 码元序（高代理 `D83D` 排在 `U+FFFF` 之前，UTF-8 字节
//!    却相反）⇒ 一切字典序必须走 [`Wtf8Buf::cmp_units`]，禁止直接比较字节。
//! 3. **宿主边界**：[`Wtf8Buf::to_string_lossy`] 只出现在 console / CLI /
//!    错误消息 / 正则主串的最后一步，不得回流进 JS 语义。

use std::borrow::Cow;
use std::cmp::Ordering;

/// WTF-8 字节容器。见模块文档的三条不变量。
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct Wtf8Buf {
    bytes: Vec<u8>,
}

impl Default for Wtf8Buf {
    fn default() -> Self {
        Self::empty()
    }
}

impl Wtf8Buf {
    /// 空串。
    pub fn empty() -> Self {
        Self { bytes: Vec::new() }
    }

    /// 由合法 `&str` 构造（一次分配，字节不变）。
    pub fn from_str(s: &str) -> Self {
        Self {
            bytes: s.as_bytes().to_vec(),
        }
    }

    /// 接管一个合法 UTF-8 `String` 的字节（零拷贝）。
    pub fn from_string(s: String) -> Self {
        Self { bytes: s.into_bytes() }
    }

    /// 由 UTF-16 码元序列构造：相邻代理对合并成四字节 UTF-8，孤立代理保留
    /// 为三字节 WTF-8。这是 canonical 的唯一入口。
    pub fn from_units(units: &[u16]) -> Self {
        let mut out = Self {
            bytes: Vec::with_capacity(units.len() * 3),
        };
        for unit in units {
            out.push_unit(*unit);
        }
        out
    }

    /// 追加一个码元。若前一个码元是孤立高代理且当前是低代理，二者合并成
    /// 一个四字节码点，保证 canonical。
    pub fn push_unit(&mut self, unit: u16) {
        if (0xDC00..=0xDFFF).contains(&unit) && self.bytes.len() >= 3 {
            let n = self.bytes.len();
            if let Some(hi) = trailing_high_surrogate(&self.bytes[n - 3..n]) {
                self.bytes.truncate(n - 3);
                let cp = 0x10000 + (((hi as u32) - 0xD800) << 10) + ((unit as u32) - 0xDC00);
                push_codepoint(&mut self.bytes, cp);
                return;
            }
        }
        push_codepoint(&mut self.bytes, unit as u32);
    }

    /// 逐码元迭代。四字节码点拆成代理对。
    pub fn units(&self) -> Units<'_> {
        Units {
            bytes: &self.bytes,
            pos: 0,
            pending: None,
        }
    }

    /// `String.prototype.length`：UTF-16 码元个数。
    pub fn len_units(&self) -> usize {
        let mut count = 0;
        let mut i = 0;
        while i < self.bytes.len() {
            let width = sequence_len(self.bytes[i]);
            count += usize::from(width == 4) + 1;
            i += width;
        }
        count
    }

    /// `is_empty` 的码元口径（空串字节数也是 0）。
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// 按码元切片 `[start, end)`，越界钳制。
    pub fn slice_units(&self, start: usize, end: usize) -> Self {
        let all: Vec<u16> = self.units().collect();
        let start = start.min(all.len());
        let end = end.min(all.len()).max(start);
        Self::from_units(&all[start..end])
    }

    /// 第 `index` 个码元（`charCodeAt`）。
    pub fn unit_at(&self, index: usize) -> Option<u16> {
        self.units().nth(index)
    }

    /// 无孤立代理时零拷贝成 `&str`；含代理位时返回 `None`。
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok()
    }

    /// 宿主输出用的损失性转换：孤立代理折成 U+FFFD。
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        match self.as_str() {
            Some(s) => Cow::Borrowed(s),
            None => {
                let units: Vec<u16> = self
                    .units()
                    .map(|u| if (0xD800..=0xDFFF).contains(&u) { 0xFFFD } else { u })
                    .collect();
                Cow::Owned(String::from_utf16_lossy(&units))
            }
        }
    }

    /// ASCII 快路径判定（合法 ASCII 串不含代理位）。
    pub fn is_ascii(&self) -> bool {
        self.bytes.iter().all(|b| *b < 0x80)
    }

    /// 拼接到当前字符串末尾，保持 canonical（高代理尾部 + 低代理开头会合并）。
    pub fn push_wtf8(&mut self, other: &Self) {
        for unit in other.units() {
            self.push_unit(unit);
        }
    }

    /// 追加另一段 WTF-8（**字节级**快路径）。
    ///
    /// 只有当 `self` 的末尾不是"高位代理"、且 `other` 的开头不是"低位代理"时，
    /// 两段才可以直接按字节拼接（不会出现需要合并的代理对）。否则退回逐码元
    /// 路径（`push_wtf8`），它会正确合并。
    pub fn append_wtf8(&mut self, other: &Self) {
        // 注意：WTF-8 的字节表示里，**完整代理对**是四字节 UTF-8，而**孤立**
        // 高位代理是三字节（ED A0 80..ED BF BF）。所以"末尾是孤立高位代理"
        // 必须看字节，不能看 `units()` —— 后者对完整代理对会吐出 D83D + DE00
        // 两个码元，末尾是低位代理，判断会漏（拼接边界上的代理对就不合并了）。
        let self_ends_high = self.ends_with_lone_high_surrogate();
        let other_starts_low = other.starts_with_lone_low_surrogate();
        if self_ends_high || other_starts_low {
            self.push_wtf8(other);
            return;
        }
        self.bytes.extend_from_slice(&other.bytes);
    }

    /// 末尾是否是**孤立**高位代理（三字节 WTF-8 序列）。
    fn ends_with_lone_high_surrogate(&self) -> bool {
        let n = self.bytes.len();
        if n < 3 {
            return false;
        }
        let tail = &self.bytes[n - 3..];
        tail[0] == 0xED && (tail[1] & 0xF0) == 0xA0
    }

    /// 开头是否是**孤立**低位代理（三字节 WTF-8 序列）。
    fn starts_with_lone_low_surrogate(&self) -> bool {
        if self.bytes.len() < 3 {
            return false;
        }
        let head = &self.bytes[..3];
        head[0] == 0xED && (head[1] & 0xF0) == 0xB0
    }

    /// 按 **UTF-16 码元**搜索 `needle`，从码元下标 `from` 开始，返回码元下标。
    ///
    /// 空 `needle` 在钳制后的 `from` 处匹配。
    pub fn find_units(&self, needle: &Self, from: usize) -> Option<usize> {
        let haystack: Vec<u16> = self.units().collect();
        let needle: Vec<u16> = needle.units().collect();
        if needle.is_empty() {
            return Some(from.min(haystack.len()));
        }
        if from > haystack.len() || needle.len() > haystack.len() - from {
            return None;
        }
        (from..=haystack.len() - needle.len())
            .find(|&at| haystack[at..at + needle.len()] == needle[..])
    }

    /// 按 **UTF-16 码元**比较字典序（ES 关系运算与默认 `sort` 的口径）。
    pub fn cmp_units(&self, other: &Self) -> Ordering {
        let mut a = self.units();
        let mut b = other.units();
        loop {
            match (a.next(), b.next()) {
                (Some(x), Some(y)) => match x.cmp(&y) {
                    Ordering::Equal => {}
                    ord => return ord,
                },
                (Some(_), None) => return Ordering::Greater,
                (None, Some(_)) => return Ordering::Less,
                (None, None) => return Ordering::Equal,
            }
        }
    }
}

/// 宿主边界的显示实现：孤立代理折成 U+FFFD。JS 语义内部禁止用它比较
/// 或切片（见模块文档第 2 条）。
impl PartialOrd for Wtf8Buf {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Wtf8Buf {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.cmp_units(other)
    }
}

/// 宿主边界的显示实现：孤立代理折成 U+FFFD。JS 语义内部禁止用它比较
/// 或切片（见模块文档第 2 条）。
/// Debug 与字符串一致，保持 bytecode dump / golden 的可读格式。
impl std::fmt::Debug for Wtf8Buf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.to_string_lossy())
    }
}

impl std::fmt::Display for Wtf8Buf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_string_lossy())
    }
}

/// 逐码元迭代器，内部解码 WTF-8 字节。
pub struct Units<'a> {
    bytes: &'a [u8],
    pos: usize,
    pending: Option<u16>,
}

impl Iterator for Units<'_> {
    type Item = u16;

    fn next(&mut self) -> Option<u16> {
        if let Some(lo) = self.pending.take() {
            return Some(lo);
        }
        if self.pos >= self.bytes.len() {
            return None;
        }
        let width = sequence_len(self.bytes[self.pos]);
        let cp = decode_codepoint(&self.bytes[self.pos..self.pos + width]);
        self.pos += width;
        if cp > 0xFFFF {
            let v = cp - 0x10000;
            self.pending = Some(0xDC00 + (v & 0x3FF) as u16);
            return Some(0xD800 + (v >> 10) as u16);
        }
        Some(cp as u16)
    }
}

fn sequence_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

fn push_codepoint(out: &mut Vec<u8>, cp: u32) {
    match cp {
        0x00..=0x7F => out.push(cp as u8),
        0x80..=0x7FF => {
            out.push(0xC0 | (cp >> 6) as u8);
            out.push(0x80 | (cp & 0x3F) as u8);
        }
        0x800..=0xFFFF => {
            out.push(0xE0 | (cp >> 12) as u8);
            out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
            out.push(0x80 | (cp & 0x3F) as u8);
        }
        _ => {
            out.push(0xF0 | (cp >> 18) as u8);
            out.push(0x80 | ((cp >> 12) & 0x3F) as u8);
            out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
            out.push(0x80 | (cp & 0x3F) as u8);
        }
    }
}

fn decode_codepoint(bytes: &[u8]) -> u32 {
    match bytes.len() {
        1 => bytes[0] as u32,
        2 => (((bytes[0] & 0x1F) as u32) << 6) | (bytes[1] & 0x3F) as u32,
        3 => {
            (((bytes[0] & 0x0F) as u32) << 12)
                | (((bytes[1] & 0x3F) as u32) << 6)
                | (bytes[2] & 0x3F) as u32
        }
        _ => {
            (((bytes[0] & 0x07) as u32) << 18)
                | (((bytes[1] & 0x3F) as u32) << 12)
                | (((bytes[2] & 0x3F) as u32) << 6)
                | (bytes[3] & 0x3F) as u32
        }
    }
}

/// 若末尾三字节是一个孤立高代理，返回该码元。
fn trailing_high_surrogate(bytes: &[u8]) -> Option<u16> {
    if bytes.len() != 3 || bytes[0] != 0xED || bytes[1] & 0xF0 != 0xA0 {
        return None;
    }
    let cp = decode_codepoint(bytes);
    ((0xD800..=0xDBFF).contains(&cp)).then_some(cp as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_strings_keep_their_bytes() {
        for s in ["", "abc", "é", "中文", "\u{1F600}"] {
            let w = Wtf8Buf::from_str(s);
            assert_eq!(w.as_str(), Some(s));
            assert_eq!(w.to_string_lossy(), s);
        }
    }

    #[test]
    fn lone_surrogates_round_trip_as_units() {
        for unit in [0xD800u16, 0xDBFF, 0xDC00, 0xDFFF] {
            let w = Wtf8Buf::from_units(&[unit]);
            assert_eq!(w.len_units(), 1);
            assert_eq!(w.unit_at(0), Some(unit));
            assert_eq!(w.as_str(), None);
            assert_eq!(w.to_string_lossy(), "\u{FFFD}");
        }
    }

    #[test]
    fn surrogate_pairs_are_canonical_four_bytes() {
        let from_units = Wtf8Buf::from_units(&[0xD83D, 0xDE00]);
        let from_str = Wtf8Buf::from_str("\u{1F600}");
        assert_eq!(from_units, from_str, "代理对必须合并成四字节，保证 canonical");
        assert_eq!(from_units.len_units(), 2);
        assert_eq!(from_units.units().collect::<Vec<_>>(), vec![0xD83D, 0xDE00]);
        assert_eq!(from_units.as_str(), Some("\u{1F600}"));
    }

    #[test]
    fn push_unit_matches_from_units() {
        let mut pushed = Wtf8Buf::empty();
        for u in [0xD83D, 0xDE00, 0x41, 0xD800] {
            pushed.push_unit(u);
        }
        assert_eq!(pushed, Wtf8Buf::from_units(&[0xD83D, 0xDE00, 0x41, 0xD800]));
    }

    #[test]
    fn slice_units_can_cut_a_surrogate_pair() {
        let w = Wtf8Buf::from_str("a\u{1F600}b");
        assert_eq!(w.len_units(), 4);
        let half = w.slice_units(1, 2);
        assert_eq!(half.unit_at(0), Some(0xD83D));
        assert_eq!(half.as_str(), None);
        assert_eq!(w.slice_units(3, 4).as_str(), Some("b"));
    }

    #[test]
    fn cmp_units_uses_code_unit_order_not_byte_order() {
        // UTF-8 字节序：\u{FFFF} (EF BF BF) > U+1F600 (F0 9F 98 80)
        // 码元序：D83D < FFFF，与字节序相反。
        let high = Wtf8Buf::from_units(&[0xD83D, 0xDE00]);
        let bmp = Wtf8Buf::from_str("\u{FFFF}");
        assert_eq!(high.cmp_units(&bmp), Ordering::Less);
    }

    #[test]
    fn is_ascii_fast_path() {
        assert!(Wtf8Buf::from_str("abc").is_ascii());
        assert!(!Wtf8Buf::from_str("é").is_ascii());
        assert!(!Wtf8Buf::from_units(&[0xD800]).is_ascii());
    }
}
