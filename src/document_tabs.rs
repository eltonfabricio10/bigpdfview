use gtk4::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::rc::Weak;

use crate::app::ViewerController;

type ActiveControllerHook = Rc<dyn Fn(Rc<ViewerController>)>;
type ActiveControllerHooks = Rc<RefCell<Vec<ActiveControllerHook>>>;

// B43: fired whenever a tab is pushed to `recently_closed`, so the
// "Restaurar última aba" menu item stays sensitive even when a
// non-active tab is closed (it used to update only on tab switches).
type ClosedTabsHook = Rc<dyn Fn()>;
type ClosedTabsHooks = Rc<RefCell<Vec<ClosedTabsHook>>>;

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

/// Os três conjuntos de hooks das abas, num pacote só: quem fecha
/// uma aba precisa dos três, e passá-los soltos estourava a lista
/// de argumentos.
#[derive(Clone, Default)]
struct TabHooks {
    active_controller: ActiveControllerHooks,
    closed_tabs_changed: ClosedTabsHooks,
    tabs_changed: TabsChangedHooks,
}

// B29: "Restaurar última aba" keeps at most this many closed tabs.
const MAX_RECENTLY_CLOSED: usize = 20;

/// Pushes a closed tab's metadata, dropping the oldest entries past
/// the cap (B29).
fn push_recently_closed(recently_closed: &Rc<RefCell<Vec<TabMetadata>>>, metadata: TabMetadata) {
    let mut recently_closed = recently_closed.borrow_mut();
    recently_closed.push(metadata);
    while recently_closed.len() > MAX_RECENTLY_CLOSED {
        recently_closed.remove(0);
    }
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
    recently_closed: Rc<RefCell<Vec<TabMetadata>>>,
    #[cfg(test)]
    model_tabs: Rc<RefCell<Vec<TabMetadata>>>,
}

pub fn should_show_tabs(page_count: u32) -> bool {
    page_count > 0
}

fn update_active_header(controller: &ViewerController) {
    let path = controller.state.borrow().path.clone();
    controller.print_button.set_sensitive(path.is_some());
    if let Some(path) = path {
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
    recently_closed: &Rc<RefCell<Vec<TabMetadata>>>,
) -> bool {
    let Some(page_index) = notebook.page_num(page) else {
        return false;
    };
    let was_active = notebook
        .current_page()
        .and_then(|index| notebook.nth_page(Some(index)))
        .is_some_and(|current| std::ptr::eq(current.as_ptr(), page.as_ptr()));

    let key = page.as_ptr() as usize;
    if let Some(metadata) = tabs.borrow_mut().remove(&key) {
        push_recently_closed(recently_closed, metadata);
        // B43: the closed-tabs list changed — update the menu item
        // even when the closed tab was not the active one.
        let hooks: Vec<ClosedTabsHook> = hooks.closed_tabs_changed.borrow().clone();
        for hook in &hooks {
            hook();
        }
    }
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
    /// Hides the tab bar for presentation mode (M3). Restoring is
    /// `refresh_tab_visibility`, which re-derives it from the tab
    /// count. Add/remove-tab paths call `set_show_tabs` themselves,
    /// so a tab opened mid-presentation re-shows the bar — an
    /// accepted edge case; leaving presentation restores it anyway.
    pub fn set_tabs_visible(&self, visible: bool) {
        if let Some(notebook) = self.notebook.as_ref() {
            notebook.set_show_tabs(visible);
        }
    }

    /// Restores the tab bar from the tab count after presentation.
    pub fn refresh_tab_visibility(&self) {
        if let Some(notebook) = self.notebook.as_ref() {
            notebook.set_show_tabs(should_show_tabs(notebook.n_pages()));
        }
    }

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
            recently_closed: Rc::new(RefCell::new(Vec::new())),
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
            recently_closed: Rc::new(RefCell::new(Vec::new())),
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

    #[cfg(test)]
    pub fn close_last_recorded_tab(&self) -> Option<String> {
        let metadata = self.model_tabs.borrow_mut().pop()?;
        let title = metadata.title.clone();
        push_recently_closed(&self.recently_closed, metadata);
        let hooks: Vec<ClosedTabsHook> = self.hooks.closed_tabs_changed.borrow().clone();
        for hook in &hooks {
            hook();
        }
        Some(title)
    }

    #[cfg(test)]
    pub fn recent_closed_count(&self) -> usize {
        self.recently_closed.borrow().len()
    }

    #[cfg(test)]
    pub fn restore_last_closed_tab(&self) -> Option<String> {
        self.recently_closed
            .borrow_mut()
            .pop()
            .map(|metadata| metadata.title)
    }

    pub fn restore_last_closed_path(&self) -> Option<PathBuf> {
        let mut recently_closed = self.recently_closed.borrow_mut();
        let index = recently_closed
            .iter()
            .rposition(|metadata| metadata.path.is_some())?;
        recently_closed.remove(index).path
    }

    pub fn has_restorable_closed_path(&self) -> bool {
        self.recently_closed
            .borrow()
            .iter()
            .any(|metadata| metadata.path.is_some())
    }

    #[allow(dead_code)]
    pub fn add_tab(&self, page: &gtk4::Box, title: &str) {
        self.add_tab_with_path(page, title, None);
    }

    pub fn add_tab_with_path(&self, page: &gtk4::Box, title: &str, path: Option<PathBuf>) {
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
        label_box.append(&title_label);

        let close_button = gtk4::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Fechar aba")
            .has_frame(false)
            .focus_on_click(false)
            .build();
        close_button.set_size_request(16, 16);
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
        let recently_closed = Rc::clone(&self.recently_closed);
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
                &recently_closed,
            );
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

    pub fn has_open_documents(&self) -> bool {
        // O controller é a fonte da verdade (A4): os metadados da
        // aba já disseram "aberto" para um documento fechado pelo
        // menu, e ele reabria na sessão seguinte.
        let controllers = self.controllers.borrow();
        if !controllers.is_empty() {
            return controllers
                .values()
                .any(|controller| controller.state.borrow().path.is_some());
        }
        self.tabs
            .borrow()
            .values()
            .any(|metadata| metadata.path.is_some())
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
        if !controllers.is_empty() {
            return controllers.values().any(|controller| {
                controller
                    .state
                    .borrow()
                    .path
                    .as_ref()
                    .is_some_and(|open| matches(open))
            });
        }
        self.tabs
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

    /// Subscribes to closed-tab list changes (B43). The hook fires
    /// whenever a tab is pushed to `recently_closed`, including when
    /// the closed tab was not the active one.
    pub fn subscribe_closed_tabs_changed<F>(&self, hook: F)
    where
        F: Fn() + 'static,
    {
        self.hooks
            .closed_tabs_changed
            .borrow_mut()
            .push(Rc::new(hook));
    }

    pub fn select_previous_tab(&self) -> bool {
        let Some(notebook) = self.notebook.as_ref() else {
            return false;
        };
        let count = self.tab_count() as u32;
        let Some(current) = notebook.current_page() else {
            return false;
        };
        if count <= 1 {
            return false;
        }
        let previous = (current + count - 1) % count;
        notebook.set_current_page(Some(previous));
        true
    }

    pub fn select_next_tab(&self) -> bool {
        let Some(notebook) = self.notebook.as_ref() else {
            return false;
        };
        let count = self.tab_count() as u32;
        let Some(current) = notebook.current_page() else {
            return false;
        };
        if count <= 1 {
            return false;
        }
        notebook.set_current_page(Some((current + 1) % count));
        true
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
            &self.recently_closed,
        )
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
    fn document_tab_manager_tracks_recently_closed_tabs() {
        let manager = DocumentTabManager::new_model();
        manager.record_tab("Alpha");
        manager.record_tab("Beta");

        assert_eq!(manager.close_last_recorded_tab(), Some("Beta".to_string()));
        assert_eq!(manager.recent_closed_count(), 1);
        assert_eq!(manager.restore_last_closed_tab(), Some("Beta".to_string()));
    }

    #[test]
    fn restore_last_closed_path_skips_entries_without_a_document() {
        let manager = DocumentTabManager::new_model();
        let path = PathBuf::from("/tmp/alpha.pdf");
        manager.record_tab_with_path("Alpha", path.clone());
        manager.record_tab("Empty");

        assert_eq!(manager.close_last_recorded_tab(), Some("Empty".to_string()));
        // Add Alpha to the closed stack after Empty, mirroring two independent closes.
        manager
            .recently_closed
            .borrow_mut()
            .push(manager.model_tabs.borrow_mut().remove(0));

        assert_eq!(manager.restore_last_closed_path(), Some(path));
        assert_eq!(manager.recent_closed_count(), 1);
        assert_eq!(manager.restore_last_closed_tab(), Some("Empty".to_string()));
    }

    #[test]
    fn tracks_whether_any_document_is_open() {
        let manager = DocumentTabManager::new_model();
        assert!(!manager.has_open_documents());

        manager.tabs.borrow_mut().insert(
            1,
            TabMetadata {
                title: "Empty".to_string(),
                path: None,
            },
        );
        assert!(!manager.has_open_documents());

        manager.tabs.borrow_mut().insert(
            2,
            TabMetadata {
                title: "Document".to_string(),
                path: Some(PathBuf::from("/tmp/doc.pdf")),
            },
        );
        assert!(manager.has_open_documents());
    }

    #[test]
    fn recently_closed_is_capped_at_twenty() {
        let manager = DocumentTabManager::new_model();
        for index in 0..25 {
            manager.record_tab(&format!("Tab {index}"));
        }
        for _ in 0..25 {
            manager.close_last_recorded_tab();
        }
        // B29: the oldest five closed tabs are dropped, the newest
        // twenty remain. Tabs close in reverse order (Tab 24 first),
        // so the remaining ones restore as Tab 0 .. Tab 19.
        assert_eq!(manager.recent_closed_count(), MAX_RECENTLY_CLOSED);
        let mut restored = Vec::new();
        while let Some(title) = manager.restore_last_closed_tab() {
            restored.push(title);
        }
        assert_eq!(restored.len(), MAX_RECENTLY_CLOSED);
        let expected: Vec<String> = (0..MAX_RECENTLY_CLOSED)
            .map(|index| format!("Tab {index}"))
            .collect();
        assert_eq!(restored, expected);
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

    #[test]
    fn closed_tabs_hook_fires_when_a_tab_closes() {
        let manager = DocumentTabManager::new_model();
        let fired = Rc::new(RefCell::new(0usize));
        let fired_clone = fired.clone();
        manager.subscribe_closed_tabs_changed(move || {
            *fired_clone.borrow_mut() += 1;
        });
        manager.record_tab("Alpha");
        manager.close_last_recorded_tab();
        // B43: fires even though the closed tab was not "active"
        // (the model has no active tab at all).
        assert_eq!(*fired.borrow(), 1);
    }
}
