pub const CONTINUOUS_TOP_MARGIN: f64 = 24.0;
pub const CONTINUOUS_BOTTOM_MARGIN: f64 = 24.0;
pub const CONTINUOUS_SIDE_MARGIN: f64 = 36.0;
pub const CONTINUOUS_PAGE_GAP: f64 = 30.0;

pub(crate) fn cairo_search_highlight_rects(
    page_height_points: f64,
    scale: f64,
    rectangles: &[(f64, f64, f64, f64)],
) -> Vec<(f64, f64, f64, f64)> {
    rectangles
        .iter()
        .map(|(x1, y1, x2, y2)| {
            let x_left = (*x1 * scale).min(*x2 * scale);
            let x_right = (*x1 * scale).max(*x2 * scale);
            let y_top = (page_height_points - *y2) * scale;
            let y_bottom = (page_height_points - *y1) * scale;
            let top = y_top.min(y_bottom);
            let bottom = y_top.max(y_bottom);
            (x_left, top, x_right, bottom)
        })
        .collect()
}

pub(crate) fn compute_fit_width_scale(page_width_points: f64, viewport_width: i32) -> f64 {
    // B50: a zero or non-finite page width (corrupt page metadata)
    // divided the viewport into infinity or NaN, which the zoom then
    // clamped unpredictably. Fall back to 1.0.
    if !page_width_points.is_finite() || page_width_points <= 0.0 {
        return 1.0;
    }
    let available_width = f64::from(viewport_width.max(1));
    (available_width / page_width_points).clamp(0.1, 4.0)
}

pub(crate) fn compute_fit_page_scale(
    page_width_points: f64,
    page_height_points: f64,
    viewport_width: i32,
    viewport_height: i32,
) -> f64 {
    // B50: same guard as `compute_fit_width_scale`.
    if !page_width_points.is_finite()
        || page_width_points <= 0.0
        || !page_height_points.is_finite()
        || page_height_points <= 0.0
    {
        return 1.0;
    }
    let available_width = f64::from(viewport_width.max(1));
    let available_height = f64::from(viewport_height.max(1));
    let width_scale = available_width / page_width_points;
    let height_scale = available_height / page_height_points;
    width_scale.min(height_scale).clamp(0.1, 4.0)
}

#[cfg(test)]
pub(crate) fn continuous_page_stride(page_height_points: f64, scale: f64) -> f64 {
    (page_height_points.max(1.0) * scale.max(0.1)) + CONTINUOUS_PAGE_GAP
}

/// Rotated page dimensions: 90°/270° swap width and height.
pub(crate) fn rotated_size(width_points: f64, height_points: f64, rotation: i32) -> (f64, f64) {
    match rotation.rem_euclid(360) {
        90 | 270 => (height_points, width_points),
        _ => (width_points, height_points),
    }
}

/// Top offset (in pixels) of each page in continuous mode, from the per-page
/// sizes table (unrotated points). Falls back to a uniform height when the
/// table is missing or does not cover every page.
pub(crate) fn continuous_page_tops(
    sizes: &[(f64, f64)],
    fallback_height_points: f64,
    page_count: i32,
    scale: f64,
    rotation: i32,
) -> Vec<f64> {
    let mut tops = Vec::with_capacity(page_count.max(0) as usize);
    let mut top = CONTINUOUS_TOP_MARGIN;
    for index in 0..page_count {
        tops.push(top);
        let height = if (index as usize) < sizes.len() {
            let (_, height_points) =
                rotated_size(sizes[index as usize].0, sizes[index as usize].1, rotation);
            (height_points.max(1.0) * scale.max(0.1)).max(1.0)
        } else {
            (fallback_height_points.max(1.0) * scale.max(0.1)).max(1.0)
        };
        top += height + CONTINUOUS_PAGE_GAP;
    }
    tops
}

pub(crate) fn continuous_page_top_for_sizes(
    page_index: i32,
    sizes: &[(f64, f64)],
    fallback_height_points: f64,
    page_count: i32,
    scale: f64,
    rotation: i32,
) -> f64 {
    let tops = continuous_page_tops(sizes, fallback_height_points, page_count, scale, rotation);
    tops.get(page_index.max(0) as usize)
        .copied()
        .unwrap_or(CONTINUOUS_TOP_MARGIN)
}

pub(crate) fn continuous_page_at_offset_for_sizes(
    scroll_offset: f64,
    viewport_height: f64,
    sizes: &[(f64, f64)],
    fallback_height_points: f64,
    page_count: i32,
    scale: f64,
    rotation: i32,
) -> i32 {
    if page_count <= 0 {
        return 0;
    }
    let viewport_center = scroll_offset.max(0.0) + viewport_height.max(0.0) * 0.5;
    let tops = continuous_page_tops(sizes, fallback_height_points, page_count, scale, rotation);
    let mut selected = 0;
    for (index, top) in tops.iter().enumerate() {
        if viewport_center >= *top {
            selected = index as i32;
        } else {
            break;
        }
    }
    selected.clamp(0, page_count - 1)
}

pub(crate) fn continuous_content_height_for_sizes(
    sizes: &[(f64, f64)],
    fallback_height_points: f64,
    page_count: i32,
    scale: f64,
    rotation: i32,
) -> i32 {
    let page_count = page_count.max(1);
    if sizes.is_empty() {
        return continuous_content_height(
            (fallback_height_points.max(1.0) * scale.max(0.1)) as i32,
            page_count,
        );
    }
    let tops = continuous_page_tops(sizes, fallback_height_points, page_count, scale, rotation);
    let last_top = tops.last().copied().unwrap_or(CONTINUOUS_TOP_MARGIN);
    let last_height = if ((page_count - 1) as usize) < sizes.len() {
        let (_, height_points) = rotated_size(
            sizes[(page_count - 1) as usize].0,
            sizes[(page_count - 1) as usize].1,
            rotation,
        );
        (height_points.max(1.0) * scale.max(0.1)).max(1.0)
    } else {
        fallback_height_points.max(1.0) * scale.max(0.1)
    };
    (last_top + last_height + CONTINUOUS_BOTTOM_MARGIN).ceil() as i32
}

#[cfg(test)]
pub(crate) fn continuous_page_top(page_index: i32, page_height_points: f64, scale: f64) -> f64 {
    CONTINUOUS_TOP_MARGIN
        + f64::from(page_index.max(0)) * continuous_page_stride(page_height_points, scale)
}

#[cfg(test)]
pub(crate) fn continuous_page_at_offset(
    scroll_offset: f64,
    viewport_height: f64,
    page_height_points: f64,
    scale: f64,
    page_count: i32,
) -> i32 {
    if page_count <= 0 {
        return 0;
    }
    let viewport_center = scroll_offset.max(0.0) + viewport_height.max(0.0) * 0.5;
    let offset = (viewport_center - CONTINUOUS_TOP_MARGIN).max(0.0);
    let stride = continuous_page_stride(page_height_points, scale);
    ((offset / stride).floor() as i32).clamp(0, page_count - 1)
}

pub(crate) fn continuous_content_height(page_height_px: i32, page_count: i32) -> i32 {
    let page_count = page_count.max(1);
    let page_height = f64::from(page_height_px.max(1));
    let total = CONTINUOUS_TOP_MARGIN
        + f64::from(page_count) * page_height
        + f64::from(page_count.saturating_sub(1)) * CONTINUOUS_PAGE_GAP
        + CONTINUOUS_BOTTOM_MARGIN;
    total.ceil() as i32
}

#[cfg(test)]
mod tests {
    use super::{
        compute_fit_page_scale, compute_fit_width_scale, continuous_content_height,
        continuous_content_height_for_sizes, continuous_page_at_offset,
        continuous_page_at_offset_for_sizes, continuous_page_top, continuous_page_top_for_sizes,
        continuous_page_tops, rotated_size, CONTINUOUS_TOP_MARGIN,
    };

    #[test]
    fn fit_scales_reject_invalid_page_dimensions() {
        // B50: zero, negative and non-finite dimensions used to
        // divide into infinity/NaN.
        assert_eq!(compute_fit_width_scale(0.0, 800), 1.0);
        assert_eq!(compute_fit_width_scale(-100.0, 800), 1.0);
        assert_eq!(compute_fit_width_scale(f64::NAN, 800), 1.0);
        assert_eq!(compute_fit_width_scale(f64::INFINITY, 800), 1.0);
        assert_eq!(compute_fit_page_scale(612.0, 0.0, 800, 600), 1.0);
        assert_eq!(compute_fit_page_scale(0.0, 792.0, 800, 600), 1.0);
        assert_eq!(compute_fit_page_scale(f64::NAN, 792.0, 800, 600), 1.0);
        assert_eq!(compute_fit_page_scale(612.0, f64::NAN, 800, 600), 1.0);
    }

    #[test]
    fn fit_scales_stay_sane_for_valid_dimensions() {
        let scale = compute_fit_width_scale(612.0, 800);
        assert!((scale - 800.0 / 612.0).abs() < 1e-9);
        let scale = compute_fit_page_scale(612.0, 792.0, 800, 600);
        assert!((scale - (600.0f64 / 792.0).min(800.0 / 612.0)).abs() < 1e-9);
    }

    #[test]
    fn continuous_page_uses_viewport_center_for_selection() {
        assert_eq!(continuous_page_at_offset(0.0, 300.0, 600.0, 1.0, 4), 0);
        assert_eq!(
            continuous_page_at_offset(CONTINUOUS_TOP_MARGIN + 500.0, 300.0, 600.0, 1.0, 4,),
            1
        );
    }

    #[test]
    fn heterogeneous_page_sizes_keep_each_page_offset_correct() {
        // Pages of 100, 200 and 50 points at scale 2: tops must follow the
        // accumulated heights, so a short page does not push the next one
        // too far down (and a tall page does not hide the next one).
        let sizes = [(100.0, 100.0), (100.0, 200.0), (100.0, 50.0)];
        let tops = continuous_page_tops(&sizes, 100.0, 3, 2.0, 0);
        assert_eq!(tops, vec![24.0, 254.0, 684.0]);
        assert_eq!(
            continuous_page_top_for_sizes(2, &sizes, 100.0, 3, 2.0, 0),
            684.0
        );
        assert_eq!(
            continuous_content_height_for_sizes(&sizes, 100.0, 3, 2.0, 0),
            808
        );
        // Viewport centered on the tall middle page selects it.
        assert_eq!(
            continuous_page_at_offset_for_sizes(300.0, 200.0, &sizes, 100.0, 3, 2.0, 0),
            1
        );
        // Scrolled to the end, the last (short) page is selected.
        assert_eq!(
            continuous_page_at_offset_for_sizes(700.0, 200.0, &sizes, 100.0, 3, 2.0, 0),
            2
        );
    }

    #[test]
    fn rotation_swaps_dimensions_for_continuous_geometry() {
        assert_eq!(rotated_size(100.0, 200.0, 0), (100.0, 200.0));
        assert_eq!(rotated_size(100.0, 200.0, 90), (200.0, 100.0));
        assert_eq!(rotated_size(100.0, 200.0, 270), (200.0, 100.0));
        assert_eq!(rotated_size(100.0, 200.0, 180), (100.0, 200.0));
    }

    #[test]
    fn sizes_geometry_matches_uniform_geometry_for_uniform_documents() {
        let sizes = [(100.0, 300.0); 4];
        for index in 0..4 {
            assert_eq!(
                continuous_page_top_for_sizes(index, &sizes, 300.0, 4, 1.0, 0),
                continuous_page_top(index, 300.0, 1.0)
            );
        }
        assert_eq!(
            continuous_content_height_for_sizes(&sizes, 300.0, 4, 1.0, 0),
            continuous_content_height(300, 4)
        );
    }
}
