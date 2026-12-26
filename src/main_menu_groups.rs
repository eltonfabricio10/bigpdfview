//! Grupos do menu principal: Arquivo, Editar, Exibir e
//! Ajuda/Sair. Os itens são os mesmos nas duas apresentações.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::document_actions::{open_paths_with_feedback, show_open_dialog};
use crate::i18n::tr;
use crate::recent_documents::confirm_clear_recent_documents;
use crate::session::load_recent_documents;
use crate::ui_commands::{dispatch_ui_command, UiCommand};
use crate::window::active_controller;

use crate::main_menu::{
    append_menu_item_full, append_menu_item_with_icon, append_menu_separator, menu_popover,
    toggle_sidebar_visibility, MenuContext,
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
    // Recentes num submenu: um item só no grupo Arquivo (ícone +
    // chevron) abrindo um popover aninhado para o lado com os
    // até 5 recentes, refeitos a cada abertura do menu. O grupo
    // muda de pai entre hambúrguer e barra clássica, mas o botão
    // e o popover dele viajam juntos dentro do grupo.
    let recents_button = gtk::MenuButton::new();
    recents_button.set_halign(gtk::Align::Fill);
    recents_button.set_hexpand(true);
    recents_button.set_has_frame(false);
    recents_button.add_css_class("flat");
    recents_button.set_always_show_arrow(false);
    recents_button.set_direction(gtk::ArrowType::Right);
    {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.set_halign(gtk::Align::Fill);
        content.set_hexpand(true);
        let icon = gtk::Image::from_icon_name("bigpdfview-history-symbolic");
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        content.append(&icon);
        let title = gtk::Label::new(Some(&tr("Recent")));
        title.set_xalign(0.0);
        title.set_hexpand(true);
        content.append(&title);
        let chevron = gtk::Image::from_icon_name("bigpdfview-chevron-right-symbolic");
        chevron.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
        chevron.add_css_class("dim-label");
        content.append(&chevron);
        recents_button.set_child(Some(&content));
    }
    let recents_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    recents_box.set_margin_start(6);
    recents_box.set_margin_end(6);
    recents_box.set_margin_top(6);
    recents_box.set_margin_bottom(6);
    recents_box.set_size_request(280, -1);
    // Mesmo teto/rolagem do menu principal: caminho comprido
    // elipsa no item, submenu não alarga nem passa da janela.
    let recents_popover = menu_popover(&recents_box);
    // Sem autohide: na barra clássica o menu pai também não tem
    // grab (hover troca de menu) e um filho com autohide nem
    // abre sem o grab do pai. O fechamento é manual: Esc/← aqui,
    // clique fora/Esc no menu pai, item clicado fecha tudo.
    recents_popover.set_autohide(false);
    recents_button.set_popover(Some(&recents_popover));
    arquivo_box.append(&recents_button);
    // Passar o mouse abre (com uma pausa curta para não abrir
    // só de atravessar o menu); sair antes da pausa cancela.
    // Clique e teclado (Enter/Espaço/→) abrem pelo MenuButton;
    // Esc/← fecham só o submenu.
    {
        let hover_generation = Rc::new(Cell::new(0u64));
        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter({
            let hover_generation = hover_generation.clone();
            let recents_button = recents_button.clone();
            move |_, _, _| {
                if !recents_button.is_sensitive() {
                    return;
                }
                let generation = hover_generation.get().wrapping_add(1);
                hover_generation.set(generation);
                let hover_generation = hover_generation.clone();
                let recents_button = recents_button.clone();
                gtk::glib::timeout_add_local_once(
                    std::time::Duration::from_millis(300),
                    move || {
                        if hover_generation.get() == generation && recents_button.is_sensitive() {
                            recents_button.popup();
                        }
                    },
                );
            }
        });
        motion.connect_leave({
            let hover_generation = hover_generation.clone();
            move |_| {
                hover_generation.set(hover_generation.get().wrapping_add(1));
            }
        });
        recents_button.add_controller(motion);
        // → abre com o item focado; ← dentro do submenu fecha e
        // devolve o foco ao item, como menu de verdade.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let recents_button = recents_button.clone();
            move |_, keyval, _, _| {
                if keyval == gtk::gdk::Key::Right && recents_button.is_sensitive() {
                    recents_button.popup();
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            }
        });
        recents_button.add_controller(keys);
        let submenu_keys = gtk::EventControllerKey::new();
        submenu_keys.connect_key_pressed({
            let recents_popover = recents_popover.clone();
            let recents_button = recents_button.clone();
            move |_, keyval, _, _| {
                if keyval == gtk::gdk::Key::Left || keyval == gtk::gdk::Key::Escape {
                    recents_popover.popdown();
                    recents_button.grab_focus();
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            }
        });
        recents_box.add_controller(submenu_keys);
        // Esc com o submenu aberto fecha só ele, mesmo com o
        // foco fora dele (botão hambúrguer): sem grab próprio,
        // o Esc fecharia o menu inteiro de uma vez. O grab do
        // popover do hambúrguer não deixa a tecla chegar à
        // janela, então o controlador mora nele. Na barra
        // clássica quem trata é o Esc do menu Arquivo.
        let escape_keys = gtk::EventControllerKey::new();
        escape_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        escape_keys.connect_key_pressed({
            let recents_popover = recents_popover.clone();
            let recents_button = recents_button.clone();
            move |_, keyval, _, _| {
                if keyval == gtk::gdk::Key::Escape && recents_popover.is_visible() {
                    recents_popover.popdown();
                    recents_button.grab_focus();
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            }
        });
        ctx.menu_popover.add_controller(escape_keys);
    }
    let refresh_recents = {
        let recents_context = ctx.base_open_context.clone();
        let recents_box = recents_box.clone();
        let recents_button = recents_button.clone();
        let clear_window = ctx.window.clone();
        let clear_toast_overlay = ctx.base_open_context.toast_overlay.clone();
        let clear_update_empty_state = ctx.update_empty_state.clone();
        let refresh_recents: Rc<dyn Fn()> = Rc::new(move || {
            while let Some(child) = recents_box.first_child() {
                recents_box.remove(&child);
            }
            let stored = load_recent_documents();
            let has_stored = !stored.is_empty();
            let recents: Vec<PathBuf> = stored
                .into_iter()
                .filter(|path| path.is_file())
                .take(5)
                .collect();
            let has_recents = !recents.is_empty();
            // Sem lista guardada o item fica desabilitado: nada de
            // submenu vazio nem item morto clicável. Lista só com
            // arquivo sumido ainda abre, para poder limpar.
            recents_button.set_sensitive(has_stored);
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
                // append_menu_item_full fecha todos os popovers
                // ancestrais: clicar num recente fecha o submenu
                // e o menu principal juntos.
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
            // Limpar no fim do submenu, separado dos documentos:
            // mesma confirmação da tela vazia. O clique fecha os
            // popovers (append_menu_item_full) e a confirmação
            // abre sobre a janela; ao limpar, o submenu esvazia,
            // o item Recentes desabilita e a tela vazia, se
            // estiver aparecendo, volta ao estado sem recentes.
            if has_stored {
                if has_recents {
                    append_menu_separator(&recents_box);
                }
                let clear_box = recents_box.clone();
                let clear_button = recents_button.clone();
                let clear_window = clear_window.clone();
                let clear_toast_overlay = clear_toast_overlay.clone();
                let clear_update_empty_state = clear_update_empty_state.clone();
                append_menu_item_full(
                    &recents_box,
                    Some("bigpdfview-x-symbolic"),
                    &tr("Clear recent documents"),
                    None,
                    move || {
                        let clear_box = clear_box.clone();
                        let clear_button = clear_button.clone();
                        let clear_update_empty_state = clear_update_empty_state.clone();
                        confirm_clear_recent_documents(
                            &clear_window,
                            &clear_toast_overlay,
                            Rc::new(move || {
                                while let Some(child) = clear_box.first_child() {
                                    clear_box.remove(&child);
                                }
                                clear_button.set_sensitive(false);
                                clear_update_empty_state();
                            }),
                        );
                    },
                );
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
    // Primeira/última página logo depois do "Ir para página":
    // mesmo destino do Home/End, com a tecla configurada ao lado.
    let first_page_manager = ctx.tab_manager.clone();
    let first_page_item = append_menu_item_full(
        &editar_box,
        Some("bigpdfview-arrow-bar-to-left-symbolic"),
        &tr("First page"),
        menu_shortcuts.get("first_page").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&first_page_manager) {
                controller.handle_key_action(crate::keyboard::KeyAction::FirstPage);
            }
        },
    );
    let last_page_manager = ctx.tab_manager.clone();
    let last_page_item = append_menu_item_full(
        &editar_box,
        Some("bigpdfview-arrow-bar-to-right-symbolic"),
        &tr("Last page"),
        menu_shortcuts.get("last_page").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&last_page_manager) {
                controller.handle_key_action(crate::keyboard::KeyAction::LastPage);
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
    let print_selection_manager = ctx.tab_manager.clone();
    let print_selection_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-printer-symbolic",
        &tr("Print selection"),
        move || {
            if let Some(controller) = active_controller(&print_selection_manager) {
                crate::print_selection::print_selection(&controller);
            }
        },
    );
    let speak_manager = ctx.tab_manager.clone();
    let speak_item = append_menu_item_with_icon(
        &editar_box,
        "audio-volume-high-symbolic",
        &tr("Read selection aloud"),
        move || {
            if let Some(controller) = active_controller(&speak_manager) {
                crate::speech::read_selection_aloud(&controller);
            }
        },
    );
    // Marca-texto só na tela: amarelo no atalho, cores no
    // menu, limpar todas ao lado. Nunca grava no PDF.
    let mut mark_items = Vec::new();
    for (color, label) in [
        (
            crate::text_highlight::HighlightColor::Yellow,
            tr("Mark text (yellow)"),
        ),
        (
            crate::text_highlight::HighlightColor::Green,
            tr("Mark text (green)"),
        ),
        (
            crate::text_highlight::HighlightColor::Pink,
            tr("Mark text (pink)"),
        ),
        (
            crate::text_highlight::HighlightColor::Blue,
            tr("Mark text (blue)"),
        ),
    ] {
        let mark_manager = ctx.tab_manager.clone();
        let shortcut = if color == crate::text_highlight::HighlightColor::Yellow {
            menu_shortcuts.get("mark_text").map(String::as_str)
        } else {
            None
        };
        mark_items.push(append_menu_item_full(
            &editar_box,
            Some("bigpdfview-text-select-symbolic"),
            &label,
            shortcut,
            move || {
                if let Some(controller) = active_controller(&mark_manager) {
                    crate::text_highlight::toggle_selection(&controller, color);
                }
            },
        ));
    }
    let clear_marks_manager = ctx.tab_manager.clone();
    let clear_marks_item = append_menu_item_with_icon(
        &editar_box,
        "bigpdfview-copy-x-symbolic",
        &tr("Clear all marks in this document"),
        move || {
            if let Some(controller) = active_controller(&clear_marks_manager) {
                crate::text_highlight::clear_all(&controller);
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
    let copy_image_manager = ctx.tab_manager.clone();
    let copy_image_item = append_menu_item_full(
        &editar_box,
        Some("bigpdfview-copy-symbolic"),
        &tr("Copy page as image"),
        menu_shortcuts.get("copy_page_image").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&copy_image_manager) {
                crate::export_ui::copy_page_image(&controller);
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
    let mut doc_sensitive_items = vec![
        edit_focus_item.clone(),
        jump_page_item.clone(),
        first_page_item,
        last_page_item,
        copy_item,
        print_selection_item,
        speak_item,
        select_all_item,
        ocr_item,
        extract_item,
        image_item,
        copy_image_item,
        clear_marks_item,
    ];
    doc_sensitive_items.extend(mark_items);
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
    Vec<(gtk::Button, f64)>,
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
    let mirror_manager = ctx.tab_manager.clone();
    let mirror_item = append_menu_item_full(
        &exibir_box,
        Some("bigpdfview-flip-horizontal-symbolic"),
        &tr("Mirror page horizontally"),
        menu_shortcuts.get("mirror_page").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&mirror_manager) {
                controller.handle_key_action(crate::keyboard::KeyAction::ToggleMirror);
            }
        },
    );
    doc_sensitive_items.push(mirror_item.clone());
    // Zoom numa linha só de botões pequenos, sem submenu.
    let zoom_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    zoom_row.set_margin_start(10);
    zoom_row.set_margin_end(10);
    zoom_row.set_margin_top(4);
    zoom_row.set_margin_bottom(4);
    let zoom_label = gtk::Label::new(Some(&tr("Zoom")));
    zoom_label.add_css_class("dim-label");
    zoom_row.append(&zoom_label);
    // Botões guardados para marcar o percentual atual a cada
    // abertura do menu (refresh_menu_state), como o ✓ de
    // layout/Largura/Página.
    let mut zoom_preset_items: Vec<(gtk::Button, f64)> = Vec::new();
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
        doc_sensitive_items.push(button.clone());
        zoom_preset_items.push((button, scale));
    }
    exibir_box.append(&zoom_row);
    append_menu_separator(&exibir_box);
    let set_bookmark_manager = ctx.tab_manager.clone();
    let set_bookmark_item = append_menu_item_full(
        &exibir_box,
        Some("bookmark-new-symbolic"),
        &tr("Mark or unmark this page"),
        menu_shortcuts.get("set_bookmark").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&set_bookmark_manager) {
                crate::bookmark::set_bookmark(&controller);
            }
        },
    );
    doc_sensitive_items.push(set_bookmark_item);
    let go_bookmark_manager = ctx.tab_manager.clone();
    let go_bookmark_item = append_menu_item_full(
        &exibir_box,
        Some("bookmark-new-symbolic"),
        &tr("Go to marked page"),
        menu_shortcuts.get("go_to_bookmark").map(String::as_str),
        move || {
            if let Some(controller) = active_controller(&go_bookmark_manager) {
                crate::bookmark::go_to_bookmark(&controller);
            }
        },
    );
    doc_sensitive_items.push(go_bookmark_item);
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
    let view_auxiliary_sidebar_item = append_menu_item_with_icon(
        &exibir_box,
        "bigpdfview-layout-sidebar-right-symbolic",
        &tr("Toggle outline and details"),
        move || {
            // Reabre na largura desejada do painel (padrão
            // estreito ou a arrastada nesta sessão): o layout
            // ancora o divisor, aqui só alterna a visibilidade.
            let visible = !auxiliary_sidebar.is_visible();
            auxiliary_sidebar.set_visible(visible);
        },
    );
    // Propriedades saíram do header (pedido do Elton): ficam
    // aqui no menu, ao lado dos painéis.
    let properties_manager = ctx.tab_manager.clone();
    let properties_item = append_menu_item_with_icon(
        &exibir_box,
        "bigpdfview-file-info-symbolic",
        &tr("Document properties"),
        move || {
            if let Some(controller) = active_controller(&properties_manager) {
                dispatch_ui_command(controller, UiCommand::ShowDocumentProperties);
            }
        },
    );
    doc_sensitive_items.push(properties_item);
    (
        exibir_box,
        layout_items,
        fit_width_item,
        fit_page_item,
        zoom_preset_items,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
        mirror_item,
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
        "bigpdfview-file-x-symbolic",
        &tr("Close document"),
        move || {
            if let Some(controller) = active_controller(&file_close_manager) {
                dispatch_ui_command(controller, UiCommand::CloseActiveDocument);
            }
        },
    );
    doc_sensitive_items.push(file_close_item);
    // Fechar todas: a mesma ação do fim da lista de abas, aqui
    // ao lado do fechar documento para quem procura no menu.
    let close_all_manager = ctx.tab_manager.clone();
    let close_all_window = ctx.window.clone();
    let close_all_item = append_menu_item_with_icon(
        &sair_box,
        "bigpdfview-copy-x-symbolic",
        &tr("Close all tabs"),
        move || {
            crate::tab_list::close_all_tabs(&close_all_manager, &close_all_window);
        },
    );
    doc_sensitive_items.push(close_all_item);
    let shortcuts_window = ctx.window.clone();
    append_menu_item_with_icon(
        &ajuda_box,
        "bigpdfview-keyboard-symbolic",
        &tr("Keyboard shortcuts"),
        move || {
            crate::help::show_shortcuts_dialog(&shortcuts_window);
        },
    );
    let how_to_window = ctx.window.clone();
    append_menu_item_with_icon(
        &ajuda_box,
        "bigpdfview-help-circle-symbolic",
        &tr("How to use"),
        move || {
            crate::help::show_how_to_use_dialog(&how_to_window);
        },
    );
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
