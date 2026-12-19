//! Interação com a página: arrastar para selecionar texto,
//! Ctrl+C para copiar, links clicáveis com cursor e destaque.
//!
//! O arrasto não quebra rolagem (roda continua rolando), zoom
//! com prévia nem o clique de foco: clique sem arrastar segue
//! sendo clique (e segue link, se houver um embaixo).

use crate::app::ViewerController;
use crate::page_ops::{LinkTarget, SelectedText};
use crate::selection::{canvas_point_in_dest, canvas_to_page_point, link_at, TextSelection};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

/// Páginas na tela agora (para clique, links e informações).
pub(crate) fn visible_pages(controller: &ViewerController) -> Vec<i32> {
    let (layout_mode, page_index, page_count) = {
        let state = controller.state.borrow();
        (state.layout_mode, state.page_index, state.page_count)
    };
    if page_count <= 0 {
        return Vec::new();
    }
    match layout_mode {
        crate::viewer_state::LayoutMode::Continuous => {
            let geometry = controller.continuous_geometry(controller.display_scale());
            let adjustment = controller.scrolled.vadjustment();
            match geometry.visible_range(adjustment.value(), adjustment.page_size()) {
                Some((first, last)) => (first..=last).collect(),
                None => vec![page_index],
            }
        }
        crate::viewer_state::LayoutMode::TwoPage => {
            controller.state.borrow().two_page_layout_pages()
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
    let rotation = controller.state.borrow().rotation;
    for page_index in visible_pages(controller) {
        let dest = crate::page_paint::page_dest_rect(
            controller,
            page_index,
            controller.area.width(),
            controller.area.height(),
        )?;
        if canvas_point_in_dest(canvas, dest) {
            let page_size = crate::page_paint::unrotated_page_size(controller, page_index)?;
            return Some((
                page_index,
                canvas_to_page_point(canvas, dest, page_size, rotation),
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
        controller.area.width(),
        controller.area.height(),
    )?;
    let page_size = crate::page_paint::unrotated_page_size(controller, page_index)?;
    let rotation = controller.state.borrow().rotation;
    Some(canvas_to_page_point(canvas, dest, page_size, rotation))
}

/// Instala arrasto de seleção, clique em link e cursor/destaque
/// de link no widget da página desta aba.
pub(crate) fn install(controller: &Rc<ViewerController>) {
    let drag = gtk::GestureDrag::new();
    drag.set_button(1);
    let drag_page: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let drag_start: Rc<Cell<(f64, f64)>> = Rc::new(Cell::new((0.0, 0.0)));

    let begin_controller = Rc::downgrade(controller);
    let begin_page = drag_page.clone();
    let begin_start = drag_start.clone();
    drag.connect_drag_begin(move |_, x, y| {
        let Some(controller) = begin_controller.upgrade() else {
            return;
        };
        begin_start.set((x, y));
        match page_at_canvas(&controller, (x, y)) {
            Some((page_index, point)) => {
                begin_page.set(Some(page_index));
                let path = controller.state.borrow().path.clone();
                let mut daily = controller.daily.borrow_mut();
                daily.selection = Some(TextSelection::new(page_index, point));
                daily.selection_path = path;
            }
            None => begin_page.set(None),
        }
        controller.area.queue_draw();
    });

    let update_controller = Rc::downgrade(controller);
    let update_page = drag_page.clone();
    let update_start = drag_start.clone();
    drag.connect_drag_update(move |_, offset_x, offset_y| {
        let Some(controller) = update_controller.upgrade() else {
            return;
        };
        let Some(page_index) = update_page.get() else {
            return;
        };
        let start = update_start.get();
        let canvas = (start.0 + offset_x, start.1 + offset_y);
        if let Some(point) = point_on_page(&controller, page_index, canvas) {
            if let Some(selection) = &mut controller.daily.borrow_mut().selection {
                if selection.page_index == page_index {
                    selection.end = point;
                    selection.rects.clear();
                    selection.text = None;
                }
            }
            controller.area.queue_draw();
        }
    });

    let end_controller = Rc::downgrade(controller);
    let end_page = drag_page.clone();
    let end_start = drag_start.clone();
    drag.connect_drag_end(move |_, offset_x, offset_y| {
        let Some(controller) = end_controller.upgrade() else {
            return;
        };
        let start = end_start.get();
        let canvas = (start.0 + offset_x, start.1 + offset_y);
        let selection = controller.daily.borrow().selection.clone();
        match (end_page.get(), selection) {
            (Some(page_index), Some(selection)) if selection.is_click() => {
                // Clique: link embaixo segue; senão limpa a seleção.
                controller.daily.borrow_mut().selection = None;
                controller.area.queue_draw();
                if let Some(target) = link_target_at(&controller, page_index, selection.start) {
                    activate_link(&controller, target);
                }
            }
            (Some(_), Some(_)) => {
                fetch_selected_text(&controller, false);
                controller.show_status("Texto selecionado. Pressione Ctrl+C para copiar.");
            }
            _ => {
                let _ = canvas;
            }
        }
        end_page.set(None);
    });
    controller.area.add_controller(drag);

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
            if controller.daily.borrow_mut().hover_link.take().is_some() {
                controller.area.queue_draw();
            }
            controller.area.set_cursor_from_name(None);
            controller.area.set_tooltip_text(None);
        }
    });
    controller.area.add_controller(motion);
}

fn link_target_at(
    controller: &ViewerController,
    page_index: i32,
    point: (f64, f64),
) -> Option<LinkTarget> {
    let path = controller.state.borrow().path.clone()?;
    let daily = controller.daily.borrow();
    let links = daily.links_for(&path, page_index)?;
    link_at(links, point).map(|link| link.target.clone())
}

fn update_hover(controller: &ViewerController, canvas: (f64, f64)) {
    let Some((page_index, point)) = page_at_canvas(controller, canvas) else {
        if controller.daily.borrow_mut().hover_link.take().is_some() {
            controller.area.queue_draw();
        }
        controller.area.set_cursor_from_name(None);
        controller.area.set_tooltip_text(None);
        return;
    };
    let path = controller.state.borrow().path.clone();
    let hover = path.as_ref().and_then(|path| {
        let daily = controller.daily.borrow();
        let links = daily.links_for(path, page_index)?;
        link_at(links, point).map(|link| (link.rect, link.target.clone()))
    });
    match hover {
        Some((rect, target)) => {
            let changed = controller.daily.borrow().hover_link != Some((page_index, rect));
            controller.daily.borrow_mut().hover_link = Some((page_index, rect));
            controller.area.set_cursor_from_name(Some("pointer"));
            let tooltip = match &target {
                LinkTarget::External(uri) => format!("Abrir endereço: {uri}"),
                LinkTarget::Internal(page) => format!("Ir para a página {}", page + 1),
            };
            controller.area.set_tooltip_text(Some(&tooltip));
            if changed {
                controller.area.queue_draw();
            }
        }
        None => {
            if controller.daily.borrow_mut().hover_link.take().is_some() {
                controller.area.queue_draw();
            }
            controller.area.set_cursor_from_name(Some("text"));
            controller.area.set_tooltip_text(None);
        }
    }
}

/// Segue um link: interno pula de página; externo mostra o
/// endereço e só abre (navegador/programa de e-mail) com o sim
/// da pessoa. Nada além de http/https/mailto chega aqui — o
/// filtro mora na leitura dos links (`page_ops`).
fn activate_link(controller: &Rc<ViewerController>, target: LinkTarget) {
    match target {
        LinkTarget::Internal(page_index) => {
            controller.navigate_to(page_index);
            controller.show_status(&format!("Link interno: página {}.", page_index + 1));
        }
        LinkTarget::External(uri) => confirm_external_link(controller, uri),
    }
}

fn confirm_external_link(controller: &Rc<ViewerController>, uri: String) {
    use libadwaita::prelude::*;
    let dialog = libadwaita::AlertDialog::builder()
        .heading("Abrir endereço externo?")
        .body(format!(
            "Este link leva para fora do documento:\n\n{uri}\n\nAbrir no navegador (ou programa de e-mail)?"
        ))
        .build();
    dialog.add_response("cancel", "Cancelar");
    dialog.add_response("open", "Abrir endereço");
    dialog.set_default_response(Some("open"));
    dialog.set_close_response("cancel");
    let weak = Rc::downgrade(controller);
    dialog.connect_response(None, move |_, response| {
        if response != "open" {
            return;
        }
        // Diagnóstico opt-in (verificação sem abrir navegador de
        // verdade): registra o pedido de abertura num arquivo.
        if let Ok(log_path) = std::env::var("GPDFVIEW_DEBUG_URI_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let _ = writeln!(file, "{uri}");
            }
            if let Some(controller) = weak.upgrade() {
                controller.show_status(&format!("Pedido de abertura registrado: {uri}"));
            }
            return;
        }
        let launcher = gtk::UriLauncher::new(&uri);
        let weak = weak.clone();
        let parent = weak.upgrade().map(|controller| controller.window.clone());
        launcher.launch(
            parent.as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                if let Err(error) = result {
                    if let Some(controller) = weak.upgrade() {
                        controller.show_error_dialog(
                            "Não foi possível abrir o endereço",
                            &format!("O sistema não conseguiu abrir o endereço: {error}"),
                        );
                    }
                }
            },
        );
    });
    dialog.present(Some(&controller.window));
}

/// Página apresentada (render novo ou cache): lê texto/perm/
/// links das páginas visíveis pelo serviço e atualiza o banner
/// de OCR. Sem repetir pedido já feito ou em andamento.
pub(crate) fn on_page_presented(controller: &Rc<ViewerController>) {
    let Some(path) = controller.state.borrow().path.clone() else {
        return;
    };
    crate::ocr_ui::refresh_banner(controller);
    for page_index in visible_pages(controller) {
        let already = {
            let daily = controller.daily.borrow();
            daily.links_for(&path, page_index).is_some()
                || daily.info_requested.contains(&(path.clone(), page_index))
        };
        if already {
            continue;
        }
        controller
            .daily
            .borrow_mut()
            .info_requested
            .insert((path.clone(), page_index));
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
                        let current = controller.state.borrow().path.clone();
                        {
                            let mut daily = controller.daily.borrow_mut();
                            daily
                                .info_requested
                                .remove(&(request_path.clone(), info.page_index));
                            if current.as_ref() == Some(&request_path) {
                                daily.store_links(
                                    request_path.clone(),
                                    info.page_index,
                                    info.links.clone(),
                                );
                                if info.page_index == controller.state.borrow().page_index {
                                    daily.info = Some((request_path.clone(), info));
                                }
                            }
                        }
                        crate::ocr_ui::refresh_banner(&controller);
                        controller.area.queue_draw();
                    }
                    false
                }
                Some(Ok(Err(_))) | Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                    if let Some(controller) = weak.upgrade() {
                        controller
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
        let rx = controller.poppler.page_text_info(
            path.clone(),
            page_index,
            crate::ui_dispatch::wake_fn(token),
        );
        *receiver_slot.borrow_mut() = Some(rx);
    }
}

/// Selecionar tudo da página atual (Ctrl+A / menu).
pub(crate) fn select_all(controller: &Rc<ViewerController>) {
    let (path, page_index) = {
        let state = controller.state.borrow();
        (state.path.clone(), state.page_index)
    };
    let Some(path) = path else {
        controller.show_toast("Abra um PDF antes de selecionar texto.");
        return;
    };
    let Some((width, height)) = crate::page_paint::unrotated_page_size(controller, page_index)
    else {
        controller.show_toast("A página ainda está carregando. Tente de novo em seguida.");
        return;
    };
    {
        let mut daily = controller.daily.borrow_mut();
        daily.selection = Some(TextSelection {
            page_index,
            start: (0.0, 0.0),
            end: (width, height),
            rects: Vec::new(),
            text: None,
        });
        daily.selection_path = Some(path);
    }
    controller.area.queue_draw();
    fetch_selected_text(controller, false);
    controller.show_status("Página inteira selecionada. Pressione Ctrl+C para copiar.");
}

/// Copiar a seleção (Ctrl+C / menu): texto já extraído vai direto;
/// senão busca pelo serviço e copia quando chegar. Página de OCR
/// copia do texto reconhecido. Permissão negada avisa e não copia.
pub(crate) fn copy_selection(controller: &Rc<ViewerController>) {
    let (path, selection) = {
        let daily = controller.daily.borrow();
        (daily.selection_path.clone(), daily.selection.clone())
    };
    let (Some(path), Some(selection)) = (path, selection) else {
        controller
            .show_toast("Selecione um trecho do texto primeiro: arraste o mouse sobre a página.");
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
    if let Some(text) = ocr_selection_text(controller, &path, &selection) {
        if text.trim().is_empty() {
            controller.show_toast("Nenhum texto reconhecido nesse trecho da página.");
        } else {
            put_on_clipboard(controller, &text);
        }
        return;
    }
    fetch_selected_text(controller, true);
}

fn copy_denied_known(controller: &ViewerController, path: &PathBuf) -> bool {
    let daily = controller.daily.borrow();
    matches!(&daily.info, Some((info_path, info)) if info_path == path && !info.copy_allowed)
}

pub(crate) fn show_copy_denied(controller: &ViewerController) {
    controller.show_error_dialog(
        "Cópia não permitida neste PDF",
        "Este documento foi protegido pelo autor contra cópia de texto. \
         Por isso o gpdfview não copia o trecho selecionado. \
         Você continua podendo ler e imprimir o documento normalmente.",
    );
    controller.show_status("Cópia não permitida neste PDF (proteção do autor).");
}

fn ocr_selection_text(
    controller: &ViewerController,
    path: &PathBuf,
    selection: &TextSelection,
) -> Option<String> {
    let daily = controller.daily.borrow();
    // Só usa o OCR quando a página não tem texto próprio: com
    // texto do PDF, quem manda é a extração do Poppler.
    let has_own_text = matches!(
        &daily.info,
        Some((info_path, info)) if info_path == path
            && info.page_index == selection.page_index && info.has_text
    );
    if has_own_text {
        return None;
    }
    let ocr = daily.ocr_for(path, selection.page_index)?;
    // Selecionar tudo: o texto corrido reconstruído, com as
    // quebras de linha do reconhecimento.
    if selection.start == (0.0, 0.0) {
        return Some(ocr.text.clone());
    }
    let x = selection.start.0.min(selection.end.0);
    let y = selection.start.1.min(selection.end.1);
    let rect = (
        x,
        y,
        (selection.end.0 - selection.start.0).abs(),
        (selection.end.1 - selection.start.1).abs(),
    );
    Some(ocr.text_in_rect(rect))
}

fn put_on_clipboard(controller: &ViewerController, text: &str) {
    controller.area.clipboard().set_text(text);
    controller.show_status("Texto copiado. Cole onde quiser com Ctrl+V.");
    controller.show_toast("Texto copiado.");
}

/// Busca o texto da seleção pelo serviço; guarda texto/destaques
/// e, se pedido, copia ao chegar.
fn fetch_selected_text(controller: &Rc<ViewerController>, then_copy: bool) {
    let (path, selection) = {
        let daily = controller.daily.borrow();
        (daily.selection_path.clone(), daily.selection.clone())
    };
    let (Some(path), Some(selection)) = (path, selection) else {
        return;
    };
    if copy_denied_known(controller, &path) {
        if then_copy {
            show_copy_denied(controller);
        }
        return;
    }
    if let Some(text) = ocr_selection_text(controller, &path, &selection) {
        // Página escaneada já reconhecida: destaque pelas palavras.
        let rects = {
            let daily = controller.daily.borrow();
            daily
                .ocr_for(&path, selection.page_index)
                .map(|ocr| ocr.words.iter().map(|word| word.rect).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        store_selection_text(controller, &path, &selection, text, rects);
        if then_copy {
            copy_selection(controller);
        }
        return;
    }
    let receiver_slot: crate::ui_dispatch::ReplyReceiver<SelectedText> =
        Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let request_path = path.clone();
    let request_selection = selection.clone();
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(SelectedText::Text { text, rects }))) => {
                if let Some(controller) = weak.upgrade() {
                    store_selection_text(
                        &controller,
                        &request_path,
                        &request_selection,
                        text,
                        rects,
                    );
                    if then_copy {
                        copy_selection(&controller);
                    }
                }
                false
            }
            Some(Ok(Ok(SelectedText::Empty))) => {
                if let Some(controller) = weak.upgrade() {
                    if then_copy {
                        controller.show_toast(
                            "Nenhum texto nesse trecho. Arraste sobre as palavras que quer copiar.",
                        );
                    } else {
                        controller.show_status(
                            "Nenhum texto nesse trecho. Se a página é escaneada, use o reconhecimento de texto (OCR).",
                        );
                    }
                }
                false
            }
            Some(Ok(Ok(SelectedText::CopyDenied))) => {
                if let Some(controller) = weak.upgrade() {
                    show_copy_denied(&controller);
                }
                false
            }
            Some(Ok(Err(error))) => {
                if let Some(controller) = weak.upgrade() {
                    controller.show_toast(&format!("Não foi possível copiar o texto: {error}"));
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => false,
            _ => true,
        }
    }));
    let rx = controller.poppler.selected_text(
        path,
        selection.page_index,
        selection.start,
        selection.end,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

/// Guarda texto/destaques só se a seleção ainda for a mesma
/// (a pessoa pode ter arrastado de novo enquanto buscava).
fn store_selection_text(
    controller: &ViewerController,
    path: &PathBuf,
    requested: &TextSelection,
    text: String,
    rects: Vec<crate::page_ops::PageRect>,
) {
    let mut daily = controller.daily.borrow_mut();
    if daily.selection_path.as_ref() != Some(path) {
        return;
    }
    if let Some(selection) = &mut daily.selection {
        if selection.page_index == requested.page_index
            && selection.start == requested.start
            && selection.end == requested.end
        {
            selection.text = Some(text);
            if !rects.is_empty() {
                selection.rects = rects;
            }
            drop(daily);
            controller.area.queue_draw();
        }
    }
}
