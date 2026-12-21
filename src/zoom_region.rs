//! Zoom na região: Ctrl+arrastar desenha um retângulo sobre a
//! página e aproxima ali, centrando o trecho na tela. Esc ou
//! Ctrl+clique volta ao ajuste anterior (modo, escala e rolagem
//! guardados na aba). É só vista: não altera documento, seleção
//! nem impressão.

use crate::app::ViewerController;
use crate::i18n::tr;
use crate::viewer_state::ZoomMode;
use gtk4 as gtk;
use gtk4::prelude::*;
use std::rc::Rc;
use std::time::Duration;

/// Arrasto de região em andamento: (página, início, fim).
pub(crate) type RegionDrag = (i32, (f64, f64), (f64, f64));

/// Vista anterior ao zoom na região, para voltar exatamente.
#[derive(Clone, Copy)]
pub(crate) struct ZoomReturn {
    pub(crate) mode: ZoomMode,
    pub(crate) scale: f64,
    pub(crate) scroll: (f64, f64),
    pub(crate) page_index: i32,
}

/// Nova escala para a região caber na área visível. `None` para
/// arrasto pequeno demais (é clique, não região) ou medida
/// inválida. Região maior que a tela afasta, menor aproxima —
/// sempre dentro dos limites de zoom do programa.
fn region_scale(
    current_scale: f64,
    region_width: f64,
    region_height: f64,
    viewport_width: f64,
    viewport_height: f64,
) -> Option<f64> {
    if region_width < 16.0
        || region_height < 16.0
        || viewport_width < 80.0
        || viewport_height < 80.0
        || !current_scale.is_finite()
        || current_scale <= 0.0
    {
        return None;
    }
    let factor = (viewport_width / region_width).min(viewport_height / region_height);
    Some(crate::viewer_state::sanitize_scale(current_scale * factor))
}

/// Rolagem que centra um ponto do canvas na área visível.
fn scroll_for_center(center: (f64, f64), viewport: (f64, f64)) -> (f64, f64) {
    (
        (center.0 - viewport.0 / 2.0).max(0.0),
        (center.1 - viewport.1 / 2.0).max(0.0),
    )
}

/// Aplica o zoom na região arrastada (pontos da página sem
/// rotação, numa página só). Devolve se aproximou.
pub(crate) fn apply(
    controller: &Rc<ViewerController>,
    page_index: i32,
    start: (f64, f64),
    end: (f64, f64),
) -> bool {
    let Some((page_width, page_height)) =
        crate::page_paint::unrotated_page_size(controller, page_index)
    else {
        return false;
    };
    let Some(dest) = crate::page_paint::page_dest_rect(
        controller,
        page_index,
        controller.widgets.area.width(),
        controller.widgets.area.height(),
    ) else {
        return false;
    };
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    let (rotated_width, _) = crate::layout::rotated_size(page_width, page_height, rotation);
    let canvas_scale = dest.2 / rotated_width.max(1.0);
    let region = (
        start.0.min(end.0),
        start.1.min(end.1),
        (end.0 - start.0).abs(),
        (end.1 - start.1).abs(),
    );
    let displayed = crate::selection::page_rect_to_displayed(
        region,
        page_width,
        page_height,
        rotation,
        mirrored,
    );
    let viewport = (
        f64::from(controller.widgets.scrolled.width()),
        f64::from(controller.widgets.scrolled.height()),
    );
    let current_scale = controller.display_scale();
    let Some(new_scale) = region_scale(
        current_scale,
        displayed.2 * canvas_scale,
        displayed.3 * canvas_scale,
        viewport.0,
        viewport.1,
    ) else {
        return false;
    };
    // Guarda a vista anterior só na primeira vez: aproximar de
    // novo dentro da região não troca o ponto de retorno.
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        if daily.zoom_return.is_none() {
            let state = controller.runtime.state.borrow();
            daily.zoom_return = Some(ZoomReturn {
                mode: state.zoom_mode,
                scale: state.scale,
                scroll: (
                    controller.widgets.scrolled.hadjustment().value(),
                    controller.widgets.scrolled.vadjustment().value(),
                ),
                page_index: state.page_index,
            });
        }
    }
    controller.set_zoom(new_scale);
    // Centra a região: agora e de novo depois que o canvas
    // redimensiona/renderiza na escala nova (a rolagem máxima
    // só existe depois da alocação).
    center_on_region(controller, page_index, region);
    let weak = Rc::downgrade(controller);
    gtk::glib::timeout_add_local_once(Duration::from_millis(90), move || {
        if let Some(controller) = weak.upgrade() {
            center_on_region(&controller, page_index, region);
        }
    });
    controller.show_status(&tr(
        "Zoomed into the region. Press Esc or Ctrl+click to go back.",
    ));
    true
}

fn center_on_region(controller: &ViewerController, page_index: i32, region: (f64, f64, f64, f64)) {
    let Some((page_width, page_height)) =
        crate::page_paint::unrotated_page_size(controller, page_index)
    else {
        return;
    };
    let Some(dest) = crate::page_paint::page_dest_rect(
        controller,
        page_index,
        controller.widgets.area.width(),
        controller.widgets.area.height(),
    ) else {
        return;
    };
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    let (rotated_width, _) = crate::layout::rotated_size(page_width, page_height, rotation);
    let canvas_scale = dest.2 / rotated_width.max(1.0);
    let displayed = crate::selection::page_rect_to_displayed(
        region,
        page_width,
        page_height,
        rotation,
        mirrored,
    );
    let center = (
        dest.0 + (displayed.0 + displayed.2 / 2.0) * canvas_scale,
        dest.1 + (displayed.1 + displayed.3 / 2.0) * canvas_scale,
    );
    let viewport = (
        f64::from(controller.widgets.scrolled.width()),
        f64::from(controller.widgets.scrolled.height()),
    );
    let (x, y) = scroll_for_center(center, viewport);
    let hadjustment = controller.widgets.scrolled.hadjustment();
    let vadjustment = controller.widgets.scrolled.vadjustment();
    hadjustment.set_value(x.clamp(
        hadjustment.lower(),
        (hadjustment.upper() - hadjustment.page_size()).max(hadjustment.lower()),
    ));
    controller.set_scroll_value_programmatic(y.clamp(
        vadjustment.lower(),
        (vadjustment.upper() - vadjustment.page_size()).max(vadjustment.lower()),
    ));
}

/// Volta à vista anterior ao zoom na região. `false` se não
/// havia zoom de região ativo (Esc segue o caminho normal).
pub(crate) fn restore(controller: &Rc<ViewerController>) -> bool {
    let Some(previous) = controller.runtime.daily.borrow_mut().zoom_return.take() else {
        return false;
    };
    if controller.runtime.state.borrow().page_index != previous.page_index {
        controller.navigate_to(previous.page_index);
    }
    match previous.mode {
        ZoomMode::FitPage => controller.fit_page(),
        ZoomMode::FitWidth => controller.fit_width(),
        ZoomMode::Manual => controller.set_zoom(previous.scale),
    }
    let scroll = previous.scroll;
    let weak = Rc::downgrade(controller);
    gtk::glib::timeout_add_local_once(Duration::from_millis(90), move || {
        if let Some(controller) = weak.upgrade() {
            let hadjustment = controller.widgets.scrolled.hadjustment();
            let vadjustment = controller.widgets.scrolled.vadjustment();
            hadjustment.set_value(scroll.0.clamp(
                hadjustment.lower(),
                (hadjustment.upper() - hadjustment.page_size()).max(hadjustment.lower()),
            ));
            controller.set_scroll_value_programmatic(scroll.1.clamp(
                vadjustment.lower(),
                (vadjustment.upper() - vadjustment.page_size()).max(vadjustment.lower()),
            ));
        }
    });
    controller.show_status(&tr("Back to the previous view."));
    true
}

#[cfg(test)]
mod tests {
    use super::{region_scale, scroll_for_center};

    #[test]
    fn region_scale_fits_the_tighter_dimension() {
        // Região de 200×100 numa tela de 800×600, zoom atual 1:
        // largura manda (4×), altura daria 6×.
        assert_eq!(region_scale(1.0, 200.0, 100.0, 800.0, 600.0), Some(4.0));
        // Região maior que a tela afasta.
        assert_eq!(region_scale(2.0, 1600.0, 600.0, 800.0, 600.0), Some(1.0));
        // Limites do zoom do programa valem aqui também.
        assert_eq!(region_scale(1.0, 20.0, 20.0, 800.0, 600.0), Some(4.0));
    }

    #[test]
    fn tiny_drag_is_a_click_not_a_region() {
        assert_eq!(region_scale(1.0, 8.0, 100.0, 800.0, 600.0), None);
        assert_eq!(region_scale(1.0, 100.0, 8.0, 800.0, 600.0), None);
        assert_eq!(region_scale(1.0, 100.0, 100.0, 40.0, 600.0), None);
    }

    #[test]
    fn scroll_centers_the_region() {
        assert_eq!(
            scroll_for_center((1000.0, 900.0), (800.0, 600.0)),
            (600.0, 600.0)
        );
        assert_eq!(
            scroll_for_center((100.0, 100.0), (800.0, 600.0)),
            (0.0, 0.0)
        );
    }
}
