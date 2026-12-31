//! Data values as text, as Wikibase's `wbformatvalue` writes them (18 §2.3): times, amounts and
//! coordinates, in English forms, which [`crate::parse`] reads back.

use crate::decimal::Decimal;
use crate::parse::{GREGORIAN, JULIAN, MONTHS};
use crate::value::{GlobeCoordinate, Quantity, Time};

/// A time to its precision: `14 March 1879`, `44 BCE`, `1980s`, `19. century`, `2 million years
/// BCE`. One finer than a day, or one whose string cannot be read, is its string.
#[must_use]
pub fn time(t: &Time) -> String {
    date(t).unwrap_or_else(|| t.time.clone())
}

fn date(t: &Time) -> Option<String> {
    let before = t.time.starts_with('-');
    let mut parts = t.time.get(1..)?.split('T').next()?.split('-');
    let year: u64 = parts.next()?.parse().ok()?;
    let month: usize = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    let month = month.checked_sub(1).and_then(|m| MONTHS.get(m));
    let text = match (t.precision, month) {
        (12.., _) => return None,
        (11, Some(month)) if day > 0 => format!("{day} {month} {year}"),
        (10 | 11, Some(month)) => format!("{month} {year}"),
        (9..=11, _) => year.to_string(),
        (8, _) => format!("{}s", year - year % 10),
        (7, _) => format!("{}. century", year.div_ceil(100)),
        (6, _) => format!("{}. millennium", year.div_ceil(1000)),
        (p, _) => {
            let step = 10u64.pow(u32::from(9 - p));
            let years = (year + step / 2) / step * step;
            let count = match p {
                0 => format!("{} billion", years / 1_000_000_000),
                1..=3 => format!("{} million", years / 1_000_000),
                _ => years.to_string(),
            };
            format!("{count} years{}", if before { "" } else { " CE" })
        }
    };
    Some(if before { format!("{text} BCE") } else { text })
}

/// A number with its whole part in groups of three, and a minus sign that is one: `1,234.50`,
/// `\u{2212}12`.
fn grouped(number: &str) -> String {
    let (sign, unsigned) = match number.strip_prefix('-') {
        Some(rest) => ("\u{2212}", rest),
        None => ("", number.strip_prefix('+').unwrap_or(number)),
    };
    let (whole, fraction) = unsigned
        .find('.')
        .map_or((unsigned, ""), |at| unsigned.split_at(at));
    let mut out = sign.to_string();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(fraction);
    out
}

/// A quantity's number, without its unit: `1,234.5`, or `1,234.5\u{b1}0.5` where it has bounds,
/// by the one further off. An amount that cannot be read is given as it is.
#[must_use]
pub fn amount(q: &Quantity) -> String {
    let Some(amount) = Decimal::stored(&q.amount) else {
        return q.amount.clone();
    };
    let margin = [&q.upper_bound, &q.lower_bound]
        .into_iter()
        .flatten()
        .filter_map(|b| Decimal::stored(b))
        .map(|b| amount.distance(&b))
        .reduce(|a, b| if a.exceeds(&b) { a } else { b })
        .and_then(|m| m.text());
    match margin {
        Some(margin) => format!("{}\u{b1}{}", grouped(&q.amount), grouped(&margin)),
        None => grouped(&q.amount),
    }
}

/// A coordinate in degrees, minutes and seconds, as fine as its precision, a second where it
/// has none: `45\u{b0}30'44.3"N, 122\u{b0}36'44.3"W`.
#[must_use]
pub fn coordinate(g: &GlobeCoordinate) -> String {
    let precision = g
        .precision
        .filter(|p| p.is_finite() && *p > 0.0)
        .unwrap_or(1.0 / 3600.0);
    format!(
        "{}, {}",
        angle(g.latitude, precision, ['N', 'S']),
        angle(g.longitude, precision, ['E', 'W'])
    )
}

fn angle(value: f64, precision: f64, [positive, negative]: [char; 2]) -> String {
    let half = if value < 0.0 { negative } else { positive };
    let value = (value.abs() / precision).round() * precision;
    if precision >= 1.0 {
        return format!("{value:.0}\u{b0}{half}");
    }
    if precision >= 1.0 / 60.0 - 1e-12 {
        let minutes = (value * 60.0).round();
        return format!(
            "{}\u{b0}{}'{half}",
            (minutes / 60.0).floor(),
            minutes % 60.0
        );
    }
    // As many decimals of a second as the precision has, up to nine.
    let places = (0..9)
        .find(|n| precision * 3600.0 * 10f64.powi(*n) >= 1.0 - 1e-9)
        .unwrap_or(9);
    let scale = 10f64.powi(places);
    let units = (value * 3600.0 * scale).round();
    let minutes = (units / (60.0 * scale)).floor();
    let seconds = (units - minutes * 60.0 * scale) / scale;
    format!(
        "{}\u{b0}{}'{seconds:.*}\"{half}",
        (minutes / 60.0).floor(),
        minutes % 60.0,
        usize::try_from(places).unwrap_or(0),
    )
}

/// The calendar a time has to be shown with, where its date alone would mislead: one that is
/// not the usual one for its year, or a day or a month of the centuries when both were in use.
#[must_use]
pub fn calendar_to_show(t: &Time) -> Option<&'static str> {
    if t.precision < 9 {
        return None;
    }
    let name = calendar_name(t)?;
    let year = t.time.get(1..)?.split('-').next()?.parse::<u64>().ok()?;
    let before = t.time.starts_with('-');
    let usual = if before || year <= 1582 {
        "Julian"
    } else {
        "Gregorian"
    };
    let both = !before && (1581..1930).contains(&year);
    (name != usual || (t.precision > 9 && both)).then_some(name)
}

/// The name of a time's calendar, where it is one of Wikibase's two.
#[must_use]
pub fn calendar_name(t: &Time) -> Option<&'static str> {
    match t.calendarmodel.as_str() {
        GREGORIAN => Some("Gregorian"),
        JULIAN => Some("Julian"),
        _ => None,
    }
}
