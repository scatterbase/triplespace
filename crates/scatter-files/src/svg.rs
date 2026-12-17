//! The SVG check (0039 §5 check 3): an XML parse that refuses what a browser would run or
//! fetch.

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// Why an SVG is refused, with MediaWiki's error code for each kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgRefusal {
    /// It would run script: a `script` element, an event-handler attribute, a
    /// `javascript:` URL. `uploaded-script-svg`.
    Script(String),
    /// It is not safe to serve for another reason: not well-formed UTF-8 XML, entity
    /// declarations, an external reference, `foreignObject`. `uploaded-hostile-svg`.
    Hostile(String),
}

impl SvgRefusal {
    /// MediaWiki's error code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            SvgRefusal::Script(_) => "uploaded-script-svg",
            SvgRefusal::Hostile(_) => "uploaded-hostile-svg",
        }
    }

    /// What was found.
    #[must_use]
    pub fn found(&self) -> &str {
        match self {
            SvgRefusal::Script(s) | SvgRefusal::Hostile(s) => s,
        }
    }
}

fn hostile(what: impl Into<String>) -> SvgRefusal {
    SvgRefusal::Hostile(what.into())
}

fn script(what: impl Into<String>) -> SvgRefusal {
    SvgRefusal::Script(what.into())
}

/// An element's or attribute's name without its namespace prefix, in lower case.
fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_lowercase()
}

/// The root element, if the bytes are well-formed XML up to it.
fn root(bytes: &[u8]) -> Option<BytesStart<'_>> {
    let mut reader = Reader::from_reader(bytes);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) | Event::Empty(e) => return Some(e),
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// Whether the bytes are XML whose root element is `svg`: how the type is detected.
pub(crate) fn root_is_svg(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
        && root(bytes).is_some_and(|e| local(e.name().into_inner()) == "svg")
}

/// A length in user units: a bare number or one in `px`. Any other unit has no pixel size.
fn length(value: &str) -> Option<f64> {
    let v = value.trim();
    let v = v.strip_suffix("px").unwrap_or(v).trim();
    v.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0)
}

/// The size the root element states: `width` and `height` in user units, or else the
/// `viewBox`'s. Rounded up to whole pixels.
pub(crate) fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    let root = root(bytes)?;
    let (mut width, mut height, mut view) = (None, None, None);
    for attr in root.attributes().flatten() {
        let value = attr.value.to_string();
        match local(attr.key.into_inner()).as_str() {
            "width" => width = length(&value),
            "height" => height = length(&value),
            "viewbox" => {
                let n: Vec<f64> = value
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|p| !p.is_empty())
                    .filter_map(|p| p.parse().ok())
                    .collect();
                if let [_, _, w, h] = n[..] {
                    view = Some((w, h));
                }
            }
            _ => {}
        }
    }
    let (w, h) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        _ => view?,
    };
    let px = |n: f64| {
        let n = n.ceil();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        (n >= 1.0 && n <= f64::from(u32::MAX)).then_some(n as u32)
    };
    Some((px(w)?, px(h)?))
}

/// A value as a browser reads a URL scheme from it: without whitespace and control
/// characters, in lower case.
fn squeezed(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Checks CSS, in a `style` element or attribute or any presentation attribute: every
/// `url()` must point inside the document, and nothing may import or compute.
fn check_css(css: &str) -> Result<(), SvgRefusal> {
    let css = squeezed(css);
    if css.contains("javascript:") || css.contains("vbscript:") || css.contains("expression(") {
        return Err(script("script in a style"));
    }
    if css.contains("@import") || css.contains('\\') {
        return Err(hostile("an import or an escape in a style"));
    }
    let mut rest = css.as_str();
    while let Some(at) = rest.find("url(") {
        rest = &rest[at + 4..];
        let target = rest.trim_start_matches(['"', '\'']);
        if !target.starts_with('#') {
            return Err(hostile("a style that fetches an external resource"));
        }
    }
    Ok(())
}

/// Whether a `data:` URL is a raster image, the only kind a reference may embed.
fn raster_data(url: &str) -> bool {
    ["png", "jpeg", "jpg", "gif", "webp"].iter().any(|t| {
        url.strip_prefix("data:image/")
            .is_some_and(|r| r.starts_with(t))
    })
}

fn check_element(e: &BytesStart<'_>) -> Result<(), SvgRefusal> {
    let name = local(e.name().into_inner());
    match name.as_str() {
        "script" | "handler" => return Err(script(format!("a `{name}` element"))),
        "foreignobject" | "iframe" | "object" | "embed" | "meta" | "link" => {
            return Err(hostile(format!("a `{name}` element")));
        }
        _ => {}
    }
    let animates = matches!(
        name.as_str(),
        "set" | "animate" | "animatetransform" | "animatemotion" | "animatecolor"
    );
    for attr in e.attributes() {
        let attr = attr.map_err(|_| hostile("a malformed attribute"))?;
        let key = local(attr.key.into_inner());
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|_| hostile("an entity the document does not define"))?;
        let url = squeezed(&value);
        if key.starts_with("on") {
            return Err(script(format!("the event handler `{key}`")));
        }
        if url.contains("javascript:") || url.contains("vbscript:") {
            return Err(script(format!("a script URL in `{key}`")));
        }
        match key.as_str() {
            "href" | "src" => {
                let link =
                    name == "a" && (url.starts_with("https://") || url.starts_with("http://"));
                if !(url.starts_with('#') || raster_data(&url) || link) {
                    return Err(hostile(format!("an external reference in `{key}`")));
                }
            }
            "attributename" if animates && (url == "href" || url.ends_with(":href")) => {
                return Err(hostile("an animation that rewrites a link"));
            }
            "base" => return Err(hostile("an `xml:base`")),
            _ => {}
        }
        if key == "style" || url.contains("url(") {
            check_css(&value)?;
        }
    }
    Ok(())
}

/// Checks an SVG's whole text. It must be well-formed UTF-8 XML with an `svg` root, and
/// hold no script (`script` elements, event-handler attributes, `javascript:` URLs), no
/// entity declarations, no stylesheet instruction, no `foreignObject` or embedded
/// document, and no reference outside itself other than a raster `data:` image and an
/// `http` or `https` link on an `a` element.
pub fn check_svg(bytes: &[u8]) -> Result<(), SvgRefusal> {
    if std::str::from_utf8(bytes).is_err() {
        return Err(hostile("an encoding other than UTF-8"));
    }
    let mut reader = Reader::from_reader(bytes);
    let mut depth = 0usize;
    let mut seen_root = false;
    let mut style_depth = None;
    // A `style` element's text, gathered whole: a comment or a section boundary inside
    // it must not hide a `url(` from the check.
    let mut style_text = String::new();
    loop {
        let event = reader
            .read_event()
            .map_err(|_| hostile("XML that is not well-formed"))?;
        match event {
            Event::Start(e) | Event::Empty(e) if !seen_root => {
                if local(e.name().into_inner()) != "svg" {
                    return Err(hostile("a root element that is not `svg`"));
                }
                seen_root = true;
                check_element(&e)?;
                depth = 1;
            }
            Event::Start(e) => {
                check_element(&e)?;
                depth += 1;
                if local(e.name().into_inner()) == "style" {
                    style_depth = Some(depth);
                }
            }
            Event::Empty(e) => check_element(&e)?,
            Event::End(_) => {
                if style_depth == Some(depth) {
                    style_depth = None;
                    check_css(&style_text)?;
                    style_text.clear();
                }
                depth = depth.saturating_sub(1);
            }
            Event::Text(t) if style_depth.is_some() => {
                style_text.push_str(AsRef::<str>::as_ref(&t));
            }
            Event::CData(t) if style_depth.is_some() => {
                style_text.push_str(AsRef::<str>::as_ref(&t));
            }
            Event::GeneralRef(_) if style_depth.is_some() => {
                return Err(hostile("a character or entity reference in a style"));
            }
            Event::DocType(t) => {
                let text = AsRef::<str>::as_ref(&t).to_lowercase();
                if text.contains('[') || text.contains("<!entity") {
                    return Err(hostile("declarations in the document type"));
                }
            }
            Event::PI(_) => return Err(hostile("a processing instruction")),
            Event::Eof => break,
            _ => {}
        }
    }
    if !seen_root {
        return Err(hostile("no root element"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(body: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="120" height="60px" viewBox="0 0 240 120">{body}</svg>"#
        )
        .into_bytes()
    }

    #[test]
    fn an_ordinary_drawing_passes() {
        let ok = svg(
            r##"<defs><linearGradient id="g"><stop offset="0" style="stop-color:#fff"/></linearGradient></defs>
            <style>.a { fill: url(#g); }</style>
            <rect class="a" width="10" height="10" fill="url(#g)"/>
            <use xlink:href="#g"/><a href="https://example.org/"><text>link</text></a>
            <image href="data:image/png;base64,AAAA"/>"##,
        );
        assert_eq!(check_svg(&ok), Ok(()));
        assert!(root_is_svg(&ok));
        assert_eq!(size(&ok), Some((120, 60)));
    }

    #[test]
    fn the_size_falls_back_to_the_view_box() {
        let s = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" viewBox="0 0 30.5 20"/>"#;
        assert_eq!(size(s), Some((31, 20)));
        assert_eq!(size(br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#), None);
    }

    // 0039 §5 check 3: scripts, event handlers and `javascript:` are `uploaded-script-svg`.
    #[test]
    fn script_is_refused() {
        for body in [
            "<script>alert(1)</script>",
            "<svg:script xmlns:svg='http://www.w3.org/2000/svg'/>",
            r#"<rect onload="alert(1)"/>"#,
            r#"<rect ONCLICK="alert(1)"/>"#,
            r#"<a href="javascript:alert(1)"><text>x</text></a>"#,
            r#"<a href=" java&#x73;cript:alert(1)"><text>x</text></a>"#,
            "<a href=\"java\tscript:alert(1)\"><text>x</text></a>",
            r#"<rect style="width: expression(alert(1))"/>"#,
        ] {
            let r = check_svg(&svg(body)).unwrap_err();
            assert_eq!(r.code(), "uploaded-script-svg", "{body}: {}", r.found());
        }
    }

    // 0039 §5 check 3: external references, `foreignObject` and entity declarations are
    // `uploaded-hostile-svg`.
    #[test]
    fn hostile_content_is_refused() {
        for body in [
            "<foreignObject><body xmlns='http://www.w3.org/1999/xhtml'/></foreignObject>",
            r#"<image href="https://example.org/a.png"/>"#,
            r#"<use xlink:href="other.svg#a"/>"#,
            r#"<image href="data:image/svg+xml;base64,AAAA"/>"#,
            r#"<image href="data:text/html,x"/>"#,
            r#"<rect fill="url(https://example.org/a.svg#g)"/>"#,
            "<style>@import 'https://example.org/a.css';</style>",
            "<style><![CDATA[ .a { background: url( 'http://example.org/x' ) } ]]></style>",
            "<style>.a { background: u<!-- -->rl(http://example.org/x) }</style>",
            "<style>.a { background: ur&#x6c;(http://example.org/x) }</style>",
            r##"<a href="#a"><set attributeName="xlink:href" to="https://example.org/"/></a>"##,
            "<iframe/>",
        ] {
            let r = check_svg(&svg(body)).unwrap_err();
            assert_eq!(r.code(), "uploaded-hostile-svg", "{body}: {}", r.found());
        }
    }

    #[test]
    fn declarations_and_instructions_are_refused() {
        let entity = br#"<!DOCTYPE svg [ <!ENTITY x "y"> ]><svg xmlns="http://www.w3.org/2000/svg">&x;</svg>"#;
        assert_eq!(
            check_svg(entity).unwrap_err().code(),
            "uploaded-hostile-svg"
        );
        let sheet = br#"<?xml-stylesheet href="a.css"?><svg xmlns="http://www.w3.org/2000/svg"/>"#;
        assert_eq!(check_svg(sheet).unwrap_err().code(), "uploaded-hostile-svg");
        let plain = br#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg"/>"#;
        assert_eq!(check_svg(plain), Ok(()));
    }

    #[test]
    fn what_is_not_an_svg_is_refused() {
        assert!(check_svg(b"<html><body/></html>").is_err());
        assert!(check_svg(b"<svg><rect></svg>").is_err());
        assert!(check_svg(b"").is_err());
        assert!(check_svg(b"\xff\xfe<\0s\0v\0g\0/\0>\0").is_err());
        assert!(!root_is_svg(b"<html/>"));
        assert!(!root_is_svg(b"not xml"));
    }
}
