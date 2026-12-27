use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::rc::Weak;

use crate::app::ViewerController;
use crate::i18n::tr;

type ActiveControllerHook = Rc<dyn Fn(Rc<ViewerController>)>;
type ActiveControllerHooks = Rc<RefCell<Vec<ActiveControllerHook>>>;

// Fired whenever the number of tabs changes (open or close), so the
// window can swap the empty state for the notebook and back.
type TabsChangedHook = Rc<dyn Fn()>;
type TabsChangedHooks = Rc<RefCell<Vec<TabsChangedHook>>>;

fn fire_tabs_changed(hooks: &TabsChangedHooks) {
    let hooks: Vec<TabsChangedHook> = hooks.borrow().clone();
    for hook in &hooks {
        hook();
    }
}

/// Os conjuntos de hooks das abas, num pacote só: quem fecha uma
/// aba precisa dos dois, e passá-los soltos estourava a lista de
/// argumentos.
#[derive(Clone, Default)]
struct TabHooks {
    active_controller: ActiveControllerHooks,
    tabs_changed: TabsChangedHooks,
}

type Controllers = Rc<RefCell<HashMap<usize, Rc<ViewerController>>>>;
type NewTabAction = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TabMetadata {
    title: String,
    path: Option<PathBuf>,
}

/// Uma linha da lista de abas: o que a pessoa vê (nome, caminho
/// no tooltip, marca na ativa) e para onde o clique leva.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabListEntry {
    pub index: u32,
    pub title: String,
    pub path: Option<PathBuf>,
    pub active: bool,
}

#[derive(Clone)]
pub struct DocumentTabManager {
    notebook: Option<gtk4::Notebook>,
    // Metadata is keyed by the stable GTK page identity, not by notebook index.
    // Notebook pages can be reordered without changing the identity of the page.
    tabs: Rc<RefCell<HashMap<usize, TabMetadata>>>,
    controllers: Controllers,
    hooks: TabHooks,
    /// Durante a restauração da sessão, abrir aba a aba não pode
    /// gravar sessões parciais por cima da salva (um fechamento
    /// no meio perderia as abas que ainda não voltaram). Quem
    /// restaura desliga no fim e grava uma vez só.
    session_save_suppressed: Rc<Cell<bool>>,
    /// Botão da lista de abas no fim da faixa (fraco: quem é dono
    /// é o Notebook, como widget de ação). O atalho de teclado
    /// abre a lista por aqui, sem a janela precisar conhecer o
    /// botão.
    tab_list_button: Rc<RefCell<Option<gtk4::glib::WeakRef<gtk4::MenuButton>>>>,
    /// Página de ação do botão + no fim da faixa: acompanha as
    /// abas (inclusive rolando com elas), mas não é documento —
    /// sem metadado, fora de contagem, sessão, lista e troca.
    new_tab_page: Rc<RefCell<Option<gtk4::glib::WeakRef<gtk4::Box>>>>,
    new_tab_action: NewTabAction,
    /// Última aba de documento ativa: selecionar a página do +
    /// pela faixa volta para ela e abre o seletor. O campo só
    /// mantém a célula viva para o sinal de troca de aba.
    #[allow(dead_code)]
    last_document_page: Rc<RefCell<Option<gtk4::glib::WeakRef<gtk4::Widget>>>>,
}

/// Foto da sessão a partir do notebook: caminhos na ordem das
/// abas e o índice da ativa entre eles. Aba sem caminho (não
/// acontece no uso normal) fica fora sem deslocar a ativa.
fn session_snapshot(
    notebook: &gtk4::Notebook,
    tabs: &Rc<RefCell<HashMap<usize, TabMetadata>>>,
) -> (Vec<PathBuf>, Option<usize>) {
    session_snapshot_with_current(notebook, tabs, notebook.current_page())
}

/// Como `session_snapshot`, com a página ativa informada: no
/// sinal de troca de aba o `current_page` ainda é o anterior, e
/// quem sabe a nova é o próprio sinal.
fn session_snapshot_with_current(
    notebook: &gtk4::Notebook,
    tabs: &Rc<RefCell<HashMap<usize, TabMetadata>>>,
    current: Option<u32>,
) -> (Vec<PathBuf>, Option<usize>) {
    let tabs = tabs.borrow();
    let mut paths = Vec::new();
    let mut active = None;
    // Guia vazia ativa não entra na sessão: a ativa salva cai no
    // documento anterior a ela (senão o próximo), para reabrir
    // num documento em vez de ressuscitar a guia vazia.
    let mut before_current = None;
    let mut after_current = None;
    for index in 0..notebook.n_pages() {
        let Some(page) = notebook.nth_page(Some(index)) else {
            continue;
        };
        let Some(path) = tabs
            .get(&(page.as_ptr() as usize))
            .and_then(|metadata| metadata.path.clone())
        else {
            continue;
        };
        if current == Some(index) {
            active = Some(paths.len());
        } else if current.is_some_and(|current| index < current) {
            before_current = Some(paths.len());
        } else if after_current.is_none() {
            after_current = Some(paths.len());
        }
        paths.push(path);
    }
    (paths, active.or(before_current).or(after_current))
}

/// Grava a sessão das abas como estão agora (se a retomada
/// estiver ligada e ninguém estiver restaurando).
fn save_tab_session(
    notebook: &gtk4::Notebook,
    tabs: &Rc<RefCell<HashMap<usize, TabMetadata>>>,
    suppressed: &Rc<Cell<bool>>,
) {
    save_tab_session_with_current(notebook, tabs, suppressed, notebook.current_page());
}

fn save_tab_session_with_current(
    notebook: &gtk4::Notebook,
    tabs: &Rc<RefCell<HashMap<usize, TabMetadata>>>,
    suppressed: &Rc<Cell<bool>>,
    current: Option<u32>,
) {
    if suppressed.get() {
        return;
    }
    let (paths, active) = session_snapshot_with_current(notebook, tabs, current);
    crate::tab_session::remember_open_tabs(paths, active);
}

pub fn should_show_tabs(page_count: u32) -> bool {
    page_count > 0
}

fn update_active_header(controller: &ViewerController) {
    let path = controller.runtime.state.borrow().path.clone();
    controller.chrome.print_button.set_sensitive(path.is_some());
    // Aba ainda abrindo (validação assíncrona): o título é o nome
    // do documento que está abrindo, não "BigPDFView".
    let opening_path = controller
        .runtime
        .opening
        .borrow()
        .as_ref()
        .map(|opening| opening.path.clone());
    if let Some(path) = path.or(opening_path) {
        // B44: a non-UTF-8 file name used to show the fallback text.
        let title = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| tr("PDF document"));
        controller.chrome.title.set_text(&title);
    } else {
        controller.chrome.title.set_text("BigPDFView");
    }
}

fn page_key(page: &gtk4::Box) -> usize {
    page.as_ptr() as usize
}

fn remove_page(
    notebook: &gtk4::Notebook,
    page: &gtk4::Widget,
    tabs: &Rc<RefCell<HashMap<usize, TabMetadata>>>,
    controllers: &Controllers,
    hooks: &TabHooks,
    session_save_suppressed: &Rc<Cell<bool>>,
) -> bool {
    let Some(page_index) = notebook.page_num(page) else {
        return false;
    };
    let was_active = notebook
        .current_page()
        .and_then(|index| notebook.nth_page(Some(index)))
        .is_some_and(|current| std::ptr::eq(current.as_ptr(), page.as_ptr()));

    let key = page.as_ptr() as usize;
    tabs.borrow_mut().remove(&key);
    let removed_controller = controllers.borrow_mut().remove(&key);
    if let Some(controller) = removed_controller.as_ref() {
        controller.clear_document_after_close();
    }

    notebook.remove_page(Some(page_index));
    // A página do botão + continua no Notebook sem documento:
    // quem manda mostrar a faixa é a contagem de documentos.
    notebook.set_show_tabs(should_show_tabs(tabs.borrow().len() as u32));
    fire_tabs_changed(&hooks.tabs_changed);
    let active = notebook
        .current_page()
        .and_then(|index| notebook.nth_page(Some(index)))
        .and_then(|page| controllers.borrow().get(&(page.as_ptr() as usize)).cloned());
    if was_active {
        if let Some(controller) = active.as_ref() {
            update_active_header(controller);
        } else if let Some(controller) = removed_controller.as_ref() {
            controller.reset_after_close();
        }
        if let Some(controller) = active.or(removed_controller) {
            // B18: snapshot the hooks before iterating — a hook may
            // subscribe or unsubscribe another hook.
            let hooks: Vec<ActiveControllerHook> = hooks.active_controller.borrow().clone();
            for hook in &hooks {
                hook(controller.clone());
            }
        }
    }
    // Fechar a aba tira ela da sessão: ela não volta na próxima
    // abertura. Fechar o programa, ao contrário, mantém tudo.
    save_tab_session(notebook, tabs, session_save_suppressed);
    true
}

/// Valores do menu da aba (clique direito): nome do arquivo,
/// diretório (pasta) e caminho completo — nomes decididos pelo
/// Elton: Copiar nome, Copiar diretório, Copiar caminho.
fn tab_copy_values(path: &Path) -> (String, String, String) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let directory = path
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default();
    (name, directory, path.to_string_lossy().into_owned())
}

/// Menu enxuto da aba no clique direito: copiar nome, diretório
/// ou caminho, com toast confirmando a cópia. Sem caminho, o
/// menu nem abre.
fn install_tab_context_menu(
    label_box: &gtk4::Box,
    page: &gtk4::Box,
    tabs: &Rc<RefCell<HashMap<usize, TabMetadata>>>,
    controllers: &Controllers,
) {
    let gesture = gtk4::GestureClick::new();
    gesture.set_button(3);
    let weak_label = label_box.downgrade();
    let weak_page = page.downgrade();
    let tabs = Rc::clone(tabs);
    let controllers = Rc::clone(controllers);
    gesture.connect_pressed(move |gesture, _, x, y| {
        let (Some(label_box), Some(page)) = (weak_label.upgrade(), weak_page.upgrade()) else {
            return;
        };
        let Some(path) = tabs
            .borrow()
            .get(&page_key(&page))
            .and_then(|metadata| metadata.path.clone())
        else {
            return;
        };
        gesture.set_state(gtk4::EventSequenceState::Claimed);
        let (name, directory, full_path) = tab_copy_values(&path);
        let menu_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        menu_box.set_margin_start(6);
        menu_box.set_margin_end(6);
        menu_box.set_margin_top(6);
        menu_box.set_margin_bottom(6);
        for (label, value, toast) in [
            (tr("Copy name"), name, tr("Name copied.")),
            (tr("Copy directory"), directory, tr("Directory copied.")),
            (tr("Copy path"), full_path, tr("Path copied.")),
        ] {
            let weak_label = label_box.downgrade();
            let weak_page = page.downgrade();
            let controllers = Rc::clone(&controllers);
            crate::main_menu::append_menu_item_full(
                &menu_box,
                Some("bigpdfview-copy-symbolic"),
                &label,
                None,
                move || {
                    if let Some(label_box) = weak_label.upgrade() {
                        label_box.clipboard().set_text(&value);
                    }
                    if let Some(controller) = weak_page
                        .upgrade()
                        .and_then(|page| controllers.borrow().get(&page_key(&page)).cloned())
                    {
                        controller.show_toast(&toast);
                    }
                },
            );
        }
        let popover = crate::main_menu::menu_popover(&menu_box);
        popover.set_parent(&label_box);
        popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.set_has_arrow(false);
        popover.connect_closed(|popover| popover.unparent());
        popover.popup();
    });
    label_box.add_controller(gesture);
}

impl DocumentTabManager {
    pub fn new(notebook: gtk4::Notebook) -> Self {
        let controllers = Rc::new(RefCell::new(HashMap::new()));
        let hooks = TabHooks::default();
        let tabs = Rc::new(RefCell::new(HashMap::new()));
        let session_save_suppressed = Rc::new(Cell::new(false));
        let new_tab_page: Rc<RefCell<Option<gtk4::glib::WeakRef<gtk4::Box>>>> =
            Rc::new(RefCell::new(None));
        let new_tab_action: NewTabAction = Rc::new(RefCell::new(None));
        let last_document_page: Rc<RefCell<Option<gtk4::glib::WeakRef<gtk4::Widget>>>> =
            Rc::new(RefCell::new(None));
        let weak_controllers: Weak<RefCell<HashMap<usize, Rc<ViewerController>>>> =
            Rc::downgrade(&controllers);
        let weak_hooks = Rc::downgrade(&hooks.active_controller);
        let weak_tabs = Rc::downgrade(&tabs);
        let weak_suppressed = Rc::downgrade(&session_save_suppressed);
        let weak_new_tab_page = Rc::downgrade(&new_tab_page);
        let weak_new_tab_action = Rc::downgrade(&new_tab_action);
        let weak_last_document_page = Rc::downgrade(&last_document_page);
        notebook.connect_switch_page(move |notebook, page, page_num| {
            // Página do botão + selecionada pela faixa (clique no
            // respiro da aba, seta na faixa): não é documento.
            // Volta para a aba anterior e abre o seletor, como o
            // clique no botão. Se a anterior acabou de fechar, o
            // Notebook caiu aqui sozinho: só escolhe um documento
            // restante, sem abrir seletor nenhum.
            let is_new_tab_page = weak_new_tab_page
                .upgrade()
                .and_then(|slot| slot.borrow().as_ref().and_then(|weak| weak.upgrade()))
                .is_some_and(|action_page| {
                    std::ptr::eq(
                        action_page.as_ptr() as *const (),
                        page.as_ptr() as *const (),
                    )
                });
            if is_new_tab_page {
                let Some(tabs) = weak_tabs.upgrade() else {
                    return;
                };
                if tabs.borrow().is_empty() {
                    return;
                }
                let previous = weak_last_document_page
                    .upgrade()
                    .and_then(|slot| slot.borrow().as_ref().and_then(|weak| weak.upgrade()))
                    .filter(|previous| notebook.page_num(previous).is_some());
                let target = previous.clone().or_else(|| {
                    (0..notebook.n_pages()).rev().find_map(|index| {
                        let candidate = notebook.nth_page(Some(index))?;
                        tabs.borrow()
                            .contains_key(&(candidate.as_ptr() as usize))
                            .then_some(candidate)
                    })
                });
                // Trocar de página dentro do próprio sinal de troca
                // não vale: a troca em andamento termina por cima e
                // a página do + ficava ativa, em branco, com a
                // "Nova aba" criada ao lado (medido em captura).
                // Adiar para o idle: a troca acaba, volta para a
                // aba anterior e só então o seletor de PDF abre.
                let should_open = previous.is_some();
                let action = weak_new_tab_action
                    .upgrade()
                    .and_then(|slot| slot.borrow().clone());
                let weak_notebook = notebook.downgrade();
                let weak_action_page = page.downgrade();
                gtk4::glib::idle_add_local_once(move || {
                    let (Some(notebook), Some(action_page)) =
                        (weak_notebook.upgrade(), weak_action_page.upgrade())
                    else {
                        return;
                    };
                    let still_on_action_page = notebook
                        .current_page()
                        .and_then(|index| notebook.nth_page(Some(index)))
                        .is_some_and(|current| {
                            std::ptr::eq(current.as_ptr(), action_page.as_ptr())
                        });
                    if !still_on_action_page {
                        return;
                    }
                    if let Some(target) = target {
                        notebook.set_current_page(notebook.page_num(&target));
                    }
                    if should_open {
                        if let Some(action) = action {
                            action();
                        }
                    }
                });
                return;
            }
            if let Some(slot) = weak_last_document_page.upgrade() {
                *slot.borrow_mut() = Some(page.downgrade());
            }
            let Some(controllers) = weak_controllers.upgrade() else {
                return;
            };
            let controller = controllers.borrow().get(&(page.as_ptr() as usize)).cloned();
            if let Some(controller) = controller {
                update_active_header(&controller);
                if let Some(hooks) = weak_hooks.upgrade() {
                    // B18: snapshot before iterating.
                    let hooks: Vec<ActiveControllerHook> = hooks.borrow().clone();
                    for hook in &hooks {
                        hook(controller.clone());
                    }
                }
                // Aba protegida restaurada em segundo plano só pede
                // a senha quando a pessoa chega nela.
                crate::open_flow::show_pending_password(&controller);
            }
            // Trocar de aba muda qual é a ativa da sessão. O
            // índice novo vem do sinal: o `current_page` ainda
            // aponta para a aba anterior neste momento.
            if let (Some(tabs), Some(suppressed)) = (weak_tabs.upgrade(), weak_suppressed.upgrade())
            {
                save_tab_session_with_current(notebook, &tabs, &suppressed, Some(page_num));
            }
        });
        let weak_tabs = Rc::downgrade(&tabs);
        let weak_suppressed = Rc::downgrade(&session_save_suppressed);
        let weak_new_tab_page = Rc::downgrade(&new_tab_page);
        notebook.connect_page_reordered(move |notebook, _, _| {
            // O botão + é sempre depois da última aba: arrastar
            // um documento para além dele devolve o + ao fim.
            if let Some(action_page) = weak_new_tab_page
                .upgrade()
                .and_then(|slot| slot.borrow().as_ref().and_then(|weak| weak.upgrade()))
            {
                let last = notebook.n_pages().saturating_sub(1);
                if notebook.page_num(&action_page) != Some(last) {
                    notebook.reorder_child(&action_page, Some(last));
                    return;
                }
            }
            // Arrastar a aba muda a ordem da sessão.
            if let (Some(tabs), Some(suppressed)) = (weak_tabs.upgrade(), weak_suppressed.upgrade())
            {
                save_tab_session(notebook, &tabs, &suppressed);
            }
        });
        Self {
            notebook: Some(notebook),
            tabs,
            controllers,
            hooks,
            session_save_suppressed,
            tab_list_button: Rc::new(RefCell::new(None)),
            new_tab_page,
            new_tab_action,
            last_document_page,
        }
    }

    /// Sem Notebook, para testes da contagem/metadados reais
    /// (antes havia um modelo falso paralelo só de teste).
    #[cfg(test)]
    pub fn new_without_notebook() -> Self {
        Self {
            notebook: None,
            tabs: Rc::new(RefCell::new(HashMap::new())),
            controllers: Rc::new(RefCell::new(HashMap::new())),
            hooks: TabHooks::default(),
            session_save_suppressed: Rc::new(Cell::new(false)),
            tab_list_button: Rc::new(RefCell::new(None)),
            new_tab_page: Rc::new(RefCell::new(None)),
            new_tab_action: Rc::new(RefCell::new(None)),
            last_document_page: Rc::new(RefCell::new(None)),
        }
    }

    /// Quem abre o seletor de PDF ao clicar no +: ligado quando o
    /// contexto de abertura existe (depois da casca da janela).
    pub fn set_new_tab_action(&self, action: Rc<dyn Fn()>) {
        *self.new_tab_action.borrow_mut() = Some(action);
    }

    /// Botão + discreto logo após a última aba, antes do botão
    /// de lista no fim da faixa: abre o seletor de PDF direto;
    /// cancelar não cria aba nenhuma. Mora
    /// numa página de ação do Notebook para acompanhar as
    /// abas; sem metadado, nunca conta como documento.
    pub fn install_new_tab_button(&self) {
        let Some(notebook) = self.notebook.as_ref() else {
            return;
        };
        if self.new_tab_page.borrow().is_some() {
            return;
        }
        let action_slot = self.new_tab_action.clone();
        let action: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(action) = action_slot.borrow().clone() {
                action();
            }
        });
        let page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let button = gtk4::Button::from_icon_name("bigpdfview-plus-symbolic");
        if let Some(image) = button
            .child()
            .and_then(|child| child.downcast::<gtk4::Image>().ok())
        {
            image.set_pixel_size(16);
        }
        button.set_has_frame(false);
        button.set_focus_on_click(false);
        button.set_tooltip_text(Some(&tr("Open PDF")));
        // Justo ao redor do +: sem esticar pela aba do
        // Notebook, senão o destaque do hover fica largo
        // (e o tema desenha barrinha embaixo da aba).
        button.set_halign(gtk4::Align::Center);
        button.set_valign(gtk4::Align::Center);
        button.set_hexpand(false);
        button.set_vexpand(false);
        button.set_size_request(22, 22);
        button.add_css_class("flat");
        button.add_css_class("bigpdfview-new-tab-button");
        button.connect_clicked(move |_| action());
        *self.new_tab_page.borrow_mut() = Some(page.downgrade());
        notebook.append_page(&page, Some(&button));
        // A "aba" do + não é aba: sem fundo de aba no
        // hover — quem realça é o botão redondo em si.
        if let Some(tab) = button.parent() {
            tab.add_css_class("bigpdfview-new-tab-tab");
        }
        notebook.set_tab_reorderable(&page, false);
        notebook.page(&page).set_tab_expand(false);
        notebook.set_show_tabs(should_show_tabs(self.tabs.borrow().len() as u32));
    }

    pub fn add_tab_with_path(&self, page: &gtk4::Box, title: &str, path: Option<PathBuf>) {
        let tooltip_path = path.clone();
        self.tabs.borrow_mut().insert(
            page_key(page),
            TabMetadata {
                title: title.to_string(),
                path,
            },
        );

        let Some(notebook) = self.notebook.as_ref() else {
            return;
        };

        let label_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        label_box.set_halign(gtk4::Align::Center);
        label_box.set_valign(gtk4::Align::Center);
        label_box.set_margin_start(4);
        label_box.set_margin_end(2);
        label_box.set_margin_top(0);
        label_box.set_margin_bottom(0);

        let title_label = gtk4::Label::new(Some(title));
        title_label.set_margin_start(2);
        title_label.set_margin_end(2);
        title_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        // Largura de sempre: 20 caracteres de título, o resto
        // elipsa. O estreitamento pedido era na altura da aba,
        // não na largura (correção do Elton).
        title_label.set_width_chars(20);
        if let Some(path) = &tooltip_path {
            title_label.set_tooltip_text(Some(&path.to_string_lossy()));
        }
        label_box.append(&title_label);

        let close_button = crate::ui_helpers::small_close_button(&tr("Close tab"));
        // Na aba, o × fica no mínimo do ícone de 16px com 1px de
        // respiro: aba um pouco mais baixa sem espremer o ×.
        close_button.set_size_request(18, 18);
        close_button.set_margin_start(2);
        // Respiro à direita: o × não cola na borda da aba.
        close_button.set_margin_end(5);

        // Use weak GTK references here. The Notebook owns the tab label and its
        // close button; capturing a strong Notebook/manager reference from the
        // button callback would create a reference cycle.
        let weak_notebook = notebook.downgrade();
        let weak_page = page.downgrade();
        let tabs = Rc::clone(&self.tabs);
        let controllers = Rc::clone(&self.controllers);
        let hooks = self.hooks.clone();
        let suppressed = Rc::clone(&self.session_save_suppressed);
        close_button.connect_clicked(move |_| {
            let (Some(notebook), Some(page)) = (weak_notebook.upgrade(), weak_page.upgrade())
            else {
                return;
            };
            let _ = remove_page(
                &notebook,
                page.upcast_ref(),
                &tabs,
                &controllers,
                &hooks,
                &suppressed,
            );
        });
        label_box.append(&close_button);
        install_tab_context_menu(&label_box, page, &self.tabs, &self.controllers);

        // Documento novo entra antes do botão +, que fica sempre
        // depois da última aba.
        let new_tab_position = self
            .new_tab_page
            .borrow()
            .as_ref()
            .and_then(|weak| weak.upgrade())
            .and_then(|action_page| notebook.page_num(&action_page));
        match new_tab_position {
            Some(position) => {
                notebook.insert_page(page, Some(&label_box), Some(position));
            }
            None => {
                notebook.append_page(page, Some(&label_box));
            }
        }
        notebook.set_tab_reorderable(page, true);
        notebook.set_current_page(notebook.page_num(page));
        if let Some(controller) = self.controllers.borrow().get(&page_key(page)).cloned() {
            // B18: snapshot before iterating.
            let hooks: Vec<ActiveControllerHook> = self.hooks.active_controller.borrow().clone();
            for hook in &hooks {
                hook(controller.clone());
            }
        }
        notebook.set_show_tabs(should_show_tabs(self.tabs.borrow().len() as u32));
        fire_tabs_changed(&self.hooks.tabs_changed);
        // Aba nova entra na sessão já ao nascer (mesmo ainda
        // abrindo ou esperando a senha): fechar o programa no
        // meio não perde o documento.
        save_tab_session(notebook, &self.tabs, &self.session_save_suppressed);
    }

    /// Liga/desliga o salvamento da sessão (restauração em
    /// andamento grava uma vez só, no fim).
    pub fn set_tab_session_save_suppressed(&self, suppressed: bool) {
        self.session_save_suppressed.set(suppressed);
    }

    /// Grava a sessão como está agora, mesmo com o salvamento
    /// suprimido (fim da restauração, fechamento do programa).
    pub fn save_tab_session_now(&self) {
        if let Some(notebook) = self.notebook.as_ref() {
            let (paths, active) = session_snapshot(notebook, &self.tabs);
            crate::tab_session::remember_open_tabs(paths, active);
        }
    }

    pub fn subscribe_tabs_changed<F>(&self, hook: F)
    where
        F: Fn() + 'static,
    {
        self.hooks.tabs_changed.borrow_mut().push(Rc::new(hook));
    }

    /// Every tab's controller (settings apply to all tabs, not only
    /// the active one).
    pub fn all_controllers(&self) -> Vec<Rc<ViewerController>> {
        self.controllers.borrow().values().cloned().collect()
    }

    /// True when a tab already shows this file (B6 follow-up:
    /// opening the app with a file the session resume also opened
    /// used to create a duplicate tab). Paths are canonicalized so
    /// a relative CLI argument matches the absolute resumed path.
    pub fn has_open_path(&self, path: &Path) -> bool {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let matches =
            |open: &Path| open.canonicalize().unwrap_or_else(|_| open.to_path_buf()) == canonical;
        let controllers = self.controllers.borrow();
        // Estado, abertura em andamento E metadado da aba: a aba
        // aguardando senha não tem path no estado nem abertura
        // ativa, e sem o metadado o mesmo arquivo abria segunda
        // aba com segundo diálogo de senha.
        controllers.values().any(|controller| {
            controller
                .runtime
                .state
                .borrow()
                .path
                .as_ref()
                .is_some_and(|open| matches(open))
                || controller
                    .runtime
                    .opening
                    .borrow()
                    .as_ref()
                    .is_some_and(|opening| matches(&opening.path))
        }) || self
            .tabs
            .borrow()
            .values()
            .any(|metadata| metadata.path.as_ref().is_some_and(|open| matches(open)))
    }

    pub fn register_controller(&self, page: &gtk4::Box, controller: Rc<ViewerController>) {
        self.controllers
            .borrow_mut()
            .insert(page_key(page), controller.clone());
        let is_current = self.notebook.as_ref().is_some_and(|notebook| {
            notebook
                .current_page()
                .and_then(|index| notebook.nth_page(Some(index)))
                .is_some_and(|current| {
                    std::ptr::eq(current.as_ptr(), page.upcast_ref::<gtk4::Widget>().as_ptr())
                })
        });
        if is_current {
            update_active_header(&controller);
            // B18: snapshot before iterating.
            let hooks: Vec<ActiveControllerHook> = self.hooks.active_controller.borrow().clone();
            for hook in &hooks {
                hook(controller.clone());
            }
        }
    }

    pub fn subscribe_active_controller<F>(&self, hook: F)
    where
        F: Fn(Rc<ViewerController>) + 'static,
    {
        let hook: Rc<dyn Fn(Rc<ViewerController>)> = Rc::new(hook);
        self.hooks.active_controller.borrow_mut().push(hook.clone());
        if let Some(controller) = self.active_controller() {
            hook(controller);
        }
    }

    pub fn close_current_tab(&self) -> bool {
        let Some(notebook) = self.notebook.as_ref() else {
            return false;
        };
        let Some(index) = notebook.current_page() else {
            return false;
        };
        let Some(page) = notebook
            .nth_page(Some(index))
            .and_then(|page| page.downcast::<gtk4::Box>().ok())
        else {
            return false;
        };
        // A página do botão + não fecha: fechar aba é documento.
        if !self.tabs.borrow().contains_key(&page_key(&page)) {
            return false;
        }
        remove_page(
            notebook,
            page.upcast_ref(),
            &self.tabs,
            &self.controllers,
            &self.hooks,
            &self.session_save_suppressed,
        )
    }

    /// Fecha a aba deste controlador, seja ela a ativa ou não:
    /// erro/cancelamento de abertura assíncrona pode chegar depois
    /// de a pessoa trocar de aba, e a aba que nasceu para o
    /// documento não pode ficar fantasma.
    pub fn close_tab_of_controller(&self, controller: &ViewerController) -> bool {
        let Some(notebook) = self.notebook.as_ref() else {
            return false;
        };
        let key = self
            .controllers
            .borrow()
            .iter()
            .find(|(_, candidate)| candidate.runtime.id == controller.runtime.id)
            .map(|(key, _)| *key);
        let Some(key) = key else {
            return false;
        };
        for index in 0..notebook.n_pages() {
            if let Some(page) = notebook.nth_page(Some(index)) {
                if page.as_ptr() as usize == key {
                    return remove_page(
                        notebook,
                        page.upcast_ref(),
                        &self.tabs,
                        &self.controllers,
                        &self.hooks,
                        &self.session_save_suppressed,
                    );
                }
            }
        }
        false
    }

    /// Troca para a aba vizinha (Ctrl+Tab / Ctrl+PageDown e
    /// inversos), dando a volta nas pontas.
    pub fn switch_tab(&self, delta: i32) {
        let Some(notebook) = self.notebook.as_ref() else {
            return;
        };
        // Só documentos entram no giro: o botão + fica fora.
        let documents: Vec<u32> = (0..notebook.n_pages())
            .filter(|index| {
                notebook
                    .nth_page(Some(*index))
                    .is_some_and(|page| self.tabs.borrow().contains_key(&(page.as_ptr() as usize)))
            })
            .collect();
        if documents.len() <= 1 {
            return;
        }
        let current = notebook.current_page().unwrap_or(0);
        let position = documents
            .iter()
            .position(|index| *index == current)
            .unwrap_or(0) as i32;
        let next = (position + delta).rem_euclid(documents.len() as i32) as usize;
        notebook.set_current_page(Some(documents[next]));
    }

    /// As abas abertas, na ordem da faixa, para a lista de abas.
    pub fn tab_list_entries(&self) -> Vec<TabListEntry> {
        let Some(notebook) = self.notebook.as_ref() else {
            return Vec::new();
        };
        let current = notebook.current_page();
        let tabs = self.tabs.borrow();
        (0..notebook.n_pages())
            .filter_map(|index| {
                let page = notebook.nth_page(Some(index))?;
                let metadata = tabs.get(&(page.as_ptr() as usize))?;
                Some(TabListEntry {
                    index,
                    title: metadata.title.clone(),
                    path: metadata.path.clone(),
                    active: current == Some(index),
                })
            })
            .collect()
    }

    /// Vai para a aba deste índice (clique na lista de abas).
    pub fn activate_tab_index(&self, index: u32) {
        if let Some(notebook) = self.notebook.as_ref() {
            let is_document = notebook
                .nth_page(Some(index))
                .is_some_and(|page| self.tabs.borrow().contains_key(&(page.as_ptr() as usize)));
            if is_document {
                notebook.set_current_page(Some(index));
            }
        }
    }

    /// Registra o botão da lista de abas (widget de ação do
    /// Notebook) para o atalho de teclado abri-la.
    pub fn register_tab_list_button(&self, button: &gtk4::MenuButton) {
        *self.tab_list_button.borrow_mut() = Some(button.downgrade());
    }

    /// Abre a lista de abas pelo atalho. Sem aba aberta, nada
    /// acontece (o estado vazio já está na tela).
    pub fn popup_tab_list(&self) {
        if self.tab_count() == 0 {
            return;
        }
        if let Some(button) = self
            .tab_list_button
            .borrow()
            .as_ref()
            .and_then(|weak| weak.upgrade())
        {
            button.popup();
        }
    }

    /// Fecha todas as abas e volta ao estado vazio. A sessão
    /// gravada no fim é a vazia: reabrir o programa não
    /// ressuscita nenhuma. A aba ativa fecha por último, para
    /// nenhuma vizinha virar ativa no meio (sem repovoar
    /// miniaturas/sumário à toa) e o fechamento final ser igual
    /// ao de fechar a última aba na mão. Quem chama confirma
    /// antes se há impressão/OCR em andamento.
    pub fn close_all_tabs(&self) -> usize {
        let Some(notebook) = self.notebook.as_ref() else {
            // Sem Notebook (testes): limpa os metadados reais.
            let count = self.tabs.borrow().len();
            self.tabs.borrow_mut().clear();
            self.controllers.borrow_mut().clear();
            return count;
        };
        // Só documentos fecham; a página do botão + permanece.
        let count = self.tabs.borrow().len();
        if count == 0 {
            return 0;
        }
        let current = notebook.current_page();
        let is_document =
            |page: &gtk4::Widget| self.tabs.borrow().contains_key(&(page.as_ptr() as usize));
        let mut pages: Vec<gtk4::Widget> = (0..notebook.n_pages())
            .filter(|index| Some(*index) != current)
            .filter_map(|index| notebook.nth_page(Some(index)))
            .filter(|page| is_document(page))
            .collect();
        if let Some(active) = current
            .and_then(|index| notebook.nth_page(Some(index)))
            .filter(|page| is_document(page))
        {
            pages.push(active);
        }
        // Fechar aba a aba não grava sessões parciais: grava uma
        // vez só no fim, já vazia.
        self.session_save_suppressed.set(true);
        for page in &pages {
            remove_page(
                notebook,
                page,
                &self.tabs,
                &self.controllers,
                &self.hooks,
                &self.session_save_suppressed,
            );
        }
        self.session_save_suppressed.set(false);
        self.save_tab_session_now();
        count
    }

    /// Mostra a aba que já tem este arquivo (abrir de novo não
    /// duplica nem só avisa: leva a pessoa até ele).
    pub fn activate_path(&self, path: &Path) -> bool {
        let Some(notebook) = self.notebook.as_ref() else {
            return false;
        };
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let key = self.tabs.borrow().iter().find_map(|(key, metadata)| {
            metadata
                .path
                .as_ref()
                .filter(|open| open.canonicalize().unwrap_or_else(|_| (*open).clone()) == canonical)
                .map(|_| *key)
        });
        let Some(key) = key else {
            return false;
        };
        for index in 0..notebook.n_pages() {
            if notebook
                .nth_page(Some(index))
                .is_some_and(|page| page.as_ptr() as usize == key)
            {
                notebook.set_current_page(Some(index));
                return true;
            }
        }
        false
    }

    pub fn active_controller(&self) -> Option<Rc<ViewerController>> {
        let notebook = self.notebook.as_ref()?;
        let page = notebook.nth_page(Some(notebook.current_page()?))?;
        self.controllers
            .borrow()
            .get(&(page.as_ptr() as usize))
            .cloned()
    }

    /// Number of open tabs: guias registradas (documentos e
    /// guias vazias). A página do botão + mora no Notebook mas
    /// não é guia.
    pub fn tab_count(&self) -> usize {
        self.tabs.borrow().len()
    }

    /// Guias com documento (abrindo conta: o caminho já está no
    /// metadado). Guia vazia não entra aqui nem na sessão.
    pub fn document_count(&self) -> usize {
        self.tabs
            .borrow()
            .values()
            .filter(|metadata| metadata.path.is_some())
            .count()
    }

    /// A guia ativa é uma guia vazia (sem documento nem abertura
    /// em andamento nela)?
    pub fn active_tab_is_empty(&self) -> bool {
        let Some(notebook) = self.notebook.as_ref() else {
            return false;
        };
        let Some(page) = notebook
            .current_page()
            .and_then(|index| notebook.nth_page(Some(index)))
        else {
            return false;
        };
        self.tabs
            .borrow()
            .get(&(page.as_ptr() as usize))
            .is_some_and(|metadata| metadata.path.is_none())
    }

    /// Guia vazia vira guia do documento (ou volta a vazia, se a
    /// abertura falhar/cancelar): título da aba, metadado e
    /// sessão acompanham, na mesma posição da faixa.
    pub fn set_tab_document(&self, page: &gtk4::Box, title: &str, path: Option<PathBuf>) {
        if let Some(metadata) = self.tabs.borrow_mut().get_mut(&page_key(page)) {
            metadata.title = title.to_string();
            metadata.path = path.clone();
        }
        if let Some(notebook) = self.notebook.as_ref() {
            if let Some(label) = notebook
                .tab_label(page)
                .and_then(|label| label.downcast::<gtk4::Box>().ok())
                .and_then(|label_box| label_box.first_child())
                .and_then(|child| child.downcast::<gtk4::Label>().ok())
            {
                label.set_text(title);
                label.set_tooltip_text(path.as_ref().map(|path| path.to_string_lossy()).as_deref());
            }
            save_tab_session(notebook, &self.tabs, &self.session_save_suppressed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_tab_manager_tracks_multiple_documents() {
        let manager = DocumentTabManager::new_without_notebook();
        for (key, title) in [(1, "Alpha"), (2, "Beta")] {
            manager.tabs.borrow_mut().insert(
                key,
                TabMetadata {
                    title: title.to_string(),
                    path: None,
                },
            );
        }

        assert_eq!(manager.tab_count(), 2);
        assert_eq!(manager.tabs.borrow()[&2].title, "Beta");
    }

    #[test]
    fn tab_metadata_keeps_title_and_path_together() {
        let manager = DocumentTabManager::new_without_notebook();
        let expected_path = PathBuf::from("/tmp/alpha.pdf");
        manager.tabs.borrow_mut().insert(
            1,
            TabMetadata {
                title: "Alpha".to_string(),
                path: Some(expected_path.clone()),
            },
        );

        let tabs = manager.tabs.borrow();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[&1].title, "Alpha");
        assert_eq!(tabs[&1].path.as_ref(), Some(&expected_path));
    }

    #[test]
    fn tab_visibility_uses_the_count_of_visible_pages() {
        assert!(!should_show_tabs(0));
        assert!(should_show_tabs(1));
        assert!(should_show_tabs(2));
    }

    #[test]
    fn close_all_tabs_clears_every_tab() {
        let manager = DocumentTabManager::new_without_notebook();
        for (key, title) in [(1, "Alpha"), (2, "Beta"), (3, "Gamma")] {
            manager.tabs.borrow_mut().insert(
                key,
                TabMetadata {
                    title: title.to_string(),
                    path: Some(PathBuf::from(format!("/tmp/{title}.pdf"))),
                },
            );
        }
        assert_eq!(manager.close_all_tabs(), 3);
        assert_eq!(manager.tab_count(), 0);
        assert!(!manager.has_open_path(Path::new("/tmp/Alpha.pdf")));
        // Fechar de novo, já vazio, não é erro nem fecha nada.
        assert_eq!(manager.close_all_tabs(), 0);
    }

    #[test]
    fn tab_copy_values_split_name_directory_and_path() {
        let (name, directory, full) =
            tab_copy_values(Path::new("/home/elton/documentos/contrato.pdf"));
        assert_eq!(name, "contrato.pdf");
        assert_eq!(directory, "/home/elton/documentos");
        assert_eq!(full, "/home/elton/documentos/contrato.pdf");
    }

    #[test]
    fn has_open_path_matches_canonical_paths() {
        let manager = DocumentTabManager::new_without_notebook();
        manager.tabs.borrow_mut().insert(
            1,
            TabMetadata {
                title: "Document".to_string(),
                path: Some(PathBuf::from("tests/fixtures/small.pdf")),
            },
        );
        // B6 follow-up: a relative path matches the stored one.
        assert!(manager.has_open_path(Path::new("tests/fixtures/small.pdf")));
        assert!(!manager.has_open_path(Path::new("tests/fixtures/medium.pdf")));
        assert!(!manager.has_open_path(Path::new("tests/fixtures/missing.pdf")));
    }
}
