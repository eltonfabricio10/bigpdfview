//! Interação com a página: arrastar para selecionar texto,
//! Ctrl+C para copiar, links clicáveis com cursor e destaque.
//!
//! O arrasto não quebra rolagem (roda continua rolando), zoom
//! com prévia nem o clique de foco: clique sem arrastar segue
//! sendo clique (e segue link, se houver um embaixo). Arrastar
//! até a borda de cima/baixo rola sozinho e estende a seleção
//! junto (`selection_autoscroll`); Ctrl+arrastar (zoom na
//! região) não rola.

use crate::app::ViewerController;
use crate::i18n::{tr, trf};
use crate::page_ops::{LinkTarget, SelectedText};
use crate::selection::{canvas_point_in_dest, canvas_to_page_point, link_at, TextSelection};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Páginas na tela agora (para clique, links e informações).
pub(crate) fn visible_pages(controller: &ViewerController) -> Vec<i32> {
    let (layout_mode, page_index, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.layout_mode, state.page_index, state.page_count)
    };
    if page_count <= 0 {
        return Vec::new();
    }
    match layout_mode {
        crate::viewer_state::LayoutMode::Continuous => {
            let geometry = controller.continuous_geometry(controller.display_scale());
            let adjustment = controller.widgets.scrolled.vadjustment();
            match geometry.visible_range(adjustment.value(), adjustment.page_size()) {
                Some((first, last)) => (first..=last).collect(),
                None => vec![page_index],
            }
        }
        crate::viewer_state::LayoutMode::TwoPage => {
            controller.runtime.state.borrow().two_page_layout_pages()
        }
        crate::viewer_state::LayoutMode::SinglePage => vec![page_index],
    }
}

/// Página e ponto (pontos, origem em cima) sob um ponto do canvas.
/// O retângulo de destino usa o tamanho alocado do widget — o
/// mesmo que a pintura usa — e não o tamanho do conteúdo: com a
/// janela mais larga que a página, o conteúdo é menor que a área
/// alocada e o clique cairia deslocado do que a pessoa vê.
fn page_at_canvas(controller: &ViewerController, canvas: (f64, f64)) -> Option<(i32, (f64, f64))> {
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    for page_index in visible_pages(controller) {
        let dest = crate::page_paint::page_dest_rect(
            controller,
            page_index,
            controller.widgets.area.width(),
            controller.widgets.area.height(),
        )?;
        if canvas_point_in_dest(canvas, dest) {
            let page_size = crate::page_paint::unrotated_page_size(controller, page_index)?;
            return Some((
                page_index,
                canvas_to_page_point(canvas, dest, page_size, rotation, mirrored),
            ));
        }
    }
    None
}

/// Ponto da página a partir do canvas preso a uma página só
/// (arrasto que sai da página continua selecionando até a borda).
fn point_on_page(
    controller: &ViewerController,
    page_index: i32,
    canvas: (f64, f64),
) -> Option<(f64, f64)> {
    let dest = crate::page_paint::page_dest_rect(
        controller,
        page_index,
        controller.widgets.area.width(),
        controller.widgets.area.height(),
    )?;
    let page_size = crate::page_paint::unrotated_page_size(controller, page_index)?;
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    Some(canvas_to_page_point(
        canvas, dest, page_size, rotation, mirrored,
    ))
}

/// Página e ponto do arrasto, mesmo fora da página inicial:
/// dentro de uma página visível é ela; no vão entre páginas ou
/// além das visíveis, a página mais perto com o ponto preso à
/// borda — é o que deixa a seleção cruzar páginas no contínuo.
fn drag_target(controller: &ViewerController, canvas: (f64, f64)) -> Option<(i32, (f64, f64))> {
    if let Some(hit) = page_at_canvas(controller, canvas) {
        return Some(hit);
    }
    let mut best: Option<(f64, i32, (f64, f64))> = None;
    for page_index in visible_pages(controller) {
        let Some(dest) = crate::page_paint::page_dest_rect(
            controller,
            page_index,
            controller.widgets.area.width(),
            controller.widgets.area.height(),
        ) else {
            continue;
        };
        let dx = (dest.0 - canvas.0)
            .max(canvas.0 - (dest.0 + dest.2))
            .max(0.0);
        let dy = (dest.1 - canvas.1)
            .max(canvas.1 - (dest.1 + dest.3))
            .max(0.0);
        let distance = dx * dx + dy * dy;
        if best
            .as_ref()
            .is_none_or(|(best_distance, _, _)| distance < *best_distance)
        {
            if let Some(point) = point_on_page(controller, page_index, canvas) {
                best = Some((distance, page_index, point));
            }
        }
    }
    best.map(|(_, page_index, point)| (page_index, point))
}

/// Instala arrasto de seleção, clique em link e cursor/destaque
/// de link no widget da página desta aba.
pub(crate) fn install(controller: &Rc<ViewerController>) {
    let drag = gtk::GestureDrag::new();
    // Qualquer botão: esquerdo seleciona (ou pinta, no modo
    // pincel), direito apaga no modo pincel e fora dele é do
    // menu de contexto.
    drag.set_button(0);
    let drag_page: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let drag_start: Rc<Cell<(f64, f64)>> = Rc::new(Cell::new((0.0, 0.0)));
    // Ctrl+arrastar é zoom na região, não seleção de texto.
    let region_mode: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    // Arrastar até a borda rola sozinho estendendo a seleção.
    let autoscroll = crate::selection_autoscroll::SelectionAutoscroll::new();
    let extend: crate::selection_autoscroll::ExtendSelection =
        Rc::new(|controller: &ViewerController, canvas: (f64, f64)| {
            if let Some((end_page, point)) = drag_target(controller, canvas) {
                if let Some(selection) = &mut controller.runtime.daily.borrow_mut().selection {
                    selection.end_page_index = end_page;
                    selection.end = point;
                    selection.page_rects.clear();
                    selection.text = None;
                }
                controller.widgets.area.queue_draw();
            }
        });

    let begin_controller = Rc::downgrade(controller);
    let begin_page = drag_page.clone();
    let begin_start = drag_start.clone();
    let begin_region = region_mode.clone();
    let begin_autoscroll = autoscroll.clone();
    drag.connect_drag_begin(move |gesture, x, y| {
        let Some(controller) = begin_controller.upgrade() else {
            return;
        };
        begin_autoscroll.stop();
        begin_start.set((x, y));
        let state = gesture.current_event_state();
        begin_region.set(state.contains(gtk::gdk::ModifierType::CONTROL_MASK));
        let button = gesture.current_button();
        let brush_active = controller.runtime.daily.borrow().brush_active;
        // Direito fora do pincel é do menu de contexto; outros
        // botões não arrastam nada aqui.
        if button != 1 && !(button == 3 && brush_active && !begin_region.get()) {
            begin_page.set(None);
            return;
        }
        match page_at_canvas(&controller, (x, y)) {
            Some((page_index, point)) => {
                begin_page.set(Some(page_index));
                let path = controller.runtime.state.borrow().path.clone();
                let mut daily = controller.runtime.daily.borrow_mut();
                if begin_region.get() {
                    daily.region_drag = Some((page_index, point, point));
                } else {
                    daily.selection = Some(TextSelection::new(page_index, point));
                    daily.selection_path = path;
                    if brush_active {
                        // Pincel: esquerdo pinta, direito (ou
                        // Alt+esquerdo) apaga. A seleção interna
                        // é só o trecho arrastado até aqui.
                        daily.brush_stroke = Some(crate::text_highlight::BrushStroke {
                            erase: button == 3 || state.contains(gtk::gdk::ModifierType::ALT_MASK),
                            changed: false,
                            last_fetch: None,
                        });
                        daily.hover_link = None;
                    }
                }
            }
            None => begin_page.set(None),
        }
        controller.widgets.area.queue_draw();
    });

    let update_controller = Rc::downgrade(controller);
    let update_page = drag_page.clone();
    let update_start = drag_start.clone();
    let update_region = region_mode.clone();
    let update_autoscroll = autoscroll.clone();
    let update_extend = extend.clone();
    drag.connect_drag_update(move |_, offset_x, offset_y| {
        let Some(controller) = update_controller.upgrade() else {
            return;
        };
        let Some(page_index) = update_page.get() else {
            return;
        };
        let start = update_start.get();
        let canvas = (start.0 + offset_x, start.1 + offset_y);
        if update_region.get() {
            // Região fica numa página só: o ponto prende à borda.
            if let Some(point) = point_on_page(&controller, page_index, canvas) {
                if let Some((_, _, end)) = &mut controller.runtime.daily.borrow_mut().region_drag {
                    *end = point;
                }
                controller.widgets.area.queue_draw();
            }
            return;
        }
        update_extend(&controller, canvas);
        // Modo pincel: busca o texto do trecho arrastado até
        // aqui e pinta/apaga em tempo real, com freio para não
        // pedir o serviço a cada pixel.
        brush_fetch_if_moved(&controller);
        // Encostou na borda de cima/baixo: rola sozinho e a
        // seleção estende junto, mesmo com o mouse parado.
        update_autoscroll.pointer_moved(&controller, canvas, &update_extend);
    });

    let end_controller = Rc::downgrade(controller);
    let end_page = drag_page.clone();
    let end_start = drag_start.clone();
    let end_region = region_mode.clone();
    let end_autoscroll = autoscroll.clone();
    drag.connect_drag_end(move |_, offset_x, offset_y| {
        // Soltou: a rolagem automática para na hora.
        end_autoscroll.stop();
        let Some(controller) = end_controller.upgrade() else {
            return;
        };
        let start = end_start.get();
        let canvas = (start.0 + offset_x, start.1 + offset_y);
        if end_region.get() {
            end_region.set(false);
            end_page.set(None);
            let region = controller.runtime.daily.borrow_mut().region_drag.take();
            controller.widgets.area.queue_draw();
            if let Some((page_index, region_start, region_end)) = region {
                // Ctrl+clique (arrasto pequeno) volta à vista
                // anterior; região de verdade aproxima ali.
                if !crate::zoom_region::apply(&controller, page_index, region_start, region_end) {
                    crate::zoom_region::restore(&controller);
                }
            }
            return;
        }
        // Fim da pincelada: busca final do trecho inteiro (a
        // resposta grava e avisa). Clique sem arrastar vira um
        // trechinho ao redor do ponto, para marcar a palavra
        // clicada.
        let brush_erase = controller
            .runtime
            .daily
            .borrow()
            .brush_stroke
            .map(|stroke| stroke.erase);
        if let Some(erase) = brush_erase {
            if end_page.get().is_some() {
                {
                    let mut daily = controller.runtime.daily.borrow_mut();
                    if let Some(selection) = &mut daily.selection {
                        if selection.is_click() {
                            selection.start.0 = (selection.start.0 - 2.0).max(0.0);
                            selection.end.0 += 2.0;
                            selection.end.1 += 2.0;
                        }
                    }
                }
                fetch_selection_text(
                    &controller,
                    SelectionPurpose::Brush {
                        erase,
                        final_stroke: true,
                    },
                );
            } else {
                let path = controller.runtime.state.borrow().path.clone();
                if let Some(path) = path {
                    crate::text_highlight::finish_brush_stroke(&controller, &path, erase);
                }
            }
            end_page.set(None);
            return;
        }
        let selection = controller.runtime.daily.borrow().selection.clone();
        match (end_page.get(), selection) {
            (Some(page_index), Some(selection)) if selection.is_click() => {
                // Clique: link embaixo segue; senão limpa a seleção.
                controller.runtime.daily.borrow_mut().selection = None;
                controller.widgets.area.queue_draw();
                if let Some(note) = crate::note::note_at_canvas(&controller, canvas) {
                    // Clique no balão abre a anotação para ler,
                    // editar ou apagar.
                    crate::note::show_editor(
                        &controller,
                        canvas,
                        note.page_index,
                        (note.x, note.y),
                        Some(note),
                    );
                } else if let Some(target) =
                    link_target_at(&controller, page_index, selection.start)
                {
                    activate_link(&controller, target);
                }
            }
            (Some(_), Some(selection)) => {
                fetch_selection_text(&controller, SelectionPurpose::Highlight);
                if selection.spans_pages() {
                    controller.show_status(&trf(
                        "Text selected from pages {first} to {last}. Press Ctrl+C to copy.",
                        &[
                            (
                                "first",
                                (selection.page_index.min(selection.end_page_index) + 1)
                                    .to_string(),
                            ),
                            (
                                "last",
                                (selection.page_index.max(selection.end_page_index) + 1)
                                    .to_string(),
                            ),
                        ],
                    ));
                } else {
                    controller.show_status(&tr("Text selected. Press Ctrl+C to copy."));
                }
            }
            _ => {
                let _ = canvas;
            }
        }
        end_page.set(None);
    });
    // Arrasto cancelado pelo sistema (troca de janela, gesto
    // roubado): a rolagem automática também para.
    let cancel_autoscroll = autoscroll.clone();
    let cancel_controller = Rc::downgrade(controller);
    drag.connect_cancel(move |_, _| {
        cancel_autoscroll.stop();
        if let Some(controller) = cancel_controller.upgrade() {
            let mut daily = controller.runtime.daily.borrow_mut();
            if daily.brush_stroke.take().is_some() {
                daily.selection = None;
                daily.selection_path = None;
                drop(daily);
                controller.widgets.area.queue_draw();
            }
        }
    });
    controller.widgets.area.add_controller(drag);

    let motion = gtk::EventControllerMotion::new();
    let motion_controller = Rc::downgrade(controller);
    motion.connect_motion(move |_, x, y| {
        let Some(controller) = motion_controller.upgrade() else {
            return;
        };
        update_hover(&controller, (x, y));
    });
    let leave_controller = Rc::downgrade(controller);
    motion.connect_leave(move |_| {
        if let Some(controller) = leave_controller.upgrade() {
            if controller
                .runtime
                .daily
                .borrow_mut()
                .hover_link
                .take()
                .is_some()
            {
                controller.widgets.area.queue_draw();
            }
            if !controller.runtime.daily.borrow().brush_active {
                controller.widgets.area.set_cursor_from_name(None);
            }
            controller.widgets.area.set_tooltip_text(None);
        }
    });
    controller.widgets.area.add_controller(motion);
    // Clique direito: menu de contexto com as ações comuns.
    crate::context_menu::install(controller);
}

/// Durante a pincelada, pede o texto do trecho arrastado
/// quando o fim andou o bastante (ou trocou de página): a
/// resposta pinta/apaga na hora, como marca-texto de verdade.
fn brush_fetch_if_moved(controller: &Rc<ViewerController>) {
    let erase = {
        let mut daily = controller.runtime.daily.borrow_mut();
        let Some(selection) = &daily.selection else {
            return;
        };
        let end = (selection.end_page_index, selection.end);
        let is_click = selection.is_click();
        let Some(stroke) = &mut daily.brush_stroke else {
            return;
        };
        let moved = match stroke.last_fetch {
            None => !is_click,
            Some((page, point)) => {
                page != end.0
                    || (end.1 .0 - point.0).abs() >= 6.0
                    || (end.1 .1 - point.1).abs() >= 6.0
            }
        };
        if !moved {
            return;
        }
        stroke.last_fetch = Some(end);
        stroke.erase
    };
    fetch_selection_text(
        controller,
        SelectionPurpose::Brush {
            erase,
            final_stroke: false,
        },
    );
}

/// Página sob um ponto do canvas (menu de contexto: imprimir
/// é da página onde o clique foi, mesmo no contínuo com outra
/// página sendo a atual). Fora de qualquer página (vão entre
/// páginas, margem da área), `None`.
/// Página e ponto dela sob um ponto do canvas (anotação nova
/// nasce onde o clique foi).
pub(crate) fn page_point_at_canvas(
    controller: &ViewerController,
    canvas: (f64, f64),
) -> Option<(i32, (f64, f64))> {
    page_at_canvas(controller, canvas)
}

pub(crate) fn page_index_at_canvas(
    controller: &ViewerController,
    canvas: (f64, f64),
) -> Option<i32> {
    page_at_canvas(controller, canvas).map(|(page_index, _)| page_index)
}

/// Link sob um ponto do canvas (menu de contexto por demanda).
pub(crate) fn link_at_canvas(
    controller: &ViewerController,
    canvas: (f64, f64),
) -> Option<LinkTarget> {
    let (page_index, point) = page_at_canvas(controller, canvas)?;
    link_target_at(controller, page_index, point)
}

/// Copia o endereço de um link externo (menu de contexto).
pub(crate) fn copy_link_address(controller: &ViewerController, uri: &str) {
    controller.widgets.area.clipboard().set_text(uri);
    controller.show_status(&tr("Link address copied."));
    controller.show_toast(&tr("Link address copied."));
}

fn link_target_at(
    controller: &ViewerController,
    page_index: i32,
    point: (f64, f64),
) -> Option<LinkTarget> {
    let path = controller.runtime.state.borrow().path.clone()?;
    let daily = controller.runtime.daily.borrow();
    let links = daily.links_for(&path, page_index)?;
    link_at(links, point).map(|link| link.target.clone())
}

fn update_hover(controller: &ViewerController, canvas: (f64, f64)) {
    // Modo pincel: ponteiro é o pincel, sem cursor/destaque de
    // link por baixo.
    if controller.runtime.daily.borrow().brush_active {
        if controller
            .runtime
            .daily
            .borrow_mut()
            .hover_link
            .take()
            .is_some()
        {
            controller.widgets.area.queue_draw();
        }
        crate::text_highlight::set_brush_cursor(controller);
        controller.widgets.area.set_tooltip_text(None);
        return;
    }
    if let Some(note) = crate::note::note_at_canvas(controller, canvas) {
        controller
            .widgets
            .area
            .set_cursor_from_name(Some("pointer"));
        let preview: String = note.text.chars().take(120).collect();
        // Só quando muda: repôr o tooltip a cada movimento do
        // mouse reinicia o temporizador dele sem parar.
        if controller.widgets.area.tooltip_text().as_deref() != Some(preview.as_str()) {
            controller.widgets.area.set_tooltip_text(Some(&preview));
        }
        return;
    }
    let Some((page_index, point)) = page_at_canvas(controller, canvas) else {
        if controller
            .runtime
            .daily
            .borrow_mut()
            .hover_link
            .take()
            .is_some()
        {
            controller.widgets.area.queue_draw();
        }
        controller.widgets.area.set_cursor_from_name(None);
        controller.widgets.area.set_tooltip_text(None);
        return;
    };
    let path = controller.runtime.state.borrow().path.clone();
    let hover = path.as_ref().and_then(|path| {
        let daily = controller.runtime.daily.borrow();
        let links = daily.links_for(path, page_index)?;
        link_at(links, point).map(|link| (link.rect, link.target.clone()))
    });
    match hover {
        Some((rect, target)) => {
            let changed = controller.runtime.daily.borrow().hover_link != Some((page_index, rect));
            controller.runtime.daily.borrow_mut().hover_link = Some((page_index, rect));
            controller
                .widgets
                .area
                .set_cursor_from_name(Some("pointer"));
            let tooltip = match &target {
                LinkTarget::External(uri) => trf("Open address: {uri}", &[("uri", uri.clone())]),
                LinkTarget::Internal(page) => {
                    trf("Go to page {page}", &[("page", (page + 1).to_string())])
                }
            };
            controller.widgets.area.set_tooltip_text(Some(&tooltip));
            if changed {
                controller.widgets.area.queue_draw();
            }
        }
        None => {
            if controller
                .runtime
                .daily
                .borrow_mut()
                .hover_link
                .take()
                .is_some()
            {
                controller.widgets.area.queue_draw();
            }
            controller.widgets.area.set_cursor_from_name(Some("text"));
            controller.widgets.area.set_tooltip_text(None);
        }
    }
}

/// Segue um link: interno pula de página; externo mostra o
/// endereço e só abre (navegador/programa de e-mail) com o sim
/// da pessoa. Nada além de http/https/mailto chega aqui — o
/// filtro mora na leitura dos links (`page_ops`).
pub(crate) fn activate_link(controller: &Rc<ViewerController>, target: LinkTarget) {
    match target {
        LinkTarget::Internal(page_index) => {
            controller.navigate_to(page_index);
            controller.show_status(&trf(
                "Link to page {page}.",
                &[("page", (page_index + 1).to_string())],
            ));
        }
        LinkTarget::External(uri) => confirm_external_link(controller, uri),
    }
}

fn confirm_external_link(controller: &Rc<ViewerController>, uri: String) {
    use libadwaita::prelude::*;
    let dialog = libadwaita::AlertDialog::builder()
        .heading(tr("Open address?"))
        .body(trf("This link leads outside the document:\n\n{uri}\n\nOpen it in the browser (or e-mail program)?", &[("uri", uri.clone())]))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("open", &tr("Open address"));
    // Enter distraído não abre o navegador: padrão é Cancelar.
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak = Rc::downgrade(controller);
    dialog.connect_response(None, move |_, response| {
        if response != "open" {
            return;
        }
        // Diagnóstico opt-in (verificação sem abrir navegador de
        // verdade): registra o pedido de abertura num arquivo.
        if let Ok(log_path) = std::env::var("BIGPDFVIEW_DEBUG_URI_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let _ = writeln!(file, "{uri}");
            }
            if let Some(controller) = weak.upgrade() {
                controller.show_status(&trf(
                    "Open request recorded: {uri}",
                    &[("uri", uri.clone())],
                ));
            }
            return;
        }
        let launcher = gtk::UriLauncher::new(&uri);
        let weak = weak.clone();
        let parent = weak
            .upgrade()
            .map(|controller| controller.chrome.window.clone());
        launcher.launch(
            parent.as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                if let Err(error) = result {
                    if let Some(controller) = weak.upgrade() {
                        controller.show_error_dialog(
                            &tr("Could not open the address"),
                            &trf(
                                "The system could not open the address: {error}",
                                &[("error", error.to_string())],
                            ),
                        );
                    }
                }
            },
        );
    });
    dialog.present(Some(&controller.chrome.window));
}

/// Página apresentada (render novo ou cache): lê texto/perm/
/// links das páginas visíveis pelo serviço e atualiza o banner
/// de OCR. Sem repetir pedido já feito ou em andamento.
pub(crate) fn on_page_presented(controller: &Rc<ViewerController>) {
    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        return;
    };
    crate::ocr_ui::refresh_banner(controller);
    crate::ocr_ui::maybe_load_ocr_cache(controller);
    crate::text_highlight::ensure_loaded(controller);
    crate::note::ensure_loaded(controller);
    for page_index in visible_pages(controller) {
        let already = {
            let daily = controller.runtime.daily.borrow();
            daily.info_for(&path, page_index).is_some()
                || daily.info_requested.contains(&(path.clone(), page_index))
        };
        if already {
            continue;
        }
        controller
            .runtime
            .daily
            .borrow_mut()
            .mark_info_requested(path.clone(), page_index);
        let receiver_slot: crate::ui_dispatch::ReplyReceiver<crate::page_ops::PageTextInfo> =
            Rc::new(RefCell::new(None));
        let slot = receiver_slot.clone();
        let weak = Rc::downgrade(controller);
        let request_path = path.clone();
        let token = crate::ui_dispatch::register(Rc::new(move || {
            let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
            match result {
                Some(Ok(Ok(info))) => {
                    if let Some(controller) = weak.upgrade() {
                        let current = controller.runtime.state.borrow().path.clone();
                        {
                            let mut daily = controller.runtime.daily.borrow_mut();
                            daily
                                .info_requested
                                .remove(&(request_path.clone(), info.page_index));
                            if current.as_ref() == Some(&request_path) {
                                // Guardada por página, seja ela a
                                // atual ou a vizinha do contínuo:
                                // quando virar a atual, banner de
                                // OCR e permissão já estão aqui.
                                daily.store_links(
                                    request_path.clone(),
                                    info.page_index,
                                    info.links.clone(),
                                );
                                daily.store_info(request_path.clone(), info);
                            }
                        }
                        crate::ocr_ui::refresh_banner(&controller);
                        crate::ocr_ui::maybe_load_ocr_cache(&controller);
                        crate::text_highlight::ensure_loaded(&controller);
                        crate::note::ensure_loaded(&controller);
                        controller.widgets.area.queue_draw();
                    }
                    false
                }
                Some(Ok(Err(_))) | Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                    if let Some(controller) = weak.upgrade() {
                        controller
                            .runtime
                            .daily
                            .borrow_mut()
                            .info_requested
                            .remove(&(request_path.clone(), page_index));
                    }
                    false
                }
                _ => true,
            }
        }));
        let rx = controller.services.poppler.page_text_info(
            controller.runtime.id,
            path.clone(),
            page_index,
            crate::ui_dispatch::wake_fn(token),
        );
        *receiver_slot.borrow_mut() = Some(rx);
    }
}

/// Selecionar tudo do documento (menu Seleção / Ctrl+A, como
/// em todo programa): primeira à última página. O texto é
/// buscado página a página pelo serviço, fora da thread da
/// tela, com progresso na barra de estado; copiar, imprimir
/// seleção e ler em voz alta esperam a mesma busca, sem
/// varrer o documento de novo.
pub(crate) fn select_all_document(controller: &Rc<ViewerController>) {
    let (path, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_count)
    };
    let Some(path) = path else {
        controller.show_toast(&tr("Open a PDF before selecting text."));
        return;
    };
    if page_count <= 0 {
        controller.show_toast(&tr("The page is still loading. Try again in a moment."));
        return;
    }
    if copy_denied_known(controller, &path) {
        show_copy_denied(controller);
        return;
    }
    let last_page = page_count - 1;
    let end =
        crate::page_paint::unrotated_page_size(controller, last_page).unwrap_or((612.0, 792.0));
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        daily.selection = Some(TextSelection {
            page_index: 0,
            start: (0.0, 0.0),
            end_page_index: last_page,
            end,
            page_rects: Vec::new(),
            text: None,
            whole_page: false,
            whole_document: true,
        });
        daily.selection_path = Some(path);
    }
    controller.widgets.area.queue_draw();
    controller.show_status(&tr("Whole document selected. Press Ctrl+C to copy."));
    fetch_selection_text(controller, SelectionPurpose::Highlight);
}

/// Selecionar tudo da página (clique direito, na página onde o
/// clique foi): só ela, sem arrastar o documento inteiro.
pub(crate) fn select_all_page(controller: &Rc<ViewerController>, page_index: i32) {
    let path = controller.runtime.state.borrow().path.clone();
    let Some(path) = path else {
        controller.show_toast(&tr("Open a PDF before selecting text."));
        return;
    };
    if copy_denied_known(controller, &path) {
        show_copy_denied(controller);
        return;
    }
    let Some((width, height)) = crate::page_paint::unrotated_page_size(controller, page_index)
    else {
        controller.show_toast(&tr("The page is still loading. Try again in a moment."));
        return;
    };
    {
        let mut daily = controller.runtime.daily.borrow_mut();
        daily.selection = Some(TextSelection {
            page_index,
            start: (0.0, 0.0),
            end_page_index: page_index,
            end: (width, height),
            page_rects: Vec::new(),
            text: None,
            whole_page: true,
            whole_document: false,
        });
        daily.selection_path = Some(path);
    }
    controller.widgets.area.queue_draw();
    fetch_selection_text(controller, SelectionPurpose::Highlight);
    controller.show_status(&tr("Whole page selected. Press Ctrl+C to copy."));
}

/// Copiar a seleção (Ctrl+C / menu): texto já extraído vai direto;
/// senão busca pelo serviço e copia quando chegar. Página com OCR
/// copia o reconhecido mesclado ao texto próprio (página mista:
/// cabeçalho + corpo). Permissão negada avisa e não copia.
pub(crate) fn copy_selection(controller: &Rc<ViewerController>) {
    let (path, selection) = {
        let daily = controller.runtime.daily.borrow();
        (daily.selection_path.clone(), daily.selection.clone())
    };
    let (Some(path), Some(selection)) = (path, selection) else {
        controller.show_toast(&tr(
            "Select a piece of text first: drag the mouse over the page.",
        ));
        return;
    };
    if copy_denied_known(controller, &path) {
        show_copy_denied(controller);
        return;
    }
    if let Some(text) = &selection.text {
        put_on_clipboard(controller, text);
        return;
    }
    fetch_selection_text(controller, SelectionPurpose::Copy);
}

fn copy_denied_known(controller: &ViewerController, path: &Path) -> bool {
    controller.runtime.daily.borrow().copy_denied(path) == Some(true)
}

/// Aviso único de cópia proibida, igual em copiar, OCR, extrair
/// páginas e salvar imagem (respeitar sempre a permissão do PDF).
pub(crate) fn show_copy_denied(controller: &ViewerController) {
    controller.show_error_dialog(
        &tr("Copying is not allowed in this PDF"),
        &crate::page_ops::copy_denied_message(),
    );
    controller.show_status(&tr(
        "Copying is not allowed in this PDF (author protection).",
    ));
}

/// Portão de permissão para OCR, extrair páginas e salvar imagem:
/// só roda `action` com a permissão de cópia conferida no serviço.
/// Informação já lida responde na hora; sem ela, pede ao serviço e
/// espera a resposta — nunca presume permitido (a janela entre
/// apresentar a página e a resposta não pode virar desvio), e
/// falha ao conferir bloqueia com aviso, sem fingir.
pub(crate) fn with_copy_permission(
    controller: &Rc<ViewerController>,
    path: PathBuf,
    page_index: i32,
    action: impl FnOnce(&Rc<ViewerController>) + 'static,
) {
    // Empréstimo solto antes de agir: a ação mexe no estado.
    let denied = controller.runtime.daily.borrow().copy_denied(&path);
    match denied {
        Some(true) => {
            show_copy_denied(controller);
            return;
        }
        Some(false) => {
            action(controller);
            return;
        }
        None => {}
    }
    controller.show_status(&tr("Checking the document permission…"));
    let action = RefCell::new(Some(action));
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<crate::page_ops::PageTextInfo> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let request_path = path.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(info))) => {
                if let Some(controller) = weak.upgrade() {
                    let allowed = info.copy_allowed;
                    {
                        let mut daily = controller.runtime.daily.borrow_mut();
                        daily.store_links(
                            request_path.clone(),
                            info.page_index,
                            info.links.clone(),
                        );
                        daily.store_info(request_path.clone(), info);
                    }
                    if allowed {
                        if let Some(action) = action.borrow_mut().take() {
                            action(&controller);
                        }
                    } else {
                        show_copy_denied(&controller);
                    }
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not check the permission"),
                        &trf("Could not check whether this PDF allows copying, so nothing was done: {error}. Try again in a moment.", &[("error", error.to_string())]),
                    );
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_error_dialog(
                        &tr("Could not check the permission"),
                        &tr("Could not check whether this PDF allows copying, so nothing was done. Try again in a moment."),
                    );
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.page_text_info(
        controller.runtime.id,
        path,
        page_index,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

/// Texto reconhecido que entra nesta seleção, quando a página tem
/// OCR e o texto próprio não basta (só-imagem ou mista). Página
/// digital com texto de verdade copia só do Poppler, como antes.
/// Devolve texto e caixas das palavras cobertas pelo trecho.
fn ocr_selection_part(
    controller: &ViewerController,
    path: &Path,
    page_index: i32,
    start: (f64, f64),
    end: (f64, f64),
    whole_page: bool,
) -> Option<(String, Vec<crate::page_ops::PageRect>)> {
    let daily = controller.runtime.daily.borrow();
    let ocr = daily.ocr_for(path, page_index)?;
    if ocr.is_empty() {
        return None;
    }
    let own_text_suffices = daily
        .info_for(path, page_index)
        .is_some_and(|info| info.has_text && !info.needs_ocr);
    if own_text_suffices {
        return None;
    }
    if whole_page {
        let rects = ocr.words.iter().map(|word| word.rect).collect();
        return Some((ocr.text.clone(), rects));
    }
    let rect = (
        start.0.min(end.0),
        start.1.min(end.1),
        (end.0 - start.0).abs(),
        (end.1 - start.1).abs(),
    );
    Some((ocr.text_in_rect(rect), ocr.word_rects_in_rect(rect)))
}

fn put_on_clipboard(controller: &ViewerController, text: &str) {
    if text.trim().is_empty() {
        // Cópia vazia nunca apaga o que estava na área de
        // transferência dizendo que copiou.
        controller.show_toast(&tr("No text in that selection to copy."));
        return;
    }
    controller.widgets.area.clipboard().set_text(text);
    controller.show_status(&tr("Text copied. Paste it anywhere with Ctrl+V."));
    controller.show_toast(&tr("Text copied."));
}

/// Busca o texto da seleção pelo serviço, página a página em
/// ordem do documento (seleção que cruza páginas copia o trecho
/// inteiro); guarda texto/destaques e, se pedido, copia ao chegar.
/// Havendo OCR numa página, o texto próprio e o reconhecido são
/// mesclados nela (página mista copia cabeçalho + corpo).
/// Para que o texto da seleção está sendo buscado: só destacar,
/// copiar ou imprimir o trecho. O caminho de
/// busca e a permissão são os mesmos para todos.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum SelectionPurpose {
    Highlight,
    Copy,
    Print,
    Speak,
    /// Marcar/desmarcar o trecho na tela (marca-texto local).
    Mark(crate::text_highlight::HighlightColor),
    /// Pincelada do modo pincel: pintar ou apagar o trecho
    /// arrastado; `final_stroke` grava e avisa no fim.
    Brush {
        erase: bool,
        final_stroke: bool,
    },
}

/// Códigos dos propósitos que podem esperar uma busca grande
/// já em andamento (guardados no estado da aba).
fn purpose_code(purpose: SelectionPurpose) -> Option<u8> {
    match purpose {
        SelectionPurpose::Highlight => Some(0),
        SelectionPurpose::Copy => Some(1),
        SelectionPurpose::Print => Some(2),
        SelectionPurpose::Speak => Some(3),
        SelectionPurpose::Mark(_) | SelectionPurpose::Brush { .. } => None,
    }
}

fn purpose_from_code(code: u8) -> Option<SelectionPurpose> {
    match code {
        0 => Some(SelectionPurpose::Highlight),
        1 => Some(SelectionPurpose::Copy),
        2 => Some(SelectionPurpose::Print),
        3 => Some(SelectionPurpose::Speak),
        _ => None,
    }
}

fn fetch_mark(path: &Path, selection: &TextSelection) -> crate::daily_state::SelectionFetchMark {
    crate::daily_state::SelectionFetchMark {
        path: path.to_path_buf(),
        page_index: selection.page_index,
        end_page_index: selection.end_page_index,
        start: (selection.start.0.to_bits(), selection.start.1.to_bits()),
        end: (selection.end.0.to_bits(), selection.end.1.to_bits()),
        pending: Vec::new(),
    }
}

/// A seleção atual ainda é a mesma desta busca? Trocar de
/// seleção no meio de uma varredura grande cancela o resto:
/// ninguém espera texto que já não está selecionado.
fn fetch_still_current(
    controller: &ViewerController,
    path: &PathBuf,
    selection: &TextSelection,
) -> bool {
    let daily = controller.runtime.daily.borrow();
    daily.selection_path.as_ref() == Some(path)
        && daily.selection.as_ref().is_some_and(|current| {
            current.page_index == selection.page_index
                && current.end_page_index == selection.end_page_index
                && current.start == selection.start
                && current.end == selection.end
                && current.whole_document == selection.whole_document
        })
}

fn clear_fetch_mark(controller: &ViewerController, mark: &crate::daily_state::SelectionFetchMark) {
    let mut daily = controller.runtime.daily.borrow_mut();
    if daily.selection_fetch.as_ref().is_some_and(|current| {
        current.path == mark.path
            && current.page_index == mark.page_index
            && current.end_page_index == mark.end_page_index
            && current.start == mark.start
            && current.end == mark.end
    }) {
        daily.selection_fetch = None;
    }
}

pub(crate) fn fetch_selection_text(controller: &Rc<ViewerController>, purpose: SelectionPurpose) {
    let (path, selection) = {
        let daily = controller.runtime.daily.borrow();
        (daily.selection_path.clone(), daily.selection.clone())
    };
    let (Some(path), Some(selection)) = (path, selection) else {
        return;
    };
    if copy_denied_known(controller, &path) {
        if purpose != SelectionPurpose::Highlight {
            show_copy_denied(controller);
        }
        if matches!(purpose, SelectionPurpose::Brush { .. }) {
            crate::text_highlight::deactivate_brush(controller);
        }
        return;
    }
    let segments =
        selection.segments(|page| crate::page_paint::unrotated_page_size(controller, page));
    // Busca grande (documento inteiro) já rodando para esta
    // mesma seleção: o propósito novo espera ela terminar em
    // vez de varrer centenas de páginas outra vez em paralelo.
    let large = segments.len() > 8;
    if large {
        if let Some(code) = purpose_code(purpose) {
            let mark = fetch_mark(&path, &selection);
            let mut daily = controller.runtime.daily.borrow_mut();
            match &mut daily.selection_fetch {
                Some(current)
                    if current.path == mark.path
                        && current.page_index == mark.page_index
                        && current.end_page_index == mark.end_page_index
                        && current.start == mark.start
                        && current.end == mark.end =>
                {
                    if code != 0 && !current.pending.contains(&code) {
                        current.pending.push(code);
                    }
                    drop(daily);
                    controller.show_status(&tr(
                        "Reading the selected text… it will be ready in a moment.",
                    ));
                    return;
                }
                _ => {
                    daily.selection_fetch = Some(mark);
                }
            }
        }
    }
    let state = Rc::new(RefCell::new(FetchState {
        path,
        selection,
        segments,
        next: 0,
        texts: Vec::new(),
        page_rects: Vec::new(),
        purpose,
    }));
    fetch_next_segment(controller, state);
}

struct FetchState {
    path: PathBuf,
    selection: TextSelection,
    segments: Vec<crate::selection::SelectionSegment>,
    next: usize,
    texts: Vec<String>,
    page_rects: Vec<(i32, crate::page_ops::PageRect)>,
    purpose: SelectionPurpose,
}

fn fetch_next_segment(controller: &Rc<ViewerController>, state_rc: Rc<RefCell<FetchState>>) {
    let (path, selection, segment, purpose) = {
        let state = state_rc.borrow();
        if state.next >= state.segments.len() {
            drop(state);
            finish_fetch(controller, &state_rc);
            return;
        }
        (
            state.path.clone(),
            state.selection.clone(),
            state.segments[state.next],
            state.purpose,
        )
    };
    // Seleção trocada no meio: para a varredura aqui, sem
    // gastar o serviço com texto que ninguém mais espera.
    if state_rc.borrow().segments.len() > 8 && !fetch_still_current(controller, &path, &selection) {
        clear_fetch_mark(controller, &fetch_mark(&path, &selection));
        return;
    }
    let (page_index, start, end) = segment;
    let total = state_rc.borrow().segments.len();
    if total > 8 && (page_index % 16 == 0 || state_rc.borrow().next + 1 == total) {
        controller.show_status(&trf(
            "Reading the selected text… page {page} of {total}",
            &[
                ("page", (state_rc.borrow().next + 1).to_string()),
                ("total", total.to_string()),
            ],
        ));
    }
    // Página inteira de verdade: selecionar tudo do documento
    // (todas) ou da página (ela). O serviço usa o tamanho real
    // da página e o OCR entra inteiro, sem corte por tabela.
    let whole_page =
        selection.whole_document || (selection.whole_page && page_index == selection.page_index);
    let ocr_part = ocr_selection_part(controller, &path, page_index, start, end, whole_page);
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<SelectedText> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let ocr_part = RefCell::new(ocr_part);
    let state = state_rc.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        // Mescla o segmento e segue para a próxima página; erro
        // sem OCR para com aviso — nunca copia parcial em silêncio.
        let advance = |controller: &Rc<ViewerController>,
                       own_text: &str,
                       own_rects: Vec<crate::page_ops::PageRect>| {
            let (text, rects) = match ocr_part.borrow_mut().take() {
                Some((ocr_text, ocr_rects)) => {
                    let mut rects = own_rects;
                    rects.extend(ocr_rects);
                    (crate::ocr::merge_copy_text(own_text, &ocr_text), rects)
                }
                None => (own_text.to_string(), own_rects),
            };
            {
                let mut state = state.borrow_mut();
                if !text.trim().is_empty() {
                    state.texts.push(text);
                }
                state
                    .page_rects
                    .extend(rects.into_iter().map(|rect| (page_index, rect)));
                state.next += 1;
            }
            fetch_next_segment(controller, state.clone());
        };
        match result {
            Some(Ok(Ok(SelectedText::Text { text, rects }))) => {
                if let Some(controller) = weak.upgrade() {
                    advance(&controller, &text, rects);
                }
                false
            }
            Some(Ok(Ok(SelectedText::Empty))) => {
                if let Some(controller) = weak.upgrade() {
                    advance(&controller, "", Vec::new());
                }
                false
            }
            Some(Ok(Ok(SelectedText::CopyDenied))) => {
                if let Some(controller) = weak.upgrade() {
                    // Sem seleção de mentira: proibido apaga o
                    // destaque e para a varredura.
                    {
                        let mut daily = controller.runtime.daily.borrow_mut();
                        daily.selection = None;
                        daily.selection_path = None;
                        daily.selection_fetch = None;
                    }
                    controller.widgets.area.queue_draw();
                    show_copy_denied(&controller);
                    if matches!(purpose, SelectionPurpose::Brush { .. }) {
                        crate::text_highlight::deactivate_brush(&controller);
                    }
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    if ocr_part.borrow().is_none()
                        && !matches!(purpose, SelectionPurpose::Brush { .. })
                    {
                        let mark = {
                            let state = state.borrow();
                            fetch_mark(&state.path, &state.selection)
                        };
                        clear_fetch_mark(&controller, &mark);
                    }
                    if ocr_part.borrow().is_some() {
                        advance(&controller, "", Vec::new());
                    } else if let SelectionPurpose::Brush {
                        erase,
                        final_stroke: true,
                    } = purpose
                    {
                        let path = state.borrow().path.clone();
                        crate::text_highlight::finish_brush_stroke(&controller, &path, erase);
                    } else if matches!(purpose, SelectionPurpose::Brush { .. }) {
                        // Pedaço da pincelada falhou: o fim do
                        // arrasto busca de novo, sem toast no meio.
                    } else if purpose == SelectionPurpose::Copy {
                        controller.show_toast(&trf(
                            "Could not copy the text: {error}",
                            &[("error", error.to_string())],
                        ));
                    } else if purpose != SelectionPurpose::Highlight {
                        controller.show_toast(&trf(
                            "Could not read the selected text: {error}",
                            &[("error", error.to_string())],
                        ));
                    }
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    if ocr_part.borrow().is_none()
                        && !matches!(purpose, SelectionPurpose::Brush { .. })
                    {
                        let mark = {
                            let state = state.borrow();
                            fetch_mark(&state.path, &state.selection)
                        };
                        clear_fetch_mark(&controller, &mark);
                    }
                    if ocr_part.borrow().is_some() {
                        advance(&controller, "", Vec::new());
                    } else if let SelectionPurpose::Brush {
                        erase,
                        final_stroke: true,
                    } = purpose
                    {
                        let path = state.borrow().path.clone();
                        crate::text_highlight::finish_brush_stroke(&controller, &path, erase);
                    } else if matches!(purpose, SelectionPurpose::Brush { .. }) {
                    } else if purpose == SelectionPurpose::Copy {
                        controller.show_toast(&tr(
                            "Could not copy the text right now. Try again in a moment.",
                        ));
                    } else if purpose != SelectionPurpose::Highlight {
                        controller.show_toast(&tr(
                            "Could not read the selected text right now. Try again in a moment.",
                        ));
                    }
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.selected_text(
        controller.runtime.id,
        path,
        page_index,
        start,
        end,
        whole_page,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

fn finish_fetch(controller: &Rc<ViewerController>, state: &Rc<RefCell<FetchState>>) {
    let (path, selection, text, page_rects, purpose) = {
        let state = state.borrow();
        (
            state.path.clone(),
            state.selection.clone(),
            state.texts.join("\n"),
            state.page_rects.clone(),
            state.purpose,
        )
    };
    // Pincelada aplica os retângulos mesmo se o texto vier
    // vazio (espaço, palavra do OCR): quem decide é a marca.
    if let SelectionPurpose::Brush {
        erase,
        final_stroke,
    } = purpose
    {
        crate::text_highlight::apply_brush(
            controller,
            &path,
            &page_rects,
            crate::text_highlight::current_color(),
            erase,
            final_stroke,
        );
        return;
    }
    // Propósitos que esperaram esta busca grande (Ctrl+C,
    // imprimir, voz no meio da varredura) rodam agora, com o
    // texto já guardado, sem varrer de novo.
    let pending: Vec<u8> = {
        let mut daily = controller.runtime.daily.borrow_mut();
        let mark = fetch_mark(&path, &selection);
        match &daily.selection_fetch {
            Some(current)
                if current.path == mark.path
                    && current.page_index == mark.page_index
                    && current.end_page_index == mark.end_page_index
                    && current.start == mark.start
                    && current.end == mark.end =>
            {
                let pending = current.pending.clone();
                daily.selection_fetch = None;
                pending
            }
            _ => Vec::new(),
        }
    };
    if text.trim().is_empty() {
        if purpose == SelectionPurpose::Copy || pending.contains(&1) {
            controller.show_toast(&tr(
                "No text in that selection. Drag over the words you want to copy.",
            ));
        } else if purpose == SelectionPurpose::Print || pending.contains(&2) {
            controller.show_toast(&tr("No text in that selection to print."));
        } else if purpose == SelectionPurpose::Speak || pending.contains(&3) {
            controller.show_toast(&tr("No text in that selection to read aloud."));
        } else if matches!(purpose, SelectionPurpose::Mark(_)) {
            controller.show_toast(&tr("No text in that selection to mark."));
        } else {
            controller.show_status(&tr(
                "No text in that selection. If the page is scanned, use text recognition.",
            ));
        }
        return;
    }
    store_selection_text(
        controller,
        &path,
        &selection,
        text.clone(),
        page_rects.clone(),
    );
    match purpose {
        SelectionPurpose::Copy => copy_selection(controller),
        SelectionPurpose::Print => {
            crate::print_selection::print_text(controller, &path, &text);
        }
        SelectionPurpose::Speak => {
            crate::speech::speak(controller, &text);
        }
        SelectionPurpose::Mark(color) => {
            crate::text_highlight::apply_toggle(controller, &path, &page_rects, color);
        }
        SelectionPurpose::Highlight => {
            if selection.whole_document && pending.is_empty() {
                controller.show_status(&tr("Whole document selected. Press Ctrl+C to copy."));
            }
        }
        // Pincelada já aplicada acima, antes do texto vazio.
        SelectionPurpose::Brush { .. } => {}
    }
    for code in pending {
        match purpose_from_code(code) {
            Some(SelectionPurpose::Copy) => copy_selection(controller),
            Some(SelectionPurpose::Print) => {
                crate::print_selection::print_text(controller, &path, &text);
            }
            Some(SelectionPurpose::Speak) => {
                crate::speech::speak(controller, &text);
            }
            _ => {}
        }
    }
}

/// Guarda texto/destaques só se a seleção ainda for a mesma
/// (a pessoa pode ter arrastado de novo enquanto buscava).
fn store_selection_text(
    controller: &ViewerController,
    path: &PathBuf,
    requested: &TextSelection,
    text: String,
    page_rects: Vec<(i32, crate::page_ops::PageRect)>,
) {
    let mut daily = controller.runtime.daily.borrow_mut();
    if daily.selection_path.as_ref() != Some(path) {
        return;
    }
    if let Some(selection) = &mut daily.selection {
        if selection.page_index == requested.page_index
            && selection.end_page_index == requested.end_page_index
            && selection.start == requested.start
            && selection.end == requested.end
        {
            selection.text = Some(text);
            if !page_rects.is_empty() {
                selection.page_rects = page_rects;
            }
            drop(daily);
            controller.widgets.area.queue_draw();
        }
    }
}
