//! Enable the dom to lay itself out using taffy
//!
//! In servo, style and layout happen together during traversal
//! However, in Blitz, we do a style pass then a layout pass.
//! This is slower, yes, but happens fast enough that it's not a huge issue.

use crate::node::{ComputedStyleRef, ImageData, NodeData, SpecialElementData};
use crate::{document::BaseDocument, dom_node_id, node::Node, taffy_node_id};
use markup5ever::{LocalName, local_name};
use std::cell::Ref;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use style::Atom;
use style::values::computed::CSSPixelLength;
use style::values::computed::length_percentage::CalcLengthPercentage;
use stylo_taffy::TaffyStyloStyle;
use taffy::{
    AxisStaticEdge, AxisStaticPosition, BlockContext, CoreStyle as _, DetailedLayoutInfo,
    FlexDirection, LayoutContainingBlock, LayoutPartialTree, MaybeMath as _, MaybeResolve as _,
    NodeId, OofCandidate,
    ResolveOrZero, RoundTree, RunMode, TraversePartialTree, TraverseTree, compute_block_layout,
    compute_cached_layout, compute_flexbox_layout, compute_grid_layout, compute_leaf_layout,
    compute_oof_layout, prelude::*,
};

pub(crate) mod block_item;
pub(crate) mod construct;
pub(crate) mod damage;
pub(crate) mod inline;
pub(crate) mod list;
pub(crate) mod paint_tree;
pub(crate) mod replaced;
pub(crate) mod round;
pub(crate) mod table;
pub(crate) mod text_transform;
#[cfg(feature = "writing-mode")]
pub(crate) mod writing_mode;

use self::replaced::{
    IntrinsicSizes, ReplacedContext, compute_replaced_layout, is_replaced_element,
};
use self::table::TableTreeWrapper;

/// The default object size for replaced elements
/// (https://drafts.csswg.org/css-images/#default-object-size).
const DEFAULT_OBJECT_SIZE: taffy::Size<f32> = taffy::Size {
    width: 300.0,
    height: 150.0,
};

/// The intrinsic dimensions and default object size for a replaced element
/// whose intrinsic dimensions are determined by its tag: an image with no
/// loaded resource has no intrinsic dimensions and a zero default object size;
/// a canvas has an intrinsic size and aspect ratio given by its width/height
/// attributes (defaulting to 300x150); other replaced elements (video, iframe,
/// embed) have no intrinsic dimensions and the 300x150 default object size.
fn tag_intrinsic_sizes(
    tag_name: &LocalName,
    attr_size: taffy::Size<Option<f32>>,
) -> (IntrinsicSizes, taffy::Size<f32>) {
    if *tag_name == local_name!("img") || *tag_name == local_name!("svg") {
        return (IntrinsicSizes::default(), taffy::Size::ZERO);
    }
    if *tag_name == local_name!("canvas") {
        let width = attr_size.width.unwrap_or(300.0);
        let height = attr_size.height.unwrap_or(150.0);
        return (
            IntrinsicSizes {
                width: Some(width),
                height: Some(height),
                ratio: Some(width / height),
            },
            DEFAULT_OBJECT_SIZE,
        );
    }
    (IntrinsicSizes::default(), DEFAULT_OBJECT_SIZE)
}

pub(crate) fn resolve_calc_value(calc_ptr: *const (), parent_size: f32) -> f32 {
    let calc = unsafe { &*(calc_ptr as *const CalcLengthPercentage) };
    let result = calc.resolve(CSSPixelLength::new(parent_size));
    result.px()
}

/// Per-pass layout state: wraps the document for the duration of a layout pass and carries
/// the Taffy tree trait implementations. Derefs to [`BaseDocument`].
pub(crate) struct LayoutPassState<'doc> {
    doc: &'doc mut BaseDocument,
    /// Whether the box whose layout algorithm is running is only measured.
    measuring: bool,
    /// The writing mode of the box whose layout algorithm is currently running (see
    /// `layout::writing_mode`). Child styles read during that algorithm are expressed in its axes.
    #[cfg(feature = "writing-mode")]
    pub(crate) layout_wm: stylo_taffy::WritingMode,
    /// The root element and the writing mode its algorithm runs in (see `BaseDocument::root_layout_wm`).
    #[cfg(feature = "writing-mode")]
    root_id: Option<crate::NodeId>,
    #[cfg(feature = "writing-mode")]
    root_wm: stylo_taffy::WritingMode,
    /// Whether the node whose layout algorithm is running aligns its children's `align-self` in its
    /// inline axis (a column flex container).
    #[cfg(feature = "writing-mode")]
    pub(crate) current_align_axis_is_inline: bool,
    /// The box currently being laid out in an orthogonal flow and its containing block's inline
    /// size, against which its percentage padding resolves (see `layout::writing_mode`).
    #[cfg(feature = "writing-mode")]
    pub(crate) orthogonal_percent_basis: Option<(crate::NodeId, f32)>,
}

impl<'doc> LayoutPassState<'doc> {
    /// The containing block's inline size when `dom_id` is the box currently laid out in an orthogonal
    /// flow: its percentage padding resolves against it (see `layout::writing_mode`).
    #[inline]
    fn orthogonal_percent_basis_of(&self, dom_id: crate::NodeId) -> Option<f32> {
        #[cfg(feature = "writing-mode")]
        {
            self.orthogonal_percent_basis
                .filter(|(node, _)| *node == dom_id)
                .map(|(_, basis)| basis)
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            let _ = dom_id;
            None
        }
    }

    /// For an `<img>` that won't load, the size of its alt text in its font,
    /// which browsers show in its place: on one line, or wrapped inside a
    /// width or max-width the image is given. `None` for any other node or an
    /// empty alt, which leaves the image without a natural size.
    fn unavailable_image_alt_size(
        &mut self,
        dom_id: crate::NodeId,
        inputs: &taffy::LayoutInput,
    ) -> Option<taffy::Size<f32>> {
        let doc = &mut *self.doc;
        let node = &doc.nodes[dom_id];
        let element = node.element_data()?;
        let SpecialElementData::Image(image) = &element.special_data else {
            return None;
        };
        if !matches!(**image, ImageData::Unavailable) {
            return None;
        }
        let alt = element.attr(local_name!("alt"))?.trim();
        if alt.is_empty() {
            return None;
        }
        let style = node.primary_styles()?;
        let wrap_width = {
            let layout_style = node.layout_style();
            let parent_width = inputs.parent_size.width;
            let frame = layout_style
                .padding()
                .resolve_or_zero(parent_width, resolve_calc_value)
                .horizontal_axis_sum()
                + layout_style
                    .border()
                    .resolve_or_zero(parent_width, resolve_calc_value)
                    .horizontal_axis_sum();
            [
                inputs.known_dimensions.width.map(|width| width - frame),
                layout_style
                    .size()
                    .width
                    .maybe_resolve(parent_width, resolve_calc_value),
                layout_style
                    .max_size()
                    .width
                    .maybe_resolve(parent_width, resolve_calc_value),
            ]
            .into_iter()
            .flatten()
            .reduce(f32::min)
            .map(|width| width.max(0.0))
        };
        let text_style = crate::stylo_to_parley::style(dom_id, &style);
        let scale = doc.viewport.scale();
        let mut font_ctx = doc.font_ctx.lock().unwrap();
        let mut builder = doc
            .layout_ctx
            .tree_builder(&mut font_ctx, scale, true, &text_style);
        builder.push_text(alt);
        let mut layout = builder.build().0;
        layout.break_all_lines(wrap_width.map(|width| width * scale));
        Some(taffy::Size {
            width: layout.full_width() / scale,
            height: layout.height() / scale,
        })
    }

    pub(crate) fn new(doc: &'doc mut BaseDocument) -> Self {
        #[cfg(feature = "writing-mode")]
        let root_id = doc.try_root_element().map(|root| root.id);
        Self {
            #[cfg(feature = "writing-mode")]
            root_wm: root_id.map_or(stylo_taffy::WritingMode::empty(), |id| {
                doc.root_layout_wm(id)
            }),
            doc,
            measuring: false,
            #[cfg(feature = "writing-mode")]
            root_id,
            #[cfg(feature = "writing-mode")]
            layout_wm: stylo_taffy::WritingMode::empty(),
            #[cfg(feature = "writing-mode")]
            current_align_axis_is_inline: false,
            #[cfg(feature = "writing-mode")]
            orthogonal_percent_basis: None,
        }
    }
}

impl Deref for LayoutPassState<'_> {
    type Target = BaseDocument;
    fn deref(&self) -> &BaseDocument {
        self.doc
    }
}

impl DerefMut for LayoutPassState<'_> {
    fn deref_mut(&mut self) -> &mut BaseDocument {
        self.doc
    }
}

impl LayoutPassState<'_> {
    fn node_from_id(&self, node_id: taffy::prelude::NodeId) -> &Node {
        &self.nodes[dom_node_id(node_id)]
    }
    fn node_from_id_mut(&mut self, node_id: taffy::prelude::NodeId) -> &mut Node {
        &mut self.nodes[dom_node_id(node_id)]
    }
}

impl LayoutPassState<'_> {
    /// Run the node's layout algorithm, then lay out the out-of-flow (absolute/fixed)
    /// boxes for which it is the containing block. Must be called inside the layout
    /// cache wrapper so that cache hits do not re-run the out-of-flow pass.
    fn compute_child_layout_internal(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        let measuring =
            std::mem::replace(&mut self.measuring, inputs.run_mode == RunMode::ComputeSize);
        if measuring && inputs.run_mode == RunMode::PerformLayout {
            let parent = self.node_from_id(node_id).layout_parent.get();
            self.outdate_layouts(parent);
        }
        #[cfg(feature = "writing-mode")]
        let output = self.compute_child_layout_in_own_wm(node_id, inputs, block_ctx);
        #[cfg(not(feature = "writing-mode"))]
        let output = self.compute_child_layout_in_current_wm(node_id, inputs, block_ctx);
        self.measuring = measuring;
        output
    }

    /// Marks the kept layouts of a box and of those around it as outdated,
    /// since boxes in it are laid out while it is only measured. A line does
    /// that to find the baseline of a box in it, and a table to find its
    /// width. The boxes inside then have places for the size measured, and a
    /// layout kept from before wouldn't put them back.
    fn outdate_layouts(&mut self, mut dom_id: Option<crate::NodeId>) {
        while let Some(id) = dom_id {
            let node = &mut self.nodes[id];
            if let Some(data) = node.try_layout_data_mut() {
                data.layout_outdated = true;
            }
            dom_id = node.layout_parent.get();
        }
    }

    /// Lay out `node_id` in the writing mode of the currently running algorithm (its parent's)
    pub(crate) fn compute_child_layout_in_current_wm(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        let mut output = self.dispatch_child_layout(node_id, inputs, block_ctx);
        if inputs.run_mode == RunMode::PerformLayout {
            compute_oof_layout(self, node_id, &mut output);
            // Taffy's block layout finds a block container's first baseline
            // only. Its last is that of its last in-flow child that has one,
            // which an inline block sits on (CSS 2.1 section 10.8.1).
            let dom_id = dom_node_id(node_id);
            let node = &self.nodes[dom_id];
            let last_baseline = output.baselines.last.or_else(|| {
                (!node.flags.is_inline_root()
                    && !node.flags.is_table_root()
                    && matches!(node.taffy_display(), Display::Block | Display::FlowRoot))
                .then(|| self.last_in_flow_baseline(dom_id))
                .flatten()
            });
            if let NodeData::Element(data) | NodeData::AnonymousBlock(data) =
                &mut self.nodes[dom_id].data
            {
                data.layout_data_mut().last_baseline = last_baseline;
            }
        }
        output
    }

    /// The last baseline of a block container's last in-flow child that has
    /// one, from the container's top, as its children were last laid out.
    fn last_in_flow_baseline(&self, dom_id: crate::NodeId) -> Option<f32> {
        let node = &self.nodes[dom_id];
        let children = node.layout_children.borrow();
        children.as_deref()?.iter().rev().find_map(|&child_id| {
            let child = &self.nodes[child_id];
            let (NodeData::Element(data) | NodeData::AnonymousBlock(data)) = &child.data else {
                return None;
            };
            let floats = child
                .primary_styles()
                .is_some_and(|style| style.clone_float() != style::computed_values::float::T::None);
            if child.is_out_of_flow() || floats {
                return None;
            }
            let baseline = data.layout_data().last_baseline?;
            Some(child.unrounded_layout().location.y + baseline)
        })
    }

    /// The style of a node being laid out *by* the node whose algorithm is currently running,
    /// expressed in that node's writing mode (see `layout::writing_mode`).
    #[inline]
    pub(crate) fn child_layout_style<'a>(
        &self,
        node: &'a Node,
    ) -> stylo_taffy::TaffyStyloStyle<ComputedStyleRef<'a>> {
        #[cfg(feature = "writing-mode")]
        {
            let mut style = node.layout_style_in(self.layout_wm);
            style.align_axis_is_inline = self.current_align_axis_is_inline;
            style
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            node.layout_style()
        }
    }

    fn dispatch_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        let orthogonal_percent_basis = self.orthogonal_percent_basis_of(dom_node_id(node_id));
        let unavailable_image_alt = self.unavailable_image_alt_size(dom_node_id(node_id), &inputs);
        let node = &mut self.nodes[dom_node_id(node_id)];

        let font_styles = node.primary_styles().map(|style| {
            use style::values::computed::font::LineHeight;

            let font_size = style.clone_font_size().used_size().px();
            let line_height = match style.clone_line_height() {
                LineHeight::Normal => font_size * 1.2,
                LineHeight::Number(num) => font_size * num.0,
                LineHeight::Length(value) => value.0.px(),
            };

            (font_size, line_height)
        });
        let font_size = font_styles.map(|s| s.0);
        let resolved_line_height = font_styles.map(|s| s.1);

        match &mut node.data {
            NodeData::Text(data) => {
                // With the new "inline context" architecture all text nodes should be wrapped in an "inline layout context"
                // and should therefore never be measured individually.
                #[cfg(feature = "tracing")]
                tracing::error!(
                    node_id = ?dom_node_id(node_id),
                    data = ?data,
                    "Tried to lay out text node individually",
                );

                #[cfg(not(feature = "tracing"))]
                let _ = data;

                taffy::LayoutOutput::HIDDEN
                // unreachable!();

                // compute_leaf_layout(inputs, &node.style, |known_dimensions, available_space| {
                //     let context = TextContext {
                //         text_content: &data.content.trim(),
                //         writing_mode: WritingMode::Horizontal,
                //     };
                //     let font_metrics = FontMetrics {
                //         char_width: 8.0,
                //         char_height: 16.0,
                //     };
                //     text_measure_function(
                //         known_dimensions,
                //         available_space,
                //         &context,
                //         &font_metrics,
                //     )
                // })
            }
            NodeData::Element(element_data) | NodeData::AnonymousBlock(element_data) => {
                // TODO: deduplicate with single-line text input
                if *element_data.name.local == *"textarea" {
                    let rows = element_data
                        .attr(local_name!("rows"))
                        .and_then(|val| val.parse::<f32>().ok())
                        .unwrap_or(2.0);

                    let cols = element_data
                        .attr(local_name!("cols"))
                        .and_then(|val| val.parse::<f32>().ok());

                    let output = compute_leaf_layout(
                        inputs,
                        &node.layout_style(),
                        resolve_calc_value,
                        |_known_size, _available_space| taffy::Size {
                            width: cols
                                .map(|cols| cols * font_size.unwrap_or(16.0) * 0.6)
                                .unwrap_or(300.0),
                            height: resolved_line_height.unwrap_or(16.0) * rows,
                        },
                    );
                    if inputs.run_mode == RunMode::PerformLayout {
                        let pb = {
                            let style = node.layout_style();
                            style
                                .padding()
                                .resolve_or_zero(inputs.parent_size.width, resolve_calc_value)
                                + style
                                    .border()
                                    .resolve_or_zero(inputs.parent_size.width, resolve_calc_value)
                        };
                        let content_width = (output.size.width - pb.horizontal_axis_sum()).max(0.0);
                        let doc = &mut *self.doc;
                        let scale = doc.viewport.scale();
                        let node = &mut doc.nodes[dom_node_id(node_id)];
                        if let Some(input) = node
                            .data
                            .downcast_element_mut()
                            .and_then(|el| el.text_input_data_mut())
                        {
                            input.editor.set_width(Some(content_width * scale));
                            input.editor.refresh_layout(
                                &mut doc.font_ctx.lock().unwrap(),
                                &mut doc.layout_ctx,
                            );
                        }
                    }
                    return output;
                }

                if *element_data.name.local == *"input" {
                    match element_data.attr(local_name!("type")) {
                        // if the input type is hidden, hide it
                        Some("hidden") => {
                            return taffy::LayoutOutput::HIDDEN;
                        }
                        Some("checkbox") => {
                            return compute_leaf_layout(
                                inputs,
                                &node.layout_style(),
                                resolve_calc_value,
                                |_known_size, _available_space| {
                                    let size = node.layout_style().size();
                                    let width = size.width.resolve_or_zero(
                                        inputs.parent_size.width,
                                        resolve_calc_value,
                                    );
                                    let height = size.height.resolve_or_zero(
                                        inputs.parent_size.height,
                                        resolve_calc_value,
                                    );
                                    let min_size = width.min(height);
                                    taffy::Size {
                                        width: min_size,
                                        height: min_size,
                                    }
                                },
                            );
                        }
                        None | Some("text" | "password" | "email" | "tel" | "url" | "search") => {
                            return compute_leaf_layout(
                                inputs,
                                &node.layout_style(),
                                resolve_calc_value,
                                |_known_size, _available_space| taffy::Size {
                                    width: match inputs.available_space.width {
                                        AvailableSpace::Definite(limit) => limit.min(300.0),
                                        AvailableSpace::MinContent => 0.0,
                                        AvailableSpace::MaxContent => 300.0,
                                    },
                                    height: resolved_line_height.unwrap_or(16.0),
                                },
                            );
                        }
                        _ => {}
                    }
                }

                if is_replaced_element(&element_data.name.local)
                    || element_data.has_loaded_content_image()
                {
                    // Width/height attributes are presentational hints mapped to the CSS
                    // width/height properties by
                    // `synthesize_presentational_hints_for_legacy_attributes`, so they
                    // are already part of the style. They are only read here for the
                    // elements whose attributes determine their *intrinsic* size
                    // (canvas, and custom widgets on canvas tags).
                    let attr_size = taffy::Size {
                        width: element_data
                            .attr(local_name!("width"))
                            .and_then(|val| val.parse::<f32>().ok()),
                        height: element_data
                            .attr(local_name!("height"))
                            .and_then(|val| val.parse::<f32>().ok()),
                    };

                    let content_image = element_data
                        .content_image
                        .as_ref()
                        .filter(|data| data.status == crate::node::Status::Ok)
                        .map(|data| &data.image);
                    let shows_content_image = content_image.is_some();

                    // Get the element's intrinsic dimensions and default object size
                    let (intrinsic_sizes, default_object_size) = match (
                        content_image,
                        &element_data.special_data,
                    ) {
                        (Some(ImageData::Raster(image)), _) => {
                            let (width, height) = (image.width as f32, image.height as f32);
                            (
                                IntrinsicSizes {
                                    width: Some(width),
                                    height: Some(height),
                                    ratio: Some(width / height),
                                },
                                DEFAULT_OBJECT_SIZE,
                            )
                        }
                        #[cfg(feature = "svg")]
                        (Some(ImageData::Svg(svg)), _) => {
                            let mut width = svg.intrinsic_width();
                            let mut height = svg.intrinsic_height();
                            if width.is_none()
                                && height.is_none()
                                && svg.viewbox_aspect_ratio().is_none()
                            {
                                let size = svg.tree.size();
                                width = Some(size.width());
                                height = Some(size.height());
                            }
                            (
                                IntrinsicSizes {
                                    width,
                                    height,
                                    ratio: Some(svg.aspect_ratio()),
                                },
                                DEFAULT_OBJECT_SIZE,
                            )
                        }
                        (Some(_), _) => (IntrinsicSizes::default(), taffy::Size::ZERO),
                        (None, SpecialElementData::Image(image_data)) => match &**image_data {
                            ImageData::Raster(image) => {
                                let (width, height) = (image.width as f32, image.height as f32);
                                (
                                    IntrinsicSizes {
                                        width: Some(width),
                                        height: Some(height),
                                        ratio: Some(width / height),
                                    },
                                    DEFAULT_OBJECT_SIZE,
                                )
                            }
                            #[cfg(feature = "svg")]
                            ImageData::Svg(svg) => {
                                let mut width = svg.intrinsic_width();
                                let mut height = svg.intrinsic_height();
                                // An SVG with no declared dimensions and no viewBox has no
                                // intrinsic dimensions per CSS, but usvg still resolves a
                                // concrete size; use it in place of the default object size.
                                if width.is_none()
                                    && height.is_none()
                                    && svg.viewbox_aspect_ratio().is_none()
                                {
                                    let size = svg.tree.size();
                                    width = Some(size.width());
                                    height = Some(size.height());
                                }
                                (
                                    IntrinsicSizes {
                                        width,
                                        height,
                                        ratio: Some(svg.aspect_ratio()),
                                    },
                                    DEFAULT_OBJECT_SIZE,
                                )
                            }
                            ImageData::None => (IntrinsicSizes::default(), taffy::Size::ZERO),
                            ImageData::Unavailable => (
                                IntrinsicSizes {
                                    width: unavailable_image_alt.map(|size| size.width),
                                    height: unavailable_image_alt.map(|size| size.height),
                                    ratio: None,
                                },
                                taffy::Size::ZERO,
                            ),
                        },
                        (None, SpecialElementData::Canvas(_))
                        | (None, SpecialElementData::SubDocument(_))
                        | (None, SpecialElementData::None) => {
                            tag_intrinsic_sizes(&element_data.name.local, attr_size)
                        }
                        #[cfg(feature = "custom-widget")]
                        (None, SpecialElementData::CustomWidget(widget_data)) => {
                            let (fallback, default_object_size) =
                                tag_intrinsic_sizes(&element_data.name.local, attr_size);
                            // A canvas's content attributes determine its intrinsic size,
                            // overriding the widget-reported one; the widget-reported size
                            // in turn overrides the tag's fallback.
                            let attr_intrinsic =
                                if *element_data.name.local == local_name!("canvas") {
                                    attr_size
                                } else {
                                    taffy::Size::NONE
                                };
                            let attr_ratio = match (attr_intrinsic.width, attr_intrinsic.height) {
                                (Some(w), Some(h)) => Some(w / h),
                                _ => None,
                            };
                            let widget_sizes = widget_data.widget.intrinsic_sizes();
                            (
                                IntrinsicSizes {
                                    width: attr_intrinsic
                                        .width
                                        .or(widget_sizes.width)
                                        .or(fallback.width),
                                    height: attr_intrinsic
                                        .height
                                        .or(widget_sizes.height)
                                        .or(fallback.height),
                                    ratio: attr_ratio.or(widget_sizes.ratio).or(fallback.ratio),
                                },
                                default_object_size,
                            )
                        }
                        _ => unreachable!(),
                    };

                    // The denser image of an `image-set()` shows as large as the others.
                    // A density that makes the size infinite doesn't count.
                    let density = shows_content_image
                        .then(|| node.primary_styles())
                        .flatten()
                        .and_then(|style| Some(crate::stylo::content_image(&style)?.1))
                        .filter(|density| {
                            [intrinsic_sizes.width, intrinsic_sizes.height]
                                .into_iter()
                                .flatten()
                                .all(|side| (side / density).is_finite())
                        })
                        .unwrap_or(1.0);
                    let intrinsic_sizes = IntrinsicSizes {
                        width: intrinsic_sizes.width.map(|width| width / density),
                        height: intrinsic_sizes.height.map(|height| height / density),
                        ratio: intrinsic_sizes.ratio,
                    };

                    #[cfg(feature = "writing-mode")]
                    let (intrinsic_sizes, default_object_size) =
                        if node.writing_mode().is_vertical() {
                            // Intrinsic sizes are physical; the element's algorithm runs in its own writing mode
                            (
                                crate::layout::replaced::IntrinsicSizes {
                                    width: intrinsic_sizes.height,
                                    height: intrinsic_sizes.width,
                                    ratio: intrinsic_sizes.ratio.map(|ratio| 1.0 / ratio),
                                },
                                default_object_size.transpose(),
                            )
                        } else {
                            (intrinsic_sizes, default_object_size)
                        };

                    let replaced_context = ReplacedContext {
                        intrinsic_sizes,
                        default_object_size,
                    };

                    let mut style = node.layout_style();
                    style.set_percent_basis(orthogonal_percent_basis);
                    return compute_replaced_layout(
                        inputs,
                        &style,
                        resolve_calc_value,
                        &replaced_context,
                    );
                }

                if node.flags.is_table_root() {
                    // The space available to an absolutely positioned table never exceeds
                    // the size of its containing block (less the table's margins), even
                    // when negative insets would otherwise add to it
                    // (https://drafts.csswg.org/css-tables-3/#abspos).
                    let mut inputs = inputs;
                    if self.nodes[dom_node_id(node_id)].is_out_of_flow() {
                        let margin = self.nodes[dom_node_id(node_id)]
                            .layout_style()
                            .margin()
                            .resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
                        let max_available_space = inputs
                            .parent_size
                            .maybe_sub(margin.sum_axes())
                            .maybe_max(taffy::Size::ZERO);
                        inputs.available_space =
                            inputs.available_space.maybe_min(max_available_space);
                    }

                    let SpecialElementData::TableRoot(context) = &self.nodes[dom_node_id(node_id)]
                        .data
                        .downcast_element()
                        .unwrap()
                        .special_data
                    else {
                        panic!("Node marked as table root but doesn't have TableContext");
                    };
                    let context = Arc::clone(context);

                    *context.relax_text_minimums.borrow_mut() = false;
                    // The border-box width this layout gives the table, if known.
                    let table_width = inputs.known_dimensions.width.or(match inputs
                        .available_space
                        .width
                    {
                        taffy::AvailableSpace::Definite(available) => Some(
                            context
                                .style
                                .size
                                .width
                                .maybe_resolve(inputs.parent_size.width, resolve_calc_value)
                                .unwrap_or(available)
                                .maybe_min(
                                    context
                                        .style
                                        .max_size
                                        .width
                                        .maybe_resolve(inputs.parent_size.width, resolve_calc_value),
                                ),
                        ),
                        taffy::AvailableSpace::MaxContent => Some(f32::INFINITY),
                        taffy::AvailableSpace::MinContent => None,
                    });
                    let mut table_wrapper = TableTreeWrapper {
                        doc: self,
                        ctx: context,
                        fixed_style: None,
                    };
                    table_wrapper.fold_authored_widths(table_width);
                    let captions_min_width = if table_wrapper.ctx.captions.is_empty() {
                        0.0
                    } else {
                        table_wrapper.captions_min_width(inputs.parent_size.width)
                    };

                    let mut output = table_wrapper.layout_grid(node_id, inputs);

                    // A table is never narrower than its columns' minimums, even
                    // with an authored width or max-width: over-wide content
                    // widens the table instead of painting across its
                    // neighbours. In auto layout, long words in text-only cells
                    // are the exception: `overflow-wrap` may break them, so
                    // those cells wrap first and the table only widens for
                    // content that cannot wrap. Measuring a table at a finite
                    // width runs the same layout, so a parent that measures it
                    // (as a table does for a nested one) gets the size its
                    // layout has. Fixed layout sizes its columns without their
                    // content, so it widens at any width.
                    let measuring = inputs.run_mode == RunMode::ComputeSize;
                    let is_fixed = table_wrapper.ctx.is_fixed;
                    if is_fixed
                        || !measuring
                        || table_width.is_some_and(|width| width.is_finite())
                    {
                        let mut layout = taffy::LayoutInput {
                            run_mode: RunMode::PerformLayout,
                            known_dimensions: taffy::Size {
                                width: Some(output.size.width),
                                ..inputs.known_dimensions
                            },
                            ..inputs
                        };
                        let mut laid_out = if measuring {
                            // The cells move even when their own layouts fit.
                            table_wrapper.doc.outdate_layouts(Some(dom_node_id(node_id)));
                            table_wrapper.layout_grid(node_id, layout)
                        } else {
                            output
                        };
                        // Laid out without a width, the grid may size its columns
                        // for the space the table's `max-width` keeps it from, so
                        // it is laid out again at the width the table took.
                        if !measuring
                            && table_wrapper
                                .required_width()
                                .is_some_and(|required| required > laid_out.size.width + 0.5)
                        {
                            laid_out = table_wrapper.layout_grid(node_id, layout);
                        }
                        // Text-only cells give up their long words' widths only
                        // when the columns would overflow the table's container.
                        // Within it, the table widens to them, as in browsers.
                        let room = inputs
                            .available_space
                            .width
                            .into_option()
                            .or(inputs.parent_size.width)
                            .unwrap_or(f32::INFINITY);
                        if !is_fixed
                            && table_wrapper.required_width().is_some_and(|required| {
                                required > laid_out.size.width + 0.5 && required > room + 0.5
                            })
                        {
                            *table_wrapper.ctx.relax_text_minimums.borrow_mut() = true;
                            // It takes all the room it has before its words break.
                            if room > laid_out.size.width + 0.5 {
                                layout.known_dimensions.width = Some(room);
                            }
                            laid_out = table_wrapper.layout_grid(node_id, layout);
                        }
                        if let Some(required) = table_wrapper.required_width() {
                            if required > laid_out.size.width + 0.5 {
                                layout.known_dimensions.width = Some(required);
                                laid_out = table_wrapper.layout_grid(node_id, layout);
                            }
                        }
                        // Nor is it narrower than its captions, as in Blink.
                        if captions_min_width > laid_out.size.width + 0.5 {
                            layout.known_dimensions.width = Some(captions_min_width);
                            laid_out = table_wrapper.layout_grid(node_id, layout);
                        }
                        output = if measuring {
                            // Measured at a width, the table keeps the baselines
                            // its layout found, which a line it is in sits on.
                            let mut measured = taffy::LayoutOutput::from_outer_size(laid_out.size);
                            measured.baselines = laid_out.baselines;
                            measured
                        } else {
                            laid_out
                        };
                    }

                    output.size.width = output.size.width.max(captions_min_width);
                    // Captions sit above and below the table's grid.
                    if !table_wrapper.ctx.captions.is_empty() {
                        output = table_wrapper.place_captions(inputs, output);
                    }
                    // In Blink a fixed-layout table with a percentage width is
                    // a million pixels wide at its max-content size
                    // (`TableLayoutAlgorithm::ComputeMinMaxSizes`), so a cell,
                    // float or other box sized to its content takes all the
                    // room it has around one, as in browsers. Measured where
                    // its percentage has nothing to resolve against, it takes
                    // the space available.
                    if measuring
                        && is_fixed
                        && inputs.known_dimensions.width.is_none()
                        && matches!(
                            table_wrapper.ctx.style.size.width.tag(),
                            taffy::CompactLength::PERCENT_TAG | taffy::CompactLength::CALC_TAG
                        )
                    {
                        match inputs.available_space.width {
                            taffy::AvailableSpace::MaxContent => output.size.width = 1_000_000.0,
                            taffy::AvailableSpace::Definite(available)
                                if inputs.parent_size.width.is_none() =>
                            {
                                output.size.width = output.size.width.max(available);
                            }
                            _ => {}
                        }
                    }

                    // Absolutely positioned children take no part in the table grid. Their
                    // static position is the top-left of the table's content box.
                    let context = table_wrapper.ctx;
                    if inputs.run_mode == RunMode::PerformLayout && !context.oof_children.is_empty()
                    {
                        let style = &context.style;
                        let parent_width = inputs.parent_size.width;
                        let padding = style
                            .padding
                            .resolve_or_zero(parent_width, resolve_calc_value);
                        let border = style
                            .border
                            .resolve_or_zero(parent_width, resolve_calc_value);
                        let static_position = taffy::Point {
                            x: padding.left + border.left,
                            y: padding.top + border.top,
                        }
                        .map(|pos| AxisStaticPosition::from_edge(pos, AxisStaticEdge::Start));
                        let in_flow_count = context.cells.len();
                        for (idx, (child_id, position)) in context.oof_children.iter().enumerate() {
                            output.oof_candidates.push(OofCandidate {
                                node: taffy_node_id(*child_id),
                                order: (in_flow_count + idx) as u32,
                                position: *position,
                                static_position,
                            });
                        }
                    }

                    // HACK: Cap scrollable overflow at node size to prevent scrolling
                    output.scrollable_overflow_rect.left = 0.0;
                    output.scrollable_overflow_rect.top = 0.0;
                    output.scrollable_overflow_rect.right =
                        output.scrollable_overflow_rect.right.min(output.size.width);
                    output.scrollable_overflow_rect.bottom = output
                        .scrollable_overflow_rect
                        .bottom
                        .min(output.size.height);

                    return output;
                }

                if node.flags.is_inline_root() {
                    return self.compute_inline_layout(dom_node_id(node_id), inputs, block_ctx);
                }

                // The default CSS file will set
                match node.taffy_display() {
                    Display::Block => compute_block_layout(self, node_id, inputs, block_ctx),
                    Display::FlowRoot => compute_block_layout(self, node_id, inputs, None),
                    Display::Flex => {
                        #[cfg(feature = "writing-mode")]
                        {
                            self.current_align_axis_is_inline = node.is_column_flex_container();
                        }
                        compute_flexbox_layout(self, node_id, inputs)
                    }
                    Display::Grid => compute_grid_layout(self, node_id, inputs),
                    Display::None => taffy::LayoutOutput::HIDDEN,
                }
            }
            NodeData::Document(_) => compute_block_layout(self, node_id, inputs, None),

            _ => taffy::LayoutOutput::HIDDEN,
        }
    }
}

impl TraversePartialTree for LayoutPassState<'_> {
    type ChildIter<'a>
        = RefCellChildIter<'a>
    where
        Self: 'a;

    fn child_ids(&self, node_id: NodeId) -> Self::ChildIter<'_> {
        let layout_children = self.node_from_id(node_id).layout_children.borrow(); //.unwrap().as_ref();
        RefCellChildIter::new(Ref::map(layout_children, |children| {
            children.as_ref().map(|c| c.as_slice()).unwrap_or(&[])
        }))
    }

    fn child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id)
            .layout_children
            .borrow()
            .as_ref()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    fn get_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_ref()
                .unwrap()[index],
        )
    }
}
impl TraverseTree for LayoutPassState<'_> {}

impl LayoutPartialTree for LayoutPassState<'_> {
    type CoreContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type CustomIdent = Atom;

    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        #[cfg(feature = "writing-mode")]
        {
            // Container styles are read by the node's own algorithm (or, for the containing block
            // of an out-of-flow box, by that box's algorithm) and are expressed in the node's writing mode.
            let dom_id = dom_node_id(node_id);
            let mut style = self.nodes[dom_id].layout_style_in(self.layout_wm_of(dom_id));
            style.set_percent_basis(self.orthogonal_percent_basis_of(dom_id));
            style
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            self.node_from_id(node_id).layout_style()
        }
    }

    fn set_unrounded_layout(&mut self, node_id: NodeId, layout: &Layout) {
        *self.node_from_id_mut(node_id).unrounded_layout_mut() = *layout;
    }

    fn resolve_calc_value(&self, calc_ptr: *const (), parent_size: f32) -> f32 {
        resolve_calc_value(calc_ptr, parent_size)
    }

    #[inline(always)]
    fn compute_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::LayoutInput,
    ) -> taffy::LayoutOutput {
        compute_cached_layout(self, node_id, inputs, |tree, node_id, inputs| {
            tree.compute_child_layout_internal(node_id, inputs, None)
        })
    }
}

impl LayoutContainingBlock for LayoutPassState<'_> {
    type OofItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_oof_item_style(&self, node_id: NodeId) -> Self::OofItemStyle<'_> {
        self.child_layout_style(self.node_from_id(node_id))
    }

    fn clear_hoisted_children(&mut self, node_id: NodeId) {
        let containing_block = dom_node_id(node_id);
        let Some(rare) = self.node_from_id(node_id).rare.get() else {
            return;
        };
        let mut hoisted = rare.hoisted_children.borrow_mut();
        for &hoisted_id in hoisted.iter() {
            // A box which has since been claimed by another containing block
            // must keep pointing at that one.
            if let Some(rare) = self.nodes.get(hoisted_id).and_then(|node| node.rare.get()) {
                if rare.oof_containing_block.get() == Some(containing_block) {
                    rare.oof_containing_block.set(None);
                }
            }
        }
        hoisted.clear();
    }

    fn add_hoisted_children(&mut self, node_id: NodeId, hoisted: &[NodeId]) {
        if hoisted.is_empty() {
            return;
        }
        let containing_block = dom_node_id(node_id);
        let node = self.node_from_id(node_id);
        node.make_rare()
            .hoisted_children
            .borrow_mut()
            .extend(hoisted.iter().copied().map(dom_node_id));
        for &hoisted_id in hoisted {
            self.node_from_id(hoisted_id)
                .make_rare()
                .oof_containing_block
                .set(Some(containing_block));
        }
    }

    fn get_detailed_layout_info(&self, node_id: NodeId) -> &DetailedLayoutInfo<Atom> {
        self.node_from_id(node_id)
            .element_data()
            .map(|element| &element.detailed_layout_info)
            .unwrap_or(&DetailedLayoutInfo::None)
    }
}

impl taffy::CacheTree for LayoutPassState<'_> {
    #[inline]
    fn cache_get(
        &mut self,
        node_id: NodeId,
        inputs: &taffy::LayoutInput,
    ) -> Option<taffy::LayoutOutput> {
        let data = self.node_from_id_mut(node_id).try_layout_data_mut()?;
        if data.layout_outdated && inputs.run_mode == RunMode::PerformLayout {
            return None;
        }
        data.cache.get(inputs)
    }

    #[inline]
    fn cache_store(
        &mut self,
        node_id: NodeId,
        inputs: &taffy::LayoutInput,
        layout_output: taffy::LayoutOutput,
    ) {
        let data = self.node_from_id_mut(node_id).layout_data_mut();
        if inputs.run_mode == RunMode::PerformLayout {
            data.layout_outdated = false;
        }
        data.cache.store(inputs, layout_output);
    }

    #[inline]
    fn cache_clear(&mut self, node_id: NodeId) {
        self.node_from_id_mut(node_id).clear_layout_cache();
    }
}

impl taffy::LayoutBlockContainer for LayoutPassState<'_> {
    type BlockContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type BlockItemStyle<'a>
        = block_item::BlockChildStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_block_container_style(&self, node_id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_block_child_style(&self, child_node_id: NodeId) -> Self::BlockItemStyle<'_> {
        let node = self.node_from_id(child_node_id);
        // An image that won't load is laid out with its alt text, if it has any.
        let shows_alt_text = node.element_data().is_some_and(|element| {
            let unavailable = match &element.special_data {
                SpecialElementData::Image(image) => matches!(**image, ImageData::Unavailable),
                _ => false,
            };
            unavailable
                && element
                    .attr(local_name!("alt"))
                    .is_some_and(|alt| !alt.trim().is_empty())
        });
        block_item::BlockChildStyle {
            style: self.child_layout_style(node),
            shows_alt_text,
        }
    }

    #[inline(always)]
    fn compute_block_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::LayoutOutput {
        compute_cached_layout(self, node_id, inputs, |tree, node_id, inputs| {
            tree.compute_child_layout_internal(node_id, inputs, block_ctx)
        })
    }
}

impl taffy::LayoutFlexboxContainer for LayoutPassState<'_> {
    type FlexboxContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type FlexboxItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_flexbox_container_style(&self, node_id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_flexbox_child_style(&self, child_node_id: NodeId) -> Self::FlexboxItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }
}

impl taffy::LayoutGridContainer for LayoutPassState<'_> {
    type GridContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }

    fn set_detailed_grid_info(
        &mut self,
        node_id: NodeId,
        detailed_grid_info: taffy::DetailedGridInfo<Atom>,
    ) {
        let node = self.node_from_id_mut(node_id);
        if let Some(element) = node.element_data_mut() {
            element.detailed_layout_info = DetailedLayoutInfo::Grid(Box::new(detailed_grid_info));
        }
    }
}

impl RoundTree for LayoutPassState<'_> {
    fn get_unrounded_layout(&self, node_id: NodeId) -> Layout {
        *self.node_from_id(node_id).unrounded_layout()
    }

    fn set_final_layout(&mut self, node_id: NodeId, layout: &Layout) {
        *self.node_from_id_mut(node_id).final_layout_mut() = *layout;
    }

    fn is_out_of_flow(&self, node_id: NodeId) -> bool {
        self.node_from_id(node_id).is_out_of_flow()
    }

    fn hoisted_child_count(&self, node_id: NodeId) -> usize {
        let hoisted = self.node_from_id(node_id).hoisted_children();
        hoisted.map_or(0, |hoisted| hoisted.len())
    }

    fn get_hoisted_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(self.node_from_id(node_id).hoisted_children().unwrap()[index])
    }
}

pub(crate) struct TaffyDebugTree<'doc>(pub(crate) &'doc BaseDocument);

impl TaffyDebugTree<'_> {
    fn node_from_id(&self, node_id: NodeId) -> &Node {
        &self.0.nodes[dom_node_id(node_id)]
    }
}

impl TraversePartialTree for TaffyDebugTree<'_> {
    type ChildIter<'a>
        = RefCellChildIter<'a>
    where
        Self: 'a;

    fn child_ids(&self, node_id: NodeId) -> Self::ChildIter<'_> {
        let layout_children = self.node_from_id(node_id).layout_children.borrow();
        RefCellChildIter::new(Ref::map(layout_children, |children| {
            children.as_ref().map(|c| c.as_slice()).unwrap_or(&[])
        }))
    }

    fn child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id)
            .layout_children
            .borrow()
            .as_ref()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    fn get_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_ref()
                .unwrap()[index],
        )
    }
}

impl TraverseTree for TaffyDebugTree<'_> {}

impl PrintTree for TaffyDebugTree<'_> {
    fn get_debug_label(&self, node_id: NodeId) -> &'static str {
        let node = &self.node_from_id(node_id);

        match node.data {
            NodeData::Document(_) => "DOCUMENT",
            // NodeData::Doctype { .. } => return "DOCTYPE",
            NodeData::Text { .. } => node.node_debug_str().leak(),
            NodeData::Comment { .. } => "COMMENT",
            NodeData::AnonymousBlock(_) => "ANONYMOUS BLOCK",
            NodeData::Element(_) => {
                let style = node.layout_style();
                let display = match node.taffy_display() {
                    Display::Flex => match taffy::FlexboxContainerStyle::flex_direction(&style) {
                        FlexDirection::Row | FlexDirection::RowReverse => "FLEX ROW",
                        FlexDirection::Column | FlexDirection::ColumnReverse => "FLEX COL",
                    },
                    Display::Grid => "GRID",
                    Display::Block => "BLOCK",
                    Display::FlowRoot => "FLOW ROOT",
                    Display::None => "NONE",
                };
                format!("{} ({})", node.node_debug_str(), display).leak()
            } // NodeData::ProcessingInstruction { .. } => return "PROCESSING INSTRUCTION",
        }
    }

    fn get_final_layout(&self, node_id: NodeId) -> Layout {
        *self.node_from_id(node_id).final_layout()
    }
}

// pub struct ChildIter<'a>(std::slice::Iter<'a, usize>);
// impl<'a> Iterator for ChildIter<'a> {
//     type Item = NodeId;
//     fn next(&mut self) -> Option<Self::Item> {
//         self.0.next().copied().map(NodeId::from)
//     }
// }

pub struct RefCellChildIter<'a> {
    items: Ref<'a, [crate::NodeId]>,
    idx: usize,
}
impl<'a> RefCellChildIter<'a> {
    fn new(items: Ref<'a, [crate::NodeId]>) -> RefCellChildIter<'a> {
        RefCellChildIter { items, idx: 0 }
    }
}

impl Iterator for RefCellChildIter<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<Self::Item> {
        self.items.get(self.idx).map(|id| {
            self.idx += 1;
            taffy_node_id(*id)
        })
    }
}
