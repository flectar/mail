//! Shared zoom parsing; invalid/non-finite drafts are rejected so callers
//! can preserve fit mode and scroll position.
use crate::date_format::decimal_digit;
use std::borrow::Cow;

fn parse_zoom_percent(value: &str) -> Option<f32> {
    // An Arabic keyboard has digits and signs of its own.
    let latin = |ch| match ch {
        '٪' => '%',
        '٫' => '.',
        _ => decimal_digit(ch)
            .and_then(|digit| char::from_digit(digit, 10))
            .unwrap_or(ch),
    };
    let value = value.chars().map(latin).collect::<String>();
    let trimmed = value.trim().trim_end_matches('%').trim();
    if trimmed.is_empty() || (trimmed.contains(',') && trimmed.contains('.')) {
        return None;
    }
    let normalized = if trimmed.contains(',') {
        Cow::Owned(trimmed.replace(',', "."))
    } else {
        Cow::Borrowed(trimmed)
    };
    let parsed = normalized.parse::<f32>().ok()?;
    (parsed.is_finite() && parsed > 0.0).then_some(parsed)
}

pub(crate) fn resolve_zoom(action: &str, current: f32, minimum: f32, maximum: f32) -> Option<f32> {
    let requested = match action {
        "zoom-in" => current * 1.2,
        "zoom-out" => current / 1.2,
        "zoom-reset" => 1.0,
        _ => {
            action
                .strip_prefix("zoom-set:")
                .and_then(parse_zoom_percent)?
                / 100.0
        }
    };
    Some(requested.clamp(minimum, maximum))
}

/// Sentinel-returning wrapper for Slint's `ZoomApi.resolve` callback
/// (`-1.0` indicates rejected input, since valid zoom factors are positive).
pub(crate) fn zoom_or_invalid(action: &str, current: f32, minimum: f32, maximum: f32) -> f32 {
    resolve_zoom(action, current, minimum, maximum).unwrap_or(-1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentage_drafts_and_limits() {
        assert_eq!(resolve_zoom("zoom-set: 125% ", 1.0, 0.1, 3.0), Some(1.25));
        assert_eq!(
            resolve_zoom("zoom-set: 125.5% ", 1.0, 0.1, 3.0),
            Some(1.255)
        );
        assert_eq!(
            resolve_zoom("zoom-set: 125,5% ", 1.0, 0.1, 3.0),
            Some(1.255)
        );
        assert_eq!(resolve_zoom("zoom-set:100%", 1.0, 0.1, 3.0), Some(1.0));
        assert_eq!(resolve_zoom("zoom-set:١٢٥٪", 1.0, 0.1, 3.0), Some(1.25));
        assert_eq!(resolve_zoom("zoom-set:١٢٥٫٥", 1.0, 0.1, 3.0), Some(1.255));
        assert_eq!(resolve_zoom("zoom-set:900", 1.0, 0.1, 3.0), Some(3.0));
        assert_eq!(resolve_zoom("zoom-set:1", 1.0, 0.1, 3.0), Some(0.1));
    }

    #[test]
    fn invalid_drafts_are_rejected() {
        for invalid in [
            "NaN", "inf", "", "oops", "abc", "0", "-50%", "1,2,3", "1.2,3",
        ] {
            let action = format!("zoom-set:{invalid}");
            assert_eq!(resolve_zoom(&action, 1.25, 0.1, 3.0), None);
            assert!(zoom_or_invalid(&action, 1.25, 0.1, 3.0) < 0.0);
        }
        assert_eq!(resolve_zoom("unknown", 1.25, 0.1, 3.0), None);
    }
}
