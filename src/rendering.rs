use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::cairo::{Format, ImageSurface};
use gtk4::prelude::*;

use crate::app::{CachedPageMetadata, ViewerController};
use crate::engine::{RenderResult, RenderedPage};
use crate::layout::{continuous_content_height, continuous_content_height_for_sizes};
use crate::viewer_state::apply_render_request;
use crate::viewer_state::LayoutMode;

pub(crate) fn update_canvas_size(controller: &ViewerController) {
    let (layout_mode, split_mode, page_count) = {
        let state = controller.state.borrow();
        (state.layout_mode, state.split_mode, state.page_count)
    };
    let Some(surface) = controller.surface.borrow().as_ref().cloned() else {
        return;
    };

    // How many pages the draw function actually lays out side by side (or
    // stacked). A lone last page in two-page mode (odd page count) is a
    // single page: giving it a double-wide canvas would center it in the
    // wide canvas and leave empty space on the left of the viewport.
    let displayed_pages = {
        let state = controller.state.borrow();
        if split_mode != crate::viewer_state::SplitViewMode::Off {
            state.split_pages().len()
        } else if layout_mode == LayoutMode::TwoPage {
            state.two_page_layout_pages().len()
        } else {
            1
        }
    };

    let (content_width, content_height) = if layout_mode == LayoutMode::Continuous
        && split_mode == crate::viewer_state::SplitViewMode::Off
    {
        let (scale, rotation, sizes, fallback_height) = {
            let state = controller.state.borrow();
            (
                state.scale,
                state.rotation,
                state.page_sizes.clone(),
                state.page_height_points,
            )
        };
        let height = if sizes.is_empty() {
            continuous_content_height(surface.height(), page_count)
        } else {
            // Per-page heights: a short page must not push the next one
            // down, and the last page must stay reachable (M1).
            continuous_content_height_for_sizes(
                &sizes,
                fallback_height,
                page_count,
                scale,
                rotation,
            )
        };
        (surface.width().saturating_add(96), height)
    } else if split_mode == crate::viewer_state::SplitViewMode::Horizontal
        || (split_mode == crate::viewer_state::SplitViewMode::Off
            && layout_mode == LayoutMode::TwoPage)
    {
        if displayed_pages > 1 {
            (
                surface.width().saturating_mul(2).saturating_add(64),
                surface.height().saturating_add(32),
            )
        } else {
            (
                surface.width().saturating_add(32),
                surface.height().saturating_add(32),
            )
        }
    } else if split_mode == crate::viewer_state::SplitViewMode::Vertical {
        if displayed_pages > 1 {
            (
                surface.width().saturating_add(32),
                surface.height().saturating_mul(2).saturating_add(64),
            )
        } else {
            (
                surface.width().saturating_add(32),
                surface.height().saturating_add(32),
            )
        }
    } else {
        (
            surface.width().saturating_add(32),
            surface.height().saturating_add(32),
        )
    };
    controller.area.set_content_width(content_width);
    controller.area.set_content_height(content_height);
    // The new height only reaches the scrollbar's adjustment on the next
    // frame, but callers position the scroll right now (layout switch,
    // fit, navigation). Sync the adjustment's upper here so a set_value
    // for the current page is not clamped to the old canvas height — a
    // clamped value made the scroll handler read it as "the user scrolled
    // to page 1" and reset the current page.
    let adjustment = controller.scrolled.vadjustment();
    adjustment.set_upper(f64::from(content_height));
}

/// The cache-key scale for a page: the scale the engine will actually use
/// after its memory-budget reduction (B57). The page size comes from the
/// background sizes table, or from the current page's known dimensions when
/// the table is not ready yet. Without the page size the requested scale is
/// used and the first render corrects the key on insert.
pub(crate) fn effective_scale_for_page(
    controller: &ViewerController,
    page_index: i32,
    scale: f64,
    rotation: i32,
) -> f64 {
    let state = controller.state.borrow();
    let dims = state
        .page_sizes
        .get(page_index.max(0) as usize)
        .copied()
        .map(|(width, height)| crate::layout::rotated_size(width, height, rotation))
        .or_else(|| {
            if page_index == state.page_index
                && state.page_width_points > 0.0
                && state.page_height_points > 0.0
            {
                Some((state.page_width_points, state.page_height_points))
            } else {
                None
            }
        });
    match dims {
        Some((width, height)) => crate::engine::effective_render_scale(scale, width, height),
        None => scale,
    }
}

pub(crate) fn request_companion_render(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    scale: f64,
    rotation: i32,
) {
    let scale = effective_scale_for_page(controller, page_index, scale, rotation);
    let key = crate::viewer_state::RenderKey::new(path.clone(), page_index, scale, rotation);
    if controller.cache.borrow_mut().get(&key).is_some() {
        return;
    }
    let generation = controller.state.borrow().generation;
    controller
        .renderer
        .prefetch(path, &[page_index], scale, generation, rotation);
}

pub(crate) fn request_render(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    scale: f64,
    rotation: i32,
) {
    // B15: the poll loop must run while a render (or prefetch) is in flight.
    controller.ensure_poll_running();
    let (page_index, scale, rotation) = {
        let mut state = controller.state.borrow_mut();
        let request_path = path.clone();
        let requested_page = page_index;
        let requested_scale = scale;
        let requested_rotation = rotation;
        let render_context = apply_render_request(
            &mut state,
            Some(request_path),
            requested_page,
            requested_scale,
            requested_rotation,
        );
        let Some((_, page_index, scale, rotation)) = render_context else {
            return;
        };
        (page_index, scale, rotation)
    };
    let page_count = controller.state.borrow().page_count;
    controller
        .previous_button
        .set_sensitive(page_count > 0 && page_index > 0);
    controller
        .next_button
        .set_sensitive(page_count > 0 && page_index + 1 < page_count);

    // B16: the file on disk may have changed since the last render. When
    // its (mtime, size) fingerprint differs, every cached surface is
    // stale and must go before the lookup.
    if let Some(fingerprint) = crate::cache::file_fingerprint(&path) {
        let mut state = controller.state.borrow_mut();
        if state.cache_fingerprint != Some(fingerprint) {
            if state.cache_fingerprint.is_some() {
                controller.cache.borrow_mut().clear();
                controller.page_metadata.borrow_mut().clear();
            }
            state.cache_fingerprint = Some(fingerprint);
        }
    }

    // B57: look the page up under the scale the engine will actually use.
    // A render stored under a budget-reduced scale would otherwise never
    // be found again and would be re-rendered on every visit.
    let scale = effective_scale_for_page(controller, page_index, scale, rotation);
    let key = crate::viewer_state::RenderKey::new(path.clone(), page_index, scale, rotation);
    let generation = controller.renderer.invalidate();
    {
        let mut state = controller.state.borrow_mut();
        state.generation = generation;
        state.request_started = None;
    }
    controller
        .zoom_button
        .set_label(&format!("{:.0}%", key.scale() * 100.0));

    let cached = { controller.cache.borrow_mut().get(&key).cloned() };
    if let Some(cached) = cached {
        *controller.surface.borrow_mut() = Some(cached);
        if let Some(meta) = controller.page_metadata.borrow().get(&key).cloned() {
            let mut state = controller.state.borrow_mut();
            state.page_count = meta.page_count;
            state.page_width_points = meta.page_width_points;
            state.page_height_points = meta.page_height_points;
            // Scale may have been reduced by the engine to fit the memory budget.
            state.scale = key.scale();
            drop(state);
            controller
                .page_spin
                .set_range(1.0, f64::from(meta.page_count.max(1)));
            controller
                .page_total
                .set_text(&format!("/ {}", meta.page_count));
            controller
                .zoom_button
                .set_label(&format!("{:.0}%", key.scale() * 100.0));
            controller.sync_layout_toggle_label();
        }
        update_canvas_size(controller);
        controller.set_page_spin_value(f64::from(page_index + 1));
        controller.area.queue_draw();
        controller.status.set_text("Página carregada do cache.");
        // B20: a cached navigation still persists the view, so reopening
        // the document resumes on this page. Debounced (B24): the write
        // happens in the poll loop, 500 ms after the last navigation.
        let layout_mode = controller.state.borrow().layout_mode;
        controller.schedule_remember_document_view(
            path.clone(),
            page_index,
            scale,
            rotation,
            layout_mode.as_str(),
        );
        let page_count = controller.state.borrow().page_count;
        controller.schedule_prefetch(path, page_index, page_count, scale, generation, rotation);
        return;
    }

    let generation = controller
        .renderer
        .request(path.clone(), page_index, scale, rotation);
    {
        let mut state = controller.state.borrow_mut();
        state.generation = generation;
        state.request_started = Some(Instant::now());
    }
    controller.status.set_text("Renderizando página…");
    let count = controller.state.borrow().page_count;
    if count > 0 {
        controller.page_total.set_text(&format!("/ {count}"));
    } else {
        controller.page_total.set_text("/ …");
    }
}

pub(crate) fn present_page(controller: &ViewerController, page: RenderedPage) {
    {
        let state = controller.state.borrow();
        if page.generation != state.generation
            || state.path.as_ref() != Some(&page.path)
            || state.rotation != page.rotation
        {
            return;
        }
    }
    let key = crate::viewer_state::RenderKey::new(
        page.path.clone(),
        page.page_index,
        page.scale,
        page.rotation,
    );
    let render_time = if page.prefetch {
        None
    } else {
        controller
            .state
            .borrow_mut()
            .request_started
            .take()
            .map(|started| started.elapsed())
    };
    let page_surface = match ImageSurface::create_for_data(
        page.pixels,
        Format::ARgb32,
        page.width,
        page.height,
        page.stride,
    ) {
        Ok(surface) => surface,
        Err(error) => {
            controller
                .status
                .set_text(&format!("Não foi possível exibir a página: {error}"));
            return;
        }
    };
    let bytes = (page.stride as usize).saturating_mul(page.height as usize);
    controller
        .cache
        .borrow_mut()
        .insert(key.clone(), page_surface.clone(), bytes);
    controller.page_metadata.borrow_mut().insert(
        key,
        CachedPageMetadata {
            page_count: page.page_count,
            page_width_points: page.page_width_points,
            page_height_points: page.page_height_points,
        },
    );
    if page.prefetch {
        let is_visible_companion = controller
            .state
            .borrow()
            .companion_pages()
            .contains(&page.page_index);
        if is_visible_companion {
            controller.area.queue_draw();
        }
        return;
    }
    *controller.surface.borrow_mut() = Some(page_surface);

    let pending_scroll = {
        let mut state = controller.state.borrow_mut();
        state.page_count = page.page_count;
        state.page_index = page.page_index;
        state.page_width_points = page.page_width_points;
        state.page_height_points = page.page_height_points;
        // Present the effective zoom when the engine reduces a raster to its memory budget.
        state.scale = page.scale;
        state.rotation = page.rotation;
        if state.page_index >= 0 {
            state.pending_search_rect.take()
        } else {
            None
        }
    };
    update_canvas_size(controller);
    controller.area.queue_draw();
    controller
        .page_spin
        .set_range(1.0, f64::from(page.page_count.max(1)));
    controller.page_indicator.set_visible_child_name("page");
    controller.set_page_spin_value(f64::from(page.page_index + 1));
    controller.page_spin.set_sensitive(page.page_count > 0);
    controller.zoom_button.set_sensitive(page.page_count > 0);
    controller
        .previous_button
        .set_sensitive(page.page_index > 0 && page.page_count > 0);
    controller
        .next_button
        .set_sensitive(page.page_index + 1 < page.page_count && page.page_count > 0);
    controller
        .page_total
        .set_text(&format!("/ {}", page.page_count));
    controller.sync_layout_toggle_label();
    controller
        .zoom_button
        .set_label(&format!("{:.0}%", controller.state.borrow().scale * 100.0));
    controller.status.set_text(&format!(
        "Página {} de {} · {} × {} pt · renderizada em {:.0} ms · cache {} MiB · hits {} · evictions {}",
        page.page_index + 1,
        page.page_count,
        page.page_width_points.round(),
        page.page_height_points.round(),
        render_time.map_or(0.0, |time| time.as_secs_f64() * 1000.0),
        controller.cache.borrow().bytes_used() / (1024 * 1024),
        controller.cache.borrow().stats().hits,
        controller.cache.borrow().stats().evictions
    ));
    let path = controller.state.borrow().path.clone();
    let scale = controller.state.borrow().scale;
    let rotation = controller.state.borrow().rotation;
    let generation = controller.state.borrow().generation;
    if let Some(path) = path {
        let state = controller.state.borrow();
        // B24: debounced — the write happens in the poll loop, 500 ms
        // after the last navigation.
        controller.schedule_remember_document_view(
            path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
            state.layout_mode.as_str(),
        );
        let companion_pages = state
            .companion_pages()
            .into_iter()
            .filter(|page_index| *page_index != state.page_index)
            .collect::<Vec<_>>();
        drop(state);
        for companion_page in companion_pages {
            request_companion_render(controller, path.clone(), companion_page, scale, rotation);
        }
        controller.schedule_prefetch(
            path,
            page.page_index,
            page.page_count,
            scale,
            generation,
            rotation,
        );
    }

    if let Some(rect) = pending_scroll {
        let state = controller.state.borrow();
        controller.scroll_to_search_match(rect, state.page_height_points, state.scale);
    }
}

pub(crate) fn schedule_prefetch(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    page_count: i32,
    scale: f64,
    generation: u64,
    rotation: i32,
) {
    // Prefetch ±2 pages (M1): the two neighbours render first, then the
    // ones after them. Four pages fit the engine's pending-prefetch cap.
    let mut pages = Vec::with_capacity(4);
    if page_index > 0 {
        pages.push(page_index - 1);
    }
    if page_index + 1 < page_count {
        pages.push(page_index + 1);
    }
    if page_index > 1 {
        pages.push(page_index - 2);
    }
    if page_index + 2 < page_count {
        pages.push(page_index + 2);
    }
    controller
        .renderer
        .prefetch(path, &pages, scale, generation, rotation);
}

/// Returns keyboard focus to the canvas after a view change (mode switch,
/// split view). The keyboard shortcuts live on the DrawingArea, so after a
/// menu or toolbar action they would stay dead until the user clicked the
/// page. Focusing the huge canvas makes the ScrolledWindow scroll it to
/// "reveal" the focused widget, so the scroll position is saved and
/// restored around the focus grab (same trick as the click handler).
fn return_focus_to_canvas(controller: &ViewerController) {
    let adjustment = controller.scrolled.vadjustment();
    let value = adjustment.value();
    controller.area.grab_focus();
    adjustment.set_value(value);
}

/// Scrolls the view so the current page is at the top of the viewport in
/// continuous mode, or back to the top for the other modes.
fn position_scroll_for_layout(controller: &ViewerController, mode: LayoutMode, page_index: i32) {
    let adjustment = controller.scrolled.vadjustment();
    let value = if mode == LayoutMode::Continuous {
        let (scale, rotation, page_count, fallback_height, sizes) = {
            let state = controller.state.borrow();
            (
                state.scale,
                state.rotation,
                state.page_count,
                state.page_height_points,
                state.page_sizes.clone(),
            )
        };
        crate::layout::continuous_page_top_for_sizes(
            page_index,
            &sizes,
            fallback_height,
            page_count,
            scale,
            rotation,
        )
    } else {
        0.0
    };
    adjustment.set_value(value);
}

/// Single entry point for every layout-mode change (menu, toggle button,
/// cycle): sets the mode, turns split view off, syncs the toggle label,
/// resizes the canvas, positions the scroll and renders the pages that
/// become visible (B7, B49).
pub(crate) fn apply_layout_mode(controller: &ViewerController, mode: LayoutMode) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.state.borrow_mut();
        state.layout_mode = mode;
        state.split_mode = crate::viewer_state::SplitViewMode::Off;
        (
            state.path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
        )
    };
    controller.sync_layout_toggle_label();
    update_canvas_size(controller);
    let Some(path) = path else {
        controller.area.queue_draw();
        return;
    };
    position_scroll_for_layout(controller, mode, page_index);
    controller.request_render(path.clone(), page_index, scale, rotation);
    let companions = {
        let state = controller.state.borrow();
        state.companion_pages()
    };
    for companion in companions {
        if companion != page_index {
            request_companion_render(controller, path.clone(), companion, scale, rotation);
        }
    }
    controller.area.queue_draw();
    return_focus_to_canvas(controller);
}

/// Turns split view on or off. Activating the mode that is already active
/// closes the split (real toggle, B9); activating a split renders the
/// secondary page so the panel is never blank.
pub(crate) fn apply_split_view(
    controller: &ViewerController,
    mode: crate::viewer_state::SplitViewMode,
) {
    let (path, page_index, scale, rotation, activated) = {
        let mut state = controller.state.borrow_mut();
        let activated =
            !(state.split_mode == mode && mode != crate::viewer_state::SplitViewMode::Off);
        if activated {
            state.split_mode = mode;
            if state.split_sync {
                state.sync_split_view_to_primary();
            } else if state.split_secondary_page_index == state.page_index {
                // Never show the same page in both panels on activation.
                let page_count = state.page_count.max(1);
                state.split_secondary_page_index = (state.page_index + 1).clamp(0, page_count - 1);
            }
        } else {
            state.split_mode = crate::viewer_state::SplitViewMode::Off;
        }
        (
            state.path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
            activated,
        )
    };
    update_canvas_size(controller);
    let Some(path) = path else {
        controller.area.queue_draw();
        return;
    };
    controller.request_render(path.clone(), page_index, scale, rotation);
    if activated && mode != crate::viewer_state::SplitViewMode::Off {
        let secondary = controller.state.borrow().split_secondary_page_index;
        if secondary != page_index {
            request_companion_render(controller, path, secondary, scale, rotation);
        }
    }
    controller.area.queue_draw();
    return_focus_to_canvas(controller);
}

pub(crate) fn close_split_view(controller: &ViewerController) {
    {
        let mut state = controller.state.borrow_mut();
        state.split_mode = crate::viewer_state::SplitViewMode::Off;
    }
    update_canvas_size(controller);
    let (path, page_index, scale, rotation) = {
        let state = controller.state.borrow();
        (
            state.path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
        )
    };
    if let Some(path) = path {
        controller.request_render(path, page_index, scale, rotation);
    }
    controller.area.queue_draw();
}

pub(crate) fn set_split_sync(controller: &ViewerController, sync: bool) {
    let (path, scale, rotation, secondary) = {
        let mut state = controller.state.borrow_mut();
        state.split_sync = sync;
        if sync {
            state.sync_split_view_to_primary();
        }
        (
            state.path.clone(),
            state.scale,
            state.rotation,
            state.split_secondary_page_index,
        )
    };
    if sync && controller.state.borrow().split_mode != crate::viewer_state::SplitViewMode::Off {
        if let Some(path) = path {
            request_companion_render(controller, path, secondary, scale, rotation);
        }
    }
    controller.area.queue_draw();
}

pub(crate) fn poll(controller: &ViewerController) {
    // B3: a dead render worker used to fail silently — renders queued
    // forever behind "Renderizando página…". Detect the death, warn
    // the user, restart the worker and re-request the current page.
    // Restarts are throttled (10 s) so a page that kills the worker on
    // every render does not spin a restart loop.
    if !controller.renderer.worker_alive() && controller.state.borrow().path.is_some() {
        let recently_restarted = controller
            .worker_restarted_at
            .borrow()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(10));
        if !recently_restarted {
            match controller.renderer.restart_worker() {
                Ok(()) => {
                    *controller.worker_restarted_at.borrow_mut() = Some(Instant::now());
                    controller.status.set_text(
                        "O renderizador foi interrompido e reiniciado. Renderizando a página novamente…",
                    );
                    let (path, page_index, scale, rotation) = {
                        let state = controller.state.borrow();
                        (
                            state.path.clone(),
                            state.page_index,
                            state.scale,
                            state.rotation,
                        )
                    };
                    if let Some(path) = path {
                        controller.request_render(path, page_index, scale, rotation);
                    }
                }
                Err(error) => {
                    controller.status.set_text(&format!(
                        "O renderizador foi interrompido e não pôde ser reiniciado: {error}"
                    ));
                }
            }
        }
    }

    // Render timeout: a worker stuck on a pathological page left
    // "Renderizando página…" on screen forever. After 30 s, say so
    // visibly (once) instead of spinning.
    let render_timed_out = {
        let mut state = controller.state.borrow_mut();
        match state.request_started {
            Some(started) if started.elapsed() > Duration::from_secs(30) => {
                state.request_started = None;
                true
            }
            _ => false,
        }
    };
    if render_timed_out {
        controller.status.set_text(
            "A renderização da página está demorando mais que o esperado (30 s). Se ela não aparecer, feche e reabra o aplicativo.",
        );
    }

    // Drain render responses. `Disconnected` means the worker died
    // between the check above and now — the next poll recovers it.
    loop {
        match controller.renderer.try_recv() {
            Ok(RenderResult::Page(page)) => controller.present_page(page),
            Ok(RenderResult::Error(error)) => controller.show_error(error),
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
        }
    }
    loop {
        match controller.printer.try_recv() {
            Ok(result) => {
                controller.finish_print_job();
                match result {
                    Ok(outcome) => controller.status.set_text(&outcome.message),
                    Err(error) => controller
                        .status
                        .set_text(&format!("Falha na impressão: {error}")),
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                controller.finish_print_job();
                controller
                    .status
                    .set_text("O serviço de impressão foi interrompido. Reinicie o aplicativo para tentar novamente.");
                break;
            }
        }
    }
    let search_progress = controller
        .search_progress_receiver
        .borrow()
        .try_iter()
        .collect::<Vec<_>>();
    for progress in search_progress {
        let current_generation = controller.search_generation.load(Ordering::Relaxed);
        let current_path = controller.state.borrow().path.clone();
        if progress.generation == current_generation
            && current_path.as_ref() == Some(&progress.path)
        {
            controller.status.set_text(&format!(
                "Buscando página {} de {}…",
                progress.current_page, progress.total_pages
            ));
        }
    }
    let search_responses = controller
        .search_receiver
        .borrow()
        .try_iter()
        .collect::<Vec<_>>();
    for response in search_responses {
        // B15: any response ends the in-flight search of its own
        // generation; a stale response must not clear a newer search.
        if response.generation == controller.search_in_flight.get() {
            controller.search_in_flight.set(0);
        }
        let current_generation = controller.search_generation.load(Ordering::Relaxed);
        let current_path = controller.state.borrow().path.clone();
        let current_query = controller.state.borrow().search_query.clone();
        if !is_search_response_current(
            current_generation,
            response.generation,
            current_path.as_ref(),
            &response.path,
            &current_query,
            &response.query,
        ) {
            continue;
        }
        complete_document_search(controller, response);
    }
    // Background page sizes: ignore results of a document that was already
    // closed or replaced, and results whose page count does not match the
    // open document. A match re-lays out continuous mode with per-page
    // heights (M1).
    let page_sizes = controller
        .page_sizes_receiver
        .borrow()
        .try_iter()
        .collect::<Vec<_>>();
    for response in page_sizes {
        // B15: the response of the load in flight clears the flag.
        if controller.page_sizes_in_flight.borrow().as_ref() == Some(&response.path) {
            *controller.page_sizes_in_flight.borrow_mut() = None;
        }
        let (current_path, page_count) = {
            let state = controller.state.borrow();
            (state.path.clone(), state.page_count)
        };
        if current_path.as_ref() != Some(&response.path) {
            continue;
        }
        if page_count != 0 && page_count as usize != response.sizes.len() {
            continue;
        }
        controller.state.borrow_mut().page_sizes = response.sizes;
        update_canvas_size(controller);
        controller.area.queue_draw();
    }

    // B24: flush the debounced document view 500 ms after the last
    // navigation (closing flushes immediately, in
    // `clear_document_after_close`).
    let flush_view = controller
        .pending_view
        .borrow()
        .as_ref()
        .is_some_and(|(queued_at, _, _, _, _, _)| queued_at.elapsed() > Duration::from_millis(500));
    if flush_view {
        controller.flush_pending_document_view();
    }
}

pub(crate) fn search_current_page(controller: &ViewerController) {
    let generation = controller.search_generation.fetch_add(1, Ordering::Relaxed) + 1;
    let state = controller.state.borrow();
    let Some(path) = state.path.clone() else {
        controller
            .status
            .set_text("Abra um PDF antes de iniciar a busca.");
        return;
    };
    let query = controller.search_entry.text().trim().to_string();
    if query.is_empty() {
        drop(state);
        let mut state = controller.state.borrow_mut();
        state.search_query.clear();
        state.search_results.clear();
        state.search_global_index = 0;
        state.search_highlights.clear();
        state.pending_search_rect = None;
        drop(state);
        controller.search_generation.fetch_add(1, Ordering::Relaxed);
        controller.search_previous_button.set_sensitive(false);
        controller.search_next_button.set_sensitive(false);
        controller.area.queue_draw();
        controller
            .status
            .set_text("Digite uma palavra ou frase para buscar no PDF.");
        controller.notify_state_changed();
        return;
    }
    let page_index = state.page_index;
    drop(state);
    let mut options = poppler::FindFlags::empty();
    if controller.search_case_sensitive.is_active() {
        options |= poppler::FindFlags::CASE_SENSITIVE;
    }
    if controller.search_whole_words.is_active() {
        options |= poppler::FindFlags::WHOLE_WORDS_ONLY;
    }

    {
        let mut state = controller.state.borrow_mut();
        state.search_query = query.clone();
        state.search_highlight_all = controller.search_highlight_all.is_active();
        state.search_results.clear();
        state.search_global_index = 0;
        state.search_highlights.clear();
        state.search_index = 0;
        state.pending_search_rect = None;
    }
    controller.search_previous_button.set_sensitive(false);
    controller.search_next_button.set_sensitive(false);
    controller.status.set_text("Buscando no documento…");
    controller.area.queue_draw();

    let sender = controller.search_sender.clone();
    let progress_sender = controller.search_progress_sender.clone();
    let progress_path = path.clone();
    let cancellation_generation = controller.search_generation.clone();
    // B15: the poll loop must run while the search thread works, and
    // the flag is generation-scoped so a stale response cannot clear a
    // newer search.
    controller.search_in_flight.set(generation);
    controller.ensure_poll_running();
    if let Err(error) = thread::Builder::new()
        .name("gpdfview-search".into())
        .spawn(move || {
            let result = crate::engine::find_text_rectangles_in_document_cancellable(
                &path,
                &query,
                options,
                || cancellation_generation.load(Ordering::Relaxed) != generation,
                |current_page, total_pages| {
                    let _ = progress_sender.try_send(crate::app::SearchProgress {
                        generation,
                        path: progress_path.clone(),
                        current_page,
                        total_pages,
                    });
                },
            );
            let _ = sender.send(crate::app::SearchResponse {
                generation,
                path,
                query,
                pivot_page: page_index,
                result,
            });
        })
    {
        controller.search_in_flight.set(0);
        controller
            .status
            .set_text(&format!("Não foi possível iniciar a busca: {error}"));
    }
}

fn complete_document_search(controller: &ViewerController, response: crate::app::SearchResponse) {
    match response.result {
        Ok(search_result) => {
            let was_truncated = search_result.truncated;
            let mut ordered_matches = search_result.matches;
            if let Some(pivot) = ordered_matches
                .iter()
                .position(|entry| entry.page_index >= response.pivot_page)
            {
                ordered_matches.rotate_left(pivot);
            }
            {
                let mut state = controller.state.borrow_mut();
                state.search_query = response.query.clone();
                state.search_results = ordered_matches
                    .into_iter()
                    .map(|entry| crate::viewer_state::SearchOccurrence {
                        page_index: entry.page_index,
                        rect: entry.rect,
                    })
                    .collect();
                state.search_global_index = 0;
                state.search_highlights.clear();
                state.search_index = 0;
                state.pending_search_rect = None;
            }
            let total = controller.state.borrow().search_results.len();
            controller.search_previous_button.set_sensitive(total > 0);
            controller.search_next_button.set_sensitive(total > 0);
            if total == 0 {
                controller.status.set_text(&format!(
                    "Nenhuma ocorrência encontrada para \"{}\" neste documento.",
                    response.query,
                ));
                controller.area.queue_draw();
                controller.notify_state_changed();
                return;
            }
            controller.focus_global_search_result(0);
            if was_truncated {
                controller.status.set_text(&format!(
                    "Exibindo os primeiros {total} resultados. Refine a busca para reduzir ocorrências."
                ));
            }
        }
        Err(error) => {
            let mut state = controller.state.borrow_mut();
            state.search_results.clear();
            state.search_highlights.clear();
            state.search_query.clear();
            state.pending_search_rect = None;
            drop(state);
            controller.search_previous_button.set_sensitive(false);
            controller.search_next_button.set_sensitive(false);
            controller.area.queue_draw();
            controller
                .status
                .set_text(&format!("A busca falhou: {error}"));
            controller.notify_state_changed();
        }
    }
}

fn is_search_response_current(
    current_generation: u64,
    response_generation: u64,
    current_path: Option<&PathBuf>,
    response_path: &PathBuf,
    current_query: &str,
    response_query: &str,
) -> bool {
    response_generation == current_generation
        && current_path == Some(response_path)
        && current_query == response_query
}

#[cfg(test)]
mod tests {
    use super::is_search_response_current;
    use std::path::PathBuf;

    #[test]
    fn accepts_only_search_responses_matching_generation_path_and_query() {
        let current = PathBuf::from("/tmp/current.pdf");
        let other = PathBuf::from("/tmp/other.pdf");

        assert!(is_search_response_current(
            4,
            4,
            Some(&current),
            &current,
            "Aparecida",
            "Aparecida"
        ));
        assert!(!is_search_response_current(
            5,
            4,
            Some(&current),
            &current,
            "Aparecida",
            "Aparecida"
        ));
        assert!(!is_search_response_current(
            4,
            4,
            Some(&current),
            &other,
            "Aparecida",
            "Aparecida"
        ));
        assert!(!is_search_response_current(
            4,
            4,
            Some(&current),
            &current,
            "Maria",
            "Aparecida"
        ));
    }
}
