use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::AdwApplicationWindowExt;

use crate::app::ViewerController;
use crate::document_tabs::DocumentTabManager;
use crate::printing::PrintService;

pub(crate) struct DocumentControllerParams<'a> {
    pub app: adw::Application,
    pub window: &'a adw::ApplicationWindow,
    pub poppler: std::sync::Arc<crate::poppler_service::PopplerService>,
    pub printer: Rc<PrintService>,
    pub tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub initial_path: Option<PathBuf>,
    pub title: gtk::Label,
    pub print_button: gtk::Button,
    pub toolbar_host: gtk::Box,
    pub search_host: gtk::Box,
    /// Toasts da janela, compartilhados entre abas.
    pub toast_overlay: adw::ToastOverlay,
}

/// The controller of the currently active tab, or `None` when no tab
/// is open (B4). Callers do nothing when there is no active tab —
/// falling back to the first controller ever created acted on the
/// wrong (possibly detached) document.
pub(crate) fn active_controller(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
) -> Option<Rc<ViewerController>> {
    tab_manager.borrow().active_controller()
}

// Arrastar o divisor até aqui esconde a barra; os limites e a
// largura de reabertura são os da barra do documento ativo
// (ver sidebar::sidebar_min_width).
pub(crate) const SIDEBAR_HIDE_THRESHOLD: i32 = 100;

pub(crate) fn build_ui(app: &adw::Application) -> Option<Rc<ViewerController>> {
    let (poppler, printer) = match crate::app::new_worker_pair() {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("{error}");
            app.quit();
            return None;
        }
    };

    let crate::window_parts::WindowChromeParts {
        window,
        shell,
        hamburger_button,
        menu_box,
        menu_popover,
        header,
        title,
        sidebar_button,
        open_button,
        properties_button,
        print_button,
        toolbar_host,
        search_host,
        last_directory,
        toast_overlay,
        notebook,
        tab_manager,
    } = crate::window_parts::build_chrome(app);

    let initial = create_document_controller(DocumentControllerParams {
        app: app.clone(),
        window: &window,
        poppler: poppler.clone(),
        printer: printer.clone(),
        tab_manager: tab_manager.clone(),
        initial_path: None,
        title: title.clone(),
        print_button: print_button.clone(),
        toolbar_host: toolbar_host.clone(),
        search_host: search_host.clone(),
        toast_overlay: toast_overlay.clone(),
    });
    toolbar_host.append(&initial.widgets.toolbar);
    search_host.append(&initial.widgets.search_bar);
    crate::window_parts::wire_print_button(&print_button, &tab_manager, &printer);

    // Sem aviso de inicialização aqui: a barra de status vive no
    // controlador do documento (invisível sem documento, e o status da
    // renderização a sobrescreveria de imediato com documento). A falta
    // do CUPS é avisada onde importa: no diálogo de impressão e na
    // falha rápida de `submit_print_with_options`, antes de renderizar.

    let (sidebar, auxiliary_sidebar) =
        crate::window_parts::build_sidebars(&initial, &tab_manager, &poppler);

    let (document_stack, document_paned, _content_paned) = crate::window_parts::build_layout(
        &notebook,
        &sidebar,
        &auxiliary_sidebar,
        &shell,
        &header,
        &toolbar_host,
        &search_host,
    );

    let (base_open_context, update_empty_state) = crate::window_parts::build_empty_state(
        &poppler,
        &printer,
        app,
        &window,
        &document_stack,
        &tab_manager,
        &toolbar_host,
        &search_host,
        &print_button,
        &properties_button,
        &title,
        &last_directory,
        &toast_overlay,
    );

    crate::window_parts::install_drop_target(&window, &base_open_context);

    crate::window_parts::install_window_keys(
        &window,
        &tab_manager,
        &base_open_context,
        &last_directory,
        &toast_overlay,
    );
    let sidebar_toggle = sidebar.clone();
    sidebar_button.connect_clicked(move |_| {
        crate::main_menu::toggle_sidebar_visibility(&sidebar_toggle);
    });

    crate::window_parts::install_main_menu(&crate::window_parts::MenuInstall {
        tab_manager: tab_manager.clone(),
        base_open_context: base_open_context.clone(),
        last_directory: last_directory.clone(),
        sidebar: sidebar.clone(),
        auxiliary_sidebar: auxiliary_sidebar.clone(),
        document_paned: document_paned.clone(),
        window: window.clone(),
        update_empty_state: update_empty_state.clone(),
        menu_popover: menu_popover.clone(),
        shell: shell.clone(),
        header: header.clone(),
        hamburger_button: hamburger_button.clone(),
        menu_box: menu_box.clone(),
        toolbar_host: toolbar_host.clone(),
        search_host: search_host.clone(),
    });

    crate::window_parts::wire_header_and_close(
        &properties_button,
        &open_button,
        &window,
        &tab_manager,
        &base_open_context,
        &last_directory,
        &poppler,
        &printer,
    );
    toast_overlay.set_child(Some(&shell));
    window.set_content(Some(&toast_overlay));
    // Sessão de abas por último, com menu/barra/miniaturas já
    // ligados: cada aba restaurada aciona os hooks como uma
    // abertura normal, e a ativa final é a que estava ativa.
    crate::window_parts::restore_tab_session(&base_open_context);
    window.present();
    Some(initial)
}

pub(crate) fn create_document_controller(
    params: DocumentControllerParams<'_>,
) -> Rc<ViewerController> {
    crate::tab_build::create_document_controller(params)
}
