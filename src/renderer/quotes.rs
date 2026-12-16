//! Auto-collapse trailing quoted reply history into a clickable `•••` toggle
//! (like Gmail's trimmed content), backed by the reader's native `<details>`
//! element (`super::details`).
//!
//! Only trailing quotes preceded by the sender's own reply content are
//! collapsed: inline/interleaved quotes and quote-only messages stay visible.
//! Find-in-page and anchor links automatically reveal collapsed quotes through
//! `details::open_section` / `details::reveal`.

use blitz_dom::{Attribute, BaseDocument, Node, NodeId, local_name, qual_name};

const QUOTE_ATTR: &str = "data-flectar-quote";
const SUMMARY_DOTS: &str = "\u{2022}\u{2022}\u{2022}";

/// Detect a trailing quoted reply block in `document` and wrap it in a closed
/// `<details data-flectar-quote=""><summary>•••</summary>...</details>`.
pub(super) fn prepare(document: &mut BaseDocument) {
    let Some(body_id) = find_body(document) else {
        return;
    };
    let Some(range) = find_trailing_quote(document, body_id) else {
        return;
    };
    if !has_content_before(document, body_id, range.first) {
        return;
    }

    let mut mutator = document.mutate();
    let details = mutator.create_element(
        qual_name!("details", html),
        vec![Attribute {
            name: blitz_dom::QualName::new(None, blitz_dom::ns!(), QUOTE_ATTR.into()),
            value: String::new(),
        }],
    );
    let summary = mutator.create_element(qual_name!("summary", html), Vec::new());
    let dots = mutator.create_text_node(SUMMARY_DOTS);
    mutator.append_children(summary, &[dots]);
    mutator.append_children(details, &[summary]);
    mutator.insert_nodes_before(range.first, &[details]);
    mutator.append_children(details, &range.nodes);
}

struct QuoteRange {
    first: NodeId,
    nodes: Vec<NodeId>,
}

fn find_body(document: &BaseDocument) -> Option<NodeId> {
    let mut found = None;
    document.visit(|id, node| {
        if found.is_none() && node.data.is_element_with_tag_name(&local_name!("body")) {
            found = Some(id);
        }
    });
    found
}

fn find_trailing_quote(document: &BaseDocument, body_id: NodeId) -> Option<QuoteRange> {
    find_in_subtree(document, body_id, body_id)
}

fn find_in_subtree(
    document: &BaseDocument,
    body_id: NodeId,
    node_id: NodeId,
) -> Option<QuoteRange> {
    let children: Vec<NodeId> = document.get_node(node_id)?.children.to_vec();
    for (idx, &child_id) in children.iter().enumerate() {
        let Some(child) = document.get_node(child_id) else {
            continue;
        };
        if is_skipped_container(child) {
            continue;
        }

        // Case 1: Outlook / Microsoft 365 / Exchange start-of-quote markers.
        // Everything from this marker to the end of its parent is quoted.
        if starts_quote(child) {
            let start_idx = include_preceding_hr(document, &children, idx);
            let nodes = children[start_idx..].to_vec();
            let last = *nodes.last()?;
            if !has_content_after(document, body_id, last) {
                return Some(QuoteRange {
                    first: nodes[0],
                    nodes,
                });
            }
            continue;
        }

        // Case 2: Explicit mail-client quote container (Gmail, Yahoo, Proton).
        if is_quote_container(child) {
            if !has_content_after(document, body_id, child_id) {
                let start_idx = include_preceding_attribution(document, &children, idx);
                let nodes = children[start_idx..=idx].to_vec();
                return Some(QuoteRange {
                    first: nodes[0],
                    nodes,
                });
            }
            continue;
        }

        // Case 3: Thunderbird `.moz-cite-prefix` followed by a trailing `<blockquote>`.
        if has_class(child, "moz-cite-prefix")
            && let Some(bq_idx) = next_non_empty_sibling(document, &children, idx)
            && let Some(bq) = document.get_node(children[bq_idx])
            && bq.data.is_element_with_tag_name(&local_name!("blockquote"))
            && !has_content_after(document, body_id, children[bq_idx])
        {
            let nodes = children[idx..=bq_idx].to_vec();
            return Some(QuoteRange {
                first: nodes[0],
                nodes,
            });
        }

        // Case 4: Generic trailing `<blockquote>` (Apple Mail `type="cite"`,
        // Fastmail, Flectar, plain-text replies, etc.).
        if child.data.is_element_with_tag_name(&local_name!("blockquote")) {
            if !has_content_after(document, body_id, child_id) {
                let start_idx = include_preceding_attribution(document, &children, idx);
                let nodes = children[start_idx..=idx].to_vec();
                return Some(QuoteRange {
                    first: nodes[0],
                    nodes,
                });
            }
            continue;
        }

        if let Some(found) = find_in_subtree(document, body_id, child_id) {
            return Some(found);
        }
    }
    None
}

fn is_skipped_container(node: &Node) -> bool {
    node.data.is_element_with_tag_name(&local_name!("details"))
        || node.data.is_element_with_tag_name(&local_name!("head"))
        || node.data.is_element_with_tag_name(&local_name!("style"))
        || node.data.is_element_with_tag_name(&local_name!("script"))
        || node.data.is_element_with_tag_name(&local_name!("template"))
}

fn has_class(node: &Node, target: &str) -> bool {
    node.data.attr(local_name!("class")).is_some_and(|classes| {
        classes
            .split_ascii_whitespace()
            .any(|class| class.eq_ignore_ascii_case(target))
    })
}

fn is_quote_container(node: &Node) -> bool {
    [
        "gmail_quote",
        "gmail_quote_container",
        "yahoo_quoted",
        "protonmail_quote",
    ]
    .into_iter()
    .any(|class| has_class(node, class))
}

fn starts_quote(node: &Node) -> bool {
    node.data.attr(local_name!("id")).is_some_and(|id| {
        matches!(
            id,
            "divRplyFwdMsg"
                | "appendonsend"
                | "OLK_SRC_BODY_SECTION"
                | "mail-editor-reference-message-container"
        )
    })
}

fn prev_non_empty_sibling(document: &BaseDocument, siblings: &[NodeId], idx: usize) -> Option<usize> {
    (0..idx)
        .rev()
        .find(|&i| !is_empty_whitespace_or_br(document, siblings[i]))
}

fn next_non_empty_sibling(document: &BaseDocument, siblings: &[NodeId], idx: usize) -> Option<usize> {
    (idx + 1..siblings.len()).find(|&i| !is_empty_whitespace_or_br(document, siblings[i]))
}

fn include_preceding_hr(document: &BaseDocument, siblings: &[NodeId], idx: usize) -> usize {
    if let Some(prev_idx) = prev_non_empty_sibling(document, siblings, idx)
        && let Some(prev) = document.get_node(siblings[prev_idx])
        && prev.data.is_element_with_tag_name(&local_name!("hr"))
    {
        return prev_idx;
    }
    idx
}

fn include_preceding_attribution(
    document: &BaseDocument,
    siblings: &[NodeId],
    idx: usize,
) -> usize {
    if let Some(prev_idx) = prev_non_empty_sibling(document, siblings, idx)
        && is_attribution_node(document, siblings[prev_idx])
    {
        return prev_idx;
    }
    idx
}

fn is_attribution_node(document: &BaseDocument, node_id: NodeId) -> bool {
    let Some(node) = document.get_node(node_id) else {
        return false;
    };
    if has_class(node, "gmail_attr") || has_class(node, "moz-cite-prefix") {
        return true;
    }
    if node.element_data().is_none() {
        return false;
    }
    let mut text = String::new();
    collect_text(document, node_id, &mut text, 260);
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 240 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "wrote:",
        "escreveu:",
        "schrieb:",
        "a écrit :",
        "a écrit:",
        "escribió:",
        "ha scritto:",
        "schreef:",
        "napisał:",
        "napisała:",
    ]
    .into_iter()
    .any(|suffix| lower.ends_with(suffix))
}

fn collect_text(document: &BaseDocument, node_id: NodeId, out: &mut String, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Some(node) = document.get_node(node_id) else {
        return;
    };
    if let Some(text) = node.text_data() {
        out.push_str(&text.content);
        return;
    }
    for &child in &node.children {
        collect_text(document, child, out, limit);
        if out.len() >= limit {
            break;
        }
    }
}

fn is_empty_whitespace_or_br(document: &BaseDocument, node_id: NodeId) -> bool {
    let Some(node) = document.get_node(node_id) else {
        return true;
    };
    if let Some(text) = node.text_data() {
        return text.content.trim().is_empty();
    }
    if node.data.is_element_with_tag_name(&local_name!("br")) {
        return true;
    }
    if node.data.is_element_with_tag_name(&local_name!("img"))
        || node.data.is_element_with_tag_name(&local_name!("hr"))
    {
        return false;
    }
    if node.element_data().is_some() {
        return node
            .children
            .iter()
            .all(|&child| is_empty_whitespace_or_br(document, child));
    }
    true
}

fn has_visible_content(document: &BaseDocument, node_id: NodeId) -> bool {
    let Some(node) = document.get_node(node_id) else {
        return false;
    };
    if is_skipped_container(node) {
        return false;
    }
    if let Some(text) = node.text_data() {
        return !text.content.trim().is_empty();
    }
    if node.data.is_element_with_tag_name(&local_name!("img")) {
        return true;
    }
    node.children
        .iter()
        .any(|&child| has_visible_content(document, child))
}

/// Returns true if there is any visible content in `body_id` strictly before
/// `target` in document order.
fn has_content_before(document: &BaseDocument, body_id: NodeId, target: NodeId) -> bool {
    fn walk(
        document: &BaseDocument,
        node_id: NodeId,
        target: NodeId,
        found_target: &mut bool,
    ) -> bool {
        if node_id == target {
            *found_target = true;
            return false;
        }
        let Some(node) = document.get_node(node_id) else {
            return false;
        };
        if is_skipped_container(node) {
            return false;
        }
        if let Some(text) = node.text_data() {
            return !text.content.trim().is_empty();
        }
        if node.data.is_element_with_tag_name(&local_name!("img")) {
            return true;
        }
        for &child in &node.children {
            if walk(document, child, target, found_target) {
                return true;
            }
            if *found_target {
                return false;
            }
        }
        false
    }
    let mut found_target = false;
    walk(document, body_id, target, &mut found_target)
}

/// Returns true if there is any visible content in `body_id` strictly after
/// `target` (outside `target`'s own subtree) in document order.
fn has_content_after(document: &BaseDocument, body_id: NodeId, target: NodeId) -> bool {
    let mut current = target;
    while current != body_id {
        let Some(parent_id) = document.get_node(current).and_then(|node| node.parent) else {
            break;
        };
        let Some(parent) = document.get_node(parent_id) else {
            break;
        };
        if let Some(pos) = parent.children.iter().position(|&id| id == current) {
            for &sibling in &parent.children[pos + 1..] {
                if has_visible_content(document, sibling) {
                    return true;
                }
            }
        }
        current = parent_id;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::super::{GpuEmailRenderer, prepare_email_html};

    fn render(html: &str) -> GpuEmailRenderer {
        let html = flectar_mail_core::mime::sanitize_html(html);
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepare_email_html(&html).expect("email should parse"));
        renderer
    }

    #[test]
    fn collapses_gmail_quote_and_expands_on_toggle() {
        let html = r#"<body>
            <p>Sounds good, let's ship it tomorrow.</p>
            <div class="gmail_quote">
                <div class="gmail_attr">On Mon, Dec 15, 2026 Alice wrote:</div>
                <blockquote><p style="height:240px">Previous message body</p></blockquote>
            </div>
        </body>"#;
        let mut renderer = render(html);
        let collapsed_height = renderer.content_height;

        assert!(renderer.toggle_section(0));
        assert!(
            renderer.content_height > collapsed_height + 180.0,
            "expanding the quote should reveal its 240px body (collapsed={collapsed_height}, expanded={})",
            renderer.content_height
        );

        assert!(renderer.toggle_section(0));
        assert!(
            (renderer.content_height - collapsed_height).abs() < 2.0,
            "collapsing again should restore the compact height"
        );
    }

    #[test]
    fn collapses_outlook_reply_marker_and_preceding_hr() {
        let html = r#"<body>
            <div>Thanks, approved.</div>
            <hr>
            <div id="divRplyFwdMsg"><b>From:</b> Alice<br><b>Sent:</b> Monday</div>
            <div><p style="height:220px">Original Outlook thread</p></div>
        </body>"#;
        let mut renderer = render(html);
        let collapsed_height = renderer.content_height;

        assert!(renderer.toggle_section(0));
        assert!(renderer.content_height > collapsed_height + 180.0);
    }

    #[test]
    fn collapses_thunderbird_and_trailing_blockquote_with_attribution() {
        let thunderbird = r#"<body>
            <p>Got it!</p>
            <div class="moz-cite-prefix">On 12/15/2026, Bob wrote:</div>
            <blockquote type="cite"><p style="height:200px">Older mail</p></blockquote>
        </body>"#;
        let mut tb = render(thunderbird);
        let tb_collapsed = tb.content_height;
        assert!(tb.toggle_section(0));
        assert!(tb.content_height > tb_collapsed + 160.0);

        let generic = r#"<body>
            <p>Agreed.</p>
            <div>Em 15/12/2026, Maria escreveu:</div>
            <blockquote><p style="height:200px">Mensagem anterior</p></blockquote>
        </body>"#;
        let mut plain = render(generic);
        let plain_collapsed = plain.content_height;
        assert!(plain.toggle_section(0));
        assert!(plain.content_height > plain_collapsed + 160.0);
    }

    #[test]
    fn does_not_collapse_inline_quotes_or_quote_only_messages() {
        let inline_reply = r#"<body>
            <p>Intro</p>
            <blockquote><p>Quoted question?</p></blockquote>
            <p>My inline answer below.</p>
        </body>"#;
        let mut inline = render(inline_reply);
        assert!(
            !inline.toggle_section(0),
            "interleaved inline quote must stay visible"
        );

        let quote_only = r#"<body>
            <div class="gmail_quote"><blockquote>Only quoted text</blockquote></div>
        </body>"#;
        let mut only = render(quote_only);
        assert!(
            !only.toggle_section(0),
            "quote-only message with no new text before it must stay visible"
        );
    }

    #[test]
    fn find_in_page_reveals_collapsed_quote() {
        let html = r#"<body>
            <p>Quick reply</p>
            <div class="gmail_quote">
                <blockquote><p style="height:240px">Secret invoice number 98765</p></blockquote>
            </div>
        </body>"#;
        let mut renderer = render(html);
        let collapsed_height = renderer.content_height;

        let (index, count, _) = renderer.find("98765", 0);
        assert_eq!((index, count), (1, 1));
        assert!(
            renderer.content_height > collapsed_height + 180.0,
            "finding text inside a collapsed quote should expand it"
        );
    }
}
