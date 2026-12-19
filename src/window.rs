use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::app::ViewerController;
use crate::cache::LruCache;
use crate::document_actions::{
    open_paths_with_feedback, show_open_dialog, split_dropped_paths, OpenDocumentContext,
};
use crate::document_tabs::DocumentTabManager;
use crate::keyboard::KeyAction;
use crate::page_view::PageView;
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

/// Popover de menu com rolagem e altura máxima cabendo na janela:
/// a lista inteira (hambúrguer) passa de 900px e estourava a tela,
/// escondendo Configurações/Sair sem rolagem. O teto segue a
/// altura da janela a cada abertura; a largura também tem teto
/// (rótulo de recente comprido não alarga o menu sem limite).
fn menu_popover(menu_box: &gtk::Box) -> gtk::Popover {
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_propagate_natural_height(true);
    scrolled.set_propagate_natural_width(true);
    scrolled.set_max_content_height(560);
    scrolled.set_max_content_width(340);
    scrolled.set_child(Some(menu_box));
    let popover = gtk::Popover::new();
    popover.set_child(Some(&scrolled));
    let scrolled_for_show = scrolled.clone();
    popover.connect_show(move |popover| {
        // Teto pela janela onde o botão vive (não pela tela):
        // janela baixa, menu baixo e rolando.
        let window_height = popover
            .parent()
            .and_then(|button| button.root())
            .map(|root| root.height())
            .filter(|height| *height > 0)
            .unwrap_or(760);
        scrolled_for_show.set_max_content_height((window_height - 70).clamp(220, 900));
    });
    popover
}

fn create_menu_button(label: &str) -> (gtk::MenuButton, gtk::Box, gtk::Popover) {
    let button = gtk::MenuButton::new();
    // Rótulo como filho (não a propriedade label): sem setinha de
    // dropdown na barra clássica, como no hambúrguer.
    button.set_child(Some(&gtk::Label::new(Some(label))));
    button.set_has_frame(false);
    button.set_always_show_arrow(false);

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);
    menu_box.set_size_request(280, -1);

    let popover = menu_popover(&menu_box);
    button.set_popover(Some(&popover));

    (button, menu_box, popover)
}

/// Move um grupo de itens entre apresentações do menu (hambúrguer
/// e barra clássica compartilham os mesmos botões).
fn move_menu_group(group: &gtk::Box, target: &gtk::Box) {
    if let Some(parent) = group.parent() {
        if let Ok(parent_box) = parent.downcast::<gtk::Box>() {
            parent_box.remove(group);
        }
    }
    target.append(group);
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
    if let Some(image) = button.child().and_then(|c| c.downcast::<gtk::Image>().ok()) {
        image.set_pixel_size(20);
    }
    button.set_has_frame(false);
    button.set_always_show_arrow(false);
    button.set_tooltip_text(Some("Menu"));

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(6);
    menu_box.set_margin_bottom(6);
    menu_box.set_size_request(280, -1);

    let popover = menu_popover(&menu_box);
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
        icon.set_pixel_size(20);
        content.append(&icon);
    }
    let title = gtk::Label::new(Some(label));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    // Teto de largura natural: recente de caminho comprido não
    // alarga o menu inteiro (o tooltip mostra o caminho todo).
    title.set_max_width_chars(32);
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

/// Rótulo principal de um item do menu (para ✓ de estado e
/// Mostrar/Ocultar, atualizados a cada abertura do menu).
fn menu_title_label(item: &gtk::Button) -> Option<gtk::Label> {
    let content = item.child()?.downcast::<gtk::Box>().ok()?;
    let mut child = content.first_child();
    while let Some(widget) = child {
        if let Ok(label) = widget.clone().downcast::<gtk::Label>() {
            if label.hexpands() {
                return Some(label);
            }
        }
        child = widget.next_sibling();
    }
    None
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
    let (poppler, printer) = match crate::app::new_worker_pair() {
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
    toolbar_host.append(&initial.toolbar);
    search_host.append(&initial.search_bar);
    {
        let print_manager = tab_manager.clone();
        let printer = printer.clone();
        print_button.connect_clicked(move |_| {
            // O botão só cancela o trabalho da aba ativa; trabalho
            // de outra aba não é cancelado por engano — imprimir
            // aqui entra na fila atrás dele.
            if let Some(controller) = active_controller(&print_manager) {
                if printer.has_active_job_for(controller.id) {
                    controller.cancel_print();
                } else {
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
        let last = crate::session::last_opened_document();
        let fell_back = last.is_none();
        let restore_path = last.or_else(|| newest_valid_recent_document(&load_recent_documents()));
        if let Some(path) = restore_path {
            if fell_back {
                // Último documento sumiu: abrir outro em silêncio
                // confunde — avisa qual abriu e por quê.
                toast_overlay.add_toast(adw::Toast::new(&format!(
                    "O último documento não foi encontrado; abri o recente {}.",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "documento".to_string())
                )));
            }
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
            initial.open_document_resume(path);
        }
    }

    let (sidebar, auxiliary_sidebar) = build_sidebar(&SidebarBuildContext {
        tab_manager: tab_manager.clone(),
        controller: initial.clone(),
        poppler: poppler.clone(),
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
        poppler: poppler.clone(),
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

    // Atalhos da janela inteira: leitura vale com qualquer foco
    // (miniatura, sumário, botão da barra, menu fechado), não só
    // no canvas. Fase de captura para Espaço não reativar o botão
    // focado em vez de avançar a página. Campo de texto é sagrado:
    // digitando na busca/senha/spin, tecla comum é do campo; só
    // atalhos com Ctrl/F3/Esc atravessam.
    let window_keys = gtk::EventControllerKey::new();
    window_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let keys_tab_manager = tab_manager.clone();
    let keys_context = base_open_context.clone();
    let keys_last_directory = last_directory.clone();
    let keys_toast_overlay = toast_overlay.clone();
    window_keys.connect_key_pressed(move |_, keyval, _, state| {
        let editing = gtk::prelude::GtkWindowExt::focus(&keys_context.window)
            .is_some_and(|widget| widget.downcast::<gtk::Editable>().is_ok());
        // Esc fecha a barra de busca (e devolve foco à página),
        // mesmo digitando nela. Diálogos modais têm o Esc deles.
        if keyval == gtk::gdk::Key::Escape {
            if let Some(controller) = active_controller(&keys_tab_manager) {
                if controller.search_bar.is_visible() {
                    controller.hide_search();
                    return gtk::glib::Propagation::Stop;
                }
            }
            return gtk::glib::Propagation::Proceed;
        }
        let key_name = keyval.name().unwrap_or_default();
        let action = crate::session::with_current_app_settings(|settings| {
            crate::keyboard::resolve_key_action_with_settings(&key_name, state.bits(), settings)
        });
        let Some(action) = action else {
            return gtk::glib::Propagation::Proceed;
        };
        if editing {
            // No campo: copiar/selecionar/colar e digitar são do
            // campo. Atravessam só comandos de janela/aba/busca.
            match action {
                KeyAction::OpenFile
                | KeyAction::Print
                | KeyAction::FocusSearch
                | KeyAction::CloseTab
                | KeyAction::NextTab
                | KeyAction::PreviousTab
                | KeyAction::NextMatch
                | KeyAction::PreviousMatch => {}
                _ => return gtk::glib::Propagation::Proceed,
            }
        }
        match action {
            KeyAction::OpenFile => {
                show_open_dialog(
                    keys_context.clone(),
                    active_controller(&keys_tab_manager),
                    keys_last_directory.clone(),
                );
                gtk::glib::Propagation::Stop
            }
            KeyAction::Print => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.submit_print();
                } else {
                    keys_toast_overlay.add_toast(adw::Toast::new("Abra um PDF antes de imprimir."));
                }
                gtk::glib::Propagation::Stop
            }
            KeyAction::FocusSearch => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    if controller.state.borrow().path.is_some() {
                        controller.show_search();
                    } else {
                        keys_toast_overlay
                            .add_toast(adw::Toast::new("Abra um PDF antes de buscar."));
                    }
                } else {
                    keys_toast_overlay.add_toast(adw::Toast::new("Abra um PDF antes de buscar."));
                }
                gtk::glib::Propagation::Stop
            }
            KeyAction::CloseTab => {
                // Sem aba, Ctrl+W não fecha a janela em silêncio.
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.handle_key_action(action);
                }
                gtk::glib::Propagation::Stop
            }
            _ => {
                if let Some(controller) = active_controller(&keys_tab_manager) {
                    controller.handle_key_action(action);
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            }
        }
    });
    window.add_controller(window_keys);
    let open_tab_manager = tab_manager.clone();
    let sidebar_toggle = sidebar.clone();
    sidebar_button.connect_clicked(move |_| {
        toggle_sidebar_visibility(&sidebar_toggle);
    });

    // Menu enxuto, lista plana sem setinhas: só o essencial do
    // objetivo (abrir e imprimir rápido). Os itens vivem em grupos
    // únicos (Arquivo/Editar/Exibir/Ajuda/Sair) que mudam de lugar
    // entre o hambúrguer e a barra de menu clássica — mesmas ações,
    // mesmos atalhos, nenhum item duplicado ou morto.
    let arquivo_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let editar_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let exibir_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let ajuda_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let sair_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let menu_shortcuts = crate::session::current_app_settings().shortcuts;
    let menu_open_context = base_open_context.clone();
    let menu_open_tab_manager = open_tab_manager.clone();
    let menu_last_directory = last_directory.clone();
    let file_open_item = append_menu_item_full(
        &arquivo_box,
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
    arquivo_box.append(&recents_box);
    let refresh_recents = {
        let recents_context = base_open_context.clone();
        let recents_box = recents_box.clone();
        let refresh_recents: Rc<dyn Fn()> = Rc::new(move || {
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
                // Nome + pasta: dois "boleto.pdf" de pastas
                // diferentes precisam ser distinguíveis.
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Documento".to_string());
                let label = match path.parent() {
                    Some(parent) => format!("{name} — {}", parent.display()),
                    None => name,
                };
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
        menu_popover.connect_show({
            let refresh_recents = refresh_recents.clone();
            move |_| refresh_recents()
        });
        refresh_recents
    };
    append_menu_separator(&arquivo_box);
    let menu_print_manager = tab_manager.clone();
    let file_print_item = append_menu_item_full(
        &arquivo_box,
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
        &editar_box,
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
        &editar_box,
        "gpdfview-corner-up-right-symbolic",
        "Ir para página...",
        move || {
            if let Some(controller) = active_controller(&jump_page_manager) {
                dispatch_ui_command(controller, UiCommand::JumpToPage);
            }
        },
    );
    // Uso diário: copiar, selecionar, OCR e exportações.
    let copy_manager = tab_manager.clone();
    let copy_item = append_menu_item_full(
        &editar_box,
        Some("gpdfview-copy-symbolic"),
        "Copiar texto selecionado",
        Some("Ctrl+C"),
        move || {
            if let Some(controller) = active_controller(&copy_manager) {
                crate::page_interaction::copy_selection(&controller);
            }
        },
    );
    let select_all_manager = tab_manager.clone();
    let select_all_item = append_menu_item_full(
        &editar_box,
        Some("gpdfview-text-select-symbolic"),
        "Selecionar tudo da página",
        Some("Ctrl+A"),
        move || {
            if let Some(controller) = active_controller(&select_all_manager) {
                crate::page_interaction::select_all(&controller);
            }
        },
    );
    let ocr_manager = tab_manager.clone();
    let ocr_item = append_menu_item_with_icon(
        &editar_box,
        "gpdfview-scan-text-symbolic",
        "Reconhecer texto da página (OCR)",
        move || {
            if let Some(controller) = active_controller(&ocr_manager) {
                crate::ocr_ui::start_ocr(&controller);
            }
        },
    );
    let extract_manager = tab_manager.clone();
    let extract_item = append_menu_item_with_icon(
        &editar_box,
        "gpdfview-file-export-symbolic",
        "Extrair páginas...",
        move || {
            if let Some(controller) = active_controller(&extract_manager) {
                crate::export_ui::show_extract_dialog(&controller);
            }
        },
    );
    let image_manager = tab_manager.clone();
    let image_item = append_menu_item_with_icon(
        &editar_box,
        "gpdfview-photo-symbolic",
        "Salvar página como imagem...",
        move || {
            if let Some(controller) = active_controller(&image_manager) {
                crate::export_ui::show_page_image_dialog(&controller);
            }
        },
    );

    let mut doc_sensitive_items: Vec<gtk::Button> = vec![
        file_print_item.clone(),
        edit_focus_item.clone(),
        jump_page_item.clone(),
        copy_item,
        select_all_item,
        ocr_item,
        extract_item,
        image_item,
    ];
    let mut layout_items: Vec<(gtk::Button, &'static str, crate::viewer_state::LayoutMode)> =
        Vec::new();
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
        let item = append_menu_item_with_icon(&exibir_box, icon, label, move || {
            if let Some(controller) = active_controller(&manager) {
                controller.set_layout_mode(mode);
            }
        });
        layout_items.push((item.clone(), label, mode));
        doc_sensitive_items.push(item);
    }
    let fit_w_manager = tab_manager.clone();
    let fit_width_item = append_menu_item_full(
        &exibir_box,
        Some("gpdfview-arrows-horizontal-symbolic"),
        "Ajustar à largura",
        menu_shortcuts.get("fit_width").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&fit_w_manager) {
                dispatch_ui_command(controller, UiCommand::FitWidth);
            }
        },
    );
    doc_sensitive_items.push(fit_width_item.clone());
    let fit_p_manager = tab_manager.clone();
    let fit_page_item = append_menu_item_full(
        &exibir_box,
        Some("gpdfview-frame-symbolic"),
        "Ajustar à página",
        menu_shortcuts.get("fit_page").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&fit_p_manager) {
                dispatch_ui_command(controller, UiCommand::FitPage);
            }
        },
    );
    doc_sensitive_items.push(fit_page_item.clone());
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
    exibir_box.append(&zoom_row);
    append_menu_separator(&exibir_box);
    let menu_sidebar = sidebar.clone();
    let view_sidebar_item = append_menu_item_with_icon(
        &exibir_box,
        "gpdfview-layout-sidebar-symbolic",
        "Alternar miniaturas",
        move || {
            toggle_sidebar_visibility(&menu_sidebar);
        },
    );
    let auxiliary_sidebar = auxiliary_sidebar.clone();
    let auxiliary_paned = document_paned.clone();
    let view_auxiliary_sidebar_item = append_menu_item_with_icon(
        &exibir_box,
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
        &sair_box,
        "gpdfview-x-symbolic",
        "Fechar documento",
        move || {
            if let Some(controller) = active_controller(&file_close_manager) {
                dispatch_ui_command(controller, UiCommand::CloseActiveDocument);
            }
        },
    );
    doc_sensitive_items.push(file_close_item);
    let menu_settings_manager = tab_manager.clone();
    let settings_window = window.clone();
    let help_settings_item = append_menu_item_with_icon(
        &ajuda_box,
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
        &ajuda_box,
        "gpdfview-info-circle-symbolic",
        "Sobre",
        move || {
            crate::dialogs::show_about_dialog(&about_window);
        },
    );
    let quit_window = window.clone();
    let quit_item =
        append_menu_item_with_icon(&sair_box, "gpdfview-logout-symbolic", "Sair", move || {
            // Fechar a janela (não quit direto): a confirmação de
            // trabalho em andamento vale também pelo menu.
            quit_window.close();
        });

    let mut shortcut_label_map = HashMap::new();
    for (action, item) in [
        ("open_file", &file_open_item),
        ("focus_search", &edit_focus_item),
        ("print", &file_print_item),
        ("fit_width", &fit_width_item),
        ("fit_page", &fit_page_item),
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
        view_sidebar_item.clone(),
        view_auxiliary_sidebar_item.clone(),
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
            controller.sync_print_button();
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

    let refresh_menu_state = {
        // Estado do menu a cada abertura: ✓ no layout/fit atuais,
        // Mostrar/Ocultar nos painéis e rótulos de atalho relidos
        // das configurações (salvar sem documento também atualiza).
        let state_manager = tab_manager.clone();
        let state_sidebar = sidebar.clone();
        let state_auxiliary = {
            // auxiliary_sidebar foi movido para o item do menu;
            // o painel continua acessível pelo document_paned.
            document_paned.clone()
        };
        let layout_items = layout_items.clone();
        let fit_width_item = fit_width_item.clone();
        let fit_page_item = fit_page_item.clone();
        let view_sidebar_item = view_sidebar_item.clone();
        let view_auxiliary_sidebar_item = view_auxiliary_sidebar_item.clone();
        let shortcut_labels = shortcut_labels.clone();
        let refresh_menu_state: Rc<dyn Fn()> = Rc::new(move || {
            let settings = crate::session::current_app_settings();
            for (action, label) in shortcut_labels.borrow().iter() {
                if let Some(shortcut) = settings.shortcuts.get(action) {
                    label.set_text(shortcut);
                }
            }
            if let Some(label) = menu_title_label(&view_sidebar_item) {
                label.set_text(if state_sidebar.is_visible() {
                    "Ocultar miniaturas"
                } else {
                    "Mostrar miniaturas"
                });
            }
            if let Some(label) = menu_title_label(&view_auxiliary_sidebar_item) {
                let visible = state_auxiliary
                    .end_child()
                    .is_some_and(|child| child.is_visible());
                label.set_text(if visible {
                    "Ocultar sumário e detalhes"
                } else {
                    "Mostrar sumário e detalhes"
                });
            }
            let Some(controller) = active_controller(&state_manager) else {
                return;
            };
            let (layout_mode, zoom_mode) = {
                let state = controller.state.borrow();
                (state.layout_mode, state.zoom_mode)
            };
            for (item, label, mode) in &layout_items {
                if let Some(title) = menu_title_label(item) {
                    title.set_text(&if *mode == layout_mode {
                        format!("✓ {label}")
                    } else {
                        label.to_string()
                    });
                }
            }
            if let Some(title) = menu_title_label(&fit_width_item) {
                title.set_text(if zoom_mode == crate::viewer_state::ZoomMode::FitWidth {
                    "✓ Ajustar à largura"
                } else {
                    "Ajustar à largura"
                });
            }
            if let Some(title) = menu_title_label(&fit_page_item) {
                title.set_text(if zoom_mode == crate::viewer_state::ZoomMode::FitPage {
                    "✓ Ajustar à página"
                } else {
                    "Ajustar à página"
                });
            }
        });
        menu_popover.connect_show({
            let refresh_menu_state = refresh_menu_state.clone();
            move |_| refresh_menu_state()
        });
        refresh_menu_state
    };

    // Barra de menu clássica (Arquivo/Editar/Exibir/Ajuda) e
    // hambúrguer: duas apresentações dos mesmos grupos. A troca é
    // imediata ao salvar as Configurações, sem reiniciar.
    let (arquivo_button, arquivo_pop_box, arquivo_popover) = create_menu_button("Arquivo");
    let (editar_button, editar_pop_box, editar_popover) = create_menu_button("Editar");
    let (exibir_button, exibir_pop_box, exibir_popover) = create_menu_button("Exibir");
    let (ajuda_button, ajuda_pop_box, ajuda_popover) = create_menu_button("Ajuda");
    let menu_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    menu_bar.set_margin_start(6);
    menu_bar.append(&arquivo_button);
    menu_bar.append(&editar_button);
    menu_bar.append(&exibir_button);
    menu_bar.append(&ajuda_button);
    shell.prepend(&menu_bar);
    for popover in [
        &arquivo_popover,
        &editar_popover,
        &exibir_popover,
        &ajuda_popover,
    ] {
        let refresh_recents = refresh_recents.clone();
        let refresh_menu_state = refresh_menu_state.clone();
        popover.connect_show(move |_| {
            refresh_recents();
            refresh_menu_state();
        });
    }
    let group_separators: Vec<gtk::Separator> = (0..4)
        .map(|_| {
            let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
            sep.set_margin_start(6);
            sep.set_margin_end(6);
            sep.set_margin_top(4);
            sep.set_margin_bottom(4);
            sep
        })
        .collect();
    let apply_menu_style: Rc<dyn Fn(&str)> = Rc::new({
        let menu_box = menu_box.clone();
        let hamburger_button = hamburger_button.clone();
        let menu_bar = menu_bar.clone();
        move |style: &str| {
            if style == "menubar" {
                move_menu_group(&arquivo_box, &arquivo_pop_box);
                move_menu_group(&sair_box, &arquivo_pop_box);
                move_menu_group(&editar_box, &editar_pop_box);
                move_menu_group(&exibir_box, &exibir_pop_box);
                move_menu_group(&ajuda_box, &ajuda_pop_box);
                menu_bar.set_visible(true);
                hamburger_button.set_visible(false);
            } else {
                // Ordem do hambúrguer: Arquivo, Editar, Exibir,
                // Ajuda e Sair por último, separados por linhas.
                let groups = [&arquivo_box, &editar_box, &exibir_box, &ajuda_box];
                for (index, group) in groups.iter().enumerate() {
                    move_menu_group(group, &menu_box);
                    let sep = &group_separators[index];
                    if let Some(parent) = sep.parent() {
                        if let Ok(parent_box) = parent.downcast::<gtk::Box>() {
                            parent_box.remove(sep);
                        }
                    }
                    menu_box.append(sep);
                }
                move_menu_group(&sair_box, &menu_box);
                menu_bar.set_visible(false);
                hamburger_button.set_visible(true);
            }
        }
    });
    apply_menu_style(&crate::session::current_app_settings().menu_style);
    crate::dialogs::register_menu_style_applier(apply_menu_style);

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
            .any(|controller| controller.daily.borrow().ocr_cancel.is_some());
        if (printing || ocr_running) && !close_confirmed.get() {
            let what = match (printing, ocr_running) {
                (true, true) => "Há uma impressão e um reconhecimento de texto (OCR) em andamento.",
                (true, false) => "Há uma impressão em andamento.",
                _ => "Há um reconhecimento de texto (OCR) em andamento.",
            };
            let dialog = adw::AlertDialog::builder()
                .heading("Fechar o gpdfview?")
                .body(format!(
                    "{what} Fechar agora cancela esse trabalho; ele pode não                      ter chegado à impressora ainda."
                ))
                .build();
            dialog.add_response("stay", "Continuar no programa");
            dialog.add_response("close", "Fechar mesmo assim");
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
        poppler,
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
    let (zoom_button, zoom_menu_box, _zoom_popover) = create_menu_button("—");
    zoom_button.set_has_frame(true);
    zoom_button.set_tooltip_text(Some("Escolher nível de zoom"));
    zoom_button.set_size_request(88, -1);
    zoom_button.set_sensitive(false);
    let zoom_in = action_button("gpdfview-zoom-in-symbolic", "Ampliar zoom");
    // Ícone igual nos dois era indistinguível: rótulo curto junto.
    let fit_width = gtk::Button::new();
    fit_width.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let icon = gtk::Image::from_icon_name("gpdfview-arrows-horizontal-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        row.append(&icon);
        row.append(&gtk::Label::new(Some("Largura")));
        row
    }));
    fit_width.set_has_frame(false);
    fit_width.set_tooltip_text(Some("Ajustar à largura (modo persistente)"));
    let fit_page = gtk::Button::new();
    fit_page.set_child(Some(&{
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let icon = gtk::Image::from_icon_name("gpdfview-frame-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        row.append(&icon);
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
    let close_search_button = action_button("gpdfview-x-symbolic", "Fechar busca (Esc)");
    let search_count_label = gtk::Label::new(None);
    search_count_label.add_css_class("dim-label");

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
    search_bar.append(&search_count_label);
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
    // Widget da página por textura (snapshot/append_texture):
    // rolar e dar zoom compõem a textura pronta na placa de
    // vídeo, sem repintar a página com Cairo a cada quadro.
    let drawing_area = PageView::new();
    drawing_area.set_content_width(640);
    drawing_area.set_content_height(820);
    drawing_area.set_hexpand(true);
    drawing_area.set_vexpand(true);
    // The keyboard shortcuts (PageDown, +/-, f, g, ...) are handled by a
    // key controller attached to this area, so it must be able to take
    // keyboard focus — otherwise no shortcut ever fires.
    drawing_area.set_focusable(true);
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

    // Banner do OCR: oferta/progresso sem bloquear a leitura,
    // escondido até uma página só-imagem aparecer.
    let ocr_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    ocr_banner.set_margin_start(12);
    ocr_banner.set_margin_end(12);
    ocr_banner.set_margin_top(6);
    ocr_banner.set_margin_bottom(2);
    let ocr_banner_label = gtk::Label::new(None);
    ocr_banner_label.set_xalign(0.0);
    ocr_banner_label.set_hexpand(true);
    ocr_banner_label.set_wrap(true);
    let ocr_banner_button = gtk::Button::with_label("Reconhecer texto (OCR)");
    ocr_banner_button.add_css_class("suggested-action");
    let ocr_banner_dismiss = gtk::Button::with_label("Agora não");
    ocr_banner.append(&ocr_banner_label);
    ocr_banner.append(&ocr_banner_button);
    ocr_banner.append(&ocr_banner_dismiss);
    ocr_banner.set_visible(false);
    root.append(&ocr_banner);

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
    // Cancelar a abertura assíncrona: só aparece no estado
    // "abrindo…" (validação fora da thread da interface).
    let opening_cancel_button = gtk::Button::with_label("Cancelar abertura");
    opening_cancel_button.set_visible(false);
    status_row.append(&opening_cancel_button);
    root.append(&status_row);

    let controller = Rc::new(ViewerController {
        app: app.clone(),
        tab_manager: Rc::downgrade(&tab_manager),
        poppler: poppler.clone(),
        printer: printer.clone(),
        state: Rc::new(RefCell::new(ViewerState {
            scale: DEFAULT_ZOOM,
            layout_mode: LayoutMode::SinglePage,
            ..ViewerState::default()
        })),
        cache: Rc::new(RefCell::new(LruCache::new(crate::app::CACHE_LIMIT_BYTES))),
        page_metadata: Rc::new(RefCell::new(HashMap::new())),
        page_image: Rc::new(RefCell::new(None)),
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
        search_count_label: search_count_label.clone(),
        search_host: search_host.clone(),
        search_bar: search_bar.clone(),
        status,
        status_spinner,
        spinner_render_wait: Rc::new(Cell::new(false)),
        spinner_print_wait: Rc::new(Cell::new(false)),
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
        search_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        event_receiver: Rc::new(RefCell::new(None)),
        dispatch_token: Rc::new(Cell::new(0)),
        id: crate::app::next_controller_id(),
        weak_self: RefCell::new(Weak::new()),
        pending_view_flush_scheduled: Rc::new(Cell::new(false)),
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
        preview_scale: Rc::new(Cell::new(None)),
        device_scale: Rc::new(Cell::new(1.0)),
        geometry: Rc::new(RefCell::new(None)),
        zoom_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        print_expectations: Rc::new(RefCell::new(std::collections::VecDeque::new())),
        daily: Rc::new(RefCell::new(crate::daily_state::DailyState::default())),
        ocr_banner: ocr_banner.clone(),
        ocr_banner_label,
        ocr_banner_button: ocr_banner_button.clone(),
        ocr_banner_dismiss: ocr_banner_dismiss.clone(),
        opening: Rc::new(RefCell::new(None)),
        opening_cancel_button: opening_cancel_button.clone(),
        page_image_charge: Rc::new(RefCell::new(None)),
    });
    *controller.weak_self.borrow_mut() = Rc::downgrade(&controller);
    // Acorde por evento: serviço Poppler e impressão chamam este
    // tratador na thread da interface quando uma resposta desta aba
    // chega — sem poll. O tratador vive enquanto o controlador viver.
    {
        let weak = Rc::downgrade(&controller);
        let token = crate::ui_dispatch::register(Rc::new(move || match weak.upgrade() {
            Some(controller) => {
                controller.drain_events();
                true
            }
            None => false,
        }));
        controller.dispatch_token.set(token);
    }
    controller.register_as_owner();
    // Uso diário: arrastar seleciona texto, clique segue link,
    // banner de OCR reconhece/cancela/dispensa.
    crate::page_interaction::install(&controller);
    {
        let weak = Rc::downgrade(&controller);
        ocr_banner_button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                crate::ocr_ui::banner_button_clicked(&controller);
            }
        });
        let weak = Rc::downgrade(&controller);
        opening_cancel_button.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                crate::open_flow::cancel_opening(&controller);
            }
        });
        let weak = Rc::downgrade(&controller);
        ocr_banner_dismiss.connect_clicked(move |_| {
            if let Some(controller) = weak.upgrade() {
                crate::ocr_ui::banner_dismiss_clicked(&controller);
            }
        });
    }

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
    drawing_area.set_paint_fn(Rc::new(move |snapshot, width, height| {
        if let Some(controller) = draw_controller.upgrade() {
            crate::page_paint::paint(&controller, snapshot, width, height);
        }
    }));

    // Resolução do monitor: a textura é renderizada nela
    // (zoom × scale_factor) para não borrar; mudar de monitor
    // pede a página de novo na resolução nova, com a textura
    // atual de prévia enquanto o render não chega.
    let scale_controller = Rc::downgrade(&controller);
    drawing_area.connect_scale_factor_notify(move |area| {
        let Some(controller) = scale_controller.upgrade() else {
            return;
        };
        let factor = f64::from(area.scale_factor().max(1));
        if (controller.device_scale.get() - factor).abs() < f64::EPSILON {
            return;
        }
        controller.device_scale.set(factor);
        let (path, page_index, scale, rotation) = {
            let state = controller.state.borrow();
            (
                state.path.clone(),
                state.page_index,
                state.scale,
                state.rotation,
            )
        };
        if let Some(path) = path {
            controller.request_render(path, page_index, scale, rotation);
        } else {
            controller.area.queue_draw();
        }
    });
    controller
        .device_scale
        .set(f64::from(drawing_area.scale_factor().max(1)));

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
                let scale = {
                    let state = controller.state.borrow();
                    if state.layout_mode != LayoutMode::Continuous
                        || state.page_count <= 0
                        || (state.page_height_points <= 0.0 && state.page_sizes.is_empty())
                    {
                        return;
                    }
                    state.scale
                };
                // Geometria em cache: derivar a página da rolagem
                // não recalcula os topos de todas as páginas.
                controller
                    .continuous_geometry(scale)
                    .page_at_offset(adjustment.value(), adjustment.page_size())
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
                    poppler: keyboard_controller.poppler.clone(),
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
    // Busca ao digitar (com debounce, como os toggles): Enter/lupa
    // continuam valendo para repetir na hora.
    let search_changed_controller = Rc::downgrade(&controller);
    controller.search_entry.connect_changed(move |entry| {
        if let Some(controller) = search_changed_controller.upgrade() {
            if controller.search_bar.is_visible() && !entry.text().trim().is_empty() {
                controller.search_current_page_debounced();
            }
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

    // Sem poll: as respostas dos serviços acordam a interface por
    // evento (ui_dispatch) e cada aba drena a caixa dela.
    if let Some(path) = initial_path {
        controller.open_document(path);
    }
    controller
}
