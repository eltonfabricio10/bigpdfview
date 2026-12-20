use gtk4::gdk::ModifierType;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::i18n::tr;
use crate::keyboard::KeyAction;
use crate::layout::{CONTINUOUS_BOTTOM_MARGIN, CONTINUOUS_SIDE_MARGIN, CONTINUOUS_TOP_MARGIN};
use crate::viewer_state::{apply_render_request, sanitize_scale, LayoutMode, ZoomMode};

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
            let page = controller.runtime.state.borrow().page_index + 1;
            navigate_to(controller, page);
        }
        KeyAction::PreviousPage => {
            let page = controller.runtime.state.borrow().page_index - 1;
            navigate_to(controller, page);
        }
        KeyAction::FirstPage => navigate_to(controller, 0),
        KeyAction::LastPage => {
            let page_count = controller.runtime.state.borrow().page_count;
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
            controller.show_status(&tr("Open a PDF with the toolbar button or from the menu."));
        }
        KeyAction::Print => controller.submit_print(),
        KeyAction::FocusSearch => {
            controller.show_search();
        }
        KeyAction::CopySelection => {
            if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
                crate::page_interaction::copy_selection(&controller);
            }
        }
        KeyAction::SelectAll => {
            if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
                crate::page_interaction::select_all(&controller);
            }
        }
        KeyAction::CloseTab => {
            if let Some(manager) = controller.services.tab_manager.upgrade() {
                manager.borrow().close_tab_of_controller(controller);
            }
        }
        KeyAction::NextTab => {
            if let Some(manager) = controller.services.tab_manager.upgrade() {
                manager.borrow().switch_tab(1);
            }
        }
        KeyAction::PreviousTab => {
            if let Some(manager) = controller.services.tab_manager.upgrade() {
                manager.borrow().switch_tab(-1);
            }
        }
        KeyAction::TabList => {
            if let Some(manager) = controller.services.tab_manager.upgrade() {
                manager.borrow().popup_tab_list();
            }
        }
        KeyAction::NextMatch => controller.search_next_match(),
        KeyAction::PreviousMatch => controller.search_previous_match(),
        KeyAction::ZoomActual => set_zoom(controller, 1.0),
        KeyAction::ScrollDown => scroll_by_arrow(controller, 1.0),
        KeyAction::ScrollUp => scroll_by_arrow(controller, -1.0),
    }
}

/// Alvo da rolagem por seta ↑/↓, ou `None` se já está no limite.
/// Passo de 1/8 da altura visível, entre 48 e 120 px: umas três
/// linhas de texto por toque, proporcional à janela sem virar
/// salto de página em tela grande nem passo de formiga em tela
/// pequena. Função pura para o teste cobrir limite e passo.
fn arrow_scroll_target(
    value: f64,
    lower: f64,
    max_value: f64,
    page_size: f64,
    direction: f64,
) -> Option<f64> {
    let step = (page_size / 8.0).clamp(48.0, 120.0);
    let target = (value + direction * step).clamp(lower, max_value.max(lower));
    if (target - value).abs() < 0.5 {
        None
    } else {
        Some(target)
    }
}

/// Seta ↑/↓ na tela principal: rola como a rolagem da pessoa —
/// `set_value` direto, sem `set_scroll_value_programmatic`, para a
/// sincronização atualizar a página atual no modo contínuo. No
/// limite da rolagem e fora do contínuo, a seta vira virada de
/// página (página que cabe inteira na tela: ↓ avança, ↑ volta).
fn scroll_by_arrow(controller: &ViewerController, direction: f64) {
    let adjustment = controller.widgets.scrolled.vadjustment();
    let lower = adjustment.lower();
    let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
    match arrow_scroll_target(
        adjustment.value(),
        lower,
        max_value,
        adjustment.page_size(),
        direction,
    ) {
        Some(target) => adjustment.set_value(target),
        None => {
            let (layout_mode, page_index) = {
                let state = controller.runtime.state.borrow();
                (state.layout_mode, state.page_index)
            };
            if layout_mode != LayoutMode::Continuous {
                navigate_to(controller, page_index + direction as i32);
            }
        }
    }
}

/// Scroll target (pixels) for a page in continuous mode, using the per-page
/// sizes table when it is available so heterogeneous pages land exactly
/// (M1). Falls back to the uniform height while the table loads.
fn continuous_scroll_target(
    controller: &ViewerController,
    page_index: i32,
    scale: f64,
) -> Option<f64> {
    {
        let state = controller.runtime.state.borrow();
        if state.page_height_points <= 0.0 && state.page_sizes.is_empty() {
            return None;
        }
    }
    Some(controller.continuous_geometry(scale).page_top(page_index))
}

pub(crate) fn navigate_to(controller: &ViewerController, page_index: i32) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.runtime.state.borrow_mut();
        if state.page_count == 0 {
            return;
        }
        let path = state.path.clone();
        let current_scale = state.scale;
        let current_rotation = state.rotation;
        let target = page_index.clamp(0, state.page_count - 1);
        let render_context =
            apply_render_request(&mut state, path, target, current_scale, current_rotation);
        match render_context {
            Some((path, page_index, scale, rotation)) => (path, page_index, scale, rotation),
            None => return,
        }
    };
    let layout_mode = controller.runtime.state.borrow().layout_mode;
    controller.request_render(path, page_index, scale, rotation);
    if layout_mode == crate::viewer_state::LayoutMode::Continuous {
        if let Some(target) = continuous_scroll_target(controller, page_index, scale) {
            let adjustment = controller.widgets.scrolled.vadjustment();
            let lower = adjustment.lower();
            let upper = adjustment.upper();
            let page_size = adjustment.page_size();
            let max_value = (upper - page_size).max(lower);
            controller.set_scroll_value_programmatic(target.clamp(lower, max_value));
        }
    }
}

pub(crate) fn change_zoom(controller: &ViewerController, delta: f64) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.runtime.state.borrow_mut();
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
        let mut state = controller.runtime.state.borrow_mut();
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
        let mut state = controller.runtime.state.borrow_mut();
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
                controller.widgets.scrolled.width(),
                controller.widgets.scrolled.height(),
                state.layout_mode,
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

fn set_zoom_mode(controller: &ViewerController, mode: ZoomMode) {
    {
        let mut state = controller.runtime.state.borrow_mut();
        state.zoom_mode = mode;
        state.fit_target_scale = None;
    }
    // Se a página ainda não foi apresentada (dimensões desconhecidas),
    // o modo fica registrado e a apresentação reajusta.
    if !refit_if_needed(controller) {
        // Já estava na escala certa (ou ainda carregando): em modo
        // contínuo, o botão de ajustar leva ao topo da página atual.
        let (layout_mode, page_index, scale) = {
            let state = controller.runtime.state.borrow();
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
        let adjustment = controller.widgets.scrolled.vadjustment();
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
        let state = controller.runtime.state.borrow();
        let Some(path) = state.path.clone() else {
            return false;
        };
        let Some(target) = fit_scale(
            state.zoom_mode,
            state.page_width_points,
            state.page_height_points,
            controller.widgets.scrolled.width(),
            controller.widgets.scrolled.height(),
            state.layout_mode,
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
    controller.runtime.state.borrow_mut().fit_target_scale = Some(target);
    // No contínuo, manter aproximadamente o mesmo ponto de leitura:
    // as posições das páginas escalam junto com o zoom.
    let scroll_before = controller.widgets.scrolled.vadjustment().value();
    controller.request_render(path, page_index, target, rotation);
    if layout_mode == LayoutMode::Continuous && scale > 0.0 {
        let adjustment = controller.widgets.scrolled.vadjustment();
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
    use super::{arrow_scroll_target, fit_scale};
    use crate::viewer_state::{LayoutMode, ZoomMode};

    #[test]
    fn arrow_scroll_steps_and_stops_at_the_limit() {
        // Janela de 800 px: passo de 100 px (1/8 da altura).
        assert_eq!(
            arrow_scroll_target(0.0, 0.0, 2000.0, 800.0, 1.0),
            Some(100.0)
        );
        assert_eq!(
            arrow_scroll_target(500.0, 0.0, 2000.0, 800.0, -1.0),
            Some(400.0)
        );
        // Perto do fim, o alvo encosta no limite sem passar.
        assert_eq!(
            arrow_scroll_target(1950.0, 0.0, 2000.0, 800.0, 1.0),
            Some(2000.0)
        );
        // No limite: None, e quem chama decide virar a página.
        assert_eq!(arrow_scroll_target(2000.0, 0.0, 2000.0, 800.0, 1.0), None);
        assert_eq!(arrow_scroll_target(0.0, 0.0, 2000.0, 800.0, -1.0), None);
        // Página que cabe inteira (sem rolagem): None nos dois
        // sentidos. Janela pequena/grande: passo preso em 48..120.
        assert_eq!(arrow_scroll_target(0.0, 0.0, 0.0, 800.0, 1.0), None);
        assert_eq!(
            arrow_scroll_target(0.0, 0.0, 2000.0, 200.0, 1.0),
            Some(48.0)
        );
        assert_eq!(
            arrow_scroll_target(0.0, 0.0, 4000.0, 2000.0, 1.0),
            Some(120.0)
        );
    }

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
            LayoutMode::SinglePage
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
            LayoutMode::SinglePage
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
                LayoutMode::SinglePage
            )
            .is_none());
        }
        assert!(fit_scale(
            ZoomMode::FitPage,
            595.0,
            842.0,
            1,
            1,
            LayoutMode::SinglePage
        )
        .is_none());
    }
}
