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
use crate::document_actions::{open_document_in_new_tab, show_open_dialog, OpenDocumentContext};
use crate::document_tabs::DocumentTabManager;
use crate::keyboard::KeyAction;
use crate::layout::{
    cairo_search_highlight_rects, continuous_page_at_offset_for_sizes, continuous_page_tops,
    rotated_size, CONTINUOUS_SIDE_MARGIN,
};
use crate::printing::PrintService;
use crate::session::{
    last_directory_for_home_path, last_window_geometry_for_home_path,
    last_window_state_for_home_path, load_app_settings, load_recent_documents,
    newest_valid_recent_document, remember_resume_last_document, remember_window_geometry,
    remember_window_state, should_resume_last_document,
};
use crate::sidebar::{build_sidebar, SidebarBuildContext};
use crate::ui_commands::{dispatch_ui_command, UiCommand};
use crate::ui_helpers::action_button;
use crate::viewer_state::{LayoutMode, SplitViewMode, ViewerState, DEFAULT_ZOOM};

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
    pub menu_bar: gtk::Box,
    pub header: gtk::HeaderBar,
    /// Shared fullscreen flag (B26): one Rc for the whole window.
    pub fullscreen_active: Rc<Cell<bool>>,
    /// The window's sidebars (M3): presentation hides them.
    pub sidebar: Rc<RefCell<Option<gtk::Box>>>,
    pub auxiliary_sidebar: Rc<RefCell<Option<gtk::Box>>>,
    /// Whether each sidebar was visible before presentation (M3).
    pub presentation_sidebar_was_visible: Rc<Cell<bool>>,
    pub presentation_aux_was_visible: Rc<Cell<bool>>,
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
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_margin_top(4);
    row.set_margin_bottom(4);
    row.set_margin_start(6);
    row.set_margin_end(6);

    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(16);
    let label_widget = gtk::Label::new(Some(label));
    label_widget.set_xalign(0.0);
    label_widget.set_hexpand(true);
    row.append(&icon);
    row.append(&label_widget);

    let button = gtk::Button::new();
    button.set_child(Some(&row));
    button.set_has_frame(false);
    button.connect_clicked(move |_| on_click());
    menu_box.append(&button);
    button
}

fn append_menu_separator(menu_box: &gtk::Box) {
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.set_margin_start(6);
    sep.set_margin_end(6);
    sep.set_margin_top(4);
    sep.set_margin_bottom(4);
    menu_box.append(&sep);
}

fn create_submenu_button(label: &str) -> (gtk::MenuButton, gtk::Box) {
    let button = gtk::MenuButton::new();
    button.set_label(label);
    button.set_has_frame(false);
    button.set_always_show_arrow(true);

    let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    menu_box.set_margin_start(6);
    menu_box.set_margin_end(6);
    menu_box.set_margin_top(4);
    menu_box.set_margin_bottom(4);

    let popover = gtk::Popover::new();
    popover.set_child(Some(&menu_box));
    button.set_popover(Some(&popover));

    (button, menu_box)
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
    let item = gtk::Button::new();
    item.set_halign(gtk::Align::Fill);
    item.set_hexpand(true);
    item.set_has_frame(false);
    item.add_css_class("flat");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    content.set_halign(gtk::Align::Fill);
    content.set_hexpand(true);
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

const SIDEBAR_DEFAULT_WIDTH: i32 = 220;
const SIDEBAR_MIN_WIDTH: i32 = 136;
const SIDEBAR_HIDE_THRESHOLD: i32 = 84;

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
    if let Some((was_maximized, was_fullscreen)) = last_window_state_for_home_path() {
        if was_maximized {
            window.maximize();
        }
        if was_fullscreen {
            window.fullscreen();
        }
    }

    let shell = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let menu_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    menu_bar.set_hexpand(true);
    menu_bar.set_margin_start(4);
    menu_bar.set_margin_end(4);
    menu_bar.set_margin_top(2);
    menu_bar.set_margin_bottom(2);
    let (menu_file, file_menu_box) = create_menu_button("Arquivo");
    let (menu_edit, edit_menu_box) = create_menu_button("Editar");
    let (menu_view, view_menu_box) = create_menu_button("Exibir");
    let (menu_tabs, tabs_menu_box) = create_menu_button("Abas");
    let (menu_bookmarks, bookmarks_menu_box) = create_menu_button("Marcadores");
    let (menu_help, help_menu_box) = create_menu_button("Ajuda");
    menu_bar.append(&menu_file);
    menu_bar.append(&menu_edit);
    menu_bar.append(&menu_view);
    menu_bar.append(&menu_tabs);
    menu_bar.append(&menu_bookmarks);
    menu_bar.append(&menu_help);
    let header = gtk::HeaderBar::new();
    let title = gtk::Label::new(Some("gpdfview"));
    header.set_title_widget(Some(&title));

    let sidebar_button = action_button("sidebar-show-symbolic", "Alternar painel de miniaturas");
    header.pack_start(&sidebar_button);
    let open_button = action_button("document-open-symbolic", "Abrir um documento PDF");
    header.pack_start(&open_button);
    let fullscreen_button = action_button("view-fullscreen-symbolic", "Alternar tela cheia");
    header.pack_end(&fullscreen_button);
    let presentation_button = action_button(
        "view-presentation-symbolic",
        "Alternar modo de apresentação",
    );
    header.pack_end(&presentation_button);
    let properties_button =
        action_button("document-properties-symbolic", "Propriedades do documento");
    header.pack_end(&properties_button);
    let print_button = action_button(
        "printer-symbolic",
        "Enviar o PDF atual para a impressora padrão",
    );
    print_button.set_sensitive(false);
    header.pack_end(&print_button);

    let toolbar_host = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let search_host = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    search_host.set_visible(false);

    let last_directory = last_directory_for_home_path();

    let notebook = gtk::Notebook::new();
    notebook.set_scrollable(true);
    notebook.set_show_border(false);
    notebook.set_show_tabs(false);
    notebook.set_tab_pos(gtk::PositionType::Top);
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);

    let tab_manager = Rc::new(RefCell::new(DocumentTabManager::new(notebook.clone())));

    // B26: one shared fullscreen flag for the whole window — every
    // tab's controller carries the same Rc.
    let fullscreen_active = Rc::new(Cell::new(false));
    // M3: presentation hides the sidebars. They are built after the
    // first controller, so the handles start empty and build_ui fills
    // them in right after build_sidebar.
    let sidebar_handle: Rc<RefCell<Option<gtk::Box>>> = Rc::new(RefCell::new(None));
    let auxiliary_sidebar_handle: Rc<RefCell<Option<gtk::Box>>> = Rc::new(RefCell::new(None));
    let presentation_sidebar_was_visible = Rc::new(Cell::new(false));
    let presentation_aux_was_visible = Rc::new(Cell::new(false));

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
        menu_bar: menu_bar.clone(),
        header: header.clone(),
        fullscreen_active: fullscreen_active.clone(),
        sidebar: sidebar_handle.clone(),
        auxiliary_sidebar: auxiliary_sidebar_handle.clone(),
        presentation_sidebar_was_visible: presentation_sidebar_was_visible.clone(),
        presentation_aux_was_visible: presentation_aux_was_visible.clone(),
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
        app: app.clone(),
        window: window.clone(),
        tab_manager: tab_manager.clone(),
        title_label: title.clone(),
        print_button: print_button.clone(),
        controller: initial.clone(),
        toolbar_host: toolbar_host.clone(),
        search_host: search_host.clone(),
    });
    sidebar.set_visible(true);
    auxiliary_sidebar.set_visible(false);
    *sidebar_handle.borrow_mut() = Some(sidebar.clone());
    *auxiliary_sidebar_handle.borrow_mut() = Some(auxiliary_sidebar.clone());

    let document_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    document_paned.set_start_child(Some(&notebook));
    document_paned.set_end_child(Some(&auxiliary_sidebar));
    document_paned.set_resize_start_child(true);
    document_paned.set_resize_end_child(false);
    document_paned.set_shrink_start_child(false);
    document_paned.set_shrink_end_child(true);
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
    shell.append(&menu_bar);
    shell.append(&toolbar_host);
    shell.append(&content_paned);
    shell.append(&search_host);
    let open_window = window.clone();
    let open_tab_manager = tab_manager.clone();
    let open_app = app.clone();
    let sidebar_toggle = sidebar.clone();
    sidebar_button.connect_clicked(move |_| {
        toggle_sidebar_visibility(&sidebar_toggle);
    });

    let menu_open_tab_manager = open_tab_manager.clone();
    let menu_open_app = open_app.clone();
    let menu_open_window = open_window.clone();
    let menu_open_fullscreen_active = fullscreen_active.clone();
    let menu_open_sidebar_handle = sidebar_handle.clone();
    let menu_open_auxiliary_sidebar_handle = auxiliary_sidebar_handle.clone();
    let menu_open_presentation_sidebar_was_visible = presentation_sidebar_was_visible.clone();
    let menu_open_presentation_aux_was_visible = presentation_aux_was_visible.clone();
    let menu_open_title = title.clone();
    let menu_open_print_button = print_button.clone();
    let menu_open_toolbar_host = toolbar_host.clone();
    let menu_open_search_host = search_host.clone();
    let menu_open_menu_bar = menu_bar.clone();
    let menu_open_header = header.clone();
    let menu_last_directory = last_directory.clone();
    let menu_shortcuts = load_app_settings().shortcuts;
    let file_open_item = append_menu_item_with_shortcut(
        &file_menu_box,
        "Abrir PDF...",
        menu_shortcuts.get("open_file").map(String::as_str),
        move || {
            show_open_dialog(
                OpenDocumentContext {
                    app: menu_open_app.clone(),
                    window: menu_open_window.clone(),
                    tab_manager: menu_open_tab_manager.clone(),
                    title_label: menu_open_title.clone(),
                    print_button: menu_open_print_button.clone(),
                    toolbar_host: menu_open_toolbar_host.clone(),
                    search_host: menu_open_search_host.clone(),
                    menu_bar: menu_open_menu_bar.clone(),
                    header: menu_open_header.clone(),
                    fullscreen_active: menu_open_fullscreen_active.clone(),
                    sidebar: menu_open_sidebar_handle.clone(),
                    auxiliary_sidebar: menu_open_auxiliary_sidebar_handle.clone(),
                    presentation_sidebar_was_visible: menu_open_presentation_sidebar_was_visible
                        .clone(),
                    presentation_aux_was_visible: menu_open_presentation_aux_was_visible.clone(),
                },
                active_controller(&menu_open_tab_manager),
                menu_last_directory.clone(),
            );
        },
    );
    let menu_print_manager = tab_manager.clone();
    let file_print_item = append_menu_item(&file_menu_box, "Imprimir", move || {
        if let Some(controller) = active_controller(&menu_print_manager) {
            controller.submit_print();
        }
    });
    let menu_cancel_manager = tab_manager.clone();
    let _file_cancel_item = append_menu_item(&file_menu_box, "Cancelar impressão", move || {
        if let Some(controller) = active_controller(&menu_cancel_manager) {
            controller.cancel_print();
        }
    });
    let menu_props_manager = tab_manager.clone();
    let file_properties_item = append_menu_item_with_icon(
        &file_menu_box,
        "document-properties-symbolic",
        "Propriedades",
        move || {
            if let Some(controller) = active_controller(&menu_props_manager) {
                dispatch_ui_command(controller, UiCommand::ShowDocumentProperties);
            }
        },
    );
    append_menu_separator(&file_menu_box);
    let file_close_manager = tab_manager.clone();
    let file_close_item = append_menu_item_with_icon(
        &file_menu_box,
        "window-close-symbolic",
        "Fechar documento",
        move || {
            if let Some(controller) = active_controller(&file_close_manager) {
                dispatch_ui_command(controller, UiCommand::CloseActiveDocument);
            }
        },
    );

    let menu_search_manager = tab_manager.clone();
    let edit_focus_item = append_menu_item_with_shortcut(
        &edit_menu_box,
        "Focar busca",
        menu_shortcuts.get("focus_search").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&menu_search_manager) {
                dispatch_ui_command(controller, UiCommand::FocusSearch);
            }
        },
    );
    let edit_next_manager = tab_manager.clone();
    let edit_next_match_item = append_menu_item(&edit_menu_box, "Próximo resultado", move || {
        if let Some(controller) = active_controller(&edit_next_manager) {
            controller.search_next_match();
        }
    });
    let edit_prev_manager = tab_manager.clone();
    let edit_prev_match_item = append_menu_item(&edit_menu_box, "Resultado anterior", move || {
        if let Some(controller) = active_controller(&edit_prev_manager) {
            controller.search_previous_match();
        }
    });
    let first_page_manager = tab_manager.clone();
    let first_page_item = append_menu_item_with_shortcut(
        &edit_menu_box,
        "Primeira página",
        Some("Home"),
        move || {
            if let Some(controller) = active_controller(&first_page_manager) {
                controller.handle_key_action(KeyAction::FirstPage);
            }
        },
    );
    let last_page_manager = tab_manager.clone();
    let last_page_item =
        append_menu_item_with_shortcut(&edit_menu_box, "Última página", Some("End"), move || {
            if let Some(controller) = active_controller(&last_page_manager) {
                controller.handle_key_action(KeyAction::LastPage);
            }
        });
    first_page_item.set_sensitive(false);
    last_page_item.set_sensitive(false);
    edit_next_match_item.set_sensitive(false);
    edit_prev_match_item.set_sensitive(false);
    let history_back_manager = tab_manager.clone();
    let history_back_item = append_menu_item(&edit_menu_box, "Voltar para página", move || {
        if let Some(controller) = active_controller(&history_back_manager) {
            controller.go_page_back();
        }
    });
    let history_forward_manager = tab_manager.clone();
    let history_forward_item =
        append_menu_item(&edit_menu_box, "Avançar para página", move || {
            if let Some(controller) = active_controller(&history_forward_manager) {
                controller.go_page_forward();
            }
        });
    history_back_item.set_sensitive(false);
    history_forward_item.set_sensitive(false);

    append_menu_separator(&edit_menu_box);
    let jump_page_manager = tab_manager.clone();
    let jump_page_item = append_menu_item_with_icon(
        &edit_menu_box,
        "go-jump-symbolic",
        "Pular para página...",
        move || {
            if let Some(controller) = active_controller(&jump_page_manager) {
                dispatch_ui_command(controller, UiCommand::JumpToPage);
            }
        },
    );

    let menu_sidebar = sidebar.clone();
    let view_sidebar_item =
        append_menu_item(&view_menu_box, "Alternar painel lateral", move || {
            toggle_sidebar_visibility(&menu_sidebar);
        });
    let auxiliary_sidebar = auxiliary_sidebar.clone();
    let auxiliary_paned = document_paned.clone();
    let view_auxiliary_sidebar_item =
        append_menu_item(&view_menu_box, "Alternar painel auxiliar", move || {
            let visible = !auxiliary_sidebar.is_visible();
            auxiliary_sidebar.set_visible(visible);
            if visible {
                // The divider sits at a fixed 820 px, which squeezes
                // the 180 px panel off-screen on narrow windows: give
                // the panel room by moving the divider left.
                let width = auxiliary_paned.width();
                if width > 220 {
                    auxiliary_paned.set_position(width - 200);
                }
            }
        });
    let view_fullscreen_manager = tab_manager.clone();
    let view_fullscreen_item = append_menu_item_with_shortcut(
        &view_menu_box,
        "Tela cheia",
        menu_shortcuts.get("toggle_fullscreen").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&view_fullscreen_manager) {
                dispatch_ui_command(controller, UiCommand::ToggleFullscreen);
            }
        },
    );
    let view_presentation_manager = tab_manager.clone();
    let view_presentation_item = append_menu_item_with_shortcut(
        &view_menu_box,
        "Modo de apresentação",
        menu_shortcuts
            .get("toggle_presentation")
            .map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&view_presentation_manager) {
                dispatch_ui_command(controller, UiCommand::TogglePresentation);
            }
        },
    );
    append_menu_separator(&view_menu_box);
    let (layout_button, layout_menu_box) = create_submenu_button("Layout");
    view_menu_box.append(&layout_button);
    let layout_single_manager = tab_manager.clone();
    append_menu_item_with_icon(
        &layout_menu_box,
        "view-page-continuous-symbolic",
        "Página única",
        move || {
            let Some(controller) = active_controller(&layout_single_manager) else {
                return;
            };
            controller.set_layout_mode(crate::viewer_state::LayoutMode::SinglePage);
        },
    );
    let layout_cont_manager = tab_manager.clone();
    append_menu_item_with_icon(
        &layout_menu_box,
        "view-pages-symbolic",
        "Contínuo",
        move || {
            let Some(controller) = active_controller(&layout_cont_manager) else {
                return;
            };
            controller.set_layout_mode(crate::viewer_state::LayoutMode::Continuous);
        },
    );
    let layout_two_manager = tab_manager.clone();
    append_menu_item_with_icon(
        &layout_menu_box,
        "view-dual-symbolic",
        "Duas páginas",
        move || {
            let Some(controller) = active_controller(&layout_two_manager) else {
                return;
            };
            controller.set_layout_mode(crate::viewer_state::LayoutMode::TwoPage);
        },
    );
    append_menu_separator(&view_menu_box);
    let (zoom_button, zoom_menu_box) = create_submenu_button("Zoom");
    view_menu_box.append(&zoom_button);
    let zoom_presets = [
        (0.5, "50%"),
        (0.75, "75%"),
        (1.0, "100%"),
        (1.25, "125%"),
        (1.5, "150%"),
        (2.0, "200%"),
        (3.0, "300%"),
    ];
    for (scale, label) in zoom_presets {
        let manager = tab_manager.clone();
        append_menu_item_with_icon(&zoom_menu_box, "zoom-in-symbolic", label, move || {
            if let Some(controller) = active_controller(&manager) {
                dispatch_ui_command(controller, UiCommand::ZoomPreset(scale));
            }
        });
    }
    append_menu_separator(&zoom_menu_box);
    let fit_w_manager = tab_manager.clone();
    append_menu_item_with_icon(
        &zoom_menu_box,
        "zoom-fit-best-symbolic",
        "Ajustar à largura",
        move || {
            if let Some(controller) = active_controller(&fit_w_manager) {
                dispatch_ui_command(controller, UiCommand::FitWidth);
            }
        },
    );
    let fit_p_manager = tab_manager.clone();
    append_menu_item_with_icon(
        &zoom_menu_box,
        "zoom-fit-best-symbolic",
        "Ajustar à página",
        move || {
            if let Some(controller) = active_controller(&fit_p_manager) {
                dispatch_ui_command(controller, UiCommand::FitPage);
            }
        },
    );
    let view_split_horizontal_manager = tab_manager.clone();
    let view_split_horizontal_item =
        append_menu_item(&view_menu_box, "Dividir horizontalmente", move || {
            if let Some(controller) = active_controller(&view_split_horizontal_manager) {
                dispatch_ui_command(controller, UiCommand::ToggleSplitViewHorizontal);
            }
        });
    let view_split_vertical_manager = tab_manager.clone();
    let view_split_vertical_item =
        append_menu_item(&view_menu_box, "Dividir verticalmente", move || {
            if let Some(controller) = active_controller(&view_split_vertical_manager) {
                dispatch_ui_command(controller, UiCommand::ToggleSplitViewVertical);
            }
        });
    let view_close_split_manager = tab_manager.clone();
    let view_close_split_item = append_menu_item(&view_menu_box, "Fechar divisão", move || {
        if let Some(controller) = active_controller(&view_close_split_manager) {
            dispatch_ui_command(controller, UiCommand::CloseSplitView);
        }
    });
    let view_sync_split_manager = tab_manager.clone();
    let view_sync_split_item =
        append_menu_item(&view_menu_box, "Sincronizar painéis", move || {
            if let Some(controller) = active_controller(&view_sync_split_manager) {
                dispatch_ui_command(controller, UiCommand::ToggleSplitSync);
            }
        });

    let previous_tab_manager = tab_manager.clone();
    let previous_tab_item = append_menu_item(&tabs_menu_box, "Aba anterior", move || {
        let _ = previous_tab_manager.borrow().select_previous_tab();
    });
    let next_tab_manager = tab_manager.clone();
    let next_tab_item = append_menu_item(&tabs_menu_box, "Próxima aba", move || {
        let _ = next_tab_manager.borrow().select_next_tab();
    });
    let close_tab_manager = tab_manager.clone();
    let close_tab_item = append_menu_item(&tabs_menu_box, "Fechar aba atual", move || {
        let _ = close_tab_manager.borrow().close_current_tab();
    });

    // B4: the restore opens a NEW tab, and the status goes to the new
    // tab's controller (or the active one on error) — never to the
    // first controller ever created, whose tab may be closed.
    let restore_tab_manager = tab_manager.clone();
    let restore_tab_app = app.clone();
    let restore_tab_window = window.clone();
    let restore_tab_title = title.clone();
    let restore_tab_button = print_button.clone();
    let restore_toolbar_host = toolbar_host.clone();
    let restore_fullscreen_active = fullscreen_active.clone();
    let restore_sidebar_handle = sidebar_handle.clone();
    let restore_auxiliary_sidebar_handle = auxiliary_sidebar_handle.clone();
    let restore_presentation_sidebar_was_visible = presentation_sidebar_was_visible.clone();
    let restore_presentation_aux_was_visible = presentation_aux_was_visible.clone();
    let restore_search_host = search_host.clone();
    let restore_menu_bar = menu_bar.clone();
    let restore_header = header.clone();
    let restore_tab_item = append_menu_item(&tabs_menu_box, "Restaurar última aba", move || {
        let path = { restore_tab_manager.borrow().restore_last_closed_path() };
        let Some(path) = path else {
            if let Some(controller) = active_controller(&restore_tab_manager) {
                controller
                    .status
                    .set_text("Não há aba fechada para restaurar.");
            }
            return;
        };
        match open_document_in_new_tab(
            &OpenDocumentContext {
                app: restore_tab_app.clone(),
                window: restore_tab_window.clone(),
                tab_manager: restore_tab_manager.clone(),
                title_label: restore_tab_title.clone(),
                print_button: restore_tab_button.clone(),
                toolbar_host: restore_toolbar_host.clone(),
                search_host: restore_search_host.clone(),
                menu_bar: restore_menu_bar.clone(),
                header: restore_header.clone(),
                fullscreen_active: restore_fullscreen_active.clone(),
                sidebar: restore_sidebar_handle.clone(),
                auxiliary_sidebar: restore_auxiliary_sidebar_handle.clone(),
                presentation_sidebar_was_visible: restore_presentation_sidebar_was_visible.clone(),
                presentation_aux_was_visible: restore_presentation_aux_was_visible.clone(),
            },
            path,
        ) {
            Ok(new_controller) => new_controller
                .status
                .set_text("Última aba fechada restaurada."),
            Err(error) => {
                if let Some(controller) = active_controller(&restore_tab_manager) {
                    controller
                        .status
                        .set_text(&format!("Não foi possível restaurar a aba: {error}"));
                } else {
                    eprintln!("Não foi possível restaurar a aba: {error}");
                }
            }
        }
    });
    restore_tab_item.set_sensitive(tab_manager.borrow().has_restorable_closed_path());

    let menu_favorite_manager = tab_manager.clone();
    let bookmarks_toggle_item = append_menu_item(
        &bookmarks_menu_box,
        "Alternar favorito do documento",
        move || {
            if let Some(controller) = active_controller(&menu_favorite_manager) {
                dispatch_ui_command(controller, UiCommand::ToggleFavoriteDocument);
            }
        },
    );
    let menu_page_bookmark_manager = tab_manager.clone();
    let page_bookmark_toggle_item = append_menu_item(
        &bookmarks_menu_box,
        "Alternar marcador da página",
        move || {
            if let Some(controller) = active_controller(&menu_page_bookmark_manager) {
                dispatch_ui_command(controller, UiCommand::ToggleCurrentPageBookmark);
            }
        },
    );

    let menu_settings_manager = tab_manager.clone();
    let settings_window = window.clone();
    let help_settings_item = append_menu_item(&help_menu_box, "Configurações", move || {
        // B4: settings need no document — open with the active
        // controller when there is one, without one otherwise.
        let settings = load_app_settings();
        let dialog = crate::dialogs::build_settings_dialog(
            &settings_window,
            settings,
            // The dialog takes an owned controller struct, not the Rc.
            active_controller(&menu_settings_manager).map(|controller| (*controller).clone()),
        );
        dialog.present();
    });
    let about_window = window.clone();
    let help_about_item = append_menu_item(&help_menu_box, "Sobre", move || {
        crate::dialogs::show_about_dialog(&about_window);
    });

    let mut shortcut_label_map = HashMap::new();
    for (action, item) in [
        ("open_file", &file_open_item),
        ("focus_search", &edit_focus_item),
        ("toggle_fullscreen", &view_fullscreen_item),
        ("toggle_presentation", &view_presentation_item),
    ] {
        if let Some(label) = menu_shortcut_label(item) {
            shortcut_label_map.insert(action.to_string(), label);
        }
    }
    let shortcut_labels = Rc::new(RefCell::new(shortcut_label_map));
    let observed_shortcut_controllers =
        Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));

    // Keep references alive and update sensitivity based on document availability.
    let _always_enabled_items = [
        file_open_item,
        edit_focus_item,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
        view_fullscreen_item,
        previous_tab_item.clone(),
        next_tab_item.clone(),
        close_tab_item.clone(),
        help_settings_item,
        help_about_item,
    ];
    let _doc_sensitive_refs = [
        file_print_item,
        file_properties_item,
        file_close_item,
        history_back_item.clone(),
        history_forward_item.clone(),
        jump_page_item,
        view_presentation_item,
        view_split_horizontal_item,
        view_split_vertical_item,
        view_close_split_item,
        view_sync_split_item,
        bookmarks_toggle_item,
        page_bookmark_toggle_item,
    ];
    let active_toolbar_host = toolbar_host.clone();
    let active_search_host = search_host.clone();
    let observed_history_controllers =
        Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));
    let weak_history_back = history_back_item.downgrade();
    let weak_history_forward = history_forward_item.downgrade();
    let weak_edit_next_match = edit_next_match_item.downgrade();
    let weak_edit_prev_match = edit_prev_match_item.downgrade();
    let weak_first_page = first_page_item.downgrade();
    let weak_last_page = last_page_item.downgrade();
    let weak_restore_tab = restore_tab_item.downgrade();
    let weak_restore_manager = Rc::downgrade(&tab_manager);
    // B43: clones for the closed-tabs subscription below — the
    // originals move into the active-controller subscription.
    let weak_restore_tab_closed = weak_restore_tab.clone();
    let weak_restore_manager_closed = weak_restore_manager.clone();
    let menu_shortcut_labels = shortcut_labels.clone();
    tab_manager
        .borrow()
        .subscribe_active_controller(move |controller| {
            if let (Some(item), Some(manager)) =
                (weak_restore_tab.upgrade(), weak_restore_manager.upgrade())
            {
                item.set_sensitive(manager.borrow().has_restorable_closed_path());
            }
            if let Some(current_toolbar) = active_toolbar_host.first_child() {
                active_toolbar_host.remove(&current_toolbar);
            }
            active_toolbar_host.append(&controller.toolbar);
            if let Some(current_search_bar) = active_search_host.first_child() {
                active_search_host.remove(&current_search_bar);
            }
            active_search_host.append(&controller.search_bar);
            active_search_host.set_visible(controller.search_bar.is_visible());
            let has_document = controller.state.borrow().path.is_some();
            for item in _doc_sensitive_refs.iter() {
                item.set_sensitive(has_document);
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
            if observed_history_controllers
                .borrow_mut()
                .insert(controller_id)
            {
                let state = Rc::downgrade(&controller.state);
                let back_item = weak_history_back.clone();
                let forward_item = weak_history_forward.clone();
                let first_item = weak_first_page.clone();
                let last_item = weak_last_page.clone();
                let next_match_item = weak_edit_next_match.clone();
                let prev_match_item = weak_edit_prev_match.clone();
                // B42: the document-dependent menu items (print,
                // presentation, split, bookmarks...) used to update
                // only on tab switches, so they stayed disabled after
                // the first document opened.
                let doc_sensitive_items = _doc_sensitive_refs.clone();
                controller.subscribe_state_changes(move || {
                    let Some(state) = state.upgrade() else {
                        return;
                    };
                    let state = state.borrow();
                    let has_document = state.path.is_some();
                    for item in doc_sensitive_items.iter() {
                        item.set_sensitive(has_document);
                    }
                    if let Some(item) = back_item.upgrade() {
                        item.set_sensitive(!state.page_history.is_empty());
                    }
                    if let Some(item) = forward_item.upgrade() {
                        item.set_sensitive(!state.forward_history.is_empty());
                    }
                    if let Some(item) = first_item.upgrade() {
                        item.set_sensitive(state.path.is_some() && state.page_index > 0);
                    }
                    if let Some(item) = last_item.upgrade() {
                        item.set_sensitive(
                            state.path.is_some() && state.page_index < state.page_count - 1,
                        );
                    }
                    let has_matches = !state.search_results.is_empty();
                    if let Some(item) = next_match_item.upgrade() {
                        item.set_sensitive(has_matches);
                    }
                    if let Some(item) = prev_match_item.upgrade() {
                        item.set_sensitive(has_matches);
                    }
                });
            }
            let state = controller.state.borrow();
            if let Some(item) = weak_history_back.upgrade() {
                item.set_sensitive(has_document && !state.page_history.is_empty());
            }
            if let Some(item) = weak_history_forward.upgrade() {
                item.set_sensitive(has_document && !state.forward_history.is_empty());
            }
            let has_pages = has_document && state.page_count > 0;
            if let Some(item) = weak_first_page.upgrade() {
                item.set_sensitive(has_pages && state.page_index > 0);
            }
            if let Some(item) = weak_last_page.upgrade() {
                item.set_sensitive(has_pages && state.page_index < state.page_count - 1);
            }
            let has_matches = !state.search_results.is_empty();
            if let Some(item) = weak_edit_next_match.upgrade() {
                item.set_sensitive(has_matches);
            }
            if let Some(item) = weak_edit_prev_match.upgrade() {
                item.set_sensitive(has_matches);
            }
        });

    // B43: the "Restaurar última aba" item also updates when a tab
    // closes — not only when the active tab changes.
    tab_manager.borrow().subscribe_closed_tabs_changed(move || {
        if let (Some(item), Some(manager)) = (
            weak_restore_tab_closed.upgrade(),
            weak_restore_manager_closed.upgrade(),
        ) {
            item.set_sensitive(manager.borrow().has_restorable_closed_path());
        }
    });

    let fullscreen_manager = tab_manager.clone();
    let fullscreen_window = window.clone();
    let fullscreen_header = header.clone();
    let fullscreen_menu_bar = menu_bar.clone();
    let fullscreen_toolbar_host = toolbar_host.clone();
    let fullscreen_active_no_doc = fullscreen_active.clone();
    fullscreen_button.connect_clicked(move |_| {
        if let Some(controller) = active_controller(&fullscreen_manager) {
            dispatch_ui_command(controller, UiCommand::ToggleFullscreen);
        } else {
            // B4: fullscreen is window-level and works with no tab.
            crate::navigation::toggle_fullscreen_no_document(
                &fullscreen_window,
                &fullscreen_header,
                &fullscreen_menu_bar,
                &fullscreen_toolbar_host,
                &fullscreen_active_no_doc,
            );
        }
    });
    let properties_manager = tab_manager.clone();
    properties_button.connect_clicked(move |_| {
        if let Some(controller) = active_controller(&properties_manager) {
            dispatch_ui_command(controller, UiCommand::ShowDocumentProperties);
        }
    });
    let presentation_manager = tab_manager.clone();
    let presentation_window = window.clone();
    let presentation_header = header.clone();
    let presentation_menu_bar = menu_bar.clone();
    let presentation_toolbar_host = toolbar_host.clone();
    let presentation_active_no_doc = fullscreen_active.clone();
    presentation_button.connect_clicked(move |_| {
        if let Some(controller) = active_controller(&presentation_manager) {
            dispatch_ui_command(controller, UiCommand::TogglePresentation);
        } else {
            // Presentation without a document is just fullscreen.
            crate::navigation::toggle_fullscreen_no_document(
                &presentation_window,
                &presentation_header,
                &presentation_menu_bar,
                &presentation_toolbar_host,
                &presentation_active_no_doc,
            );
        }
    });
    open_button.connect_clicked({
        let open_tab_manager = open_tab_manager.clone();
        let open_app = open_app.clone();
        let open_sidebar_handle = sidebar_handle.clone();
        let open_auxiliary_sidebar_handle = auxiliary_sidebar_handle.clone();
        let open_presentation_sidebar_was_visible = presentation_sidebar_was_visible.clone();
        let open_presentation_aux_was_visible = presentation_aux_was_visible.clone();
        let open_window = open_window.clone();
        let open_title = title.clone();
        let open_print_button = print_button.clone();
        let open_toolbar_host = toolbar_host.clone();
        let open_search_host = search_host.clone();
        let open_menu_bar = menu_bar.clone();
        let open_header = header.clone();
        let last_directory = last_directory.clone();
        move |_| {
            show_open_dialog(
                OpenDocumentContext {
                    app: open_app.clone(),
                    window: open_window.clone(),
                    tab_manager: open_tab_manager.clone(),
                    title_label: open_title.clone(),
                    print_button: open_print_button.clone(),
                    toolbar_host: open_toolbar_host.clone(),
                    search_host: open_search_host.clone(),
                    menu_bar: open_menu_bar.clone(),
                    header: open_header.clone(),
                    fullscreen_active: fullscreen_active.clone(),
                    sidebar: open_sidebar_handle.clone(),
                    auxiliary_sidebar: open_auxiliary_sidebar_handle.clone(),
                    presentation_sidebar_was_visible: open_presentation_sidebar_was_visible.clone(),
                    presentation_aux_was_visible: open_presentation_aux_was_visible.clone(),
                },
                active_controller(&open_tab_manager),
                last_directory.clone(),
            );
        }
    });
    let close_tab_manager = tab_manager.clone();
    window.connect_close_request(move |win| {
        let has_open_documents = close_tab_manager.borrow().has_open_documents();
        remember_resume_last_document(has_open_documents);
        let is_maximized = win.is_maximized();
        let is_fullscreen = win.is_fullscreen();
        remember_window_state(is_maximized, is_fullscreen);
        if !is_maximized && !is_fullscreen {
            let width = win.width();
            let height = win.height();
            if width > 0 && height > 0 {
                remember_window_geometry(width, height);
            }
        }
        gtk::glib::Propagation::Proceed
    });
    window.set_content(Some(&shell));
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
        menu_bar,
        header,
        fullscreen_active,
        sidebar,
        auxiliary_sidebar,
        presentation_sidebar_was_visible,
        presentation_aux_was_visible,
    } = params;
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    toolbar.set_hexpand(true);
    toolbar.set_margin_top(2);
    toolbar.set_margin_bottom(2);
    toolbar.set_margin_start(8);
    toolbar.set_margin_end(8);

    let previous_button = action_button("go-previous-symbolic", "Página anterior");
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
    let next_button = action_button("go-next-symbolic", "Próxima página");
    next_button.set_sensitive(false);
    let search_open_button = action_button("system-search-symbolic", "Mostrar busca no documento");
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Buscar no documento"));
    search_entry.set_hexpand(true);
    let search_button = action_button("system-search-symbolic", "Buscar no documento inteiro");
    let prev_match = action_button("go-up-symbolic", "Ocorrência anterior");
    let next_match = action_button("go-down-symbolic", "Próxima ocorrência");
    let search_case_sensitive =
        gtk::CheckButton::with_label("Diferenciar maiúsculas de minúsculas");
    search_case_sensitive.set_tooltip_text(Some("Diferenciar maiúsculas de minúsculas"));
    let search_whole_words = gtk::CheckButton::with_label("Palavras inteiras");
    let search_highlight_all = gtk::CheckButton::with_label("Destacar tudo");
    search_whole_words.set_tooltip_text(Some("Encontrar somente palavras inteiras"));
    search_highlight_all.set_tooltip_text(Some("Destacar todas as ocorrências na página"));
    prev_match.set_sensitive(false);
    next_match.set_sensitive(false);
    let zoom_out = action_button("zoom-out-symbolic", "Reduzir zoom");
    let (zoom_button, zoom_menu_box) = create_menu_button("100%");
    zoom_button.set_has_frame(true);
    zoom_button.set_tooltip_text(Some("Escolher nível de zoom"));
    zoom_button.set_size_request(88, -1);
    zoom_button.set_sensitive(false);
    let zoom_in = action_button("zoom-in-symbolic", "Ampliar zoom");
    let fit_width = action_button("zoom-fit-best-symbolic", "Ajustar à largura");
    let fit_page = action_button("zoom-fit-best-symbolic", "Ajustar à página");
    let layout_toggle = gtk::Button::with_label("Página única");
    layout_toggle.set_tooltip_text(Some("Alternar entre página única, contínuo e duas páginas"));
    let rotate_left = action_button("object-rotate-left-symbolic", "Girar à esquerda");
    let rotate_right = action_button("object-rotate-right-symbolic", "Girar à direita");
    let close_search_button = action_button("window-close-symbolic", "Fechar busca");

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
    let scrolled = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&drawing_area)
        .build();
    root.append(&scrolled);

    let status = gtk::Label::new(Some("Abra um PDF para começar"));
    status.set_xalign(0.0);
    status.set_margin_start(12);
    status.set_margin_end(12);
    status.set_margin_top(6);
    status.set_margin_bottom(6);
    root.append(&status);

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
        print_button,
        title,
        toolbar: toolbar.clone(),
        toolbar_host: toolbar_host.clone(),
        menu_bar,
        header,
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
        presentation_active: Rc::new(Cell::new(false)),
        presentation_was_fullscreen: Rc::new(Cell::new(false)),
        fullscreen_active,
        sidebar,
        auxiliary_sidebar,
        presentation_sidebar_was_visible,
        presentation_aux_was_visible,
        poll_active: Rc::new(Cell::new(false)),
        search_in_flight: Rc::new(Cell::new(0)),
        page_sizes_in_flight: Rc::new(RefCell::new(None)),
        worker_restarted_at: Rc::new(RefCell::new(None)),
        pending_view: Rc::new(RefCell::new(None)),
        search_debounce_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        spin_debounce_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
    });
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
    focus_click.connect_pressed(move |gesture, _, _, _| {
        // Presentation click-to-advance (M3): primary click goes to
        // the next page, secondary click to the previous one.
        if let Some(controller) = focus_click_controller.upgrade() {
            if controller.presentation_active.get() {
                match gesture.current_button() {
                    // Read the page index first and let the borrow
                    // drop: navigate_to borrows the state mutably,
                    // and a borrow held in the call argument panics
                    // (and aborts inside this GTK callback).
                    1 => {
                        let next = controller.state.borrow().page_index + 1;
                        controller.navigate_to(next);
                    }
                    3 => {
                        let previous = controller.state.borrow().page_index.saturating_sub(1);
                        controller.navigate_to(previous);
                    }
                    _ => {}
                }
                return;
            }
        }
        let adjustment = focus_scrolled.vadjustment();
        let value = adjustment.value();
        focus_area.grab_focus();
        adjustment.set_value(value);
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
        let split_mode = state.split_mode;
        let layout_mode = state.layout_mode;

        if split_mode == SplitViewMode::Off && layout_mode == LayoutMode::Continuous {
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
                    let y = tops[page_index as usize];
                    let (page_width, page_height) = page_dimensions(page_index);
                    let x = ((f64::from(width) - page_width) / 2.0).max(side_margin);
                    context.set_source_rgba(0.0, 0.0, 0.0, 0.12);
                    context.rectangle(x + 4.0, y + 6.0, page_width, page_height);
                    let _ = context.fill();

                    context.set_source_rgb(1.0, 1.0, 1.0);
                    context.rectangle(x, y, page_width, page_height);
                    let _ = context.fill_preserve();
                    context.set_source_rgba(0.0, 0.0, 0.0, 0.20);
                    context.set_line_width(1.0);
                    let _ = context.stroke();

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
                    let page_surface = draw_controller
                        .cache
                        .borrow_mut()
                        .get(&key)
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
                        let draw_x = x + ((page_width - surface_width) / 2.0).max(0.0);
                        let draw_y = y + ((page_height - surface_height) / 2.0).max(0.0);
                        context.save().ok();
                        context.rectangle(x, y, page_width, page_height);
                        context.clip();
                        if context.set_source_surface(&surface, draw_x, draw_y).is_ok() {
                            let _ = context.paint();
                        }
                        context.restore().ok();
                    }

                    if !highlights.is_empty() && page_index == current_page {
                        context.set_source_rgba(1.0, 0.9, 0.1, 0.45);
                        let highlight_rects =
                            cairo_search_highlight_rects(page_height_points, scale, &highlights);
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
            let pages: Vec<i32> = if split_mode != SplitViewMode::Off {
                state.split_pages()
            } else {
                match layout_mode {
                    LayoutMode::SinglePage => vec![state.page_index],
                    LayoutMode::Continuous => {
                        let start = (state.page_index - 2).max(0);
                        let end = (state.page_index + 2).min(state.page_count.max(1) - 1);
                        (start..=end).collect()
                    }
                    LayoutMode::TwoPage => state.two_page_layout_pages(),
                }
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
                if let Some(surface) = draw_controller.cache.borrow_mut().get(&key).cloned() {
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
            let mut offset_y = 16.0;

            for (index, (page_index, surface)) in page_surfaces.into_iter().enumerate() {
                let width_for_surface = f64::from(surface.width());
                let height_for_surface = f64::from(surface.height());
                let x = if split_mode != SplitViewMode::Off && total_pages > 1 {
                    match split_mode {
                        SplitViewMode::Horizontal => {
                            let gutter = 24.0;
                            let total_width = width_for_surface * 2.0 + gutter;
                            let left_margin = (f64::from(width) - total_width) / 2.0;
                            if index == 0 {
                                left_margin
                            } else {
                                left_margin + width_for_surface + gutter
                            }
                        }
                        SplitViewMode::Vertical | SplitViewMode::Off => {
                            (f64::from(width) - width_for_surface) / 2.0
                        }
                    }
                } else {
                    match layout_mode {
                        LayoutMode::TwoPage if total_pages > 1 => {
                            let gutter = 24.0;
                            let total_width = width_for_surface * 2.0 + gutter;
                            let left_margin = (f64::from(width) - total_width) / 2.0;
                            if index == 0 {
                                left_margin
                            } else {
                                left_margin + width_for_surface + gutter
                            }
                        }
                        _ => (f64::from(width) - width_for_surface) / 2.0,
                    }
                };
                let y = if split_mode == SplitViewMode::Vertical && total_pages > 1 {
                    let gutter = 24.0;
                    let total_height = height_for_surface * 2.0 + gutter;
                    let top_margin = (f64::from(height) - total_height) / 2.0;
                    if index == 0 {
                        top_margin
                    } else {
                        top_margin + height_for_surface + gutter
                    }
                } else {
                    match layout_mode {
                        LayoutMode::Continuous => offset_y,
                        _ => (f64::from(height) - height_for_surface) / 2.0,
                    }
                };
                context.set_source_rgb(1.0, 1.0, 1.0);
                context.rectangle(x, y, width_for_surface, height_for_surface);
                let _ = context.fill_preserve();
                context.set_source_rgba(0.0, 0.0, 0.0, 0.20);
                context.set_line_width(1.0);
                let _ = context.stroke();
                if context.set_source_surface(&surface, x, y).is_ok() {
                    let _ = context.paint();
                }
                if layout_mode == LayoutMode::Continuous {
                    offset_y += height_for_surface + 24.0;
                }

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
        let step = crate::navigation::scroll_zoom_step(delta_y, modifiers);
        if step != 0.0 {
            let Some(scroll_zoom) = scroll_zoom.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            scroll_zoom.change_zoom(step);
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
            let Some(continuous_sync_controller) = continuous_sync_controller.upgrade() else {
                return;
            };
            let (
                layout_mode,
                page_count,
                page_height_points,
                scale,
                rotation,
                current_page,
                page_sizes,
            ) = {
                let state = continuous_sync_controller.state.borrow();
                (
                    state.layout_mode,
                    state.page_count,
                    state.page_height_points,
                    state.scale,
                    state.rotation,
                    state.page_index,
                    state.page_sizes.clone(),
                )
            };
            if layout_mode != LayoutMode::Continuous
                || page_count <= 0
                || (page_height_points <= 0.0 && page_sizes.is_empty())
            {
                return;
            }

            let fallback_height_points = continuous_sync_controller
                .surface
                .borrow()
                .as_ref()
                .map(|surface| f64::from(surface.height()) / scale.max(0.1))
                .unwrap_or(page_height_points);
            // Per-page offsets (M1): with heterogeneous pages the uniform
            // stride picks the wrong page and can never reach the last one.
            let target_page = continuous_page_at_offset_for_sizes(
                adjustment.value(),
                adjustment.page_size(),
                &page_sizes,
                fallback_height_points,
                page_count,
                scale,
                rotation,
            );
            if target_page != current_page {
                continuous_sync_controller.navigate_to(target_page);
            }
        });

    let keyboard_controller = Rc::downgrade(&controller);
    let last_directory = last_directory_for_home_path();
    let open_window = window.clone();
    let open_app = app.clone();
    let open_tab_manager = tab_manager.clone();
    input_controller.connect_key_pressed(move |_, keyval, _, state| {
        let Some(keyboard_controller) = keyboard_controller.upgrade() else {
            return gtk::glib::Propagation::Proceed;
        };
        if keyval == gtk::gdk::Key::Escape
            && (keyboard_controller.fullscreen_active.get()
                || keyboard_controller.window.is_fullscreen())
        {
            if keyboard_controller.presentation_active.get() {
                keyboard_controller.toggle_presentation_mode();
            } else {
                crate::navigation::toggle_fullscreen(&keyboard_controller);
            }
            return gtk::glib::Propagation::Stop;
        }
        let key_name = keyval.name().unwrap_or_default();
        let settings = crate::session::load_app_settings();
        let action =
            crate::keyboard::resolve_key_action_with_settings(&key_name, state.bits(), &settings);
        if let Some(KeyAction::OpenFile) = action {
            show_open_dialog(
                OpenDocumentContext {
                    app: open_app.clone(),
                    window: open_window.clone(),
                    tab_manager: open_tab_manager.clone(),
                    title_label: keyboard_controller.title.clone(),
                    print_button: keyboard_controller.print_button.clone(),
                    toolbar_host: keyboard_controller.toolbar_host.clone(),
                    search_host: keyboard_controller.search_host.clone(),
                    menu_bar: keyboard_controller.menu_bar.clone(),
                    header: keyboard_controller.header.clone(),
                    fullscreen_active: keyboard_controller.fullscreen_active.clone(),
                    sidebar: keyboard_controller.sidebar.clone(),
                    auxiliary_sidebar: keyboard_controller.auxiliary_sidebar.clone(),
                    presentation_sidebar_was_visible: keyboard_controller
                        .presentation_sidebar_was_visible
                        .clone(),
                    presentation_aux_was_visible: keyboard_controller
                        .presentation_aux_was_visible
                        .clone(),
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
        let step = crate::session::load_app_settings()
            .zoom_step
            .clamp(0.05, 1.0);
        zoom_out_controller.change_zoom(-step);
    });
    let zoom_in_controller = Rc::downgrade(&controller);
    zoom_in.connect_clicked(move |_| {
        let Some(zoom_in_controller) = zoom_in_controller.upgrade() else {
            return;
        };
        let step = crate::session::load_app_settings()
            .zoom_step
            .clamp(0.05, 1.0);
        zoom_in_controller.change_zoom(step);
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
