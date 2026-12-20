//! Instalação na janela: botões do header, fechamento,
//! painéis laterais e menu principal.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::{AdwDialogExt, AlertDialogExt};

use crate::app::ViewerController;
use crate::document_actions::{show_open_dialog, OpenDocumentContext};
use crate::document_tabs::DocumentTabManager;
use crate::i18n::{tr, trf};
use crate::session::{remember_last_document, remember_window_geometry, remember_window_state};
use crate::ui_commands::{dispatch_ui_command, UiCommand};
use crate::window::active_controller;

use crate::window_menu_state::{install_menu_presentation, wire_menu_state, MenuState};

/// Botões do header (propriedades/abrir) e fechamento da janela
/// com confirmação quando há impressão/OCR em andamento.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_header_and_close(
    properties_button: &gtk::Button,
    open_button: &gtk::Button,
    window: &adw::ApplicationWindow,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    base_open_context: &OpenDocumentContext,
    last_directory: &Option<PathBuf>,
    poppler: &std::sync::Arc<crate::poppler_service::PopplerService>,
    printer: &Rc<crate::printing::PrintService>,
) {
    let properties_manager = tab_manager.clone();
    properties_button.connect_clicked(move |_| {
        if let Some(controller) = active_controller(&properties_manager) {
            dispatch_ui_command(controller, UiCommand::ShowDocumentProperties);
        }
    });
    open_button.connect_clicked({
        let open_context = base_open_context.clone();
        let open_tab_manager = tab_manager.clone();
        let last_directory = last_directory.clone();
        move |_| {
            show_open_dialog(
                open_context.clone(),
                active_controller(&open_tab_manager),
                last_directory.clone(),
            );
        }
    });
    let close_tab_manager = tab_manager.clone();
    let close_poppler = poppler.clone();
    let close_printer = printer.clone();
    // Fechar com trabalho em andamento pede confirmação: quem
    // fecha achando que já foi para a fila do CUPS não perde a
    // impressão (nem o OCR) em silêncio.
    let close_confirmed = Rc::new(Cell::new(false));
    window.connect_close_request(move |win| {
        let printing = close_printer.has_active_job();
        let ocr_running = close_tab_manager
            .borrow()
            .all_controllers()
            .iter()
            .any(|controller| controller.runtime.daily.borrow().ocr_cancel.is_some());
        if (printing || ocr_running) && !close_confirmed.get() {
            let what = match (printing, ocr_running) {
                (true, true) => tr("Printing and text recognition (OCR) are in progress."),
                (true, false) => tr("Printing is in progress."),
                _ => tr("Text recognition (OCR) is in progress."),
            };
            let dialog = adw::AlertDialog::builder()
                .heading(tr("Close BigPDFView?"))
                .body(trf(
                    "{what} Closing now cancels that job; it may not have reached the printer yet.",
                    &[("what", what)],
                ))
                .build();
            dialog.add_response("stay", &tr("Keep using the program"));
            dialog.add_response("close", &tr("Close anyway"));
            dialog.set_default_response(Some("stay"));
            dialog.set_close_response("stay");
            let confirmed = close_confirmed.clone();
            let window_weak = win.downgrade();
            dialog.connect_response(None, move |_, response| {
                if response == "close" {
                    confirmed.set(true);
                    if let Some(window) = window_weak.upgrade() {
                        window.close();
                    }
                }
            });
            dialog.present(Some(win));
            return gtk::glib::Propagation::Stop;
        }
        // Fechar o programa é o único lugar que encerra o serviço
        // Poppler e a impressão; fechar aba só desregistra o dono.
        close_poppler.shutdown_service();
        close_printer.shutdown();
        // Fechar o programa mantém a sessão: todas as abas, na
        // ordem, com a ativa — é o que reabre na próxima vez (se
        // a configuração estiver ligada). Só fechar uma aba tira
        // ela da sessão.
        close_tab_manager.borrow().save_tab_session_now();
        // Lembrar a última aba: o documento da aba ativa é a
        // reserva de quem ainda não tem sessão salva. A
        // preferência em si não é tocada aqui.
        if let Some(controller) = active_controller(&close_tab_manager) {
            if let Some(path) = controller.runtime.state.borrow().path.clone() {
                remember_last_document(&path);
            }
        }
        let is_maximized = win.is_maximized();
        remember_window_state(is_maximized);
        if !is_maximized {
            let width = win.width();
            let height = win.height();
            if width > 0 && height > 0 {
                remember_window_geometry(width, height);
            }
        }
        gtk::glib::Propagation::Proceed
    });
}

/// Botão de imprimir do header: cancela o trabalho da aba ativa
/// ou envia um novo (trabalho de outra aba não é cancelado).
pub(crate) fn wire_print_button(
    print_button: &gtk::Button,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    printer: &Rc<crate::printing::PrintService>,
) {
    let print_manager = tab_manager.clone();
    let printer = printer.clone();
    print_button.connect_clicked(move |_| {
        if let Some(controller) = active_controller(&print_manager) {
            if printer.has_active_job_for(controller.runtime.id) {
                controller.cancel_print();
            } else {
                controller.submit_print();
            }
        }
    });
}

/// Painéis laterais na visibilidade que a pessoa deixou (padrão:
/// miniaturas visível, sumário oculto).
pub(crate) fn build_sidebars(
    initial: &Rc<ViewerController>,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    poppler: &std::sync::Arc<crate::poppler_service::PopplerService>,
) -> (gtk::Box, gtk::Box) {
    let (sidebar, auxiliary_sidebar) =
        crate::sidebar::build_sidebar(&crate::sidebar::SidebarBuildContext {
            tab_manager: tab_manager.clone(),
            controller: initial.clone(),
            poppler: poppler.clone(),
        });
    sidebar.set_visible(crate::session::thumbnail_sidebar_visible());
    auxiliary_sidebar.set_visible(crate::session::auxiliary_sidebar_visible());
    (sidebar, auxiliary_sidebar)
}

/// Tudo que a instalação do menu principal precisa da janela.
pub(crate) struct MenuInstall {
    pub(crate) tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub(crate) base_open_context: OpenDocumentContext,
    pub(crate) last_directory: Option<PathBuf>,
    pub(crate) sidebar: gtk::Box,
    pub(crate) auxiliary_sidebar: gtk::Box,
    pub(crate) document_paned: gtk::Paned,
    pub(crate) window: adw::ApplicationWindow,
    pub(crate) update_empty_state: Rc<dyn Fn()>,
    pub(crate) menu_popover: gtk::Popover,
    pub(crate) shell: gtk::Box,
    pub(crate) header: gtk::HeaderBar,
    pub(crate) hamburger_button: gtk::MenuButton,
    pub(crate) menu_box: gtk::Box,
    pub(crate) toolbar_host: gtk::Box,
    pub(crate) search_host: gtk::Box,
}

/// Menu principal: grupos, estado/sensibilidade e as duas
/// apresentações (hambúrguer e barra abaixo do título).
pub(crate) fn install_main_menu(ctx: &MenuInstall) {
    let menu = crate::main_menu::build_main_menu(&crate::main_menu::MenuContext {
        tab_manager: ctx.tab_manager.clone(),
        base_open_context: ctx.base_open_context.clone(),
        last_directory: ctx.last_directory.clone(),
        sidebar: ctx.sidebar.clone(),
        auxiliary_sidebar: ctx.auxiliary_sidebar.clone(),
        document_paned: ctx.document_paned.clone(),
        window: ctx.window.clone(),
        update_empty_state: ctx.update_empty_state.clone(),
        menu_popover: ctx.menu_popover.clone(),
    });
    let MenuState {
        arquivo_box,
        editar_box,
        exibir_box,
        ajuda_box,
        sair_box,
        refresh_recents,
        refresh_menu_state,
    } = wire_menu_state(
        menu,
        &ctx.tab_manager,
        &ctx.toolbar_host,
        &ctx.search_host,
        &ctx.sidebar,
        &ctx.document_paned,
        &ctx.menu_popover,
    );
    install_menu_presentation(
        &ctx.shell,
        &ctx.header,
        &ctx.hamburger_button,
        &ctx.menu_box,
        &arquivo_box,
        &editar_box,
        &exibir_box,
        &ajuda_box,
        &sair_box,
        &refresh_recents,
        &refresh_menu_state,
    );
}
