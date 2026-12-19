//! Tela de senha de PDF protegido: pede a senha em português
//! claro, senha errada avisa e deixa tentar de novo sem fechar
//! nem travar, cancelar fecha a aba sem erro feio. A senha vive
//! só em memória (campo → serviço), nunca em disco nem em log.

use crate::app::ViewerController;
use crate::engine::OpenError;
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

/// Mostra o diálogo de senha para `path` nesta aba. Senha certa
/// abre o documento; cancelar (botão, Esc ou fechar a janela)
/// chama `on_cancel`, que fecha a aba.
pub(crate) fn show_password_dialog(
    controller: &Rc<ViewerController>,
    path: PathBuf,
    on_cancel: impl Fn() + 'static,
) {
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "documento.pdf".to_string());
    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(&controller.window));
    dialog.set_modal(true);
    dialog.set_title(Some("PDF protegido por senha"));
    dialog.set_default_size(380, -1);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);
    let label = gtk::Label::new(Some(&format!(
        "O documento \"{filename}\" está protegido por senha.\nDigite a senha para abrir:"
    )));
    label.set_xalign(0.0);
    label.set_wrap(true);
    root.append(&label);

    let entry = gtk::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    entry.set_placeholder_text(Some("Senha do PDF"));
    root.append(&entry);

    let error_label = gtk::Label::new(None);
    error_label.set_xalign(0.0);
    error_label.set_wrap(true);
    error_label.add_css_class("error");
    error_label.set_visible(false);
    root.append(&error_label);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel_button = gtk::Button::with_label("Cancelar");
    let open_button = gtk::Button::with_label("Abrir documento");
    open_button.add_css_class("suggested-action");
    actions.append(&cancel_button);
    actions.append(&open_button);
    root.append(&actions);
    dialog.set_child(Some(&root));

    // `finished` distingue fechar por sucesso/cancelamento de
    // fechar pela janela: o cancelamento roda uma vez só.
    let finished = Rc::new(Cell::new(false));
    let on_cancel = Rc::new(on_cancel);

    let try_open = {
        let weak = Rc::downgrade(controller);
        let dialog = dialog.clone();
        let entry = entry.clone();
        let error_label = error_label.clone();
        let finished = finished.clone();
        let path = path.clone();
        Rc::new(move || {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            let password = entry.text().to_string();
            if password.is_empty() {
                error_label.set_text("Digite a senha do PDF para abrir o documento.");
                error_label.set_visible(true);
                entry.grab_focus();
                return;
            }
            match controller.poppler.open_and_validate(&path, Some(&password)) {
                Ok(_) => {
                    finished.set(true);
                    dialog.close();
                    controller.open_document_validated(path.clone());
                }
                Err(OpenError::WrongPassword) | Err(OpenError::NeedsPassword) => {
                    error_label.set_text("Senha incorreta. Confira a senha e tente de novo.");
                    error_label.set_visible(true);
                    entry.select_region(0, -1);
                    entry.grab_focus();
                }
                Err(error) => {
                    finished.set(true);
                    dialog.close();
                    controller
                        .show_error_dialog("Não foi possível abrir o PDF", &error.to_string());
                    // Sem documento aberto, a aba não fica vazia.
                    on_cancel_after_error(&controller);
                }
            }
        })
    };
    let open_click = try_open.clone();
    open_button.connect_clicked(move |_| open_click());
    let open_enter = try_open.clone();
    entry.connect_activate(move |_| open_enter());

    let dialog_cancel = dialog.clone();
    cancel_button.connect_clicked(move |_| dialog_cancel.close());
    crate::dialogs::close_on_escape(&dialog);

    let close_finished = finished.clone();
    let close_cancel = on_cancel.clone();
    dialog.connect_close_request(move |_| {
        if !close_finished.replace(true) {
            close_cancel();
        }
        gtk::glib::Propagation::Proceed
    });

    dialog.present();
    entry.grab_focus();
}

/// Erro que não é senha (arquivo corrompido): fecha a aba que
/// nasceu para este documento, se ela for a ativa.
fn on_cancel_after_error(controller: &Rc<ViewerController>) {
    close_tab_of(controller);
}

/// Fecha a aba deste controlador (cancelar a senha não deixa aba
/// vazia nem documento fantasma).
pub(crate) fn close_tab_of(controller: &Rc<ViewerController>) {
    let closed = controller.tab_manager.upgrade().is_some_and(|manager| {
        let manager = manager.borrow();
        manager
            .active_controller()
            .is_some_and(|active| active.id == controller.id)
            && manager.close_current_tab()
    });
    if !closed {
        controller.clear_document_state();
    }
}
