use gtk4::gdk::ModifierType;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::keyboard::KeyAction;
use crate::layout::{
    continuous_page_top_for_sizes, CONTINUOUS_BOTTOM_MARGIN, CONTINUOUS_SIDE_MARGIN,
    CONTINUOUS_TOP_MARGIN,
};
use crate::viewer_state::{
    apply_render_request, sanitize_scale, LayoutMode, SplitViewMode, ZoomMode,
};

fn zoom_step_from_settings() -> f64 {
    // Configurações em memória: nenhuma leitura de disco por tecla.
    crate::session::current_zoom_step()
}

#[cfg(test)]
pub(crate) fn scroll_zoom_step(delta_y: f64, state: ModifierType) -> f64 {
    scroll_zoom_direction(delta_y, state) * zoom_step_from_settings()
}

/// Wheel zoom direction (+1 in, -1 out, 0 not a zoom gesture) without
/// reading settings: the controller caches the step for the gesture
/// and coalesces the render, so a wheel burst neither re-reads the
/// settings file nor renders per event.
pub(crate) fn scroll_zoom_direction(delta_y: f64, state: ModifierType) -> f64 {
    if !state.contains(ModifierType::CONTROL_MASK) {
        return 0.0;
    }
    if delta_y < 0.0 {
        1.0
    } else if delta_y > 0.0 {
        -1.0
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
            controller.show_status("Abra um PDF pelo botão da barra de ferramentas ou pelo menu.");
        }
        KeyAction::Print => controller.submit_print(),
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
        controller.status_row.set_visible(true);
    } else {
        controller.fullscreen_active.set(true);
        controller.header.set_visible(false);
        controller.menu_bar.set_visible(false);
        controller.toolbar_host.set_visible(false);
        controller.search_host.set_visible(false);
        controller.status_row.set_visible(false);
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
        controller.status_row.set_visible(true);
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
    controller.status_row.set_visible(false);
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
            controller.set_scroll_value_programmatic(target.clamp(lower, max_value));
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
        // Zoom manual sai do modo fit: redimensionar não reajusta mais.
        state.zoom_mode = ZoomMode::Manual;
        state.fit_target_scale = None;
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
        state.zoom_mode = ZoomMode::Manual;
        state.fit_target_scale = None;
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
        let current_rotation = state.rotation;
        // Girar em modo fit reajusta na hora: as dimensões da página
        // girada são as atuais trocadas (90°/270°).
        let current_scale = if state.zoom_mode.is_fit()
            && state.page_width_points > 0.0
            && state.page_height_points > 0.0
        {
            let (width, height) = if delta.rem_euclid(180) == 90 {
                (state.page_height_points, state.page_width_points)
            } else {
                (state.page_width_points, state.page_height_points)
            };
            fit_scale(
                state.zoom_mode,
                width,
                height,
                controller.scrolled.width(),
                controller.scrolled.height(),
                state.layout_mode,
                state.split_mode,
            )
            .unwrap_or(state.scale)
        } else {
            state.scale
        };
        if state.zoom_mode.is_fit() {
            state.fit_target_scale = Some(current_scale);
        }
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

/// Escala que faz a página caber na área visível, no modo pedido.
/// Função pura: as margens são as mesmas do desenho (a página não
/// encosta na borda) e duas páginas lado a lado dividem a largura —
/// antes, ajustar em "duas páginas" cortava a segunda página.
pub(crate) fn fit_scale(
    mode: ZoomMode,
    page_width_points: f64,
    page_height_points: f64,
    viewport_width: i32,
    viewport_height: i32,
    layout_mode: LayoutMode,
    split_mode: SplitViewMode,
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
    let side_by_side = split_mode == SplitViewMode::Horizontal
        || (split_mode == SplitViewMode::Off && layout_mode == LayoutMode::TwoPage);
    let stacked = split_mode == SplitViewMode::Vertical;
    let (available_width, available_height) =
        if layout_mode == LayoutMode::Continuous && split_mode == SplitViewMode::Off {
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
    // de 24 px do desenho); empilhadas, o mesmo vale para a altura.
    let width_scale = if side_by_side {
        (available_width - 24.0).max(1.0) / (2.0 * page_width_points)
    } else {
        available_width / page_width_points
    };
    let scale = match mode {
        ZoomMode::FitWidth => width_scale,
        ZoomMode::FitPage => {
            let height_scale = if stacked {
                (available_height - 24.0).max(1.0) / (2.0 * page_height_points)
            } else {
                available_height / page_height_points
            };
            width_scale.min(height_scale)
        }
        ZoomMode::Manual => return None,
    };
    Some(sanitize_scale(scale))
}

fn set_zoom_mode(controller: &ViewerController, mode: ZoomMode) {
    {
        let mut state = controller.state.borrow_mut();
        state.zoom_mode = mode;
        state.fit_target_scale = None;
    }
    // Se a página ainda não foi apresentada (dimensões desconhecidas),
    // o modo fica registrado e a apresentação reajusta.
    if !refit_if_needed(controller) {
        // Já estava na escala certa (ou ainda carregando): em modo
        // contínuo, o botão de ajustar leva ao topo da página atual.
        let (layout_mode, page_index, scale) = {
            let state = controller.state.borrow();
            (state.layout_mode, state.page_index, state.scale)
        };
        if layout_mode == LayoutMode::Continuous {
            scroll_continuous_to_page(controller, page_index, scale);
        }
    }
}

pub(crate) fn fit_width(controller: &ViewerController) {
    set_zoom_mode(controller, ZoomMode::FitWidth);
}

pub(crate) fn fit_page(controller: &ViewerController) {
    set_zoom_mode(controller, ZoomMode::FitPage);
}

fn scroll_continuous_to_page(controller: &ViewerController, page_index: i32, scale: f64) {
    if let Some(target) = continuous_scroll_target(controller, page_index, scale) {
        let adjustment = controller.scrolled.vadjustment();
        let lower = adjustment.lower();
        let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
        controller.set_scroll_value_programmatic(target.clamp(lower, max_value));
    }
}

/// Reajusta a escala se o modo fit pede outra para o tamanho atual
/// da área visível (abertura, redimensionar, painel, aba, layout).
/// Devolve `true` se pediu uma nova renderização. Não faz nada em
/// modo manual, sem dimensões da página ou com a área ainda não
/// alocada; e não repete o pedido se o motor já reduziu a escala
/// por orçamento de memória (o alvo é o mesmo).
pub(crate) fn refit_if_needed(controller: &ViewerController) -> bool {
    let (path, page_index, scale, rotation, layout_mode, target) = {
        let state = controller.state.borrow();
        let Some(path) = state.path.clone() else {
            return false;
        };
        let Some(target) = fit_scale(
            state.zoom_mode,
            state.page_width_points,
            state.page_height_points,
            controller.scrolled.width(),
            controller.scrolled.height(),
            state.layout_mode,
            state.split_mode,
        ) else {
            return false;
        };
        // Perto o bastante da escala atual: nada a fazer.
        if (target - state.scale).abs() <= state.scale.max(0.1) * 0.004 {
            return false;
        }
        // Este alvo já foi pedido e o motor entregou menos (teto de
        // memória): pedir de novo entraria em laço.
        if state
            .fit_target_scale
            .is_some_and(|asked| (asked - target).abs() <= target * 0.004)
        {
            return false;
        }
        (
            path,
            state.page_index,
            state.scale,
            state.rotation,
            state.layout_mode,
            target,
        )
    };
    controller.state.borrow_mut().fit_target_scale = Some(target);
    // No contínuo, manter aproximadamente o mesmo ponto de leitura:
    // as posições das páginas escalam junto com o zoom.
    let scroll_before = controller.scrolled.vadjustment().value();
    controller.request_render(path, page_index, target, rotation);
    if layout_mode == LayoutMode::Continuous && scale > 0.0 {
        let adjustment = controller.scrolled.vadjustment();
        let lower = adjustment.lower();
        let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
        controller.set_scroll_value_programmatic(
            (scroll_before * target / scale).clamp(lower, max_value),
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::fit_scale;
    use crate::viewer_state::{LayoutMode, SplitViewMode, ZoomMode};

    #[test]
    fn fit_page_uses_the_tighter_dimension() {
        // A4 (595x842) numa área de 800x600: a altura manda.
        let scale = fit_scale(
            ZoomMode::FitPage,
            595.0,
            842.0,
            800,
            600,
            LayoutMode::SinglePage,
            SplitViewMode::Off,
        )
        .expect("fit scale");
        assert!((scale - 544.0 / 842.0).abs() < 0.001);
        // A página inteira cabe: largura e altura renderizadas não
        // passam da área visível.
        assert!(595.0 * scale <= 800.0);
        assert!(842.0 * scale <= 600.0);
    }

    #[test]
    fn fit_width_ignores_height_and_two_pages_share_width() {
        let single = fit_scale(
            ZoomMode::FitWidth,
            595.0,
            842.0,
            800,
            600,
            LayoutMode::SinglePage,
            SplitViewMode::Off,
        )
        .expect("fit width");
        assert!((single - 768.0 / 595.0).abs() < 0.001);
        let two = fit_scale(
            ZoomMode::FitWidth,
            595.0,
            842.0,
            800,
            600,
            LayoutMode::TwoPage,
            SplitViewMode::Off,
        )
        .expect("fit width two pages");
        assert!(two < single);
        assert!(2.0 * 595.0 * two + 24.0 <= 800.0);
    }

    #[test]
    fn fit_scale_rejects_manual_and_unknown_geometry() {
        assert!(fit_scale(
            ZoomMode::Manual,
            595.0,
            842.0,
            800,
            600,
            LayoutMode::SinglePage,
            SplitViewMode::Off
        )
        .is_none());
        // Área ainda não alocada / dimensões desconhecidas: sem
        // chute — o reajuste espera a página ser apresentada.
        assert!(fit_scale(
            ZoomMode::FitPage,
            0.0,
            0.0,
            800,
            600,
            LayoutMode::SinglePage,
            SplitViewMode::Off
        )
        .is_none());
        // Dimensões inválidas (B50) não dividem para infinito/NaN.
        for (width, height) in [(f64::NAN, 842.0), (595.0, f64::INFINITY), (-1.0, 842.0)] {
            assert!(fit_scale(
                ZoomMode::FitPage,
                width,
                height,
                800,
                600,
                LayoutMode::SinglePage,
                SplitViewMode::Off
            )
            .is_none());
        }
        assert!(fit_scale(
            ZoomMode::FitPage,
            595.0,
            842.0,
            1,
            1,
            LayoutMode::SinglePage,
            SplitViewMode::Off
        )
        .is_none());
    }
}
