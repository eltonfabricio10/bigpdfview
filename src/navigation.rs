use gtk4::gdk::ModifierType;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::i18n::tr;
use crate::keyboard::KeyAction;
use crate::layout::fit_scale;
use crate::viewer_state::{apply_render_request, sanitize_scale, LayoutMode, ZoomMode};

#[cfg(test)]
pub(crate) fn scroll_zoom_step(delta_y: f64, state: ModifierType) -> f64 {
    scroll_zoom_direction(delta_y, state) * crate::session::ZOOM_STEP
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

/// Passos de zoom de um evento da roda, acumulando o resto.
///
/// Roda discreta manda `delta_y = ±1` por clique: um passo. Roda
/// suave (touchpad, roda livre) manda frações em rajada: tratar
/// cada fração como passo cheio fazia o zoom disparar e voltar
/// como elástico na alternância rápida. Aqui as frações somam
/// até completar um passo, e inverter o sentido cancela o resto
/// antes de andar para o outro lado. Um evento só nunca passa
/// de 8 passos, para um delta gigante não virar salto.
pub(crate) fn wheel_zoom_steps(delta_y: f64, residual: f64) -> (i32, f64) {
    if !delta_y.is_finite() || delta_y == 0.0 {
        return (0, residual);
    }
    let accumulated = residual - delta_y;
    let steps = accumulated.trunc().clamp(-8.0, 8.0);
    let residual = if steps.abs() >= 8.0 {
        0.0
    } else {
        accumulated - steps
    };
    (steps as i32, residual)
}

/// Destino de "primeira/última página": índice 0 ou o último,
/// `None` sem documento (nada a fazer). Documento de uma página:
/// os dois destinos são ela mesma. Função pura para o teste
/// cobrir sem documento, uma página e muitas — o caminho de
/// navegação em si (`navigate_to`) é o mesmo dos três modos
/// (contínuo rola até a página, duas páginas alinha o par).
pub(crate) fn first_last_page_target(action: KeyAction, page_count: i32) -> Option<i32> {
    if page_count <= 0 {
        return None;
    }
    match action {
        KeyAction::FirstPage => Some(0),
        KeyAction::LastPage => Some(page_count - 1),
        _ => None,
    }
}

pub(crate) fn handle_key_action(controller: &ViewerController, action: KeyAction) {
    let zoom_step = crate::session::ZOOM_STEP;
    match action {
        KeyAction::NextPage => {
            let page = controller.runtime.state.borrow().page_index + 1;
            navigate_to(controller, page);
        }
        KeyAction::PreviousPage => {
            let page = controller.runtime.state.borrow().page_index - 1;
            navigate_to(controller, page);
        }
        KeyAction::FirstPage | KeyAction::LastPage => {
            let page_count = controller.runtime.state.borrow().page_count;
            if let Some(page) = first_last_page_target(action, page_count) {
                navigate_to(controller, page);
            }
        }
        KeyAction::ZoomIn => change_zoom(controller, zoom_step),
        KeyAction::ZoomOut => change_zoom(controller, -zoom_step),
        KeyAction::FitWidth => fit_width(controller),
        KeyAction::FitPage => fit_page(controller),
        KeyAction::RotateLeft => rotate_page(controller, -90),
        KeyAction::RotateRight => rotate_page(controller, 90),
        KeyAction::ToggleMirror => toggle_mirror(controller),
        KeyAction::OpenFile => {
            controller.show_status(&tr("Open a PDF with the toolbar button or from the menu."));
        }
        KeyAction::OpenFolder => {
            controller.show_status(&tr("Open a folder from the menu."));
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
        KeyAction::CopyPageImage => {
            if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
                crate::export_ui::copy_page_image(&controller);
            }
        }
        KeyAction::SetBookmark => crate::bookmark::toggle_favorite(controller),
        KeyAction::GoToBookmark => crate::bookmark::go_to_next_favorite(controller),
        KeyAction::MarkText => {
            if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
                crate::text_highlight::toggle_selection(
                    &controller,
                    crate::text_highlight::current_color(),
                );
            }
        }
        KeyAction::UndoMark => crate::text_highlight::undo_last(controller),
        KeyAction::SelectAll => {
            if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
                crate::page_interaction::select_all_document(&controller);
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
        KeyAction::ScrollRight => scroll_sideways_by_arrow(controller, 1.0),
        KeyAction::ScrollLeft => scroll_sideways_by_arrow(controller, -1.0),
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

/// Seta ←/→ na tela principal: rola de lado quando há conteúdo
/// fora da vista (zoom maior que a janela, página larga, duas
/// páginas), nos três modos. No limite, ou sem nada fora da
/// vista, não faz nada — nunca vira página sem querer; virar
/// página fica em PageDown/PageUp, Espaço e j/k. Mesmo passo
/// da seta ↑/↓, proporcional à largura visível.
fn scroll_sideways_by_arrow(controller: &ViewerController, direction: f64) {
    let adjustment = controller.widgets.scrolled.hadjustment();
    let lower = adjustment.lower();
    let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
    if let Some(target) = arrow_scroll_target(
        adjustment.value(),
        lower,
        max_value,
        adjustment.page_size(),
        direction,
    ) {
        adjustment.set_value(target);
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

/// Espelhar a vista na horizontal (da direita para a esquerda),
/// como girar: só a pintura inverte — documento, texto e
/// impressão continuam originais. Guardado por documento junto
/// da rotação; o aviso diz a parte honesta (imprimir não
/// espelha) na hora de ligar.
pub(crate) fn toggle_mirror(controller: &ViewerController) {
    let (path, page_index, scale, rotation, layout_mode, zoom_mode, sidebar_width, mirrored) = {
        let mut state = controller.runtime.state.borrow_mut();
        if state.path.is_none() || state.page_count <= 0 {
            return;
        }
        state.mirrored = !state.mirrored;
        (
            state.path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
            state.layout_mode,
            state.zoom_mode,
            state.sidebar_width,
            state.mirrored,
        )
    };
    if let Some(path) = path {
        controller.schedule_remember_document_view(
            path,
            page_index,
            scale,
            rotation,
            layout_mode.as_str(),
            zoom_mode.as_str(),
            sidebar_width,
            mirrored,
        );
    }
    controller.sync_mirror_button();
    controller.widgets.area.queue_draw();
    if mirrored {
        controller.show_status(&tr(
            "Mirrored view (screen only — printing uses the original).",
        ));
    } else {
        controller.show_status(&tr("Mirroring off."));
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
/// Como a rolagem se posiciona quando a escala de ajuste muda.
/// Trocar de modo pelo botão/tecla ancora no topo da página atual
/// (Página mostra a folha inteira, Largura começa do topo dela);
/// reajustar porque a janela mudou preserva o ponto de leitura.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefitAnchor {
    PreservePoint,
    PageTop,
}

fn set_zoom_mode(controller: &ViewerController, mode: ZoomMode) {
    let already = {
        let mut state = controller.runtime.state.borrow_mut();
        let already = state.zoom_mode == mode;
        state.zoom_mode = mode;
        if !already {
            state.fit_target_scale = None;
        }
        already
    };
    if already {
        // Clicar no modo já ativo não muda nada: sem salto de
        // rolagem nem de zoom. Só reaplica se a janela mudou e o
        // reajuste ainda não assentou.
        refit_if_needed(controller, RefitAnchor::PreservePoint);
        return;
    }
    // Se a página ainda não foi apresentada (dimensões desconhecidas),
    // o modo fica registrado e a apresentação reajusta.
    if !refit_if_needed(controller, RefitAnchor::PageTop) {
        // A escala manual já era a do ajuste: só posiciona a página
        // atual inteira/do topo, sem renderizar de novo.
        let (layout_mode, page_index, scale) = {
            let state = controller.runtime.state.borrow();
            (state.layout_mode, state.page_index, state.scale)
        };
        if layout_mode == LayoutMode::Continuous {
            scroll_continuous_to_page(controller, page_index, scale);
        } else {
            reset_scroll_to_origin(controller);
        }
    }
}

fn reset_scroll_to_origin(controller: &ViewerController) {
    controller.set_scroll_value_programmatic(0.0);
    controller.widgets.scrolled.hadjustment().set_value(0.0);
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
/// Rolagem nova no contínuo a partir da âncora: o topo da página
/// atual na escala nova, mais o deslocamento dentro dela quando é
/// para preservar o ponto de leitura. Escalar a rolagem inteira
/// pela razão dos zooms acumulava o vão entre páginas (que não
/// escala) página a página — na página 300, "Página" caía várias
/// páginas antes da atual e a tela parecia vazia/errada.
pub(crate) fn anchored_scroll(
    anchor: RefitAnchor,
    old_page_top: f64,
    scroll_before: f64,
    old_scale: f64,
    new_page_top: f64,
    new_scale: f64,
) -> f64 {
    match anchor {
        RefitAnchor::PageTop => new_page_top,
        RefitAnchor::PreservePoint => {
            if old_scale > 0.0 {
                new_page_top + (scroll_before - old_page_top) * new_scale / old_scale
            } else {
                new_page_top
            }
        }
    }
}

pub(crate) fn refit_if_needed(controller: &ViewerController, anchor: RefitAnchor) -> bool {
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
    // Âncoras calculadas na geometria de cada escala, antes do
    // pedido trocar a escala do estado.
    let scroll_before = controller.widgets.scrolled.vadjustment().value();
    let continuous_anchor = (layout_mode == LayoutMode::Continuous).then(|| {
        (
            controller.continuous_geometry(scale).page_top(page_index),
            controller.continuous_geometry(target).page_top(page_index),
        )
    });
    controller.request_render(path, page_index, target, rotation);
    if let Some((old_page_top, new_page_top)) = continuous_anchor {
        let adjustment = controller.widgets.scrolled.vadjustment();
        let lower = adjustment.lower();
        let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
        controller.set_scroll_value_programmatic(
            anchored_scroll(
                anchor,
                old_page_top,
                scroll_before,
                scale,
                new_page_top,
                target,
            )
            .clamp(lower, max_value),
        );
    } else if anchor == RefitAnchor::PageTop {
        // Página única/duas: a folha ajustada nasce do topo, nunca
        // com a rolagem velha apontando para fora do canvas novo.
        reset_scroll_to_origin(controller);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        anchored_scroll, arrow_scroll_target, first_last_page_target, fit_scale, wheel_zoom_steps,
        RefitAnchor,
    };
    use crate::keyboard::KeyAction;
    use crate::viewer_state::{LayoutMode, ZoomMode};

    #[test]
    fn first_last_page_targets_cover_empty_single_and_many() {
        // Sem documento: nenhum destino, nada acontece.
        assert_eq!(first_last_page_target(KeyAction::FirstPage, 0), None);
        assert_eq!(first_last_page_target(KeyAction::LastPage, 0), None);
        assert_eq!(first_last_page_target(KeyAction::LastPage, -3), None);
        // Uma página só: primeira e última são ela mesma.
        assert_eq!(first_last_page_target(KeyAction::FirstPage, 1), Some(0));
        assert_eq!(first_last_page_target(KeyAction::LastPage, 1), Some(0));
        // Muitas: pontas do documento.
        assert_eq!(first_last_page_target(KeyAction::FirstPage, 477), Some(0));
        assert_eq!(first_last_page_target(KeyAction::LastPage, 477), Some(476));
        // Outra ação não é destino de ponta.
        assert_eq!(first_last_page_target(KeyAction::NextPage, 10), None);
    }

    #[test]
    fn wheel_fractions_accumulate_and_reverse_cancels() {
        // Roda discreta: um clique, um passo, sem resto.
        assert_eq!(wheel_zoom_steps(-1.0, 0.0), (1, 0.0));
        assert_eq!(wheel_zoom_steps(1.0, 0.0), (-1, 0.0));
        // Roda suave: frações somam até o passo, não disparam.
        let (steps, residual) = wheel_zoom_steps(-0.4, 0.0);
        assert_eq!(steps, 0);
        let (steps, residual) = wheel_zoom_steps(-0.4, residual);
        assert_eq!(steps, 0);
        let (steps, residual) = wheel_zoom_steps(-0.4, residual);
        assert_eq!(steps, 1);
        assert!((residual - 0.2).abs() < 1e-9);
        // Alternância rápida: inverter cancela o resto antes de
        // andar para o outro lado (sem elástico).
        let (steps, residual) = wheel_zoom_steps(0.4, residual);
        assert_eq!(steps, 0);
        assert!((residual + 0.2).abs() < 1e-9);
        let (steps, _) = wheel_zoom_steps(0.4, residual);
        assert_eq!(steps, 0);
        // Delta gigante num evento só: teto de passos, resto zero.
        assert_eq!(wheel_zoom_steps(-100.0, 0.0), (8, 0.0));
        assert_eq!(wheel_zoom_steps(100.0, 0.0), (-8, 0.0));
    }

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

    #[test]
    fn fit_anchor_lands_on_the_current_page_even_far_into_the_document() {
        // Página 300 no contínuo: topo em 300 × (792×1,33 + vão).
        // Escalar a rolagem inteira pela razão dos zooms (o defeito)
        // caía várias páginas antes, porque o vão não escala.
        let gap = 24.0;
        let old_top = 300.0 * (792.0 * 1.33 + gap);
        let new_top = 300.0 * (792.0 * 0.68 + gap);
        // Trocar para "Página": topo exato da página atual.
        assert_eq!(
            anchored_scroll(RefitAnchor::PageTop, old_top, old_top, 1.33, new_top, 0.68),
            new_top
        );
        // Redimensionar lendo no meio da página: o mesmo ponto dela.
        let mid = old_top + 400.0;
        let landed = anchored_scroll(
            RefitAnchor::PreservePoint,
            old_top,
            mid,
            1.33,
            new_top,
            0.68,
        );
        assert!((landed - (new_top + 400.0 * 0.68 / 1.33)).abs() < 0.001);
        // E o caminho velho (proporcional) errava por páginas:
        assert!(mid * 0.68 / 1.33 < new_top - 792.0 * 0.68);
    }

    #[test]
    fn fit_page_landscape_page_fits_both_dimensions() {
        // Página deitada (842x595, já girada) em área 800x600.
        let scale = fit_scale(
            ZoomMode::FitPage,
            842.0,
            595.0,
            800,
            600,
            LayoutMode::Continuous,
        )
        .expect("fit scale");
        assert!(842.0 * scale <= 800.0);
        assert!(595.0 * scale <= 600.0);
        assert!(scale > 0.0);
    }
}
