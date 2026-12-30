use anyrender::PaintScene;
use blitz_dom::CollapsedEdge;
use blitz_dom::node::SpecialElementData;
use kurbo::{BezPath, Cap, Circle, Insets, Join, PathEl, Point, Rect, Shape as _, Stroke, Vec2};
use peniko::{Color, Fill};
use smallvec::SmallVec;
use style::color::AbsoluteColor;
use style::values::computed::{BorderStyle, Display, OutlineStyle};
use style::values::specified::box_::{DisplayInside, DisplayOutside};

use crate::{color::ToColorColor as _, kurbo_css::Edge, render::ElementCx};

/// A darker version of a colour (mirrors WebKit/Blink's `Color::Dark`): the
/// brightest channel is reduced by a fixed amount and the others scaled to match,
/// preserving hue.
fn darken(color: Color) -> Color {
    let [r, g, b, a] = color.components;
    let v = r.max(g).max(b);
    if v == 0.0 {
        return color;
    }
    let multiplier = ((v - 0.33) / v).max(0.0);
    Color::new([r * multiplier, g * multiplier, b * multiplier, a])
}

/// A lighter version of a colour (mirrors WebKit/Blink's `Color::Light`): the
/// brightest channel is increased by a fixed amount and the others scaled to
/// match, preserving hue.
fn lighten(color: Color) -> Color {
    let [r, g, b, a] = color.components;
    let v = r.max(g).max(b);
    if v == 0.0 {
        // Pure black: WebKit uses a fixed dark grey (0x545454).
        return Color::new([0.33, 0.33, 0.33, a]);
    }
    let multiplier = (v + 0.33).min(1.0) / v;
    Color::new([r * multiplier, g * multiplier, b * multiplier, a])
}

/// The colour of a single edge of an `inset`/`outset` border.
///
/// An `outset` border is raised: the top/left edges use the "lighter" shade and
/// the bottom/right edges the "darker" shade (`inset` is the reverse). The
/// shading matches Blink's `CalculateInsetOutsetColor`:
///
/// * A very dark colour (no brighter than `rgb(32, 32, 32)`) is lightened on
///   its darker edge and lightened twice on its lighter one, so black bevels
///   between `#545454` and `#a8a8a8`.
/// * Otherwise the darker edge is darkened, and the lighter edge lightened
///   unless the colour is very light (brighter than `rgb(235, 235, 235)`).
fn beveled_edge_color(color: Color, edge: Edge, inset: bool) -> Color {
    // Relative luminances of rgb(32, 32, 32) and rgb(235, 235, 235).
    const DARK_LUMINANCE: f32 = 0.014443844;
    const LIGHT_LUMINANCE: f32 = 0.83077;

    let top_or_left = matches!(edge, Edge::Top | Edge::Left);
    let darker_edge = top_or_left == inset;
    let luminance = color.split().0.relative_luminance();
    if luminance <= DARK_LUMINANCE {
        let lighter = lighten(color);
        return if darker_edge {
            lighter
        } else {
            lighten(lighter)
        };
    }
    if darker_edge {
        darken(color)
    } else if luminance > LIGHT_LUMINANCE {
        color
    } else {
        lighten(color)
    }
}

/// Whether a box is a table, a table part or a caption (Blink's
/// `IsDisplayTableType`).
fn is_table_type(display: Display) -> bool {
    display.inside() == DisplayInside::Table
        || matches!(
            display.outside(),
            DisplayOutside::InternalTable | DisplayOutside::TableCaption
        )
}

/// The (outer half, inner half) colours of a single edge of a `groove`/`ridge`
/// border.
///
/// A `groove` looks carved into the page: its outer half is shaded like `inset`
/// and its inner half like `outset`. `ridge` is the reverse (raised).
fn grooved_edge_colors(color: Color, edge: Edge, ridge: bool) -> (Color, Color) {
    let outer = beveled_edge_color(color, edge, !ridge);
    let inner = beveled_edge_color(color, edge, ridge);
    (outer, inner)
}

/// The `(dash, gap)` lengths of a dashed border, as multiples of the border
/// thickness.
///
/// Matches Chrome: borders that are at least 3px use a 2:1 dash-to-gap ratio,
/// while thinner borders use longer dashes and gaps (3:2) so they still read as
/// dashes rather than dots or a solid line. `thickness` and `scale` are in device
/// pixels; the 3px threshold is applied in CSS pixels.
fn dashed_ratios(thickness: f64, scale: f64) -> (f64, f64) {
    if thickness >= 3.0 * scale {
        (2.0, 1.0)
    } else {
        (3.0, 2.0)
    }
}

/// The gap that fits a whole number of dashes along an open line of `length`,
/// starting and ending with a dash, closest to `gap` (Blink's
/// `SelectBestDashGap`).
fn best_dash_gap(length: f64, dash: f64, gap: f64) -> f64 {
    let fewer = ((length + gap) / (dash + gap)).floor().max(2.0);
    let gap_for = |dashes: f64| (length - dashes * dash) / (dashes - 1.0);
    let (fewer_gap, more_gap) = (gap_for(fewer), gap_for(fewer + 1.0));
    if more_gap <= 0.0 || (fewer_gap - gap).abs() < (more_gap - gap).abs() {
        fewer_gap
    } else {
        more_gap
    }
}

/// Return `count` points spaced `spacing` apart (by arc length) along `path`,
/// starting at its beginning. Used to place dots along a rounded border.
fn sample_points_along_path(path: &BezPath, spacing: f64, count: usize) -> Vec<Point> {
    // Flatten to a polyline so we can walk it by arc length.
    let mut poly: Vec<Point> = Vec::new();
    kurbo::flatten(path.iter(), 0.1, |el| match el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => poly.push(p),
        PathEl::ClosePath => {
            if let Some(&first) = poly.first() {
                poly.push(first);
            }
        }
        _ => {}
    });

    let mut points = Vec::with_capacity(count);
    if poly.len() < 2 {
        return points;
    }

    let mut seg = 0;
    let mut seg_start = 0.0;
    let mut seg_len = (poly[1] - poly[0]).hypot();
    for i in 0..count {
        let target = i as f64 * spacing;
        while seg + 2 < poly.len() && target > seg_start + seg_len {
            seg_start += seg_len;
            seg += 1;
            seg_len = (poly[seg + 1] - poly[seg]).hypot();
        }
        let t = if seg_len > 0.0 {
            ((target - seg_start) / seg_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        points.push(poly[seg].lerp(poly[seg + 1], t));
    }
    points
}

impl ElementCx<'_, '_> {
    /// Draw all borders for a node
    pub(crate) fn draw_border(&self, scene: &mut impl PaintScene) {
        if self.border_painted_by_table() {
            return;
        }
        let style = &*self.style;
        let border = style.get_border();
        let current_color = style.clone_color();

        // Fast path: a uniform-width, single-color solid border whose corners are
        // all circular arcs (equal x and y radius — sharp rectangles, ordinary
        // rounded rectangles and circles all qualify) can be drawn as a single
        // stroke along its center-line instead of a fill per edge. Besides being
        // faster, this works around Vello seam artifacts at the quarter-arc joins
        // when a thin circular/elliptical border is drawn as the
        // border-box/padding-box annulus.
        //
        // A full ellipse (`border-radius: 50%` on a non-square box) has the same
        // seam problem but no rounded-rect representation, so it is stroked as an
        // ellipse.
        let all_solid = border.border_top_style == BorderStyle::Solid
            && border.border_right_style == BorderStyle::Solid
            && border.border_bottom_style == BorderStyle::Solid
            && border.border_left_style == BorderStyle::Solid;
        if all_solid {
            let color = border
                .border_top_color
                .resolve_to_absolute(&current_color)
                .as_srgb_color();
            let same_color = [
                &border.border_right_color,
                &border.border_bottom_color,
                &border.border_left_color,
            ]
            .iter()
            .all(|c| c.resolve_to_absolute(&current_color).as_srgb_color() == color);
            let bw = self.frame.border_width;
            let uniform_width = bw.x0 == bw.y0 && bw.x0 == bw.x1 && bw.x0 == bw.y1 && bw.x0 > 0.0;
            if same_color && uniform_width && color.components[3] > 0.0 {
                let bb = self.frame.border_box;
                let pb = self.frame.padding_box;
                let width = (bb.width() - pb.width()) / 2.0;
                // Miter join keeps sharp corners square. It has no effect on rounded
                // corners, whose arcs meet the straight edges tangentially.
                let stroke = Stroke::new(width).with_join(Join::Miter);

                if self.frame.is_uniform_corner_border() {
                    let radii = self.frame.border_radii;
                    // The stroke matches the CSS border shape only when each corner is
                    // sharp or its radius is at least the border width (outer radius
                    // `r`, inner radius `r - width`, concentric). For 0 < r < width CSS
                    // draws a rounded outer edge against a sharp inner corner, which a
                    // stroke can't represent — leave those to the per-edge fill.
                    let is_exact = |r: Vec2| r.x == 0.0 || r.x >= width;
                    let stroke_is_exact = is_exact(radii.top_left)
                        && is_exact(radii.top_right)
                        && is_exact(radii.bottom_right)
                        && is_exact(radii.bottom_left);
                    if stroke_is_exact {
                        let half_width = width / 2.0;
                        // Center-line rect, and corner radii shrunk to match.
                        let centerline_box = bb - Insets::uniform(half_width);
                        let centerline_radius = |r: Vec2| (r.x - half_width).max(0.0);
                        let radii = kurbo::RoundedRectRadii::new(
                            centerline_radius(radii.top_left),
                            centerline_radius(radii.top_right),
                            centerline_radius(radii.bottom_right),
                            centerline_radius(radii.bottom_left),
                        );
                        let rr = kurbo::RoundedRect::from_rect(centerline_box, radii);
                        scene.stroke(&stroke, self.transform, color, None, &rr);
                        return;
                    }
                } else if self.frame.is_elliptical_border() {
                    // Center-line radii, straight from the boxes.
                    let rx = (bb.width() + pb.width()) / 4.0;
                    let ry = (bb.height() + pb.height()) / 4.0;
                    let e = kurbo::Ellipse::new(bb.center(), (rx, ry), 0.0);
                    scene.stroke(&stroke, self.transform, color, None, &e);
                    return;
                }
            }
        }

        // (colour, path) pairs to be filled. Several entries may share a colour;
        // they are grouped before filling so that adjacent same-coloured regions
        // are drawn together, avoiding anti-aliasing seams between them.
        //
        // At most 8 entries: 4 edges, each of which can contribute 2 (the outer
        // and inner halves of a `groove`/`ridge`).
        let mut borders: SmallVec<[(Color, BezPath); 8]> = SmallVec::new();

        // Like Blink (`ComputedStyleUtils::BorderSideColor`), an `inset`,
        // `outset`, `groove` or `ridge` edge resolves `currentcolor` against
        // rgb(238, 238, 238) instead of the text colour, unless the box is a
        // table or a table part. This is what makes a default `<hr>`, whose
        // text colour is gray, pale.
        let bevel_current_color = if is_table_type(style.clone_display()) {
            current_color
        } else {
            AbsoluteColor::srgb_legacy(238, 238, 238, 1.0)
        };

        for &edge in &[Edge::Top, Edge::Right, Edge::Bottom, Edge::Left] {
            let (color, edge_style) = match edge {
                Edge::Top => (&border.border_top_color, border.border_top_style),
                Edge::Right => (&border.border_right_color, border.border_right_style),
                Edge::Bottom => (&border.border_bottom_color, border.border_bottom_style),
                Edge::Left => (&border.border_left_color, border.border_left_style),
            };
            let current_color = match edge_style {
                BorderStyle::Inset
                | BorderStyle::Outset
                | BorderStyle::Groove
                | BorderStyle::Ridge => &bevel_current_color,
                _ => &current_color,
            };
            let color = color.resolve_to_absolute(current_color).as_srgb_color();

            if color.components[3] <= 0.0 {
                continue;
            }

            match edge_style {
                // `none`/`hidden` produce a zero-width border during layout, but
                // guard against drawing them anyway.
                BorderStyle::None | BorderStyle::Hidden => {}

                // Dashed and dotted edges are drawn immediately as their own
                // (clipped) shapes rather than being batched with the solid edges.
                BorderStyle::Dotted => self.draw_dotted_border_edge(scene, edge, color),
                BorderStyle::Dashed => self.draw_dashed_border_edge(scene, edge, color),

                // A double border is two solid lines separated by a gap, splitting
                // the border width into three equal parts (outer line / gap / inner
                // line). Both lines share a color, so both rings are placed into a
                // single path.
                BorderStyle::Double => {
                    // Needs at least 3px (one device pixel per line and per gap) to
                    // render as two lines; thinner borders fall back to a solid
                    // fill, matching browser behaviour.
                    let path = if self.edge_width(edge) < 3.0 * self.scale {
                        self.frame.border_edge_shape(edge)
                    } else {
                        let mut path = self
                            .frame
                            .border_slice(0.0, 1.0 / 3.0)
                            .border_edge_shape(edge);
                        path.extend(
                            &self
                                .frame
                                .border_slice(2.0 / 3.0, 1.0)
                                .border_edge_shape(edge),
                        );
                        path
                    };
                    borders.push((color, path));
                }

                // `inset`/`outset` are solid, but each edge is shaded lighter or
                // darker to give a bevelled (3D) appearance.
                BorderStyle::Inset | BorderStyle::Outset => {
                    let inset = edge_style == BorderStyle::Inset;
                    let shade = beveled_edge_color(color, edge, inset);
                    borders.push((shade, self.frame.border_edge_shape(edge)));
                }

                // `groove`/`ridge` split each edge into an outer and an inner half,
                // each shaded as if it were `inset`/`outset`, producing a carved or
                // raised ridge.
                BorderStyle::Groove | BorderStyle::Ridge => {
                    let ridge = edge_style == BorderStyle::Ridge;
                    let (outer, inner) = grooved_edge_colors(color, edge, ridge);
                    borders.push((
                        outer,
                        self.frame.border_slice(0.0, 0.5).border_edge_shape(edge),
                    ));
                    borders.push((
                        inner,
                        self.frame.border_slice(0.5, 1.0).border_edge_shape(edge),
                    ));
                }

                // Solid fills the whole edge region with the border colour.
                BorderStyle::Solid => {
                    borders.push((color, self.frame.border_edge_shape(edge)));
                }
            }
        }

        if borders.is_empty() {
            return;
        }

        // Group together identical colors by sorting, then fill each group as a
        // single path.
        borders.sort_unstable_by(|a, b| {
            a.0.components
                .partial_cmp(&b.0.components)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut start = 0;
        while start < borders.len() {
            let color = borders[start].0;
            let mut path = std::mem::take(&mut borders[start].1);
            let mut next = start + 1;
            while next < borders.len() && borders[next].0 == color {
                path.extend(&borders[next].1);
                next += 1;
            }
            scene.fill(Fill::NonZero, self.transform, color, None, &path);
            start = next;
        }
    }

    /// The border width (in device pixels) of a single edge.
    fn edge_width(&self, edge: Edge) -> f64 {
        match edge {
            Edge::Top => self.frame.border_width.y0,
            Edge::Bottom => self.frame.border_width.y1,
            Edge::Left => self.frame.border_width.x0,
            Edge::Right => self.frame.border_width.x1,
        }
    }

    /// Draw a single `dashed` border edge.
    ///
    /// The dashes are produced by stroking the centre line of the border with a
    /// dash pattern (butt caps give them flat, square ends). Everything is clipped
    /// to the edge's region (the same trapezoid used by the solid path) so corners
    /// are mitred, adjacent edges of different colors don't overlap, and any
    /// border-radius is respected.
    fn draw_dashed_border_edge(&self, scene: &mut impl PaintScene, edge: Edge, color: Color) {
        let thickness = self.edge_width(edge);
        if thickness <= 0.0 {
            return;
        }

        let (dash_ratio, gap_ratio) = dashed_ratios(thickness, self.scale);

        // Work out the centre line to stroke and the dash/gap lengths along it.
        let (centerline, dash, gap) = if self.frame.has_border_radius() {
            // Rounded corners: stroke the rounded centre line running through the
            // whole perimeter. Every edge uses the same centre line and pattern, so
            // dashes stay continuous and aligned as they wrap around each corner.
            // Dash and gap keep their ratio, sized so a whole number of periods fit
            // exactly around the perimeter (kurbo merges the dash across the seam).
            let mut centerline = self.frame.border_slice(0.0, 0.5).padding_box_path();
            centerline.close_path();
            let perimeter = centerline.perimeter(0.1);
            if perimeter <= 0.0 {
                return;
            }
            let period0 = (dash_ratio + gap_ratio) * thickness;
            let count = (perimeter / period0).round().max(1.0);
            let period = perimeter / count;
            let dash = period * dash_ratio / (dash_ratio + gap_ratio);
            (centerline, dash, period - dash)
        } else {
            // Square corners: stroke a straight line through the middle of the edge,
            // corner to corner. Dash and gap keep their ratio but are scaled so the
            // edge both starts and ends with a dash (covering the corners).
            let bb = self.frame.border_box;
            let half = thickness / 2.0;
            let (start, end, length) = match edge {
                Edge::Top => (
                    Point::new(bb.x0, bb.y0 + half),
                    Point::new(bb.x1, bb.y0 + half),
                    bb.width(),
                ),
                Edge::Bottom => (
                    Point::new(bb.x0, bb.y1 - half),
                    Point::new(bb.x1, bb.y1 - half),
                    bb.width(),
                ),
                Edge::Left => (
                    Point::new(bb.x0 + half, bb.y0),
                    Point::new(bb.x0 + half, bb.y1),
                    bb.height(),
                ),
                Edge::Right => (
                    Point::new(bb.x1 - half, bb.y0),
                    Point::new(bb.x1 - half, bb.y1),
                    bb.height(),
                ),
            };
            if length <= 0.0 {
                return;
            }
            let dash0 = dash_ratio * thickness;
            let gap0 = gap_ratio * thickness;
            // `count` dashes with `count - 1` gaps between them.
            let count = ((length + gap0) / (dash0 + gap0)).round().max(1.0);
            let r = dash_ratio / gap_ratio;
            let gap = length / (count * r + count - 1.0);

            let mut line = BezPath::new();
            line.move_to(start);
            line.line_to(end);
            (line, r * gap, gap)
        };

        let stroke = Stroke::new(thickness)
            .with_caps(Cap::Butt)
            .with_dashes(0.0, [dash, gap]);
        let clip = self.frame.border_edge_shape(edge);
        scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
        scene.stroke(&stroke, self.transform, color, None, &centerline);
        scene.pop_layer();
    }

    /// Draw a single `dotted` border edge.
    ///
    /// Dots are filled circles (diameter == border thickness). Unlike dashes they
    /// can't be produced by stroking, because kurbo doesn't emit zero-length dashes
    /// (so a round-capped dash pattern would render nothing); drawing them
    /// explicitly also lets us anchor a dot in each square corner. Everything is
    /// clipped to the edge's region, as for the other styles.
    fn draw_dotted_border_edge(&self, scene: &mut impl PaintScene, edge: Edge, color: Color) {
        let thickness = self.edge_width(edge);
        if thickness <= 0.0 {
            return;
        }
        let radius = thickness / 2.0;

        let mut path = BezPath::new();
        if self.frame.has_border_radius() {
            // Rounded corners: dots spaced evenly around the rounded centre line so
            // the ring wraps seamlessly around the corners.
            let mut centerline = self.frame.border_slice(0.0, 0.5).padding_box_path();
            centerline.close_path();
            let perimeter = centerline.perimeter(0.1);
            if perimeter <= 0.0 {
                return;
            }
            let count = (perimeter / (2.0 * thickness)).round().max(1.0);
            let spacing = perimeter / count;
            for center in sample_points_along_path(&centerline, spacing, count as usize) {
                path.extend(Circle::new(center, radius).path_elements(0.1));
            }
        } else {
            // Square corners: a dot is anchored in each corner (both ends of the
            // edge, inset by the radius so it sits snugly in the corner) and the
            // rest are spread evenly between them.
            let bb = self.frame.border_box;
            let length = match edge {
                Edge::Top | Edge::Bottom => bb.width(),
                Edge::Left | Edge::Right => bb.height(),
            };
            if length <= 0.0 {
                return;
            }
            let dot_center = |along: f64| -> Point {
                match edge {
                    Edge::Top => Point::new(bb.x0 + along, bb.y0 + radius),
                    Edge::Bottom => Point::new(bb.x0 + along, bb.y1 - radius),
                    Edge::Left => Point::new(bb.x0 + radius, bb.y0 + along),
                    Edge::Right => Point::new(bb.x1 - radius, bb.y0 + along),
                }
            };

            let span = length - thickness;
            if span <= 0.0 {
                // Edge too short to fit two dots; place a single centred dot.
                let center = dot_center(length / 2.0);
                path.extend(Circle::new(center, radius).path_elements(0.1));
            } else {
                // Aim for a centre-to-centre spacing of about two dot diameters,
                // then adjust it so the first and last dots land in the corners.
                let gaps = (span / (2.0 * thickness)).round().max(1.0) as usize;
                let spacing = span / gaps as f64;
                for i in 0..=gaps {
                    let center = dot_center(radius + i as f64 * spacing);
                    path.extend(Circle::new(center, radius).path_elements(0.1));
                }
            }
        }

        let clip = self.frame.border_edge_shape(edge);
        scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
        scene.fill(Fill::NonZero, self.transform, color, None, &path);
        scene.pop_layer();
    }

    /// Whether a table paints this element's border in the collapsed model,
    /// for the table box itself and for each of its cells. Out-of-flow
    /// children take no part in the table grid and keep their own border.
    pub(crate) fn border_painted_by_table(&self) -> bool {
        let collapsed = |data: &SpecialElementData| matches!(data, SpecialElementData::TableRoot(table) if table.collapsed_borders.is_some());
        let id = self.node.id;
        collapsed(&self.element.special_data)
            || self
                .node
                .layout_parent
                .get()
                .and_then(|parent| self.context.dom.get_node(parent))
                .and_then(|parent| parent.element_data())
                .is_some_and(|parent| match &parent.special_data {
                    SpecialElementData::TableRoot(table) => {
                        table.collapsed_borders.is_some()
                            && !table.oof_children.iter().any(|&(child, _)| child == id)
                    }
                    _ => false,
                })
    }

    /// Paint the resolved borders of a `border-collapse: collapse` table, on
    /// top of its cells' backgrounds. Each edge is centred on its grid line
    /// and painted once, merging runs of identical segments so long borders
    /// are single shapes without seams.
    pub(crate) fn draw_collapsed_table_borders(&self, scene: &mut impl PaintScene) {
        let SpecialElementData::TableRoot(table) = &self.element.special_data else {
            return;
        };
        let Some(borders) = &table.collapsed_borders else {
            return;
        };
        let grid_info = table.computed_grid_info.borrow();
        let Some(grid_info) = grid_info.as_ref() else {
            return;
        };
        let (columns, rows) = (&grid_info.columns.positions, &grid_info.rows.positions);
        let (column_count, row_count) = (borders.columns, borders.rows);
        if column_count == 0
            || row_count == 0
            || columns.len() < column_count
            || rows.len() < row_count
        {
            return;
        }

        let rtl = table.rtl;
        // Grid line positions in the table's border box, in device pixels. Vertical lines are
        // numbered in column order, which runs right to left in RTL tables.
        // Layout rounds the cells' edges to device pixels where they are in the
        // document, so rounding the lines the same way keeps borders on the
        // cells' edges instead of smearing them across two pixels.
        let scale = self.scale as f32;
        let device_edge = self.context.dom.device_edges(self.node.id);
        let column_line = |line: usize| -> f64 {
            let line = match (rtl, line < column_count) {
                (false, true) => columns[line].start,
                (false, false) => columns[column_count - 1].end,
                (true, true) => columns[line].end,
                (true, false) => columns[column_count - 1].start,
            };
            f64::from(device_edge(taffy::Point { x: line, y: 0.0 }).x)
        };
        let row_line = |line: usize| -> f64 {
            let line = if line < row_count {
                rows[line].start
            } else {
                rows[row_count - 1].end
            };
            f64::from(device_edge(taffy::Point { x: 0.0, y: line }).y)
        };
        let before = |edge: &CollapsedEdge| f64::from(borders.device_extent(edge, scale).0);
        let after = |edge: &CollapsedEdge| f64::from(borders.device_extent(edge, scale).1);
        // The physical extent of a vertical edge to the left and right of its line.
        let vertical_extent = |edge: &CollapsedEdge| -> (f64, f64) {
            let (before, after) = (before(edge), after(edge));
            if rtl {
                (after, before)
            } else {
                (before, after)
            }
        };
        // How far the vertical edges meeting horizontal line `line` at vertical
        // line `joint` reach to the left and right, so corners are covered.
        let joint_extent = |line: usize, joint: usize| -> (f64, f64) {
            let above = line
                .checked_sub(1)
                .and_then(|row| borders.vertical(row, joint));
            let below = (line < row_count)
                .then(|| borders.vertical(line, joint))
                .flatten();
            [above, below]
                .into_iter()
                .flatten()
                .map(vertical_extent)
                .fold((0.0, 0.0), |(l, r), (el, er)| {
                    (f64::max(l, el), f64::max(r, er))
                })
        };

        // Each edge's colour comes from the box that won it, as it is now.
        let doc = self.context.dom;
        let painted = |edge: &CollapsedEdge| (*edge, edge.color(doc));
        // Adjacent edges merge into one run when they paint the same way.
        // Dashes and dots are laid out per cell edge, as in browsers, so each
        // edge starts and ends with a dash.
        let same = |(a, a_color): &(CollapsedEdge, AbsoluteColor),
                    (b, b_color): &(CollapsedEdge, AbsoluteColor)| {
            a.width == b.width
                && a.style == b.style
                && a_color == b_color
                && !matches!(a.style, BorderStyle::Dashed | BorderStyle::Dotted)
        };

        // Horizontal lines, merged along each line.
        for line in 0..=row_count {
            let y = row_line(line);
            let mut run: Option<((CollapsedEdge, AbsoluteColor), f64, f64)> = None;
            for column in 0..=column_count {
                let edge = (column < column_count)
                    .then(|| borders.horizontal(line, column))
                    .flatten();
                let segment = edge.map(|edge| {
                    let (start, end) = (column_line(column), column_line(column + 1));
                    let (start_left, start_right) = joint_extent(line, column);
                    let (end_left, end_right) = joint_extent(line, column + 1);
                    let (x0, x1) = if rtl {
                        (end - end_left, start + start_right)
                    } else {
                        (start - start_left, end + end_right)
                    };
                    (painted(edge), x0, x1)
                });
                run = match (run, segment) {
                    (Some((edge, x0, x1)), Some((next, n0, n1))) if same(&edge, &next) => {
                        Some((edge, x0.min(n0), x1.max(n1)))
                    }
                    (finished, next) => {
                        if let Some(((edge, color), x0, x1)) = finished {
                            let rect = Rect::new(x0, y - before(&edge), x1, y + after(&edge));
                            self.fill_collapsed_edge(scene, &edge, color, rect, true);
                        }
                        next
                    }
                };
            }
        }

        // A horizontal edge that outranks the vertical ones meeting it owns their
        // joint: vertical lines stop at its extent instead of cutting through it.
        let horizontal_owner = |line: usize, joint: usize| -> Option<&CollapsedEdge> {
            let left = joint
                .checked_sub(1)
                .and_then(|c| borders.horizontal(line, c));
            let right = (joint < column_count)
                .then(|| borders.horizontal(line, joint))
                .flatten();
            let above = line.checked_sub(1).and_then(|r| borders.vertical(r, joint));
            let below = (line < row_count)
                .then(|| borders.vertical(line, joint))
                .flatten();
            let owner = [left, right]
                .into_iter()
                .flatten()
                .reduce(|a, b| if b.outranks(a) { b } else { a })?;
            [above, below]
                .into_iter()
                .flatten()
                .all(|vertical| owner.outranks(vertical))
                .then_some(owner)
        };

        // Vertical lines, merged down each line where segments touch.
        for line in 0..=column_count {
            let x = column_line(line);
            let mut run: Option<((CollapsedEdge, AbsoluteColor), f64, f64)> = None;
            for row in 0..=row_count {
                let segment = (row < row_count)
                    .then(|| borders.vertical(row, line))
                    .flatten()
                    .and_then(|edge| {
                        let y0 = row_line(row) + horizontal_owner(row, line).map_or(0.0, after);
                        let y1 =
                            row_line(row + 1) - horizontal_owner(row + 1, line).map_or(0.0, before);
                        (y1 > y0).then(|| (painted(edge), y0, y1))
                    });
                run = match (run, segment) {
                    (Some((edge, y0, y1)), Some((next, n0, n1)))
                        if same(&edge, &next) && n0 <= y1 =>
                    {
                        Some((edge, y0, n1))
                    }
                    (finished, next) => {
                        if let Some(((edge, color), y0, y1)) = finished {
                            let (left, right) = vertical_extent(&edge);
                            let rect = Rect::new(x - left, y0, x + right, y1);
                            self.fill_collapsed_edge(scene, &edge, color, rect, false);
                        }
                        next
                    }
                };
            }
        }
    }

    /// Fill one merged collapsed edge the way Blink paints collapsed borders
    /// (`table_painters.cc`): each edge is a top (horizontal) or left
    /// (vertical) box side, `inset` paints as `ridge` and `outset` as `groove`
    /// (CSS 2.1 §17.6.3), and patterns are laid out in device pixels, as `rect` is.
    fn fill_collapsed_edge(
        &self,
        scene: &mut impl PaintScene,
        edge: &CollapsedEdge,
        color: AbsoluteColor,
        rect: Rect,
        horizontal: bool,
    ) {
        let color = color.as_srgb_color();
        if color.components[3] <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let (thickness, length) = if horizontal {
            (rect.height(), rect.width())
        } else {
            (rect.width(), rect.height())
        };
        let piece = |offset: f64, size: f64, cross: f64, cross_size: f64| {
            if horizontal {
                Rect::new(
                    rect.x0 + offset,
                    rect.y0 + cross,
                    rect.x0 + offset + size,
                    rect.y0 + cross + cross_size,
                )
            } else {
                Rect::new(
                    rect.x0 + cross,
                    rect.y0 + offset,
                    rect.x0 + cross + cross_size,
                    rect.y0 + offset + size,
                )
            }
        };

        let style = match edge.style {
            BorderStyle::Inset => BorderStyle::Ridge,
            BorderStyle::Outset => BorderStyle::Groove,
            style => style,
        };
        // Blink's `BorderEdge::EffectiveStyle`: too thin to show their detail,
        // doubles and bevels paint solid.
        let style = match style {
            BorderStyle::Double if thickness < 3.0 => BorderStyle::Solid,
            BorderStyle::Ridge | BorderStyle::Groove if thickness <= 1.0 => BorderStyle::Solid,
            style => style,
        };

        let mut path = BezPath::new();
        match style {
            BorderStyle::Ridge | BorderStyle::Groove => {
                // An outer half (rounded up) and an inner half, shaded as the
                // top or left side of `inset` and `outset` borders.
                let side = if horizontal { Edge::Top } else { Edge::Left };
                let (outer, inner) = grooved_edge_colors(color, side, style == BorderStyle::Ridge);
                let split = (thickness / 2.0).ceil();
                let mut inner_path = BezPath::new();
                path.extend(piece(0.0, length, 0.0, split).path_elements(0.1));
                inner_path.extend(piece(0.0, length, split, thickness - split).path_elements(0.1));
                scene.fill(Fill::NonZero, self.transform, outer, None, &path);
                scene.fill(Fill::NonZero, self.transform, inner, None, &inner_path);
                return;
            }
            BorderStyle::Dotted if thickness > 3.0 => {
                // Round dots, the first and last touching the ends.
                let radius = thickness / 2.0;
                let step = if length < 2.0 * thickness {
                    f64::INFINITY
                } else {
                    best_dash_gap(length, thickness, thickness) + thickness
                };
                let mut center = radius;
                while center <= length - radius + 0.01 {
                    let dot = if horizontal {
                        Point::new(rect.x0 + center, rect.y0 + radius)
                    } else {
                        Point::new(rect.x0 + radius, rect.y0 + center)
                    };
                    path.extend(Circle::new(dot, radius).path_elements(0.1));
                    center += step;
                }
            }
            BorderStyle::Dashed | BorderStyle::Dotted => {
                // Thin dots are square dashes as long as they are wide.
                let (dash, gap) = match style {
                    BorderStyle::Dashed => {
                        let (dash, gap) = dashed_ratios(thickness, 1.0);
                        (dash * thickness, gap * thickness)
                    }
                    _ => (thickness, thickness),
                };
                if length <= 2.0 * dash {
                    // No room for two dashes: Blink draws a solid line.
                    path.extend(rect.path_elements(0.1));
                } else {
                    // Dashes at both ends, spaced as close to `gap` as fits.
                    let (dash, gap) = if length <= 2.0 * dash + gap {
                        let fit = length / (2.0 * dash + gap);
                        (dash * fit, gap * fit)
                    } else {
                        (dash, best_dash_gap(length, dash, gap))
                    };
                    let mut offset = 0.0;
                    while offset < length - 0.01 {
                        let size = dash.min(length - offset);
                        path.extend(piece(offset, size, 0.0, thickness).path_elements(0.1));
                        offset += dash + gap;
                    }
                }
            }
            BorderStyle::Double => {
                let line = (thickness / 3.0).round().max(1.0);
                path.extend(piece(0.0, length, 0.0, line).path_elements(0.1));
                path.extend(piece(0.0, length, thickness - line, line).path_elements(0.1));
            }
            _ => path.extend(rect.path_elements(0.1)),
        }
        scene.fill(Fill::NonZero, self.transform, color, None, &path);
    }

    /// ❌ dotted - Defines a dotted border
    /// ❌ dashed - Defines a dashed border
    /// ✅ solid - Defines a solid border
    /// ❌ double - Defines a double border
    /// ❌ groove - Defines a 3D grooved border. The effect depends on the border-color value
    /// ❌ ridge - Defines a 3D ridged border. The effect depends on the border-color value
    /// ❌ inset - Defines a 3D inset border. The effect depends on the border-color value
    /// ❌ outset - Defines a 3D outset border. The effect depends on the border-color value
    /// ✅ none - Defines no border
    /// ✅ hidden - Defines a hidden border
    pub(crate) fn draw_outline(&self, scene: &mut impl PaintScene) {
        let outline = self.style.get_outline();

        let current_color = self.style.clone_color();
        let color = outline
            .outline_color
            .resolve_to_absolute(&current_color)
            .as_srgb_color();

        let style = match outline.outline_style {
            OutlineStyle::Auto => return,
            OutlineStyle::BorderStyle(style) => style,
        };

        let path = match style {
            BorderStyle::None | BorderStyle::Hidden => return,
            BorderStyle::Solid => self.frame.outline(),

            // TODO: Implement other border styles
            BorderStyle::Inset
            | BorderStyle::Groove
            | BorderStyle::Outset
            | BorderStyle::Ridge
            | BorderStyle::Dotted
            | BorderStyle::Dashed
            | BorderStyle::Double => self.frame.outline(),
        };

        scene.fill(Fill::NonZero, self.transform, color, None, &path);
    }
}
