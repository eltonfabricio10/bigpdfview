//! Tela de senha de PDF protegido: pede a senha em português
//! claro, senha errada avisa e deixa tentar de novo sem fechar
//! nem travar, cancelar fecha a aba sem erro feio. A senha vive
//! só em memória (campo → serviço), nunca em disco nem em log.
//!
//! Conferir a senha é assíncrono, como a abertura: o diálogo
//! mostra "abrindo…", a janela continua respondendo e cancelar
//! funciona mesmo com o serviço ocupado.

use crate::app::ViewerController;
use crate::engine::OpenError;
use crate::i18n::{tr, trf};
use gtk4 as gtk;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PASSWORD_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Mostra o diálogo de senha para `path` nesta aba. Senha certa
/// abre o documento; cancelar (botão, Esc ou fechar a janela)
/// chama `on_cancel`, que fecha a aba.
/// Resposta da conferência de senha: sucesso abre, senha errada
/// pede de novo, outro erro fecha com aviso. `true` = continuar
/// esperando a resposta.
#[allow(clippy::too_many_arguments)]
fn handle_password_result(
    slot: &crate::open_flow::OpenReplyReceiver,
    weak: &std::rc::Weak<ViewerController>,
    dialog: &gtk::Window,
    entry: &gtk::PasswordEntry,
    error_label: &gtk::Label,
    opening_row: &gtk::Box,
    opening_spinner: &gtk::Spinner,
    open_button: &gtk::Button,
    finished: &Rc<Cell<bool>>,
    attempt: &Rc<Cell<u64>>,
    generation: u64,
    path: &std::path::Path,
) -> bool {
    let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
    let result = match result {
        Some(Ok(result)) => result,
        Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => Err(OpenError::Invalid {
            message: tr("Opening was interrupted before it finished. Try again."),
            detail: None,
        }),
        _ => return true,
    };
    if attempt.get() != generation || finished.get() {
        // Cancelou ou já fechou: resposta tardia não
        // abre nada nem mostra erro.
        return false;
    }
    opening_row.set_visible(false);
    opening_spinner.stop();
    open_button.set_sensitive(true);
    entry.set_sensitive(true);
    let Some(controller) = weak.upgrade() else {
        return false;
    };
    match result {
        Ok(_) => {
            finished.set(true);
            dialog.close();
            controller.open_document_validated(path.to_path_buf());
        }
        Err(OpenError::WrongPassword) | Err(OpenError::NeedsPassword) => {
            error_label.set_text(&tr("Incorrect password. Check the password and try again."));
            error_label.set_visible(true);
            entry.select_region(0, -1);
            entry.grab_focus();
        }
        Err(error) => {
            finished.set(true);
            dialog.close();
            controller.show_error_dialog(&tr("Could not open the PDF"), &error.to_string());
            // Sem documento aberto, a aba não fica vazia.
            on_cancel_after_error(&controller);
        }
    }
    false
}

/// Widgets do diálogo de senha.
struct PasswordWidgets {
    dialog: gtk::Window,
    entry: gtk::PasswordEntry,
    error_label: gtk::Label,
    opening_row: gtk::Box,
    opening_spinner: gtk::Spinner,
    cancel_button: gtk::Button,
    open_button: gtk::Button,
}

fn build_password_widgets(controller: &Rc<ViewerController>, filename: &str) -> PasswordWidgets {
    let dialog = gtk::Window::new();
    dialog.set_transient_for(Some(&controller.chrome.window));
    dialog.set_modal(true);
    dialog.set_title(Some(&tr("Password-protected PDF")));
    dialog.set_default_size(380, -1);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);
    let label = gtk::Label::new(Some(&trf(
        "The document \"{filename}\" is password-protected.\nEnter the password to open it:",
        &[("filename", filename.to_string())],
    )));
    label.set_xalign(0.0);
    label.set_wrap(true);
    root.append(&label);

    let entry = gtk::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    entry.set_placeholder_text(Some(&tr("PDF password")));
    root.append(&entry);

    let error_label = gtk::Label::new(None);
    error_label.set_xalign(0.0);
    error_label.set_wrap(true);
    error_label.add_css_class("error");
    error_label.set_visible(false);
    root.append(&error_label);

    // Estado "abrindo…" enquanto a senha é conferida no serviço.
    let opening_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let opening_spinner = gtk::Spinner::new();
    let opening_label = gtk::Label::new(Some(&tr("Opening the document…")));
    opening_row.append(&opening_spinner);
    opening_row.append(&opening_label);
    opening_row.set_visible(false);
    root.append(&opening_row);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel_button = gtk::Button::with_label(&tr("Cancel"));
    let open_button = gtk::Button::with_label(&tr("Open document"));
    open_button.add_css_class("suggested-action");
    actions.append(&cancel_button);
    actions.append(&open_button);
    root.append(&actions);
    dialog.set_child(Some(&root));

    PasswordWidgets {
        dialog,
        entry,
        error_label,
        opening_row,
        opening_spinner,
        cancel_button,
        open_button,
    }
}
pub(crate) fn show_password_dialog(
    controller: &Rc<ViewerController>,
    path: PathBuf,
    on_cancel: impl Fn() + 'static,
) {
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| tr("document.pdf"));
    let widgets = build_password_widgets(controller, &filename);
    let PasswordWidgets {
        dialog,
        entry,
        error_label,
        opening_row,
        opening_spinner,
        cancel_button,
        open_button,
    } = widgets;
    // `finished` distingue fechar por sucesso/cancelamento de
    // fechar pela janela: o cancelamento roda uma vez só.
    // `attempt` é a geração da tentativa em andamento: cancelar
    // ou tentar de novo invalida a resposta anterior.
    let finished = Rc::new(Cell::new(false));
    let attempt = Rc::new(Cell::new(0u64));
    let on_cancel = Rc::new(on_cancel);

    let try_open = {
        let weak = Rc::downgrade(controller);
        let dialog = dialog.clone();
        let entry = entry.clone();
        let error_label = error_label.clone();
        let opening_row = opening_row.clone();
        let opening_spinner = opening_spinner.clone();
        let open_button = open_button.clone();
        let finished = finished.clone();
        let attempt = attempt.clone();
        let path = path.clone();
        Rc::new(move || {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            if opening_row.is_visible() {
                return;
            }
            let password = entry.text().to_string();
            if password.is_empty() {
                error_label.set_text(&tr("Enter the PDF password to open the document."));
                error_label.set_visible(true);
                entry.grab_focus();
                return;
            }
            error_label.set_visible(false);
            opening_row.set_visible(true);
            opening_spinner.start();
            open_button.set_sensitive(false);
            entry.set_sensitive(false);
            let generation = NEXT_PASSWORD_GENERATION.fetch_add(1, Ordering::Relaxed);
            attempt.set(generation);
            let receiver_slot: crate::open_flow::OpenReplyReceiver = Rc::new(RefCell::new(None));
            let slot = receiver_slot.clone();
            let weak = Rc::downgrade(&controller);
            let dialog = dialog.clone();
            let entry = entry.clone();
            let error_label = error_label.clone();
            let opening_row = opening_row.clone();
            let opening_spinner = opening_spinner.clone();
            let open_button = open_button.clone();
            let finished = finished.clone();
            let attempt = attempt.clone();
            let path = path.clone();
            let path_for_open = path.clone();
            let token = crate::ui_dispatch::register(Rc::new(move || {
                handle_password_result(
                    &slot,
                    &weak,
                    &dialog,
                    &entry,
                    &error_label,
                    &opening_row,
                    &opening_spinner,
                    &open_button,
                    &finished,
                    &attempt,
                    generation,
                    &path,
                )
            }));
            let rx = controller.services.poppler.open_async(
                controller.runtime.id,
                generation,
                path_for_open,
                Some(password),
                crate::ui_dispatch::wake_fn(token),
            );
            *receiver_slot.borrow_mut() = Some(rx);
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
    let close_attempt = attempt.clone();
    let close_cancel = on_cancel.clone();
    let weak = Rc::downgrade(controller);
    dialog.connect_close_request(move |_| {
        // Cancelar durante a conferência: invalida a tentativa e
        // cancela o pedido enfileirado no serviço.
        close_attempt.set(0);
        if let Some(controller) = weak.upgrade() {
            controller
                .services
                .poppler
                .cancel_open(controller.runtime.id);
        }
        if !close_finished.replace(true) {
            close_cancel();
        }
        gtk::glib::Propagation::Proceed
    });

    dialog.present();
    entry.grab_focus();
}

/// Erro que não é senha (arquivo corrompido): fecha a aba que
/// nasceu para este documento, seja ela a ativa ou não.
fn on_cancel_after_error(controller: &Rc<ViewerController>) {
    if !close_tab_of(controller) {
        controller.clear_document_state();
    }
}

/// Fecha a aba deste controlador (cancelar a senha/abertura não
/// deixa aba vazia nem documento fantasma). Devolve se fechou.
pub(crate) fn close_tab_of(controller: &Rc<ViewerController>) -> bool {
    controller
        .services
        .tab_manager
        .upgrade()
        .is_some_and(|manager| manager.borrow().close_tab_of_controller(controller))
}
