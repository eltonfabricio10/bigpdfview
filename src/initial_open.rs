//! Primeira página direto no layout/escala salva.
//!
//! Documento novo em modo Página/Largura não tem tamanho de
//! folha conhecido na interface, e a escala interna de partida
//! é só um marcador. Pedir o render antes de a área visível
//! existir fazia o motor cair nesse marcador (100%) e a folha
//! encolher quando o ajuste chegava. Aqui o pedido espera a
//! área real — já descontando a barra de miniaturas deste
//! documento — e nasce na escala do layout, num render só.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;

use crate::app::ViewerController;

/// A área visível já foi alocada o bastante para o ajuste
/// calcular a escala? É o mesmo piso de `layout::fit_scale`.
pub(crate) fn fit_viewport_ready(width: i32, height: i32) -> bool {
    width >= 80 && height >= 80
}

/// Largura visível depois que a barra de miniaturas assumir a
/// largura deste documento: o divisor muda agora, mas a
/// alocação do GTK só assenta no quadro seguinte — a conta do
/// ajuste usa a largura final, não a do documento anterior.
pub(crate) fn viewport_width_after_sidebar(
    viewport_width: i32,
    current_sidebar_width: i32,
    target_sidebar_width: i32,
    sidebar_visible: bool,
) -> i32 {
    if !sidebar_visible || current_sidebar_width <= 0 {
        return viewport_width;
    }
    viewport_width + current_sidebar_width - target_sidebar_width
}

/// Teto da espera pela alocação (~2 s): janela que nunca
/// aloca não pode deixar a primeira página pendurada; aí o
/// pedido sai como antes e o reajuste corrige ao aparecer.
const MAX_VIEWPORT_ATTEMPTS: u32 = 120;

/// Pede a primeira página já no layout/escala salva, sem
/// passar pelo marcador de 100%: em modo ajuste, só pede
/// quando a área visível final é conhecida.
pub(crate) fn request_initial_page(controller: &Rc<ViewerController>, path: PathBuf) {
    request_initial_page_attempt(controller, path, 0);
}

fn request_initial_page_attempt(controller: &Rc<ViewerController>, path: PathBuf, attempt: u32) {
    // Abertura cancelada, substituída ou já apresentada
    // enquanto esperava a alocação: nada a pedir.
    let (page_index, scale, rotation, zoom_mode) = {
        let state = controller.runtime.state.borrow();
        if state.path.as_ref() != Some(&path)
            || state.page_count > 0
            || !controller.runtime.first_page_pending.get()
        {
            return;
        }
        (
            state.page_index,
            state.scale,
            state.rotation,
            state.zoom_mode,
        )
    };

    let is_active = controller.is_active_tab();
    // Aba em segundo plano (restauração) não tem alocação
    // própria: a área da aba ativa é a mesma do caderno, e é
    // nela que esta página vai aparecer ao trocar de aba.
    let (base_width, base_height) = if is_active {
        (
            controller.widgets.scrolled.width(),
            controller.widgets.scrolled.height(),
        )
    } else if let Some(active) = controller
        .services
        .tab_manager
        .upgrade()
        .and_then(|manager| manager.borrow().active_controller())
    {
        (
            active.widgets.scrolled.width(),
            active.widgets.scrolled.height(),
        )
    } else {
        (
            controller.widgets.scrolled.width(),
            controller.widgets.scrolled.height(),
        )
    };
    // Barra deste documento aplicada antes da conta (só na
    // aba ativa; nas outras, só o desconto entra na largura).
    let sidebar_delta = crate::sidebar::sidebar_viewport_delta(controller, is_active);
    let viewport = (base_width + sidebar_delta, base_height);

    if zoom_mode.is_fit()
        && !fit_viewport_ready(viewport.0, viewport.1)
        && attempt < MAX_VIEWPORT_ATTEMPTS
    {
        let weak = Rc::downgrade(controller);
        gtk4::glib::timeout_add_local_once(Duration::from_millis(16), move || {
            if let Some(controller) = weak.upgrade() {
                request_initial_page_attempt(&controller, path, attempt + 1);
            }
        });
        return;
    }

    controller.request_render_with_viewport(path, page_index, scale, rotation, Some(viewport));
}

#[cfg(test)]
mod tests {
    use super::{fit_viewport_ready, viewport_width_after_sidebar};
    use crate::layout::fit_scale;
    use crate::viewer_state::{LayoutMode, ZoomMode};

    #[test]
    fn fit_viewport_needs_real_allocation() {
        assert!(!fit_viewport_ready(0, 0));
        assert!(!fit_viewport_ready(79, 700));
        assert!(!fit_viewport_ready(900, 79));
        assert!(fit_viewport_ready(80, 80));
        assert!(fit_viewport_ready(916, 700));
    }

    #[test]
    fn sidebar_width_enters_the_fit_account_before_allocation() {
        // Barra alargando de 172 para 256: a página perde 84 px
        // já na conta, sem esperar o quadro seguinte.
        assert_eq!(viewport_width_after_sidebar(1000, 172, 256, true), 916);
        // Barra estreitando: a página ganha o espaço de volta.
        assert_eq!(viewport_width_after_sidebar(916, 256, 172, true), 1000);
        // Oculta ou ainda sem posição: nada muda.
        assert_eq!(viewport_width_after_sidebar(1000, 172, 256, false), 1000);
        assert_eq!(viewport_width_after_sidebar(1000, 0, 256, true), 1000);
    }

    #[test]
    fn first_page_fit_geometry_never_passes_through_actual_size() {
        // A4 na área final (barra já descontada): a escala do
        // layout é a primeira e única — folha de 455x644 px,
        // não os 595x842 do marcador de 100%.
        let viewport_width = viewport_width_after_sidebar(1000, 172, 256, true);
        let scale = fit_scale(
            ZoomMode::FitPage,
            595.0,
            842.0,
            viewport_width,
            700,
            LayoutMode::SinglePage,
        )
        .expect("fit scale");
        assert!((scale - 0.765).abs() < 0.001, "scale {scale}");
        assert!((595.0 * scale - 455.0).abs() < 1.0);
        assert!((842.0 * scale - 644.0).abs() < 1.0);
    }
}
