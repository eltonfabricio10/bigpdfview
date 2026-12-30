//! Lista de abas: botão discreto no fim da faixa de abas
//! abrindo um popover com todas as abas abertas, para trocar
//! sem caçar na faixa quando há muitas. No fim da lista, e
//! também no menu principal, "Fechar todas as abas" — a mesma
//! ação nos dois lugares.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};

use crate::document_tabs::DocumentTabManager;
use crate::i18n::{tr, trf};

/// Fecha todas as abas. Sem nada em andamento, fecha direto —
/// foi a pessoa que pediu. Com impressão/OCR rodando, confirma
/// nomeando o risco, como fechar o programa já faz: fechar por
/// cima cancelaria o trabalho em silêncio.
pub(crate) fn close_all_tabs(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    window: &adw::ApplicationWindow,
) {
    if tab_manager.borrow().tab_count() == 0 {
        return;
    }
    let controllers = tab_manager.borrow().all_controllers();
    let printing = controllers
        .iter()
        .any(|controller| controller.services.printer.has_active_job());
    let ocr_running = controllers
        .iter()
        .any(|controller| controller.runtime.daily.borrow().ocr_cancel.is_some());
    if !printing && !ocr_running {
        tab_manager.borrow().close_all_tabs();
        return;
    }
    let what = match (printing, ocr_running) {
        (true, true) => tr("Printing and text recognition are in progress."),
        (true, false) => tr("Printing is in progress."),
        _ => tr("Text recognition is in progress."),
    };
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Close all tabs?"))
        .body(trf(
            "{what} Closing all tabs now cancels that printing; it may not have reached the printer yet.",
            &[("what", what)],
        ))
        .build();
    dialog.add_response("stay", &tr("Keep tabs open"));
    dialog.add_response("close", &tr("Close all anyway"));
    dialog.set_default_response(Some("stay"));
    dialog.set_close_response("stay");
    let manager = tab_manager.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "close" {
            manager.borrow().close_all_tabs();
        }
    });
    dialog.present(Some(window));
}

/// Botão da lista de abas para o fim da faixa (widget de ação
/// do Notebook). Fica visível também com uma aba só: botão que
/// some e aparece conforme a contagem confunde mais do que
/// ajuda, e a lista mostra a aba e o fechar todas do mesmo
/// jeito. Sem documento, o Notebook nem está na tela (estado
/// vazio), então o botão não aparece à toa.
pub(crate) fn build_tab_list_button(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    window: &adw::ApplicationWindow,
) -> gtk::MenuButton {
    let button = gtk::MenuButton::new();
    button.set_icon_name("bigpdfview-list-small-symbolic");
    if let Some(image) = button.child().and_then(|c| c.downcast::<gtk::Image>().ok()) {
        image.set_pixel_size(16);
    }
    button.set_has_frame(false);
    button.set_always_show_arrow(false);
    button.set_tooltip_text(Some(&tr("Tabs")));
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list_box.set_margin_start(6);
    list_box.set_margin_end(6);
    list_box.set_margin_top(6);
    list_box.set_margin_bottom(6);
    list_box.set_size_request(280, -1);
    // Mesmo teto/rolagem do menu principal: muitas abas rolam,
    // nome comprido elipsa (tooltip mostra o caminho todo).
    let popover = crate::main_menu::menu_popover(&list_box);
    button.set_popover(Some(&popover));

    // A lista é refeita a cada abertura: aba aberta/fechada/
    // reordenada desde a última vez aparece como está agora, e
    // o foco cai na aba ativa (setas andam, Enter troca, Esc
    // fecha — o grab do popover cuida do Esc).
    let show_manager = tab_manager.clone();
    let show_window = window.clone();
    let show_box = list_box.clone();
    popover.connect_show(move |_| {
        rebuild_tab_list(&show_box, &show_manager, &show_window);
    });
    install_arrow_navigation(&list_box);
    tab_manager.borrow().register_tab_list_button(&button);
    button
}

fn rebuild_tab_list(
    list_box: &gtk::Box,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    window: &adw::ApplicationWindow,
) {
    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }
    let entries = tab_manager.borrow().tab_list_entries();
    let mut active_row: Option<gtk::Button> = None;
    for entry in &entries {
        let row = gtk::Button::new();
        row.set_halign(gtk::Align::Fill);
        row.set_hexpand(true);
        row.set_has_frame(false);
        row.add_css_class("flat");
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.set_halign(gtk::Align::Fill);
        content.set_hexpand(true);
        // Marca da ativa no mesmo lugar em todas as linhas,
        // para os nomes alinharem.
        let mark = gtk::Label::new(Some(if entry.active { "✓" } else { "" }));
        mark.set_width_chars(2);
        content.append(&mark);
        let title = gtk::Label::new(Some(&entry.title));
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_max_width_chars(32);
        content.append(&title);
        row.set_child(Some(&content));
        if let Some(path) = &entry.path {
            row.set_tooltip_text(Some(&path.to_string_lossy()));
        }
        let manager = tab_manager.clone();
        let index = entry.index;
        row.connect_clicked(move |button| {
            manager.borrow().activate_tab_index(index);
            popdown_ancestors(button);
        });
        if entry.active {
            active_row = Some(row.clone());
        }
        list_box.append(&row);
    }
    crate::main_menu::append_menu_separator(list_box);
    let close_row = gtk::Button::new();
    close_row.set_halign(gtk::Align::Fill);
    close_row.set_hexpand(true);
    close_row.set_has_frame(false);
    close_row.add_css_class("flat");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.set_halign(gtk::Align::Fill);
    content.set_hexpand(true);
    let icon = gtk::Image::from_icon_name("bigpdfview-copy-x-symbolic");
    icon.set_pixel_size(18);
    icon.set_size_request(18, -1);
    content.append(&icon);
    let title = gtk::Label::new(Some(&tr("Close all tabs")));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_max_width_chars(32);
    content.append(&title);
    close_row.set_child(Some(&content));
    let manager = tab_manager.clone();
    let window = window.clone();
    close_row.connect_clicked(move |button| {
        popdown_ancestors(button);
        close_all_tabs(&manager, &window);
    });
    list_box.append(&close_row);
    crate::ui_helpers::apply_pointer_cursors(list_box.upcast_ref());
    if let Some(row) = active_row {
        row.grab_focus();
    }
}

fn popdown_ancestors(button: &gtk::Button) {
    let mut ancestor = button.clone().upcast::<gtk::Widget>();
    while let Some(parent) = ancestor.parent() {
        if let Ok(popover) = parent.clone().downcast::<gtk::Popover>() {
            popover.popdown();
        }
        ancestor = parent;
    }
}

/// Setas ↑/↓ (e Home/End) andam entre as linhas da lista, como
/// num menu. Enter/Espaço são do botão focado; Esc é do popover.
fn install_arrow_navigation(list_box: &gtk::Box) {
    let keys = gtk::EventControllerKey::new();
    let keys_box = list_box.clone();
    keys.connect_key_pressed(move |_, keyval, _, _| {
        let delta = match keyval {
            gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down => 1,
            gtk::gdk::Key::Up | gtk::gdk::Key::KP_Up => -1,
            gtk::gdk::Key::Home => i32::MIN,
            gtk::gdk::Key::End => i32::MAX,
            _ => return gtk::glib::Propagation::Proceed,
        };
        let rows = list_rows(&keys_box);
        if rows.is_empty() {
            return gtk::glib::Propagation::Proceed;
        }
        let focused = rows.iter().position(|row| row.has_focus());
        let target = match (delta, focused) {
            (i32::MIN, _) => 0,
            (i32::MAX, _) => rows.len() - 1,
            (_, Some(index)) => (index as i32 + delta).clamp(0, rows.len() as i32 - 1) as usize,
            (_, None) => 0,
        };
        rows[target].grab_focus();
        gtk::glib::Propagation::Stop
    });
    list_box.add_controller(keys);
}

fn list_rows(list_box: &gtk::Box) -> Vec<gtk::Button> {
    let mut rows = Vec::new();
    let mut child = list_box.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(button) = widget.downcast::<gtk::Button>() {
            rows.push(button);
        }
    }
    rows
}
