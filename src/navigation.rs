use gtk4::gdk::ModifierType;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::keyboard::KeyAction;
use crate::layout::{
    compute_fit_page_scale, compute_fit_width_scale, continuous_page_top_for_sizes,
    CONTINUOUS_BOTTOM_MARGIN, CONTINUOUS_SIDE_MARGIN, CONTINUOUS_TOP_MARGIN,
};
use crate::viewer_state::{apply_render_request, sanitize_scale};

fn zoom_step_from_settings() -> f64 {
    crate::session::normalize_zoom_step(crate::session::load_app_settings().zoom_step)
}

pub(crate) fn scroll_zoom_step(delta_y: f64, state: ModifierType) -> f64 {
    if !state.contains(ModifierType::CONTROL_MASK) {
        return 0.0;
    }
    let zoom_step = zoom_step_from_settings();
    if delta_y < 0.0 {
        zoom_step
    } else if delta_y > 0.0 {
        -zoom_step
    } else {
        0.0
    }
}

pub(crate) fn handle_key_action(controller: &ViewerController, action: KeyAction) {
    let zoom_step = zoom_step_from_settings();
    match action {
        KeyAction::NextPage => {
            let page = controller.state.borrow().page_index + 1;
            navigate_to(controller, page);
        }
        KeyAction::PreviousPage => {
            let page = controller.state.borrow().page_index - 1;
            navigate_to(controller, page);
        }
        KeyAction::FirstPage => navigate_to(controller, 0),
        KeyAction::LastPage => {
            let page_count = controller.state.borrow().page_count;
            if page_count > 0 {
                navigate_to(controller, page_count - 1);
            }
        }
        KeyAction::ZoomIn => change_zoom(controller, zoom_step),
        KeyAction::ZoomOut => change_zoom(controller, -zoom_step),
        KeyAction::FitWidth => fit_width(controller),
        KeyAction::FitPage => fit_page(controller),
        KeyAction::RotateLeft => rotate_page(controller, -90),
        KeyAction::RotateRight => rotate_page(controller, 90),
        KeyAction::OpenFile => {
            controller
                .status
                .set_text("Abra um PDF pelo botão da barra de ferramentas ou pelo menu.");
        }
        KeyAction::FocusSearch => {
            controller.show_search();
        }
        KeyAction::ToggleFullscreen => toggle_fullscreen(controller),
        KeyAction::TogglePresentation => toggle_presentation_mode(controller),
    }
}

pub(crate) fn toggle_fullscreen(controller: &ViewerController) {
    if controller.presentation_active.get() {
        // F11 inside presentation exits the presentation and restores
        // the fullscreen state it started from.
        toggle_presentation_mode(controller);
        return;
    }
    // B26: entering fullscreen used to hide only the header — the menu
    // bar, the toolbar and the status bar stayed on screen. Hide all
    // chrome; leaving restores it (the search bar follows its own
    // visibility). The state lives in `fullscreen_active`, not in
    // `window.is_fullscreen()`: without a window manager the WM
    // never confirms the state, so the toggle could not leave
    // fullscreen at all.
    if controller.fullscreen_active.get() {
        controller.fullscreen_active.set(false);
        controller.window.unfullscreen();
        controller.header.set_visible(true);
        controller.menu_bar.set_visible(true);
        controller.toolbar_host.set_visible(true);
        controller
            .search_host
            .set_visible(controller.search_bar.is_visible());
        controller.status.set_visible(true);
    } else {
        controller.fullscreen_active.set(true);
        controller.header.set_visible(false);
        controller.menu_bar.set_visible(false);
        controller.toolbar_host.set_visible(false);
        controller.search_host.set_visible(false);
        controller.status.set_visible(false);
        controller.window.fullscreen();
    }
}

/// Fullscreen without a document open (B4): the window-level chrome
/// is shared, so it can be toggled even with no tab. The flag is the
/// same shared `fullscreen_active` the controllers carry (B26).
pub(crate) fn toggle_fullscreen_no_document(
    window: &libadwaita::ApplicationWindow,
    header: &gtk4::HeaderBar,
    menu_bar: &gtk4::Box,
    toolbar_host: &gtk4::Box,
    fullscreen_active: &std::cell::Cell<bool>,
) {
    if fullscreen_active.get() {
        fullscreen_active.set(false);
        window.unfullscreen();
        header.set_visible(true);
        menu_bar.set_visible(true);
        toolbar_host.set_visible(true);
    } else {
        fullscreen_active.set(true);
        header.set_visible(false);
        menu_bar.set_visible(false);
        toolbar_host.set_visible(false);
        window.fullscreen();
    }
}

pub(crate) fn toggle_presentation_mode(controller: &ViewerController) {
    // M3: presentation is an explicit mode, not "fullscreen + hidden
    // menus inferred from widget visibility". Entering remembers
    // whether the window was already fullscreen; leaving restores
    // exactly that state, so Esc after F11+F5 returns to fullscreen
    // instead of dropping out of both.
    if controller.presentation_active.get() {
        controller.presentation_active.set(false);
        let was_fullscreen = controller.presentation_was_fullscreen.get();
        controller.header.set_visible(true);
        controller.menu_bar.set_visible(true);
        controller.toolbar_host.set_visible(true);
        controller
            .search_host
            .set_visible(controller.search_bar.is_visible());
        controller.status.set_visible(true);
        // M3: restore the sidebars to their pre-presentation state
        // and the tab bar to its tab-count state.
        if let Some(sidebar) = controller.sidebar.borrow().as_ref() {
            sidebar.set_visible(controller.presentation_sidebar_was_visible.get());
        }
        if let Some(auxiliary) = controller.auxiliary_sidebar.borrow().as_ref() {
            auxiliary.set_visible(controller.presentation_aux_was_visible.get());
        }
        if let Some(manager) = controller.tab_manager.upgrade() {
            manager.borrow().refresh_tab_visibility();
        }
        if !was_fullscreen {
            controller.fullscreen_active.set(false);
            controller.window.unfullscreen();
        }
        // When coming back to fullscreen, nothing more is needed:
        // the window manager keeps the fullscreen state unless
        // unfullscreen() is called, and it was not called here.
        // (Under Xvfb without a window manager fullscreen() changes
        // no geometry at all, so the geometry could not be verified
        // here — it needs a real machine. The flag logic above was
        // verified with logging: F11 sets the flag, F5 remembers it,
        // Esc restores exactly that state.)
        controller.area.queue_draw();
        return;
    }
    controller.presentation_active.set(true);
    controller
        .presentation_was_fullscreen
        .set(controller.fullscreen_active.get());
    // Presentation is fullscreen too: record it, so F11/Esc inside
    // it see the real state (B26).
    controller.fullscreen_active.set(true);
    controller.header.set_visible(false);
    controller.menu_bar.set_visible(false);
    controller.toolbar_host.set_visible(false);
    controller.search_host.set_visible(false);
    controller.status.set_visible(false);
    // M3: a presentation hides the interface — sidebars and tab bar
    // included. Remember whether each sidebar was visible so the
    // exit restores it instead of forcing it on or off.
    if let Some(sidebar) = controller.sidebar.borrow().as_ref() {
        controller
            .presentation_sidebar_was_visible
            .set(sidebar.is_visible());
        sidebar.set_visible(false);
    }
    if let Some(auxiliary) = controller.auxiliary_sidebar.borrow().as_ref() {
        controller
            .presentation_aux_was_visible
            .set(auxiliary.is_visible());
        auxiliary.set_visible(false);
    }
    if let Some(manager) = controller.tab_manager.upgrade() {
        manager.borrow().set_tabs_visible(false);
    }
    controller.window.fullscreen();
    controller.area.queue_draw();
}

pub(crate) fn navigate_to(controller: &ViewerController, page_index: i32) {
    navigate_to_with_history(controller, page_index, true);
}

/// Scroll target (pixels) for a page in continuous mode, using the per-page
/// sizes table when it is available so heterogeneous pages land exactly
/// (M1). Falls back to the uniform height while the table loads.
fn continuous_scroll_target(
    controller: &ViewerController,
    page_index: i32,
    scale: f64,
) -> Option<f64> {
    let (rotation, page_count, fallback_height, sizes) = {
        let state = controller.state.borrow();
        if state.page_height_points <= 0.0 && state.page_sizes.is_empty() {
            return None;
        }
        (
            state.rotation,
            state.page_count,
            state.page_height_points,
            state.page_sizes.clone(),
        )
    };
    Some(continuous_page_top_for_sizes(
        page_index,
        &sizes,
        fallback_height,
        page_count,
        scale,
        rotation,
    ))
}

fn navigate_to_with_history(controller: &ViewerController, page_index: i32, record_history: bool) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.state.borrow_mut();
        if state.page_count == 0 {
            return;
        }
        let path = state.path.clone();
        let current_scale = state.scale;
        let current_rotation = state.rotation;
        let target = page_index.clamp(0, state.page_count - 1);
        if target != state.page_index && record_history {
            let current_page = state.page_index;
            if state.page_history.len() == 128 {
                state.page_history.remove(0);
            }
            state.page_history.push(current_page);
            state.forward_history.clear();
        }
        let render_context =
            apply_render_request(&mut state, path, target, current_scale, current_rotation);
        if state.split_sync && state.split_mode != crate::viewer_state::SplitViewMode::Off {
            state.sync_split_view_to_primary();
        }
        match render_context {
            Some((path, page_index, scale, rotation)) => (path, page_index, scale, rotation),
            None => return,
        }
    };
    let layout_mode = controller.state.borrow().layout_mode;
    controller.request_render(path, page_index, scale, rotation);
    if layout_mode == crate::viewer_state::LayoutMode::Continuous {
        if let Some(target) = continuous_scroll_target(controller, page_index, scale) {
            let adjustment = controller.scrolled.vadjustment();
            let lower = adjustment.lower();
            let upper = adjustment.upper();
            let page_size = adjustment.page_size();
            let max_value = (upper - page_size).max(lower);
            adjustment.set_value(target.clamp(lower, max_value));
        }
    }
}

pub(crate) fn go_page_back(controller: &ViewerController) {
    let target = {
        let mut state = controller.state.borrow_mut();
        let Some(target) = state.page_history.pop() else {
            return;
        };
        let current_page = state.page_index;
        if state.forward_history.len() == 128 {
            state.forward_history.remove(0);
        }
        state.forward_history.push(current_page);
        target
    };
    navigate_to_with_history(controller, target, false);
}

pub(crate) fn go_page_forward(controller: &ViewerController) {
    let target = {
        let mut state = controller.state.borrow_mut();
        let Some(target) = state.forward_history.pop() else {
            return;
        };
        let current_page = state.page_index;
        if state.page_history.len() == 128 {
            state.page_history.remove(0);
        }
        state.page_history.push(current_page);
        target
    };
    navigate_to_with_history(controller, target, false);
}

pub(crate) fn change_zoom(controller: &ViewerController, delta: f64) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.state.borrow_mut();
        if state.page_count == 0 {
            return;
        }
        let path = state.path.clone();
        let current_page = state.page_index;
        let current_rotation = state.rotation;
        let next_scale = sanitize_scale(state.scale + delta);
        let render_context =
            apply_render_request(&mut state, path, current_page, next_scale, current_rotation);
        match render_context {
            Some((path, page_index, scale, rotation)) => (path, page_index, scale, rotation),
            None => return,
        }
    };
    controller.request_render(path, page_index, scale, rotation);
}

pub(crate) fn set_zoom(controller: &ViewerController, scale: f64) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.state.borrow_mut();
        if state.page_count == 0 {
            return;
        }
        let path = state.path.clone();
        let current_page = state.page_index;
        let current_rotation = state.rotation;
        let target_scale = sanitize_scale(scale);
        let render_context = apply_render_request(
            &mut state,
            path,
            current_page,
            target_scale,
            current_rotation,
        );
        match render_context {
            Some((path, page_index, scale, rotation)) => (path, page_index, scale, rotation),
            None => return,
        }
    };
    controller.request_render(path, page_index, scale, rotation);
}

pub(crate) fn rotate_page(controller: &ViewerController, delta: i32) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.state.borrow_mut();
        let path = match state.path.clone() {
            Some(path) => path,
            None => return,
        };
        let current_page = state.page_index;
        let current_scale = state.scale;
        let current_rotation = state.rotation;
        let render_context = apply_render_request(
            &mut state,
            Some(path),
            current_page,
            current_scale,
            current_rotation + delta,
        );
        match render_context {
            Some((path, page_index, scale, rotation)) => (path, page_index, scale, rotation),
            None => return,
        }
    };
    controller.request_render(path, page_index, scale, rotation);
}

pub(crate) fn fit_width(controller: &ViewerController) {
    let base_width = controller.scrolled.width().max(1);
    let (path, page_index, scale, rotation, layout_mode) = {
        let mut state = controller.state.borrow_mut();
        if state.page_width_points <= 0.0 {
            return;
        }
        let path = state.path.clone();
        let current_page = state.page_index;
        let current_rotation = state.rotation;
        let viewport_width = if state.layout_mode == crate::viewer_state::LayoutMode::Continuous {
            base_width
                .saturating_sub((CONTINUOUS_SIDE_MARGIN as i32) * 2)
                .saturating_sub(8)
                .max(1)
        } else {
            base_width.saturating_sub(32).max(1)
        };
        let next_scale = compute_fit_width_scale(state.page_width_points, viewport_width);
        let layout_mode = state.layout_mode;
        let render_context =
            apply_render_request(&mut state, path, current_page, next_scale, current_rotation);
        match render_context {
            Some((path, page_index, scale, rotation)) => {
                (path, page_index, scale, rotation, layout_mode)
            }
            None => return,
        }
    };
    controller.request_render(path, page_index, scale, rotation);
    if layout_mode == crate::viewer_state::LayoutMode::Continuous {
        if let Some(target) = continuous_scroll_target(controller, page_index, scale) {
            let adjustment = controller.scrolled.vadjustment();
            let lower = adjustment.lower();
            let upper = adjustment.upper();
            let page_size = adjustment.page_size();
            let max_value = (upper - page_size).max(lower);
            adjustment.set_value(target.clamp(lower, max_value));
        }
    }
}

pub(crate) fn fit_page(controller: &ViewerController) {
    let base_width = controller.scrolled.width().max(1);
    let base_height = controller.scrolled.height().max(1);
    let (path, page_index, scale, rotation, layout_mode) = {
        let mut state = controller.state.borrow_mut();
        if state.page_width_points <= 0.0 || state.page_height_points <= 0.0 {
            return;
        }
        let path = state.path.clone();
        let current_page = state.page_index;
        let current_rotation = state.rotation;
        let (viewport_width, viewport_height) =
            if state.layout_mode == crate::viewer_state::LayoutMode::Continuous {
                (
                    base_width
                        .saturating_sub((CONTINUOUS_SIDE_MARGIN as i32) * 2)
                        .saturating_sub(8)
                        .max(1),
                    base_height
                        .saturating_sub((CONTINUOUS_TOP_MARGIN + CONTINUOUS_BOTTOM_MARGIN) as i32)
                        .saturating_sub(8)
                        .max(1),
                )
            } else {
                (
                    base_width.saturating_sub(32).max(1),
                    base_height.saturating_sub(56).max(1),
                )
            };
        let next_scale = compute_fit_page_scale(
            state.page_width_points,
            state.page_height_points,
            viewport_width,
            viewport_height,
        );
        let layout_mode = state.layout_mode;
        let render_context =
            apply_render_request(&mut state, path, current_page, next_scale, current_rotation);
        match render_context {
            Some((path, page_index, scale, rotation)) => {
                (path, page_index, scale, rotation, layout_mode)
            }
            None => return,
        }
    };
    controller.request_render(path, page_index, scale, rotation);
    if layout_mode == crate::viewer_state::LayoutMode::Continuous {
        if let Some(target) = continuous_scroll_target(controller, page_index, scale) {
            let adjustment = controller.scrolled.vadjustment();
            let lower = adjustment.lower();
            let upper = adjustment.upper();
            let page_size = adjustment.page_size();
            let max_value = (upper - page_size).max(lower);
            adjustment.set_value(target.clamp(lower, max_value));
        }
    }
}
