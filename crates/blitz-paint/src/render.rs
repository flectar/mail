mod background;
mod border;
mod box_shadow;
mod clip_path;
mod form_controls;
mod inline_box;
mod mask;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::kurbo_css::CssBox;
use crate::color::{Color, ToColorColor};
use crate::debug_overlay::render_debug_overlay;
use crate::filters::convert_filters;
use crate::kurbo_css::NonUniformRoundedRectRadii;
use crate::layers::LayerManager;
use crate::sizing::compute_object_fit;
use crate::text::DrawTextContext;
use crate::{ACTIVE_MATCH_COLOR, CustomWidgetSceneMap, MATCH_COLOR, SELECTION_COLOR};
use anyrender::{PaintScene, Scene};
use blitz_dom::node::{
    ListItemLayout, ListItemLayoutPosition, Marker, NodeData, RasterImageData, RasterImageStrip,
    SpecialElementData, TextInputData, TextNodeData,
};
use blitz_dom::{BaseDocument, ElementData, Node, NodeId, local_name};
use blitz_traits::devtools::DevtoolSettings;

use style::values::computed::{BorderCornerRadius, ColorOrAuto};
use style::{
    computed_values::direction::T as Direction,
    dom::TElement,
    properties::{
        ComputedValues, generated::longhands::visibility::computed_value::T as StyloVisibility,
        style_structs::Font,
    },
    values::{
        computed::{CSSPixelLength, Contain, Overflow},
        specified::box_::{DisplayInside, DisplayOutside},
        specified::image::ImageRendering,
    },
};

use kurbo::{self, Affine, BezPath, Insets, Point, Rect, Shape, Size, Stroke, Vec2};

/// How far past the viewport (in CSS px) elements are still painted, for ink that
/// their boxes leave out.
const CULL_MARGIN: f64 = 64.0;
use peniko::{self, Fill, ImageData, ImageSampler};
use taffy::Layout;

/// A short-lived struct which holds a bunch of parameters for rendering a scene so
/// that we don't have to pass them down as parameters
pub struct BlitzDomPainter<'dom, 'a> {
    pub(crate) paint_cache: Option<&'a crate::PaintCache>,
    /// Input parameters (read only) for generating the Scene
    pub(crate) dom: &'dom BaseDocument,
    pub(crate) scale: f64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) initial_x: f64,
    pub(crate) initial_y: f64,
    /// The id of the document's root element (cached to avoid re-resolving it for every element)
    pub(crate) root_element_id: Option<NodeId>,
    /// The element whose background is painted as the canvas background
    /// rather than in its own box: the root element, or its `body`
    pub(crate) canvas_background_id: Option<NodeId>,
    /// Scrollbar hover/drag state, resolved once per scene like the root element
    #[cfg(feature = "scrollbars")]
    pub(crate) hovered_scrollbar: Option<blitz_dom::node::ScrollbarRef>,
    #[cfg(feature = "scrollbars")]
    pub(crate) scrollbar_drag_target: Option<blitz_dom::node::ScrollbarRef>,
    pub(crate) layer_manager: LayerManager,
    /// Reusable scratch allocations shared by all text layouts painted for this document.
    pub(crate) draw_text_context: RefCell<DrawTextContext>,
    /// Each selected inline root's byte range, and whether the selection goes
    /// on past the root's end.
    pub(crate) selection_ranges: HashMap<NodeId, (usize, usize, bool)>,
    /// Each highlighted inline root's highlighted byte ranges, and whether
    /// each is the active one.
    pub(crate) text_highlights: HashMap<NodeId, Vec<(usize, usize, bool)>>,

    // Pre-computed `Scene`s for each CustomWidget
    pub(crate) custom_widget_scenes: &'a CustomWidgetSceneMap,
}

impl<'dom, 'a> BlitzDomPainter<'dom, 'a> {
    /// Create a new BlitzDomPainter for the given document
    pub fn new(
        dom: &'dom BaseDocument,
        scale: f64,
        width: u32,
        height: u32,
        initial_x: f64,
        initial_y: f64,
        custom_widget_scenes: &'a CustomWidgetSceneMap,
    ) -> Self {
        let (ranges, selection_end) = dom.get_text_selection_ranges_and_end();
        let selection_ranges: HashMap<NodeId, (usize, usize, bool)> = ranges
            .into_iter()
            .map(|(node_id, start, end)| (node_id, (start, end, Some(node_id) != selection_end)))
            .collect();
        let mut text_highlights: HashMap<NodeId, Vec<(usize, usize, bool)>> = HashMap::new();
        for highlight in dom.text_highlights() {
            text_highlights.entry(highlight.node).or_default().push((
                highlight.range.start,
                highlight.range.end,
                highlight.active,
            ));
        }

        let layer_manager = LayerManager::default();
        let root_element_id = dom.try_root_element().map(|el| el.id);
        let canvas_background_id = dom
            .try_root_element()
            .map(|root| background::canvas_background_source(dom, root));

        Self {
            paint_cache: None,
            dom,
            scale,
            width,
            height,
            initial_x,
            initial_y,
            root_element_id,
            canvas_background_id,
            #[cfg(feature = "scrollbars")]
            hovered_scrollbar: dom.hovered_scrollbar(),
            #[cfg(feature = "scrollbars")]
            scrollbar_drag_target: dom.scrollbar_drag_target(),
            layer_manager,
            draw_text_context: RefCell::new(DrawTextContext::default()),
            selection_ranges,
            text_highlights,
            custom_widget_scenes,
        }
    }

    /// Draw the current tree to current render surface
    /// Eventually we'll want the surface itself to be passed into the render function, along with things like the viewport
    ///
    /// This assumes styles are resolved and layout is complete.
    /// Make sure you do those before trying to render
    pub fn paint_scene(&self, scene: &mut impl PaintScene) {
        if self.dom.has_pending_critical_resources() {
            return;
        }

        // Simply render the document (the root element (note that this is not the same as the root node)))
        // scene.reset();
        let viewport_scroll = self.dom.as_ref().viewport_scroll();

        // A document without a root element (e.g. an empty iframe sub-document) has
        // nothing to paint.
        let Some(root_element) = self.dom.as_ref().try_root_element() else {
            return;
        };
        let root_id = root_element.id;
        let bg_width = (self.width as f32).max(root_element.final_layout().size.width);
        let bg_height = (self.height as f32).max(root_element.final_layout().size.height);

        // The root element's background, or the body's propagated to it, is
        // the canvas background: it covers the whole canvas, and its images
        // are positioned against the root element's box (CSS Backgrounds 3
        // section 2.11).
        let canvas_rect = Rect::from_origin_size(
            (self.initial_x, self.initial_y),
            (bg_width as f64, bg_height as f64),
        );
        let canvas_source = self
            .canvas_background_id
            .and_then(|id| self.dom.as_ref().get_node(id));
        if let Some(style) = canvas_source.and_then(|node| node.primary_styles()) {
            let bg_color = style
                .clone_background_color()
                .resolve_to_absolute(&style.clone_color())
                .as_srgb_color();
            if bg_color != Color::TRANSPARENT {
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    bg_color,
                    None,
                    &canvas_rect,
                );
            }
        }
        if let Some(source) = canvas_source {
            let location = root_element.final_layout().location;
            let transform = Affine::translate(Vec2 {
                x: self.initial_x - viewport_scroll.x * self.scale + location.x as f64 * self.scale,
                y: self.initial_y - viewport_scroll.y * self.scale + location.y as f64 * self.scale,
            });
            let cx = self.element_cx(root_element, *root_element.final_layout(), transform, None);
            cx.draw_canvas_background(
                scene,
                source,
                transform.inverse().transform_rect_bbox(canvas_rect),
            );
        }

        // The root clip rectangle is the viewport (in screen coordinates, with the
        // initial offset already subtracted). Elements outside of this are culled, and
        // scrollports narrow this rectangle further for their descendants. It only
        // culls, so it extends past the viewport by a margin: boxes and their scrollable
        // overflow leave out ink such as outlines and glyphs that overflow a short
        // `line-height`, which would otherwise be cut off at the edge of a tile.
        let margin = CULL_MARGIN * self.scale;
        let viewport_clip_rect = Rect::new(
            -margin,
            -margin,
            self.width as f64 + margin,
            self.height as f64 + margin,
        );

        self.render_element(
            scene,
            root_id,
            Affine::translate(Vec2 {
                x: self.initial_x - (viewport_scroll.x * self.scale),
                y: self.initial_y - (viewport_scroll.y * self.scale),
            }),
            viewport_clip_rect,
        );

        // Render debug overlay
        if self.dom.devtools().highlight_hover {
            if let Some(node_id) = self.dom.as_ref().get_hover_node_id() {
                render_debug_overlay(
                    scene,
                    self.dom,
                    node_id,
                    self.scale,
                    self.initial_x,
                    self.initial_y,
                );
            }
        }
        if let Some(node_id) = self.dom.devtools().highlight_node {
            // Only nodes with element data have a layout to visualise
            if self
                .dom
                .as_ref()
                .get_node(node_id)
                .is_some_and(|node| node.element_data().is_some())
            {
                render_debug_overlay(
                    scene,
                    self.dom,
                    node_id,
                    self.scale,
                    self.initial_x,
                    self.initial_y,
                );
            }
        }
    }

    /// Renders a node, but is guaranteed that the node is an element
    /// This is because the font_size is calculated from layout resolution and all text is rendered directly here, instead
    /// of a separate text stroking phase.
    ///
    /// In Blitz, text styling gets its attributes from its container element/resolved styles
    /// In other libraries, text gets its attributes from a `text` element - this is not how HTML works.
    ///
    /// Approaching rendering this way guarantees we have all the styles we need when rendering text with not having
    /// to traverse back to the parent for its styles, or needing to pass down styles
    fn render_element(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        let node = &self.dom.as_ref().tree()[node_id];

        // Early return if the element is hidden
        if matches!(node.taffy_display(), taffy::Display::None) {
            return;
        }

        // Only draw elements with a style
        let Some(styles) = node.primary_styles() else {
            return;
        };

        // Hide inputs with type=hidden
        // Implemented here rather than using the style engine for performance reasons
        if node.local_name() == "input" && node.attr(local_name!("type")) == Some("hidden") {
            return;
        }

        // Hide elements with a visibility style other than visible
        if styles.get_inherited_box().visibility != StyloVisibility::Visible {
            return;
        }

        let effects = styles.get_effects();
        // A non-atomic inline element has no box of its own to group its
        // content in: its opacity applies to the boxes inside it here.
        let opacity = effects.opacity * inline_box::inline_ancestor_opacity(self.dom, node);
        if opacity == 0.0 {
            return;
        }
        let has_opacity = opacity < 1.0;

        let (should_clip, is_text_input) = self.node_clip_info(node, node_id, &styles);

        // Apply padding/border offset to inline root
        let taffy::Layout {
            size,
            border,
            padding,
            location,
            ..
        } = *node.final_layout();
        let box_position = Vec2::new(location.x as f64, location.y as f64) * self.scale;
        // Element-local and scaled, like `scrollable_overflow`: `transform` below
        // already applies `box_position`.
        let box_size = Size::new(
            size.width as f64 * self.scale,
            size.height as f64 * self.scale,
        );
        let border_box = Rect::from_origin_size(Point::ORIGIN, box_size);
        let scaled_pb = (padding + border).map(f64::from);
        let content_position = kurbo::Point {
            x: scaled_pb.left,
            y: scaled_pb.top,
        };
        let content_box_size = kurbo::Size {
            width: (size.width as f64 - scaled_pb.left - scaled_pb.right) * self.scale,
            height: (size.height as f64 - scaled_pb.top - scaled_pb.bottom) * self.scale,
        };

        // Don't render things that are out of view
        let overflow = *node.scrollable_overflow();
        let transform = parent_style_transform
            * Affine::translate(box_position)
            * node.transform().as_deref().copied().unwrap_or_default();

        let screen_transform = Affine::translate(Vec2 {
            x: -self.initial_x,
            y: -self.initial_y,
        }) * transform;
        // Outer shadows paint outside the box, as far as `draw_outset_box_shadow` reaches.
        let ink_box = effects
            .box_shadow
            .0
            .iter()
            .filter(|shadow| !shadow.inset)
            .fold(border_box, |ink, shadow| {
                let offset = Vec2::new(
                    shadow.base.horizontal.px() as f64,
                    shadow.base.vertical.px() as f64,
                ) * self.scale;
                let reach =
                    (shadow.spread.px() as f64 + shadow.base.blur.px() as f64 * 2.5) * self.scale;
                ink.union(border_box.inflate(reach, reach) + offset)
            });
        let screen_bbox = screen_transform.transform_rect_bbox(overflow.union(ink_box));

        // Cull elements that fall entirely outside the current clip rectangle. In addition to
        // the viewport, `clip_rect` is narrowed by any ancestor scrollport (see below), so this
        // also culls elements scrolled out of view inside a clipping/scrolling container.
        if screen_bbox.x1 < clip_rect.x0
            || screen_bbox.x0 > clip_rect.x1
            || screen_bbox.y1 < clip_rect.y0
            || screen_bbox.y0 > clip_rect.y1
        {
            return;
        }

        // Cull elements whose transformed geometry is not representable in f32 (e.g.
        // `transform: scale(99e99)`): the renderer works in f32 and flattening such paths
        // can attempt to allocate an unbounded number of line segments.
        if !is_representable(screen_bbox) {
            return;
        }

        // Optimise zero-area (/very small area) clips by not rendering at all
        let clip_area = content_box_size.width * content_box_size.height;
        let overflow_area =
            node.scrollable_overflow().width() * node.scrollable_overflow().height();
        if should_clip && clip_area < 0.01 && overflow_area < 0.01 {
            return;
        }

        #[cfg(feature = "custom-widget")]
        let custom_widget_scene = self.custom_widget_scenes.get(&(self.dom.id(), node_id));
        #[cfg(not(feature = "custom-widget"))]
        let custom_widget_scene = None;

        // Apply CSS transform property (where transforms are 2d)

        let mut cx = self.element_cx(node, *node.final_layout(), transform, custom_widget_scene);
        // A table's box surrounds its grid, not its captions.
        let table_box = table_box_extent(self.dom, node).map(|(top, height)| {
            let mut layout = *node.final_layout();
            layout.size.height = height;
            self.element_cx(
                node,
                layout,
                transform * Affine::translate((0.0, f64::from(top) * self.scale)),
                custom_widget_scene,
            )
        });

        // If this element clips its overflow it establishes a scrollport: narrow the clip
        // rectangle passed to descendants to the visible (clipped) region so that content
        // scrolled out of view is culled rather than drawn and clipped away. The box used
        // here matches the clip applied to the content below.
        let child_clip_rect = if should_clip {
            let clip_box = if is_text_input {
                cx.frame.content_box_path()
            } else {
                cx.frame.padding_box_path()
            };
            clip_rect.intersect(screen_transform.transform_rect_bbox(clip_box.bounding_box()))
        } else {
            clip_rect
        };

        // Compute clip-path (if any) and wrap all rendering in a clip layer
        let clip_path_shape = cx.clip_path_shape();
        let has_clip_path = clip_path_shape.is_some();
        let default_clip = cx.frame.border_box_path();
        let mut clip_path_for_layer = clip_path_shape.unwrap_or(default_clip);
        clip_path_for_layer.apply_affine(Affine::scale(self.scale));

        // CSS 2 `clip` property (absolutely positioned elements only). Applies to the whole of
        // the element's rendering (including outlines and shadows), so it is the outermost layer.
        let css_clip_rect = cx.css_clip_rect();
        if css_clip_rect.is_some_and(|rect| rect.is_zero_area()) {
            return;
        }
        let css_clip_layer_pushed = self.layer_manager.maybe_push_layer(
            scene,
            css_clip_rect.is_some(),
            1.0,
            cx.transform,
            &css_clip_rect.unwrap_or(Rect::ZERO),
            None,
            None,
        );

        table_box.as_ref().unwrap_or(&cx).draw_outline(scene);
        table_box
            .as_ref()
            .unwrap_or(&cx)
            .draw_outset_box_shadow(scene);

        // clip-path clip ayer
        self.layer_manager.maybe_with_layer(
            scene,
            has_clip_path,
            1.0,
            cx.transform,
            &clip_path_for_layer,
            None,
            None,
            |scene| {
                // If the element has a CSS `mask`, then push an isolation layer for the
                // masked content. The mask is applied when the layer is popped below.
                let mask_layer_pushed = cx.maybe_push_css_mask_layer(scene);
                // `cx.transform` is mutated to apply scroll offsets while drawing content.
                // Save it so that the mask can be drawn untransformed by scroll offsets.
                let unscrolled_transform = cx.transform;

                let filter = convert_filters(&effects.filter.0).map(Arc::new);
                let backdrop_filter = convert_filters(&effects.backdrop_filter.0).map(Arc::new);

                // Adjust effect layer clip by filter expansion area
                //
                // Returns a rectangle centered at the origin representing how much the filter
                // expands the processing region in each direction. The rect coordinates are:
                // - x0: negative left expansion
                // - y0: negative top expansion
                // - x1: positive right expansion
                // - y1: positive bottom expansion
                let filter_expansion_area = filter
                    .as_ref()
                    .map(|f| f.expansion_rect())
                    .unwrap_or(Rect::ZERO);

                let mut effect_layer_clip = cx.frame.border_box_path().bounding_box();
                effect_layer_clip.x0 += filter_expansion_area.x0;
                effect_layer_clip.y0 += filter_expansion_area.y0;
                effect_layer_clip.x1 += filter_expansion_area.x1;
                effect_layer_clip.y1 += filter_expansion_area.y1;

                // Opacity/Filter layer if box has opacity or a filter.
                // Clipped to border-box as it needs to include the background and borders.
                self.layer_manager.maybe_with_layer(
                    scene,
                    has_opacity || filter.is_some() || backdrop_filter.is_some(),
                    opacity,
                    cx.transform,
                    &effect_layer_clip,
                    filter,
                    backdrop_filter,
                    |scene| {
                        let box_cx = table_box.as_ref().unwrap_or(&cx);
                        // The canvas background is painted on the canvas instead.
                        if self.canvas_background_id != Some(node_id) {
                            box_cx.draw_background(scene);
                        }
                        box_cx.draw_inset_box_shadow(scene);
                        cx.draw_table_row_backgrounds(scene);
                        table_box.as_ref().unwrap_or(&cx).draw_border(scene);
                        cx.stroke_devtools(scene);

                        // TODO: allow layers with opacity to be unclipped (overflow: visible)
                        let clip = if is_text_input {
                            &cx.frame.content_box_path()
                        } else {
                            &cx.frame.padding_box_path()
                        };

                        // Clip layer if box requires clipping. Opacity set to 1.0
                        self.layer_manager.maybe_with_layer(
                            scene,
                            should_clip,
                            1.0, // opacity
                            cx.transform,
                            clip,
                            None,
                            None,
                            |scene| {
                                // Now that background has been drawn, offset pos and cx in order to draw our contents scrolled
                                let content_position = Point {
                                    x: content_position.x - node.scroll_offset().x,
                                    y: content_position.y - node.scroll_offset().y,
                                };

                                cx.transform = cx.transform.then_translate(Vec2 {
                                    x: -node.scroll_offset().x * self.scale,
                                    y: -node.scroll_offset().y * self.scale,
                                });
                                cx.draw_image(scene);
                                #[cfg(feature = "svg")]
                                cx.draw_svg(scene);
                                #[cfg(feature = "custom-widget")]
                                cx.draw_custom_widget(scene);
                                cx.draw_sub_document(scene);
                                cx.draw_input(scene);
                                cx.draw_text_input_text(scene, content_position);
                                cx.draw_inline_layout(scene, content_position);
                                cx.draw_marker(scene, content_position);
                                cx.draw_children(scene, cx.transform, child_clip_rect);
                            },
                        );

                        // Collapsed table borders sit above the cells'
                        // backgrounds, inside the table's opacity and filters.
                        cx.transform = unscrolled_transform;
                        cx.draw_collapsed_table_borders(scene);

                        // Overlay scrollbars, drawn unscrolled above the
                        // clipped content.
                        #[cfg(feature = "scrollbars")]
                        {
                            cx.transform = unscrolled_transform;
                            cx.draw_scrollbars(scene);
                        }
                    },
                );

                // Apply the CSS `mask` (if any) to the content drawn above
                cx.transform = unscrolled_transform;
                cx.maybe_pop_css_mask_layer(scene, mask_layer_pushed);
            },
        );

        self.layer_manager
            .maybe_pop_layer(scene, css_clip_layer_pushed);
    }

    fn node_clip_info(
        &self,
        node: &Node,
        node_id: NodeId,
        styles: &style::properties::ComputedValues,
    ) -> (bool, bool) {
        // TODO: account for overflow_x vs overflow_y
        let overflow_x = styles.get_box().overflow_x;
        let overflow_y = styles.get_box().overflow_y;
        // `contain: paint` (and stronger values like `strict`/`content`) clips the element's
        // contents to its padding box. Paint containment does not apply to non-atomic inlines
        // or internal table boxes other than table-cell.
        let contain_paint = styles.get_box().clone_contain().contains(Contain::PAINT) && {
            let display = styles.clone_display();
            let is_internal_table_box_other_than_cell = display.outside()
                == DisplayOutside::InternalTable
                && display.inside() != DisplayInside::TableCell;
            !display.is_inline_flow() && !is_internal_table_box_other_than_cell
        };
        let is_image = node
            .element_data()
            .and_then(|e| e.raster_image_data())
            .is_some();
        let is_sub_doc = node
            .element_data()
            .and_then(|el| el.sub_doc_data())
            .is_some();
        let is_text_input = node
            .element_data()
            .and_then(|el| el.text_input_data())
            .is_some();
        // The root element's overflow is propagated to the viewport (which is clipped by the
        // window/surface bounds), so the root element must not clip its own overflow. An HTML
        // document's body passes its overflow on the same way when the root's is `visible`,
        // and then keeps only the clips that aren't overflow's.
        let is_root_element = self.root_element_id == Some(node_id);
        let overflow_clips = !node.overflow_applies_to_viewport()
            && (!matches!(overflow_x, Overflow::Visible)
                || !matches!(overflow_y, Overflow::Visible));
        let should_clip = !is_root_element
            && (is_image || is_sub_doc || is_text_input || contain_paint || overflow_clips);
        (should_clip, is_text_input)
    }

    fn render_node(
        &self,
        scene: &mut impl PaintScene,
        node_id: NodeId,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        let node = &self.dom.as_ref().tree()[node_id];

        match &node.data {
            NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
                self.render_element(scene, node_id, parent_style_transform, clip_rect)
            }
            NodeData::Text(TextNodeData { .. }) => {
                // Text nodes should never be rendered directly
                // (they should always be rendered as part of an inline layout)
                // unreachable!()
            }
            NodeData::Document(_) => {}
            // NodeData::Doctype => {}
            NodeData::Comment { .. } => {} // NodeData::ProcessingInstruction { .. } => {}
        }
    }

    fn element_cx(
        &'dom self,
        node: &'dom Node,
        layout: Layout,
        transform: Affine,
        custom_widget_scene: Option<&'a Scene>,
    ) -> ElementCx<'dom, 'a> {
        let style = node
            .stylo_element_data()
            .primary_styles()
            .as_ref()
            .map(|styles| (*styles).clone())
            .unwrap_or_else(|| {
                ComputedValues::initial_values_with_font_override(Font::initial_values()).to_arc()
            });

        let scale = self.scale;

        // todo: maybe cache this so we don't need to constantly be figuring it out
        // It is quite a bit of math to calculate during render/traverse
        // Also! we can cache the bezpaths themselves, saving us a bunch of work
        let frame = create_css_rect(&style, &layout, scale);

        let element = node.element_data().unwrap();

        ElementCx {
            context: self,
            frame,
            scale,
            style,
            node,
            element,
            transform,
            #[cfg(feature = "svg")]
            svg: match element.image_data() {
                Some(blitz_dom::node::ImageData::Svg(svg)) => Some(svg),
                _ => None,
            },
            text_input: element.text_input_data(),
            list_item: element.list_item_data.as_deref(),
            devtools: self.dom.devtools(),
            custom_widget_scene,
        }
    }
}

/// Whether the renderer, which works in f32, can paint at the edges of `rect`.
fn is_representable(rect: Rect) -> bool {
    let f32_max = f64::from(f32::MAX);
    [rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .all(|c| c.abs() <= f32_max)
}

fn to_image_quality(image_rendering: ImageRendering) -> peniko::ImageQuality {
    match image_rendering {
        ImageRendering::Auto => peniko::ImageQuality::Medium,
        ImageRendering::CrispEdges => peniko::ImageQuality::Low,
        ImageRendering::Pixelated => peniko::ImageQuality::Low,
    }
}

/// The transform from an SVG's rendered tree to a viewport of the given size.
#[cfg(feature = "svg")]
fn svg_viewport_affine(svg: &blitz_dom::node::SvgImageData, width: f32, height: f32) -> Affine {
    let t = svg.viewport_transform(width, height);
    Affine::new([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(f64::from))
}

/// The brush an `<img>` is painted with.
///
/// The image is clamped (`Extend::Pad`), not repeated: a replaced element is
/// painted exactly once, and when it is drawn at a non-integer scale the
/// samples nearest its edges are interpolated with whatever lies beyond
/// them. With `Repeat` that is the *opposite* edge of the same image, which
/// shows up as a one pixel line of the far edge's colour along each side.
/// Pad interpolates with the edge itself, as browsers do for `<img>`.
/// (Backport of upstream #1201.)
fn to_peniko_strip(
    pixel_width: u32,
    strip: &RasterImageStrip,
    quality: peniko::ImageQuality,
    x_extend: peniko::Extend,
) -> peniko::ImageBrush {
    peniko::ImageBrush {
        image: ImageData {
            data: strip.data.clone(),
            format: peniko::ImageFormat::Rgba8,
            width: pixel_width,
            height: strip.height,
            alpha_type: peniko::ImageAlphaType::Alpha,
        },
        sampler: ImageSampler {
            x_extend,
            y_extend: peniko::Extend::Pad,
            quality,
            alpha: 1.0,
        },
    }
}

/// A box between the root of a stacking context and the z-indexed children
/// hoisted to it, see `ElementCx::render_hoisted_children`.
struct HoistedScope {
    transform: Affine,
    /// Where its content is painted, scrolled.
    content_transform: Affine,
    /// What its content can show in, see `render_element`.
    clip_rect: Rect,
    /// What cuts its content off, if anything of it shows.
    clip: Option<BezPath>,
}

#[derive(Clone, Copy)]
struct StripPaint {
    quality: peniko::ImageQuality,
    x_extend: peniko::Extend,
    /// The part of the scene that shows, `ElementCx::visible_scene`.
    visible: Option<Rect>,
    /// Where the first and the last row end in the scene, if another image
    /// begins there.
    edges: [Option<f64>; 2],
}

/// Paint `area`, in pixels of the image, from the strips that show.
///
/// Two smooth edges on one device pixel let what is behind them through, so
/// strips meet between two device pixels. Each holds a row of its neighbour
/// for the colours there. An image shown at less than half its size needs more
/// rows than that at the edge, and gets the colour of a row or two away.
fn paint_image_strips(
    scene: &mut impl PaintScene,
    image: &RasterImageData,
    style: StripPaint,
    transform: Affine,
    area: Rect,
) {
    let brush = |strip| to_peniko_strip(image.pixel_width, strip, style.quality, style.x_extend);
    if let [strip] = &*image.strips {
        scene.draw_image(brush(strip).as_ref(), transform);
        return;
    }

    let [_, b, c, d, _, f] = transform.as_coeffs();
    let upright = b == 0.0 && c == 0.0 && d != 0.0 && transform.is_finite();
    // Edges of a turned image can't be moved to whole pixels. If it is opaque,
    // each strip goes on for a pixel and a half under the next one instead. A
    // faint line can stay between the strips of a translucent image, and
    // between two repeats of a turned background, as each ends at its own edge.
    let under = if !upright && image.opaque {
        1.5 / c.hypot(d)
    } else {
        0.0
    };
    let visible = style.visible.map(|visible| visible.inflate(1.0, 1.0));
    let ends = [
        style.edges[0].unwrap_or(d * area.y0 + f),
        style.edges[1].unwrap_or(d * area.y1 + f),
    ];
    // Where `row` begins in the scene.
    let edge = |row: f64| {
        if row <= area.y0 {
            ends[0]
        } else if row >= area.y1 {
            ends[1]
        } else {
            let inside = (d * row + f).round();
            inside.max(ends[0].min(ends[1])).min(ends[0].max(ends[1]))
        }
    };

    for strip in &*image.strips {
        let first = f64::from(strip.y);
        let last = first + f64::from(strip.paint_height);
        let part = Rect::new(
            area.x0,
            first.max(area.y0),
            area.x1,
            (last + under).min(area.y1),
        );
        let on_scene = transform.transform_rect_bbox(part);
        if part.y1 <= part.y0 || visible.is_some_and(|visible| !visible.overlaps(on_scene)) {
            continue;
        }
        let brush = brush(strip);
        let rows = Affine::translate((0.0, f64::from(strip.first_row())));
        if upright {
            let (y0, y1) = (edge(part.y0), edge(part.y1));
            let rect = Rect::new(on_scene.x0, y0.min(y1), on_scene.x1, y0.max(y1));
            let rows = Some(transform * rows);
            scene.fill(Fill::NonZero, Affine::IDENTITY, brush.as_ref(), rows, &rect);
        } else {
            scene.fill(Fill::NonZero, transform, brush.as_ref(), Some(rows), &part);
        }
    }
}

/// A context of loaded and hot data to draw the element from
struct ElementCx<'dom, 'a> {
    context: &'dom BlitzDomPainter<'dom, 'a>,
    frame: CssBox,
    style: style::servo_arc::Arc<ComputedValues>,
    scale: f64,
    node: &'dom Node,
    element: &'dom ElementData,
    transform: Affine,
    #[cfg(feature = "svg")]
    svg: Option<&'dom blitz_dom::node::SvgImageData>,
    text_input: Option<&'dom TextInputData>,
    list_item: Option<&'dom ListItemLayout>,
    devtools: &'dom DevtoolSettings,
    #[cfg_attr(not(feature = "custom-widget"), expect(unused))]
    custom_widget_scene: Option<&'a Scene>,
}

/// Converts parley BoundingBox into peniko Rect
fn convert_rect(rect: &parley::BoundingBox) -> kurbo::Rect {
    peniko::kurbo::Rect::new(rect.x0, rect.y0, rect.x1, rect.y1)
}

impl ElementCx<'_, '_> {
    /// The viewport in scene space, where a sub-document (an iframe) is
    /// painted at its offset in the parent's scene.
    ///
    /// None if the element or an ancestor has a filter, which can bring
    /// offscreen source pixels into the viewport.
    fn visible_scene(&self) -> Option<Rect> {
        let mut ancestor = Some(self.node.id);
        while let Some(node) = ancestor.and_then(|id| self.context.dom.get_node(id)) {
            if node.primary_styles().is_some_and(|style| {
                let effects = style.get_effects();
                !effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty()
            }) {
                return None;
            }
            ancestor = node.parent;
        }
        Some(Rect::new(
            self.context.initial_x,
            self.context.initial_y,
            self.context.initial_x + self.context.width as f64,
            self.context.initial_y + self.context.height as f64,
        ))
    }

    /// Paint overlay scrollbar thumbs for scroll containers: `overflow:
    /// scroll`, or `auto` when the content overflows (never `hidden`/`clip`,
    /// which scroll only programmatically). Thumbs appear on scroll and fade
    /// out after a delay ([`BaseDocument::scrollbar_opacity`]); never-scrolled
    /// containers paint nothing, keeping thumbs out of static reftest
    /// screenshots.
    ///
    /// Geometry comes from [`Node::scrollbar_thumb`], shared with the
    /// thumb-drag hit testing in blitz-dom.
    #[cfg(feature = "scrollbars")]
    fn draw_scrollbars(&self, scene: &mut impl PaintScene) {
        // css-scrollbars-1 scrollbar-color: author thumb/track colors
        use blitz_dom::node::{ScrollbarColor, ScrollbarRef};
        use taffy::AbsoluteAxis;
        let (custom_thumb, custom_track) = match self.node.scrollbar_color() {
            ScrollbarColor::Auto => (None, None),
            ScrollbarColor::Colors { thumb, track } => {
                (Some(thumb.as_srgb_color()), Some(track.as_srgb_color()))
            }
        };

        let drag_target = self.context.scrollbar_drag_target;
        let hovered_thumb = self.context.hovered_scrollbar;

        // scrollbar-color doesn't affect overlay visibility: persistence is
        // UA policy, not author styling.
        let node_id = self.node.id;
        let opacity = self.context.dom.scrollbar_opacity(node_id);
        if opacity == 0.0 {
            return;
        }

        // Default thumb palette for the used color scheme; thumbs paint as
        // fill plus a thin contrast stroke so they read over same-colored
        // content.
        let dark_scheme =
            self.context.dom.viewport().color_scheme == blitz_traits::shell::ColorScheme::Dark;
        let (thumb_rest, thumb_hover, thumb_active, stroke_color) = if dark_scheme {
            (
                Color::from_rgba8(214, 214, 214, 178),
                Color::from_rgba8(190, 190, 190, 222),
                Color::from_rgba8(172, 172, 172, 255),
                Color::from_rgba8(0, 0, 0, 102),
            )
        } else {
            (
                Color::from_rgba8(128, 128, 128, 178),
                Color::from_rgba8(152, 152, 152, 222),
                Color::from_rgba8(170, 170, 170, 255),
                Color::from_rgba8(255, 255, 255, 102),
            )
        };

        // Chromium's hovered/pressed scrollbar contrast ratios.
        const HOVER_CONTRAST: f32 = 1.8;
        const ACTIVE_CONTRAST: f32 = 1.3;

        for axis in [AbsoluteAxis::Vertical, AbsoluteAxis::Horizontal] {
            if !self.node.wants_scrollbar(axis) {
                continue;
            }
            let Some(thumb) = self.node.scrollbar_thumb(axis) else {
                continue;
            };

            let rect = thumb.scale_from_origin(self.scale);

            // Track (only when the author specified a track color)
            if let Some(track_color) = custom_track {
                let padding_box = self.frame.padding_box;
                let track_rect = match axis {
                    AbsoluteAxis::Horizontal => {
                        Rect::new(padding_box.x0, rect.y0, padding_box.x1, rect.y1)
                    }
                    AbsoluteAxis::Vertical => {
                        Rect::new(rect.x0, padding_box.y0, rect.x1, padding_box.y1)
                    }
                };
                scene.fill(
                    Fill::NonZero,
                    self.transform,
                    track_color.multiply_alpha(opacity),
                    None,
                    &track_rect,
                );
            }

            let this = ScrollbarRef { node_id, axis };
            let is_active = drag_target == Some(this);
            let is_hovered = hovered_thumb == Some(this);
            let color = match custom_thumb {
                Some(base) if is_active => crate::color::blend_for_contrast(base, ACTIVE_CONTRAST),
                Some(base) if is_hovered => crate::color::blend_for_contrast(base, HOVER_CONTRAST),
                Some(base) => base,
                None if is_active => thumb_active,
                None if is_hovered => thumb_hover,
                None => thumb_rest,
            };
            let radius = match axis {
                AbsoluteAxis::Horizontal => rect.height() / 2.0,
                AbsoluteAxis::Vertical => rect.width() / 2.0,
            };
            scene.fill(
                Fill::NonZero,
                self.transform,
                color.multiply_alpha(opacity),
                None,
                &rect.to_rounded_rect(radius),
            );
            // Contrast stroke, default thumbs only: an author-specified
            // scrollbar-color is rendered exactly as given.
            if custom_thumb.is_none() {
                let stroke_width = self.scale;
                let stroke_rect = rect.inset(-stroke_width / 2.0);
                scene.stroke(
                    &Stroke::new(stroke_width),
                    self.transform,
                    stroke_color.multiply_alpha(opacity),
                    None,
                    &stroke_rect.to_rounded_rect(radius - stroke_width / 2.0),
                );
            }
        }
    }

    fn draw_inline_layout(&self, scene: &mut impl PaintScene, pos: Point) {
        if self.node.flags.is_inline_root() {
            let text_layout = self.element
                .inline_layout_data
                .as_ref()
                .unwrap_or_else(|| {
                    panic!("Tried to render node marked as inline root that does not have an inline layout: {:?}", self.node);
                });

            let pos = Point {
                x: pos.x,
                y: pos.y + text_layout.block_offset as f64,
            };
            let transform =
                self.transform * Affine::translate((pos.x * self.scale, pos.y * self.scale));

            // Render text
            let viewport = self.visible_scene();
            let mut cached = self
                .context
                .paint_cache
                .map(|cache| cache.lines.borrow_mut());
            if let Some(cache) = cached.as_mut() {
                // Bound auxiliary geometry to ~640 KiB even for huge messages.
                let count = text_layout.layout.len();
                if viewport.is_some()
                    && count >= 16
                    && !cache.contains_key(&self.node.id)
                    && cache.values().map(Vec::len).sum::<usize>() + count <= 16_000
                {
                    cache.insert(
                        self.node.id,
                        crate::text::line_paint_bounds(
                            &text_layout.layout,
                            self.context.dom,
                            self.node.id,
                        ),
                    );
                }
            }
            // A cache that missed a relayout no longer matches the lines; paint
            // them all rather than cull with stale bounds.
            let bounds = cached
                .as_ref()
                .and_then(|cache| cache.get(&self.node.id))
                .filter(|bounds| bounds.len() == text_layout.layout.len());

            // Inline elements' backgrounds, borders and shadows, by line.
            let fragments = inline_box::inline_fragments(
                self.context.dom,
                &text_layout.layout,
                self.node.id,
                self.scale,
            );
            // Their ink, which can reach past the line's glyphs.
            let mut fragment_ink: HashMap<usize, Rect> = HashMap::new();
            for fragment in &fragments {
                let Some(style) = self
                    .context
                    .dom
                    .get_node(fragment.node_id)
                    .and_then(|node| node.primary_styles())
                else {
                    continue;
                };
                let ink = fragment.ink_rect(&style, self.scale);
                fragment_ink
                    .entry(fragment.line)
                    .and_modify(|rect| *rect = rect.union(ink))
                    .or_insert(ink);
            }

            let lines = text_layout
                .layout
                .lines()
                .enumerate()
                .filter_map(|(index, line)| {
                    let outside = viewport
                        .zip(bounds)
                        .and_then(|(viewport, bounds)| {
                            bounds.get(index).copied().flatten().map(|bounds| {
                                let bounds = fragment_ink
                                    .get(&index)
                                    .map_or(bounds, |ink| bounds.union(*ink));
                                let bounds = transform.transform_rect_bbox(bounds);
                                bounds.is_finite()
                                    && (bounds.x1 < viewport.x0
                                        || bounds.x0 > viewport.x1
                                        || bounds.y1 < viewport.y0
                                        || bounds.y0 > viewport.y1)
                            })
                        })
                        .unwrap_or(false);
                    (!outside).then_some((index, line))
                });

            // The text selection highlight (if any), using cached selection ranges
            let selection = self
                .context
                .selection_ranges
                .get(&self.node.id)
                .map(|&(sel_start, sel_end, continues)| {
                    // As in Blink, an inline-block's last line break isn't
                    // painted, as the block may sit in the middle of a line.
                    let atomic = self.style.get_box().display.outside() == DisplayOutside::Inline;
                    crate::text::text_selection_rects(
                        &text_layout.layout,
                        sel_start,
                        sel_end,
                        continues && !atomic,
                    )
                })
                .unwrap_or_default();

            // Highlighted text (if any), such as find-in-page matches. Unlike
            // the selection, Blink paints highlights as tall as the text, not
            // the line.
            let highlights: Vec<(usize, Rect, bool)> = self
                .context
                .text_highlights
                .get(&self.node.id)
                .into_iter()
                .flatten()
                .flat_map(|&(start, end, active)| {
                    crate::text::text_range_rects(&text_layout.layout, start, end)
                        .into_iter()
                        .map(move |(line, rect)| (line, rect, active))
                })
                .map(|(line, rect, active)| {
                    let rect = text_layout.layout.get(line).map_or(rect, |line| {
                        let metrics = line.metrics();
                        Rect::new(
                            rect.x0,
                            f64::from(metrics.content_block_min_coord),
                            rect.x1,
                            f64::from(metrics.content_block_max_coord),
                        )
                    });
                    (line, rect, active)
                })
                .collect();

            let rtl = text_layout.layout.is_rtl();
            // Inline elements with `opacity` are painted as groups.
            let groups =
                inline_box::OpacityGroups::new(self.context.dom, &text_layout.layout, self.node.id);

            // Each line is painted in turn, its inline boxes' decorations, then
            // its selection, then its text (CSS 2.1 Appendix E, 7.2.1): where
            // a line's boxes reach into the line above, they cover its text.
            let mut draw_text_context = self.context.draw_text_context.borrow_mut();
            let mut next_fragment = 0;
            for (index, line) in lines {
                while fragments
                    .get(next_fragment)
                    .is_some_and(|fragment| fragment.line < index)
                {
                    next_fragment += 1;
                }
                let line_fragments = {
                    let start = next_fragment;
                    while fragments
                        .get(next_fragment)
                        .is_some_and(|fragment| fragment.line == index)
                    {
                        next_fragment += 1;
                    }
                    &fragments[start..next_fragment]
                };
                for fragment in line_fragments {
                    if groups.group_of(fragment.node_id).is_none() {
                        self.draw_inline_fragment(scene, fragment, transform);
                    }
                }
                for (_, rect) in selection.iter().filter(|(line, _)| *line == index) {
                    scene.fill(Fill::NonZero, transform, SELECTION_COLOR, None, rect);
                }
                // Highlights cover the selection, as the current find match
                // is also the selection.
                let mut line_highlights = Vec::new();
                for (_, rect, active) in highlights.iter().filter(|(line, ..)| *line == index) {
                    let color = if *active {
                        ACTIVE_MATCH_COLOR
                    } else {
                        MATCH_COLOR
                    };
                    scene.fill(Fill::NonZero, transform, color, None, rect);
                    line_highlights.push(*rect);
                }
                let ungrouped = |id: NodeId| groups.group_of(id).is_none();
                crate::text::stroke_highlighted_text(
                    scene,
                    line.clone(),
                    self.context.dom,
                    transform,
                    self.scale,
                    self.node.id,
                    &mut draw_text_context,
                    crate::text::TextPaint {
                        viewport,
                        run_filter: (!groups.is_empty())
                            .then_some(&ungrouped as &dyn Fn(NodeId) -> bool),
                        text: &text_layout.text,
                        rtl,
                        text_color: None,
                    },
                    &line_highlights,
                );
                // Each group on the line, its decorations and text in a layer
                // with its opacity.
                for (group, opacity, bounds) in groups.on_line(&line, line_fragments, self.scale) {
                    if opacity <= 0.0 {
                        continue;
                    }
                    self.layer_manager.maybe_with_layer(
                        scene,
                        true,
                        opacity,
                        transform,
                        &bounds,
                        None,
                        None,
                        |scene| {
                            for fragment in line_fragments {
                                if groups.group_of(fragment.node_id) == Some(group) {
                                    self.draw_inline_fragment(scene, fragment, transform);
                                }
                            }
                            let in_group = |id: NodeId| groups.group_of(id) == Some(group);
                            crate::text::stroke_highlighted_text(
                                scene,
                                line.clone(),
                                self.context.dom,
                                transform,
                                self.scale,
                                self.node.id,
                                &mut draw_text_context,
                                crate::text::TextPaint {
                                    viewport,
                                    run_filter: Some(&in_group),
                                    text: &text_layout.text,
                                    rtl,
                                    text_color: None,
                                },
                                &line_highlights,
                            );
                        },
                    );
                }
            }
        }
    }

    fn draw_text_input_text(&self, scene: &mut impl PaintScene, pos: Point) {
        // Render the text in text inputs
        if let Some(input_data) = self.text_input {
            // For single-line inputs, add an offset to vertically center the text input layout
            // within the content box of it's node.
            let y_offset = self.node.text_input_v_centering_offset(self.scale);
            let pos = Point {
                x: pos.x,
                y: pos.y + y_offset,
            };

            // Apply the scroll offset (stored in CSS pixels, scaled here to device pixels) so
            // that the caret stays visible. Single-line inputs scroll horizontally; multi-line
            // inputs scroll vertically.
            let scroll_offset = input_data.scroll_offset as f64 * self.scale;
            let (scroll_x, scroll_y) = if input_data.is_multiline {
                (0.0, scroll_offset)
            } else {
                (scroll_offset, 0.0)
            };

            let transform = self.transform
                * Affine::translate((pos.x * self.scale - scroll_x, pos.y * self.scale - scroll_y));

            if self.node.is_focussed() {
                // Render selection/caret
                for (rect, _line_idx) in input_data.editor.selection_geometry().iter() {
                    scene.fill(
                        Fill::NonZero,
                        transform,
                        SELECTION_COLOR,
                        None,
                        &convert_rect(rect),
                    );
                }
                if let Some(cursor) = input_data.editor.cursor_geometry(1.5) {
                    let color = self.style.get_inherited_text().color;
                    let caret_color = match &self.style.get_inherited_ui().caret_color.0 {
                        ColorOrAuto::Auto => color,
                        ColorOrAuto::Color(caret_color) => caret_color.resolve_to_absolute(&color),
                    };

                    scene.fill(
                        Fill::NonZero,
                        transform,
                        caret_color.as_srgb_color(),
                        None,
                        &convert_rect(&cursor),
                    );
                };
            }

            // Render text
            let mut draw_text_context = self.context.draw_text_context.borrow_mut();
            let layout = input_data.editor.try_layout().unwrap();
            crate::text::stroke_text(
                scene,
                layout.lines(),
                self.context.dom,
                transform,
                self.scale,
                self.node.id,
                &mut draw_text_context,
                crate::text::TextPaint {
                    viewport: None,
                    run_filter: None,
                    text: "",
                    rtl: layout.is_rtl(),
                    text_color: None,
                },
            );
        }
    }

    fn draw_marker(&self, scene: &mut impl PaintScene, pos: Point) {
        if let Some(ListItemLayout {
            marker,
            position: ListItemLayoutPosition::Outside(layout),
        }) = self.list_item
        {
            // Pad a bullet on the side adjacent to the list item.
            let x_padding = match marker {
                Marker::Char(_) => 8.0,
                Marker::String(_) => 0.0,
            };
            // Outside markers sit at inline-start of the border box. `pos`
            // is always the top left of the content box, even in RTL.
            let item_layout = self.node.final_layout();
            let left_inset = item_layout.padding.left + item_layout.border.left;
            let x_offset = match self.style.clone_direction() {
                Direction::Ltr => -(left_inset + x_padding + layout.full_width() / layout.scale()),
                Direction::Rtl => item_layout.size.width - left_inset + x_padding,
            };

            // Align the marker with the baseline of the first line of text in the list item
            let y_offset = if let Some((text_layout, first_text_line)) = &self
                .element
                .inline_layout_data
                .as_ref()
                .and_then(|text_layout| Some((text_layout, text_layout.layout.lines().next()?)))
            {
                (first_text_line.metrics().baseline
                    - layout.lines().next().unwrap().metrics().baseline)
                    / layout.scale()
                    + text_layout.block_offset
            } else {
                0.0
            };

            let pos = Point {
                x: pos.x + x_offset as f64,
                y: pos.y + y_offset as f64,
            };

            let transform =
                self.transform * Affine::translate((pos.x * self.scale, pos.y * self.scale));

            let mut draw_text_context = self.context.draw_text_context.borrow_mut();
            crate::text::stroke_text(
                scene,
                layout.lines(),
                self.context.dom,
                transform,
                self.scale,
                self.node.id,
                &mut draw_text_context,
                crate::text::TextPaint {
                    viewport: None,
                    run_filter: None,
                    text: "",
                    rtl: layout.is_rtl(),
                    text_color: None,
                },
            );
        }
    }

    fn draw_children(
        &self,
        scene: &mut impl PaintScene,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        // Negative z_index hoisted nodes
        if let Some(hoisted) = &self.node.stacking_context {
            self.render_hoisted_children(
                scene,
                hoisted.neg_z_hoisted_children(),
                parent_style_transform,
                clip_rect,
            );
        }

        // Regular children
        if let Some(children) = &*self.node.paint_children.borrow() {
            for child_id in children {
                // Fixed-position children of the root element are positioned against
                // the viewport and do not scroll with it, so cancel out the viewport
                // scroll (applied in `paint_scene`). A fixed box contained by a
                // transformed ancestor scrolls with it like any out-of-flow box.
                let child = &self.context.dom.as_ref().tree()[*child_id];
                let child_transform = if child.taffy_position() == taffy::Position::Fixed
                    && Some(self.node.id) == self.context.root_element_id
                {
                    let scroll = self.context.dom.as_ref().viewport_scroll();
                    parent_style_transform.pre_translate(kurbo::Vec2 {
                        x: scroll.x * self.scale,
                        y: scroll.y * self.scale,
                    })
                } else {
                    parent_style_transform
                };
                self.render_node(scene, *child_id, child_transform, clip_rect);
            }
        }

        // Positive z_index hoisted nodes
        if let Some(hoisted) = &self.node.stacking_context {
            self.render_hoisted_children(
                scene,
                hoisted.pos_z_hoisted_children(),
                parent_style_transform,
                clip_rect,
            );
        }
    }

    /// Paint the z-indexed children hoisted into this stacking context, each
    /// clipped by the boxes on its containing block chain below the context's
    /// root (CSS 2.2 section 11.1.1, #2233). Children that follow one another
    /// share the clips of the boxes around them all.
    fn render_hoisted_children<'c>(
        &self,
        scene: &mut impl PaintScene,
        children: impl Iterator<Item = &'c blitz_dom::HoistedPaintChild>,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) {
        let tree = self.node.tree();
        let layers = &self.context.layer_manager;
        // Children can go back and forth between boxes, by their `z-index`.
        let mut scopes: HashMap<NodeId, HoistedScope> = HashMap::new();
        // The boxes around the last child, the outermost first, and whether
        // each has a layer.
        let mut open: Vec<(NodeId, bool)> = Vec::new();
        let mut around: Vec<NodeId> = Vec::new();
        let mut innermost = None;
        for child in children {
            let containing_block = tree[child.node_id].containing_block();
            if containing_block != innermost {
                innermost = containing_block;
                around.clear();
                around.extend(
                    std::iter::successors(containing_block, |&id| tree.get(id)?.containing_block())
                        .take_while(|&id| id != self.node.id),
                );
                around.reverse();
                let kept = open
                    .iter()
                    .zip(&around)
                    .take_while(|((open, _), id)| open == *id)
                    .count();
                for (_, layer_pushed) in open.drain(kept..).rev() {
                    layers.maybe_pop_layer(scene, layer_pushed);
                }
                for &id in &around[kept..] {
                    if !scopes.contains_key(&id) {
                        let (transform, clip_rect) = match open.last() {
                            Some((parent, _)) => {
                                (scopes[parent].content_transform, scopes[parent].clip_rect)
                            }
                            None => (parent_style_transform, clip_rect),
                        };
                        scopes.insert(id, self.hoisted_scope(id, transform, clip_rect));
                    }
                    let scope = &scopes[&id];
                    let layer_pushed = scope.clip.as_ref().is_some_and(|clip| {
                        layers.maybe_push_layer(scene, true, 1.0, scope.transform, clip, None, None)
                    });
                    open.push((id, layer_pushed));
                }
            }

            let clip_rect = open
                .last()
                .map_or(clip_rect, |(id, _)| scopes[id].clip_rect);
            if clip_rect.is_zero_area() {
                continue;
            }
            let position = child.position(tree, self.node.id);
            let position = Vec2::new(f64::from(position.x), f64::from(position.y)) * self.scale;
            self.render_node(
                scene,
                child.node_id,
                parent_style_transform.pre_translate(position),
                clip_rect,
            );
        }
        for (_, layer_pushed) in open.into_iter().rev() {
            layers.maybe_pop_layer(scene, layer_pushed);
        }
    }

    /// A box between this stacking context's root and its hoisted children.
    fn hoisted_scope(
        &self,
        id: NodeId,
        parent_style_transform: Affine,
        clip_rect: Rect,
    ) -> HoistedScope {
        let node = &self.node.tree()[id];
        let layout = *node.final_layout();
        let transform = parent_style_transform
            * Affine::translate(
                Vec2::new(layout.location.x as f64, layout.location.y as f64) * self.scale,
            )
            * node.transform().as_deref().copied().unwrap_or_default();
        let mut scope = HoistedScope {
            transform,
            content_transform: transform.then_translate(Vec2 {
                x: -node.scroll_offset().x * self.scale,
                y: -node.scroll_offset().y * self.scale,
            }),
            clip_rect,
            clip: None,
        };
        if clip_rect.is_zero_area() {
            return scope;
        }
        let Some(styles) = node.primary_styles() else {
            return scope;
        };
        let (should_clip, is_text_input) = self.context.node_clip_info(node, id, &styles);
        if !should_clip {
            return scope;
        }

        let cx = self.context.element_cx(node, layout, transform, None);
        let clip = if is_text_input {
            cx.frame.content_box_path()
        } else {
            cx.frame.padding_box_path()
        };
        let screen_transform = Affine::translate(Vec2 {
            x: -self.context.initial_x,
            y: -self.context.initial_y,
        }) * transform;
        let clip_box = screen_transform.transform_rect_bbox(clip.bounding_box());
        scope.clip_rect = if is_representable(clip_box) {
            clip_rect.intersect(clip_box)
        } else {
            Rect::ZERO
        };
        scope.clip = (!scope.clip_rect.is_zero_area()).then_some(clip);
        scope
    }

    #[cfg(feature = "svg")]
    fn draw_svg(&self, scene: &mut impl PaintScene) {
        use style::properties::generated::longhands::object_fit::computed_value::T as ObjectFit;

        let Some(svg) = self.svg else {
            return;
        };

        let width = self.frame.content_box.width() as f32;
        let height = self.frame.content_box.height() as f32;
        let svg_size = svg.tree.size();

        let x = self.frame.content_box.origin().x;
        let y = self.frame.content_box.origin().y;

        // An SVG with an aspect ratio but no natural size is sized by the default sizing
        // algorithm, which for `none` and `scale-down` contains it within the content box.
        let object_fit = match self.style.clone_object_fit() {
            ObjectFit::None | ObjectFit::ScaleDown
                if svg.intrinsic_width().is_none()
                    && svg.intrinsic_height().is_none()
                    && svg.viewbox_aspect_ratio().is_some() =>
            {
                ObjectFit::Contain
            }
            object_fit => object_fit,
        };
        let object_position = self.style.clone_object_position();

        // Apply object-fit algorithm
        let container_size = taffy::Size { width, height };
        let object_size = taffy::Size {
            width: svg_size.width(),
            height: svg_size.height(),
        };
        let paint_size = compute_object_fit(container_size, Some(object_size), object_fit);

        // Compute object-position
        let x_offset = object_position.horizontal.resolve(
            CSSPixelLength::new(container_size.width - paint_size.width) / self.scale as f32,
        ) * self.scale as f32;
        let y_offset = object_position.vertical.resolve(
            CSSPixelLength::new(container_size.height - paint_size.height) / self.scale as f32,
        ) * self.scale as f32;
        let x = x + x_offset.px() as f64;
        let y = y + y_offset.px() as f64;

        let viewport = svg_viewport_affine(svg, paint_size.width, paint_size.height);
        let transform = (self.transform * viewport).then_translate(Vec2 { x, y });

        self.with_replaced_content_clip(
            scene,
            container_size,
            paint_size,
            x_offset.px(),
            y_offset.px(),
            |scene| {
                anyrender_svg::render_svg_tree(scene, &svg.tree, transform);
            },
        );
    }

    /// Clip replaced content to the content box when its object-fit/object-position
    /// rect overflows it.
    fn with_replaced_content_clip<S: PaintScene>(
        &self,
        scene: &mut S,
        container_size: taffy::Size<f32>,
        paint_size: taffy::Size<f32>,
        x_offset: f32,
        y_offset: f32,
        paint: impl FnOnce(&mut S),
    ) {
        let overflows = x_offset < 0.0
            || y_offset < 0.0
            || x_offset + paint_size.width > container_size.width
            || y_offset + paint_size.height > container_size.height;
        self.context.layer_manager.maybe_with_layer(
            scene,
            overflows,
            1.0,
            self.transform,
            &self.frame.content_box_path(),
            None,
            None,
            paint,
        );
    }

    fn draw_image(&self, scene: &mut impl PaintScene) {
        if let Some(image) = self.element.raster_image_data() {
            let width = self.frame.content_box.width() as u32;
            let height = self.frame.content_box.height() as u32;
            let x = self.frame.content_box.origin().x;
            let y = self.frame.content_box.origin().y;

            let object_fit = self.style.clone_object_fit();
            let object_position = self.style.clone_object_position();
            let image_rendering = self.style.clone_image_rendering();
            let quality = to_image_quality(image_rendering);

            // Apply object-fit algorithm
            let container_size = taffy::Size {
                width: width as f32,
                height: height as f32,
            };
            let object_size = taffy::Size {
                width: image.width as f32,
                height: image.height as f32,
            };
            let paint_size = compute_object_fit(container_size, Some(object_size), object_fit);

            // Compute object-position
            let x_offset = object_position.horizontal.resolve(
                CSSPixelLength::new(container_size.width - paint_size.width) / self.scale as f32,
            ) * self.scale as f32;
            let y_offset = object_position.vertical.resolve(
                CSSPixelLength::new(container_size.height - paint_size.height) / self.scale as f32,
            ) * self.scale as f32;
            let x = x + x_offset.px() as f64;
            let y = y + y_offset.px() as f64;

            let x_scale = paint_size.width as f64 / image.pixel_width as f64;
            let y_scale = paint_size.height as f64 / image.pixel_height as f64;
            let transform = self
                .transform
                .pre_translate(Vec2 { x, y })
                .pre_scale_non_uniform(x_scale, y_scale);

            self.with_replaced_content_clip(
                scene,
                container_size,
                paint_size,
                x_offset.px(),
                y_offset.px(),
                |scene| {
                    let area = Rect::new(
                        0.0,
                        0.0,
                        f64::from(image.pixel_width),
                        f64::from(image.pixel_height),
                    );
                    let style = StripPaint {
                        quality,
                        x_extend: peniko::Extend::Pad,
                        visible: self.visible_scene(),
                        edges: [None; 2],
                    };
                    paint_image_strips(scene, image, style, transform, area);
                },
            );
        }
    }

    #[cfg(feature = "custom-widget")]
    fn draw_custom_widget(&self, scene: &mut impl PaintScene) {
        if let Some(widget_scene) = self.custom_widget_scene {
            let x = self.frame.content_box.origin().x;
            let y = self.frame.content_box.origin().y;
            let transform = self.transform.then_translate(Vec2 { x, y });

            // TODO: eliminate clone
            scene.append_scene(widget_scene.clone(), transform);
        }
    }

    fn draw_sub_document(&self, scene: &mut impl PaintScene) {
        if let Some(sub_doc) = self.element.sub_doc_data().map(|doc| doc.inner()) {
            let scale = self.scale;
            let width = self.frame.content_box.width() as u32;
            let height = self.frame.content_box.height() as u32;

            // TODO: Support arbitrary transforms of subdocuments
            let translation = self.transform.translation();
            let initial_x = translation.x + self.frame.content_box.origin().x;
            let initial_y = translation.y + self.frame.content_box.origin().y;
            // let transform = self.transform.then_translate(Vec2 { x, y });

            let painter = BlitzDomPainter::new(
                &sub_doc,
                scale,
                width,
                height,
                initial_x,
                initial_y,
                self.custom_widget_scenes,
            );
            painter.paint_scene(scene);
        }
    }

    fn stroke_devtools(&self, scene: &mut impl PaintScene) {
        if self.devtools.show_layout {
            let shape = &self.frame.border_box;
            let stroke = Stroke::new(self.scale);

            let stroke_color = match self.node.taffy_display() {
                taffy::Display::Block | taffy::Display::FlowRoot => {
                    Color::new([1.0, 0.0, 0.0, 1.0])
                }
                taffy::Display::Flex => Color::new([0.0, 1.0, 0.0, 1.0]),
                taffy::Display::Grid => Color::new([0.0, 0.0, 1.0, 1.0]),
                taffy::Display::None => Color::new([0.0, 0.0, 1.0, 1.0]),
            };

            scene.stroke(&stroke, self.transform, stroke_color, None, &shape);
        }
    }
}
impl<'dom, 'a> std::ops::Deref for ElementCx<'dom, 'a> {
    type Target = BlitzDomPainter<'dom, 'a>;
    fn deref(&self) -> &Self::Target {
        self.context
    }
}

/// The top and height of a table's box, which surrounds its grid but not its
/// captions (CSS 2.1 §17.4), when it has captions.
fn table_box_extent(dom: &BaseDocument, node: &Node) -> Option<(f32, f32)> {
    use style::values::computed::table::CaptionSide;
    let SpecialElementData::TableRoot(table) = &node.element_data()?.special_data else {
        return None;
    };
    if table.captions.is_empty() {
        return None;
    }
    let (mut top, mut bottom) = (0.0f32, node.final_layout().size.height);
    for &caption in &table.captions {
        let Some(caption) = dom.get_node(caption) else {
            continue;
        };
        let layout = caption.final_layout();
        let below = caption
            .primary_styles()
            .is_some_and(|style| style.clone_caption_side() == CaptionSide::Bottom);
        if below {
            bottom = bottom.min(layout.location.y - layout.margin.top);
        } else {
            top = top.max(layout.location.y + layout.size.height + layout.margin.bottom);
        }
    }
    (bottom > top).then_some((top, bottom - top))
}

fn insets_from_taffy_rect(input: taffy::Rect<f64>) -> Insets {
    Insets {
        x0: input.left,
        y0: input.top,
        x1: input.right,
        y1: input.bottom,
    }
}

/// Convert Stylo and Taffy types into Kurbo types
fn create_css_rect(style: &ComputedValues, layout: &Layout, scale: f64) -> CssBox {
    // Resolve and rescale
    // We have to scale since document pixels are not same same as rendered pixels
    let width: f64 = layout.size.width as f64;
    let height: f64 = layout.size.height as f64;
    let border_box = Rect::new(0.0, 0.0, width * scale, height * scale);
    let border = insets_from_taffy_rect(layout.border.map(|p| p as f64 * scale));
    let padding = insets_from_taffy_rect(layout.padding.map(|p| p as f64 * scale));
    let outline_width = style.get_outline().outline_width.0.to_f64_px() * scale;

    // Resolve the radii to a length. need to downscale since the radii are in document pixels
    let resolve_w = CSSPixelLength::new(width as _);
    let resolve_h = CSSPixelLength::new(height as _);
    let resolve_radii = |radius: &BorderCornerRadius| -> Vec2 {
        Vec2 {
            x: scale * radius.0.width.0.resolve(resolve_w).px() as f64,
            y: scale * radius.0.height.0.resolve(resolve_h).px() as f64,
        }
    };
    let s_border = style.get_border();
    let border_radii = NonUniformRoundedRectRadii {
        top_left: resolve_radii(&s_border.border_top_left_radius),
        top_right: resolve_radii(&s_border.border_top_right_radius),
        bottom_right: resolve_radii(&s_border.border_bottom_right_radius),
        bottom_left: resolve_radii(&s_border.border_bottom_left_radius),
    };

    CssBox::new(border_box, border, padding, outline_width, border_radii)
}
