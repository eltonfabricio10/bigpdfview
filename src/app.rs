use crate::cache::LruCache;
use crate::dialogs::build_document_properties_dialog;
use crate::document_actions::OpenDocumentContext;
use crate::engine::{PdfRenderer, RenderError, RenderedPage};
use crate::keyboard::KeyAction;
use crate::navigation::{
    change_zoom, fit_page, fit_width, handle_key_action, navigate_to, rotate_page,
    toggle_presentation_mode,
};
use crate::print_flow::PrintExpectation;
use crate::printing::{needs_raster, ManualPassKind, PrintOptions, PrintService};
use crate::rendering::{
    poll, present_page, request_render, request_visible_continuous_pages, schedule_prefetch,
    search_current_page,
};
#[cfg(test)]
use crate::session::{
    last_directory_for_home, last_window_geometry_for_home, newest_valid_recent_document,
    normalize_recent_paths, remember_last_directory_for_home, remember_window_geometry_for_home,
};
use crate::session::{load_document_view, remember_last_document, remember_recent_document};
use crate::viewer_state::{RenderKey, ViewerState, ZoomMode, DEFAULT_ZOOM};
use crate::window::DocumentControllerParams;
use adw::prelude::*;
use gtk::gio;
use gtk4 as gtk;
use gtk4::cairo::ImageSurface;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicU64;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
use std::fs;

#[cfg(test)]
use crate::keyboard::resolve_key_action;
#[cfg(test)]
use crate::layout::cairo_search_highlight_rects;
#[cfg(test)]
use crate::viewer_state::{apply_render_request, normalize_rotation};

pub(crate) const CACHE_LIMIT_BYTES: usize = 128 * 1024 * 1024;

type StateChangeHook = Rc<dyn Fn() + 'static>;
type ShortcutSettingsHook = Rc<dyn Fn(&HashMap<String, String>) + 'static>;
type PendingView = (Instant, PathBuf, i32, f64, i32, String, String);

/// Monotonic controller ids, stable for the controller's lifetime (B30).
/// The sidebar and the menus used to key "seen" controllers by the
/// address of their state, which a new controller could reuse after the
/// old one was dropped — and then its hooks were never subscribed.
/// Ids never repeat.
static NEXT_CONTROLLER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_controller_id() -> u64 {
    NEXT_CONTROLLER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct SearchResponse {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) query: String,
    pub(crate) pivot_page: i32,
    pub(crate) result: Result<crate::engine::DocumentSearchResult, String>,
}

pub(crate) struct SearchProgress {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) current_page: i32,
    pub(crate) total_pages: i32,
}

#[cfg(test)]
fn rotated_page_dimensions(width_points: f64, height_points: f64, rotation: i32) -> (f64, f64) {
    match normalize_rotation(rotation) {
        90 | 270 => (height_points, width_points),
        _ => (width_points, height_points),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CachedPageMetadata {
    pub page_count: i32,
    pub page_width_points: f64,
    pub page_height_points: f64,
}

/// Page sizes of a document, delivered by the background loader thread.
/// The `path` lets the poll loop ignore results of a document that was
/// already closed or replaced.
#[derive(Clone, Debug)]
pub(crate) struct PageSizesResponse {
    pub path: PathBuf,
    pub sizes: Vec<(f64, f64)>,
}

/// Texto de estado enquanto o trabalho é enviado/renderizado:
/// diz o que está acontecendo (direto, renderizando, salvando,
/// qual passada do manual) e como cancelar.
fn print_sending_status(options: &PrintOptions) -> String {
    if options.print_to_file.is_some() {
        return "Salvando o PDF… Clique no botão da impressora para cancelar.".to_string();
    }
    let printer = options.printer.as_deref().unwrap_or("padrão");
    match options.manual_duplex_pass {
        Some(ManualPassKind::Front) => format!(
            "Enviando a frente do frente e verso manual para a impressora \
             {printer}… Clique no botão da impressora para cancelar."
        ),
        Some(ManualPassKind::Back) => format!(
            "Enviando o verso do frente e verso manual para a impressora \
             {printer}… Clique no botão da impressora para cancelar."
        ),
        None if needs_raster(options) => format!(
            "Preparando as páginas (renderização local) e enviando para a \
             impressora {printer}… Em documento grande pode demorar. Clique \
             no botão da impressora para cancelar."
        ),
        None => format!(
            "Enviando o PDF direto para a impressora {printer}, sem \
             renderizar… Clique no botão da impressora para cancelar."
        ),
    }
}

#[derive(Clone)]
pub(crate) struct ViewerController {
    pub(crate) app: adw::Application,
    pub(crate) tab_manager: Weak<RefCell<crate::document_tabs::DocumentTabManager>>,
    pub(crate) renderer: Rc<PdfRenderer>,
    pub(crate) printer: Rc<PrintService>,
    pub(crate) state: Rc<RefCell<ViewerState>>,
    pub(crate) cache: Rc<RefCell<LruCache<RenderKey, ImageSurface>>>,
    pub(crate) page_metadata: Rc<RefCell<HashMap<RenderKey, CachedPageMetadata>>>,
    pub(crate) surface: Rc<RefCell<Option<ImageSurface>>>,
    pub(crate) area: gtk::DrawingArea,
    pub(crate) scrolled: gtk::ScrolledWindow,
    pub(crate) previous_button: gtk::Button,
    pub(crate) page_spin: gtk::SpinButton,
    pub(crate) page_indicator: gtk::Stack,
    pub(crate) suppress_spin_events: Rc<Cell<bool>>,
    pub(crate) page_total: gtk::Label,
    pub(crate) next_button: gtk::Button,
    pub(crate) layout_toggle: gtk::Button,
    pub(crate) zoom_button: gtk::MenuButton,
    pub(crate) search_entry: gtk::SearchEntry,
    pub(crate) search_case_sensitive: gtk::CheckButton,
    pub(crate) search_whole_words: gtk::CheckButton,
    pub(crate) search_highlight_all: gtk::CheckButton,
    pub(crate) search_previous_button: gtk::Button,
    pub(crate) search_next_button: gtk::Button,
    pub(crate) status: gtk::Label,
    /// Linha de status inteira (spinner + texto): tela cheia e
    /// apresentação escondem a linha, não só o texto.
    pub(crate) status_row: gtk::Box,
    /// Spinner discreto enquanto a página pedida não chega: espera
    /// sem sinal parece clique ignorado.
    pub(crate) status_spinner: gtk::Spinner,
    /// Toasts da janela (compartilhado): feedback visível mesmo em
    /// tela cheia, onde a barra de status está oculta.
    pub(crate) toast_overlay: adw::ToastOverlay,
    /// Página à qual a mensagem útil atual pertence (ocorrência de
    /// busca, favorito, impressão). A rotina de apresentação não a
    /// sobrescreve enquanto o usuário estiver nessa página.
    pub(crate) sticky_status_page: Rc<Cell<Option<i32>>>,
    pub(crate) print_button: gtk::Button,
    pub(crate) title: gtk::Label,
    pub(crate) toolbar: gtk::Box,
    pub(crate) toolbar_host: gtk::Box,
    pub(crate) search_host: gtk::Box,
    pub(crate) search_bar: gtk::Box,
    pub(crate) menu_bar: gtk::Box,
    pub(crate) header: gtk::HeaderBar,
    pub(crate) window: adw::ApplicationWindow,
    pub(crate) root: gtk::Box,
    pub(crate) state_change_hooks: Rc<RefCell<Vec<StateChangeHook>>>,
    pub(crate) shortcut_settings_hooks: Rc<RefCell<Vec<ShortcutSettingsHook>>>,
    pub(crate) search_sender: mpsc::Sender<SearchResponse>,
    pub(crate) search_receiver: Rc<RefCell<mpsc::Receiver<SearchResponse>>>,
    pub(crate) search_progress_sender: mpsc::SyncSender<SearchProgress>,
    pub(crate) search_progress_receiver: Rc<RefCell<mpsc::Receiver<SearchProgress>>>,
    pub(crate) search_generation: Arc<AtomicU64>,
    pub(crate) page_sizes_sender: mpsc::Sender<PageSizesResponse>,
    pub(crate) page_sizes_receiver: Rc<RefCell<mpsc::Receiver<PageSizesResponse>>>,
    /// Monotonic id, stable for the controller's lifetime (B30).
    pub(crate) id: u64,
    /// Weak self-reference, set right after construction: methods that
    /// only have `&self` need the `Rc` to (re)start the poll timer (B15).
    pub(crate) weak_self: RefCell<Weak<ViewerController>>,
    /// Presentation mode is explicit state (M3), not inferred from
    /// widget visibility: entering remembers whether the window was
    /// already fullscreen, so leaving restores exactly that.
    pub(crate) presentation_active: Rc<Cell<bool>>,
    pub(crate) presentation_was_fullscreen: Rc<Cell<bool>>,
    /// Fullscreen state tracked by the app itself (B26): on a
    /// machine without a window manager `window.is_fullscreen()`
    /// never confirms the state, so F11/Esc could not leave
    /// fullscreen. This flag is shared by all tabs — fullscreen
    /// belongs to the window, not to a tab.
    pub(crate) fullscreen_active: Rc<Cell<bool>>,
    /// The window's sidebars (M3): presentation hides them and
    /// restores their previous visibility on exit. Shared widgets,
    /// like the header and the toolbar host.
    /// Late-init handles: the sidebars are built after the first
    /// controller (build_sidebar needs it), so build_ui fills these
    /// in once they exist.
    pub(crate) sidebar: Rc<RefCell<Option<gtk4::Box>>>,
    pub(crate) auxiliary_sidebar: Rc<RefCell<Option<gtk4::Box>>>,
    /// Whether each sidebar was visible before presentation (M3).
    pub(crate) presentation_sidebar_was_visible: Rc<Cell<bool>>,
    pub(crate) presentation_aux_was_visible: Rc<Cell<bool>>,
    /// True while the 16 ms poll timer is running (B15). The timer
    /// stops itself when there is no pending work and is re-armed by
    /// `ensure_poll_running` whenever new background work starts.
    pub(crate) poll_active: Rc<Cell<bool>>,
    /// Generation of the document search currently running, or 0 when
    /// none is (B15): a stale response must not clear the flag of a
    /// newer search.
    pub(crate) search_in_flight: Rc<Cell<u64>>,
    /// Path whose per-page sizes are being loaded, or None (B15).
    pub(crate) page_sizes_in_flight: Rc<RefCell<Option<PathBuf>>>,
    /// Last time the render worker was restarted (B3): restarts are
    /// throttled so a page that kills the worker on every render does
    /// not spin a restart loop.
    pub(crate) worker_restarted_at: Rc<RefCell<Option<Instant>>>,
    /// The document view waiting to be persisted, with the time it was
    /// last updated (B24). Writing the session file on every navigation
    /// fsyncs the disk on the hot path; the view is flushed by the poll
    /// loop 500 ms after the last change, or immediately on close.
    pub(crate) pending_view: Rc<RefCell<Option<PendingView>>>,
    /// Generation counter for the search debounce (B23): each toggle
    /// schedules a search 250 ms out, and only the latest one runs.
    pub(crate) search_debounce_generation: Arc<AtomicU64>,
    /// Generation counter for the page-spin debounce (B46): typing a
    /// page number schedules the navigation 300 ms out, and only the
    /// latest value navigates.
    pub(crate) spin_debounce_generation: Arc<AtomicU64>,
    /// True from opening a document until its first page is presented
    /// (or fails): heavy sidebar work (outline, properties,
    /// thumbnails, page sizes) waits for the page the user wants to
    /// check/print instead of competing with it for the Poppler lock.
    pub(crate) first_page_pending: Rc<Cell<bool>>,
    /// True while code (not the user) is positioning the continuous
    /// scroll: the scroll handler must not treat that as the user
    /// scrolling to another page.
    pub(crate) suppress_scroll_sync: Rc<Cell<bool>>,
    /// Generation + flag for the delayed (±2) prefetch: it only runs
    /// ~250 ms after the view settles, and only the latest schedule.
    pub(crate) prefetch_generation: Arc<AtomicU64>,
    pub(crate) prefetch_scheduled: Rc<Cell<bool>>,
    /// Coalesced wheel zoom: target scale accumulated during the
    /// gesture, rendered once when the wheel pauses.
    pub(crate) zoom_pending_target: Rc<RefCell<Option<f64>>>,
    pub(crate) zoom_generation: Arc<AtomicU64>,
    /// Trabalhos de impressão enviados e ainda sem resultado, na
    /// ordem do envio: é assim que o resultado da frente do manual
    /// (ou do salvar como PDF) é reconhecido quando volta.
    pub(crate) print_expectations: Rc<RefCell<std::collections::VecDeque<PrintExpectation>>>,
}

impl ViewerController {
    /// Tab shutdown: unregister this tab from the shared renderer and
    /// printer. The shared workers keep running for the other tabs;
    /// they only stop when the application window closes.
    pub(crate) fn shutdown(&self) {
        self.search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cancel_pending_zoom();
        self.prefetch_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.prefetch_scheduled.set(false);
        self.renderer.unregister_owner(self.id);
        self.printer.unregister_owner(self.id);
    }

    /// True while any background work still needs the poll loop (B15).
    /// Includes queued/rendering/undelivered render work and a dead
    /// worker waiting out its restart throttle, so a late page (even
    /// after the 30 s warning) still gets picked up.
    pub(crate) fn has_pending_work(&self) -> bool {
        self.state.borrow().request_started.is_some()
            || self.search_in_flight.get() != 0
            || self.page_sizes_in_flight.borrow().is_some()
            || self.printer.has_active_job_for(self.id)
            || self.pending_view.borrow().is_some()
            || self.renderer.has_pending_work(self.id)
            || self.prefetch_scheduled.get()
            || (self.state.borrow().path.is_some() && !self.renderer.worker_alive())
    }

    /// Positions the continuous scroll from code (explicit navigation,
    /// fit, layout switch, search match) without the scroll handler
    /// reading it back as user scrolling.
    pub(crate) fn set_scroll_value_programmatic(&self, value: f64) {
        self.suppress_scroll_sync.set(true);
        self.scrolled.vadjustment().set_value(value);
        self.suppress_scroll_sync.set(false);
    }

    /// Coalesced Ctrl+wheel zoom: accumulate the target scale during
    /// the gesture (label follows immediately) and render once, when
    /// the wheel pauses for 120 ms, instead of rendering every
    /// intermediate step.
    pub(crate) fn queue_wheel_zoom(&self, direction: f64) {
        let (page_count, current_scale) = {
            let state = self.state.borrow();
            (state.page_count, state.scale)
        };
        if page_count <= 0 || direction == 0.0 {
            return;
        }
        // Configurações em memória: a roda não relê o disco.
        let step = crate::session::current_zoom_step();
        {
            // Zoom pela roda é zoom manual: sai do modo fit.
            let mut state = self.state.borrow_mut();
            state.zoom_mode = ZoomMode::Manual;
            state.fit_target_scale = None;
        }
        let base = self.zoom_pending_target.borrow().unwrap_or(current_scale);
        let target = crate::viewer_state::sanitize_scale(base + direction.signum() * step);
        *self.zoom_pending_target.borrow_mut() = Some(target);
        self.zoom_button
            .set_label(&format!("{:.0}%", target * 100.0));
        let generation = self
            .zoom_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let weak = self.weak_self.borrow().clone();
        let zoom_generation = self.zoom_generation.clone();
        gtk::glib::timeout_add_local(Duration::from_millis(120), move || {
            if zoom_generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return gtk::glib::ControlFlow::Break;
            }
            if let Some(controller) = weak.upgrade() {
                if let Some(target) = controller.zoom_pending_target.borrow_mut().take() {
                    controller.set_zoom(target);
                }
            }
            gtk::glib::ControlFlow::Break
        });
    }

    pub(crate) fn cancel_pending_zoom(&self) {
        self.zoom_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *self.zoom_pending_target.borrow_mut() = None;
    }

    /// The first page of a freshly opened document was presented (or
    /// failed): release the deferred sidebar work and page-sizes load.
    pub(crate) fn release_first_page(&self) {
        if !self.first_page_pending.replace(false) {
            return;
        }
        if let Some(path) = self.state.borrow().path.clone() {
            if self.state.borrow().page_sizes.is_empty() {
                self.start_page_sizes_load(path);
            }
        }
        self.notify_state_changed();
    }

    fn start_page_sizes_load(&self, path: PathBuf) {
        if self.page_sizes_in_flight.borrow().is_some() {
            return;
        }
        let sender = self.page_sizes_sender.clone();
        let path_for_sizes = path.clone();
        *self.page_sizes_in_flight.borrow_mut() = Some(path);
        let spawned = std::thread::Builder::new()
            .name("gpdfview-page-sizes".into())
            .spawn(move || {
                // Always answer, even on error (empty sizes): the poll
                // loop clears the in-flight flag on any response (B15).
                let sizes = crate::engine::document_page_sizes(&path_for_sizes).unwrap_or_default();
                let _ = sender.send(PageSizesResponse {
                    path: path_for_sizes,
                    sizes,
                });
            });
        if spawned.is_err() {
            *self.page_sizes_in_flight.borrow_mut() = None;
        } else {
            self.ensure_poll_running();
        }
    }

    /// (Re)starts the 16 ms poll timer, if it is not already running
    /// (B15). The timer stops itself on the first tick that finds no
    /// pending work, so an idle tab costs no polling; every site that
    /// starts background work (render, search, print, page sizes)
    /// calls this to wake it back up.
    pub(crate) fn ensure_poll_running(&self) {
        if self.poll_active.get() {
            return;
        }
        self.poll_active.set(true);
        let weak = self.weak_self.borrow().clone();
        gtk::glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(controller) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            controller.poll();
            if controller.has_pending_work() {
                gtk::glib::ControlFlow::Continue
            } else {
                controller.poll_active.set(false);
                gtk::glib::ControlFlow::Break
            }
        });
    }

    /// Queues the current view for persistence (B24): the write itself
    /// happens in the poll loop, 500 ms after the last change, or on
    /// close via `flush_pending_document_view`.
    pub(crate) fn schedule_remember_document_view(
        &self,
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
        layout_mode: &str,
        zoom_mode: &str,
    ) {
        *self.pending_view.borrow_mut() = Some((
            Instant::now(),
            path,
            page_index,
            scale,
            rotation,
            layout_mode.to_string(),
            zoom_mode.to_string(),
        ));
    }

    /// Writes the queued view to the session file now, if any (B24).
    pub(crate) fn flush_pending_document_view(&self) {
        if let Some((_, path, page_index, scale, rotation, layout_mode, zoom_mode)) =
            self.pending_view.borrow_mut().take()
        {
            crate::session::remember_document_view(
                &path,
                page_index,
                scale,
                rotation,
                &layout_mode,
                &zoom_mode,
            );
        }
    }

    pub(crate) fn clear_document_after_close(&self) {
        self.shutdown();
        self.clear_document_state();
        self.show_status("Documento fechado");
    }

    /// Clears every piece of document state (B12): both close paths —
    /// closing the tab and "Fechar documento" from the menu — run this
    /// same code, so they can no longer drift apart (the menu path
    /// used to leave history, generation, search buttons, the page
    /// spin, the title and the page total behind). Workers are NOT
    /// stopped here: the menu path keeps the controller (and its
    /// workers) alive for the next document, while the tab path stops
    /// them in `clear_document_after_close`.
    pub(crate) fn clear_document_state(&self) {
        // B24: persist the last view now — the debounced flush would
        // never run once the controller stops polling.
        self.flush_pending_document_view();
        // Cancel any search/render in flight for this document.
        self.search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cancel_pending_zoom();
        self.prefetch_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.prefetch_scheduled.set(false);
        self.first_page_pending.set(false);
        self.renderer.invalidate(self.id);
        let mut state = self.state.borrow_mut();
        state.path = None;
        state.page_index = 0;
        state.page_count = 0;
        state.page_history.clear();
        state.forward_history.clear();
        state.page_width_points = 0.0;
        state.page_height_points = 0.0;
        state.page_sizes.clear();
        state.cache_fingerprint = None;
        state.search_query.clear();
        state.search_results.clear();
        state.search_highlights.clear();
        state.search_global_index = 0;
        state.search_index = 0;
        state.pending_search_rect = None;
        state.request_started = None;
        state.request_timeout_notified = false;
        state.scale = DEFAULT_ZOOM;
        state.zoom_mode = ZoomMode::FitPage;
        state.fit_target_scale = None;
        state.rotation = 0;
        state.layout_mode = crate::viewer_state::LayoutMode::default();
        state.split_mode = crate::viewer_state::SplitViewMode::Off;
        drop(state);
        // The render cache belongs to the closed document: drop every
        // surface so a reopened file cannot show stale pages (B16).
        self.cache.borrow_mut().clear();
        self.page_metadata.borrow_mut().clear();
        *self.surface.borrow_mut() = None;
        self.set_render_spinner(false);
        self.toolbar_host.set_sensitive(false);
        self.sticky_status_page.set(None);
        self.search_previous_button.set_sensitive(false);
        self.search_next_button.set_sensitive(false);
        self.page_spin.set_sensitive(false);
        self.page_indicator.set_visible_child_name("empty");
        self.previous_button.set_sensitive(false);
        self.next_button.set_sensitive(false);
        self.zoom_button.set_sensitive(false);
        self.print_button.set_sensitive(false);
        self.page_total.set_text("/ 0");
        self.title.set_text("gpdfview");
        self.sync_layout_toggle_label();
        crate::rendering::update_canvas_size(self);
        self.area.queue_draw();
    }

    pub(crate) fn reset_after_close(&self) {
        // The removed controller has already been cleared and its workers stopped.
        self.print_button.set_sensitive(false);
        self.title.set_text("gpdfview");
        self.show_status("Abra um PDF para começar");
    }

    pub(crate) fn set_page_spin_value(&self, value: f64) {
        self.suppress_spin_events.set(true);
        self.page_spin.set_value(value);
        self.suppress_spin_events.set(false);
    }

    pub(crate) fn sync_layout_toggle_label(&self) {
        let label = match self.state.borrow().layout_mode {
            crate::viewer_state::LayoutMode::SinglePage => "Página única",
            crate::viewer_state::LayoutMode::Continuous => "Contínuo",
            crate::viewer_state::LayoutMode::TwoPage => "Duas páginas",
        };
        self.layout_toggle.set_label(label);
    }

    pub(crate) fn handle_key_action(&self, action: KeyAction) {
        handle_key_action(self, action);
        self.notify_state_changed();
    }

    pub(crate) fn show_search(&self) {
        self.search_bar.set_visible(true);
        self.search_host.set_visible(true);
        self.search_entry.grab_focus();
        self.search_entry.select_region(0, -1);
    }

    pub(crate) fn hide_search(&self) {
        self.search_bar.set_visible(false);
        self.search_host.set_visible(false);
    }

    pub(crate) fn refresh_search_highlights(&self) {
        let index = {
            let state = self.state.borrow();
            if state.search_results.is_empty() {
                return;
            }
            state.search_global_index
        };
        self.focus_global_search_result(index);
    }

    pub(crate) fn go_page_back(&self) {
        crate::navigation::go_page_back(self);
        self.notify_state_changed();
    }

    pub(crate) fn go_page_forward(&self) {
        crate::navigation::go_page_forward(self);
        self.notify_state_changed();
    }

    pub(crate) fn toggle_presentation_mode(&self) {
        toggle_presentation_mode(self);
    }

    pub(crate) fn subscribe_state_changes<F>(&self, hook: F)
    where
        F: Fn() + 'static,
    {
        self.state_change_hooks.borrow_mut().push(Rc::new(hook));
    }

    pub(crate) fn subscribe_shortcut_settings_changes<F>(&self, hook: F)
    where
        F: Fn(&HashMap<String, String>) + 'static,
    {
        self.shortcut_settings_hooks
            .borrow_mut()
            .push(Rc::new(hook));
    }

    pub(crate) fn notify_shortcut_settings_changed(&self, shortcuts: &HashMap<String, String>) {
        // B18: snapshot the hooks before calling them — a hook may
        // subscribe another hook, which would panic on the borrow.
        let hooks = self.shortcut_settings_hooks.borrow().clone();
        for hook in &hooks {
            hook(shortcuts);
        }
    }

    pub(crate) fn apply_app_settings(&self, settings: &crate::session::AppSettings) {
        apply_theme(&settings.theme);
        // Todas as abas, não só a ativa: as outras ficavam com
        // sincronização de painéis e atalhos velhos (A12).
        let controllers = self
            .tab_manager
            .upgrade()
            .map(|manager| manager.borrow().all_controllers())
            .filter(|controllers| !controllers.is_empty());
        match controllers {
            Some(controllers) => {
                for controller in controllers {
                    controller
                        .state
                        .borrow_mut()
                        .apply_runtime_settings(settings);
                    controller.notify_shortcut_settings_changed(&settings.shortcuts);
                    controller.notify_state_changed();
                }
            }
            None => {
                self.state.borrow_mut().apply_runtime_settings(settings);
                self.notify_shortcut_settings_changed(&settings.shortcuts);
                self.notify_state_changed();
            }
        }
    }

    /// Mensagem útil na barra de status: fica até o usuário sair da
    /// página (a rotina de apresentação não a apaga).
    pub(crate) fn show_status(&self, message: &str) {
        self.sticky_status_page
            .set(Some(self.state.borrow().page_index));
        self.status.set_text(message);
    }

    /// Mensagem de rotina (página apresentada, carregando): só
    /// aparece se não houver mensagem útil da página atual.
    pub(crate) fn show_routine_status(&self, message: &str) {
        if self.sticky_status_page.get() == Some(self.state.borrow().page_index) {
            return;
        }
        self.status.set_text(message);
    }

    /// Feedback passageiro visível mesmo em tela cheia/apresentação
    /// e sem documento (a barra de status some nos dois casos).
    pub(crate) fn show_toast(&self, message: &str) {
        self.toast_overlay.add_toast(adw::Toast::new(message));
    }

    /// Erro sério em diálogo, em português: abrir/imprimir que falha
    /// nunca é só uma linha de status que pode estar invisível.
    pub(crate) fn show_error_dialog(&self, heading: &str, body: &str) {
        crate::dialogs::show_error_dialog(&self.window, heading, body);
    }

    pub(crate) fn set_render_spinner(&self, waiting: bool) {
        if waiting {
            self.status_spinner.set_visible(true);
            self.status_spinner.start();
        } else {
            self.status_spinner.stop();
            self.status_spinner.set_visible(false);
        }
    }

    pub(crate) fn notify_state_changed(&self) {
        // B18: snapshot the hooks before calling them — a hook may
        // subscribe another hook, which would panic on the borrow.
        let hooks = self.state_change_hooks.borrow().clone();
        for hook in &hooks {
            hook();
        }
    }

    pub(crate) fn open_document(&self, path: PathBuf) {
        // B10: validate the content before recording anything — the
        // old code wrote the recents/last-document entries first and
        // only failed later, in the render worker, with a generic
        // message. Encrypted PDFs get a clear message instead of a
        // cryptic render error (B2/F1 proper support is separate work).
        if let Err(error) = crate::engine::validate_pdf_content(&path) {
            // Erro de abertura é diálogo, nunca status invisível:
            // sem aba, a barra de status deste controlador nem está
            // na janela.
            self.show_error_dialog("Não foi possível abrir o PDF", &error);
            return;
        }
        self.open_document_validated(path);
    }

    /// Opens a document that was already validated (by
    /// `open_document_in_new_tab`, which validates before creating the
    /// tab so a bad file leaves no empty tab behind).
    pub(crate) fn open_document_validated(&self, path: PathBuf) {
        remember_last_document(&path);
        self.search_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        remember_recent_document(&path);
        self.page_spin.set_sensitive(false);
        self.previous_button.set_sensitive(false);
        self.next_button.set_sensitive(false);
        self.zoom_button.set_sensitive(false);
        self.page_indicator.set_visible_child_name("page");
        self.page_total.set_text("/ …");
        self.zoom_button.set_label("—");
        self.print_button.set_sensitive(true);
        // A aba é criada antes de o documento abrir: o hook de aba
        // ativa viu "sem documento" e desabilitou a toolbar.
        self.toolbar_host.set_sensitive(true);
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Documento PDF");
        self.title.set_text(filename);

        {
            // Configurações em memória, sem reler o disco.
            let (default_layout, split_sync) =
                crate::session::with_current_app_settings(|settings| {
                    (settings.default_layout.clone(), settings.split_sync)
                });
            let mut state = self.state.borrow_mut();
            state.path = Some(path.clone());
            state.page_index = 0;
            state.page_count = 0;
            state.page_history.clear();
            state.forward_history.clear();
            state.page_width_points = 0.0;
            state.page_height_points = 0.0;
            state.scale = DEFAULT_ZOOM;
            // Padrão de abertura: página inteira ajustada, sem corte.
            // A escala exata é calculada quando a primeira página é
            // apresentada (dimensões + área visível conhecidas) e o
            // reajuste acontece antes de liberar as barras laterais.
            state.zoom_mode = ZoomMode::FitPage;
            state.fit_target_scale = None;
            state.rotation = 0;
            state.layout_mode = crate::viewer_state::LayoutMode::from_str(&default_layout);
            state.split_sync = split_sync;
            state.search_query.clear();
            state.search_results.clear();
            state.search_global_index = 0;
            state.search_highlights.clear();
            self.search_previous_button.set_sensitive(false);
            self.search_next_button.set_sensitive(false);
            state.search_index = 0;
            state.pending_search_rect = None;
            if let Some(saved) = load_document_view(&path) {
                // Lembrando por documento: página, layout, rotação e
                // modo de zoom. Em modo fit, a escala salva é só o
                // ponto de partida; a apresentação reajusta para o
                // tamanho atual da janela.
                state.page_index = saved.page_index.max(0);
                state.scale = crate::viewer_state::sanitize_scale(saved.scale);
                state.zoom_mode = ZoomMode::from_str(&saved.zoom_mode);
                state.rotation = crate::viewer_state::normalize_rotation(saved.rotation);
                state.layout_mode = crate::viewer_state::LayoutMode::from_str(&saved.layout_mode);
            }
        }
        self.sync_layout_toggle_label();
        self.sticky_status_page.set(None);
        self.show_routine_status("Carregando a primeira página…");
        self.set_render_spinner(true);
        self.cancel_pending_zoom();
        self.prefetch_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.prefetch_scheduled.set(false);
        // A fresh document means fresh geometry and a fresh cache identity.
        self.state.borrow_mut().page_sizes.clear();
        self.state.borrow_mut().cache_fingerprint = None;
        self.state.borrow_mut().request_timeout_notified = false;
        // Shared workers, per-tab owner routing.
        self.renderer.register_owner(self.id);
        self.printer.register_owner(self.id);
        // First page first: enqueue it before notifying the sidebars,
        // and hold outline/properties/thumbnails/page-sizes until it
        // is presented (`release_first_page`). Opening, checking and
        // printing must not wait behind sidebar parses.
        self.first_page_pending.set(true);
        let (page_index, scale, rotation) = {
            let state = self.state.borrow();
            (state.page_index, state.scale, state.rotation)
        };
        self.set_page_spin_value(f64::from(page_index + 1));
        self.request_render(path, page_index, scale, rotation);
        self.notify_state_changed();
        // Keyboard shortcuts live on the drawing area: give it focus so
        // PageDown, +/- and the other keys work right after opening.
        self.area.grab_focus();
    }

    pub(crate) fn navigate_to(&self, page_index: i32) {
        self.cancel_pending_zoom();
        navigate_to(self, page_index);
        self.notify_state_changed();
    }

    pub(crate) fn change_zoom(&self, delta: f64) {
        self.cancel_pending_zoom();
        change_zoom(self, delta);
        self.notify_state_changed();
    }

    pub(crate) fn set_zoom(&self, scale: f64) {
        self.cancel_pending_zoom();
        crate::navigation::set_zoom(self, scale);
        self.notify_state_changed();
    }

    pub(crate) fn rotate_page(&self, delta: i32) {
        self.cancel_pending_zoom();
        rotate_page(self, delta);
        self.notify_state_changed();
    }

    /// Switches the display mode (single / continuous / two-page) with a
    /// real visible effect: canvas size, renders of the visible pages and
    /// the toggle label are all updated (B7, B49).
    pub(crate) fn set_layout_mode(&self, mode: crate::viewer_state::LayoutMode) {
        crate::rendering::apply_layout_mode(self, mode);
        // Em modo fit, o layout novo pode pedir outra escala
        // (duas páginas dividem a largura).
        crate::navigation::refit_if_needed(self);
        self.notify_state_changed();
    }

    /// Turns split view on or off. Passing the mode that is already active
    /// closes the split (real toggle, B9); activating a split renders the
    /// secondary page so the panel is never blank.
    pub(crate) fn set_split_view(&self, mode: crate::viewer_state::SplitViewMode) {
        crate::rendering::apply_split_view(self, mode);
        crate::navigation::refit_if_needed(self);
        self.notify_state_changed();
    }

    pub(crate) fn close_split_view(&self) {
        crate::rendering::close_split_view(self);
        crate::navigation::refit_if_needed(self);
        self.notify_state_changed();
    }

    pub(crate) fn set_split_sync(&self, sync: bool) {
        crate::rendering::set_split_sync(self, sync);
        self.notify_state_changed();
    }

    pub(crate) fn fit_width(&self) {
        self.cancel_pending_zoom();
        fit_width(self);
        self.notify_state_changed();
    }

    pub(crate) fn fit_page(&self) {
        self.cancel_pending_zoom();
        fit_page(self);
        self.notify_state_changed();
    }

    pub(crate) fn request_render(&self, path: PathBuf, page_index: i32, scale: f64, rotation: i32) {
        request_render(self, path, page_index, scale, rotation);
    }

    pub(crate) fn present_page(&self, page: RenderedPage) {
        present_page(self, page);
        self.notify_state_changed();
    }

    pub(crate) fn schedule_prefetch(
        &self,
        path: PathBuf,
        page_index: i32,
        page_count: i32,
        scale: f64,
        generation: u64,
        rotation: i32,
    ) {
        schedule_prefetch(
            self, path, page_index, page_count, scale, generation, rotation,
        );
    }

    pub(crate) fn show_document_properties(&self) {
        let Some(path) = self.state.borrow().path.clone() else {
            self.show_toast("Abra um PDF antes de consultar suas propriedades.");
            return;
        };

        self.show_routine_status("Lendo propriedades do PDF…");
        let (sender, receiver) = mpsc::channel();
        if thread::Builder::new()
            .name("gpdfview-document-properties-dialog".into())
            .spawn(move || {
                let _ = sender.send(crate::engine::document_properties(&path));
            })
            .is_err()
        {
            self.show_error_dialog(
                "Propriedades do documento",
                "Não foi possível iniciar a leitura das propriedades.",
            );
            return;
        }

        let weak_window = self.window.downgrade();
        gtk::glib::timeout_add_local(Duration::from_millis(20), move || {
            match receiver.try_recv() {
                Ok(Ok(properties)) => {
                    if let Some(window) = weak_window.upgrade() {
                        let dialog = build_document_properties_dialog(&window, &properties);
                        dialog.present();
                    }
                    gtk::glib::ControlFlow::Break
                }
                Ok(Err(error)) => {
                    if let Some(window) = weak_window.upgrade() {
                        crate::dialogs::show_error_dialog(
                            &window,
                            "Propriedades do documento",
                            &format!("Não foi possível ler as propriedades: {error}"),
                        );
                    }
                    gtk::glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(window) = weak_window.upgrade() {
                        crate::dialogs::show_error_dialog(
                            &window,
                            "Propriedades do documento",
                            "A leitura das propriedades foi interrompida antes de terminar.",
                        );
                    }
                    gtk::glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            }
        });
    }

    pub(crate) fn submit_print(&self) {
        // Sem documento aberto não há o que imprimir.
        if self.state.borrow().path.is_none() {
            // Sem documento: feedback claro e visível (Ctrl+P no
            // estado vazio não pode ser um nada silencioso).
            self.show_toast("Abra um PDF antes de imprimir.");
            self.show_status("Abra um PDF antes de imprimir.");
            return;
        }
        if let Some(controller) = self.weak_self.borrow().upgrade() {
            crate::print_dialog::show_print_options_dialog(&controller);
        }
    }

    /// Envia um trabalho ao serviço de impressão e registra o que
    /// esperar do resultado (passada do manual, salvar como PDF ou
    /// impressão comum). Enquanto houver trabalho, o botão da
    /// impressora vira o botão de cancelar de verdade.
    pub(crate) fn submit_print_job(
        &self,
        options: PrintOptions,
        expectation: PrintExpectation,
    ) -> Result<(), String> {
        let Some(path) = self.state.borrow().path.clone() else {
            return Err("Abra um PDF antes de imprimir.".to_string());
        };
        let status = print_sending_status(&options);
        self.printer.submit_for_owner(self.id, path, options)?;
        // O resultado só é coletado pelo poll na thread da
        // interface, então registrar depois do envio é seguro:
        // nenhum resultado pode ser tratado antes desta linha.
        self.print_expectations.borrow_mut().push_back(expectation);
        self.print_button.set_icon_name("process-stop-symbolic");
        self.print_button
            .set_tooltip_text(Some("Cancelar a impressão em andamento"));
        self.print_button.set_sensitive(true);
        self.set_render_spinner(true);
        self.show_status(&status);
        // B15: the poll loop must run while the job is active so
        // its completion is picked up.
        self.ensure_poll_running();
        Ok(())
    }

    /// Cancela o trabalho de impressão em andamento, se houver:
    /// para a renderização/envio local e, se o trabalho já entrou
    /// na fila do CUPS, cancela lá também pelo identificador.
    pub(crate) fn cancel_print(&self) {
        if self.printer.cancel_current() {
            self.show_status("Cancelando a impressão…");
        } else {
            self.show_toast("Nenhuma impressão em andamento.");
        }
    }

    /// Restaura o botão de imprimir quando não resta trabalho
    /// ativo. Com outro trabalho ainda na fila, o botão continua
    /// sendo o de cancelar — o ícone não mente sobre o estado.
    pub(crate) fn finish_print_job(&self) {
        if self.printer.has_active_job() {
            return;
        }
        self.set_render_spinner(false);
        self.print_button.set_icon_name("printer-symbolic");
        self.print_button
            .set_tooltip_text(Some("Enviar o PDF atual para a impressora"));
        self.print_button
            .set_sensitive(self.state.borrow().path.is_some());
    }

    pub(crate) fn show_error(&self, error: RenderError) {
        if error.generation == self.state.borrow().generation {
            {
                let mut state = self.state.borrow_mut();
                state.request_started = None;
                state.request_timeout_notified = false;
            }
            self.release_first_page();
            if self.state.borrow().page_count <= 0 {
                self.page_indicator.set_visible_child_name("empty");
                self.page_spin.set_sensitive(false);
                self.page_total.set_text("/ 0");
            }
            self.set_render_spinner(false);
            let message = format!("Não foi possível exibir a página: {}", error.message);
            if self.state.borrow().page_count <= 0 {
                // Nem a primeira página abriu: erro sério, em diálogo.
                self.show_error_dialog("Não foi possível abrir o PDF", &message);
            } else {
                self.show_toast(&message);
            }
            self.show_status(&message);
        }
    }

    pub(crate) fn poll(&self) {
        poll(self);
    }

    pub(crate) fn search_current_page(&self) {
        search_current_page(self);
        self.notify_state_changed();
    }

    pub(crate) fn search_current_page_debounced(&self) {
        let generation = self
            .search_debounce_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let weak = self.weak_self.borrow().clone();
        let debounce_generation = self.search_debounce_generation.clone();
        gtk::glib::timeout_add_local(Duration::from_millis(250), move || {
            if debounce_generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return gtk::glib::ControlFlow::Break;
            }
            if let Some(controller) = weak.upgrade() {
                controller.search_current_page();
            }
            gtk::glib::ControlFlow::Break
        });
    }

    pub(crate) fn navigate_to_page_debounced(&self, target_page: i32) {
        let generation = self
            .spin_debounce_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let weak = self.weak_self.borrow().clone();
        let debounce_generation = self.spin_debounce_generation.clone();
        gtk::glib::timeout_add_local(Duration::from_millis(300), move || {
            if debounce_generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return gtk::glib::ControlFlow::Break;
            }
            if let Some(controller) = weak.upgrade() {
                if target_page != controller.state.borrow().page_index {
                    controller.navigate_to(target_page);
                }
                controller.notify_state_changed();
            }
            gtk::glib::ControlFlow::Break
        });
    }

    pub(crate) fn focus_global_search_result(&self, index: usize) {
        let (
            target_page,
            target_rect,
            page_highlights,
            page_match_index,
            total,
            current_page,
            page_height_points,
            scale,
        ) = {
            let state = self.state.borrow();
            let total = state.search_results.len();
            if total == 0 {
                self.show_status("Nenhuma ocorrência encontrada neste documento.");
                return;
            }
            let normalized_index = index % total;
            let selected = state.search_results[normalized_index].clone();
            let page_highlights = state
                .search_results
                .iter()
                .filter(|entry| entry.page_index == selected.page_index)
                .map(|entry| entry.rect)
                .collect::<Vec<_>>();
            let (page_highlights, page_match_index) = if state.search_highlight_all {
                let selected_index = page_highlights
                    .iter()
                    .position(|rect| *rect == selected.rect)
                    .unwrap_or(0);
                (page_highlights, selected_index)
            } else {
                (vec![selected.rect], 0)
            };
            (
                selected.page_index,
                selected.rect,
                page_highlights,
                page_match_index,
                total,
                state.page_index,
                state.page_height_points,
                state.scale,
            )
        };

        if current_page != target_page {
            self.navigate_to(target_page);
        }
        // A página alvo pode já ter sido apresentada de forma síncrona
        // (veio do cache): nesse caso nenhuma apresentação futura vai
        // consumir um retângulo pendente, então a rolagem até a
        // ocorrência acontece agora. Só fica pendente quando uma
        // renderização está de fato em andamento.
        let render_in_flight =
            current_page != target_page && self.state.borrow().request_started.is_some();
        {
            let mut state = self.state.borrow_mut();
            state.search_global_index = index % total;
            state.search_highlights = page_highlights;
            state.search_index = page_match_index;
            state.pending_search_rect = render_in_flight.then_some((target_page, target_rect));
        }
        if !render_in_flight {
            // Altura/escala frescas: a navegação pelo cache pode ter
            // atualizado as duas (metadados da página alvo, reajuste).
            let (page_height_points, scale) = if current_page == target_page {
                (page_height_points, scale)
            } else {
                let state = self.state.borrow();
                (state.page_height_points, state.scale)
            };
            self.scroll_to_search_match(target_page, target_rect, page_height_points, scale);
        }

        let state = self.state.borrow();
        self.show_status(&format!(
            "Ocorrência {} de {} no documento (página {}).",
            state.search_global_index + 1,
            total,
            target_page + 1,
        ));
        self.area.queue_draw();
        self.notify_state_changed();
    }

    pub(crate) fn scroll_to_search_match(
        &self,
        page_index: i32,
        rect: (f64, f64, f64, f64),
        page_height_points: f64,
        scale: f64,
    ) {
        // No modo contínuo o canvas empilha todas as páginas: a
        // posição da ocorrência é o topo da página dela mais o
        // deslocamento dentro da página. Sem o topo, a rolagem ia
        // para perto do início do documento (página 1 em branco no
        // canvas, indicador e miniatura na página da ocorrência).
        let page_top = {
            let state = self.state.borrow();
            if state.layout_mode == crate::viewer_state::LayoutMode::Continuous
                && state.split_mode == crate::viewer_state::SplitViewMode::Off
            {
                crate::layout::continuous_page_top_for_sizes(
                    page_index,
                    &state.page_sizes,
                    page_height_points,
                    state.page_count,
                    scale,
                    state.rotation,
                )
            } else {
                0.0
            }
        };
        let target = search_scroll_target(rect, page_height_points, scale, page_top);
        let adjustment = self.scrolled.vadjustment();
        let lower = adjustment.lower();
        let max_value = (adjustment.upper() - adjustment.page_size()).max(lower);
        self.set_scroll_value_programmatic((target - 64.0).clamp(lower, max_value));
        // A rolagem programática não passa pelo handler de rolagem do
        // usuário: pedir as páginas que ficaram visíveis, senão as
        // vizinhas da ocorrência ficam como placeholder em branco.
        request_visible_continuous_pages(self);
    }

    pub(crate) fn search_next_match(&self) {
        let total = self.state.borrow().search_results.len();
        if total == 0 {
            self.show_status("Nenhuma ocorrência encontrada neste documento.");
            return;
        }
        let next_index = {
            let state = self.state.borrow();
            crate::viewer_state::next_search_index(state.search_global_index, total, 1)
        };
        self.focus_global_search_result(next_index);
    }

    pub(crate) fn search_previous_match(&self) {
        let total = self.state.borrow().search_results.len();
        if total == 0 {
            self.show_status("Nenhuma ocorrência encontrada neste documento.");
            return;
        }
        let previous_index = {
            let state = self.state.borrow();
            crate::viewer_state::next_search_index(state.search_global_index, total, -1)
        };
        self.focus_global_search_result(previous_index);
    }
}

/// Posição vertical (px) do topo da ocorrência no canvas.
/// `page_top` é o topo da página da ocorrência no modo contínuo
/// (0 nos demais modos, onde o canvas mostra uma página por vez).
fn search_scroll_target(
    rect: (f64, f64, f64, f64),
    page_height_points: f64,
    scale: f64,
    page_top: f64,
) -> f64 {
    let y_top_points = page_height_points - rect.1.max(rect.3);
    page_top + (y_top_points * scale).max(0.0)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn recent_documents_are_kept_unique_and_recent_first() {
        let paths = vec![
            PathBuf::from("/tmp/alpha.pdf"),
            PathBuf::from("/tmp/beta.pdf"),
            PathBuf::from("/tmp/alpha.pdf"),
            PathBuf::from("/tmp/gamma.pdf"),
        ];
        assert_eq!(
            normalize_recent_paths(paths),
            vec![
                PathBuf::from("/tmp/alpha.pdf"),
                PathBuf::from("/tmp/beta.pdf"),
                PathBuf::from("/tmp/gamma.pdf"),
            ]
        );
    }

    #[test]
    fn key_shortcuts_map_to_navigation_and_zoom_actions() {
        assert_eq!(resolve_key_action("PageDown", 0), Some(KeyAction::NextPage));
        assert_eq!(
            resolve_key_action("PageUp", 0),
            Some(KeyAction::PreviousPage)
        );
        assert_eq!(resolve_key_action("plus", 0), Some(KeyAction::ZoomIn));
        assert_eq!(resolve_key_action("minus", 0), Some(KeyAction::ZoomOut));
        assert_eq!(resolve_key_action("f", 0), Some(KeyAction::FitWidth));
        assert_eq!(
            resolve_key_action("F11", 0),
            Some(KeyAction::ToggleFullscreen)
        );
        assert_eq!(
            resolve_key_action("F5", 0),
            Some(KeyAction::TogglePresentation)
        );
        assert_eq!(
            resolve_key_action("f", gtk::gdk::ModifierType::CONTROL_MASK.bits()),
            Some(KeyAction::FocusSearch)
        );
        assert_eq!(
            resolve_key_action("o", gtk::gdk::ModifierType::CONTROL_MASK.bits()),
            Some(KeyAction::OpenFile)
        );
    }

    #[test]
    fn render_request_state_clamps_scale_and_normalizes_rotation() {
        let mut state = ViewerState {
            page_count: 10,
            page_index: 1,
            scale: 0.05,
            rotation: 270,
            ..ViewerState::default()
        };
        let result = apply_render_request(
            &mut state,
            Some(PathBuf::from("/tmp/example.pdf")),
            8,
            5.2,
            450,
        );
        assert_eq!(
            result,
            Some((PathBuf::from("/tmp/example.pdf"), 8, 4.0, 90))
        );
        assert_eq!(state.page_index, 8);
        assert_eq!(state.scale, 4.0);
        assert_eq!(state.rotation, 90);
    }

    #[test]
    fn last_directory_persists_for_the_current_user() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-last-dir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("home");
        let documents = home.join("Documents");
        let _ = fs::create_dir_all(&documents);
        remember_last_directory_for_home(&home, &documents);
        assert_eq!(last_directory_for_home(&home), Some(documents));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn newest_valid_recent_document_is_restored_first() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-resume-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&base);
        let newest = base.join("newest.pdf");
        let older = base.join("older.pdf");
        fs::write(&newest, b"pdf").expect("newest pdf file should be created");
        fs::write(&older, b"pdf").expect("older pdf file should be created");
        assert_eq!(
            newest_valid_recent_document(&[newest.clone(), older.clone()]),
            Some(newest)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn selected_pdf_files_are_extracted_from_a_list_model() {
        let files = gio::ListStore::new::<gio::File>();
        files.append(&gio::File::for_path("/tmp/alpha.pdf"));
        files.append(&gio::File::for_path("/tmp/beta.txt"));
        files.append(&gio::File::for_path("/tmp/gamma.pdf"));
        assert_eq!(
            selected_pdf_paths_from_store(&files),
            vec![
                PathBuf::from("/tmp/alpha.pdf"),
                PathBuf::from("/tmp/gamma.pdf")
            ]
        );
    }

    #[test]
    fn cairo_search_highlights_invert_y_coordinates() {
        assert_eq!(
            cairo_search_highlight_rects(100.0, 1.0, &[(10.0, 20.0, 50.0, 30.0)]),
            vec![(10.0, 70.0, 50.0, 80.0)]
        );
    }

    #[test]
    fn page_dimensions_swap_for_90_degree_rotation() {
        assert_eq!(rotated_page_dimensions(612.0, 792.0, 90), (792.0, 612.0));
        assert_eq!(rotated_page_dimensions(612.0, 792.0, 270), (792.0, 612.0));
        assert_eq!(rotated_page_dimensions(612.0, 792.0, 180), (612.0, 792.0));
    }

    #[test]
    fn search_scroll_target_converts_from_pdf_to_cairo_space() {
        assert_eq!(
            super::search_scroll_target((10.0, 20.0, 50.0, 30.0), 100.0, 1.0, 0.0),
            70.0
        );
    }

    #[test]
    fn search_scroll_target_includes_continuous_page_top() {
        // Regressão: no modo contínuo, buscar a partir da página 6
        // rolava só o deslocamento dentro da página e o canvas ia
        // para o início do documento. O alvo tem que somar o topo
        // da página da ocorrência no canvas empilhado.
        let sizes = [(612.0, 792.0); 10];
        let page_top = crate::layout::continuous_page_top_for_sizes(5, &sizes, 792.0, 10, 0.5, 0);
        // Ocorrência no cabeçalho da página 6 (topo dela, em pontos).
        let target = super::search_scroll_target((60.0, 750.0, 120.0, 760.0), 792.0, 0.5, page_top);
        assert_eq!(target, page_top + 16.0);
        assert!(target > page_top);
    }

    #[test]
    fn ctrl_scroll_zoom_steps_in_the_expected_direction() {
        use gtk4::gdk::ModifierType;
        assert_eq!(
            crate::navigation::scroll_zoom_step(-1.0, ModifierType::CONTROL_MASK),
            0.1
        );
        assert_eq!(
            crate::navigation::scroll_zoom_step(1.0, ModifierType::CONTROL_MASK),
            -0.1
        );
        assert_eq!(
            crate::navigation::scroll_zoom_step(-1.0, ModifierType::SHIFT_MASK),
            0.0
        );
    }

    #[test]
    fn window_geometry_persists_between_sessions() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-window-size-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("home");
        let _ = fs::create_dir_all(&home);
        remember_window_geometry_for_home(&home, 1200, 780);
        assert_eq!(last_window_geometry_for_home(&home), Some((1200, 780)));
        let _ = fs::remove_dir_all(&base);
    }
}

pub(crate) fn build_ui(app: &adw::Application) -> Option<Rc<ViewerController>> {
    crate::window::build_ui(app)
}

pub(crate) fn create_document_controller(
    params: DocumentControllerParams<'_>,
) -> Rc<ViewerController> {
    crate::window::create_document_controller(params)
}

pub fn run() {
    let app = adw::Application::builder()
        .application_id("io.github.eltonfabricio10.gpdfview")
        .build();
    app.connect_startup(|_| {
        crate::session::with_current_app_settings(|settings| apply_theme(&settings.theme))
    });
    app.set_flags(gio::ApplicationFlags::HANDLES_OPEN);
    let controller_slot = Rc::new(RefCell::new(None::<Rc<ViewerController>>));
    let activate_slot = Rc::clone(&controller_slot);
    app.connect_activate(move |app| {
        if activate_slot.borrow().is_none() {
            if let Some(controller) = build_ui(app) {
                *activate_slot.borrow_mut() = Some(controller);
            }
        } else if let Some(window) = app.active_window() {
            window.present();
        }
    });
    app.connect_open(move |app, files, _hint| {
        if controller_slot.borrow().is_none() {
            if let Some(controller) = build_ui(app) {
                *controller_slot.borrow_mut() = Some(controller);
            }
        }
        let Some(controller) = controller_slot.borrow().clone() else {
            return;
        };
        let Some(tab_manager) = controller.tab_manager.upgrade() else {
            controller.show_error_dialog(
                "Não foi possível abrir o PDF",
                "O gerenciador de abas não está disponível.",
            );
            return;
        };
        // Erros de abertura pela linha de comando/gerenciador de
        // arquivos são diálogo visível — antes iam para uma barra de
        // status que, sem aba, nem está na janela (tela branca).
        let mut open_errors: Vec<String> = Vec::new();
        for file in files {
            let Some(path) = file.path() else {
                open_errors.push("Somente arquivos PDF locais são aceitos.".to_string());
                continue;
            };
            if !path
                .extension()
                .is_some_and(|extension| extension.as_encoded_bytes().eq_ignore_ascii_case(b"pdf"))
            {
                open_errors.push(format!(
                    "Somente arquivos PDF são aceitos: {}",
                    path.display()
                ));
                continue;
            }
            if tab_manager.borrow().has_open_path(&path) {
                controller.show_toast("O documento já está aberto.");
                continue;
            }
            if let Err(error) = crate::document_actions::open_document_in_new_tab(
                &OpenDocumentContext {
                    renderer: controller.renderer.clone(),
                    printer: controller.printer.clone(),
                    app: controller.app.clone(),
                    window: controller.window.clone(),
                    tab_manager: tab_manager.clone(),
                    title_label: controller.title.clone(),
                    print_button: controller.print_button.clone(),
                    toolbar_host: controller.toolbar_host.clone(),
                    search_host: controller.search_host.clone(),
                    menu_bar: controller.menu_bar.clone(),
                    header: controller.header.clone(),
                    fullscreen_active: controller.fullscreen_active.clone(),
                    sidebar: controller.sidebar.clone(),
                    auxiliary_sidebar: controller.auxiliary_sidebar.clone(),
                    presentation_sidebar_was_visible: controller
                        .presentation_sidebar_was_visible
                        .clone(),
                    presentation_aux_was_visible: controller.presentation_aux_was_visible.clone(),
                    presentation_active: controller.presentation_active.clone(),
                    presentation_was_fullscreen: controller.presentation_was_fullscreen.clone(),
                    toast_overlay: controller.toast_overlay.clone(),
                },
                path.clone(),
            ) {
                open_errors.push(format!("{}: {error}", path.display()));
            }
        }
        if !open_errors.is_empty() {
            controller.show_error_dialog("Não foi possível abrir o PDF", &open_errors.join("\n"));
        }
    });
    app.run();
}

pub(crate) fn apply_theme(theme: &str) {
    let scheme = match theme {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
}

pub(crate) fn new_worker_pair() -> Result<(Rc<PdfRenderer>, Rc<PrintService>), String> {
    let renderer = PdfRenderer::new()
        .map(Rc::new)
        .map_err(|error| format!("Não foi possível iniciar o renderizador de PDF: {error}"))?;
    let printer = PrintService::new()
        .map(Rc::new)
        .map_err(|error| format!("Não foi possível iniciar o serviço de impressão: {error}"))?;
    Ok((renderer, printer))
}

#[cfg(test)]
fn selected_pdf_paths_from_store(store: &gio::ListStore) -> Vec<PathBuf> {
    let mut selected = Vec::new();
    for index in 0..store.n_items() {
        let Some(item) = store.item(index) else {
            continue;
        };
        let Ok(file) = item.downcast::<gio::File>() else {
            continue;
        };
        let Some(path) = file.path() else {
            continue;
        };
        let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
            continue;
        };
        if ext.eq_ignore_ascii_case("pdf") {
            selected.push(path);
        }
    }
    selected
}
