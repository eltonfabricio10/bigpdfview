//! Rolagem automática ao arrastar a seleção de texto até a
//! borda da área visível: encostou embaixo, a página desce
//! sozinha e a seleção estende junto; encostou em cima, sobe.
//! A velocidade cresce com a distância além da borda, com teto.
//!
//! No modo contínuo é só rolar o ajuste. Em página única/duas,
//! primeiro rola dentro da página (zoom maior que a tela) e, no
//! limite, vira a página — com uma espera proporcional antes de
//! virar, para selecionar a última linha não virar a página sem
//! querer. Soltou o mouse (ou voltou para dentro da área), para.
//!
//! O ponteiro é guardado em coordenadas da área visível: com o
//! mouse parado na borda, cada tique rola um pouco e estende a
//! seleção até o ponto do canvas que ficou sob o ponteiro.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::viewer_state::LayoutMode;

/// Estende a seleção até um ponto do canvas (quem sabe onde a
/// seleção mora é `page_interaction`).
pub(crate) type ExtendSelection = Rc<dyn Fn(&ViewerController, (f64, f64))>;

/// Faixa junto à borda onde a rolagem começa (pixels).
const EDGE_ZONE: f64 = 28.0;
/// Velocidade por pixel dentro/além da faixa (pixels/segundo).
const SPEED_PER_PIXEL: f64 = 20.0;
/// Teto da velocidade (pixels/segundo): passar muito da borda
/// não vira salto incontrolável.
const MAX_SPEED: f64 = 1400.0;
/// Intervalo do tique da rolagem.
const TICK: Duration = Duration::from_millis(16);

/// Velocidade de rolagem (pixels/segundo, sinal = direção) para
/// um ponteiro a `pointer_y` do topo da área visível de altura
/// `viewport_height`. Dentro da área, longe das bordas: zero.
/// Na faixa da borda e além dela: proporcional à distância,
/// com teto. Função pura para o teste cobrir direção e teto.
pub(crate) fn edge_velocity(pointer_y: f64, viewport_height: f64) -> f64 {
    if !pointer_y.is_finite() || !viewport_height.is_finite() || viewport_height <= 0.0 {
        return 0.0;
    }
    // Janela muito baixa: a faixa encolhe para as duas bordas
    // não se encontrarem no meio.
    let zone = EDGE_ZONE.min(viewport_height / 4.0);
    if pointer_y < zone {
        -((zone - pointer_y) * SPEED_PER_PIXEL).min(MAX_SPEED)
    } else if pointer_y > viewport_height - zone {
        ((pointer_y - (viewport_height - zone)) * SPEED_PER_PIXEL).min(MAX_SPEED)
    } else {
        0.0
    }
}

/// Página para onde virar ao esgotar a rolagem nos modos de
/// página única/duas, ou `None` no contínuo (ali é só rolar) e
/// nas pontas do documento. Em duas páginas vira a folha
/// inteira (duas páginas), como a navegação normal.
fn flip_target(
    layout_mode: LayoutMode,
    page_index: i32,
    page_count: i32,
    direction: f64,
) -> Option<i32> {
    if page_count <= 0 || direction == 0.0 {
        return None;
    }
    let step = if direction > 0.0 { 1 } else { -1 };
    let target = match layout_mode {
        LayoutMode::Continuous => return None,
        LayoutMode::SinglePage => page_index + step,
        LayoutMode::TwoPage => page_index - page_index.rem_euclid(2) + step * 2,
    };
    (0..page_count).contains(&target).then_some(target)
}

/// Espera antes de virar a página (e entre viradas segurando na
/// borda): o tempo de atravessar uma tela na velocidade atual,
/// preso entre 300 ms e 1,2 s — encostar de leve vira devagar,
/// passar muito da borda vira rápido, sem disparar páginas.
fn flip_interval(velocity: f64, viewport_height: f64) -> Duration {
    let seconds = viewport_height.max(1.0) / velocity.abs().max(1.0);
    Duration::from_secs_f64(seconds.clamp(0.30, 1.20))
}

#[derive(Default)]
struct Inner {
    /// Timer rodando (só enquanto o ponteiro está na borda).
    running: bool,
    /// Sobe a cada parada: tique de timer velho se reconhece e sai.
    generation: u64,
    /// Ponteiro em coordenadas da área visível.
    pointer: (f64, f64),
    last_tick: Option<Instant>,
    /// Quando encostou no limite/viu a última virada: a espera
    /// antes de virar conta daqui. `None` fora do limite.
    flip_since: Option<Instant>,
}

/// Estado da rolagem automática de uma aba. Clonar é barato
/// (tudo mora no `Rc` de dentro).
#[derive(Clone, Default)]
pub(crate) struct SelectionAutoscroll {
    inner: Rc<RefCell<Inner>>,
}

impl SelectionAutoscroll {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// O arrasto mexeu: guarda o ponteiro e, se ele está na
    /// faixa da borda, liga o timer (se já não estiver ligado).
    /// Dentro da área não liga nada — mouse parado ali não rola.
    pub(crate) fn pointer_moved(
        &self,
        controller: &Rc<ViewerController>,
        canvas: (f64, f64),
        extend: &ExtendSelection,
    ) {
        let adjustment = controller.widgets.scrolled.vadjustment();
        let pointer = (
            canvas.0 - controller.widgets.scrolled.hadjustment().value(),
            canvas.1 - adjustment.value(),
        );
        let velocity = edge_velocity(pointer.1, adjustment.page_size());
        let generation = {
            let mut inner = self.inner.borrow_mut();
            inner.pointer = pointer;
            if velocity == 0.0 {
                // Voltou para dentro: a espera de virada recomeça
                // na próxima encostada.
                inner.flip_since = None;
                return;
            }
            if inner.running {
                return;
            }
            inner.running = true;
            inner.last_tick = None;
            inner.generation
        };
        let inner = self.inner.clone();
        let weak: Weak<ViewerController> = Rc::downgrade(controller);
        let extend = extend.clone();
        gtk::glib::timeout_add_local(TICK, move || tick(&inner, &weak, &extend, generation));
    }

    /// Soltou o mouse, cancelou o arrasto ou começou outro:
    /// para de rolar na hora.
    pub(crate) fn stop(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.running = false;
        inner.generation += 1;
        inner.flip_since = None;
        inner.last_tick = None;
    }
}

/// Um tique: rola um passo proporcional ao tempo e estende a
/// seleção até sob o ponteiro; no limite, vira a página nos
/// modos única/duas ou para (contínuo no fim do documento).
fn tick(
    inner_rc: &Rc<RefCell<Inner>>,
    weak: &Weak<ViewerController>,
    extend: &ExtendSelection,
    generation: u64,
) -> gtk::glib::ControlFlow {
    let Some(controller) = weak.upgrade() else {
        return gtk::glib::ControlFlow::Break;
    };
    let (pointer, dt) = {
        let mut inner = inner_rc.borrow_mut();
        if !inner.running || inner.generation != generation {
            return gtk::glib::ControlFlow::Break;
        }
        let now = Instant::now();
        let dt = inner
            .last_tick
            .map(|last| now.duration_since(last).as_secs_f64().min(0.05))
            .unwrap_or(TICK.as_secs_f64());
        inner.last_tick = Some(now);
        (inner.pointer, dt)
    };
    let adjustment = controller.widgets.scrolled.vadjustment();
    let viewport_height = adjustment.page_size();
    let velocity = edge_velocity(pointer.1, viewport_height);
    if velocity == 0.0 {
        stop_inner(inner_rc, generation);
        return gtk::glib::ControlFlow::Break;
    }
    let canvas_now = |controller: &ViewerController| {
        (
            controller.widgets.scrolled.hadjustment().value() + pointer.0,
            controller.widgets.scrolled.vadjustment().value() + pointer.1,
        )
    };
    let lower = adjustment.lower();
    let max_value = (adjustment.upper() - viewport_height).max(lower);
    let target = (adjustment.value() + velocity * dt).clamp(lower, max_value);
    if (target - adjustment.value()).abs() > 0.01 {
        // set_value direto, como a seta ↑/↓: a sincronização do
        // contínuo atualiza a página atual a partir da rolagem.
        adjustment.set_value(target);
        inner_rc.borrow_mut().flip_since = None;
        extend(&controller, canvas_now(&controller));
        return gtk::glib::ControlFlow::Continue;
    }
    // No limite da rolagem: contínuo chegou ao fim do documento
    // (estende até onde dá e para); única/duas viram a página
    // depois da espera proporcional.
    let (layout_mode, page_index, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.layout_mode, state.page_index, state.page_count)
    };
    let Some(flip_page) = flip_target(layout_mode, page_index, page_count, velocity) else {
        extend(&controller, canvas_now(&controller));
        stop_inner(inner_rc, generation);
        return gtk::glib::ControlFlow::Break;
    };
    {
        let mut inner = inner_rc.borrow_mut();
        let since = *inner.flip_since.get_or_insert_with(Instant::now);
        if since.elapsed() < flip_interval(velocity, viewport_height) {
            return gtk::glib::ControlFlow::Continue;
        }
        inner.flip_since = Some(Instant::now());
    }
    controller.navigate_to(flip_page);
    // Página nova entra pelo começo (descendo) ou pelo fim
    // (subindo), para a rolagem continuar de onde a seleção está.
    let adjustment = controller.widgets.scrolled.vadjustment();
    let lower = adjustment.lower();
    let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
    adjustment.set_value(if velocity > 0.0 { lower } else { max_value });
    extend(&controller, canvas_now(&controller));
    gtk::glib::ControlFlow::Continue
}

fn stop_inner(inner_rc: &Rc<RefCell<Inner>>, generation: u64) {
    let mut inner = inner_rc.borrow_mut();
    if inner.generation == generation {
        inner.running = false;
        inner.flip_since = None;
        inner.last_tick = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{edge_velocity, flip_interval, flip_target, MAX_SPEED};
    use crate::viewer_state::LayoutMode;
    use std::time::Duration;

    #[test]
    fn inside_the_viewport_does_not_scroll() {
        // Meio da área e encostando na faixa sem entrar nela.
        assert_eq!(edge_velocity(400.0, 800.0), 0.0);
        assert_eq!(edge_velocity(28.0, 800.0), 0.0);
        assert_eq!(edge_velocity(772.0, 800.0), 0.0);
        assert_eq!(edge_velocity(f64::NAN, 800.0), 0.0);
        assert_eq!(edge_velocity(400.0, 0.0), 0.0);
    }

    #[test]
    fn bottom_edge_scrolls_down_proportionally_with_a_cap() {
        let at_edge = edge_velocity(800.0, 800.0);
        let beyond = edge_velocity(830.0, 800.0);
        let far_beyond = edge_velocity(2000.0, 800.0);
        assert!(at_edge > 0.0);
        assert!(beyond > at_edge, "mais longe da borda, mais rápido");
        assert_eq!(far_beyond, MAX_SPEED, "velocidade tem teto");
    }

    #[test]
    fn top_edge_scrolls_up_proportionally_with_a_cap() {
        let at_edge = edge_velocity(0.0, 800.0);
        let beyond = edge_velocity(-30.0, 800.0);
        assert!(at_edge < 0.0);
        assert!(beyond < at_edge);
        assert_eq!(edge_velocity(-2000.0, 800.0), -MAX_SPEED);
    }

    #[test]
    fn short_viewport_shrinks_the_edge_zone() {
        // Altura 80: faixa de 20, meio continua sem rolar.
        assert_eq!(edge_velocity(40.0, 80.0), 0.0);
        assert!(edge_velocity(80.0, 80.0) > 0.0);
        assert!(edge_velocity(0.0, 80.0) < 0.0);
    }

    #[test]
    fn flip_target_only_for_single_and_two_page() {
        assert_eq!(flip_target(LayoutMode::Continuous, 3, 10, 500.0), None);
        assert_eq!(flip_target(LayoutMode::SinglePage, 3, 10, 500.0), Some(4));
        assert_eq!(flip_target(LayoutMode::SinglePage, 3, 10, -500.0), Some(2));
        assert_eq!(flip_target(LayoutMode::SinglePage, 9, 10, 500.0), None);
        assert_eq!(flip_target(LayoutMode::SinglePage, 0, 10, -500.0), None);
        // Duas páginas vira a folha: [2,3] -> [4,5] e de volta.
        assert_eq!(flip_target(LayoutMode::TwoPage, 3, 10, 500.0), Some(4));
        assert_eq!(flip_target(LayoutMode::TwoPage, 2, 10, -500.0), Some(0));
        assert_eq!(flip_target(LayoutMode::TwoPage, 0, 10, -500.0), None);
        assert_eq!(flip_target(LayoutMode::TwoPage, 8, 10, 500.0), None);
        // Última folha sozinha (contagem ímpar) volta para a anterior.
        assert_eq!(flip_target(LayoutMode::TwoPage, 4, 5, -500.0), Some(2));
        assert_eq!(flip_target(LayoutMode::TwoPage, 4, 5, 500.0), None);
    }

    #[test]
    fn flip_interval_is_proportional_and_clamped() {
        // Rápido: piso; devagar: teto; no meio, proporcional.
        assert_eq!(flip_interval(1400.0, 300.0), Duration::from_millis(300));
        assert_eq!(flip_interval(100.0, 900.0), Duration::from_millis(1200));
        let middle = flip_interval(1000.0, 800.0);
        assert!(middle > Duration::from_millis(300));
        assert!(middle < Duration::from_millis(1200));
        // Direção não muda a espera.
        assert_eq!(flip_interval(-1000.0, 800.0), middle);
    }
}
