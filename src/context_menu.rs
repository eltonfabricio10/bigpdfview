//! Menu de contexto no clique direito sobre a página: as ações
//! comuns ao alcance do mouse, as mesmas dos menus (mesmas
//! funções, mesmas permissões do PDF, atalhos mostrados).
//! Itens de seleção só acendem com trecho selecionado; sem
//! documento o menu nem abre. O gesto é só o botão direito:
//! seleção, arrastar e Ctrl+arrastar (zoom na região) seguem
//! como estavam.

use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::i18n::tr;
use crate::keyboard::KeyAction;
use crate::main_menu::{append_menu_item_full, append_menu_separator, menu_popover};

/// Instala o clique direito na área da página desta aba.
pub(crate) fn install(controller: &Rc<ViewerController>) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(3);
    let weak = Rc::downgrade(controller);
    gesture.connect_pressed(move |gesture, _, x, y| {
        let Some(controller) = weak.upgrade() else {
            return;
        };
        if controller.runtime.state.borrow().path.is_none() {
            return;
        }
        // No modo pincel o botão direito é a borracha.
        if controller.runtime.daily.borrow().brush_active {
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        show(&controller, x, y);
    });
    controller.widgets.area.add_controller(gesture);
}

fn show(controller: &Rc<ViewerController>, x: f64, y: f64) {
    let shortcuts = crate::session::current_app_settings().shortcuts;
    let key = |action: &str| shortcuts.get(action).map(String::as_str);
    let has_selection = controller
        .runtime
        .daily
        .borrow()
        .selection
        .as_ref()
        .is_some_and(|selection| !selection.is_click());

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);
    menu_box.set_size_request(280, -1);

    // Ações sobre o trecho selecionado.
    let mut selection_items = Vec::new();
    let weak = Rc::downgrade(controller);
    selection_items.push(append_menu_item_full(
        &menu_box,
        Some("bigpdfview-copy-symbolic"),
        &tr("Copy selected text"),
        Some("Ctrl+C"),
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::page_interaction::copy_selection(&controller);
            }
        },
    ));
    let weak = Rc::downgrade(controller);
    selection_items.push(append_menu_item_full(
        &menu_box,
        Some("bigpdfview-highlight-symbolic"),
        &tr("Mark text"),
        key("mark_text"),
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::text_highlight::toggle_selection(
                    &controller,
                    crate::text_highlight::current_color(),
                );
            }
        },
    ));
    let weak = Rc::downgrade(controller);
    selection_items.push(append_menu_item_full(
        &menu_box,
        Some("audio-volume-high-symbolic"),
        &tr("Read selection aloud"),
        None,
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::speech::read_selection_aloud(&controller);
            }
        },
    ));
    let weak = Rc::downgrade(controller);
    selection_items.push(append_menu_item_full(
        &menu_box,
        Some("bigpdfview-printer-symbolic"),
        &tr("Print selection"),
        None,
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::print_selection::print_selection(&controller);
            }
        },
    ));
    for item in &selection_items {
        item.set_sensitive(has_selection);
    }
    append_menu_separator(&menu_box);

    // Página como imagem e extração (permissão conferida nas
    // próprias ações, como nos menus).
    let weak = Rc::downgrade(controller);
    append_menu_item_full(
        &menu_box,
        Some("bigpdfview-copy-symbolic"),
        &tr("Copy page as image"),
        key("copy_page_image"),
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::export_ui::copy_page_image(&controller);
            }
        },
    );
    let weak = Rc::downgrade(controller);
    append_menu_item_full(
        &menu_box,
        Some("bigpdfview-photo-symbolic"),
        &tr("Save page as image..."),
        None,
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::export_ui::show_page_image_dialog(&controller);
            }
        },
    );
    let weak = Rc::downgrade(controller);
    append_menu_item_full(
        &menu_box,
        Some("bigpdfview-file-export-symbolic"),
        &tr("Extract pages..."),
        None,
        move || {
            if let Some(controller) = weak.upgrade() {
                crate::export_ui::show_extract_dialog(&controller);
            }
        },
    );
    append_menu_separator(&menu_box);

    // Vista e navegação.
    for (icon, label, shortcut, action) in [
        (
            "bigpdfview-rotate-counterclockwise-symbolic",
            tr("Rotate left"),
            key("rotate_left"),
            KeyAction::RotateLeft,
        ),
        (
            "bigpdfview-rotate-clockwise-symbolic",
            tr("Rotate right"),
            key("rotate_right"),
            KeyAction::RotateRight,
        ),
        (
            "bigpdfview-flip-horizontal-symbolic",
            tr("Mirror page horizontally"),
            key("mirror_page"),
            KeyAction::ToggleMirror,
        ),
        (
            "bigpdfview-arrow-bar-to-left-symbolic",
            tr("First page"),
            key("first_page"),
            KeyAction::FirstPage,
        ),
        (
            "bigpdfview-arrow-bar-to-right-symbolic",
            tr("Last page"),
            key("last_page"),
            KeyAction::LastPage,
        ),
    ] {
        let weak = Rc::downgrade(controller);
        append_menu_item_full(&menu_box, Some(icon), &label, shortcut, move || {
            if let Some(controller) = weak.upgrade() {
                controller.handle_key_action(action);
            }
        });
    }
    append_menu_separator(&menu_box);

    let weak = Rc::downgrade(controller);
    append_menu_item_full(
        &menu_box,
        Some("bigpdfview-printer-symbolic"),
        &tr("Print"),
        key("print"),
        move || {
            if let Some(controller) = weak.upgrade() {
                controller.submit_print();
            }
        },
    );

    let popover = menu_popover(&menu_box);
    popover.set_parent(&controller.widgets.area);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.set_has_arrow(false);
    // Fecha e desparenta: popover de clique direito não fica
    // pendurado na área depois de fechar.
    popover.connect_closed(|popover| popover.unparent());
    popover.popup();
}
