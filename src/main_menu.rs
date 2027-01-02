//! Menu principal enxuto: só o essencial do objetivo (abrir e
//! imprimir rápido), com os recentes num submenu do grupo
//! Arquivo. Os itens vivem em grupos
//! únicos (Arquivo/Seleção/Página/Favoritos/Exibir/Ajuda/Sair) que mudam de lugar
//! entre o hambúrguer e a barra de menu clássica — mesmas ações,
//! mesmos atalhos, nenhum item duplicado ou morto.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::document_actions::OpenDocumentContext;
use crate::document_tabs::DocumentTabManager;
use crate::i18n::tr;
use crate::main_menu_groups::{
    build_ajuda_sair_groups, build_arquivo_group, build_editar_group, build_exibir_group,
    build_pagina_group,
};

/// O que os grupos do menu precisam da janela.
pub(crate) struct MenuContext {
    pub(crate) tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub(crate) base_open_context: OpenDocumentContext,
    pub(crate) last_directory: Option<PathBuf>,
    pub(crate) sidebar: gtk::Box,
    pub(crate) auxiliary_sidebar: gtk::Box,
    pub(crate) window: adw::ApplicationWindow,
    pub(crate) update_empty_state: Rc<dyn Fn()>,
    pub(crate) menu_popover: gtk::Popover,
}

/// Grupos e itens do menu que a janela ainda precisa depois de
/// montar (estado, atalhos, sensibilidade, troca de apresentação).
pub(crate) struct MainMenu {
    pub(crate) arquivo_box: gtk::Box,
    pub(crate) editar_box: gtk::Box,
    pub(crate) pagina_box: gtk::Box,
    pub(crate) favoritos_box: gtk::Box,
    pub(crate) exibir_box: gtk::Box,
    pub(crate) ajuda_box: gtk::Box,
    pub(crate) sair_box: gtk::Box,
    pub(crate) file_open_item: gtk::Button,
    pub(crate) file_folder_item: gtk::Button,
    pub(crate) edit_focus_item: gtk::Button,
    pub(crate) file_print_item: gtk::Button,
    pub(crate) fit_width_item: gtk::Button,
    pub(crate) fit_page_item: gtk::Button,
    pub(crate) mirror_item: gtk::Button,
    pub(crate) zoom_preset_items: Vec<(gtk::Button, f64)>,
    pub(crate) layout_items: Vec<(gtk::Button, String, crate::viewer_state::LayoutMode)>,
    pub(crate) view_sidebar_item: gtk::Button,
    pub(crate) view_auxiliary_sidebar_item: gtk::Button,
    pub(crate) settings_item: gtk::Button,
    pub(crate) help_about_item: gtk::Button,
    pub(crate) quit_item: gtk::Button,
    pub(crate) doc_sensitive_items: Vec<gtk::Button>,
    pub(crate) refresh_recents: Rc<dyn Fn()>,
    pub(crate) refresh_favorites: Rc<dyn Fn()>,
}

pub(crate) fn menu_popover(menu_box: &gtk::Box) -> gtk::Popover {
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

pub(crate) fn create_menu_button(label: &str) -> (gtk::MenuButton, gtk::Box, gtk::Popover) {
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
pub(crate) fn move_menu_group(group: &gtk::Box, target: &gtk::Box) {
    if let Some(parent) = group.parent() {
        if let Ok(parent_box) = parent.downcast::<gtk::Box>() {
            parent_box.remove(group);
        }
    }
    target.append(group);
}

pub(crate) fn append_menu_item_with_icon<F>(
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

/// Item de submenu (ícone + rótulo + chevron) abrindo um popover
/// aninhado para o lado, como o de recentes: hover com pausa
/// curta abre, clique/Enter/→ abrem, Esc/← fecham só o submenu
/// e devolvem o foco ao item. Sem autohide, pelo mesmo motivo
/// dos recentes (barra clássica sem grab no pai). Devolve a
/// caixa do submenu para preencher com itens normais — clicar
/// num deles fecha todos os popovers ancestrais.
pub(crate) fn append_submenu_item(
    menu_box: &gtk::Box,
    icon_name: &str,
    label: &str,
) -> (gtk::MenuButton, gtk::Box) {
    let button = gtk::MenuButton::new();
    button.set_halign(gtk::Align::Fill);
    button.set_hexpand(true);
    button.set_has_frame(false);
    button.add_css_class("flat");
    button.set_always_show_arrow(false);
    button.set_direction(gtk::ArrowType::Right);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.set_halign(gtk::Align::Fill);
    content.set_hexpand(true);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
    content.append(&icon);
    let title = gtk::Label::new(Some(label));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    content.append(&title);
    let chevron = gtk::Image::from_icon_name("bigpdfview-chevron-right-symbolic");
    chevron.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
    chevron.add_css_class("dim-label");
    content.append(&chevron);
    button.set_child(Some(&content));

    let submenu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    submenu_box.set_margin_start(6);
    submenu_box.set_margin_end(6);
    submenu_box.set_margin_top(6);
    submenu_box.set_margin_bottom(6);
    submenu_box.set_size_request(280, -1);
    let popover = menu_popover(&submenu_box);
    popover.set_autohide(false);
    button.set_popover(Some(&popover));
    menu_box.append(&button);

    let hover_generation = Rc::new(Cell::new(0u64));
    let motion = gtk::EventControllerMotion::new();
    motion.connect_enter({
        let hover_generation = hover_generation.clone();
        let button = button.clone();
        move |_, _, _| {
            if !button.is_sensitive() {
                return;
            }
            let generation = hover_generation.get().wrapping_add(1);
            hover_generation.set(generation);
            let hover_generation = hover_generation.clone();
            let button = button.clone();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                if hover_generation.get() == generation && button.is_sensitive() {
                    button.popup();
                }
            });
        }
    });
    motion.connect_leave({
        let hover_generation = hover_generation.clone();
        move |_| {
            hover_generation.set(hover_generation.get().wrapping_add(1));
        }
    });
    button.add_controller(motion);
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let button = button.clone();
        move |_, keyval, _, _| {
            if keyval == gtk::gdk::Key::Right && button.is_sensitive() {
                button.popup();
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        }
    });
    button.add_controller(keys);
    let submenu_keys = gtk::EventControllerKey::new();
    submenu_keys.connect_key_pressed({
        let popover = popover.clone();
        let button = button.clone();
        move |_, keyval, _, _| {
            if keyval == gtk::gdk::Key::Left || keyval == gtk::gdk::Key::Escape {
                popover.popdown();
                button.grab_focus();
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        }
    });
    submenu_box.add_controller(submenu_keys);
    (button, submenu_box)
}

pub(crate) fn append_menu_separator(menu_box: &gtk::Box) {
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.set_margin_start(6);
    sep.set_margin_end(6);
    sep.set_margin_top(4);
    sep.set_margin_bottom(4);
    menu_box.append(&sep);
}

/// Botão hambúrguer do menu principal: menu oculto atrás dele;
/// o único submenu é o de recentes, no grupo Arquivo.
pub(crate) fn create_hamburger_button() -> (gtk::MenuButton, gtk::Box, gtk::Popover) {
    let button = gtk::MenuButton::new();
    button.set_icon_name("bigpdfview-menu-2-symbolic");
    if let Some(image) = button.child().and_then(|c| c.downcast::<gtk::Image>().ok()) {
        image.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
    }
    button.set_has_frame(false);
    button.set_always_show_arrow(false);
    button.set_tooltip_text(Some(&tr("Menu")));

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

pub(crate) fn append_menu_item<F>(menu_box: &gtk::Box, label: &str, on_click: F) -> gtk::Button
where
    F: Fn() + 'static,
{
    append_menu_item_with_shortcut(menu_box, label, None, on_click)
}

pub(crate) fn append_menu_item_with_shortcut<F>(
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

pub(crate) fn append_menu_item_full<F>(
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
    item.set_cursor_from_name(Some("pointer"));
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.set_halign(gtk::Align::Fill);
    content.set_hexpand(true);
    if let Some(icon_name) = icon_name {
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(crate::ui_helpers::ICON_PIXEL_SIZE);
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
    // Item de menu fecha o menu ANTES da ação: abrir outro
    // popover (editor de anotação) ou diálogo com o menu ainda
    // segurando o foco deixava dois popovers disputando a
    // entrada e o programa parecia travado. Fecha todos os
    // popovers ancestrais — item do submenu de recentes fecha o
    // submenu e o menu principal juntos.
    item.connect_clicked(move |button| {
        let mut ancestor = button.clone().upcast::<gtk::Widget>();
        while let Some(parent) = ancestor.parent() {
            if let Ok(popover) = parent.clone().downcast::<gtk::Popover>() {
                popover.popdown();
            }
            ancestor = parent;
        }
        on_click();
    });
    menu_box.append(&item);
    item
}

/// Rótulo principal de um item do menu (para ✓ de estado e
/// Mostrar/Ocultar, atualizados a cada abertura do menu).
pub(crate) fn menu_title_label(item: &gtk::Button) -> Option<gtk::Label> {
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

pub(crate) fn menu_shortcut_label(item: &gtk::Button) -> Option<gtk::Label> {
    item.child()?
        .downcast::<gtk::Box>()
        .ok()?
        .last_child()?
        .downcast::<gtk::Label>()
        .ok()
}

/// Toggles the thumbnail sidebar. Window-level: it needs no document,
/// so it bypasses `dispatch_ui_command` (B4).
/// Monta os seis grupos do menu.
pub(crate) fn build_main_menu(ctx: &MenuContext) -> MainMenu {
    let menu_shortcuts = crate::session::current_app_settings().shortcuts;
    let (arquivo_box, file_open_item, file_folder_item, file_print_item, refresh_recents) =
        build_arquivo_group(ctx, &menu_shortcuts);
    let (editar_box, edit_focus_item, settings_item, mut doc_sensitive_items) =
        build_editar_group(ctx, &menu_shortcuts);
    doc_sensitive_items.insert(0, file_print_item.clone());
    let (pagina_box, mirror_item, layout_items) =
        build_pagina_group(ctx, &menu_shortcuts, &mut doc_sensitive_items);
    let (favoritos_box, refresh_favorites) =
        crate::bookmark::build_favoritos_group(ctx, &menu_shortcuts);
    let (
        exibir_box,
        fit_width_item,
        fit_page_item,
        zoom_preset_items,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
    ) = build_exibir_group(ctx, &menu_shortcuts, &mut doc_sensitive_items);
    let (ajuda_box, sair_box, help_about_item, quit_item) =
        build_ajuda_sair_groups(ctx, &mut doc_sensitive_items);
    MainMenu {
        arquivo_box,
        editar_box,
        pagina_box,
        favoritos_box,
        exibir_box,
        ajuda_box,
        sair_box,
        file_open_item,
        file_folder_item,
        edit_focus_item,
        file_print_item,
        fit_width_item,
        fit_page_item,
        mirror_item,
        zoom_preset_items,
        layout_items,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
        settings_item,
        help_about_item,
        quit_item,
        doc_sensitive_items,
        refresh_recents,
        refresh_favorites,
    }
}

/// Alterna o painel de miniaturas (nível da janela, sem documento).
pub(crate) fn toggle_sidebar_visibility(sidebar: &gtk::Box) {
    sidebar.set_visible(!sidebar.is_visible());
}
