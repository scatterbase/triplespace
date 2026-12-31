//! Data values from the text a person or a program writes, as Wikibase's `wbparsevalue`
//! reads it (18 §2.3): times, quantities and coordinates, in English forms.
//!
//! The readings are Wikidata's, checked against a capture of its answers
//! (`docs/samples/wikidata/values.json`), except where its last resort, PHP's own date
//! parser, makes something up: `00:00` is not the month 0 of the year 0. A text that is not a
//! value is `None`, and says no more, as Wikibase says no more.

use crate::decimal::Decimal;
use crate::value::{GlobeCoordinate, Quantity, Time};

/// The proleptic Gregorian calendar, which every Wikibase names by Wikidata's IRI.
pub const GREGORIAN: &str = "http://www.wikidata.org/entity/Q1985727";
/// The proleptic Julian calendar, likewise.
pub const JULIAN: &str = "http://www.wikidata.org/entity/Q1985786";
/// Earth, likewise.
pub const EARTH: &str = "http://www.wikidata.org/entity/Q2";

/// The months in English, in order.
pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

// ---------------------------------------------------------------------------------------
// Times
// ---------------------------------------------------------------------------------------

/// What a caller fixes about a time, in place of what the text implies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimeOptions {
    /// The precision, 0 to 14.
    pub precision: Option<u8>,
    /// The calendar model's IRI: [`GREGORIAN`] or [`JULIAN`].
    pub calendar: Option<&'static str>,
}

/// The calendar a name or an IRI names.
#[must_use]
pub fn calendar(text: &str) -> Option<&'static str> {
    [("gregorian", GREGORIAN), ("julian", JULIAN)]
        .into_iter()
        .find(|(name, iri)| text.eq_ignore_ascii_case(name) || text == *iri)
        .map(|(_, iri)| iri)
}

/// A date as read, before its calendar is settled.
struct Date {
    negative: bool,
    /// The year's digits, without leading zeros.
    year: String,
    month: u8,
    day: u8,
    /// Hours, minutes and seconds.
    clock: [u8; 3],
    precision: u8,
}

impl Date {
    fn of(negative: bool, year: &str, month: u8, day: u8) -> Option<Self> {
        let year = digits(year, 16)?;
        if month > 12 || day > 31 || (month == 0 && day > 0) {
            return None;
        }
        let precision = match (month, day) {
            (0, _) => year_precision(&year),
            (_, 0) => 10,
            _ => 11,
        };
        Some(Self {
            negative,
            year,
            month,
            day,
            clock: [0; 3],
            precision,
        })
    }
}

/// A run of at most `most` digits without its leading zeros; `0` for zero.
fn digits(s: &str, most: usize) -> Option<String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let s = s.trim_start_matches('0');
    match s.len() {
        0 => Some("0".to_string()),
        n if n > most => None,
        _ => Some(s.to_string()),
    }
}

/// A year's precision: a year, unless it is past 4000 and round, when each zero it ends in
/// is a step coarser, to a gigayear.
fn year_precision(year: &str) -> u8 {
    if year.len() < 5 && year <= "4000" || year.len() < 4 {
        return 9;
    }
    let zeros = year.len() - year.trim_end_matches('0').len();
    9 - u8::try_from(zeros.min(9)).unwrap_or(9)
}

/// Takes an ending off a text, whatever its case, and the blanks before it.
fn strip_end<'a>(s: &'a str, end: &str) -> Option<&'a str> {
    let at = s.len().checked_sub(end.len())?;
    (s.is_char_boundary(at) && s[at..].eq_ignore_ascii_case(end)).then(|| s[..at].trim_end())
}

/// Takes the era off the end of a text: whether it is before the common era.
fn era(s: &str) -> (&str, Option<bool>) {
    const BEFORE: [&str; 4] = ["B.C.E.", "BCE", "B.C.", "BC"];
    const COMMON: [&str; 4] = ["C.E.", "CE", "A.D.", "AD"];
    for (ends, before) in [(BEFORE, true), (COMMON, false)] {
        for end in ends {
            // The eras before are tried first, since `BCE` ends in `CE`; and an era is a word of
            // its own, or follows a number.
            if let Some(rest) = strip_end(s, end)
                && s[..s.len() - end.len()]
                    .ends_with(|c: char| c.is_whitespace() || c.is_ascii_digit())
            {
                return (rest, Some(before));
            }
        }
    }
    (s, None)
}

/// The month a word names: its English name, that name's first three letters, or `Sept`.
fn month_named(word: &str) -> Option<u8> {
    let word = word.trim_end_matches('.');
    MONTHS
        .iter()
        .position(|m| {
            m.eq_ignore_ascii_case(word)
                || m[..3].eq_ignore_ascii_case(word)
                || (*m == "September" && word.eq_ignore_ascii_case("sept"))
        })
        .and_then(|i| u8::try_from(i + 1).ok())
}

/// A number of at most two digits.
fn small(s: &str) -> Option<u8> {
    (s.len() <= 2).then(|| s.parse().ok()).flatten()
}

/// A day of the month in words: `8`, `8.`, `8th`, `8,`.
fn day_word(s: &str) -> Option<u8> {
    let s = s.trim_end_matches([',', '.']);
    let s = ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|e| strip_end(s, e))
        .unwrap_or(s);
    small(s).filter(|d| *d > 0)
}

/// A decade, a century, a millennium or a count of years, in the forms Wikibase writes them:
/// `1980s`, `19. century`, `2. millennium`, `10,000 years`, `2 million years`.
fn coarse(s: &str) -> Option<(String, u8)> {
    if let Some(decade) = strip_end(s, "s")
        && let Some(year) = digits(decade, 16)
    {
        return Some((year, 8));
    }
    for (unit, zeros, precision) in [(". century", "00", 7), (". millennium", "000", 6)] {
        if let Some(n) = strip_end(s, unit) {
            return Some((format!("{}{zeros}", digits(n, 13)?), precision));
        }
    }
    let count = strip_end(s, "years")?;
    let (count, zeros) = [("million", "000000"), ("billion", "000000000")]
        .into_iter()
        .find_map(|(word, zeros)| strip_end(count, word).map(|c| (c, zeros)))
        .unwrap_or((count, ""));
    let year = format!("{}{zeros}", digits(&count.replace(',', ""), 16)?);
    // A count of years is a round number, whatever it ends in: ten thousand at the finest.
    let precision = year_precision(&year).min(5);
    Some((digits(&year, 16)?, precision))
}

/// A date in numbers: a year, a year and a month, or all three, in the orders Wikidata
/// reads them.
fn numeric(s: &str) -> Option<Date> {
    let (negative, signed, s) = match s.as_bytes().first()? {
        b'-' => (true, true, &s[1..]),
        b'+' => (false, true, &s[1..]),
        _ => (false, false, s),
    };
    let sep = s.chars().find(|c| !c.is_ascii_digit());
    let Some(sep) = sep else {
        return Date::of(negative, s, 0, 0);
    };
    if !matches!(sep, '-' | '/' | '.' | ' ') {
        return None;
    }
    let parts: Vec<&str> = s.split(sep).collect();
    // The year comes first where a sign says so, or where the first number is too long to
    // be anything else.
    let year_first = signed || parts[0].len() > 2;
    match (&parts[..], year_first) {
        ([year, month], true) => {
            Date::of(negative, year, small(month)?, 0).filter(|d| d.month > 0 || d.precision == 9)
        }
        ([month, year], false) if year.len() > 2 => {
            Date::of(false, year, small(month)?, 0).filter(|d| d.month > 0)
        }
        ([year, a, b], true) => {
            let (month, day) = month_and_day(small(a)?, small(b)?);
            Date::of(negative, year, month, day)
        }
        ([a, b, year], false) => {
            let (a, b) = (small(a)?, small(b)?);
            // `8/2/1994` is the American order, and `8.2.1994` or `8-2-1994` is not.
            let (month, day) = if sep == '/' {
                month_and_day(a, b)
            } else {
                month_and_day(b, a)
            };
            Date::of(false, year, month, day).filter(|d| d.day > 0)
        }
        _ => None,
    }
}

/// A month and a day in the order written, or in the other where only that is a date.
fn month_and_day(month: u8, day: u8) -> (u8, u8) {
    if month > 12 && (1..=12).contains(&day) {
        (day, month)
    } else {
        (month, day)
    }
}

/// A date with its month in words: `8 February 1994`, `February 8, 1994`, `February 1994`,
/// `1994 Feb`.
fn worded(s: &str) -> Option<Date> {
    let words: Vec<&str> = s.split_whitespace().collect();
    match words[..] {
        [a, b] => {
            let (month, year) = month_named(a)
                .map(|m| (m, b))
                .or_else(|| month_named(b).map(|m| (m, a)))?;
            Date::of(false, year, month, 0)
        }
        [a, b, year] => {
            let (month, day) = month_named(b)
                .map(|m| (m, a))
                .or_else(|| month_named(a).map(|m| (m, b)))?;
            Date::of(false, year, month, day_word(day)?)
        }
        _ => None,
    }
}

/// A date and the time of day after it, `1994-02-08T12:30:00Z` or `1994-02-08 12:30`: the
/// precision is that of the last part that is not zero.
fn with_clock(s: &str) -> Option<Date> {
    let (date, clock) = s.split_once(['T', ' '])?;
    let clock = clock.strip_suffix('Z').unwrap_or(clock);
    let mut parts = [0u8; 3];
    let written: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&written.len()) {
        return None;
    }
    for (slot, text) in parts.iter_mut().zip(&written) {
        *slot = small(text)?;
    }
    if parts[0] > 23 || parts[1] > 59 || parts[2] > 59 {
        return None;
    }
    let mut date = numeric(date)?;
    if let Some(last) = parts.iter().rposition(|p| *p > 0) {
        if date.day == 0 {
            return None;
        }
        date.clock = parts;
        date.precision = 12 + u8::try_from(last).ok()?;
    }
    Some(date)
}

/// A time from its text; `None` where it is not one.
///
/// A date up to the end of 1582 is in the Julian calendar and a later one in the Gregorian,
/// unless the text (`1500-03-01 Gregorian`) or `options` names one.
#[must_use]
pub fn time(text: &str, options: &TimeOptions) -> Option<Time> {
    let text = text.trim();
    let mut named = None;
    let mut body = text;
    for name in ["Gregorian", "Julian"] {
        for end in [format!("({name})"), format!(" {name}")] {
            if let Some(rest) = strip_end(text, &end) {
                named = calendar(name);
                body = rest;
            }
        }
    }
    let (rest, before) = era(body);
    let mut date = if let Some((year, precision)) = coarse(rest) {
        Date {
            precision,
            ..Date::of(false, &year, 0, 0)?
        }
    } else {
        numeric(rest)
            .or_else(|| worded(rest))
            .or_else(|| with_clock(rest))?
    };
    if let Some(before) = before {
        // One or the other: `-44 BC` says it twice.
        if rest.starts_with(['-', '+']) {
            return None;
        }
        date.negative = before;
    }
    let model = options.calendar.or(named).unwrap_or(
        if date.negative || date.year.len() < 4 || (date.year.len() == 4 && *date.year <= *"1582") {
            JULIAN
        } else {
            GREGORIAN
        },
    );
    let sign = if date.negative && date.year != "0" {
        '-'
    } else {
        '+'
    };
    let [h, m, s] = date.clock;
    Some(Time {
        time: format!(
            "{sign}{:0>4}-{:02}-{:02}T{h:02}:{m:02}:{s:02}Z",
            date.year, date.month, date.day
        ),
        timezone: 0,
        before: 0,
        after: 0,
        precision: options.precision.unwrap_or(date.precision),
        calendarmodel: model.to_string(),
    })
}

// ---------------------------------------------------------------------------------------
// Quantities
// ---------------------------------------------------------------------------------------

/// A quantity from its text, in the unit given (`1` for none); `None` where it is not one.
///
/// `12`, `-1,234.5`, `1.5e3`; `12±0.5`, `12+-0.5` or `12+/-0.5` with bounds that far either
/// side; `12!` for exactly 12; `12~` for a bound of half the last digit written.
#[must_use]
pub fn quantity(text: &str, unit: &str) -> Option<Quantity> {
    let text = text.trim().replace('\u{2212}', "-");
    let (negative, body) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, &text[..]),
    };
    let (written, power, rest) = Decimal::read(body)?;
    let amount = Decimal {
        negative,
        ..written.clone().shifted(power)?
    };
    let rest = rest.trim_start();
    let margin = match rest {
        "" => None,
        "!" => Some(Decimal {
            negative: false,
            digits: vec![0],
            scale: 0,
        }),
        // Half of the last digit written: of the `5` in `1.5e3~`, and so 50.
        "~" => Some(
            Decimal {
                negative: false,
                digits: vec![5],
                scale: written.scale + 1,
            }
            .shifted(power)?,
        ),
        _ => {
            let margin = ["\u{b1}", "+/-", "+-"]
                .iter()
                .find_map(|m| rest.strip_prefix(m))?;
            let (margin, power, rest) = Decimal::read(margin.trim_start())?;
            if !rest.is_empty() {
                return None;
            }
            Some(margin.shifted(power)?)
        }
    };
    let bound = |negative: bool| {
        margin
            .clone()
            .map(|m| amount.plus(&Decimal { negative, ..m }).text())
    };
    let (upper, lower) = (bound(false), bound(true));
    if matches!(upper, Some(None)) || matches!(lower, Some(None)) {
        return None;
    }
    Some(Quantity {
        amount: amount.text()?,
        unit: unit.to_string(),
        upper_bound: upper.flatten(),
        lower_bound: lower.flatten(),
    })
}

// ---------------------------------------------------------------------------------------
// Coordinates
// ---------------------------------------------------------------------------------------

/// One of a coordinate's two angles, and the precision its text implies.
struct Angle {
    degrees: f64,
    precision: f64,
}

/// Ten to the minus `n`, as its literal is read.
fn tenth(n: usize) -> f64 {
    format!("1e-{n}").parse().unwrap_or(1.0)
}

/// How many decimals a number has, once rounded to `most` of them.
fn decimals(value: f64, most: usize) -> usize {
    let text = format!("{value:.most$}");
    text.trim_end_matches('0')
        .split_once('.')
        .map_or(0, |(_, f)| f.len())
}

/// Blanks off the start.
fn skip(s: &mut &str) {
    *s = s.trim_start();
}

/// Takes one of some marks off the start of a text.
fn take(s: &mut &str, marks: &[&str]) -> bool {
    skip(s);
    for m in marks {
        if let Some(rest) = s.strip_prefix(m) {
            *s = rest;
            return true;
        }
    }
    false
}

/// Takes a hemisphere's letter off the start: whether it is the negative one.
fn hemisphere(s: &mut &str, letters: [&str; 2]) -> Option<bool> {
    for (letter, negative) in [(letters[0], false), (letters[1], true)] {
        if take(s, &[letter, letter.to_ascii_lowercase().as_str()]) {
            return Some(negative);
        }
    }
    None
}

/// Takes an unsigned number off the start.
fn number(s: &mut &str) -> Option<f64> {
    skip(s);
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (n, rest) = s.split_at(end);
    if !n.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let n = n.parse().ok()?;
    *s = rest;
    Some(n)
}

/// Reads one angle off the start: decimal degrees, or degrees and minutes, or those and
/// seconds, with a sign or a hemisphere's letter on either side.
fn angle(s: &mut &str, letters: [&str; 2]) -> Option<Angle> {
    const SECOND: [&str; 3] = ["\"", "\u{2033}", "''"];
    const MINUTE: [&str; 2] = ["'", "\u{2032}"];
    let mut half = hemisphere(s, letters);
    let sign = if take(s, &["-", "\u{2212}"]) {
        Some(true)
    } else {
        take(s, &["+"]).then_some(false)
    };
    let mut value = number(s)?;
    let mut precision = tenth(decimals(value, 8));
    if take(s, &["\u{b0}"]) {
        // What follows is this angle's minutes only where a mark says so.
        let mut ahead = *s;
        if let Some(minutes) = number(&mut ahead)
            && take(&mut ahead, &MINUTE)
        {
            if value.fract() > 0.0 || minutes >= 60.0 {
                return None;
            }
            *s = ahead;
            let mut seconds = 0.0;
            let mut fine = minutes.fract() > 0.0;
            if let Some(n) = number(&mut ahead)
                && take(&mut ahead, &SECOND)
            {
                if fine || n >= 60.0 {
                    return None;
                }
                *s = ahead;
                (seconds, fine) = (n, true);
            }
            value += minutes / 60.0 + seconds / 3600.0;
            precision = if fine {
                tenth(decimals(value * 3600.0, 4)) / 3600.0
            } else {
                1.0 / 60.0
            };
        }
    }
    if half.is_none() {
        half = hemisphere(s, letters);
    }
    // A sign or a letter, not both.
    if sign.is_some() && half.is_some() {
        return None;
    }
    let negative = sign.or(half).unwrap_or(false) && value > 0.0;
    (value <= 360.0).then_some(Angle {
        degrees: if negative { -value } else { value },
        precision,
    })
}

/// A coordinate from its text; `None` where it is not one.
///
/// The latitude comes first: `45.5, -122.6`, `45.5 N, 122.6 W`, `45°30'N 122°36'W`,
/// `45° 30' 15.5" N, 122° 36' 20" W`. `precision` in degrees replaces the one the text
/// implies, the finer of its two angles', and `globe` Earth.
#[must_use]
pub fn coordinate(
    text: &str,
    precision: Option<f64>,
    globe: Option<&str>,
) -> Option<GlobeCoordinate> {
    let mut rest = text;
    let latitude = angle(&mut rest, ["N", "S"])?;
    take(&mut rest, &[","]);
    let longitude = angle(&mut rest, ["E", "W"])?;
    if !rest.trim().is_empty() {
        return None;
    }
    Some(GlobeCoordinate {
        latitude: latitude.degrees,
        longitude: longitude.degrees,
        altitude: None,
        precision: Some(precision.unwrap_or(latitude.precision.min(longitude.precision))),
        globe: globe.unwrap_or(EARTH).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amounts(text: &str) -> Option<String> {
        let q = quantity(text, "1")?;
        Some(match (q.upper_bound, q.lower_bound) {
            (Some(up), Some(low)) => format!("{} {up} {low}", q.amount),
            _ => q.amount,
        })
    }

    // 18 §2.3
    #[test]
    fn bounds_are_worked_out_in_decimals() {
        for (text, want) in [
            ("12~", "+12 +12.5 +11.5"),
            ("1.5e3~", "+1500 +1550 +1450"),
            ("0.1+-0.2", "+0.1 +0.3 -0.1"),
            ("-1+-0.5", "-1 -0.5 -1.5"),
            ("-1+-1", "-1 +0 -2"),
            ("999+-1", "+999 +1000 +998"),
            ("1e-3+-1e-4", "+0.001 +0.0011 +0.0009"),
            ("1,23,456", "+123456"),
        ] {
            assert_eq!(amounts(text).as_deref(), Some(want), "{text}");
        }
        for text in [
            "12,5",
            "1,23",
            ",123",
            "1.234,5",
            "1.2.3",
            "1e999999999999",
            "1e200",
            "",
            "-",
        ] {
            assert_eq!(amounts(text), None, "{text}");
        }
    }

    // 18 §2.3: nothing a client sends makes a reader panic, whatever its bytes.
    #[test]
    fn odd_texts_are_refused_and_not_a_panic() {
        for text in [
            "é",
            "+é",
            "-",
            "1é",
            "1 é 2",
            "ébc",
            "8 é 1994",
            "BC",
            "s",
            "years",
            "é BC",
            "1-é-2",
            "\u{2212}",
            "45\u{b0}é",
            "N",
            "1e",
            "1x10^",
            "99999999999999999999",
            "T",
            "1994T1:é",
            ". century",
            "million years",
            "1994-",
            "--",
            "1--1",
            "/",
            "8//1994",
        ] {
            assert_eq!(time(text, &TimeOptions::default()), None, "{text}");
            assert_eq!(
                quantity(text, "1").is_some(),
                text == "99999999999999999999",
                "{text}"
            );
            assert_eq!(coordinate(text, None, None), None, "{text}");
        }
    }
}
