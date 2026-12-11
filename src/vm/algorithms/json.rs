//! JSON 纯算法（number 序列化与 JSON.parse 文本解析，无 reviver）。

use crate::RuntimeError;
use crate::vm::convert::{number_to_string, wrapper_prototype};
use crate::vm::gc::{Heap, Object};
use crate::vm::object::{ArrayObject, JSObject, OrdinaryObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// `SerializeJSONProperty`'s number branch: non-finite values become `null`.
pub fn json_number(value: f64) -> String {
    if value.is_finite() {
        number_to_string(value)
    } else {
        "null".to_string()
    }
}

// ─────────────────────────────────────────────────────────
// Parser (JSON.parse text)
// ─────────────────────────────────────────────────────────

/// `JSON.parse(text)` without a reviver.
///
/// Strictly ECMA-404: only `"`-quoted strings, no trailing commas, no comments,
/// no leading `+`/leading zeros, and only the four JSON whitespace characters.
/// Lone surrogates cannot be represented in a Rust `String`, so `\uD800` (and a
/// trail surrogate on its own) decode to U+FFFD.
pub fn json_parse(heap: &mut Heap, text: &str) -> Result<Value, RuntimeError> {
    let mut parser = JsonParser { text, pos: 0, heap };
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.pos != text.len() {
        return parser.error("Unexpected token after JSON value");
    }
    Ok(value)
}

struct JsonParser<'a> {
    text: &'a str,
    pos: usize,
    heap: &'a mut Heap,
}

impl<'a> JsonParser<'a> {
    fn error<T>(&self, message: &str) -> Result<T, RuntimeError> {
        Err(RuntimeError::SyntaxError(format!(
            "{message} in JSON at position {}",
            self.pos
        )))
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// JSON whitespace is only tab, LF, CR and space (ECMA-404 §2).
    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.bump();
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), RuntimeError> {
        if self.peek() == Some(expected) {
            self.bump();
            Ok(())
        } else {
            self.error(&format!("Expected '{expected}'"))
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), RuntimeError> {
        if self.text[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(())
        } else {
            self.error("Unexpected token")
        }
    }

    fn parse_value(&mut self) -> Result<Value, RuntimeError> {
        self.skip_whitespace();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => Ok(Value::string(&self.parse_string()?)),
            Some('t') => {
                self.literal("true")?;
                Ok(Value::Bool(true))
            }
            Some('f') => {
                self.literal("false")?;
                Ok(Value::Bool(false))
            }
            Some('n') => {
                self.literal("null")?;
                Ok(Value::Null)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            _ => self.error("Unexpected token"),
        }
    }

    fn parse_object(&mut self) -> Result<Value, RuntimeError> {
        self.expect('{')?;
        let mut obj = OrdinaryObject::new();
        if let Some(proto) = wrapper_prototype(self.heap, "Object") {
            obj.set_prototype(Some(proto));
        }
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Value::Object(self.heap.alloc(Object::Ordinary(obj))));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some('"') {
                return self.error("Expected property name");
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(':')?;
            let value = self.parse_value()?;
            // CreateDataProperty: a later duplicate key wins, and a `__proto__`
            // key becomes an ordinary own property.
            let key = PropertyKey::intern(&mut self.heap, &key);
            let _ = obj.define_property(&mut self.heap, key,
                PropertyDescriptor::data_descriptor(value),
            );
            self.skip_whitespace();
            match self.bump() {
                Some(',') => continue,
                Some('}') => break,
                _ => return self.error("Expected ',' or '}'"),
            }
        }
        Ok(Value::Object(self.heap.alloc(Object::Ordinary(obj))))
    }

    fn parse_array(&mut self) -> Result<Value, RuntimeError> {
        self.expect('[')?;
        let mut arr = ArrayObject::new();
        self.skip_whitespace();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(Value::Object(self.heap.alloc(Object::Array(arr))));
        }
        loop {
            let value = self.parse_value()?;
            arr.push(value)?;
            self.skip_whitespace();
            match self.bump() {
                Some(',') => continue,
                Some(']') => break,
                _ => return self.error("Expected ',' or ']'"),
            }
        }
        Ok(Value::Object(self.heap.alloc(Object::Array(arr))))
    }

    fn parse_number(&mut self) -> Result<Value, RuntimeError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        match self.peek() {
            Some('0') => {
                self.bump();
            }
            Some(c) if c.is_ascii_digit() => {
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    self.bump();
                }
            }
            _ => return self.error("Invalid number"),
        }
        if self.peek() == Some('.') {
            self.bump();
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return self.error("Invalid number");
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return self.error("Invalid number");
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        let text = &self.text[start..self.pos];
        // `1e999` overflows to +Infinity, which is what the spec's number
        // conversion produces too.
        Ok(Value::Number(text.parse::<f64>().unwrap_or(f64::NAN)))
    }

    fn parse_hex4(&mut self) -> Result<u32, RuntimeError> {
        let mut value = 0u32;
        for _ in 0..4 {
            match self.bump().and_then(|c| c.to_digit(16)) {
                Some(digit) => value = value * 16 + digit,
                None => return self.error("Invalid \\u escape"),
            }
        }
        Ok(value)
    }

    fn parse_string(&mut self) -> Result<String, RuntimeError> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return self.error("Unterminated string"),
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{8}'),
                    Some('f') => out.push('\u{c}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let unit = self.parse_hex4()?;
                        if (0xD800..0xDC00).contains(&unit) {
                            // Try to combine a surrogate pair; a lone lead
                            // surrogate becomes U+FFFD.
                            let resume = self.pos;
                            let mut code = None;
                            if self.peek() == Some('\\') {
                                self.bump();
                                if self.peek() == Some('u') {
                                    self.bump();
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..0xE000).contains(&low) {
                                        code = Some(0x1_0000 + ((unit - 0xD800) << 10) + (low - 0xDC00));
                                    } else {
                                        self.pos = resume;
                                    }
                                } else {
                                    self.pos = resume;
                                }
                            }
                            out.push(
                                code.and_then(char::from_u32)
                                    .unwrap_or('\u{FFFD}'),
                            );
                        } else if (0xDC00..0xE000).contains(&unit) {
                            out.push('\u{FFFD}');
                        } else {
                            out.push(char::from_u32(unit).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return self.error("Invalid escape"),
                },
                Some(c) if (c as u32) < 0x20 => {
                    return self.error("Invalid control character in string")
                }
                Some(c) => out.push(c),
            }
        }
    }
}


