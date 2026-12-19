use gtk4::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::rc::Weak;

use crate::app::ViewerController;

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct TabMetadata {
    title: String,
    path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct DocumentTabManager {
    notebook: Option<gtk4::Notebook>,
    // Metadata is keyed by the stable GTK page identity, not by notebook index.
    // Notebook pages can be reordered without changing the identity of the page.
    tabs: Rc<RefCell<HashMap<usize, TabMetadata>>>,
    controllers: Controllers,
    hooks: TabHooks,
    #[cfg(test)]
    model_tabs: Rc<RefCell<Vec<TabMetadata>>>,
}

pub fn should_show_tabs(page_count: u32) -> bool {
    page_count > 0
}

fn update_active_header(controller: &ViewerController) {
    let path = controller.state.borrow().path.clone();
    controller.print_button.set_sensitive(path.is_some());
    // Aba ainda abrindo (validação assíncrona): o título é o nome
    // do documento que está abrindo, não "gpdfview".
    let opening_path = controller
        .opening
        .borrow()
        .as_ref()
        .map(|opening| opening.path.clone());
    if let Some(path) = path.or(opening_path) {
        // B44: a non-UTF-8 file name used to show the fallback text.
        let title = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "PDF document".to_string());
        controller.title.set_text(&title);
    } else {
        controller.title.set_text("gpdfview");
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
    notebook.set_show_tabs(should_show_tabs(notebook.n_pages()));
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
    true
}

impl DocumentTabManager {
    pub fn new(notebook: gtk4::Notebook) -> Self {
        let controllers = Rc::new(RefCell::new(HashMap::new()));
        let hooks = TabHooks::default();
        let weak_controllers: Weak<RefCell<HashMap<usize, Rc<ViewerController>>>> =
            Rc::downgrade(&controllers);
        let weak_hooks = Rc::downgrade(&hooks.active_controller);
        notebook.connect_switch_page(move |_, page, _| {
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
            }
        });
        Self {
            notebook: Some(notebook),
            tabs: Rc::new(RefCell::new(HashMap::new())),
            controllers,
            hooks,
            #[cfg(test)]
            model_tabs: Rc::new(RefCell::new(Vec::new())),
        }
    }

    #[cfg(test)]
    pub fn new_model() -> Self {
        Self {
            notebook: None,
            tabs: Rc::new(RefCell::new(HashMap::new())),
            controllers: Rc::new(RefCell::new(HashMap::new())),
            hooks: TabHooks::default(),
            model_tabs: Rc::new(RefCell::new(Vec::new())),
        }
    }

    #[cfg(test)]
    pub fn record_tab(&self, title: &str) {
        self.model_tabs.borrow_mut().push(TabMetadata {
            title: title.to_string(),
            path: None,
        });
    }

    #[cfg(test)]
    pub fn record_tab_with_path(&self, title: &str, path: PathBuf) {
        self.model_tabs.borrow_mut().push(TabMetadata {
            title: title.to_string(),
            path: Some(path),
        });
    }

    #[allow(dead_code)]
    pub fn add_tab(&self, page: &gtk4::Box, title: &str) {
        self.add_tab_with_path(page, title, None);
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
        label_box.set_margin_start(8);
        label_box.set_margin_end(8);
        label_box.set_margin_top(2);
        label_box.set_margin_bottom(2);

        let title_label = gtk4::Label::new(Some(title));
        title_label.set_margin_start(2);
        title_label.set_margin_end(2);
        title_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        title_label.set_width_chars(20);
        if let Some(path) = &tooltip_path {
            title_label.set_tooltip_text(Some(&path.to_string_lossy()));
        }
        label_box.append(&title_label);

        let close_button = gtk4::Button::builder()
            .icon_name("gpdfview-x-symbolic")
            .tooltip_text("Fechar aba")
            .has_frame(false)
            .focus_on_click(false)
            .build();
        crate::ui_helpers::set_button_icon_size(&close_button, 18);
        close_button.set_size_request(20, 20);
        close_button.set_margin_start(2);
        close_button.set_margin_end(2);

        // Use weak GTK references here. The Notebook owns the tab label and its
        // close button; capturing a strong Notebook/manager reference from the
        // button callback would create a reference cycle.
        let weak_notebook = notebook.downgrade();
        let weak_page = page.downgrade();
        let tabs = Rc::clone(&self.tabs);
        let controllers = Rc::clone(&self.controllers);
        let hooks = self.hooks.clone();
        close_button.connect_clicked(move |_| {
            let (Some(notebook), Some(page)) = (weak_notebook.upgrade(), weak_page.upgrade())
            else {
                return;
            };
            let _ = remove_page(&notebook, page.upcast_ref(), &tabs, &controllers, &hooks);
        });
        label_box.append(&close_button);

        notebook.append_page(page, Some(&label_box));
        notebook.set_tab_reorderable(page, true);
        notebook.set_current_page(notebook.page_num(page));
        if let Some(controller) = self.controllers.borrow().get(&page_key(page)).cloned() {
            // B18: snapshot before iterating.
            let hooks: Vec<ActiveControllerHook> = self.hooks.active_controller.borrow().clone();
            for hook in &hooks {
                hook(controller.clone());
            }
        }
        notebook.set_show_tabs(should_show_tabs(notebook.n_pages()));
        fire_tabs_changed(&self.hooks.tabs_changed);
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
                .state
                .borrow()
                .path
                .as_ref()
                .is_some_and(|open| matches(open))
                || controller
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
        remove_page(
            notebook,
            page.upcast_ref(),
            &self.tabs,
            &self.controllers,
            &self.hooks,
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
            .find(|(_, candidate)| candidate.id == controller.id)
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
        let count = notebook.n_pages() as i32;
        if count <= 1 {
            return;
        }
        let current = notebook.current_page().unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(count);
        notebook.set_current_page(Some(next as u32));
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

    /// Number of open tabs: the real notebook count in production
    /// (the old `#[cfg(test)]` model version counted `model_tabs`,
    /// which the GUI never uses).
    pub fn tab_count(&self) -> usize {
        match self.notebook.as_ref() {
            Some(notebook) => notebook.n_pages() as usize,
            #[cfg(test)]
            None => self.model_tabs.borrow().len(),
            #[cfg(not(test))]
            None => self.tabs.borrow().len(),
        }
    }

    #[cfg(test)]
    pub fn current_title(&self) -> Option<String> {
        self.model_tabs
            .borrow()
            .last()
            .map(|metadata| metadata.title.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_tab_manager_tracks_multiple_documents() {
        let manager = DocumentTabManager::new_model();
        manager.record_tab("Alpha");
        manager.record_tab("Beta");

        assert_eq!(manager.tab_count(), 2);
        assert_eq!(manager.current_title(), Some("Beta".to_string()));
    }

    #[test]
    fn tab_metadata_keeps_title_and_path_together() {
        let manager = DocumentTabManager::new_model();
        let expected_path = PathBuf::from("/tmp/alpha.pdf");
        manager.record_tab_with_path("Alpha", expected_path.clone());

        let tabs = manager.model_tabs.borrow();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].title, "Alpha");
        assert_eq!(tabs[0].path.as_ref(), Some(&expected_path));
    }

    #[test]
    fn tab_visibility_uses_the_count_of_visible_pages() {
        assert!(!should_show_tabs(0));
        assert!(should_show_tabs(1));
        assert!(should_show_tabs(2));
    }

    #[test]
    fn has_open_path_matches_canonical_paths() {
        let manager = DocumentTabManager::new_model();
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
