//! RegExp flag state (ES 22.2.1).
//!
//! Flags are a small, closed set. Keeping them as a bit set instead of a
//! string makes the observable order (`gimsuy`) a property of the type rather
//! than of whichever constructor happened to receive the flags. It also keeps
//! duplicate and unknown flags out of the object model: both are early
//! errors, not strings to be normalised after the fact.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RegExpFlags(u8);

impl RegExpFlags {
    const GLOBAL: u8 = 1 << 0;
    const IGNORE_CASE: u8 = 1 << 1;
    const MULTILINE: u8 = 1 << 2;
    const DOT_ALL: u8 = 1 << 3;
    const UNICODE: u8 = 1 << 4;
    const STICKY: u8 = 1 << 5;

    /// Parse and validate a flags string.
    ///
    /// ES2015 defines `g`, `i`, `m`, `u` and `y`. The engine also implements
    /// the later `s` flag, but later-edition features are not part of the
    /// conformance denominator. The unsupported `d` / `v` flags are rejected
    /// instead of being accepted without their semantics.
    pub(crate) fn parse(flags: &str) -> Result<Self, String> {
        let mut bits = 0u8;
        for flag in flags.chars() {
            let bit = match flag {
                'g' => Self::GLOBAL,
                'i' => Self::IGNORE_CASE,
                'm' => Self::MULTILINE,
                's' => Self::DOT_ALL,
                'u' => Self::UNICODE,
                'y' => Self::STICKY,
                _ => {
                    return Err(format!("Invalid regular expression flags: {flags}"));
                }
            };
            if bits & bit != 0 {
                return Err(format!("Invalid regular expression flags: {flags}"));
            }
            bits |= bit;
        }
        Ok(Self(bits))
    }

    /// The canonical observable order used by `RegExp.prototype.flags`.
    pub(crate) fn as_str(self) -> String {
        let mut flags = String::with_capacity(6);
        for (bit, name) in [
            (Self::GLOBAL, 'g'),
            (Self::IGNORE_CASE, 'i'),
            (Self::MULTILINE, 'm'),
            (Self::DOT_ALL, 's'),
            (Self::UNICODE, 'u'),
            (Self::STICKY, 'y'),
        ] {
            if self.has(bit) {
                flags.push(name);
            }
        }
        flags
    }

    pub(crate) fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }

    pub(crate) fn global(self) -> bool {
        self.has(Self::GLOBAL)
    }

    pub(crate) fn ignore_case(self) -> bool {
        self.has(Self::IGNORE_CASE)
    }

    pub(crate) fn multiline(self) -> bool {
        self.has(Self::MULTILINE)
    }

    pub(crate) fn dot_all(self) -> bool {
        self.has(Self::DOT_ALL)
    }

    pub(crate) fn unicode(self) -> bool {
        self.has(Self::UNICODE)
    }

    pub(crate) fn sticky(self) -> bool {
        self.has(Self::STICKY)
    }
}

#[cfg(test)]
mod tests {
    use super::RegExpFlags;

    #[test]
    fn flags_have_canonical_observable_order() {
        assert_eq!(RegExpFlags::parse("yugmi").unwrap().as_str(), "gimuy");
        assert_eq!(RegExpFlags::parse("s").unwrap().as_str(), "s");
        assert_eq!(RegExpFlags::parse("").unwrap().as_str(), "");
    }

    #[test]
    fn duplicate_and_unknown_flags_are_early_errors() {
        assert!(RegExpFlags::parse("gg").is_err());
        assert!(RegExpFlags::parse("q").is_err());
        assert!(RegExpFlags::parse("d").is_err());
        assert!(RegExpFlags::parse("v").is_err());
    }
}
