use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk4 as gtk;
use gtk4::cairo::ImageSurface;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::app::ViewerController;
use crate::cache::LruCache;
use crate::document_actions::{
    open_paths_with_feedback, show_open_dialog, split_dropped_paths, OpenDocumentContext,
};
use crate::document_tabs::DocumentTabManager;
use crate::keyboard::KeyAction;
use crate::layout::{
    cairo_search_highlight_rects, continuous_page_at_offset_for_sizes, continuous_page_tops,
    rotated_size, snap_pixel, CONTINUOUS_SIDE_MARGIN,
};
use crate::printing::PrintService;
use crate::session::{
    last_directory_for_home_path, last_window_geometry_for_home_path,
    last_window_state_for_home_path, load_recent_documents, newest_valid_recent_document,
    remember_last_document, remember_window_geometry, remember_window_state,
    should_resume_last_document,
};
use crate::sidebar::{build_sidebar, SidebarBuildContext};
use crate::ui_commands::{dispatch_ui_command, UiCommand};
use crate::ui_helpers::action_button;
use crate::viewer_state::{LayoutMode, ViewerState, DEFAULT_ZOOM};

pub(crate) struct DocumentControllerParams<'a> {
    pub app: adw::Application,
    pub window: &'a adw::ApplicationWindow,
    pub renderer: Rc<crate::engine::PdfRenderer>,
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

fn create_menu_button(label: &str) -> (gtk::MenuButton, gtk::Box) {
    let button = gtk::MenuButton::new();
    button.set_label(label);
    button.set_has_frame(false);
    button.set_always_show_arrow(false);

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);

    let popover = gtk::Popover::new();
    popover.set_child(Some(&menu_box));
    button.set_popover(Some(&popover));

    (button, menu_box)
}

fn append_menu_item_with_icon<F>(
    menu_box: &gtk::Box,
    icon_name: &str,
    label: &str,
    on_click: F,
) -> gtk::Button
where
    F: Fn() + 'static,
{
    append_menu_item_full(menu_box, Some(icon_name), label, None, on_click)
}

fn append_menu_separator(menu_box: &gtk::Box) {
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.set_margin_start(6);
    sep.set_margin_end(6);
    sep.set_margin_top(4);
    sep.set_margin_bottom(4);
    menu_box.append(&sep);
}

/// Botão hambúrguer do menu principal: menu oculto atrás dele,
/// lista plana, sem setinhas de submenu.
fn create_hamburger_button() -> (gtk::MenuButton, gtk::Box, gtk::Popover) {
    let button = gtk::MenuButton::new();
    button.set_icon_name("gpdfview-menu-2-symbolic");
    button.set_has_frame(false);
    button.set_always_show_arrow(false);
    button.set_tooltip_text(Some("Menu"));

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);
    menu_box.set_size_request(280, -1);

    let popover = gtk::Popover::new();
    popover.set_child(Some(&menu_box));
    button.set_popover(Some(&popover));

    (button, menu_box, popover)
}

fn append_menu_section_label(menu_box: &gtk::Box, label: &str) {
    let title = gtk::Label::new(Some(label));
    title.set_xalign(0.0);
    title.set_margin_start(10);
    title.set_margin_top(6);
    title.set_margin_bottom(2);
    title.add_css_class("dim-label");
    title.add_css_class("caption-heading");
    menu_box.append(&title);
}

fn append_menu_item<F>(menu_box: &gtk::Box, label: &str, on_click: F) -> gtk::Button
where
    F: Fn() + 'static,
{
    append_menu_item_with_shortcut(menu_box, label, None, on_click)
}

fn append_menu_item_with_shortcut<F>(
    menu_box: &gtk::Box,
    label: &str,
    shortcut: Option<&str>,
    on_click: F,
) -> gtk::Button
where
    F: Fn() + 'static,
{
    append_menu_item_full(menu_box, None, label, shortcut, on_click)
}

fn append_menu_item_full<F>(
    menu_box: &gtk::Box,
    icon_name: Option<&str>,
    label: &str,
    shortcut: Option<&str>,
    on_click: F,
) -> gtk::Button
where
    F: Fn() + 'static,
{
    let item = gtk::Button::new();
    item.set_halign(gtk::Align::Fill);
    item.set_hexpand(true);
    item.set_has_frame(false);
    item.add_css_class("flat");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.set_halign(gtk::Align::Fill);
    content.set_hexpand(true);
    if let Some(icon_name) = icon_name {
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(16);
        content.append(&icon);
    }
    let title = gtk::Label::new(Some(label));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    content.append(&title);
    if let Some(shortcut) = shortcut.filter(|shortcut| !shortcut.is_empty()) {
        let key = gtk::Label::new(Some(shortcut));
        key.set_xalign(1.0);
        key.add_css_class("dim-label");
        content.append(&key);
    }
    item.set_child(Some(&content));
    item.connect_clicked(move |_| on_click());
    // Item de menu fecha o menu: sem isso o popover fica aberto
    // sobre o documento depois do clique.
    item.connect_clicked(|button| {
        let mut ancestor = button.clone().upcast::<gtk::Widget>();
        while let Some(parent) = ancestor.parent() {
            if let Ok(popover) = parent.clone().downcast::<gtk::Popover>() {
                popover.popdown();
                break;
            }
            ancestor = parent;
        }
    });
    menu_box.append(&item);
    item
}

fn menu_shortcut_label(item: &gtk::Button) -> Option<gtk::Label> {
    item.child()?
        .downcast::<gtk::Box>()
        .ok()?
        .last_child()?
        .downcast::<gtk::Label>()
        .ok()
}

/// Toggles the thumbnail sidebar. Window-level: it needs no document,
/// so it bypasses `dispatch_ui_command` (B4).
fn toggle_sidebar_visibility(sidebar: &gtk::Box) {
    sidebar.set_visible(!sidebar.is_visible());
}

/// The controller of the currently active tab, or `None` when no tab
/// is open (B4). Callers do nothing when there is no active tab —
/// falling back to the first controller ever created acted on the
/// wrong (possibly detached) document.
fn active_controller(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
) -> Option<Rc<ViewerController>> {
    tab_manager.borrow().active_controller()
}

const SIDEBAR_DEFAULT_WIDTH: i32 = 248;
// Largura mínima legível do painel de miniaturas: o divisor não
// encolhe abaixo dela (só esconde se arrastar bem mais).
const SIDEBAR_MIN_WIDTH: i32 = 236;
const SIDEBAR_HIDE_THRESHOLD: i32 = 100;

pub(crate) fn build_ui(app: &adw::Application) -> Option<Rc<ViewerController>> {
    let (renderer, printer) = match crate::app::new_worker_pair() {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("{error}");
            app.quit();
            return None;
        }
    };

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("gpdfview")
        .default_width(1080)
        .default_height(760)
        .build();
    if let Some((width, height)) = last_window_geometry_for_home_path() {
        window.set_default_size(width, height);
        remember_window_geometry(width, height);
    } else {
        remember_window_geometry(1080, 760);
    }
    if last_window_state_for_home_path() == Some(true) {
        window.maximize();
    }

    let shell = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let (hamburger_button, menu_box, menu_popover) = create_hamburger_button();
    let header = gtk::HeaderBar::new();
    let title = gtk::Label::new(Some("gpdfview"));
    header.set_title_widget(Some(&title));

    let sidebar_button = action_button(
        "gpdfview-layout-sidebar-symbolic",
        "Alternar painel de miniaturas",
    );
    header.pack_start(&sidebar_button);
    let open_button = action_button("gpdfview-folder-open-symbolic", "Abrir um documento PDF");
    header.pack_start(&open_button);
    let properties_button =
        action_button("gpdfview-file-info-symbolic", "Propriedades do documento");
    header.pack_end(&hamburger_button);
    header.pack_end(&properties_button);
    let print_button = action_button(
        "gpdfview-printer-symbolic",
        "Enviar o PDF atual para a impressora padrão",
    );
    print_button.set_sensitive(false);
    header.pack_end(&print_button);

    let toolbar_host = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let search_host = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    search_host.set_visible(false);

    let last_directory = last_directory_for_home_path();

    // Toasts por cima de tudo: feedback visível mesmo sem
    // documento, onde a barra de status não aparece.
    let toast_overlay = adw::ToastOverlay::new();

    let notebook = gtk::Notebook::new();
    notebook.set_scrollable(true);
    notebook.set_show_border(false);
    notebook.set_show_tabs(false);
    notebook.set_tab_pos(gtk::PositionType::Top);
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);

    let tab_manager = Rc::new(RefCell::new(DocumentTabManager::new(notebook.clone())));

    let initial = create_document_controller(DocumentControllerParams {
        app: app.clone(),
        window: &window,
        renderer: renderer.clone(),
        printer: printer.clone(),
        tab_manager: tab_manager.clone(),
        initial_path: None,
        title: title.clone(),
        print_button: print_button.clone(),
        toolbar_host: toolbar_host.clone(),
        search_host: search_host.clone(),
        toast_overlay: toast_overlay.clone(),
    });
    toolbar_host.append(&initial.toolbar);
    search_host.append(&initial.search_bar);
    {
        let print_manager = tab_manager.clone();
        let printer = printer.clone();
        print_button.connect_clicked(move |_| {
            // Enquanto houver impressão em andamento, o botão cancela.
            if printer.has_active_job() {
                if let Some(controller) = active_controller(&print_manager) {
                    controller.cancel_print();
                }
            } else {
                if let Some(controller) = active_controller(&print_manager) {
                    controller.submit_print();
                }
            }
        });
    }

    // Sem aviso de inicialização aqui: a barra de status vive no
    // controlador do documento (invisível sem documento, e o status da
    // renderização a sobrescreveria de imediato com documento). A falta
    // do CUPS é avisada onde importa: no diálogo de impressão e na
    // falha rápida de `submit_print_with_options`, antes de renderizar.

    if should_resume_last_document() {
        let restore_path = crate::session::last_opened_document()
            .or_else(|| newest_valid_recent_document(&load_recent_documents()));
        if let Some(path) = restore_path {
            let title_text = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Documento")
                .to_string();
            tab_manager
                .borrow()
                .add_tab_with_path(&initial.root, &title_text, Some(path.clone()));
            tab_manager
                .borrow()
                .register_controller(&initial.root, initial.clone());
            initial.open_document(path);
        }
    }

    let (sidebar, auxiliary_sidebar) = build_sidebar(&SidebarBuildContext {
        tab_manager: tab_manager.clone(),
        controller: initial.clone(),
    });
    sidebar.set_visible(true);
    auxiliary_sidebar.set_visible(false);

    // Sem documento, o lugar do notebook é o estado vazio (Abrir +
    // recentes); com documento, o notebook. A troca segue o número
    // de abas.
    let document_stack = gtk::Stack::new();
    document_stack.set_hexpand(true);
    document_stack.set_vexpand(true);
    document_stack.add_named(&notebook, Some("document"));

    let document_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    document_paned.set_start_child(Some(&document_stack));
    document_paned.set_end_child(Some(&auxiliary_sidebar));
    document_paned.set_resize_start_child(true);
    document_paned.set_resize_end_child(false);
    document_paned.set_shrink_start_child(false);
    // O painel auxiliar não encolhe abaixo da largura mínima
    // legível dele (220 px) ao arrastar o divisor.
    document_paned.set_shrink_end_child(false);
    document_paned.set_position(820);

    let content_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    content_paned.set_start_child(Some(&sidebar));
    content_paned.set_end_child(Some(&document_paned));
    content_paned.set_resize_start_child(false);
    content_paned.set_resize_end_child(true);
    content_paned.set_shrink_start_child(true);
    content_paned.set_shrink_end_child(false);
    content_paned.set_position(SIDEBAR_DEFAULT_WIDTH);

    let sidebar_for_resize = sidebar.clone();
    let paned_for_resize = content_paned.clone();
    let sidebar_adjusting = Rc::new(Cell::new(false));
    let resize_adjusting = sidebar_adjusting.clone();
    content_paned.connect_position_notify(move |paned| {
        if resize_adjusting.get() || !sidebar_for_resize.is_visible() {
            return;
        }

        let current = paned.position();
        if current <= SIDEBAR_HIDE_THRESHOLD {
            resize_adjusting.set(true);
            sidebar_for_resize.set_visible(false);
            paned_for_resize.set_position(0);
            resize_adjusting.set(false);
            return;
        }

        if current < SIDEBAR_MIN_WIDTH {
            resize_adjusting.set(true);
            paned_for_resize.set_position(SIDEBAR_MIN_WIDTH);
            resize_adjusting.set(false);
        }
    });

    let paned_for_visibility = content_paned.clone();
    let visibility_adjusting = sidebar_adjusting.clone();
    sidebar.connect_visible_notify(move |panel| {
        if visibility_adjusting.get() || !panel.is_visible() {
            return;
        }
        visibility_adjusting.set(true);
        let restored = if paned_for_visibility.position() <= SIDEBAR_HIDE_THRESHOLD {
            SIDEBAR_DEFAULT_WIDTH
        } else {
            paned_for_visibility.position().max(SIDEBAR_MIN_WIDTH)
        };
        paned_for_visibility.set_position(restored);
        visibility_adjusting.set(false);
    });
    shell.append(&header);
    shell.append(&toolbar_host);
    shell.append(&content_paned);
    shell.append(&search_host);

    // Contexto de abertura compartilhado: estado vazio, recentes e
    // arrastar-e-soltar abrem pelo mesmo caminho, com o mesmo
    // feedback de erro.
    let base_open_context = OpenDocumentContext {
        renderer: renderer.clone(),
        printer: printer.clone(),
        app: app.clone(),
        window: window.clone(),
        tab_manager: tab_manager.clone(),
        title_label: title.clone(),
        print_button: print_button.clone(),
        toolbar_host: toolbar_host.clone(),
        search_host: search_host.clone(),
        toast_overlay: toast_overlay.clone(),
    };
    let empty_open_context = base_open_context.clone();
    let empty_last_directory = last_directory.clone();
    let empty_tab_manager = tab_manager.clone();
    let empty_state = Rc::new(crate::empty_state::EmptyState::new(
        Rc::new(move || {
            show_open_dialog(
                empty_open_context.clone(),
                active_controller(&empty_tab_manager),
                empty_last_directory.clone(),
            );
        }),
        Rc::new({
            let context = base_open_context.clone();
            move |path| {
                open_paths_with_feedback(&context, vec![path]);
            }
        }),
    ));
    document_stack.add_named(&empty_state.root, Some("empty"));

    // Coerência sem documento: estado vazio no lugar do notebook,
    // toolbar e botões de documento desabilitados, busca escondida.
    let update_empty_state: Rc<dyn Fn()> = Rc::new({
        let document_stack = document_stack.clone();
        let tab_manager = tab_manager.clone();
        let toolbar_host = toolbar_host.clone();
        let search_host = search_host.clone();
        let print_button = print_button.clone();
        let properties_button = properties_button.clone();
        let title = title.clone();
        let empty_state = empty_state.clone();
        move || {
            let has_document = tab_manager.borrow().tab_count() > 0;
            if has_document {
                document_stack.set_visible_child_name("document");
            } else {
                empty_state.refresh();
                document_stack.set_visible_child_name("empty");
                search_host.set_visible(false);
                title.set_text("gpdfview");
            }
            toolbar_host.set_sensitive(has_document);
            properties_button.set_sensitive(has_document);
            if !has_document {
                print_button.set_sensitive(false);
            }
        }
    });
    tab_manager.borrow().subscribe_tabs_changed({
        let update_empty_state = update_empty_state.clone();
        move || update_empty_state()
    });
    update_empty_state();

    // Arrastar-e-soltar PDFs na janela (gerenciador de arquivos).
    let drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    let drop_context = base_open_context.clone();
    drop_target.connect_drop(move |_, value, _, _| {
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let paths: Vec<PathBuf> = file_list
            .files()
            .iter()
            .filter_map(|file| file.path())
            .collect();
        let (pdfs, rejected) = split_dropped_paths(paths);
        if pdfs.is_empty() {
            drop_context
                .toast_overlay
                .add_toast(adw::Toast::new("Solte um arquivo PDF para abrir."));
            return false;
        }
        if !rejected.is_empty() {
            drop_context.toast_overlay.add_toast(adw::Toast::new(
                "Só arquivos PDF são abertos; os demais foram ignorados.",
            ));
        }
        open_paths_with_feedback(&drop_context, pdfs) > 0
    });
    window.add_controller(drop_target);

    // Atalhos da janela (Ctrl+P, Ctrl+O, Ctrl+F): valem
    // com qualquer foco — inclusive no estado vazio e depois de
    // clicar numa miniatura. As teclas de leitura continuam no
    // canvas (atalhos completos são a Fase 6). Se o canvas já
    // tratou, a propagação para aqui não chega.
    let window_keys = gtk::EventControllerKey::new();
    let keys_tab_manager = tab_manager.clone();
    let keys_context = base_open_context.clone();
    let keys_last_directory = last_directory.clone();
    let keys_toast_overlay = toast_overlay.clone();
    window_keys.connect_key_pressed(move |_, keyval, _, state| {
        let key_name = keyval.name().unwrap_or_default();
        let action = crate::session::with_current_app_settings(|settings| {
            crate::keyboard::resolve_key_action_with_settings(&key_name, state.bits(), settings)
        });
        match action {
            Some(KeyAction::Print) => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.submit_print();
                } else {
                    keys_toast_overlay.add_toast(adw::Toast::new("Abra um PDF antes de imprimir."));
                }
                gtk::glib::Propagation::Stop
            }
            Some(KeyAction::OpenFile) => {
                show_open_dialog(
                    keys_context.clone(),
                    active_controller(&keys_tab_manager),
                    keys_last_directory.clone(),
                );
                gtk::glib::Propagation::Stop
            }
            Some(KeyAction::FocusSearch) => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.show_search();
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            }
            _ => gtk::glib::Propagation::Proceed,
        }
    });
    window.add_controller(window_keys);
    let open_tab_manager = tab_manager.clone();
    let sidebar_toggle = sidebar.clone();
    sidebar_button.connect_clicked(move |_| {
        toggle_sidebar_visibility(&sidebar_toggle);
    });

    // Menu hambúrguer enxuto, lista plana sem setinhas: só o
    // essencial do objetivo (abrir e imprimir rápido). O resto vive
    // nos botões visíveis, na barra de busca e nos atalhos.
    let menu_shortcuts = crate::session::current_app_settings().shortcuts;
    let menu_open_context = base_open_context.clone();
    let menu_open_tab_manager = open_tab_manager.clone();
    let menu_last_directory = last_directory.clone();
    let file_open_item = append_menu_item_full(
        &menu_box,
        Some("gpdfview-folder-open-symbolic"),
        "Abrir PDF...",
        menu_shortcuts.get("open_file").map(String::as_str),
        move || {
            show_open_dialog(
                menu_open_context.clone(),
                active_controller(&menu_open_tab_manager),
                menu_last_directory.clone(),
            );
        },
    );
    // Recentes direto na lista (sem submenu), refeitos a cada
    // abertura do menu para refletir o último documento aberto.
    let recents_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.append(&recents_box);
    {
        let recents_context = base_open_context.clone();
        let recents_box = recents_box.clone();
        menu_popover.connect_show(move |_| {
            while let Some(child) = recents_box.first_child() {
                recents_box.remove(&child);
            }
            let recents: Vec<PathBuf> = load_recent_documents()
                .into_iter()
                .filter(|path| path.is_file())
                .take(5)
                .collect();
            if recents.is_empty() {
                return;
            }
            append_menu_section_label(&recents_box, "Recentes");
            for path in recents {
                let label = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("Documento")
                    .to_string();
                let context = recents_context.clone();
                let tooltip = path.to_string_lossy().into_owned();
                let item = append_menu_item_full(
                    &recents_box,
                    Some("gpdfview-history-symbolic"),
                    &label,
                    None,
                    move || {
                        open_paths_with_feedback(&context, vec![path.clone()]);
                    },
                );
                item.set_tooltip_text(Some(&tooltip));
            }
        });
    }
    append_menu_separator(&menu_box);
    let menu_print_manager = tab_manager.clone();
    let file_print_item = append_menu_item_full(
        &menu_box,
        Some("gpdfview-printer-symbolic"),
        "Imprimir",
        menu_shortcuts.get("print").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&menu_print_manager) {
                controller.submit_print();
            }
        },
    );
    let menu_search_manager = tab_manager.clone();
    let edit_focus_item = append_menu_item_full(
        &menu_box,
        Some("gpdfview-search-symbolic"),
        "Buscar no documento",
        menu_shortcuts.get("focus_search").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&menu_search_manager) {
                dispatch_ui_command(controller, UiCommand::FocusSearch);
            }
        },
    );
    let jump_page_manager = tab_manager.clone();
    let jump_page_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-corner-up-right-symbolic",
        "Ir para página...",
        move || {
            if let Some(controller) = active_controller(&jump_page_manager) {
                dispatch_ui_command(controller, UiCommand::JumpToPage);
            }
        },
    );
    append_menu_separator(&menu_box);
    append_menu_section_label(&menu_box, "Exibição");
    let mut doc_sensitive_items: Vec<gtk::Button> =
        vec![file_print_item.clone(), jump_page_item.clone()];
    for (icon, label, mode) in [
        (
            "gpdfview-file-symbolic",
            "Página única",
            crate::viewer_state::LayoutMode::SinglePage,
        ),
        (
            "gpdfview-layout-rows-symbolic",
            "Contínuo",
            crate::viewer_state::LayoutMode::Continuous,
        ),
        (
            "gpdfview-columns-2-symbolic",
            "Duas páginas",
            crate::viewer_state::LayoutMode::TwoPage,
        ),
    ] {
        let manager = tab_manager.clone();
        let item = append_menu_item_with_icon(&menu_box, icon, label, move || {
            if let Some(controller) = active_controller(&manager) {
                controller.set_layout_mode(mode);
            }
        });
        doc_sensitive_items.push(item);
    }
    let fit_w_manager = tab_manager.clone();
    let fit_width_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-arrows-horizontal-symbolic",
        "Ajustar à largura",
        move || {
            if let Some(controller) = active_controller(&fit_w_manager) {
                dispatch_ui_command(controller, UiCommand::FitWidth);
            }
        },
    );
    doc_sensitive_items.push(fit_width_item);
    let fit_p_manager = tab_manager.clone();
    let fit_page_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-frame-symbolic",
        "Ajustar à página",
        move || {
            if let Some(controller) = active_controller(&fit_p_manager) {
                dispatch_ui_command(controller, UiCommand::FitPage);
            }
        },
    );
    doc_sensitive_items.push(fit_page_item);
    // Zoom numa linha só de botões pequenos, sem submenu.
    let zoom_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    zoom_row.set_margin_start(10);
    zoom_row.set_margin_end(10);
    zoom_row.set_margin_top(4);
    zoom_row.set_margin_bottom(4);
    let zoom_label = gtk::Label::new(Some("Zoom"));
    zoom_label.add_css_class("dim-label");
    zoom_row.append(&zoom_label);
    for (scale, label) in [
        (0.5, "50%"),
        (0.75, "75%"),
        (1.0, "100%"),
        (1.5, "150%"),
        (2.0, "200%"),
    ] {
        let manager = tab_manager.clone();
        let button = gtk::Button::with_label(label);
        button.set_has_frame(false);
        button.set_hexpand(true);
        button.connect_clicked(move |button| {
            if let Some(controller) = active_controller(&manager) {
                dispatch_ui_command(controller, UiCommand::ZoomPreset(scale));
            }
            let mut ancestor = button.clone().upcast::<gtk::Widget>();
            while let Some(parent) = ancestor.parent() {
                if let Ok(popover) = parent.clone().downcast::<gtk::Popover>() {
                    popover.popdown();
                    break;
                }
                ancestor = parent;
            }
        });
        zoom_row.append(&button);
        doc_sensitive_items.push(button);
    }
    menu_box.append(&zoom_row);
    append_menu_separator(&menu_box);
    let menu_sidebar = sidebar.clone();
    let view_sidebar_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-layout-sidebar-symbolic",
        "Alternar miniaturas",
        move || {
            toggle_sidebar_visibility(&menu_sidebar);
        },
    );
    let auxiliary_sidebar = auxiliary_sidebar.clone();
    let auxiliary_paned = document_paned.clone();
    let view_auxiliary_sidebar_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-file-info-symbolic",
        "Alternar sumário e detalhes",
        move || {
            let visible = !auxiliary_sidebar.is_visible();
            auxiliary_sidebar.set_visible(visible);
            if visible {
                let width = auxiliary_paned.width();
                if width > 260 {
                    auxiliary_paned.set_position(width - 240);
                }
            }
        },
    );
    let file_close_manager = tab_manager.clone();
    let file_close_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-x-symbolic",
        "Fechar documento",
        move || {
            if let Some(controller) = active_controller(&file_close_manager) {
                dispatch_ui_command(controller, UiCommand::CloseActiveDocument);
            }
        },
    );
    doc_sensitive_items.push(file_close_item);
    append_menu_separator(&menu_box);
    let menu_settings_manager = tab_manager.clone();
    let settings_window = window.clone();
    let help_settings_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-settings-symbolic",
        "Configurações",
        move || {
            // Configurações não precisam de documento: abrem com o
            // controlador ativo quando houver, sem ele caso contrário.
            let settings = crate::session::current_app_settings();
            let dialog = crate::dialogs::build_settings_dialog(
                &settings_window,
                settings,
                active_controller(&menu_settings_manager).map(|controller| (*controller).clone()),
            );
            dialog.present();
        },
    );
    let about_window = window.clone();
    let help_about_item = append_menu_item_with_icon(
        &menu_box,
        "gpdfview-info-circle-symbolic",
        "Sobre",
        move || {
            crate::dialogs::show_about_dialog(&about_window);
        },
    );
    let quit_app = app.clone();
    let quit_item =
        append_menu_item_with_icon(&menu_box, "gpdfview-logout-symbolic", "Sair", move || {
            quit_app.quit();
        });

    let mut shortcut_label_map = HashMap::new();
    for (action, item) in [
        ("open_file", &file_open_item),
        ("focus_search", &edit_focus_item),
        ("print", &file_print_item),
    ] {
        if let Some(label) = menu_shortcut_label(item) {
            shortcut_label_map.insert(action.to_string(), label);
        }
    }
    let shortcut_labels = Rc::new(RefCell::new(shortcut_label_map));
    let observed_shortcut_controllers =
        Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));

    // Itens sempre ativos e itens que só fazem sentido com
    // documento aberto (nascem desabilitados no estado vazio; o
    // hook de aba ativa os habilita ao abrir).
    let _always_enabled_items = [
        file_open_item,
        edit_focus_item,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
        help_settings_item,
        help_about_item,
        quit_item,
    ];
    let doc_sensitive_items = Rc::new(doc_sensitive_items);
    let initially_has_document = tab_manager.borrow().tab_count() > 0;
    for item in doc_sensitive_items.iter() {
        item.set_sensitive(initially_has_document);
    }
    let active_toolbar_host = toolbar_host.clone();
    let active_search_host = search_host.clone();
    let menu_shortcut_labels = shortcut_labels.clone();
    let observed_doc_controllers = Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));
    tab_manager
        .borrow()
        .subscribe_active_controller(move |controller| {
            // Lembrar a última aba: trocar de aba atualiza qual
            // documento reabre na próxima vez.
            if let Some(path) = controller.state.borrow().path.clone() {
                remember_last_document(&path);
            }
            if let Some(current_toolbar) = active_toolbar_host.first_child() {
                active_toolbar_host.remove(&current_toolbar);
            }
            active_toolbar_host.append(&controller.toolbar);
            if let Some(current_search_bar) = active_search_host.first_child() {
                active_search_host.remove(&current_search_bar);
            }
            active_search_host.append(&controller.search_bar);
            let has_document = controller.state.borrow().path.is_some();
            active_search_host.set_visible(has_document && controller.search_bar.is_visible());
            active_toolbar_host.set_sensitive(has_document);
            for item in doc_sensitive_items.iter() {
                item.set_sensitive(has_document);
            }
            // Trocar de aba em modo fit: a área visível pode ter
            // mudado de tamanho enquanto a aba estava escondida.
            if has_document {
                crate::navigation::refit_if_needed(&controller);
            }
            // B30: stable controller id — the old code keyed the
            // "observed" sets by the address of `controller.state`,
            // which a reused allocation could collide with.
            let controller_id = controller.id;
            if observed_shortcut_controllers
                .borrow_mut()
                .insert(controller_id)
            {
                let weak_labels = Rc::downgrade(&menu_shortcut_labels);
                controller.subscribe_shortcut_settings_changes(move |shortcuts| {
                    if let Some(labels) = weak_labels.upgrade() {
                        for (action, label) in labels.borrow().iter() {
                            if let Some(shortcut) = shortcuts.get(action) {
                                label.set_text(shortcut);
                            }
                        }
                    }
                });
            }
            if observed_doc_controllers.borrow_mut().insert(controller_id) {
                let state = Rc::downgrade(&controller.state);
                // B42: os itens dependentes de documento atualizam a
                // cada mudança de estado, não só ao trocar de aba —
                // senão ficavam desabilitados após o primeiro abrir.
                let doc_sensitive_items = doc_sensitive_items.clone();
                controller.subscribe_state_changes(move || {
                    let Some(state) = state.upgrade() else {
                        return;
                    };
                    let has_document = state.borrow().path.is_some();
                    for item in doc_sensitive_items.iter() {
                        item.set_sensitive(has_document);
                    }
                });
            }
        });

    let properties_manager = tab_manager.clone();
    properties_button.connect_clicked(move |_| {
        if let Some(controller) = active_controller(&properties_manager) {
            dispatch_ui_command(controller, UiCommand::ShowDocumentProperties);
        }
    });
    open_button.connect_clicked({
        let open_context = base_open_context.clone();
        let open_tab_manager = open_tab_manager.clone();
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
    let close_renderer = renderer.clone();
    let close_printer = printer.clone();
    window.connect_close_request(move |win| {
        // Application shutdown is the only place the shared render
        // and print workers stop; closing a tab unregisters its owner.
        close_renderer.shutdown();
        close_printer.shutdown();
        // Lembrar a última aba: o documento da aba ativa é o que
        // reabre (se a configuração estiver ligada). A preferência
        // em si não é tocada aqui.
        if let Some(controller) = active_controller(&close_tab_manager) {
            if let Some(path) = controller.state.borrow().path.clone() {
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
    toast_overlay.set_child(Some(&shell));
    window.set_content(Some(&toast_overlay));
    window.present();
    Some(initial)
}

pub(crate) fn create_document_controller(
    params: DocumentControllerParams<'_>,
) -> Rc<ViewerController> {
    let DocumentControllerParams {
        app,
        window,
        renderer,
        printer,
        tab_manager,
        initial_path,
        title,
        print_button,
        toolbar_host,
        search_host,
        toast_overlay,
    } = params;
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    toolbar.set_hexpand(true);
    toolbar.set_margin_top(2);
    toolbar.set_margin_bottom(2);
    toolbar.set_margin_start(8);
    toolbar.set_margin_end(8);

    let previous_button = action_button("gpdfview-chevron-left-symbolic", "Página anterior");
    previous_button.set_sensitive(false);
    let page_spin = gtk::SpinButton::with_range(1.0, 1.0, 1.0);
    page_spin.set_sensitive(false);
    page_spin.set_width_chars(5);
    let page_indicator = gtk::Stack::new();
    page_indicator.set_transition_duration(0);
    let empty_page_indicator = gtk::Label::new(Some("—"));
    empty_page_indicator.set_width_chars(5);
    page_indicator.add_named(&empty_page_indicator, Some("empty"));
    page_indicator.add_named(&page_spin, Some("page"));
    page_indicator.set_visible_child_name("empty");
    let page_total = gtk::Label::new(Some("/ 0"));
    let next_button = action_button("gpdfview-chevron-right-symbolic", "Próxima página");
    next_button.set_sensitive(false);
    let search_open_button = action_button(
        "gpdfview-list-search-symbolic",
        "Mostrar busca no documento",
    );
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Buscar no documento"));
    search_entry.set_hexpand(true);
    let search_button = action_button("gpdfview-search-symbolic", "Buscar no documento inteiro");
    let prev_match = action_button("gpdfview-chevron-up-symbolic", "Ocorrência anterior");
    let next_match = action_button("gpdfview-chevron-down-symbolic", "Próxima ocorrência");
    let search_case_sensitive =
        gtk::CheckButton::with_label("Diferenciar maiúsculas de minúsculas");
    search_case_sensitive.set_tooltip_text(Some("Diferenciar maiúsculas de minúsculas"));
    let search_whole_words = gtk::CheckButton::with_label("Palavras inteiras");
    let search_highlight_all = gtk::CheckButton::with_label("Destacar tudo");
    search_whole_words.set_tooltip_text(Some("Encontrar somente palavras inteiras"));
    search_highlight_all.set_tooltip_text(Some("Destacar todas as ocorrências na página"));
    prev_match.set_sensitive(false);
    next_match.set_sensitive(false);
    let zoom_out = action_button("gpdfview-zoom-out-symbolic", "Reduzir zoom");
    let (zoom_button, zoom_menu_box) = create_menu_button("—");
    zoom_button.set_has_frame(true);
    zoom_button.set_tooltip_text(Some("Escolher nível de zoom"));
    zoom_button.set_size_request(88, -1);
    zoom_button.set_sensitive(false);
    let zoom_in = action_button("gpdfview-zoom-in-symbolic", "Ampliar zoom");
    // Ícone igual nos dois era indistinguível: rótulo curto junto.
    let fit_width = gtk::Button::new();
    fit_width.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.append(&gtk::Image::from_icon_name(
            "gpdfview-arrows-horizontal-symbolic",
        ));
        row.append(&gtk::Label::new(Some("Largura")));
        row
    }));
    fit_width.set_has_frame(false);
    fit_width.set_tooltip_text(Some("Ajustar à largura (modo persistente)"));
    let fit_page = gtk::Button::new();
    fit_page.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.append(&gtk::Image::from_icon_name("gpdfview-frame-symbolic"));
        row.append(&gtk::Label::new(Some("Página")));
        row
    }));
    fit_page.set_has_frame(false);
    fit_page.set_tooltip_text(Some("Ajustar à página inteira (modo persistente)"));
    let layout_toggle = gtk::Button::with_label("Página única");
    layout_toggle.set_tooltip_text(Some("Alternar entre página única, contínuo e duas páginas"));
    let rotate_left = action_button(
        "gpdfview-rotate-counterclockwise-symbolic",
        "Girar à esquerda",
    );
    let rotate_right = action_button("gpdfview-rotate-clockwise-symbolic", "Girar à direita");
    let close_search_button = action_button("gpdfview-x-symbolic", "Fechar busca");

    let search_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    search_bar.add_css_class("toolbar");
    search_bar.set_margin_start(8);
    search_bar.set_margin_end(8);
    search_bar.set_margin_top(4);
    search_bar.set_margin_bottom(4);
    search_bar.append(&search_entry);
    search_bar.append(&search_button);
    search_bar.append(&search_case_sensitive);
    search_bar.append(&search_whole_words);
    search_bar.append(&search_highlight_all);
    search_bar.append(&prev_match);
    search_bar.append(&next_match);
    search_bar.append(&close_search_button);
    search_bar.set_visible(false);

    toolbar.append(&previous_button);
    toolbar.append(&page_indicator);
    toolbar.append(&page_total);
    toolbar.append(&next_button);
    toolbar.append(&search_open_button);
    toolbar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_button);
    toolbar.append(&zoom_in);
    toolbar.append(&fit_width);
    toolbar.append(&fit_page);
    toolbar.append(&layout_toggle);
    toolbar.append(&rotate_left);
    toolbar.append(&rotate_right);
    let drawing_area = gtk::DrawingArea::new();
    drawing_area.set_content_width(640);
    drawing_area.set_content_height(820);
    drawing_area.set_hexpand(true);
    drawing_area.set_vexpand(true);
    // The keyboard shortcuts (PageDown, +/-, f, g, ...) are handled by a
    // key controller attached to this area, so it must be able to take
    // keyboard focus — otherwise no shortcut ever fires.
    drawing_area.set_focusable(true);
    let current_surface = Rc::new(RefCell::new(None::<ImageSurface>));
    let draw_surface = Rc::clone(&current_surface);
    // O canvas é gigante (no contínuo, o documento inteiro) e
    // focável para os atalhos: com o "revelar widget focado" padrão
    // do viewport, trocar de aba fazia o GTK animar a rolagem até o
    // topo do canvas (página 1), e o handler de rolagem derivava a
    // página atual dessa animação — a aba restante "voltava" à
    // página 1. Quem posiciona a rolagem é o código (navegação,
    // busca, rolagem do usuário), nunca o foco.
    let viewport = gtk::Viewport::builder()
        .scroll_to_focus(false)
        .child(&drawing_area)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&viewport)
        .build();
    root.append(&scrolled);

    let status = gtk::Label::new(Some("Abra um PDF para começar"));
    status.set_xalign(0.0);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let status_spinner = gtk::Spinner::new();
    status_spinner.set_visible(false);
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_row.set_margin_start(12);
    status_row.set_margin_end(12);
    status_row.set_margin_top(6);
    status_row.set_margin_bottom(6);
    status_row.append(&status_spinner);
    status_row.append(&status);
    root.append(&status_row);

    let (search_sender, search_receiver) = std::sync::mpsc::channel();
    // B34: progress was dropped whenever the UI was slower than the
    // search thread (capacity 1). Sixteen slots keep the progress
    // messages flowing on long documents.
    let (search_progress_sender, search_progress_receiver) = std::sync::mpsc::sync_channel(16);
    let (page_sizes_sender, page_sizes_receiver) = std::sync::mpsc::channel();

    let controller = Rc::new(ViewerController {
        app: app.clone(),
        tab_manager: Rc::downgrade(&tab_manager),
        renderer: renderer.clone(),
        printer: printer.clone(),
        state: Rc::new(RefCell::new(ViewerState {
            scale: DEFAULT_ZOOM,
            layout_mode: LayoutMode::SinglePage,
            ..ViewerState::default()
        })),
        cache: Rc::new(RefCell::new(LruCache::new(crate::app::CACHE_LIMIT_BYTES))),
        page_metadata: Rc::new(RefCell::new(HashMap::new())),
        surface: current_surface,
        area: drawing_area.clone(),
        scrolled,
        previous_button: previous_button.clone(),
        page_spin,
        page_indicator,
        suppress_spin_events: Rc::new(Cell::new(false)),
        page_total,
        next_button: next_button.clone(),
        layout_toggle: layout_toggle.clone(),
        zoom_button: zoom_button.clone(),
        search_entry,
        search_case_sensitive: search_case_sensitive.clone(),
        search_whole_words: search_whole_words.clone(),
        search_highlight_all: search_highlight_all.clone(),
        search_previous_button: prev_match.clone(),
        search_next_button: next_match.clone(),
        search_host: search_host.clone(),
        search_bar: search_bar.clone(),
        status,
        status_spinner,
        toast_overlay,
        sticky_status_page: Rc::new(Cell::new(None)),
        print_button,
        title,
        toolbar: toolbar.clone(),
        toolbar_host: toolbar_host.clone(),
        window: window.clone(),
        root: root.clone(),
        state_change_hooks: Rc::new(RefCell::new(Vec::new())),
        shortcut_settings_hooks: Rc::new(RefCell::new(Vec::new())),
        search_sender,
        search_receiver: Rc::new(RefCell::new(search_receiver)),
        search_progress_sender,
        search_progress_receiver: Rc::new(RefCell::new(search_progress_receiver)),
        search_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        page_sizes_sender,
        page_sizes_receiver: Rc::new(RefCell::new(page_sizes_receiver)),
        id: crate::app::next_controller_id(),
        weak_self: RefCell::new(Weak::new()),
        poll_active: Rc::new(Cell::new(false)),
        search_in_flight: Rc::new(Cell::new(0)),
        page_sizes_in_flight: Rc::new(RefCell::new(None)),
        worker_restarted_at: Rc::new(RefCell::new(None)),
        pending_view: Rc::new(RefCell::new(None)),
        search_debounce_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        spin_debounce_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        first_page_pending: Rc::new(Cell::new(false)),
        suppress_scroll_sync: Rc::new(Cell::new(false)),
        prefetch_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        prefetch_scheduled: Rc::new(Cell::new(false)),
        zoom_pending_target: Rc::new(RefCell::new(None)),
        zoom_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        print_expectations: Rc::new(RefCell::new(std::collections::VecDeque::new())),
    });
    controller.renderer.register_owner(controller.id);
    controller.printer.register_owner(controller.id);
    // B15: methods that only have `&self` re-arm the poll timer through
    // this weak self-reference.
    *controller.weak_self.borrow_mut() = Rc::downgrade(&controller);

    // Clicking the page must give the canvas keyboard focus: a focusable
    // DrawingArea only takes focus on click while nothing else has it, so
    // after using a toolbar button the shortcuts (PageDown, +, ...) went
    // dead until the user clicked somewhere else. An explicit grab_focus()
    // is needed (focus-on-click alone does not focus this widget), but
    // focusing the huge canvas makes the ScrolledWindow scroll it to
    // "reveal" the focused widget, jumping the view a page back — so the
    // scroll position is saved and restored around the focus grab.
    let focus_click = gtk::GestureClick::new();
    // Listen to every button: the default only reports the primary
    // button, so a secondary click never reached this handler.
    focus_click.set_button(0);
    let focus_area = drawing_area.clone();
    let focus_scrolled = controller.scrolled.clone();
    let focus_click_controller = Rc::downgrade(&controller);
    focus_click.connect_pressed(move |_, _, _, _| {
        let value = focus_scrolled.vadjustment().value();
        focus_area.grab_focus();
        if let Some(controller) = focus_click_controller.upgrade() {
            controller.set_scroll_value_programmatic(value);
        } else {
            focus_scrolled.vadjustment().set_value(value);
        }
    });
    drawing_area.add_controller(focus_click);

    for percentage in [25, 50, 75, 100, 125, 150, 200, 300, 400] {
        let controller = Rc::downgrade(&controller);
        append_menu_item(&zoom_menu_box, &format!("{percentage}%"), move || {
            if let Some(controller) = controller.upgrade() {
                controller.set_zoom(f64::from(percentage) / 100.0);
            }
        });
    }

    let draw_controller = Rc::downgrade(&controller);
    drawing_area.set_draw_func(move |_, context, width, height| {
        let Some(draw_controller) = draw_controller.upgrade() else {
            return;
        };
        let has_document = draw_controller.state.borrow().path.is_some();
        if has_document {
            context.set_source_rgb(0.50, 0.50, 0.50);
        } else {
            context.set_source_rgb(0.16, 0.17, 0.18);
        }
        let _ = context.paint();

        let state = draw_controller.state.borrow();
        let layout_mode = state.layout_mode;

        if layout_mode == LayoutMode::Continuous {
            let Some(path) = state.path.clone() else {
                drop(state);
                context.set_source_rgb(0.78, 0.79, 0.80);
                context.select_font_face(
                    "Sans",
                    gtk4::cairo::FontSlant::Normal,
                    gtk4::cairo::FontWeight::Normal,
                );
                context.set_font_size(16.0);
                context.move_to(24.0, 40.0);
                let _ = context.show_text("Abra um PDF para começar a leitura");
                return;
            };
            let page_count = state.page_count.max(0);
            let scale = state.scale;
            let rotation = state.rotation;
            let current_page = state.page_index;
            let highlights = state.search_highlights.clone();
            // Os destaques pertencem à página da ocorrência
            // selecionada, não necessariamente à página derivada da
            // rolagem: no contínuo as duas podem diferir (ocorrência
            // perto do fim da página, centro do viewport já na
            // seguinte) e o destaque tem que continuar visível.
            let highlight_page = state
                .search_results
                .get(state.search_global_index)
                .map(|entry| entry.page_index);
            let page_height_points = state.page_height_points.max(1.0);
            let page_sizes = state.page_sizes.clone();
            let fallback_surface = draw_surface.borrow().as_ref().cloned();
            let estimated_width = if state.page_width_points > 0.0 {
                (state.page_width_points * scale).max(1.0)
            } else {
                fallback_surface
                    .as_ref()
                    .map(|surface| f64::from(surface.width()))
                    .unwrap_or(612.0)
            };
            let estimated_height = if state.page_height_points > 0.0 {
                (state.page_height_points * scale).max(1.0)
            } else {
                fallback_surface
                    .as_ref()
                    .map(|surface| f64::from(surface.height()))
                    .unwrap_or(792.0)
            };
            let adjustment = draw_controller.scrolled.vadjustment();
            let view_top = adjustment.value();
            let view_bottom = view_top + adjustment.page_size();
            drop(state);

            if page_count > 0 {
                let side_margin = CONTINUOUS_SIDE_MARGIN;
                // Per-page geometry (M1): each page's top and size come from
                // the sizes table when available; uniform estimates are the
                // fallback while the table loads, so a short page no longer
                // pushes the next one down and the last page stays reachable.
                let tops = continuous_page_tops(
                    &page_sizes,
                    page_height_points,
                    page_count,
                    scale,
                    rotation,
                );
                let page_dimensions = |page_index: i32| -> (f64, f64) {
                    if let Some((width_points, height_points)) =
                        page_sizes.get(page_index.max(0) as usize)
                    {
                        let (rotated_width, rotated_height) =
                            rotated_size(*width_points, *height_points, rotation);
                        (
                            (rotated_width * scale).max(1.0),
                            (rotated_height * scale).max(1.0),
                        )
                    } else {
                        (estimated_width, estimated_height)
                    }
                };
                let first_page = tops
                    .iter()
                    .enumerate()
                    .find(|(index, top)| **top + page_dimensions(*index as i32).1 >= view_top)
                    .map(|(index, _)| index as i32)
                    .unwrap_or(0);
                let last_page = tops
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, top)| **top <= view_bottom)
                    .map(|(index, _)| index as i32)
                    .unwrap_or(page_count - 1);
                let start_page = (first_page - 1).clamp(0, page_count - 1);
                let end_page = (last_page + 1).clamp(0, page_count - 1);

                for page_index in start_page..=end_page {
                    // Whole-pixel origins: fractional origins make
                    // Cairo resample (and blur) the whole page raster
                    // on every paint.
                    let y = snap_pixel(tops[page_index as usize]);
                    let (page_width, page_height) = page_dimensions(page_index);
                    let page_width = snap_pixel(page_width);
                    let page_height = snap_pixel(page_height);
                    let x = snap_pixel(((f64::from(width) - page_width) / 2.0).max(side_margin));
                    context.set_source_rgba(0.0, 0.0, 0.0, 0.12);
                    context.rectangle(x + 4.0, y + 6.0, page_width, page_height);
                    let _ = context.fill();

                    let key_scale = crate::rendering::effective_scale_for_page(
                        &draw_controller,
                        page_index,
                        scale,
                        rotation,
                    );
                    let key = crate::viewer_state::RenderKey::new(
                        path.clone(),
                        page_index,
                        key_scale,
                        rotation,
                    );
                    // Peek: drawing must not renew cache recency or
                    // count as a cache hit every frame.
                    let page_surface =
                        draw_controller
                            .cache
                            .borrow()
                            .peek(&key)
                            .cloned()
                            .or_else(|| {
                                if page_index == current_page {
                                    fallback_surface.clone()
                                } else {
                                    None
                                }
                            });
                    if let Some(surface) = page_surface {
                        let surface_width = f64::from(surface.width());
                        let surface_height = f64::from(surface.height());
                        let draw_x = snap_pixel(x + ((page_width - surface_width) / 2.0).max(0.0));
                        let draw_y =
                            snap_pixel(y + ((page_height - surface_height) / 2.0).max(0.0));
                        context.save().ok();
                        context.rectangle(x, y, page_width, page_height);
                        context.clip();
                        if context.set_source_surface(&surface, draw_x, draw_y).is_ok() {
                            let _ = context.paint();
                        }
                        context.restore().ok();
                    } else {
                        // White page placeholder only when there is no
                        // opaque raster to paint over it (overdraw).
                        context.set_source_rgb(1.0, 1.0, 1.0);
                        context.rectangle(x, y, page_width, page_height);
                        let _ = context.fill();
                    }
                    context.set_source_rgba(0.0, 0.0, 0.0, 0.20);
                    context.set_line_width(1.0);
                    context.rectangle(x + 0.5, y + 0.5, page_width - 1.0, page_height - 1.0);
                    let _ = context.stroke();

                    if !highlights.is_empty() && Some(page_index) == highlight_page {
                        context.set_source_rgba(1.0, 0.9, 0.1, 0.45);
                        // Altura da página do destaque (documentos com
                        // páginas de tamanhos diferentes).
                        let highlight_height = page_sizes
                            .get(page_index.max(0) as usize)
                            .map(|(_, height)| *height)
                            .unwrap_or(page_height_points);
                        let highlight_rects =
                            cairo_search_highlight_rects(highlight_height, scale, &highlights);
                        for (left, top, right, bottom) in highlight_rects {
                            context.rectangle(x + left, y + top, right - left, bottom - top);
                            let _ = context.fill();
                        }
                    }
                }
            }

            return;
        }

        let mut page_surfaces = Vec::new();
        if let Some(path) = state.path.clone() {
            let pages: Vec<i32> = match layout_mode {
                LayoutMode::TwoPage => state.two_page_layout_pages(),
                _ => vec![state.page_index],
            };
            for page_index in pages {
                // B52: O(1) lookup by key em vez de clonar todo o cache
                // e escaneá-lo em cada quadro. A chave usa a escala efetiva
                // que o mecanismo realmente renderizou (B57).
                let key_scale = crate::rendering::effective_scale_for_page(
                    &draw_controller,
                    page_index,
                    state.scale,
                    state.rotation,
                );
                let key = crate::viewer_state::RenderKey::new(
                    path.clone(),
                    page_index,
                    key_scale,
                    state.rotation,
                );
                if let Some(surface) = draw_controller.cache.borrow().peek(&key).cloned() {
                    page_surfaces.push((page_index, surface));
                }
            }
        }
        drop(state);

        if page_surfaces.is_empty() {
            if let Some(surface) = draw_surface.borrow().as_ref() {
                page_surfaces.push((0, surface.clone()));
            }
        }

        if !page_surfaces.is_empty() {
            let total_pages = page_surfaces.len();

            for (index, (page_index, surface)) in page_surfaces.into_iter().enumerate() {
                let width_for_surface = f64::from(surface.width());
                let height_for_surface = f64::from(surface.height());
                let x = if layout_mode == LayoutMode::TwoPage && total_pages > 1 {
                    let gutter = 24.0;
                    let total_width = width_for_surface * 2.0 + gutter;
                    let left_margin = (f64::from(width) - total_width) / 2.0;
                    if index == 0 {
                        left_margin
                    } else {
                        left_margin + width_for_surface + gutter
                    }
                } else {
                    (f64::from(width) - width_for_surface) / 2.0
                };
                let y = (f64::from(height) - height_for_surface) / 2.0;
                // Whole-pixel origin (no fractional resampling) and
                // no white fill under the opaque page raster.
                let x = snap_pixel(x);
                let y = snap_pixel(y);
                context.save().ok();
                context.rectangle(x, y, width_for_surface, height_for_surface);
                context.clip();
                if context.set_source_surface(&surface, x, y).is_ok() {
                    let _ = context.paint();
                }
                context.restore().ok();
                context.set_source_rgba(0.0, 0.0, 0.0, 0.20);
                context.set_line_width(1.0);
                context.rectangle(
                    x + 0.5,
                    y + 0.5,
                    width_for_surface - 1.0,
                    height_for_surface - 1.0,
                );
                let _ = context.stroke();

                let state = draw_controller.state.borrow();
                if !state.search_highlights.is_empty() && page_index == state.page_index {
                    context.set_source_rgba(1.0, 0.9, 0.1, 0.45);
                    let page_height = state.page_height_points.max(1.0);
                    let highlights = cairo_search_highlight_rects(
                        page_height,
                        state.scale,
                        &state.search_highlights,
                    );
                    for (left, top, right, bottom) in highlights {
                        context.rectangle(x + left, y + top, right - left, bottom - top);
                        let _ = context.fill();
                    }
                }
            }
        } else {
            let has_document = draw_controller.state.borrow().path.is_some();
            context.set_source_rgb(0.78, 0.79, 0.80);
            context.select_font_face(
                "Sans",
                gtk4::cairo::FontSlant::Normal,
                gtk4::cairo::FontWeight::Normal,
            );
            context.set_font_size(16.0);
            context.move_to(24.0, 40.0);
            if has_document {
                let _ = context.show_text("Carregando documento…");
            } else {
                let _ = context.show_text("Abra um PDF para começar a leitura");
            }
        }
    });

    let key_controller = gtk::EventControllerKey::new();
    let input_controller = key_controller.clone();
    controller.area.add_controller(key_controller);

    let scroll_controller =
        gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    let scroll_zoom = Rc::downgrade(&controller);
    scroll_controller.connect_scroll(move |scroll, delta_x, delta_y| {
        let _ = delta_x;
        let modifiers = scroll.current_event_state();
        let direction = crate::navigation::scroll_zoom_direction(delta_y, modifiers);
        if direction != 0.0 {
            let Some(scroll_zoom) = scroll_zoom.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            // Coalesced: accumulate during the gesture, render once
            // when the wheel pauses (no render per wheel event).
            scroll_zoom.queue_wheel_zoom(direction);
            return gtk::glib::Propagation::Stop;
        }

        gtk::glib::Propagation::Proceed
    });
    controller.area.add_controller(scroll_controller);

    let continuous_sync_controller = Rc::downgrade(&controller);
    controller
        .scrolled
        .vadjustment()
        .connect_value_changed(move |adjustment| {
            let Some(controller) = continuous_sync_controller.upgrade() else {
                return;
            };
            // Code positioning the scroll (explicit navigation, fit,
            // layout switch) is not the user scrolling.
            if controller.suppress_scroll_sync.get() {
                return;
            }
            let target_page = {
                let state = controller.state.borrow();
                if state.layout_mode != LayoutMode::Continuous
                    || state.page_count <= 0
                    || (state.page_height_points <= 0.0 && state.page_sizes.is_empty())
                {
                    return;
                }
                let fallback_height_points = controller
                    .surface
                    .borrow()
                    .as_ref()
                    .map(|surface| f64::from(surface.height()) / state.scale.max(0.1))
                    .unwrap_or(state.page_height_points);
                // Per-page offsets (M1): with heterogeneous pages the
                // uniform stride picks the wrong page and can never
                // reach the last one. Borrowed, not cloned per event.
                continuous_page_at_offset_for_sizes(
                    adjustment.value(),
                    adjustment.page_size(),
                    &state.page_sizes,
                    fallback_height_points,
                    state.page_count,
                    state.scale,
                    state.rotation,
                )
            };
            // Derive the current page from the scroll position. This
            // must never reposition the scroll (the old code called
            // explicit navigation here, jumping half a viewport at
            // every page crossing and killing kinetic scroll).
            crate::rendering::sync_current_page_from_scroll(&controller, target_page);
        });

    // Modo fit persistente: quando a área visível muda de tamanho
    // (janela redimensionada, painel aberto/fechado), a
    // página reajusta. O page_size dos ajustes é o tamanho do
    // viewport; debounce de 150 ms para não renderizar a cada pixel
    // do arrasto da borda.
    let refit_generation = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    for adjustment in [
        controller.scrolled.vadjustment(),
        controller.scrolled.hadjustment(),
    ] {
        let refit_controller = Rc::downgrade(&controller);
        let refit_generation = refit_generation.clone();
        adjustment.connect_page_size_notify(move |_| {
            let generation =
                refit_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let refit_controller = refit_controller.clone();
            let refit_generation = refit_generation.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
                if refit_generation.load(std::sync::atomic::Ordering::Relaxed) == generation {
                    if let Some(controller) = refit_controller.upgrade() {
                        if crate::navigation::refit_if_needed(&controller) {
                            controller.notify_state_changed();
                        }
                    }
                }
                gtk::glib::ControlFlow::Break
            });
        });
    }

    let keyboard_controller = Rc::downgrade(&controller);
    let last_directory = last_directory_for_home_path();
    let open_window = window.clone();
    let open_app = app.clone();
    let open_tab_manager = tab_manager.clone();
    input_controller.connect_key_pressed(move |_, keyval, _, state| {
        let Some(keyboard_controller) = keyboard_controller.upgrade() else {
            return gtk::glib::Propagation::Proceed;
        };
        let key_name = keyval.name().unwrap_or_default();
        // Configurações em memória: nenhuma leitura de disco por tecla.
        let action = crate::session::with_current_app_settings(|settings| {
            crate::keyboard::resolve_key_action_with_settings(&key_name, state.bits(), settings)
        });
        if let Some(KeyAction::OpenFile) = action {
            show_open_dialog(
                OpenDocumentContext {
                    renderer: keyboard_controller.renderer.clone(),
                    printer: keyboard_controller.printer.clone(),
                    app: open_app.clone(),
                    window: open_window.clone(),
                    tab_manager: open_tab_manager.clone(),
                    title_label: keyboard_controller.title.clone(),
                    print_button: keyboard_controller.print_button.clone(),
                    toolbar_host: keyboard_controller.toolbar_host.clone(),
                    search_host: keyboard_controller.search_host.clone(),
                    toast_overlay: keyboard_controller.toast_overlay.clone(),
                },
                Some(keyboard_controller.clone()),
                last_directory.clone(),
            );
            return gtk::glib::Propagation::Stop;
        }
        if let Some(action) = action {
            keyboard_controller.handle_key_action(action);
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });

    let previous_controller = Rc::downgrade(&controller);
    previous_button.connect_clicked(move |_| {
        let Some(previous_controller) = previous_controller.upgrade() else {
            return;
        };
        let page = previous_controller.state.borrow().page_index - 1;
        previous_controller.navigate_to(page);
    });

    let next_controller = Rc::downgrade(&controller);
    next_button.connect_clicked(move |_| {
        let Some(next_controller) = next_controller.upgrade() else {
            return;
        };
        let page = next_controller.state.borrow().page_index + 1;
        next_controller.navigate_to(page);
    });
    let page_spin = controller.page_spin.clone();
    let spin_controller = Rc::downgrade(&controller);
    page_spin.connect_value_changed(move |spin| {
        let Some(spin_controller) = spin_controller.upgrade() else {
            return;
        };
        if spin_controller.suppress_spin_events.get() || !spin.is_sensitive() {
            return;
        }
        // B46: debounced — typing a page number navigates once, to
        // the final value, instead of once per keystroke.
        spin_controller.navigate_to_page_debounced(spin.value_as_int() - 1);
    });
    let zoom_out_controller = Rc::downgrade(&controller);
    zoom_out.connect_clicked(move |_| {
        let Some(zoom_out_controller) = zoom_out_controller.upgrade() else {
            return;
        };
        zoom_out_controller.change_zoom(-crate::session::current_zoom_step());
    });
    let zoom_in_controller = Rc::downgrade(&controller);
    zoom_in.connect_clicked(move |_| {
        let Some(zoom_in_controller) = zoom_in_controller.upgrade() else {
            return;
        };
        zoom_in_controller.change_zoom(crate::session::current_zoom_step());
    });
    let search_controller = Rc::downgrade(&controller);
    search_button.connect_clicked(move |_| {
        if let Some(search_controller) = search_controller.upgrade() {
            search_controller.search_current_page();
        }
    });
    let case_search_controller = Rc::downgrade(&controller);
    search_case_sensitive.connect_toggled(move |_| {
        if let Some(controller) = case_search_controller.upgrade() {
            if !controller.search_entry.text().trim().is_empty() {
                // B23: debounced — rapid toggles run one search.
                controller.search_current_page_debounced();
            }
        }
    });
    let whole_word_controller = Rc::downgrade(&controller);
    search_whole_words.connect_toggled(move |_| {
        if let Some(controller) = whole_word_controller.upgrade() {
            if !controller.search_entry.text().trim().is_empty() {
                // B23: debounced — rapid toggles run one search.
                controller.search_current_page_debounced();
            }
        }
    });
    let highlight_all_controller = Rc::downgrade(&controller);
    search_highlight_all.connect_toggled(move |button| {
        if let Some(controller) = highlight_all_controller.upgrade() {
            controller.state.borrow_mut().search_highlight_all = button.is_active();
            controller.refresh_search_highlights();
        }
    });
    let open_search_controller = Rc::downgrade(&controller);
    search_open_button.connect_clicked(move |_| {
        if let Some(open_search_controller) = open_search_controller.upgrade() {
            open_search_controller.show_search();
        }
    });
    let close_search_controller = Rc::downgrade(&controller);
    close_search_button.connect_clicked(move |_| {
        if let Some(close_search_controller) = close_search_controller.upgrade() {
            close_search_controller.hide_search();
        }
    });
    let previous_match_controller = Rc::downgrade(&controller);
    prev_match.connect_clicked(move |_| {
        if let Some(previous_match_controller) = previous_match_controller.upgrade() {
            previous_match_controller.search_previous_match();
        }
    });
    let next_match_controller = Rc::downgrade(&controller);
    next_match.connect_clicked(move |_| {
        if let Some(next_match_controller) = next_match_controller.upgrade() {
            next_match_controller.search_next_match();
        }
    });
    let search_activate_controller = Rc::downgrade(&controller);
    controller.search_entry.connect_activate(move |_| {
        if let Some(search_activate_controller) = search_activate_controller.upgrade() {
            search_activate_controller.search_current_page();
        }
    });
    let fit_controller = Rc::downgrade(&controller);
    fit_width.connect_clicked(move |_| {
        if let Some(fit_controller) = fit_controller.upgrade() {
            fit_controller.fit_width();
        }
    });
    let fit_page_controller = Rc::downgrade(&controller);
    fit_page.connect_clicked(move |_| {
        if let Some(fit_page_controller) = fit_page_controller.upgrade() {
            fit_page_controller.fit_page();
        }
    });
    let layout_controller = Rc::downgrade(&controller);
    layout_toggle.connect_clicked(move |_| {
        let Some(layout_controller) = layout_controller.upgrade() else {
            return;
        };
        // The unified switch resizes the canvas, positions the scroll and
        // renders the pages that become visible (B7, B49).
        let next_mode = layout_controller.state.borrow().layout_mode.next();
        layout_controller.set_layout_mode(next_mode);
    });
    let rotate_left_controller = Rc::downgrade(&controller);
    rotate_left.connect_clicked(move |_| {
        if let Some(rotate_left_controller) = rotate_left_controller.upgrade() {
            rotate_left_controller.rotate_page(-90);
        }
    });
    let rotate_right_controller = Rc::downgrade(&controller);
    rotate_right.connect_clicked(move |_| {
        if let Some(rotate_right_controller) = rotate_right_controller.upgrade() {
            rotate_right_controller.rotate_page(90);
        }
    });

    // B15: no eternal 16 ms timer anymore. The poll loop is started on
    // demand by `ViewerController::ensure_poll_running` whenever
    // background work begins (render, search, print, page sizes) and
    // stops itself when the controller goes idle.
    if let Some(path) = initial_path {
        controller.open_document(path);
    }
    controller
}
