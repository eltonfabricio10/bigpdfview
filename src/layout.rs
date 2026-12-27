//! Geometria pura da vista: margens, ajuste (fit), rolagem
//! contínua e retângulos de destaque. Sem GTK: o motor de
//! renderização usa o mesmo cálculo de ajuste da interface.

use crate::viewer_state::{sanitize_scale, LayoutMode, ZoomMode};

pub const CONTINUOUS_TOP_MARGIN: f64 = 24.0;
pub const CONTINUOUS_BOTTOM_MARGIN: f64 = 24.0;
pub const CONTINUOUS_SIDE_MARGIN: f64 = 36.0;
pub const CONTINUOUS_PAGE_GAP: f64 = 30.0;

/// Retângulos de destaque da busca no retângulo de destino da
/// página (pixels, x/y/largura/altura). A busca devolve
/// (x1, y1, x2, y2) em pontos com origem embaixo, já na
/// orientação do PDF (`/Rotate` incluído, tamanho `page_size`).
/// Aqui vira origem em cima e gira junto com a página quando a
/// pessoa gira pelo botão — sem isto o destaque sumia da palavra
/// ao girar. Mesma conversão da seleção
/// (`selection::page_rect_to_displayed`).
pub(crate) fn search_highlight_rects(
    page_size: (f64, f64),
    rotation: i32,
    mirrored: bool,
    scale: f64,
    rectangles: &[(f64, f64, f64, f64)],
) -> Vec<(f64, f64, f64, f64)> {
    rectangles
        .iter()
        .map(|(x1, y1, x2, y2)| {
            let (page_width, page_height) = page_size;
            let rect = (
                x1.min(*x2),
                page_height - y1.max(*y2),
                (x2 - x1).abs(),
                (y2 - y1).abs(),
            );
            let displayed = crate::selection::page_rect_to_displayed(
                rect,
                page_width,
                page_height,
                rotation,
                mirrored,
            );
            (
                displayed.0 * scale,
                displayed.1 * scale,
                displayed.2 * scale,
                displayed.3 * scale,
            )
        })
        .collect()
}

/// Escala do modo de ajuste para a área visível atual. Pura:
/// interface e motor (primeira página, tamanho ainda
/// desconhecido na interface) calculam igual.
pub(crate) fn fit_scale(
    mode: ZoomMode,
    page_width_points: f64,
    page_height_points: f64,
    viewport_width: i32,
    viewport_height: i32,
    layout_mode: LayoutMode,
) -> Option<f64> {
    if !mode.is_fit()
        || !page_width_points.is_finite()
        || !page_height_points.is_finite()
        || page_width_points <= 0.0
        || page_height_points <= 0.0
        || viewport_width < 80
        || viewport_height < 80
    {
        return None;
    }
    let side_by_side = layout_mode == LayoutMode::TwoPage;
    let (available_width, available_height) = if layout_mode == LayoutMode::Continuous {
        (
            f64::from(
                viewport_width
                    .saturating_sub((CONTINUOUS_SIDE_MARGIN as i32) * 2)
                    .saturating_sub(8)
                    .max(1),
            ),
            f64::from(
                viewport_height
                    .saturating_sub((CONTINUOUS_TOP_MARGIN + CONTINUOUS_BOTTOM_MARGIN) as i32)
                    .saturating_sub(8)
                    .max(1),
            ),
        )
    } else {
        (
            f64::from(viewport_width.saturating_sub(32).max(1)),
            f64::from(viewport_height.saturating_sub(56).max(1)),
        )
    };
    // Duas páginas: a largura útil é dividida entre elas (com o vão
    // de 24 px do desenho).
    let width_scale = if side_by_side {
        (available_width - 24.0).max(1.0) / (2.0 * page_width_points)
    } else {
        available_width / page_width_points
    };
    let scale = match mode {
        ZoomMode::FitWidth => width_scale,
        ZoomMode::FitPage => {
            let height_scale = available_height / page_height_points;
            width_scale.min(height_scale)
        }
        ZoomMode::Manual => return None,
    };
    Some(sanitize_scale(scale))
}

#[cfg(test)]
mod search_highlight_tests {
    use super::search_highlight_rects;

    #[test]
    fn highlights_invert_y_and_follow_user_rotation() {
        // Página 200x100, ocorrência perto do topo (y alto na
        // origem embaixo): sem girar, destaque perto do topo.
        let rects = [(10.0, 70.0, 50.0, 80.0)];
        assert_eq!(
            search_highlight_rects((200.0, 100.0), 0, false, 1.0, &rects),
            vec![(10.0, 20.0, 40.0, 10.0)]
        );
        // Girando 90° no sentido horário, o topo da página vai
        // para a direita: o destaque acompanha a palavra.
        assert_eq!(
            search_highlight_rects((200.0, 100.0), 90, false, 1.0, &rects),
            vec![(70.0, 10.0, 10.0, 40.0)]
        );
        assert_eq!(
            search_highlight_rects((200.0, 100.0), 180, false, 1.0, &rects),
            vec![(150.0, 70.0, 40.0, 10.0)]
        );
        assert_eq!(
            search_highlight_rects((200.0, 100.0), 270, false, 1.0, &rects),
            vec![(20.0, 150.0, 10.0, 40.0)]
        );
        // Espelhada: o destaque vai para o lado oposto, sobre a
        // palavra invertida na tela.
        assert_eq!(
            search_highlight_rects((200.0, 100.0), 0, true, 1.0, &rects),
            vec![(150.0, 20.0, 40.0, 10.0)]
        );
        // Escala multiplica tudo.
        assert_eq!(
            search_highlight_rects((200.0, 100.0), 0, false, 2.0, &rects),
            vec![(20.0, 40.0, 80.0, 20.0)]
        );
    }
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

#[cfg(test)]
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

#[cfg(test)]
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

/// First and last page (inclusive) intersecting the viewport in
/// continuous mode. The scroll handler requests exactly these pages as
/// visible companions, so a page on screen is never left white waiting
/// for the ±2 prefetch (at low zoom three or more pages can show).
#[cfg(test)]
pub(crate) fn continuous_visible_range(
    scroll_offset: f64,
    viewport_height: f64,
    sizes: &[(f64, f64)],
    fallback_height_points: f64,
    page_count: i32,
    scale: f64,
    rotation: i32,
) -> Option<(i32, i32)> {
    if page_count <= 0 {
        return None;
    }
    let tops = continuous_page_tops(sizes, fallback_height_points, page_count, scale, rotation);
    let view_top = scroll_offset.max(0.0);
    let view_bottom = view_top + viewport_height.max(0.0);
    let page_height = |index: i32| -> f64 {
        if (index as usize) < sizes.len() {
            let (_, height_points) =
                rotated_size(sizes[index as usize].0, sizes[index as usize].1, rotation);
            (height_points.max(1.0) * scale.max(0.1)).max(1.0)
        } else {
            (fallback_height_points.max(1.0) * scale.max(0.1)).max(1.0)
        }
    };
    // First page whose bottom is below the viewport top.
    let first = tops
        .iter()
        .enumerate()
        .find(|(index, top)| **top + page_height(*index as i32) > view_top)
        .map(|(index, _)| index as i32)
        .unwrap_or(page_count - 1);
    // Last page whose top is above the viewport bottom.
    let last = tops
        .iter()
        .enumerate()
        .rev()
        .find(|(_, top)| **top < view_bottom)
        .map(|(index, _)| index as i32)
        .unwrap_or(first);
    Some((first.min(last), last.max(first)))
}

/// Snaps a drawing coordinate to the nearest whole pixel. Fractional
/// origins make Cairo resample the whole page raster (bilinear blur
/// and a much more expensive paint); whole-pixel origins blit it.
pub(crate) fn snap_pixel(value: f64) -> f64 {
    value.round()
}

#[cfg(test)]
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
        continuous_content_height, continuous_content_height_for_sizes, continuous_page_at_offset,
        continuous_page_at_offset_for_sizes, continuous_page_top, continuous_page_top_for_sizes,
        continuous_page_tops, continuous_visible_range, rotated_size, snap_pixel,
        CONTINUOUS_TOP_MARGIN,
    };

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
    fn visible_range_covers_every_page_on_screen() {
        // Pages of 100, 200 and 50 points at scale 2: tops 24/254/684,
        // heights 200/400/100.
        let sizes = [(100.0, 100.0), (100.0, 200.0), (100.0, 50.0)];
        // Viewport over the first page only.
        assert_eq!(
            continuous_visible_range(0.0, 200.0, &sizes, 100.0, 3, 2.0, 0),
            Some((0, 0))
        );
        // Low zoom / tall viewport: all three pages intersect.
        assert_eq!(
            continuous_visible_range(0.0, 900.0, &sizes, 100.0, 3, 2.0, 0),
            Some((0, 2))
        );
        // Scrolled into the tall middle page, reaching the last one.
        assert_eq!(
            continuous_visible_range(600.0, 200.0, &sizes, 100.0, 3, 2.0, 0),
            Some((1, 2))
        );
        // Past the end still reports the last page, never an empty range.
        assert_eq!(
            continuous_visible_range(5000.0, 200.0, &sizes, 100.0, 3, 2.0, 0),
            Some((2, 2))
        );
        assert_eq!(
            continuous_visible_range(0.0, 200.0, &sizes, 100.0, 0, 2.0, 0),
            None
        );
    }

    #[test]
    fn snap_pixel_rounds_to_whole_pixels() {
        assert_eq!(snap_pixel(10.4), 10.0);
        assert_eq!(snap_pixel(10.5), 11.0);
        assert_eq!(snap_pixel(-3.4), -3.0);
        assert_eq!(snap_pixel(24.0), 24.0);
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
