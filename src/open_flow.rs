//! Abertura de documento sem congelar a janela.
//!
//! Antes, abrir validava o PDF esperando a resposta do serviço na
//! thread da interface (`recv()` sem timeout): serviço ocupado com
//! um PDF patológico de outra aba — ou o Poppler travado num
//! arquivo malformado — congelava a janela inteira, sem spinner,
//! sem diálogo e sem como cancelar.
//!
//! Agora a aba nasce em estado visível "abrindo…" (título, spinner,
//! status e botão Cancelar na barra de status), a validação roda
//! no serviço com dono e geração, e o resultado chega por evento:
//! abriu, pede a senha, ou erro claro em português fechando a aba
//! que nasceu para ele (sem aba fantasma). Cancelar descarta o
//! pedido enfileirado; a abertura já executando no Poppler é
//! atômica e termina, mas a resposta dela é ignorada pela geração
//! — a janela nunca espera por ela.

use crate::app::ViewerController;
use crate::engine::OpenError;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_OPENING_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Uma abertura em andamento nesta aba.
/// Canal da resposta da abertura assíncrona (páginas ou erro).
pub(crate) type OpenReplyReceiver =
    Rc<RefCell<Option<std::sync::mpsc::Receiver<Result<i32, OpenError>>>>>;

pub(crate) struct Opening {
    pub(crate) path: PathBuf,
    pub(crate) generation: u64,
    /// A aba nasceu para este documento: erro/cancelamento fecha a
    /// aba. Sem isto (aba inicial retomando o último documento),
    /// erro/cancelamento volta ao estado vazio.
    pub(crate) close_tab: bool,
    /// Abertura de restauração de sessão: erro vira toast e a aba
    /// é pulada, sem diálogo modal bloqueando a abertura do
    /// programa por um arquivo só (vários ruins empilhariam
    /// diálogos). Abertura pedida pela pessoa continua modal.
    pub(crate) quiet_error: bool,
}

fn filename_of(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::i18n::tr("PDF document"))
}

/// Começa a abrir `path` nesta aba, sem bloquear a interface.
pub(crate) fn begin_open(controller: &Rc<ViewerController>, path: PathBuf, close_tab: bool) {
    begin_open_with(controller, path, close_tab, false);
}

/// Como `begin_open`, para aba restaurada da sessão: erro não
/// vira modal, só toast, e a aba é pulada.
pub(crate) fn begin_open_restoring(controller: &Rc<ViewerController>, path: PathBuf) {
    begin_open_with(controller, path, true, true);
}

fn begin_open_with(
    controller: &Rc<ViewerController>,
    path: PathBuf,
    close_tab: bool,
    quiet_error: bool,
) {
    let generation = NEXT_OPENING_GENERATION.fetch_add(1, Ordering::Relaxed);
    // Abertura anterior desta aba ainda esperando: cancela na fila.
    controller
        .services
        .poppler
        .cancel_open(controller.runtime.id);
    *controller.runtime.opening.borrow_mut() = Some(Opening {
        path: path.clone(),
        generation,
        close_tab,
        quiet_error,
    });
    // Guia vazia preenchendo: a tela inicial sai e o estado
    // "abrindo…" aparece no lugar dela.
    controller.hide_empty_tab_state();
    // Estado visível "abrindo…": título com o nome, spinner, status
    // nomeando o arquivo e botão de cancelar ao lado. O cabeçalho
    // compartilhado só muda se esta for a aba ativa.
    if controller.is_active_tab() {
        controller.chrome.title.set_text(&filename_of(&path));
        controller.chrome.toolbar_host.set_visible(true);
        controller.chrome.toolbar_host.set_sensitive(true);
        controller.chrome.print_button.set_sensitive(false);
    }
    controller.widgets.page_entry.set_sensitive(false);
    controller.sync_page_nav_buttons(0, 0);
    controller.widgets.zoom_button.set_sensitive(false);
    controller.set_page_total("…");
    controller.runtime.first_page_pending.set(true);
    controller.set_render_spinner(true);
    controller.widgets.opening_cancel_button.set_visible(true);
    controller.show_status(&crate::i18n::trf(
        "Opening {filename}…",
        &[("filename", filename_of(&path))],
    ));
    controller.register_as_owner();
    controller.notify_state_changed();

    let receiver_slot: OpenReplyReceiver = Rc::new(RefCell::new(None));
    let slot = receiver_slot.clone();
    let weak = Rc::downgrade(controller);
    let token = crate::ui_dispatch::register(Rc::new(move || {
        let result = slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(result)) => {
                if let Some(controller) = weak.upgrade() {
                    finish_open(&controller, generation, result);
                }
                false
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                if let Some(controller) = weak.upgrade() {
                    finish_open(
                        &controller,
                        generation,
                        Err(OpenError::Invalid {
                            message: crate::i18n::tr(
                                "Opening was interrupted before it finished. Try again.",
                            ),
                            detail: None,
                        }),
                    );
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.open_async(
        controller.runtime.id,
        generation,
        path,
        None,
        crate::ui_dispatch::wake_fn(token),
    );
    *receiver_slot.borrow_mut() = Some(rx);
}

/// O resultado da validação chegou (ou o canal caiu).
fn finish_open(controller: &Rc<ViewerController>, generation: u64, result: Result<i32, OpenError>) {
    let opening = {
        let mut slot = controller.runtime.opening.borrow_mut();
        match slot.as_ref() {
            Some(opening) if opening.generation == generation => slot.take(),
            // Cancelada ou substituída enquanto esperava: a
            // resposta tardia não abre nada nem mostra erro.
            _ => return,
        }
    };
    let Some(opening) = opening else { return };
    controller.widgets.opening_cancel_button.set_visible(false);
    match result {
        Ok(_) => {
            controller.set_render_spinner(false);
            controller.open_document_validated(opening.path);
        }
        Err(OpenError::NeedsPassword) => {
            controller.set_render_spinner(false);
            controller.runtime.first_page_pending.set(false);
            if is_active_tab(controller) {
                let cancel_controller = controller.clone();
                let close_tab = opening.close_tab;
                crate::password_dialog::show_password_dialog(controller, opening.path, move || {
                    abandon_open(&cancel_controller, close_tab);
                });
            } else {
                // Aba em segundo plano (restauração com várias
                // abas): guarda o pedido e só mostra o diálogo
                // quando a pessoa chegar nesta aba — modal de aba
                // escondida travaria as outras.
                controller.show_status(&crate::i18n::tr("This PDF is password-protected."));
                *controller.runtime.password_pending.borrow_mut() = Some(opening.path);
            }
        }
        Err(error) => {
            controller.set_render_spinner(false);
            controller.runtime.first_page_pending.set(false);
            if opening.quiet_error {
                controller.show_toast(&crate::i18n::trf(
                    "Could not reopen {filename}; its tab was skipped.",
                    &[("filename", filename_of(&opening.path))],
                ));
            } else {
                controller.show_error_dialog(
                    &crate::i18n::tr("Could not open the PDF"),
                    &error.to_string(),
                );
            }
            abandon_open(controller, opening.close_tab);
        }
    }
}

fn is_active_tab(controller: &Rc<ViewerController>) -> bool {
    controller.is_active_tab()
}

/// A aba ficou ativa e tinha senha pendente (restaurada em
/// segundo plano): mostra o diálogo agora. Cancelar fecha a aba,
/// como na abertura normal.
pub(crate) fn show_pending_password(controller: &Rc<ViewerController>) {
    let Some(path) = controller.runtime.password_pending.borrow_mut().take() else {
        return;
    };
    let cancel_controller = controller.clone();
    crate::password_dialog::show_password_dialog(controller, path, move || {
        abandon_open(&cancel_controller, true);
    });
}

/// Botão Cancelar do estado "abrindo…".
pub(crate) fn cancel_opening(controller: &Rc<ViewerController>) {
    let opening = controller.runtime.opening.borrow_mut().take();
    let Some(opening) = opening else { return };
    controller
        .services
        .poppler
        .cancel_open(controller.runtime.id);
    controller.widgets.opening_cancel_button.set_visible(false);
    controller.set_render_spinner(false);
    controller.runtime.first_page_pending.set(false);
    controller.show_status(&crate::i18n::trf(
        "Opening of {filename} cancelled.",
        &[("filename", filename_of(&opening.path))],
    ));
    abandon_open(controller, opening.close_tab);
}

/// Erro/cancelamento/senha cancelada: fecha a aba que nasceu para
/// o documento ou volta a aba inicial ao estado vazio. Nunca fica
/// aba fantasma com título de documento que não abriu.
fn abandon_open(controller: &Rc<ViewerController>, close_tab: bool) {
    *controller.runtime.password_pending.borrow_mut() = None;
    if close_tab && crate::password_dialog::close_tab_of(controller) {
        return;
    }
    controller.clear_document_state();
    // Guia vazia que não preencheu volta a ser "Nova aba": sem
    // caminho no metadado, fora da sessão, tela inicial de volta.
    if controller.widgets.empty_state.borrow().is_some() {
        if let Some(manager) = controller.services.tab_manager.upgrade() {
            manager.borrow().set_tab_document(
                &controller.widgets.root,
                &crate::i18n::tr("New tab"),
                None,
            );
        }
        controller.show_empty_tab_state();
    }
    controller.notify_state_changed();
}
