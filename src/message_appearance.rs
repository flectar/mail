//! Reading colors are a reversible presentation layer over the sender's DOM.
//!
//! Resolve the sender's CSS (including prefers-color-scheme) first. Adapt solid
//! surfaces and gradient stops, then choose text against its actual ancestral
//! background. Raster images, layout, links and the stored/exported HTML are
//! untouched. UA !important declarations also cover legacy bgcolor attributes
//! and inline !important styles without rewriting the message.
use blitz_dom::{
    Attribute, QualName, UserAgentStylesheet, ns,
    util::{Color, ToColorColor},
};
use blitz_html::HtmlDocument;
use blitz_traits::{node_id::NodeId, shell::ColorScheme};
use std::collections::HashMap;
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use style::{
    color::{AbsoluteColor, ColorSpace},
    properties::style_structs::InheritedText,
    values::{
        computed::Image,
        generics::{
            color::GenericColor,
            image::{GenericGradient, GenericGradientItem, GenericImage},
        },
    },
};
use style_traits::ToCss;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EmailAppearance {
    pub original: bool,
    pub dark: bool,
    pub background: Color,
    pub foreground: Color,
    pub link: Color,
}

impl Default for EmailAppearance {
    fn default() -> Self {
        Self {
            original: true,
            dark: false,
            background: Color::WHITE,
            foreground: Color::BLACK,
            link: Color::from_rgb8(9, 105, 218),
        }
    }
}

impl EmailAppearance {
    pub fn from_app(app: &crate::AppWindow) -> Self {
        use slint::ComponentHandle;
        Self::of(&app.global::<crate::MessageColors>())
    }

    /// The colors a reader's window shows messages in.
    pub fn of(colors: &crate::MessageColors<'_>) -> Self {
        let convert = |value: slint::Color| {
            Color::from_rgba8(value.red(), value.green(), value.blue(), value.alpha())
        };
        Self {
            original: colors.get_original(),
            dark: colors.get_dark(),
            background: convert(colors.get_background()),
            foreground: convert(colors.get_foreground()),
            link: convert(colors.get_link()),
        }
    }

    /// Tells the look of adapted messages from another one. Whether they show
    /// adapted at all isn't part of it.
    pub fn number(self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.dark.hash(&mut hasher);
        for color in [self.background, self.foreground, self.link] {
            color.components.map(f32::to_bits).hash(&mut hasher);
        }
        hasher.finish()
    }

    pub fn scheme(self) -> ColorScheme {
        if self.dark && !self.original {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        }
    }

    pub fn canvas(self) -> Color {
        if self.original {
            Color::WHITE
        } else {
            self.background.with_alpha(1.0)
        }
    }

    fn background(self, color: Color) -> Color {
        if color.components[3] == 0.0 {
            return color;
        }
        let l = luminance(color);
        let target = luminance(self.background);
        if l > 0.98 {
            self.background.with_alpha(color.components[3])
        } else if self.dark && l > 0.18 {
            // White is the theme's exact surface. Tinted and inset surfaces
            // retain their hue and a little separation from that foundation.
            let level = target + (1.0 - l) * 0.055;
            blend_to_luminance(color, self.background, level)
        } else if !self.dark && l < 0.18 && neutral(color) {
            let level = (target - l * 0.45).max(0.6);
            blend_to_luminance(color, self.background, level)
        } else {
            color
        }
    }

    /// The color text written in `color` shows in on `background`, which the
    /// sender drew as `authored`.
    fn foreground(
        self,
        color: Color,
        background: Backdrop,
        authored: Backdrop,
        large: bool,
    ) -> Color {
        if color.components[3] == 0.0 || background.image {
            return color;
        }
        // What the sender's color needs to stay. One that has to change goes
        // to the contrast of ordinary text, so no heading gets paler.
        let minimum = if large { READABLE_LARGE } else { READABLE };
        if neutral(color) {
            let l = luminance(color);
            // Neutral prose on the reading surface uses the palette. So does
            // text whose background moved past it, such as black on a yellow
            // that is dark now: no shade the sender chose is left to keep.
            // Authored white labels on colored buttons still read, and stay.
            // Text drawn nearly in the color behind it gets no more notice.
            let darkest_kept = if self.dark { 0.45 } else { 0.18 };
            let prose = l < darkest_kept
                && self.reading_surface(background.low)
                && self.reading_surface(background.high);
            if prose
                || (background.contrast(color) < minimum
                    && authored.contrast(color) >= SEEN
                    && authored.is_darker_than(color) != background.suits_light_text())
            {
                let mut text = self.foreground.with_alpha(color.components[3]);
                if self.dark && l > 0.08 {
                    text = mix(text, background.low, 0.2);
                }
                return ensure_contrast(text, background, READABLE);
            }
        }
        let candidate = if same_color(color, Color::from_rgb8(9, 105, 218)) {
            self.link.with_alpha(color.components[3])
        } else if background.contrast(color) >= minimum {
            return color;
        } else {
            color
        };
        ensure_contrast(candidate, background, READABLE)
    }

    /// Whether `surface` has no hue of its own. A theme's background may have
    /// one, and the surfaces adapted to it share it.
    fn reading_surface(self, surface: Color) -> bool {
        let canvas = self.canvas();
        neutral(surface)
            || (!neutral(canvas) && {
                let [r, g, b, _] = surface.components;
                let [canvas_r, canvas_g, canvas_b, _] = canvas.components;
                neutral(Color::new([r - canvas_r, g - canvas_g, b - canvas_b, 1.0]))
            })
    }
}

/// The contrast WCAG 2.2 asks of text in 1.4.3, 4.5:1 and 3:1 for large text,
/// with a margin for CSS serialization and the renderer's conversion to
/// eight-bit color channels.
const READABLE: f32 = 4.55;
const READABLE_LARGE: f32 = 3.05;
/// Text its sender drew with less contrast than this doesn't take the theme's
/// color where it has to change, only as much gray as it needs to be read. The
/// number is our own choice, no standard names one.
const SEEN: f32 = 1.5;

/// Whether WCAG counts text as large, which is from 18 points, or from 14
/// points in bold. A CSS pixel is three quarters of a point.
fn large_text(pixels: f32, weight: f32) -> bool {
    let points = pixels * 0.75;
    points >= 18.0 || (points >= 14.0 && weight >= 700.0)
}

/// A color of a gradient, as the sender wrote it and as it shows.
struct Stop {
    authored: Color,
    shown: Color,
}

#[derive(Clone, Copy)]
struct Backdrop {
    low: Color,
    high: Color,
    image: bool,
}

impl Backdrop {
    fn solid(color: Color) -> Self {
        Self {
            low: color,
            high: color,
            image: false,
        }
    }

    fn over(self, color: Color) -> Self {
        Self {
            low: composite(color, self.low),
            high: composite(color, self.high),
            image: self.image && color.components[3] < 1.0,
        }
    }

    /// This surface under a gradient of `stops`.
    fn under(self, stops: impl Iterator<Item = Color>) -> Self {
        let mut stops: Vec<_> = stops.map(|stop| composite(stop, self.low)).collect();
        stops.sort_by(|a, b| luminance(*a).total_cmp(&luminance(*b)));
        match stops[..] {
            [] => self,
            [low, ..] => Self {
                low,
                high: stops[stops.len() - 1],
                ..self
            },
        }
    }

    fn is_darker_than(self, color: Color) -> bool {
        luminance(color) > (luminance(self.low) + luminance(self.high)) / 2.0
    }

    fn suits_light_text(self) -> bool {
        self.contrast(Color::WHITE) >= self.contrast(Color::BLACK)
    }

    fn contrast(self, color: Color) -> f32 {
        let low = luminance(self.low);
        let high = luminance(self.high);
        let value = luminance(composite(color, self.low));
        if value >= low.min(high) && value <= low.max(high) {
            return 1.0;
        }
        contrast(composite(color, self.low), self.low)
            .min(contrast(composite(color, self.high), self.high))
    }
}

/// The color of an element's text.
#[derive(Clone, Copy)]
struct TextColor {
    /// The style it's part of. Elements that change nothing about their text
    /// share their parent's.
    style: *const InheritedText,
    /// The color the text is to show in.
    shown: Color,
    /// Whether that isn't the sender's color.
    adapted: bool,
}

impl TextColor {
    /// Whether an element inside this one needs a rule to show in `inner`.
    fn needs_rule(self, inner: TextColor) -> bool {
        if self.style == inner.style {
            self.shown != inner.shown
        } else {
            // With a text style of its own it shows its sender's color, or
            // this element's where that style sets none.
            self.adapted || inner.adapted
        }
    }
}

/// What the name of a rule begins with. The sanitizer keeps no `data-` attribute
/// of a sender's.
const RULE: &str = "data-flectar-appearance-";

#[derive(Default)]
pub(crate) struct AppearanceDocument {
    pub colors: EmailAppearance,
    base: String,
    base_sheet: Option<UserAgentStylesheet>,
    overrides: Option<UserAgentStylesheet>,
    /// The elements that have the name of a rule of `overrides` on them.
    named: Vec<NodeId>,
    /// The colors the message was last adapted to, if it hasn't changed since.
    adapted_to: Option<EmailAppearance>,
}

impl AppearanceDocument {
    pub fn new(colors: EmailAppearance) -> Self {
        Self {
            colors,
            ..Self::default()
        }
    }

    /// Show the message in its sender's colors again. The names go with the
    /// rules: the next ones may mean other colors by them.
    fn take_off(&mut self, document: &mut HtmlDocument) {
        if let Some(overrides) = self.overrides.take() {
            document.remove_user_agent_stylesheet(&overrides);
        }
        for id in std::mem::take(&mut self.named) {
            if let Some(element) = document
                .get_node_mut(id)
                .and_then(|node| node.element_data_mut())
            {
                let ours = |attr: &Attribute| attr.name.local.starts_with(RULE);
                element.attrs.retain(|attr| !ours(attr));
            }
        }
    }

    /// Have the rules made again with the next `resolve`, as the reader changed
    /// what is in the message.
    pub fn page_changed(&mut self) {
        self.adapted_to = None;
    }

    /// Style the message, in its colors, and lay it out. While its own styles
    /// stay as they are, as when a picture arrives, so do the rules for them.
    pub fn resolve(&mut self, document: &mut HtmlDocument) {
        if !self.colors.original
            && self.adapted_to == Some(self.colors)
            && !document.restyles_next()
        {
            document.resolve(0.0);
            return;
        }
        self.take_off(document);
        let base = if self.colors.original {
            String::new()
        } else {
            format!(
                "html {{ background-color: {}; }}",
                css_color(self.colors.canvas())
            )
        };
        if base != self.base {
            if let Some(sheet) = self.base_sheet.take() {
                document.remove_user_agent_stylesheet(&sheet);
            }
            if !base.is_empty() {
                let sheet = UserAgentStylesheet::parse(&base);
                document.add_user_agent_stylesheet(sheet.clone());
                self.base_sheet = Some(sheet);
            }
            self.base = base;
        }
        document.resolve(0.0);
        if !self.colors.original && self.adapt_styles(document) {
            document.resolve(0.0);
        }
        // With a style sheet still to come, nothing was styled yet.
        self.adapted_to = (!document.has_pending_critical_resources()).then_some(self.colors);
    }

    /// Adapt the sender's styles, once they are worked out. Returns whether
    /// that changes any, which shows once they are worked out again.
    pub fn adapt_styles(&mut self, document: &mut HtmlDocument) -> bool {
        self.take_off(document);
        // Elements that take the same declarations share a rule, so Blitz can
        // give them one style. Stylo buckets attribute selectors by name. A
        // name for each rule keeps matching linear in the message size; one
        // shared attribute with a value for each rule is quadratic.
        let mut css = String::new();
        let mut rules = HashMap::new();
        let mut named = Vec::new();
        self.adapt(document, |id, _, declarations| {
            if declarations.is_empty() {
                return;
            }
            let next = rules.len();
            let name = rules.entry(declarations).or_insert_with_key(|declarations| {
                let name = format!("{RULE}{next}");
                let _ = writeln!(css, "[{name}] {{{declarations}}}");
                QualName {
                    prefix: None,
                    ns: ns!(),
                    local: name.into(),
                }
            });
            named.push((id, name.clone()));
        });
        if named.is_empty() {
            return false;
        }
        // Set without a mutation, which would lay the message out again. The
        // sheet has every element styled again, and colors change no layout.
        for (id, name) in named {
            if let Some(element) = document
                .get_node_mut(id)
                .and_then(|node| node.element_data_mut())
            {
                element.attrs.set(name, "");
                self.named.push(id);
            }
        }
        let sheet = UserAgentStylesheet::parse(&css);
        document.add_user_agent_stylesheet(sheet.clone());
        self.overrides = Some(sheet);
        true
    }

    /// Give `each` every element of a message as its sender styled it, with the
    /// color its text is to show in and the declarations that adapt it, which
    /// are none for an element that inherits all it needs.
    fn adapt(&self, document: &HtmlDocument, mut each: impl FnMut(NodeId, Color, String)) {
        let canvas = Backdrop::solid(self.colors.canvas());
        let mut stack = vec![(document.root_node().id, canvas, canvas, None)];
        while let Some((id, inherited, authored_inherited, outer)) = stack.pop() {
            let Some(node) = document.get_node(id) else {
                continue;
            };
            let mut backdrop = inherited;
            let mut authored_backdrop = authored_inherited;
            let mut text = outer;
            if let Some(style) = node.element_data().and_then(|_| node.primary_styles()) {
                let foreground = style.clone_color();
                let background = style.get_background();
                let authored_bg = background
                    .background_color
                    .resolve_to_absolute(&foreground)
                    .as_color_color();
                // A photograph's brightness cannot be inferred from CSS. Keep
                // its surface and authored text together, including children.
                let url_image = background.background_image.0.iter().any(has_image);
                let mapped_bg = if url_image {
                    authored_bg
                } else {
                    self.colors.background(authored_bg)
                };
                backdrop = inherited.over(mapped_bg);
                authored_backdrop = authored_inherited.over(authored_bg);
                let (images, stops) = if url_image {
                    (None, Vec::new())
                } else {
                    self.images(&background.background_image.0, &foreground)
                };
                if url_image {
                    backdrop.image = true;
                }
                authored_backdrop.image |= url_image || !stops.is_empty();
                authored_backdrop = authored_backdrop.under(stops.iter().map(|stop| stop.authored));
                backdrop = backdrop.under(stops.iter().map(|stop| stop.shown));
                let authored_fg = foreground.as_color_color();
                let mapped_fg = if !authored_backdrop.image
                    && same_color(authored_fg.with_alpha(1.0), authored_backdrop.low)
                    && same_color(authored_fg.with_alpha(1.0), authored_backdrop.high)
                {
                    // Some preheaders use identical foreground and background
                    // colors to conceal their preview padding.
                    backdrop.low.with_alpha(authored_fg.components[3])
                } else {
                    let font = style.get_font();
                    let large = large_text(
                        font.clone_font_size().computed_size().px(),
                        font.clone_font_weight().value(),
                    );
                    self.colors
                        .foreground(authored_fg, backdrop, authored_backdrop, large)
                };
                let color = TextColor {
                    style: style.get_inherited_text(),
                    shown: mapped_fg,
                    adapted: mapped_fg != authored_fg,
                };
                let mut css = String::new();
                if outer.map_or(color.adapted, |outer: TextColor| outer.needs_rule(color)) {
                    let _ = write!(css, "color: {} !important;", css_color(mapped_fg));
                }
                text = Some(color);
                if mapped_bg != authored_bg || !background.background_color.is_absolute() {
                    let _ = write!(
                        css,
                        "background-color: {} !important;",
                        css_color(mapped_bg)
                    );
                }
                if let Some(images) = images {
                    let _ = write!(css, "background-image: {images} !important;");
                }
                let border = style.get_border();
                for (name, color, width, line) in [
                    (
                        "border-top-color",
                        &border.border_top_color,
                        &border.border_top_width,
                        border.border_top_style,
                    ),
                    (
                        "border-right-color",
                        &border.border_right_color,
                        &border.border_right_width,
                        border.border_right_style,
                    ),
                    (
                        "border-bottom-color",
                        &border.border_bottom_color,
                        &border.border_bottom_width,
                        border.border_bottom_style,
                    ),
                    (
                        "border-left-color",
                        &border.border_left_color,
                        &border.border_left_width,
                        border.border_left_style,
                    ),
                ] {
                    // An element without a border still computes a width.
                    if line.none_or_hidden() || width.0.to_f32_px() <= 0.0 {
                        continue;
                    }
                    let color = color.resolve_to_absolute(&foreground).as_color_color();
                    if neutral(color) && color.components[3] > 0.0 && !backdrop.image {
                        let mapped = mix(self.colors.foreground, backdrop.low, 0.75)
                            .with_alpha(color.components[3]);
                        let _ = write!(css, "{name}: {} !important;", css_color(mapped));
                    }
                }
                each(id, mapped_fg, css);
            }
            stack.extend(
                node.children
                    .iter()
                    .rev()
                    .map(|id| (*id, backdrop, authored_backdrop, text)),
            );
        }
    }

    /// The color each element's text is to show in, from the sender's styles.
    #[cfg(test)]
    pub fn text_colors(&mut self, document: &mut HtmlDocument) -> Vec<(NodeId, Color)> {
        self.take_off(document);
        self.adapted_to = None;
        document.resolve(0.0);
        let mut colors = Vec::new();
        self.adapt(document, |id, color, _| colors.push((id, color)));
        colors
    }

    fn images(&self, images: &[Image], current: &AbsoluteColor) -> (Option<String>, Vec<Stop>) {
        let mut mapped = images.to_vec();
        let mut changed = false;
        let mut stops = Vec::new();
        for image in &mut mapped {
            let GenericImage::Gradient(gradient) = image else {
                continue;
            };
            match gradient.as_mut() {
                GenericGradient::Linear { items, .. } | GenericGradient::Radial { items, .. } => {
                    for item in items.iter_mut() {
                        self.gradient_item(item, current, &mut changed, &mut stops);
                    }
                }
                GenericGradient::Conic { items, .. } => {
                    for item in items.iter_mut() {
                        self.gradient_item(item, current, &mut changed, &mut stops);
                    }
                }
            }
        }
        let css = changed.then(|| {
            mapped
                .iter()
                .map(ToCss::to_css_string)
                .collect::<Vec<_>>()
                .join(",")
        });
        (css, stops)
    }

    fn gradient_item<T>(
        &self,
        item: &mut GenericGradientItem<GenericColor<style::values::computed::Percentage>, T>,
        current: &AbsoluteColor,
        changed: &mut bool,
        stops: &mut Vec<Stop>,
    ) {
        let color = match item {
            GenericGradientItem::SimpleColorStop(color)
            | GenericGradientItem::ComplexColorStop { color, .. } => color,
            GenericGradientItem::InterpolationHint(_) => return,
        };
        let original = color.resolve_to_absolute(current).as_color_color();
        let mapped = self.colors.background(original);
        stops.push(Stop {
            authored: original,
            shown: mapped,
        });
        if mapped != original || !color.is_absolute() {
            let [r, g, b, a] = mapped.components;
            *color = GenericColor::Absolute(AbsoluteColor::new(ColorSpace::Srgb, r, g, b, a));
            *changed = true;
        }
    }
}

fn has_image(image: &Image) -> bool {
    !matches!(image, GenericImage::None | GenericImage::Gradient(_))
}

pub(crate) fn neutral(color: Color) -> bool {
    let [r, g, b, _] = color.components;
    r.max(g).max(b) - r.min(g).min(b) < 0.13
}

fn same_color(a: Color, b: Color) -> bool {
    a.components
        .into_iter()
        .zip(b.components)
        .all(|(a, b)| (a - b).abs() < 0.00001)
}

fn luminance(color: Color) -> f32 {
    color.split().0.relative_luminance()
}

pub(crate) fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn mix(a: Color, b: Color, amount: f32) -> Color {
    a.lerp_rect(b.with_alpha(a.components[3]), amount)
}

pub(crate) fn composite(color: Color, background: Color) -> Color {
    let alpha = color.components[3];
    let mut result = mix(background, color, alpha);
    result.components[3] = 1.0;
    result
}

fn blend_to_luminance(color: Color, target: Color, level: f32) -> Color {
    let decreasing = luminance(color) > luminance(target);
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let mid = (lo + hi) / 2.0;
        if (luminance(mix(color, target, mid)) > level) == decreasing {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    mix(color, target, hi)
}

fn ensure_contrast(color: Color, backdrop: Backdrop, minimum: f32) -> Color {
    if backdrop.contrast(color) >= minimum {
        return color;
    }
    let black = Color::BLACK.with_alpha(color.components[3]);
    let white = Color::WHITE.with_alpha(color.components[3]);
    let pole = if backdrop.contrast(black) > backdrop.contrast(white) {
        black
    } else {
        white
    };
    if backdrop.contrast(pole) < minimum {
        // Preserve authored transparency; it may be a hidden preheader. Never
        // expose concealed content in an attempt to increase its contrast.
        return pole;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let mid = (lo + hi) / 2.0;
        if backdrop.contrast(mix(color, pole, mid)) < minimum {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    mix(color, pole, hi)
}

fn css_color(color: Color) -> String {
    let [r, g, b, a] = color.components;
    format!(
        "rgba({:.5}%,{:.5}%,{:.5}%,{:.5})",
        r * 100.0,
        g * 100.0,
        b * 100.0,
        a
    )
}
