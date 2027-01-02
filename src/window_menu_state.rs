//! Estado/sensibilidade do menu principal e suas duas
//! apresentações (hambúrguer e barra abaixo do título).

use std::cell::{Cell, RefCell};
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
    pub(crate) pagina_box: gtk::Box,
    pub(crate) favoritos_box: gtk::Box,
    pub(crate) exibir_box: gtk::Box,
    pub(crate) ajuda_box: gtk::Box,
    pub(crate) sair_box: gtk::Box,
    pub(crate) refresh_recents: Rc<dyn Fn()>,
    pub(crate) refresh_favorites: Rc<dyn Fn()>,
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
    } = menu;
    let mut shortcut_label_map = HashMap::new();
    for (action, item) in [
        ("open_file", &file_open_item),
        ("open_folder", &file_folder_item),
        ("focus_search", &edit_focus_item),
        ("print", &file_print_item),
        ("fit_width", &fit_width_item),
        ("fit_page", &fit_page_item),
        ("mirror_page", &mirror_item),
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
        file_folder_item,
        view_sidebar_item.clone(),
        view_auxiliary_sidebar_item.clone(),
        settings_item,
        help_about_item,
        quit_item,
    ];
    let doc_sensitive_items = Rc::new(doc_sensitive_items);
    let initially_has_document =
        tab_manager.borrow().document_count() > 0 && !tab_manager.borrow().active_tab_is_empty();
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
        &mirror_item,
        &zoom_preset_items,
        &view_sidebar_item,
        &view_auxiliary_sidebar_item,
        &shortcut_labels,
        menu_popover,
    );
    MenuState {
        arquivo_box,
        editar_box,
        pagina_box,
        favoritos_box,
        exibir_box,
        ajuda_box,
        sair_box,
        refresh_recents,
        refresh_favorites,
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
    // A abertura termina depois da troca de aba. Só a aba ativa pode
    // atualizar a sensibilidade dos controles compartilhados.
    let active_controller_id = Rc::new(std::cell::Cell::new(None));
    tab_manager
        .borrow()
        .subscribe_active_controller(move |controller| {
            active_controller_id.set(Some(controller.runtime.id));
            // Lembrar a última aba: trocar de aba atualiza qual
            // documento reabre na próxima vez.
            if let Some(path) = controller.runtime.state.borrow().path.clone() {
                remember_last_document(&path);
            }
            if let Some(current_toolbar) = active_toolbar_host.first_child() {
                active_toolbar_host.remove(&current_toolbar);
            }
            crate::ui_helpers::apply_pointer_cursors(controller.widgets.toolbar.upcast_ref());
            active_toolbar_host.append(&controller.widgets.toolbar);
            if let Some(current_search_bar) = active_search_host.first_child() {
                active_search_host.remove(&current_search_bar);
            }
            crate::ui_helpers::apply_pointer_cursors(controller.widgets.search_bar.upcast_ref());
            active_search_host.append(&controller.widgets.search_bar);
            let has_document = controller.runtime.state.borrow().path.is_some();
            let active_has_document = has_document || controller.runtime.opening.borrow().is_some();
            controller.sync_print_button();
            active_search_host
                .set_visible(has_document && controller.widgets.search_bar.is_visible());
            // Keep the shared host sensitive so unparenting a tab's
            // toolbar never leaves it stuck with INSENSITIVE in GTK4;
            // only each tab's own toolbar toggles sensitivity.
            active_toolbar_host.set_sensitive(true);
            controller
                .widgets
                .toolbar
                .set_sensitive(active_has_document);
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
                let weak_controller = Rc::downgrade(&controller);
                let active_id = active_controller_id.clone();
                let controller_id = controller.runtime.id;
                let toolbar_host = active_toolbar_host.clone();
                // B42: os itens dependentes de documento atualizam a
                // cada mudança de estado, não só ao trocar de aba —
                // senão ficavam desabilitados após o primeiro abrir.
                let doc_sensitive_items = doc_sensitive_items.clone();
                controller.subscribe_state_changes(move || {
                    if active_id.get() != Some(controller_id) {
                        return;
                    }
                    let Some(controller) = weak_controller.upgrade() else {
                        return;
                    };
                    let has_document = controller.runtime.state.borrow().path.is_some();
                    let active_has_document =
                        has_document || controller.runtime.opening.borrow().is_some();
                    toolbar_host.set_sensitive(true);
                    controller
                        .widgets
                        .toolbar
                        .set_sensitive(active_has_document);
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
    mirror_item: &gtk::Button,
    zoom_preset_items: &[(gtk::Button, f64)],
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
    let mirror_item = mirror_item.clone();
    let zoom_preset_items = zoom_preset_items.to_vec();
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
            for (item, _) in &zoom_preset_items {
                crate::ui_helpers::mark_active_button(item, false);
            }
            return;
        };
        let (layout_mode, zoom_mode, mirrored) = {
            let state = controller.runtime.state.borrow();
            (state.layout_mode, state.zoom_mode, state.mirrored)
        };
        let scale = controller.display_scale();
        // Percentual atual marcado na linha de zoom, com o mesmo
        // destaque de Largura/Página; em modo de ajuste nenhum
        // percentual marca (a escala muda ao redimensionar).
        for (item, preset) in &zoom_preset_items {
            crate::ui_helpers::mark_active_button(
                item,
                crate::viewer_state::zoom_preset_is_active(*preset, scale, zoom_mode),
            );
        }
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
        if let Some(title) = crate::main_menu::menu_title_label(&mirror_item) {
            title.set_text(&if mirrored {
                trf("✓ {label}", &[("label", tr("Mirror page"))])
            } else {
                tr("Mirror page")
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
    pagina_box: &gtk::Box,
    favoritos_box: &gtk::Box,
    exibir_box: &gtk::Box,
    ajuda_box: &gtk::Box,
    sair_box: &gtk::Box,
    refresh_recents: &Rc<dyn Fn()>,
    refresh_favorites: &Rc<dyn Fn()>,
    refresh_menu_state: &Rc<dyn Fn()>,
) {
    // Barra de menu clássica (Arquivo/Seleção/Página/Favoritos/Exibir/Ajuda) e
    // hambúrguer: duas apresentações dos mesmos grupos. A troca é
    // imediata ao salvar as Configurações, sem reiniciar.
    let (arquivo_button, arquivo_pop_box, arquivo_popover) =
        crate::main_menu::create_menu_button(&tr("File"));
    let (editar_button, editar_pop_box, editar_popover) =
        crate::main_menu::create_menu_button(&tr("Selection"));
    let (pagina_button, pagina_pop_box, pagina_popover) =
        crate::main_menu::create_menu_button(&tr("Page"));
    let (favoritos_button, favoritos_pop_box, favoritos_popover) =
        crate::main_menu::create_menu_button(&tr("Favorites"));
    let (exibir_button, exibir_pop_box, exibir_popover) =
        crate::main_menu::create_menu_button(&tr("View"));
    let (ajuda_button, ajuda_pop_box, ajuda_popover) =
        crate::main_menu::create_menu_button(&tr("Help"));
    let menu_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    menu_bar.set_margin_start(6);
    menu_bar.append(&arquivo_button);
    menu_bar.append(&editar_button);
    menu_bar.append(&pagina_button);
    menu_bar.append(&favoritos_button);
    menu_bar.append(&exibir_button);
    menu_bar.append(&ajuda_button);
    // Barra de menu logo abaixo da barra de título (header),
    // no lugar clássico — não acima dela.
    shell.insert_child_after(&menu_bar, Some(header));
    for popover in [
        &arquivo_popover,
        &editar_popover,
        &pagina_popover,
        &favoritos_popover,
        &exibir_popover,
        &ajuda_popover,
    ] {
        let refresh_recents = refresh_recents.clone();
        let refresh_favorites = refresh_favorites.clone();
        let refresh_menu_state = refresh_menu_state.clone();
        popover.connect_show(move |_| {
            refresh_recents();
            refresh_favorites();
            refresh_menu_state();
        });
    }
    let menu_bar_popovers = vec![
        arquivo_popover.clone(),
        editar_popover.clone(),
        pagina_popover.clone(),
        favoritos_popover.clone(),
        exibir_popover.clone(),
        ajuda_popover.clone(),
    ];
    wire_menu_bar_hover(
        shell,
        &menu_bar,
        &[
            arquivo_button.clone(),
            editar_button.clone(),
            pagina_button.clone(),
            favoritos_button.clone(),
            exibir_button.clone(),
            ajuda_button.clone(),
        ],
        &menu_bar_popovers,
    );
    let group_separators: Vec<gtk::Separator> = (0..6)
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
        let pagina_box = pagina_box.clone();
        let favoritos_box = favoritos_box.clone();
        let exibir_box = exibir_box.clone();
        let ajuda_box = ajuda_box.clone();
        let sair_box = sair_box.clone();
        let menu_box = menu_box.clone();
        let hamburger_button = hamburger_button.clone();
        let menu_bar = menu_bar.clone();
        let menu_bar_popovers = menu_bar_popovers.clone();
        move |style: &str| {
            // Trocar de apresentação com menu aberto deixaria o
            // popover órfão sobre os grupos já movidos.
            for popover in &menu_bar_popovers {
                popover.popdown();
            }
            if style == "menubar" {
                crate::main_menu::move_menu_group(&arquivo_box, &arquivo_pop_box);
                crate::main_menu::move_menu_group(&sair_box, &arquivo_pop_box);
                crate::main_menu::move_menu_group(&editar_box, &editar_pop_box);
                crate::main_menu::move_menu_group(&pagina_box, &pagina_pop_box);
                crate::main_menu::move_menu_group(&favoritos_box, &favoritos_pop_box);
                crate::main_menu::move_menu_group(&exibir_box, &exibir_pop_box);
                crate::main_menu::move_menu_group(&ajuda_box, &ajuda_pop_box);
                menu_bar.set_visible(true);
                hamburger_button.set_visible(false);
            } else {
                // Ordem do hambúrguer: Arquivo, Seleção, Página,
                // Favoritos, Exibir, Ajuda e Sair por último,
                // separados.
                let groups = [
                    &arquivo_box,
                    &editar_box,
                    &pagina_box,
                    &favoritos_box,
                    &exibir_box,
                    &ajuda_box,
                ];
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

/// Passar o mouse sobre um título só troca de menu se já houver
/// um aberto (pedido registrado, comportamento clássico de barra
/// de menus): nada aberto, hover não abre nada — só o clique.
fn hover_switch_target(open: Option<usize>, hovered: usize) -> Option<usize> {
    match open {
        Some(current) if current != hovered => Some(hovered),
        _ => None,
    }
}

/// Menu vizinho para as setas ←/→, circulando nas pontas.
fn neighbor_menu(open: usize, count: usize, delta: i32) -> usize {
    debug_assert!(count > 0);
    (open as i32 + delta).rem_euclid(count as i32) as usize
}

/// Primeiro item focável e sensível dentro do popover, para o
/// teclado cair dentro do menu ao trocar com as setas.
fn focus_first_menu_item(popover: &gtk::Popover) {
    fn walk(widget: &gtk::Widget) -> bool {
        if widget.is_focusable() && widget.is_sensitive() && widget.is_visible() {
            return widget.grab_focus();
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if walk(&current) {
                return true;
            }
            child = current.next_sibling();
        }
        false
    }
    if let Some(child) = popover.child() {
        walk(&child);
    }
}

/// Comportamento clássico da barra de menus: clique abre, com um
/// menu aberto o hover sobre outro título troca, clicar no
/// título aberto fecha (toggle do MenuButton), Esc/clique fora
/// fecha e volta ao estado "nada aberto", setas ←/→ trocam com
/// um aberto. Para o hover chegar aos títulos os popovers da
/// barra não têm autohide (sem grab); o fechamento por clique
/// fora, rolagem e janela inativa é manual aqui. O hambúrguer e
/// o submenu de recentes mantêm o autohide deles.
fn wire_menu_bar_hover(
    shell: &gtk::Box,
    menu_bar: &gtk::Box,
    buttons: &[gtk::MenuButton],
    popovers: &[gtk::Popover],
) {
    let open_menu: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    for popover in popovers {
        popover.set_autohide(false);
    }
    // O estado acompanha o popover de verdade (abrir pelo
    // clique, fechar clicando num item, toggle no título...).
    for (index, popover) in popovers.iter().enumerate() {
        let open_on_show = open_menu.clone();
        popover.connect_show(move |_| open_on_show.set(Some(index)));
        let open_on_closed = open_menu.clone();
        popover.connect_closed(move |_| {
            if open_on_closed.get() == Some(index) {
                open_on_closed.set(None);
            }
        });
    }
    let buttons: Rc<Vec<gtk::MenuButton>> = Rc::new(buttons.to_vec());
    let popovers: Rc<Vec<gtk::Popover>> = Rc::new(popovers.to_vec());
    // Geração da troca: abrir o próximo menu espera um idle para
    // a superfície do anterior (e do submenu dele) fechar; se
    // outra troca/fechamento acontecer no meio, o idle desiste.
    let switch_generation = Rc::new(Cell::new(0u64));
    let switch_to: Rc<dyn Fn(usize, bool)> = Rc::new({
        let buttons = buttons.clone();
        let popovers = popovers.clone();
        let open_menu = open_menu.clone();
        let switch_generation = switch_generation.clone();
        move |target: usize, focus_first: bool| {
            let generation = switch_generation.get().wrapping_add(1);
            switch_generation.set(generation);
            if let Some(current) = open_menu.get() {
                if current != target {
                    close_popover(&popovers[current]);
                }
            }
            let buttons = buttons.clone();
            let popovers = popovers.clone();
            let switch_generation = switch_generation.clone();
            gtk::glib::idle_add_local_once(move || {
                if switch_generation.get() != generation {
                    return;
                }
                buttons[target].popup();
                if focus_first {
                    focus_first_menu_item(&popovers[target]);
                } else {
                    buttons[target].grab_focus();
                }
            });
        }
    });
    let close_open: Rc<dyn Fn()> = Rc::new({
        let popovers = popovers.clone();
        let open_menu = open_menu.clone();
        let switch_generation = switch_generation.clone();
        move || {
            switch_generation.set(switch_generation.get().wrapping_add(1));
            if let Some(current) = open_menu.get() {
                close_popover(&popovers[current]);
            }
        }
    });

    for (index, button) in buttons.iter().enumerate() {
        // Hover só troca com um menu já aberto; nada aberto,
        // passar o mouse não abre nada.
        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter({
            let open_menu = open_menu.clone();
            let switch_to = switch_to.clone();
            move |_, _, _| {
                if let Some(target) = hover_switch_target(open_menu.get(), index) {
                    switch_to(target, false);
                }
            }
        });
        button.add_controller(motion);
        // Teclado com o foco no título: Esc fecha o menu dele,
        // ←/→ trocam com um aberto, ↓ entra no menu aberto.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let open_menu = open_menu.clone();
            let switch_to = switch_to.clone();
            let popovers = popovers.clone();
            let buttons = buttons.clone();
            let count = buttons.len();
            move |_, keyval, _, _| {
                let Some(open) = open_menu.get() else {
                    return gtk::glib::Propagation::Proceed;
                };
                match keyval {
                    gtk::gdk::Key::Escape => {
                        escape_menu(&buttons, open);
                        gtk::glib::Propagation::Stop
                    }
                    gtk::gdk::Key::Left => {
                        switch_to(neighbor_menu(open, count, -1), true);
                        gtk::glib::Propagation::Stop
                    }
                    gtk::gdk::Key::Right => {
                        switch_to(neighbor_menu(open, count, 1), true);
                        gtk::glib::Propagation::Stop
                    }
                    gtk::gdk::Key::Down if open == index => {
                        focus_first_menu_item(&popovers[open]);
                        gtk::glib::Propagation::Stop
                    }
                    _ => gtk::glib::Propagation::Proceed,
                }
            }
        });
        button.add_controller(keys);
    }
    for (index, popover) in popovers.iter().enumerate() {
        // Teclado com o foco dentro do menu: Esc fecha e devolve
        // o foco ao título; ←/→ trocam de menu. O submenu de
        // recentes consome →/← dele antes (propagação parada no
        // item), então aqui só chega o que é troca de menu.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let open_menu = open_menu.clone();
            let switch_to = switch_to.clone();
            let buttons = buttons.clone();
            let count = buttons.len();
            move |_, keyval, _, _| {
                if open_menu.get() != Some(index) {
                    return gtk::glib::Propagation::Proceed;
                }
                match keyval {
                    gtk::gdk::Key::Escape => {
                        escape_menu(&buttons, index);
                        gtk::glib::Propagation::Stop
                    }
                    gtk::gdk::Key::Left => {
                        switch_to(neighbor_menu(index, count, -1), true);
                        gtk::glib::Propagation::Stop
                    }
                    gtk::gdk::Key::Right => {
                        switch_to(neighbor_menu(index, count, 1), true);
                        gtk::glib::Propagation::Stop
                    }
                    _ => gtk::glib::Propagation::Proceed,
                }
            }
        });
        popover.add_controller(keys);
    }

    // Clique fora fecha (e é consumido, como no grab do
    // autohide: o primeiro clique só dispensa o menu). Clique
    // nos títulos fica com o toggle do MenuButton; clique
    // dentro do popover/submenu vem de outra superfície e nem
    // entra aqui.
    let dismiss_click = gtk::GestureClick::new();
    dismiss_click.set_button(0);
    dismiss_click.set_propagation_phase(gtk::PropagationPhase::Capture);
    dismiss_click.connect_pressed({
        let open_menu = open_menu.clone();
        let close_open = close_open.clone();
        let menu_bar = menu_bar.clone();
        let shell = shell.clone();
        move |gesture, _, x, y| {
            if open_menu.get().is_none() {
                return;
            }
            let event_surface = gesture.current_event().and_then(|event| event.surface());
            let shell_surface = shell.native().and_then(|native| native.surface());
            if event_surface.is_some() && event_surface != shell_surface {
                return;
            }
            if let Some(origin) =
                menu_bar.compute_point(&shell, &gtk::graphene::Point::new(0.0, 0.0))
            {
                let (bar_x, bar_y) = (f64::from(origin.x()), f64::from(origin.y()));
                let inside_bar = x >= bar_x
                    && x < bar_x + f64::from(menu_bar.width())
                    && y >= bar_y
                    && y < bar_y + f64::from(menu_bar.height());
                if inside_bar {
                    return;
                }
            }
            close_open();
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    });
    shell.add_controller(dismiss_click);
    // Rolar fora do menu também dispensa, sem rolar o documento
    // por baixo no mesmo gesto.
    let dismiss_scroll = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::HORIZONTAL,
    );
    dismiss_scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
    dismiss_scroll.connect_scroll({
        let open_menu = open_menu.clone();
        let close_open = close_open.clone();
        let shell = shell.clone();
        move |controller, _, _| {
            if open_menu.get().is_none() {
                return gtk::glib::Propagation::Proceed;
            }
            let event_surface = controller.current_event().and_then(|event| event.surface());
            let shell_surface = shell.native().and_then(|native| native.surface());
            if event_surface.is_some() && event_surface != shell_surface {
                return gtk::glib::Propagation::Proceed;
            }
            close_open();
            gtk::glib::Propagation::Stop
        }
    });
    shell.add_controller(dismiss_scroll);
    // Janela perde o foco (alt-tab, outro programa): menu não
    // fica aberto esperando a volta.
    let attached = Rc::new(Cell::new(false));
    let attach_window_watch: Rc<dyn Fn(&gtk::Box)> = Rc::new({
        let attached = attached.clone();
        let close_open = close_open.clone();
        move |shell: &gtk::Box| {
            if attached.get() {
                return;
            }
            let Some(window) = shell
                .root()
                .and_then(|root| root.downcast::<gtk::Window>().ok())
            else {
                return;
            };
            attached.set(true);
            let close_open = close_open.clone();
            window.connect_is_active_notify(move |window| {
                if !window.is_active() {
                    close_open();
                }
            });
        }
    });
    attach_window_watch(shell);
    shell.connect_notify_local(Some("root"), move |shell, _| {
        attach_window_watch(shell);
    });
}

/// Submenu aberto dentro do menu (Recentes), se houver.
fn open_submenu(popover: &gtk::Popover) -> Option<gtk::Popover> {
    fn walk(widget: &gtk::Widget) -> Option<gtk::Popover> {
        if let Some(child_popover) = widget.downcast_ref::<gtk::Popover>() {
            if child_popover.is_visible() {
                return Some(child_popover.clone());
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = walk(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    popover.child().and_then(|child| walk(&child))
}

/// Fecha o menu e o submenu dele, nessa ordem: deixar o
/// submenu aberto atrapalha abrir o próximo menu.
fn close_popover(popover: &gtk::Popover) {
    if let Some(submenu) = open_submenu(popover) {
        submenu.popdown();
    }
    popover.popdown();
}

/// Esc dentro do menu: com submenu aberto fecha só ele (foco
/// volta ao item dele); senão fecha o menu e o foco volta ao
/// título, para o hover não reabrir e o teclado seguir na barra.
fn escape_menu(buttons: &[gtk::MenuButton], index: usize) {
    if let Some(popover) = buttons[index].popover() {
        if let Some(submenu) = open_submenu(&popover) {
            submenu.popdown();
            if let Some(parent) = submenu.parent() {
                parent.grab_focus();
            }
            return;
        }
        popover.popdown();
    }
    buttons[index].grab_focus();
}

#[cfg(test)]
mod tests {
    use super::{hover_switch_target, neighbor_menu};

    #[test]
    fn hover_only_switches_when_a_menu_is_open() {
        // Nada aberto: passar o mouse não abre nada.
        assert_eq!(hover_switch_target(None, 0), None);
        assert_eq!(hover_switch_target(None, 2), None);
        // Um aberto: hover em outro título troca para ele.
        assert_eq!(hover_switch_target(Some(0), 1), Some(1));
        assert_eq!(hover_switch_target(Some(3), 0), Some(0));
        // Hover no próprio título aberto não faz nada.
        assert_eq!(hover_switch_target(Some(1), 1), None);
    }

    #[test]
    fn arrow_keys_wrap_between_menus() {
        assert_eq!(neighbor_menu(0, 4, 1), 1);
        assert_eq!(neighbor_menu(3, 4, 1), 0);
        assert_eq!(neighbor_menu(0, 4, -1), 3);
        assert_eq!(neighbor_menu(2, 4, -1), 1);
    }
}
