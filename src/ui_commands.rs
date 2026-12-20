use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::app::ViewerController;
use crate::dialogs::close_on_escape;
use crate::i18n::{tr, trf};

pub(crate) enum UiCommand {
    FocusSearch,
    ShowDocumentProperties,
    ZoomPreset(f64),
    FitWidth,
    FitPage,
    CloseActiveDocument,
    JumpToPage,
}

pub(crate) fn dispatch_ui_command(controller: Rc<ViewerController>, command: UiCommand) {
    match command {
        UiCommand::FocusSearch => {
            controller.show_search();
        }
        UiCommand::ShowDocumentProperties => {
            controller.show_document_properties();
        }
        UiCommand::ZoomPreset(scale) => {
            crate::navigation::set_zoom(&controller, scale);
        }
        UiCommand::FitWidth => {
            crate::navigation::fit_width(&controller);
        }
        UiCommand::FitPage => {
            crate::navigation::fit_page(&controller);
        }
        UiCommand::CloseActiveDocument => {
            close_active_document(&controller);
        }
        UiCommand::JumpToPage => {
            show_jump_to_page_dialog(Rc::clone(&controller));
        }
    }
    // B33: commands that call navigation helpers directly (ZoomPreset,
    // FitWidth, FitPage) used to skip the state notification, so the
    // sidebar and the menu sensitivity lagged behind the view.
    controller.notify_state_changed();
}

fn close_active_document(controller: &ViewerController) {
    if controller.runtime.state.borrow().path.is_none() {
        return;
    }
    // Fechar pelo menu fecha a aba (A4): antes só limpava o estado
    // do controlador e os metadados da aba continuavam dizendo que
    // o documento estava aberto — ele reabria na sessão seguinte e
    // bloqueava reabrir pela linha de comando.
    let closed_tab = controller
        .services
        .tab_manager
        .upgrade()
        .is_some_and(|manager| {
            let manager = manager.borrow();
            manager
                .active_controller()
                .is_some_and(|active| active.runtime.id == controller.runtime.id)
                && manager.close_current_tab()
        });
    if !closed_tab {
        // Sem aba correspondente (não deveria acontecer): limpa o
        // estado como antes, sem deixar documento fantasma.
        controller.clear_document_state();
        controller.show_status(&tr("Document closed."));
    }
}

fn show_jump_to_page_dialog(controller: Rc<ViewerController>) {
    let page_count = controller.runtime.state.borrow().page_count;
    if page_count <= 0 {
        controller.show_toast(&tr("Open a document to go to a page."));
        return;
    }
    let current = controller.runtime.state.borrow().page_index + 1;
    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(&controller.chrome.window));
    dialog.set_modal(true);
    dialog.set_title(Some(&tr("Go to page")));
    dialog.set_default_size(320, -1);
    close_on_escape(&dialog);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);
    let label = gtk::Label::new(Some(&trf(
        "Enter the page number (1 to {page_count}):",
        &[("page_count", page_count.to_string())],
    )));
    label.set_xalign(0.0);
    root.append(&label);
    let spin = gtk::SpinButton::with_range(1.0, page_count as f64, 1.0);
    spin.set_value(current as f64);
    root.append(&spin);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel_button = gtk::Button::with_label(&tr("Cancel"));
    let go_button = gtk::Button::with_label(&tr("Go"));
    go_button.add_css_class("suggested-action");
    actions.append(&cancel_button);
    actions.append(&go_button);
    root.append(&actions);
    dialog.set_child(Some(&root));

    let dialog_for_cancel = dialog.clone();
    cancel_button.connect_clicked(move |_| dialog_for_cancel.close());
    let dialog_for_go = dialog.clone();
    go_button.connect_clicked(move |_| {
        let page = spin.value() as i32 - 1;
        controller
            .runtime
            .search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        controller.navigate_to(page);
        dialog_for_go.close();
    });
    dialog.present();
}
