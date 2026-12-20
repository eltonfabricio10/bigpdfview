//! Grupos do menu principal: Arquivo, Editar, Exibir e
//! Ajuda/Sair. Os itens são os mesmos nas duas apresentações.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::document_actions::{open_paths_with_feedback, show_open_dialog};
use crate::i18n::tr;
use crate::session::load_recent_documents;
use crate::ui_commands::{dispatch_ui_command, UiCommand};
use crate::window::active_controller;

use crate::main_menu::{
    append_menu_item_full, append_menu_item_with_icon, append_menu_section_label,
    append_menu_separator, toggle_sidebar_visibility, MenuContext,
};

/// Grupo Arquivo: abrir, imprimir logo abaixo e recentes
/// (refeitos a cada abertura do menu).
pub(crate) fn build_arquivo_group(
    ctx: &MenuContext,
    menu_shortcuts: &HashMap<String, String>,
) -> (gtk::Box, gtk::Button, gtk::Button, Rc<dyn Fn()>) {
    let arquivo_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let menu_open_context = ctx.base_open_context.clone();
    let menu_open_tab_manager = ctx.tab_manager.clone();
    let menu_last_directory = ctx.last_directory.clone();
    let file_open_item = append_menu_item_full(
        &arquivo_box,
        Some("bigpdfview-folder-open-symbolic"),
        &tr("Open PDF..."),
        menu_shortcuts.get("open_file").map(String::as_str),
        move || {
            show_open_dialog(
                menu_open_context.clone(),
                active_controller(&menu_open_tab_manager),
                menu_last_directory.clone(),
            );
        },
    );
    let menu_print_manager = ctx.tab_manager.clone();
    let file_print_item = append_menu_item_full(
        &arquivo_box,
        Some("bigpdfview-printer-symbolic"),
        &tr("Print"),
        menu_shortcuts.get("print").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&menu_print_manager) {
                controller.submit_print();
            }
        },
    );
    append_menu_separator(&arquivo_box);
    // Recentes direto na lista (sem submenu), refeitos a cada
    // abertura do menu para refletir o último documento aberto.
    let recents_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    arquivo_box.append(&recents_box);
    let refresh_recents = {
        let recents_context = ctx.base_open_context.clone();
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
            append_menu_section_label(&recents_box, &tr("Recent"));
            for path in recents {
                // Nome + pasta: dois "boleto.pdf" de pastas
                // diferentes precisam ser distinguíveis.
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| tr("Document"));
                let label = match path.parent() {
                    Some(parent) => format!("{name} — {}", parent.display()),
                    None => name,
                };
                let context = recents_context.clone();
                let tooltip = path.to_string_lossy().into_owned();
                let item = append_menu_item_full(
                    &recents_box,
                    Some("bigpdfview-history-symbolic"),
                    &label,
                    None,
                    move || {
                        open_paths_with_feedback(&context, vec![path.clone()]);
                    },
                );
                item.set_tooltip_text(Some(&tooltip));
            }
        });
        ctx.menu_popover.connect_show({
            let refresh_recents = refresh_recents.clone();
            move |_| refresh_recents()
        });
        refresh_recents
    };
    (
        arquivo_box,
        file_open_item,
        file_print_item,
        refresh_recents,
    )
}

/// Grupo Editar: buscar, ir para página e uso diário (copiar,
/// selecionar, OCR e exportações). Devolve também os itens que só
/// fazem sentido com documento aberto.
pub(crate) fn build_editar_group(
    ctx: &MenuContext,
    menu_shortcuts: &HashMap<String, String>,
) -> (gtk::Box, gtk::Button, gtk::Button, Vec<gtk::Button>) {
    let editar_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let menu_search_manager = ctx.tab_manager.clone();
    let edit_focus_item = append_menu_item_full(
        &editar_box,
        Some("bigpdfview-search-symbolic"),
        &tr("Search in document"),
        menu_shortcuts.get("focus_search").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&menu_search_manager) {
                dispatch_ui_command(controller, UiCommand::FocusSearch);
            }
        },
    );
    let jump_page_manager = ctx.tab_manager.clone();
    let jump_page_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-corner-up-right-symbolic",
        &tr("Go to page..."),
        move || {
            if let Some(controller) = active_controller(&jump_page_manager) {
                dispatch_ui_command(controller, UiCommand::JumpToPage);
            }
        },
    );
    // Uso diário: copiar, selecionar, OCR e exportações.
    let copy_manager = ctx.tab_manager.clone();
    let copy_item = append_menu_item_full(
        &editar_box,
        Some("bigpdfview-copy-symbolic"),
        &tr("Copy selected text"),
        Some("Ctrl+C"),
        move || {
            if let Some(controller) = active_controller(&copy_manager) {
                crate::page_interaction::copy_selection(&controller);
            }
        },
    );
    let select_all_manager = ctx.tab_manager.clone();
    let select_all_item = append_menu_item_full(
        &editar_box,
        Some("bigpdfview-text-select-symbolic"),
        &tr("Select all on page"),
        Some("Ctrl+A"),
        move || {
            if let Some(controller) = active_controller(&select_all_manager) {
                crate::page_interaction::select_all(&controller);
            }
        },
    );
    let ocr_manager = ctx.tab_manager.clone();
    let ocr_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-scan-text-symbolic",
        &tr("Recognize page text (OCR)"),
        move || {
            if let Some(controller) = active_controller(&ocr_manager) {
                crate::ocr_ui::start_ocr(&controller);
            }
        },
    );
    let extract_manager = ctx.tab_manager.clone();
    let extract_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-file-export-symbolic",
        &tr("Extract pages..."),
        move || {
            if let Some(controller) = active_controller(&extract_manager) {
                crate::export_ui::show_extract_dialog(&controller);
            }
        },
    );
    let image_manager = ctx.tab_manager.clone();
    let image_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-photo-symbolic",
        &tr("Save page as image..."),
        move || {
            if let Some(controller) = active_controller(&image_manager) {
                crate::export_ui::show_page_image_dialog(&controller);
            }
        },
    );
    append_menu_separator(&editar_box);
    let menu_settings_manager = ctx.tab_manager.clone();
    let settings_window = ctx.window.clone();
    let settings_saved_refresh = ctx.update_empty_state.clone();
    let settings_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-settings-symbolic",
        &tr("Settings"),
        move || {
            // Configurações não precisam de documento: abrem com o
            // controlador ativo quando houver, sem ele caso contrário.
            let settings = crate::session::current_app_settings();
            let dialog = crate::dialogs::build_settings_dialog(
                &settings_window,
                settings,
                active_controller(&menu_settings_manager),
                settings_saved_refresh.clone(),
            );
            dialog.present();
        },
    );
    let doc_sensitive_items = vec![
        edit_focus_item.clone(),
        jump_page_item.clone(),
        copy_item,
        select_all_item,
        ocr_item,
        extract_item,
        image_item,
    ];
    (
        editar_box,
        edit_focus_item,
        settings_item,
        doc_sensitive_items,
    )
}

/// Grupo Exibir: layout, ajustar, zoom e painéis.
#[allow(clippy::type_complexity)]
pub(crate) fn build_exibir_group(
    ctx: &MenuContext,
    menu_shortcuts: &HashMap<String, String>,
    doc_sensitive_items: &mut Vec<gtk::Button>,
) -> (
    gtk::Box,
    Vec<(gtk::Button, String, crate::viewer_state::LayoutMode)>,
    gtk::Button,
    gtk::Button,
    gtk::Button,
    gtk::Button,
) {
    let exibir_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let mut layout_items: Vec<(gtk::Button, String, crate::viewer_state::LayoutMode)> = Vec::new();
    for (icon, label, mode) in [
        (
            "bigpdfview-file-symbolic",
            tr("Single page"),
            crate::viewer_state::LayoutMode::SinglePage,
        ),
        (
            "bigpdfview-layout-rows-symbolic",
            tr("Continuous"),
            crate::viewer_state::LayoutMode::Continuous,
        ),
        (
            "bigpdfview-columns-2-symbolic",
            tr("Two pages"),
            crate::viewer_state::LayoutMode::TwoPage,
        ),
    ] {
        let manager = ctx.tab_manager.clone();
        let item = append_menu_item_with_icon(&exibir_box, icon, &label, move || {
            if let Some(controller) = active_controller(&manager) {
                controller.set_layout_mode(mode);
            }
        });
        layout_items.push((item.clone(), label, mode));
        doc_sensitive_items.push(item);
    }
    let fit_w_manager = ctx.tab_manager.clone();
    let fit_width_item = append_menu_item_full(
        &exibir_box,
        Some("bigpdfview-arrows-horizontal-symbolic"),
        &tr("Fit to width"),
        menu_shortcuts.get("fit_width").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&fit_w_manager) {
                dispatch_ui_command(controller, UiCommand::FitWidth);
            }
        },
    );
    doc_sensitive_items.push(fit_width_item.clone());
    let fit_p_manager = ctx.tab_manager.clone();
    let fit_page_item = append_menu_item_full(
        &exibir_box,
        Some("bigpdfview-frame-symbolic"),
        &tr("Fit to page"),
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
    let zoom_label = gtk::Label::new(Some(&tr("Zoom")));
    zoom_label.add_css_class("dim-label");
    zoom_row.append(&zoom_label);
    for (scale, label) in [
        (0.5, "50%"),
        (0.75, "75%"),
        (1.0, "100%"),
        (1.5, "150%"),
        (2.0, "200%"),
    ] {
        let manager = ctx.tab_manager.clone();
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
    let menu_sidebar = ctx.sidebar.clone();
    let view_sidebar_item = append_menu_item_with_icon(
        &exibir_box,
        "bigpdfview-layout-sidebar-symbolic",
        &tr("Toggle thumbnails"),
        move || {
            toggle_sidebar_visibility(&menu_sidebar);
        },
    );
    let auxiliary_sidebar = ctx.auxiliary_sidebar.clone();
    let auxiliary_paned = ctx.document_paned.clone();
    let view_auxiliary_sidebar_item = append_menu_item_with_icon(
        &exibir_box,
        "bigpdfview-file-info-symbolic",
        &tr("Toggle outline and details"),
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
    (
        exibir_box,
        layout_items,
        fit_width_item,
        fit_page_item,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
    )
}

/// Grupos Ajuda (sobre) e Sair (fechar documento, sair).
/// Configurações ficam no Editar, como pediu o Elton.
pub(crate) fn build_ajuda_sair_groups(
    ctx: &MenuContext,
    doc_sensitive_items: &mut Vec<gtk::Button>,
) -> (gtk::Box, gtk::Box, gtk::Button, gtk::Button) {
    let ajuda_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let sair_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let file_close_manager = ctx.tab_manager.clone();
    let file_close_item = append_menu_item_with_icon(
        &sair_box,
        "bigpdfview-x-symbolic",
        &tr("Close document"),
        move || {
            if let Some(controller) = active_controller(&file_close_manager) {
                dispatch_ui_command(controller, UiCommand::CloseActiveDocument);
            }
        },
    );
    doc_sensitive_items.push(file_close_item);
    let about_window = ctx.window.clone();
    let help_about_item = append_menu_item_with_icon(
        &ajuda_box,
        "bigpdfview-info-circle-symbolic",
        &tr("About"),
        move || {
            crate::dialogs::show_about_dialog(&about_window);
        },
    );
    let quit_window = ctx.window.clone();
    let quit_item = append_menu_item_with_icon(
        &sair_box,
        "bigpdfview-logout-symbolic",
        &tr("Quit"),
        move || {
            // Fechar a janela (não quit direto): a confirmação de
            // trabalho em andamento vale também pelo menu.
            quit_window.close();
        },
    );

    (ajuda_box, sair_box, help_about_item, quit_item)
}
