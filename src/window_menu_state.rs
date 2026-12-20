//! Estado/sensibilidade do menu principal e suas duas
//! apresentações (hambúrguer e barra abaixo do título).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::document_tabs::DocumentTabManager;
use crate::i18n::{tr, trf};
use crate::session::remember_last_document;
use crate::window::active_controller;

/// Grupos do menu depois de ligar estado/sensibilidade, com as
/// funções de atualizar recentes e estado a cada abertura.
pub(crate) struct MenuState {
    pub(crate) arquivo_box: gtk::Box,
    pub(crate) editar_box: gtk::Box,
    pub(crate) exibir_box: gtk::Box,
    pub(crate) ajuda_box: gtk::Box,
    pub(crate) sair_box: gtk::Box,
    pub(crate) refresh_recents: Rc<dyn Fn()>,
    pub(crate) refresh_menu_state: Rc<dyn Fn()>,
}

/// Liga sensibilidade/estado do menu: itens que só fazem sentido
/// com documento, rótulos de atalho e ✓ de layout/fit a cada
/// abertura, troca de aba lembrando o último documento.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_menu_state(
    menu: crate::main_menu::MainMenu,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    toolbar_host: &gtk::Box,
    search_host: &gtk::Box,
    sidebar: &gtk::Box,
    document_paned: &gtk::Paned,
    menu_popover: &gtk::Popover,
) -> MenuState {
    let crate::main_menu::MainMenu {
        arquivo_box,
        editar_box,
        exibir_box,
        ajuda_box,
        sair_box,
        file_open_item,
        edit_focus_item,
        file_print_item,
        fit_width_item,
        fit_page_item,
        layout_items,
        view_sidebar_item,
        view_auxiliary_sidebar_item,
        settings_item,
        help_about_item,
        quit_item,
        doc_sensitive_items,
        refresh_recents,
    } = menu;
    let mut shortcut_label_map = HashMap::new();
    for (action, item) in [
        ("open_file", &file_open_item),
        ("focus_search", &edit_focus_item),
        ("print", &file_print_item),
        ("fit_width", &fit_width_item),
        ("fit_page", &fit_page_item),
    ] {
        if let Some(label) = crate::main_menu::menu_shortcut_label(item) {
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
        settings_item,
        help_about_item,
        quit_item,
    ];
    let doc_sensitive_items = Rc::new(doc_sensitive_items);
    let initially_has_document = tab_manager.borrow().tab_count() > 0;
    for item in doc_sensitive_items.iter() {
        item.set_sensitive(initially_has_document);
    }
    subscribe_active_tab(
        tab_manager,
        toolbar_host,
        search_host,
        &shortcut_labels,
        &doc_sensitive_items,
        &observed_shortcut_controllers,
    );

    let refresh_menu_state = make_refresh_menu_state(
        tab_manager,
        sidebar,
        document_paned,
        &layout_items,
        &fit_width_item,
        &fit_page_item,
        &view_sidebar_item,
        &view_auxiliary_sidebar_item,
        &shortcut_labels,
        menu_popover,
    );
    MenuState {
        arquivo_box,
        editar_box,
        exibir_box,
        ajuda_box,
        sair_box,
        refresh_recents,
        refresh_menu_state,
    }
}

/// Troca de aba ativa: barra/busca da aba, última aba lembrada,
/// sensibilidade dos itens e atalhos observados uma vez por aba.
fn subscribe_active_tab(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    toolbar_host: &gtk::Box,
    search_host: &gtk::Box,
    shortcut_labels: &Rc<RefCell<HashMap<String, gtk::Label>>>,
    doc_sensitive_items: &Rc<Vec<gtk::Button>>,
    observed_shortcut_controllers: &Rc<RefCell<std::collections::HashSet<u64>>>,
) {
    let shortcut_labels = shortcut_labels.clone();
    let doc_sensitive_items = doc_sensitive_items.clone();
    let observed_shortcut_controllers = observed_shortcut_controllers.clone();
    let active_toolbar_host = toolbar_host.clone();
    let active_search_host = search_host.clone();
    let menu_shortcut_labels = shortcut_labels.clone();
    let observed_doc_controllers = Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));
    tab_manager
        .borrow()
        .subscribe_active_controller(move |controller| {
            // Lembrar a última aba: trocar de aba atualiza qual
            // documento reabre na próxima vez.
            if let Some(path) = controller.runtime.state.borrow().path.clone() {
                remember_last_document(&path);
            }
            if let Some(current_toolbar) = active_toolbar_host.first_child() {
                active_toolbar_host.remove(&current_toolbar);
            }
            active_toolbar_host.append(&controller.widgets.toolbar);
            if let Some(current_search_bar) = active_search_host.first_child() {
                active_search_host.remove(&current_search_bar);
            }
            active_search_host.append(&controller.widgets.search_bar);
            let has_document = controller.runtime.state.borrow().path.is_some();
            controller.sync_print_button();
            active_search_host
                .set_visible(has_document && controller.widgets.search_bar.is_visible());
            active_toolbar_host.set_sensitive(has_document);
            for item in doc_sensitive_items.iter() {
                item.set_sensitive(has_document);
            }
            // Trocar de aba em modo fit: a área visível pode ter
            // mudado de tamanho enquanto a aba estava escondida.
            if has_document {
                crate::navigation::refit_if_needed(
                    &controller,
                    crate::navigation::RefitAnchor::PreservePoint,
                );
            }
            // B30: stable controller id — the old code keyed the
            // "observed" sets by the address of `controller.runtime.state`,
            // which a reused allocation could collide with.
            let controller_id = controller.runtime.id;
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
                let state = Rc::downgrade(&controller.runtime.state);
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
}

/// Estado do menu a cada abertura: ✓ no layout/fit atuais,
/// Mostrar/Ocultar nos painéis e rótulos de atalho relidos das
/// configurações (salvar sem documento também atualiza).
#[allow(clippy::too_many_arguments)]
fn make_refresh_menu_state(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    sidebar: &gtk::Box,
    document_paned: &gtk::Paned,
    layout_items: &[(gtk::Button, String, crate::viewer_state::LayoutMode)],
    fit_width_item: &gtk::Button,
    fit_page_item: &gtk::Button,
    view_sidebar_item: &gtk::Button,
    view_auxiliary_sidebar_item: &gtk::Button,
    shortcut_labels: &Rc<RefCell<HashMap<String, gtk::Label>>>,
    menu_popover: &gtk::Popover,
) -> Rc<dyn Fn()> {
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
    let layout_items = layout_items.to_vec();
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
        if let Some(label) = crate::main_menu::menu_title_label(&view_sidebar_item) {
            label.set_text(&if state_sidebar.is_visible() {
                tr("Hide thumbnails")
            } else {
                tr("Show thumbnails")
            });
        }
        if let Some(label) = crate::main_menu::menu_title_label(&view_auxiliary_sidebar_item) {
            let visible = state_auxiliary
                .end_child()
                .is_some_and(|child| child.is_visible());
            label.set_text(&if visible {
                tr("Hide outline and details")
            } else {
                tr("Show outline and details")
            });
        }
        let Some(controller) = active_controller(&state_manager) else {
            return;
        };
        let (layout_mode, zoom_mode) = {
            let state = controller.runtime.state.borrow();
            (state.layout_mode, state.zoom_mode)
        };
        for (item, label, mode) in &layout_items {
            if let Some(title) = crate::main_menu::menu_title_label(item) {
                title.set_text(&if *mode == layout_mode {
                    trf("✓ {label}", &[("label", label.clone())])
                } else {
                    label.clone()
                });
            }
        }
        if let Some(title) = crate::main_menu::menu_title_label(&fit_width_item) {
            title.set_text(&if zoom_mode == crate::viewer_state::ZoomMode::FitWidth {
                trf("✓ {label}", &[("label", tr("Fit to width"))])
            } else {
                tr("Fit to width")
            });
        }
        if let Some(title) = crate::main_menu::menu_title_label(&fit_page_item) {
            title.set_text(&if zoom_mode == crate::viewer_state::ZoomMode::FitPage {
                trf("✓ {label}", &[("label", tr("Fit to page"))])
            } else {
                tr("Fit to page")
            });
        }
    });
    menu_popover.connect_show({
        let refresh_menu_state = refresh_menu_state.clone();
        move |_| refresh_menu_state()
    });
    refresh_menu_state
}
/// Barra de menu clássica e hambúrguer: duas apresentações dos
/// mesmos grupos, troca imediata ao salvar as Configurações.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_menu_presentation(
    shell: &gtk::Box,
    header: &gtk::HeaderBar,
    hamburger_button: &gtk::MenuButton,
    menu_box: &gtk::Box,
    arquivo_box: &gtk::Box,
    editar_box: &gtk::Box,
    exibir_box: &gtk::Box,
    ajuda_box: &gtk::Box,
    sair_box: &gtk::Box,
    refresh_recents: &Rc<dyn Fn()>,
    refresh_menu_state: &Rc<dyn Fn()>,
) {
    // Barra de menu clássica (Arquivo/Editar/Exibir/Ajuda) e
    // hambúrguer: duas apresentações dos mesmos grupos. A troca é
    // imediata ao salvar as Configurações, sem reiniciar.
    let (arquivo_button, arquivo_pop_box, arquivo_popover) =
        crate::main_menu::create_menu_button(&tr("File"));
    let (editar_button, editar_pop_box, editar_popover) =
        crate::main_menu::create_menu_button(&tr("Edit"));
    let (exibir_button, exibir_pop_box, exibir_popover) =
        crate::main_menu::create_menu_button(&tr("View"));
    let (ajuda_button, ajuda_pop_box, ajuda_popover) =
        crate::main_menu::create_menu_button(&tr("Help"));
    let menu_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    menu_bar.set_margin_start(6);
    menu_bar.append(&arquivo_button);
    menu_bar.append(&editar_button);
    menu_bar.append(&exibir_button);
    menu_bar.append(&ajuda_button);
    // Barra de menu logo abaixo da barra de título (header),
    // no lugar clássico — não acima dela.
    shell.insert_child_after(&menu_bar, Some(header));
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
        let arquivo_box = arquivo_box.clone();
        let editar_box = editar_box.clone();
        let exibir_box = exibir_box.clone();
        let ajuda_box = ajuda_box.clone();
        let sair_box = sair_box.clone();
        let menu_box = menu_box.clone();
        let hamburger_button = hamburger_button.clone();
        let menu_bar = menu_bar.clone();
        move |style: &str| {
            if style == "menubar" {
                crate::main_menu::move_menu_group(&arquivo_box, &arquivo_pop_box);
                crate::main_menu::move_menu_group(&sair_box, &arquivo_pop_box);
                crate::main_menu::move_menu_group(&editar_box, &editar_pop_box);
                crate::main_menu::move_menu_group(&exibir_box, &exibir_pop_box);
                crate::main_menu::move_menu_group(&ajuda_box, &ajuda_pop_box);
                menu_bar.set_visible(true);
                hamburger_button.set_visible(false);
            } else {
                // Ordem do hambúrguer: Arquivo, Editar, Exibir,
                // Ajuda e Sair por último, separados por linhas.
                let groups = [&arquivo_box, &editar_box, &exibir_box, &ajuda_box];
                for (index, group) in groups.iter().enumerate() {
                    crate::main_menu::move_menu_group(group, &menu_box);
                    let sep = &group_separators[index];
                    if let Some(parent) = sep.parent() {
                        if let Ok(parent_box) = parent.downcast::<gtk::Box>() {
                            parent_box.remove(sep);
                        }
                    }
                    menu_box.append(sep);
                }
                crate::main_menu::move_menu_group(&sair_box, &menu_box);
                menu_bar.set_visible(false);
                hamburger_button.set_visible(true);
            }
        }
    });
    apply_menu_style(&crate::session::current_app_settings().menu_style);
    crate::dialogs::register_menu_style_applier(apply_menu_style);
}
