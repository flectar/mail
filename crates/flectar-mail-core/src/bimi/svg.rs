//! Which logos are drawn. A mark certificate holds its logo in SVG Tiny
//! Portable/Secure, a profile without scripts, links, pictures or anything
//! else from outside the file (draft-svg-tiny-ps-abrotman). The authority
//! checked that, and it is checked again here before anything draws it. A
//! logo that needs what the app wouldn't draw, such as text in a font of its
//! own, isn't shown rather than shown wrong.

use quick_xml::{
    Reader, Writer, XmlVersion,
    events::{BytesStart, Event},
};

/// Twice what the profile asks for.
pub const MAX_BYTES: usize = 64 * 1024;
/// What may be drawn in all, where every copy counts as the whole file.
const MAX_DRAWN_BYTES: usize = 2 * MAX_BYTES;
const MAX_DRAWN_ELEMENTS: usize = 2_000;
/// Of gradients, which are worked out anew for each shape.
const MAX_STOPS: usize = 100;
const MAX_DEPTH: usize = 32;

const SVG: &str = "http://www.w3.org/2000/svg";

/// The part of `svg` that is drawn, when all of it is allowed. Nothing that
/// wasn't checked is in it: what a program noted down about the file is left
/// out, where a style sheet would still count for the whole logo.
pub(super) fn drawable(svg: &str) -> Option<String> {
    if svg.len() > MAX_BYTES {
        return None;
    }
    let mut reader = Reader::from_str(svg);
    let mut checked = Writer::new(Vec::with_capacity(svg.len()));
    // The open elements, each with whether a copy can include it.
    let mut open: Vec<(String, bool)> = Vec::new();
    let (mut elements, mut stops, mut copies, mut drawn) = (0, 0, 0, false);
    loop {
        let event = reader.read_event().ok()?;
        let noted = open.iter().any(|(name, _)| name == "metadata");
        match &event {
            Event::Start(element) | Event::Empty(element) => {
                let name = element.name().as_ref().to_owned();
                elements += 1;
                if elements > MAX_DRAWN_ELEMENTS || open.len() >= MAX_DEPTH {
                    return None;
                }
                let root = open.is_empty();
                let mut copied = open.last().is_some_and(|(_, copied)| *copied);
                if root {
                    // One root, in the profile's own namespace.
                    if drawn || name != "svg" || element.try_get_attribute("xmlns").ok()?.is_none()
                    {
                        return None;
                    }
                    drawn = true;
                } else if !noted && !is_allowed(&name) {
                    return None;
                }
                if name == "stop" {
                    stops += 1;
                }
                if stops > MAX_STOPS {
                    return None;
                }
                if !noted {
                    let (element, named) = checked_element(element)?;
                    copied |= named && !root;
                    if name != "metadata" {
                        let event = match event {
                            Event::Start(_) => Event::Start(element),
                            _ => Event::Empty(element),
                        };
                        checked.write_event(event).ok()?;
                    }
                }
                if !noted && name == "use" {
                    // Copies of copies multiply.
                    if copied {
                        return None;
                    }
                    copies += 1;
                }
                if matches!(event, Event::Start(_)) {
                    open.push((name, copied));
                }
            }
            Event::End(element) => {
                let (name, _) = open.pop()?;
                if name != element.name().as_ref() {
                    return None;
                }
                if name != "metadata" && !open.iter().any(|(name, _)| name == "metadata") {
                    checked.write_event(event.borrow()).ok()?;
                }
            }
            // Entities could stand for anything, and copy themselves.
            Event::DocType(_) => return None,
            Event::Eof => break,
            _ => {}
        }
    }
    let times = copies + 1;
    (drawn
        && open.is_empty()
        && elements * times <= MAX_DRAWN_ELEMENTS
        && svg.len() * times <= MAX_DRAWN_BYTES)
        .then(|| String::from_utf8(checked.into_inner()).ok())
        .flatten()
}

fn is_allowed(element: &str) -> bool {
    matches!(
        element,
        "circle"
            | "defs"
            | "desc"
            | "ellipse"
            | "g"
            | "line"
            | "linearGradient"
            | "metadata"
            | "path"
            | "polygon"
            | "polyline"
            | "radialGradient"
            | "rect"
            | "stop"
            | "title"
            | "use"
    )
}

/// What becomes of an attribute.
enum Use {
    Draw,
    /// It changes nothing in a picture without text or style sheets.
    LeaveOut,
    Refuse,
}

fn use_of(name: &str, value: &str) -> Use {
    match name {
        "baseProfile"
        | "buffered-rendering"
        | "class"
        | "color"
        | "color-rendering"
        | "cx"
        | "cy"
        | "d"
        | "display"
        | "fill"
        | "fill-opacity"
        | "fill-rule"
        | "font-size"
        | "gradientUnits"
        | "height"
        | "href"
        | "id"
        | "image-rendering"
        | "offset"
        | "pathLength"
        | "points"
        | "preserveAspectRatio"
        | "r"
        | "role"
        | "rx"
        | "ry"
        | "shape-rendering"
        | "stop-color"
        | "stop-opacity"
        | "stroke"
        | "stroke-linecap"
        | "stroke-linejoin"
        | "stroke-miterlimit"
        | "stroke-opacity"
        | "stroke-width"
        | "text-rendering"
        | "transform"
        | "version"
        | "viewBox"
        | "visibility"
        | "width"
        | "x"
        | "x1"
        | "x2"
        | "xlink:href"
        | "xml:id"
        | "xml:lang"
        | "xml:space"
        | "y"
        | "y1"
        | "y2" => Use::Draw,
        name if name.starts_with("xmlns:") => Use::Draw,
        // For text, for the solid colors and areas the app doesn't draw, and
        // notes about the logo.
        "about"
        | "content"
        | "contentScriptType"
        | "datatype"
        | "direction"
        | "display-align"
        | "font-family"
        | "font-style"
        | "font-variant"
        | "font-weight"
        | "line-increment"
        | "property"
        | "rel"
        | "resource"
        | "rev"
        | "solid-color"
        | "solid-opacity"
        | "stroke-dashoffset"
        | "text-align"
        | "text-anchor"
        | "typeof"
        | "unicode-bidi"
        | "viewport-fill-opacity"
        | "xml:base" => Use::LeaveOut,
        // The profile has these with nothing but the value that turns them
        // off (section 2.3), or the app draws no other. A short line can hold
        // a million dashes.
        _ => {
            let off: &[&str] = match name {
                "externalResourcesRequired" | "focusable" => &["false"],
                "playbackOrder" => &["all"],
                "snapshotTime" | "viewport-fill" => &["none"],
                "stroke-dasharray" | "vector-effect" => &["none", "inherit"],
                "timelineBegin" => &["onLoad"],
                "zoomAndPan" => &["disable"],
                _ => &[],
            };
            if off.contains(&value.trim()) {
                Use::LeaveOut
            } else {
                Use::Refuse
            }
        }
    }
}

/// The element with what is drawn of it, and whether it has a name that a
/// copy can go by. `None` when it has an attribute that isn't allowed, or one
/// that names something outside the file.
fn checked_element(element: &BytesStart<'_>) -> Option<(BytesStart<'static>, bool)> {
    let mut checked = BytesStart::new(element.name().as_ref().to_owned());
    let mut named = false;
    for attribute in element.attributes() {
        let attribute = attribute.ok()?;
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .ok()?
            .into_owned();
        match attribute.key.as_ref() {
            "xmlns" if value == SVG => {}
            "id" | "xml:id" => named = true,
            "href" | "xlink:href" if !value.trim_start().starts_with('#') => return None,
            name => match use_of(name, &value) {
                Use::Draw => {}
                Use::LeaveOut => continue,
                Use::Refuse => return None,
            },
        }
        let outside = |target: &str| !target.trim_start_matches([' ', '"', '\'']).starts_with('#');
        if value
            .to_ascii_lowercase()
            .split("url(")
            .skip(1)
            .any(outside)
        {
            return None;
        }
        // Escaped anew: a value in single quotes can hold a double one, which
        // would end it here and start an attribute nobody checked.
        checked.push_attribute((attribute.key.as_ref(), value.as_str()));
    }
    Some((checked, named))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logo(inside: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><svg version="1.2" baseProfile="tiny-ps" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><title>Example</title>{inside}</svg>"#
        )
    }

    fn is_safe(svg: &str) -> bool {
        drawable(svg).is_some()
    }

    #[test]
    fn a_plain_logo_is_drawn() {
        let svg = logo(
            r##"<defs><linearGradient id="a" gradientUnits="userSpaceOnUse" x1="0" x2="9"><stop offset="0" stop-color="#fff"/></linearGradient></defs>
            <g fill="url(#a)"><rect width="10" height="10"/><path d="M0 0h5v5z" stroke-width="2"/></g>
            <circle id="b" r="2"/><use xlink:href="#b" x="4"/>"##,
        );
        let checked = drawable(&svg).unwrap();
        assert_eq!(checked.matches("<path").count(), 1);
        assert_eq!(drawable(&checked).unwrap(), checked);
    }

    /// The example of the profile (draft-svg-tiny-ps-abrotman-13, section 5).
    #[test]
    fn the_profile_s_example_is_drawn() {
        let example = r#"<?xml version="1.0"?>
   <svg width="400px" height="400px" xmlns="http://www.w3.org/2000/svg"
       version="1.2" baseProfile="tiny-ps"
       zoomAndPan="disable" externalResourcesRequired="false">
     <title>Example, Inc.</title>
     <desc>Logo for Example, Inc.</desc>
     <rect x="1" y="1" width="399" height="399" fill="teal"
        stroke="gray" stroke-width="9"/>
     <circle cx="200" cy="200" r="125" fill="white"
        stroke="black" stroke-width="2"/>
     <polyline fill="gray" stroke="silver" stroke-width="9"
        points="40,30 25,40 100,330 310,270 290,250 120,300 40,26"/>
   </svg>"#;
        let checked = drawable(example).unwrap();
        for part in [
            r#"width="400px""#,
            r#"fill="teal""#,
            r#"r="125""#,
            "40,30 25,40",
        ] {
            assert!(checked.contains(part), "{part}");
        }
        assert!(!checked.contains("zoomAndPan"));
    }

    /// Drawing programs write these out, though they say nothing here.
    #[test]
    fn what_changes_nothing_is_left_out() {
        for nothing in [
            r#"focusable="false""#,
            r#"snapshotTime="none""#,
            r#"playbackOrder="all""#,
            r#"timelineBegin="onLoad""#,
            r#"contentScriptType="text/plain""#,
            r#"stroke-dasharray="none""#,
            r#"stroke-dashoffset="3""#,
            r#"vector-effect="none""#,
            r#"viewport-fill="none""#,
            r#"font-family="Example""#,
            r#"text-anchor="start""#,
            r#"about="https://logo.example""#,
            r#"property="name""#,
        ] {
            let with = |attribute| logo(&format!("<path {attribute}/>"));
            let checked = drawable(&with(nothing)).unwrap();
            assert_eq!(Some(checked), drawable(&logo("<path/>")), "{nothing}");
        }
        for something in [
            r#"focusable="true""#,
            r#"zoomAndPan="magnify""#,
            r#"externalResourcesRequired="true""#,
            r#"stroke-dasharray="1""#,
            r#"vector-effect="non-scaling-stroke""#,
            r#"viewport-fill="red""#,
            r#"onload="a()""#,
        ] {
            let logo = logo(&format!("<path {something}/>"));
            assert!(!is_safe(&logo), "{something}");
        }
    }

    #[test]
    fn a_value_never_becomes_another_attribute() {
        let checked = drawable(&logo(r#"<path fill='red" stroke-dasharray="1'/>"#)).unwrap();
        assert!(!checked.contains(r#"stroke-dasharray=""#), "{checked}");
        assert_eq!(drawable(&checked).unwrap(), checked);
    }

    /// Drawing takes style sheets and names from anywhere in a file.
    #[test]
    fn notes_about_a_logo_are_never_drawn() {
        let notes = r#"<metadata><x:note xmlns:x="urn:example" x:by="hand">made by hand</x:note>
            <style>path{stroke-dasharray:.0001}</style><path id="a" stroke-dasharray=".0001"/></metadata>"#;
        let checked = drawable(&logo(&format!("{notes}<rect/>"))).unwrap();
        assert!(checked.contains("<rect/>"));
        for part in ["metadata", "note", "style", "path"] {
            assert!(!checked.contains(part), "{part}");
        }
    }

    #[test]
    fn nothing_from_outside_the_file_and_nothing_that_runs_is_drawn() {
        for inside in [
            r#"<script>1</script>"#,
            r#"<image href="https://logo.example/a.png"/>"#,
            r#"<image href="data:image/png;base64,AAAA"/>"#,
            r#"<a href="https://logo.example"/>"#,
            r#"<foreignObject/>"#,
            r#"<style>path{fill:red}</style>"#,
            r#"<animate attributeName="x"/>"#,
            r#"<text>Example</text>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
            r#"<use href="https://logo.example/a.svg#a"/>"#,
            r#"<use xlink:href="other.svg#a"/>"#,
            r#"<rect fill="url(https://logo.example/a.svg#a)"/>"#,
            r#"<rect fill="URL( 'a.svg#a')"/>"#,
            r#"<rect xmlns="http://www.w3.org/2000/other"/>"#,
            r#"<rect onclick="a()"/>"#,
        ] {
            assert!(!is_safe(&logo(inside)), "{inside}");
        }
    }

    /// Each of these can take a phone's memory or minutes of its time in a
    /// few bytes, or comes in no logo.
    #[test]
    fn what_no_logo_needs_is_not_drawn() {
        for inside in [
            r#"<path d="M0 50H100" stroke-dasharray=".0001 .0001"/>"#,
            r#"<path d="M0 50H100" style="stroke-dasharray:.0001"/>"#,
            r#"<rect filter="url(#a)"/>"#,
            r#"<filter id="a"/>"#,
            r#"<mask id="a"/>"#,
            r#"<rect mask="url(#a)"/>"#,
            r#"<pattern id="a"/>"#,
            r#"<clipPath id="a"/>"#,
            r#"<rect clip-path="url(#a)"/>"#,
            r#"<marker id="a"/>"#,
            r#"<path marker-mid="url(#a)"/>"#,
            r#"<g opacity=".5"/>"#,
            r#"<switch/>"#,
            r#"<symbol id="a"/>"#,
        ] {
            assert!(!is_safe(&logo(inside)), "{inside}");
        }
    }

    #[test]
    fn a_logo_that_would_take_much_time_or_memory_is_not_drawn() {
        assert!(is_safe(&logo(&"<path/>".repeat(MAX_DRAWN_ELEMENTS / 2))));
        assert!(!is_safe(&logo(&"<path/>".repeat(MAX_DRAWN_ELEMENTS))));
        let deep = |depth: usize| logo(&format!("{}{}", "<g>".repeat(depth), "</g>".repeat(depth)));
        assert!(is_safe(&deep(MAX_DEPTH - 1)));
        assert!(!is_safe(&deep(MAX_DEPTH)));
        assert!(!is_safe(&logo(&" ".repeat(MAX_BYTES))));

        // Each shape works its gradient out anew.
        let stops = |stops: usize| {
            let stops = r#"<stop offset="0"/>"#.repeat(stops);
            logo(&format!(
                r#"<linearGradient id="a">{stops}</linearGradient>"#
            ))
        };
        assert!(is_safe(&stops(MAX_STOPS)));
        assert!(!is_safe(&stops(MAX_STOPS + 1)));

        // Every copy counts as the whole logo.
        let copy = r##"<use href="#a"/>"##;
        let copied = |parts: usize, copies: usize| {
            let (parts, copies) = ("<path/>".repeat(parts), copy.repeat(copies));
            logo(&format!(r#"<g id="a">{parts}</g>{copies}"#))
        };
        assert!(is_safe(&copied(400, 3)));
        assert!(!is_safe(&copied(400, 9)));
        let long = " ".repeat(MAX_BYTES / 2);
        assert!(is_safe(&logo(&format!("{long}{copy}"))));
        assert!(!is_safe(&logo(&format!("{long}{}", copy.repeat(4)))));
        // And no copy holds another.
        for nested in [
            format!(r#"<g id="b">{copy}</g>"#),
            format!(r#"<g id="b"><g>{copy}</g></g>"#),
            r##"<use id="b" href="#a"/>"##.to_owned(),
        ] {
            assert!(!is_safe(&logo(&nested)), "{nested}");
        }
    }

    #[test]
    fn only_a_whole_svg_is_drawn() {
        let good = logo("<rect/>");
        assert!(is_safe(&good));
        assert!(!is_safe(&good.replace(
            "<?xml version=\"1.0\"?>",
            "<!DOCTYPE svg [<!ENTITY a \"b\">]>"
        )));
        assert!(!is_safe(&good.replace("2000/svg", "2000/other")));
        assert!(!is_safe(&good.replace("xmlns=", "xmlns:svg=")));
        assert!(!is_safe(&good.replace("</svg>", "")));
        assert!(!is_safe(&format!("{good}{good}")));
        assert!(!is_safe("<html/>"));
        assert!(!is_safe(""));
    }
}
