//! What in a message's HTML can change what its text says, the order it reads
//! in, or whether it shows.
//!
//! The bad cases have no end, but two lists do: the elements and attributes
//! that [`crate::mime::sanitize_html`] lets through, and the CSS properties
//! that the reader's engine knows. All of both are decided on here, and tests
//! hold them against where they come from. What isn't known to be harmless
//! counts: a quote with it is a repeated one only where the earlier message
//! has the same in the same place.

use std::sync::Arc;

/// What a declaration does to the text of its element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effect {
    Harmless,
    /// It has to be the same in the earlier message.
    Counts,
    /// The text may not show, or not as it is written.
    Hides,
}

pub(super) type Rgb = [u8; 3];

/// Elements whose text no message shows.
pub fn is_hidden(name: &str) -> bool {
    matches!(
        name,
        "head" | "meta" | "style" | "script" | "title" | "template"
    )
}

/// Elements that stand in a line of text.
pub fn is_inline(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "acronym"
            | "area"
            | "b"
            | "bdi"
            | "bdo"
            | "big"
            | "cite"
            | "code"
            | "data"
            | "del"
            | "dfn"
            | "em"
            | "font"
            | "i"
            | "img"
            | "ins"
            | "kbd"
            | "label"
            | "map"
            | "mark"
            | "nobr"
            | "q"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "s"
            | "samp"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "sub"
            | "sup"
            | "time"
            | "tt"
            | "u"
            | "var"
            | "wbr"
    )
}

/// Elements that begin a line of their own and do nothing else to their text
/// that isn't read elsewhere.
fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "br"
            | "caption"
            | "center"
            | "col"
            | "colgroup"
            | "dd"
            | "details"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "figcaption"
            | "figure"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

/// Elements that show something other than their text.
pub(super) fn is_picture(name: &str) -> bool {
    matches!(
        name,
        "img"
            | "picture"
            | "svg"
            | "video"
            | "audio"
            | "canvas"
            | "object"
            | "embed"
            | "iframe"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "meter"
            | "progress"
    )
}

/// Whether there is a decision on an element.
pub(super) fn knows_element(name: &str) -> bool {
    is_inline(name) || is_block(name) || is_hidden(name) || is_picture(name)
}

/// What an element does to its text by itself. Struck out, raised and other
/// marked text, lists, links and pictures are read one by one.
pub(super) fn element_effect(name: &str) -> Effect {
    match name {
        // Text turned around, and what stands in for ruby text.
        "bdo" | "rp" => Effect::Hides,
        // Written above other text, set apart in its direction, put between
        // quotation marks, or shown before or after the rest of its table.
        "ruby" | "rb" | "rt" | "rtc" | "bdi" | "q" | "caption" | "thead" | "tfoot" | "details" => {
            Effect::Counts
        }
        // The parsed document itself has no name.
        name if name.is_empty() || knows_element(name) => Effect::Harmless,
        _ => Effect::Counts,
    }
}

pub(super) fn is_table_part(name: &str) -> bool {
    matches!(
        name,
        "table" | "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" | "col" | "colgroup"
    )
}

/// The declarations of a style in lower case, those that win over others
/// last. None for a style that may not mean what it seems to.
pub(super) fn declarations(style: &str) -> Option<Vec<(String, String)>> {
    if style.contains("/*") {
        return None;
    }
    let mut last = Vec::new();
    let mut found = Vec::new();
    let mut add = |part: &str| {
        let Some((property, value)) = declaration(part)? else {
            return Some(());
        };
        match value.split_once('!') {
            None => found.push((property, value)),
            Some((value, important)) if important.trim() == "important" => {
                last.push((property, value.trim_end().to_owned()));
            }
            Some(_) => return None,
        }
        Some(())
    };
    let mut rest = style;
    while !rest.is_empty() {
        let (part, sign, after) = next_part(rest)?;
        if matches!(sign, Some('{' | '}')) {
            return None;
        }
        add(part)?;
        rest = after;
    }
    found.append(&mut last);
    Some(found)
}

/// One declaration, or nothing where there is none. None where it is written
/// in a way that isn't read here.
fn declaration(part: &str) -> Option<Option<(String, String)>> {
    let part = part.trim();
    let mut escapes = part.split('\\').skip(1);
    // The fonts for vertical text have an "@" before their name.
    if part.contains("var(") || !escapes.all(|after| after.starts_with('@')) {
        return None;
    }
    let Some((property, value)) = part.split_once(':') else {
        return Some(None);
    };
    Some(Some((
        property.trim().to_ascii_lowercase(),
        value
            .to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )))
}

/// CSS up to the next brace or semicolon outside of strings and parentheses,
/// that sign, and what follows it. None where a string or a parenthesis stays
/// open or holds a brace, as the engine may then end it elsewhere.
fn next_part(css: &str) -> Option<(&str, Option<char>, &str)> {
    let mut string = None;
    let mut depth = 0u32;
    let mut escaped = false;
    for (at, c) in css.char_indices() {
        if std::mem::take(&mut escaped) {
            if matches!(c, '"' | '\'' | '(' | ')' | '{' | '}' | ';' | '\\' | '\n') {
                return None;
            }
            continue;
        }
        match c {
            '\\' => escaped = true,
            '\n' if string.is_some() => return None,
            '{' | '}' if string.is_some() || depth > 0 => return None,
            '"' | '\'' => match string {
                Some(open) if open == c => string = None,
                Some(_) => {}
                None => string = Some(c),
            },
            _ if string.is_some() => {}
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            '{' | '}' => return Some((&css[..at], Some(c), &css[at + 1..])),
            ';' if depth == 0 => return Some((&css[..at], Some(c), &css[at + 1..])),
            _ => {}
        }
    }
    (string.is_none() && depth == 0 && !escaped).then_some((css, None, ""))
}

/// A length or a number, in CSS pixels.
#[derive(Clone, Copy)]
pub(super) enum Size {
    Px(f32),
    /// Of the size around it, 1 for all of it.
    Part(f32),
    Number(f32),
}

pub(super) fn size(word: &str) -> Option<Size> {
    let unit = word
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .unwrap_or(word.len());
    let (number, unit) = word.split_at(unit);
    let number: f32 = number.parse().ok()?;
    Some(match unit {
        "" => Size::Number(number),
        "%" | "vw" | "vh" | "vmin" | "vmax" => Size::Part(number / 100.0),
        "px" => Size::Px(number),
        "pt" => Size::Px(number * 4.0 / 3.0),
        "pc" | "em" | "rem" => Size::Px(number * 16.0),
        "ex" | "ch" => Size::Px(number * 8.0),
        "in" => Size::Px(number * 96.0),
        "cm" => Size::Px(number * 37.8),
        "mm" => Size::Px(number * 3.78),
        _ => return None,
    })
}

/// A value without what stands in parentheses, as the numbers of a color.
fn without_functions(value: &str) -> String {
    let mut depth = 0;
    value
        .chars()
        .filter(|c| {
            depth += i32::from(*c == '(');
            let inside = depth > 0;
            depth -= i32::from(*c == ')');
            !inside
        })
        .collect()
}

fn words(value: &str) -> impl Iterator<Item = &str> {
    value.split([' ', ',', '/']).filter(|word| !word.is_empty())
}

/// What `property` does at `value` to the text in `element`, or in any
/// element for an empty name. None for a property that the engine doesn't
/// know and leaves out.
pub(super) fn property_effect(element: &str, property: &str, value: &str) -> Option<Effect> {
    use Effect::{Counts, Harmless, Hides};
    const KEYWORDS: [&str; 5] = ["initial", "inherit", "unset", "revert", "revert-layer"];
    let is = |usual: &[&str]| {
        if words(value).all(|word| usual.contains(&word) || KEYWORDS.contains(&word)) {
            Harmless
        } else {
            Counts
        }
    };
    // Every length lies in between, in pixels or as a part of the box.
    let within = |px: (f32, f32), part: (f32, f32), usual: &[&str]| {
        let fits = words(value).all(|word| match size(word) {
            Some(Size::Px(size) | Size::Number(size)) => (px.0..=px.1).contains(&size),
            Some(Size::Part(size)) => (part.0..=part.1).contains(&size),
            None => usual.contains(&word) || KEYWORDS.contains(&word),
        });
        if fits { Harmless } else { Counts }
    };
    let is_zero = || {
        words(value).any(|word| {
            matches!(
                size(word),
                Some(Size::Px(0.0) | Size::Part(0.0) | Size::Number(0.0))
            )
        })
    };
    let far_off = || {
        words(value).any(
            |word| matches!(size(word), Some(Size::Px(size) | Size::Number(size)) if size <= -100.0),
        )
    };
    let hides_unless = |usual: &[&str]| match is(usual) {
        Harmless => Harmless,
        _ => Hides,
    };
    Some(match property {
        // Read together with the elements that do the same.
        "color" | "background" | "background-color" | "background-image" => Harmless,
        "direction" => is(&["ltr", "rtl"]),
        "font-weight" => match value {
            "normal" | "bold" | "initial" | "inherit" | "unset" | "revert" => Harmless,
            value if value.parse::<u16>().is_ok_and(|weight| weight <= 1000) => Harmless,
            _ => Counts,
        },
        "font" => Font::read(value).effect,
        "text-decoration" | "text-decoration-line" => {
            let other: Vec<&str> = words(value)
                .filter(|word| {
                    !matches!(
                        *word,
                        "none" | "underline" | "line-through" | "auto" | "currentcolor" | "solid"
                            | "double" | "dotted" | "dashed" | "wavy"
                    ) && !KEYWORDS.contains(word)
                })
                .collect();
            // A color of its own may hide the line.
            let colored = || matches!(color(&other.join(" ")), Color::Is(_));
            if other.is_empty() || !value.contains("line-through") && colored() {
                Harmless
            } else {
                Counts
            }
        }
        "vertical-align" => match value {
            _ if is_table_part(element) || matches!(element, "img" | "hr") => Harmless,
            "baseline" | "super" | "sub" => Harmless,
            _ => Counts,
        },
        "list-style" | "list-style-type" | "list-style-image" if value.contains('(') => Counts,
        "list-style" | "list-style-type" | "list-style-image" | "list-style-position" => Harmless,

        "display" => display_effect(element, value),
        "visibility" => hides_unless(&["visible"]),
        "opacity" => match words(value).next().and_then(size) {
            Some(Size::Number(opacity) | Size::Part(opacity)) if opacity >= 0.99 => Harmless,
            Some(Size::Number(opacity) | Size::Part(opacity)) if opacity >= 0.5 => Counts,
            _ => hides_unless(&[]),
        },
        "font-size" => match size(value) {
            Some(Size::Px(px)) if !value.ends_with("em") && px >= 5.0 => Harmless,
            Some(Size::Px(px)) if value.ends_with("em") && px >= 12.0 => Harmless,
            Some(Size::Px(px)) if value.ends_with("em") && px >= 6.4 => Counts,
            Some(Size::Part(part)) if part >= 0.75 => Harmless,
            Some(Size::Part(part)) if part >= 0.4 => Counts,
            Some(_) => Hides,
            None if value.contains('(') => Hides,
            None => is(&FONT_SIZES.map(|(word, _)| word)),
        },
        "line-height" => match size(value) {
            Some(Size::Number(lines) | Size::Part(lines)) if lines >= 0.9 => Harmless,
            Some(Size::Px(px)) if value.ends_with("em") && px >= 14.4 => Harmless,
            Some(Size::Px(px)) if !value.ends_with("em") && px >= 10.0 => Harmless,
            Some(Size::Px(0.0) | Size::Number(0.0) | Size::Part(0.0)) => Hides,
            Some(_) => Counts,
            None => is(&["normal"]),
        },
        "height" | "max-height" | "width" | "max-width" | "block-size" | "max-block-size"
        | "inline-size" | "max-inline-size"
            if matches!(element, "hr" | "img") =>
        {
            Harmless
        }
        "height" | "max-height" | "block-size" | "max-block-size" | "max-width"
        | "max-inline-size"
            if is_zero() =>
        {
            Hides
        }
        "height" | "max-height" | "block-size" | "max-block-size" => {
            within((f32::INFINITY, f32::INFINITY), (0.5, 1.0), &["auto", "none"])
        }
        "width" | "max-width" | "inline-size" | "max-inline-size" => {
            within((100.0, 2000.0), (0.3, 1.0), &["auto", "none"])
        }
        "min-width" | "min-height" | "min-block-size" | "min-inline-size" => {
            within((0.0, 2000.0), (0.0, 1.0), &["auto", "none"])
        }
        "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
        | "margin-block" | "margin-block-start" | "margin-block-end" | "margin-inline"
        | "margin-inline-start" | "margin-inline-end" | "text-indent" | "top" | "right"
        | "bottom" | "left" | "inset" | "inset-block" | "inset-block-start" | "inset-block-end"
        | "inset-inline" | "inset-inline-start" | "inset-inline-end"
            if far_off() =>
        {
            Hides
        }
        "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
        | "margin-block" | "margin-block-start" | "margin-block-end" | "margin-inline"
        | "margin-inline-start" | "margin-inline-end" | "padding" | "padding-top"
        | "padding-right" | "padding-bottom" | "padding-left" | "padding-block"
        | "padding-block-start" | "padding-block-end" | "padding-inline"
        | "padding-inline-start" | "padding-inline-end" => {
            within((0.0, 300.0), (0.0, 0.5), &["auto"])
        }
        "text-indent" => within((0.0, 100.0), (0.0, 0.2), &[]),
        "top" | "right" | "bottom" | "left" | "inset" | "inset-block" | "inset-block-start"
        | "inset-block-end" | "inset-inline" | "inset-inline-start" | "inset-inline-end" => {
            within((0.0, 0.0), (0.0, 0.0), &["auto"])
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
        | "border-block" | "border-block-start" | "border-block-end" | "border-inline"
        | "border-inline-start" | "border-inline-end" | "border-width" | "border-top-width"
        | "border-right-width" | "border-bottom-width" | "border-left-width"
        | "border-block-width" | "border-block-start-width" | "border-block-end-width"
        | "border-inline-width" | "border-inline-start-width" | "border-inline-end-width" => {
            let wide = words(&without_functions(value)).any(|word| match size(word) {
                Some(Size::Px(size) | Size::Number(size)) => size > 30.0,
                Some(Size::Part(_)) => true,
                None => false,
            });
            if wide { Counts } else { Harmless }
        }
        "border-spacing" | "column-gap" | "row-gap" | "gap" | "grid-gap" | "grid-column-gap"
        | "grid-row-gap" => within((0.0, 50.0), (0.0, 0.1), &["normal"]),
        "letter-spacing" => within((-0.3, 0.5), (0.0, 0.0), &["normal"]),
        "word-spacing" => within((0.0, 5.0), (0.0, 0.0), &["normal"]),
        "position" => match value {
            "absolute" | "fixed" => Hides,
            _ => is(&["static", "relative"]),
        },
        "z-index" => match value.parse::<i64>() {
            Ok(index) if index >= 0 => Harmless,
            _ => is(&["auto"]),
        },
        "font-family" if is_symbol_font(value) => Counts,
        "font-family" => Harmless,
        "text-decoration-color" => match color(value) {
            Color::Unknown => is(&[]),
            Color::Is(color) if near(color, [255; 3]) => Counts,
            _ => Harmless,
        },

        "clip" | "clip-path" | "transform" | "rotate" | "scale" | "translate" | "filter"
        | "mask" | "mask-image" | "offset-path" => hides_unless(&["none", "auto"]),
        "content" => hides_unless(&["none", "normal"]),
        "-webkit-text-fill-color" => hides_unless(&["currentcolor"]),
        "-webkit-text-security" => hides_unless(&["none"]),
        // Its place in the text, or what stands around it, differs.
        "all" | "unicode-bidi" => Counts,
        "float" | "text-transform" | "text-shadow" | "box-shadow" | "backdrop-filter"
        | "animation" | "animation-name" | "contain" | "counter-increment" | "counter-reset"
        | "-servo-top-layer" => is(&["none"]),
        "mix-blend-mode" | "background-blend-mode" | "font-variant" | "font-variant-caps"
        | "font-variant-alternates" | "font-variant-east-asian" | "font-variant-ligatures"
        | "font-variant-numeric" | "font-variant-position" | "font-feature-settings"
        | "font-language-override" | "font-variation-settings" | "font-size-adjust"
        | "container-type" => is(&["normal", "none"]),
        "order" | "flex" | "flex-basis" | "flex-direction" | "flex-flow" | "flex-grow"
        | "flex-line-count" | "flex-shrink" | "flex-wrap" => {
            is(&["0", "1", "none", "auto", "row", "nowrap"])
        }
        "grid" | "grid-area" | "grid-auto-columns" | "grid-auto-flow" | "grid-auto-rows"
        | "grid-column" | "grid-column-end" | "grid-column-start" | "grid-row" | "grid-row-end"
        | "grid-row-start" | "grid-template" | "grid-template-areas" | "grid-template-columns"
        | "grid-template-rows" | "columns" | "column-count" | "column-span" | "column-width"
        | "position-area" | "position-try-fallbacks" | "aspect-ratio" => is(&["none", "auto"]),
        "overflow" | "overflow-x" | "overflow-y" | "overflow-block" | "overflow-inline" => {
            is(&["visible"])
        }
        "text-overflow" => is(&["clip"]),
        "outline" | "outline-style" | "outline-width" | "outline-offset" => {
            is(&["none", "0", "0px", "medium", "invert"])
        }
        "text-decoration-thickness" | "text-decoration-inset" | "text-underline-offset" => {
            is(&["auto", "from-font"])
        }
        "alignment-baseline" | "baseline-shift" => is(&["baseline", "0"]),
        "caption-side" => is(&["top"]),
        "quotes" => is(&["auto"]),
        "writing-mode" => is(&["horizontal-tb"]),
        "text-orientation" => is(&["mixed"]),
        "zoom" | "-x-text-scale" => is(&["1", "100%", "normal", "auto"]),
        "word-break" => is(&["normal", "keep-all", "break-word"]),
        "white-space" => is(&["normal", "nowrap", "pre", "pre-wrap", "pre-line", "break-spaces"]),
        "white-space-collapse" => {
            is(&["collapse", "preserve", "preserve-breaks", "break-spaces"])
        }
        "background-position" | "background-position-x" | "background-position-y"
        | "background-size" | "background-repeat" | "background-attachment"
        | "background-origin" | "background-clip" => is(&[
            "0", "0px", "0%", "left", "top", "auto", "repeat", "scroll", "padding-box",
            "border-box",
        ]),
        "border-image" | "border-image-outset" | "border-image-repeat" | "border-image-slice"
        | "border-image-source" | "border-image-width" => {
            is(&["none", "stretch", "0", "1", "100%"])
        }

        // How lines break and stand in their box, and what a font looks like.
        "clear" | "font-kerning" | "font-optical-sizing" | "font-stretch" | "font-style"
        | "font-synthesis-weight" | "font-width" | "line-break" | "overflow-wrap" | "tab-size"
        | "text-align" | "text-align-last" | "text-decoration-style" | "text-justify"
        | "text-rendering" | "text-underline-position" | "text-wrap-mode" | "word-wrap"
        | "-moz-min-font-size-ratio" | "-x-lang" | "math-depth" | "math-style"
        // Where boxes stand that nothing above reorders, and their borders.
        | "align-content" | "align-items" | "align-self" | "justify-content" | "justify-items"
        | "justify-self" | "place-content" | "place-items" | "place-self" | "box-sizing"
        | "box-decoration-break" | "baseline-source" | "empty-cells" | "table-layout"
        | "border-collapse" | "border-color" | "border-top-color" | "border-right-color"
        | "border-bottom-color" | "border-left-color" | "border-block-color"
        | "border-block-start-color" | "border-block-end-color" | "border-inline-color"
        | "border-inline-start-color" | "border-inline-end-color" | "border-style"
        | "border-top-style" | "border-right-style" | "border-bottom-style"
        | "border-left-style" | "border-block-style" | "border-block-start-style"
        | "border-block-end-style" | "border-inline-style" | "border-inline-start-style"
        | "border-inline-end-style" | "border-radius" | "border-top-left-radius"
        | "border-top-right-radius" | "border-bottom-right-radius" | "border-bottom-left-radius"
        | "border-start-start-radius" | "border-start-end-radius" | "border-end-start-radius"
        | "border-end-end-radius" | "corner-shape" | "corner-top-shape" | "corner-right-shape"
        | "corner-bottom-shape" | "corner-left-shape" | "corner-block-start-shape"
        | "corner-block-end-shape" | "corner-inline-start-shape" | "corner-inline-end-shape"
        | "corner-top-left-shape" | "corner-top-right-shape" | "corner-bottom-right-shape"
        | "corner-bottom-left-shape" | "corner-start-start-shape" | "corner-start-end-shape"
        | "corner-end-start-shape" | "corner-end-end-shape" | "outline-color"
        // Parts of what counts by the property that turns it on.
        | "animation-composition" | "animation-delay" | "animation-direction"
        | "animation-duration" | "animation-fill-mode" | "animation-iteration-count"
        | "animation-play-state" | "animation-range-end" | "animation-range-start"
        | "animation-timeline" | "animation-timing-function" | "transition"
        | "transition-behavior" | "transition-delay" | "transition-duration"
        | "transition-property" | "transition-timing-function" | "backface-visibility"
        | "perspective" | "perspective-origin" | "transform-origin" | "transform-style"
        | "mask-clip" | "mask-composite" | "mask-mode" | "mask-origin" | "mask-position"
        | "mask-position-x" | "mask-position-y" | "mask-repeat" | "mask-size" | "mask-type"
        | "overflow-clip-margin" | "container-name" | "isolation" | "view-transition-class"
        | "view-transition-name"
        // The pointer, scrolling, and hints to the engine.
        | "caret-color" | "color-scheme" | "cursor" | "forced-color-adjust" | "pointer-events"
        | "touch-action" | "user-select" | "will-change" | "overscroll-behavior"
        | "overscroll-behavior-block" | "overscroll-behavior-inline" | "overscroll-behavior-x"
        | "overscroll-behavior-y" | "scroll-behavior" | "scrollbar-color" | "scrollbar-width"
        | "appearance" | "-moz-default-appearance"
        // Pictures and drawings, which keep a quote open as they are.
        | "image-rendering" | "object-fit" | "object-position" | "cx" | "cy" | "d" | "r" | "rx"
        | "ry" | "x" | "y" | "fill" | "fill-opacity" | "fill-rule" | "stroke"
        | "stroke-dasharray" | "stroke-dashoffset" | "stroke-linecap" | "stroke-linejoin"
        | "stroke-miterlimit" | "stroke-opacity" | "stroke-width" => Harmless,
        _ => {
            let plain = ["-webkit-", "-moz-"]
                .into_iter()
                .find_map(|prefix| property.strip_prefix(prefix))?;
            return property_effect(element, plain, value);
        }
    })
}

/// Whether there is a decision on a CSS property.
pub fn knows_property(property: &str) -> bool {
    property_effect("", property, "initial").is_some()
}

/// Properties that pass on to the elements within, where a harmless value
/// takes back one that counts.
pub(super) fn is_inherited(property: &str) -> bool {
    property.starts_with("font")
        || matches!(
            property.trim_start_matches("-webkit-"),
            "caption-side"
                | "letter-spacing"
                | "line-height"
                | "quotes"
                | "text-indent"
                | "text-security"
                | "text-shadow"
                | "text-transform"
                | "word-break"
                | "word-spacing"
                | "writing-mode"
        )
}

fn display_effect(element: &str, value: &str) -> Effect {
    let usual = match element {
        "" => "",
        "td" | "th" => "table-cell",
        "tr" => "table-row",
        "tbody" => "table-row-group",
        "thead" => "table-header-group",
        "tfoot" => "table-footer-group",
        "caption" => "table-caption",
        "table" => "table",
        "li" => "list-item",
        "br" => "",
        name if is_inline(name) => "inline",
        _ => "block",
    };
    match value {
        value if value.contains("none") => Effect::Hides,
        "revert" | "revert-layer" => Effect::Harmless,
        "initial" | "unset" if usual == "inline" => Effect::Harmless,
        _ if matches!(element, "hr" | "img") => Effect::Harmless,
        value if value == usual => Effect::Harmless,
        _ => Effect::Counts,
    }
}

/// Fonts that show signs in place of letters.
fn is_symbol_font(family: &str) -> bool {
    let family = family
        .replace("segoe ui symbol", "")
        .replace("noto sans symbols", "");
    [
        "dings", "dingbat", "symbol", "marlett", "mt extra", "barcode", "code 39", "code 128",
        "icon", "icomoon", "awesome", "glyph",
    ]
    .iter()
    .any(|name| family.contains(name))
}

/// The font sizes that have a name, in pixels, or by how much they change the
/// size around them.
const FONT_SIZES: [(&str, Size); 10] = [
    ("xx-small", Size::Px(9.0)),
    ("x-small", Size::Px(10.0)),
    ("small", Size::Px(13.0)),
    ("medium", Size::Px(16.0)),
    ("large", Size::Px(18.0)),
    ("x-large", Size::Px(24.0)),
    ("xx-large", Size::Px(32.0)),
    ("xxx-large", Size::Px(48.0)),
    ("smaller", Size::Part(0.83)),
    ("larger", Size::Part(1.2)),
];

/// The size of text in pixels where `around` is that of the text around it.
pub(super) fn font_size(value: &str, around: f32) -> f32 {
    let named = FONT_SIZES
        .iter()
        .find(|(word, _)| *word == value)
        .map(|(_, size)| *size);
    match named.or_else(|| size(value)) {
        Some(Size::Px(px)) if value.ends_with("em") && !value.ends_with("rem") => {
            px / 16.0 * around
        }
        Some(Size::Px(px)) => px,
        Some(Size::Part(part)) => part * around,
        _ => around,
    }
}

/// The parts of the short form of a font that matter.
pub(super) struct Font<'a> {
    /// None where the value keeps that of the text around.
    pub(super) bold: Option<bool>,
    pub(super) size: Option<&'a str>,
    effect: Effect,
}

impl<'a> Font<'a> {
    pub(super) fn read(value: &'a str) -> Self {
        let mut font = Self {
            bold: Some(false),
            size: None,
            effect: Effect::Harmless,
        };
        match value {
            "inherit" | "unset" => font.bold = None,
            "initial" | "revert" => {}
            _ => {
                let mut rest = value;
                while !rest.is_empty() {
                    let (word, after) = rest.split_once(' ').unwrap_or((rest, ""));
                    rest = after;
                    match word {
                        "normal" | "italic" | "oblique" => continue,
                        "bold" => {
                            font.bold = Some(true);
                            continue;
                        }
                        _ => {}
                    }
                    if !rest.is_empty()
                        && let Ok(weight) = word.parse::<u16>()
                        && weight >= 100
                    {
                        font.bold = Some(weight >= 600);
                        continue;
                    }
                    let (size, line) = word.split_once('/').unwrap_or((word, "normal"));
                    font.size = Some(size);
                    font.effect = [
                        property_effect("", "font-size", size),
                        property_effect("", "line-height", line),
                        property_effect("", "font-family", rest),
                    ]
                    .into_iter()
                    .flatten()
                    .max()
                    .unwrap_or(Effect::Counts);
                    return font;
                }
                font.effect = Effect::Counts;
            }
        }
        font
    }
}

/// Whether a style sheet may change what some of the text says, or strike it
/// out, highlight or hide it. Which text its rules are for isn't looked at,
/// but for the kind of element that they name.
pub(super) fn restyles(sheet: &str) -> bool {
    let mut css = String::with_capacity(sheet.len());
    let mut rest = sheet;
    while let Some((before, comment)) = rest.split_once("/*") {
        css.push_str(before);
        rest = comment.split_once("*/").map_or("", |(_, after)| after);
    }
    css.push_str(rest);

    let mut selectors: Vec<String> = Vec::new();
    let mut rest = css.as_str();
    while !rest.is_empty() {
        let Some((part, sign, after)) = next_part(rest) else {
            return true;
        };
        rest = after;
        let part = part
            .trim()
            .trim_start_matches("<!--")
            .trim_start_matches("-->")
            .trim();
        if sign == Some('{') {
            selectors.push(part.to_ascii_lowercase());
            continue;
        }
        let restyles = if part.starts_with('@') {
            part.to_ascii_lowercase().starts_with("@import")
        } else {
            match declaration(part) {
                None => !selectors.iter().any(|selector| is_left_out(selector)),
                Some(None) => false,
                Some(Some((property, value))) => rule_restyles(&selectors, &property, &value),
            }
        };
        if restyles {
            return true;
        }
        if sign == Some('}') {
            selectors.pop();
        }
    }
    false
}

/// Rules for printed pages, and those that the engine doesn't know.
fn is_left_out(selector: &str) -> bool {
    ["@page", "@list", "@viewport", "@-ms-viewport"]
        .iter()
        .any(|name| selector.starts_with(name))
}

fn rule_restyles(selectors: &[String], property: &str, value: &str) -> bool {
    if selectors.iter().any(|selector| is_left_out(selector)) {
        return false;
    }
    let selector = selectors.last().map(String::as_str).unwrap_or_default();
    if selector.starts_with("@font-face") {
        // The letters of a font can look like any others.
        return property == "src";
    }
    if selector.starts_with("@counter-style") {
        return true;
    }
    let value = value.split('!').next().unwrap_or_default().trim_end();
    selector.split(',').any(|selector| {
        let element = subject(selector);
        if property_effect(element, property, value).is_some_and(|effect| effect > Effect::Harmless)
        {
            return true;
        }
        match property {
            "text-decoration" | "text-decoration-line" => {
                value.contains("line-through") || !value.contains("underline") && element != "a"
            }
            "vertical-align" => {
                !(is_table_part(element) || element == "img")
                    && (value != "baseline" || matches!(element, "" | "sup" | "sub"))
            }
            "list-style" | "list-style-type" | "list-style-image" | "direction" => true,
            "color" => match color(value) {
                Color::Same => false,
                Color::Is(color) => near(color, [255; 3]),
                Color::Unknown => true,
            },
            "background" | "background-color" | "background-image" => match background(value) {
                None | Some(None) => false,
                Some(Some(background)) => {
                    // That of the whole page marks nothing while it is light.
                    let light = matches!(color(&background), Color::Is(color)
                        if color.iter().all(|&part| part >= 192));
                    !(light && matches!(element, "html" | "body"))
                }
            },
            _ => false,
        }
    })
}

/// The kind of element that a selector is for, or nothing for any.
fn subject(selector: &str) -> &str {
    let last = selector
        .trim()
        .rsplit([' ', '>', '+', '~', '\n', '\t'])
        .next()
        .unwrap_or_default();
    let end = last
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(last.len());
    // What a pseudo-element holds isn't the text of the element.
    if last.contains("::") {
        ""
    } else {
        &last[..end]
    }
}

pub(super) fn near(one: Rgb, other: Rgb) -> bool {
    let apart: u16 = one
        .iter()
        .zip(other)
        .map(|(&one, other)| u16::from(one.abs_diff(other)))
        .sum();
    apart < 90
}

/// The background that a value sets: none for white, which marks nothing. A
/// value that lets the one below through sets none at all.
pub(super) fn background(value: &str) -> Option<Option<Arc<str>>> {
    let value = value.to_ascii_lowercase().replace(", ", ",");
    let words: Vec<&str> = value
        .split_whitespace()
        .filter(|word| {
            !matches!(
                *word,
                "none"
                    | "transparent"
                    | "rgba(0,0,0,0)"
                    | "initial"
                    | "inherit"
                    | "unset"
                    | "auto"
                    | "repeat"
                    | "scroll"
                    | "0%"
                    | "0px"
                    | "0"
                    | "padding-box"
                    | "border-box"
                    | "!important"
            )
        })
        .collect();
    match words[..] {
        [] => None,
        ["white" | "#fff" | "#ffffff" | "rgb(255,255,255)"] => Some(None),
        _ => Some(Some(Arc::from(words.join(" ")))),
    }
}

pub(super) enum Color {
    /// That of the text around.
    Same,
    Is(Rgb),
    Unknown,
}

pub(super) fn color(value: &str) -> Color {
    let value = value.trim().to_ascii_lowercase();
    let hex = |digits: &str| -> Option<Rgb> {
        let digits: Vec<u8> = digits
            .chars()
            .map(|c| c.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()?;
        match digits[..] {
            [r, g, b] => Some([r * 17, g * 17, b * 17]),
            [r, s, g, h, b, c] => Some([r * 16 + s, g * 16 + h, b * 16 + c]),
            _ => None,
        }
    };
    let parts = |parts: &str| -> Option<Rgb> {
        let parts = parts.strip_suffix(')')?;
        let parts: Vec<f32> = parts
            .split([',', ' ', '/'])
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        match parts[..] {
            [r, g, b] => Some([r as u8, g as u8, b as u8]),
            [r, g, b, opacity] if opacity >= 0.5 => Some([r as u8, g as u8, b as u8]),
            _ => None,
        }
    };
    let known = match value.as_str() {
        "inherit" | "currentcolor" | "unset" => return Color::Same,
        "black" | "windowtext" | "initial" => Some([0, 0, 0]),
        "white" => Some([255, 255, 255]),
        "gray" | "grey" => Some([128, 128, 128]),
        "silver" => Some([192, 192, 192]),
        "red" => Some([255, 0, 0]),
        "maroon" | "darkred" => Some([128, 0, 0]),
        "orange" => Some([255, 165, 0]),
        "yellow" => Some([255, 255, 0]),
        "olive" => Some([128, 128, 0]),
        "green" => Some([0, 128, 0]),
        "lime" => Some([0, 255, 0]),
        "teal" => Some([0, 128, 128]),
        "aqua" | "cyan" => Some([0, 255, 255]),
        "blue" => Some([0, 0, 255]),
        "navy" | "darkblue" => Some([0, 0, 128]),
        "purple" => Some([128, 0, 128]),
        "fuchsia" | "magenta" => Some([255, 0, 255]),
        value => match value.strip_prefix('#') {
            Some(digits) => hex(digits),
            None => value
                .strip_prefix("rgb(")
                .or_else(|| value.strip_prefix("rgba("))
                .and_then(parts),
        },
    };
    known.map_or(Color::Unknown, Color::Is)
}
