//! Decimal arithmetic on the numbers of a quantity, which are texts of any length and never
//! floats (0006 §2).

/// The longest decimal Wikibase stores.
const MAX_DECIMAL: usize = 127;

/// A decimal number of any length: its digits, the last `scale` of them after the point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decimal {
    pub(crate) negative: bool,
    pub(crate) digits: Vec<u8>,
    pub(crate) scale: usize,
}

impl Decimal {
    /// Reads an unsigned number from the start of a text, and the power of ten after it:
    /// `12`, `12.5`, `.5`, `5.`, with `e3` or `x10^3`. Commas may group its whole part, as
    /// English groups it.
    pub(crate) fn read(s: &str) -> Option<(Self, i32, &str)> {
        let end = s
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | ',')))
            .unwrap_or(s.len());
        let (number, rest) = s.split_at(end);
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        // `12,5` and `1.234,5` are how other languages write a fraction. Wikibase reads them as
        // 125 and 1.2345: a number other than the one meant is worse than none.
        let grouped = whole.rsplit_once(',').is_none_or(|(before, last)| {
            !before.starts_with(',') && !before.is_empty() && last.len() == 3
        });
        if !grouped || fraction.contains(['.', ',']) {
            return None;
        }
        let digits: Vec<u8> = whole
            .bytes()
            .chain(fraction.bytes())
            .filter(u8::is_ascii_digit)
            .map(|b| b - b'0')
            .collect();
        if digits.is_empty() {
            return None;
        }
        let number = Self {
            negative: false,
            digits,
            scale: fraction.len(),
        };
        let marked = ["e", "E", "x10^"].iter().find_map(|m| rest.strip_prefix(m));
        let Some(exponent) = marked else {
            return Some((number, 0, rest));
        };
        let unsigned = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        let end = unsigned
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(unsigned.len());
        let sign = exponent.len() - unsigned.len();
        let power = exponent[..sign + end].parse().ok()?;
        Some((number, power, &unsigned[end..]))
    }

    /// Reads a number as Wikibase stores it, `+12.50`.
    pub(crate) fn stored(s: &str) -> Option<Self> {
        let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
        match Self::read(unsigned)? {
            (number, 0, "") => Some(Self {
                negative: s.starts_with('-'),
                ..number
            }),
            _ => None,
        }
    }

    /// How far another number is from this one, without a sign or a needless zero.
    pub(crate) fn distance(&self, other: &Self) -> Self {
        let mut d = other.plus(&Self {
            negative: !self.negative,
            ..self.clone()
        });
        d.negative = false;
        while d.scale > 0 && d.digits.last() == Some(&0) {
            d.digits.pop();
            d.scale -= 1;
        }
        d
    }

    /// Whether this number, signs aside, is larger than another.
    pub(crate) fn exceeds(&self, other: &Self) -> bool {
        let scale = self.scale.max(other.scale);
        let whole = self.digits.len().max(other.digits.len());
        self.aligned(whole, scale) > other.aligned(whole, scale)
    }

    /// The number times ten to the `n`.
    pub(crate) fn shifted(mut self, n: i32) -> Option<Self> {
        let by = usize::try_from(n.unsigned_abs()).ok()?;
        if by > MAX_DECIMAL {
            return None;
        }
        if n < 0 {
            self.scale += by;
        } else {
            for _ in self.scale..by {
                self.digits.push(0);
            }
            self.scale = self.scale.saturating_sub(by);
        }
        Some(self)
    }

    /// The digits with `scale` of them after the point, as many as `whole` before it.
    fn aligned(&self, whole: usize, scale: usize) -> Vec<u8> {
        let own = self.digits.len().saturating_sub(self.scale);
        let mut out = vec![0; whole.saturating_sub(own)];
        out.extend(vec![0; self.scale.saturating_sub(self.digits.len())]);
        out.extend(&self.digits);
        out.extend(vec![0; scale - self.scale]);
        out
    }

    /// The sum of two numbers.
    pub(crate) fn plus(&self, other: &Self) -> Self {
        let scale = self.scale.max(other.scale);
        let whole = |d: &Self| d.digits.len().saturating_sub(d.scale);
        // One place more than either has, for the carry.
        let whole = whole(self).max(whole(other)) + 1;
        let (a, b) = (self.aligned(whole, scale), other.aligned(whole, scale));
        let (negative, large, small) = if a >= b {
            (self.negative, a, b)
        } else {
            (other.negative, b, a)
        };
        let add = self.negative == other.negative;
        let mut digits = large;
        let mut carry = 0;
        for (d, s) in digits.iter_mut().zip(small).rev() {
            if add {
                let sum = *d + s + carry;
                (*d, carry) = (sum % 10, sum / 10);
            } else {
                let less = s + carry;
                (*d, carry) = if *d < less {
                    (*d + 10 - less, 1)
                } else {
                    (*d - less, 0)
                };
            }
        }
        Self {
            negative,
            digits,
            scale,
        }
    }

    /// The number as Wikibase stores it: `+12.50`, with its sign, and with no zero before
    /// its whole part but one.
    pub(crate) fn text(&self) -> Option<String> {
        let digits = self.aligned(1, self.scale);
        let (whole, fraction) = digits.split_at(digits.len() - self.scale);
        let text = |ds: &[u8]| ds.iter().map(|d| char::from(b'0' + d)).collect::<String>();
        let whole = text(whole);
        let whole = match whole.trim_start_matches('0') {
            "" => "0",
            w => w,
        };
        let sign = if self.negative && self.digits.iter().any(|d| *d > 0) {
            '-'
        } else {
            '+'
        };
        let mut out = format!("{sign}{whole}");
        if !fraction.is_empty() {
            out.push('.');
            out.push_str(&text(fraction));
        }
        (out.len() <= MAX_DECIMAL).then_some(out)
    }
}
