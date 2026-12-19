use gtk4::glib::ControlFlow;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::app::ViewerController;
use crate::cache::LruCache;
use crate::document_actions::OpenDocumentContext;
use crate::document_tabs::DocumentTabManager;
use crate::session::{
    is_favorite_document, load_document_bookmarks, load_favorite_documents, load_recent_documents,
    remove_bookmark_page, toggle_favorite_document,
};
use crate::viewer_state::RenderKey;

const THUMBNAIL_CACHE_BYTES: usize = 24 * 1024 * 1024;
const THUMBNAIL_FRAME_WIDTH: i32 = 112;
const THUMBNAIL_FRAME_HEIGHT: i32 = 156;
const MAX_THUMBNAIL_WORKERS: usize = 3;
const THUMBNAIL_WINDOW_SIZE: i32 = 9;

#[derive(Default)]
struct ThumbnailWindowState {
    start: Cell<i32>,
    path: RefCell<Option<PathBuf>>,
    rotation: Cell<i32>,
    /// Set by the window-shift buttons: the next repopulation keeps the
    /// explicitly chosen window instead of recentering on the current page.
    /// Consumed (cleared) by the first repopulation that sees it.
    suppress_recenter_once: Cell<bool>,
}

/// Pure window arithmetic, so the sticky-window rule can be unit-tested:
/// the window only moves when the current page falls outside it, when the
/// document or its rotation changes, or when the user explicitly moved it
/// (suppress_recenter).
fn thumbnail_window_start(
    current_start: i32,
    current_page: i32,
    page_count: i32,
    path_changed: bool,
    rotation_changed: bool,
    suppress_recenter: bool,
) -> i32 {
    if page_count <= 0 {
        return 0;
    }
    let max_start = (page_count - 1).max(0);
    let start = if path_changed || rotation_changed {
        current_page
    } else if suppress_recenter {
        current_start
    } else if current_page < current_start || current_page >= current_start + THUMBNAIL_WINDOW_SIZE
    {
        current_page
    } else {
        current_start
    };
    start.clamp(0, max_start)
}

/// (path, file fingerprint) the thumbnail cache was built from.
type ThumbnailFingerprint = (PathBuf, (u128, u64));

#[derive(Clone)]
struct ThumbnailContext {
    cache: Rc<RefCell<LruCache<RenderKey, gtk4::cairo::ImageSurface>>>,
    generation: Arc<AtomicU64>,
    workers: Arc<ThumbnailWorkerPool>,
    window_state: Rc<ThumbnailWindowState>,
    previous_button: gtk4::Button,
    next_button: gtk4::Button,
    last_sizing: Rc<Cell<Option<ThumbnailSizing>>>,
    last_current_page: Rc<Cell<i32>>,
    scroll_generation: Rc<Cell<u64>>,
    /// Start of the window the FlowBox was last built with. The stored
    /// window start (`window_state.start`) is updated by
    /// `shift_thumbnail_window` BEFORE repopulating, so comparing the
    /// computed start against it is always false and the buttons never
    /// rebuild (B32). Comparing against the built window detects both an
    /// explicit shift and a recenter when the page leaves the window.
    last_window_start: Rc<Cell<i32>>,
    /// (path, fingerprint) the thumbnail cache was built from: a file
    /// regenerated on disk must not keep showing old thumbnails.
    last_fingerprint: Rc<RefCell<Option<ThumbnailFingerprint>>>,
}

/// At most MAX_THUMBNAIL_WORKERS thumbnail renders run at once. Threads
/// wait on a condition variable instead of busy-waiting (M5).
struct ThumbnailWorkerPool {
    active: Mutex<usize>,
    available: Condvar,
}

impl ThumbnailWorkerPool {
    fn new() -> Self {
        Self {
            active: Mutex::new(0),
            available: Condvar::new(),
        }
    }

    /// Waits for a free slot without spinning. Returns None when the
    /// generation changed while waiting (the thumbnails are obsolete).
    fn acquire(
        self: &Arc<Self>,
        generation: &AtomicU64,
        generation_id: u64,
    ) -> Option<ThumbnailWorkerPermit> {
        let mut active = self.active.lock().ok()?;
        while *active >= MAX_THUMBNAIL_WORKERS {
            if generation.load(Ordering::Relaxed) != generation_id {
                return None;
            }
            active = self.available.wait(active).ok()?;
        }
        if generation.load(Ordering::Relaxed) != generation_id {
            return None;
        }
        *active += 1;
        Some(ThumbnailWorkerPermit {
            pool: Arc::clone(self),
        })
    }

    /// Wakes every thread waiting for a slot (called when a new generation
    /// starts, so obsolete waits end instead of rendering stale pages).
    fn cancel_all(&self) {
        self.available.notify_all();
    }

    fn release(&self) {
        if let Ok(mut active) = self.active.lock() {
            *active = active.saturating_sub(1);
        }
        self.available.notify_one();
    }
}

// The permit returns its slot to the pool when the worker thread ends.
struct ThumbnailWorkerPermit {
    pool: Arc<ThumbnailWorkerPool>,
}

impl Drop for ThumbnailWorkerPermit {
    fn drop(&mut self) {
        self.pool.release();
    }
}

struct ThumbnailPixels {
    width: i32,
    height: i32,
    stride: i32,
    pixels: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ThumbnailSizing {
    frame_width: i32,
    frame_height: i32,
    max_edge: i32,
    button_width: i32,
}

fn thumbnail_sizing_for_sidebar(available_width: i32) -> ThumbnailSizing {
    let base_width = available_width.max(120);
    let button_width = (base_width - 8).clamp(110, 320);
    let frame_width = (button_width - 28).clamp(72, 240);
    let aspect_ratio = f64::from(THUMBNAIL_FRAME_HEIGHT) / f64::from(THUMBNAIL_FRAME_WIDTH);
    let frame_height = ((f64::from(frame_width) * aspect_ratio).round() as i32).max(96);
    let max_edge = frame_width.max(frame_height).clamp(96, 320);
    ThumbnailSizing {
        frame_width,
        frame_height,
        max_edge,
        button_width,
    }
}

fn sidebar_available_width(pages_flow: &gtk4::FlowBox) -> i32 {
    let width = pages_flow.width();
    if width > 0 {
        return width;
    }

    let mut ancestor = pages_flow.clone().upcast::<gtk4::Widget>();
    while let Some(parent) = ancestor.parent() {
        if let Ok(scrolled) = parent.clone().downcast::<gtk4::ScrolledWindow>() {
            let width = scrolled.width().saturating_sub(18);
            if width > 0 {
                return width;
            }
        }
        ancestor = parent;
    }

    THUMBNAIL_FRAME_WIDTH + 28
}

#[derive(Clone)]
struct SidebarOpenContext {
    open_document: OpenDocumentContext,
    // B21: set after the Recentes/Favoritos lists are built; called
    // after a favorite is toggled and when the open document changes,
    // so the lists always show the current recents/favorites instead
    // of the snapshot taken at boot.
    refresh_lists: Rc<RefCell<Option<SidebarRefreshHook>>>,
}

type SidebarRefreshHook = Rc<dyn Fn()>;

/// Rebuilds a Recentes/Favoritos list from the current session data
/// (B21). Non-UTF-8 file names show their lossy form instead of the
/// "Documento" fallback (B44).
fn populate_sidebar_list(list: &gtk4::ListBox, paths: Vec<PathBuf>, context: &SidebarOpenContext) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    for path in paths {
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "Documento".to_string());
        append_sidebar_entry(list, path, &label, context);
    }
}

fn page_range_for_sidebar(page_count: i32, current_page: i32) -> Vec<i32> {
    if page_count <= 0 {
        return Vec::new();
    }

    let start = current_page.clamp(0, page_count - 1);
    let end = (start + THUMBNAIL_WINDOW_SIZE).min(page_count);
    (start..end).collect()
}

fn append_sidebar_entry(
    list: &gtk4::ListBox,
    path: PathBuf,
    label_text: &str,
    context: &SidebarOpenContext,
) {
    let row = gtk4::ListBoxRow::new();
    let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    row_box.set_margin_top(4);
    row_box.set_margin_bottom(4);

    let label = gtk4::Label::new(Some(label_text));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row_box.append(&label);

    let star = gtk4::ToggleButton::with_label("★");
    star.set_active(is_favorite_document(&path));
    let star_path = path.clone();
    let star_refresh = context.refresh_lists.clone();
    star.connect_toggled(move |button| {
        let was_favorite = toggle_favorite_document(&star_path);
        button.set_active(was_favorite);
        // B21: the favorites list changes with this toggle.
        if let Some(refresh) = star_refresh.borrow().as_ref() {
            refresh();
        }
    });
    row_box.append(&star);
    row.set_child(Some(&row_box));

    let row_path = path.clone();
    let row_context = context.clone();
    row.connect_activate(move |_| {
        // Erro visível em diálogo: sem aba aberta, a barra de status
        // nem está na janela.
        crate::document_actions::open_paths_with_feedback(
            &row_context.open_document,
            vec![row_path.clone()],
        );
    });

    list.append(&row);
}

fn thumbnail_surface_for_page(
    thumbnail_cache: &Rc<RefCell<LruCache<RenderKey, gtk4::cairo::ImageSurface>>>,
    key: &RenderKey,
) -> Option<gtk4::cairo::ImageSurface> {
    thumbnail_cache.borrow_mut().get(key).cloned()
}

#[allow(deprecated)]
fn build_page_thumbnail_button(
    controller: &ViewerController,
    thumbnail: &ThumbnailContext,
    generation_id: u64,
    page_index: i32,
    is_current: bool,
    sizing: ThumbnailSizing,
) -> gtk4::Button {
    let page_button = gtk4::Button::new();
    page_button.set_tooltip_text(Some(&format!("Ir para a página {}", page_index + 1)));

    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    content.set_margin_start(4);
    content.set_margin_end(4);
    content.set_margin_top(4);
    content.set_margin_bottom(4);

    let (path, rotation) = {
        let state = controller.state.borrow();
        (state.path.clone(), state.rotation)
    };
    let scale = f64::from(sizing.max_edge) / 1000.0;
    let key = path
        .as_ref()
        .map(|path| RenderKey::new(path.clone(), page_index, scale, rotation));
    let thumbnail_state =
        Rc::new(RefCell::new(key.as_ref().and_then(|key| {
            thumbnail_surface_for_page(&thumbnail.cache, key)
        })));
    let page_label = gtk4::Label::new(Some(&format!("{}", page_index + 1)));
    page_label.add_css_class("dim-label");
    let preview = gtk4::DrawingArea::new();
    preview.set_content_width(sizing.frame_width);
    preview.set_content_height(sizing.frame_height);
    preview.set_size_request(sizing.frame_width, sizing.frame_height);
    let frame_width = f64::from(sizing.frame_width);
    let frame_height = f64::from(sizing.frame_height);
    let thumbnail_surface = thumbnail_state.clone();
    preview.set_draw_func(move |_, context, _, _| {
        context.set_source_rgb(0.18, 0.19, 0.20);
        context.rectangle(0.0, 0.0, frame_width, frame_height);
        let _ = context.fill();

        let page_margin = 6.0;
        let page_width = frame_width - (page_margin * 2.0);
        let page_height = frame_height - (page_margin * 2.0);
        context.set_source_rgb(1.0, 1.0, 1.0);
        context.rectangle(page_margin, page_margin, page_width, page_height);
        let _ = context.fill_preserve();
        context.set_source_rgba(0.0, 0.0, 0.0, 0.2);
        context.set_line_width(1.0);
        let _ = context.stroke();

        let Some(thumbnail) = thumbnail_surface.borrow().clone() else {
            return;
        };
        let surface_width = f64::from(thumbnail.width());
        let surface_height = f64::from(thumbnail.height());
        let scale = (page_width / surface_width)
            .min(page_height / surface_height)
            .min(1.0);
        let draw_width = surface_width * scale;
        let draw_height = surface_height * scale;
        let draw_x = page_margin + ((page_width - draw_width) / 2.0);
        let draw_y = page_margin + ((page_height - draw_height) / 2.0);

        context.save().ok();
        context.translate(draw_x, draw_y);
        context.scale(scale, scale);
        if context.set_source_surface(&thumbnail, 0.0, 0.0).is_ok() {
            let _ = context.paint();
        }
        context.restore().ok();
    });

    if thumbnail_state.borrow().is_none() {
        if let (Some(path), Some(key)) = (path, key) {
            let preview_weak = preview.downgrade();
            let state_for_result = thumbnail_state.clone();
            let cache_for_result = thumbnail.cache.clone();
            let generation_for_worker = thumbnail.generation.clone();
            let workers_for_worker = thumbnail.workers.clone();
            let label_for_result = page_label.clone();
            let (sender, receiver) = mpsc::channel();
            if thread::Builder::new()
                .name("gpdfview-thumbnail".into())
                .spawn(move || {
                    // Waits for a free worker slot without spinning; gives
                    // up when a newer generation made this thumbnail
                    // obsolete (M5).
                    let Some(_worker_permit) =
                        workers_for_worker.acquire(&generation_for_worker, generation_id)
                    else {
                        return;
                    };
                    let result = crate::engine::render_page_thumbnail_cancellable(
                        &path,
                        page_index,
                        rotation,
                        sizing.max_edge,
                        || generation_for_worker.load(Ordering::Relaxed) != generation_id,
                    )
                    .and_then(|mut surface| {
                        surface.flush();
                        let width = surface.width();
                        let height = surface.height();
                        let stride = surface.stride();
                        let pixels = surface.data().map_err(|error| error.to_string())?.to_vec();
                        Ok(ThumbnailPixels {
                            width,
                            height,
                            stride,
                            pixels,
                        })
                    });
                    let _ = sender.send(result);
                })
                .is_ok()
            {
                let timeout_generation = thumbnail.generation.clone();
                gtk4::glib::timeout_add_local(Duration::from_millis(20), move || {
                    // B48: a thumbnail that finished after a newer
                    // repopulation started must not paint into the new
                    // window — its page may not even be visible anymore.
                    if timeout_generation.load(Ordering::Relaxed) != generation_id {
                        return ControlFlow::Break;
                    }
                    match receiver.try_recv() {
                        Ok(Ok(pixels)) => {
                            let bytes = pixels.pixels.len();
                            if let Ok(surface) = gtk4::cairo::ImageSurface::create_for_data(
                                pixels.pixels,
                                gtk4::cairo::Format::ARgb32,
                                pixels.width,
                                pixels.height,
                                pixels.stride,
                            ) {
                                cache_for_result.borrow_mut().insert(
                                    key.clone(),
                                    surface.clone(),
                                    bytes,
                                );
                                *state_for_result.borrow_mut() = Some(surface);
                                if let Some(preview) = preview_weak.upgrade() {
                                    preview.queue_draw();
                                }
                            } else {
                                label_for_result.set_text("Miniatura indisponível");
                            }
                            ControlFlow::Break
                        }
                        Ok(Err(error)) => {
                            label_for_result.set_text("Miniatura indisponível");
                            label_for_result.set_tooltip_text(Some(&error));
                            ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            label_for_result.set_text("Miniatura indisponível");
                            ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Empty) => ControlFlow::Continue,
                    }
                });
            } else {
                page_label.set_text("Miniatura indisponível");
            }
        }
    }
    content.append(&preview);
    content.append(&page_label);
    page_button.set_child(Some(&content));

    if is_current {
        page_button.add_css_class("suggested-action");
    }

    let page_to_open = page_index;
    let page_controller = controller.clone();
    page_button.connect_clicked(move |_| {
        page_controller.navigate_to(page_to_open);
    });

    page_button
}

/// Moves only the "current page" highlight between the thumbnail buttons
/// and scrolls to it, without rebuilding the window or re-rendering
/// anything. Used when a navigation did not move the window (B8).
#[allow(deprecated)]
fn refresh_thumbnail_current(
    pages_flow: &gtk4::FlowBox,
    start: i32,
    current_page: i32,
    scroll_generation: &Rc<Cell<u64>>,
) {
    let mut child = pages_flow.first_child();
    let mut index = 0;
    while let Some(flow_child) = child {
        child = flow_child.next_sibling();
        let Some(button) = flow_child
            .downcast::<gtk4::FlowBoxChild>()
            .ok()
            .and_then(|flow_child| flow_child.child())
            .and_then(|child| child.downcast::<gtk4::Button>().ok())
        else {
            continue;
        };
        let page = start + index;
        index += 1;
        if page == current_page {
            button.add_css_class("suggested-action");
        } else {
            button.remove_css_class("suggested-action");
        }
    }
    if current_page >= start && current_page < start + THUMBNAIL_WINDOW_SIZE {
        smooth_scroll_to_thumbnail(pages_flow, start, current_page, scroll_generation);
    }
}

fn populate_pages_flow(
    pages_flow: &gtk4::FlowBox,
    controller: &ViewerController,
    thumbnail: &ThumbnailContext,
) {
    // First page first: thumbnails wait until it is presented
    // instead of competing with it for the Poppler lock.
    if controller.first_page_pending.get() {
        thumbnail.generation.fetch_add(1, Ordering::Relaxed);
        thumbnail.workers.cancel_all();
        thumbnail.last_window_start.set(-1);
        thumbnail.last_sizing.set(None);
        while let Some(child) = pages_flow.first_child() {
            pages_flow.remove(&child);
        }
        let placeholder = gtk4::Label::new(Some("Carregando miniaturas…"));
        placeholder.set_xalign(0.0);
        placeholder.add_css_class("dim-label");
        placeholder.set_margin_start(8);
        placeholder.set_margin_top(4);
        pages_flow.insert(&placeholder, -1);
        return;
    }
    // File regenerated on disk: cached thumbnails are stale.
    if let Some(path) = controller.state.borrow().path.clone() {
        if let Some(fingerprint) = crate::cache::file_fingerprint(&path) {
            let mut last = thumbnail.last_fingerprint.borrow_mut();
            let changed = matches!(&*last, Some((last_path, last_fp))
                if *last_path == path && *last_fp != fingerprint);
            if changed {
                thumbnail.cache.borrow_mut().clear();
                thumbnail.generation.fetch_add(1, Ordering::Relaxed);
                thumbnail.workers.cancel_all();
                thumbnail.last_window_start.set(-1);
            }
            *last = Some((path, fingerprint));
        }
    }
    let state = controller.state.borrow();
    let page_count = state.page_count;
    let current_page = state.page_index;
    let path = state.path.clone();
    let rotation = state.rotation;
    drop(state);

    // The window only moves when the document or its rotation changed, when
    // the current page falls outside it, or when the user explicitly moved
    // it with the window buttons (B32). Otherwise the buttons stay put and
    // only the highlight moves — no re-parse, no rebuild (B8).
    let (path_changed, rotation_changed, suppress) = {
        let mut window_path = thumbnail.window_state.path.borrow_mut();
        let path_changed = *window_path != path;
        if path_changed {
            *window_path = path.clone();
        }
        let rotation_changed = thumbnail.window_state.rotation.get() != rotation;
        if rotation_changed {
            thumbnail.window_state.rotation.set(rotation);
        }
        let suppress = thumbnail.window_state.suppress_recenter_once.replace(false);
        (path_changed, rotation_changed, suppress)
    };
    let start = thumbnail_window_start(
        thumbnail.window_state.start.get(),
        current_page,
        page_count,
        path_changed,
        rotation_changed,
        suppress,
    );
    let window_changed = start != thumbnail.last_window_start.replace(start);
    thumbnail.window_state.start.set(start);
    let sizing = thumbnail_sizing_for_sidebar(sidebar_available_width(pages_flow));
    let sizing_changed = thumbnail.last_sizing.replace(Some(sizing)) != Some(sizing);
    let current_changed = thumbnail.last_current_page.replace(current_page) != current_page;
    let empty = pages_flow.first_child().is_none();

    if path_changed || rotation_changed {
        // A new document (or rotation) invalidates every in-flight
        // thumbnail and wakes the workers waiting for a slot.
        thumbnail.generation.fetch_add(1, Ordering::Relaxed);
        thumbnail.workers.cancel_all();
    }

    let full_rebuild =
        empty || window_changed || sizing_changed || path_changed || rotation_changed;
    if !full_rebuild {
        if current_changed {
            refresh_thumbnail_current(
                pages_flow,
                start,
                current_page,
                &thumbnail.scroll_generation,
            );
        }
        return;
    }

    let generation_id = thumbnail.generation.fetch_add(1, Ordering::Relaxed) + 1;
    thumbnail.workers.cancel_all();
    while let Some(child) = pages_flow.first_child() {
        pages_flow.remove(&child);
    }

    let has_previous_window = start > 0;
    let has_next_window = start + THUMBNAIL_WINDOW_SIZE < page_count;
    thumbnail.previous_button.set_visible(has_previous_window);
    thumbnail.previous_button.set_sensitive(has_previous_window);
    thumbnail.next_button.set_visible(has_next_window);
    thumbnail.next_button.set_sensitive(has_next_window);
    let visible_pages = page_range_for_sidebar(page_count, start);
    if visible_pages.is_empty() {
        let message = if path.is_some() {
            "Este PDF não contém páginas disponíveis."
        } else {
            "Abra um PDF para ver as miniaturas."
        };
        let placeholder = gtk4::Label::new(Some(message));
        placeholder.set_xalign(0.0);
        placeholder.set_wrap(true);
        let placeholder_width = (sizing.button_width / 8).clamp(14, 38);
        placeholder.set_max_width_chars(placeholder_width);
        placeholder.add_css_class("dim-label");
        placeholder.set_margin_start(8);
        placeholder.set_margin_end(8);
        placeholder.set_margin_top(4);
        placeholder.set_margin_bottom(4);
        pages_flow.insert(&placeholder, -1);
        let mut ancestor = pages_flow.clone().upcast::<gtk4::Widget>();
        while let Some(parent) = ancestor.parent() {
            if let Ok(scrolled) = parent.clone().downcast::<gtk4::ScrolledWindow>() {
                let adjustment = scrolled.hadjustment();
                adjustment.set_value(adjustment.lower());
                break;
            }
            ancestor = parent;
        }
        return;
    }

    for page_index in visible_pages {
        let page_button = build_page_thumbnail_button(
            controller,
            thumbnail,
            generation_id,
            page_index,
            page_index == current_page,
            sizing,
        );
        page_button.set_size_request(sizing.button_width, -1);
        pages_flow.insert(&page_button, -1);
    }
    smooth_scroll_to_thumbnail(
        pages_flow,
        start,
        current_page,
        &thumbnail.scroll_generation,
    );
}

#[allow(deprecated)]
fn smooth_scroll_to_thumbnail(
    pages_flow: &gtk4::FlowBox,
    start: i32,
    current_page: i32,
    scroll_generation: &Rc<Cell<u64>>,
) {
    let request_generation = scroll_generation.get().wrapping_add(1);
    scroll_generation.set(request_generation);
    let pages_flow = pages_flow.downgrade();
    let scroll_generation = scroll_generation.clone();
    let target_index = current_page - start;
    gtk4::glib::timeout_add_local(Duration::from_millis(16), move || {
        if scroll_generation.get() != request_generation {
            return ControlFlow::Break;
        }
        let Some(pages_flow) = pages_flow.upgrade() else {
            return ControlFlow::Break;
        };
        if target_index < 0 {
            return ControlFlow::Break;
        }

        let mut child = pages_flow.first_child();
        let mut target_flow_child = None;
        let mut index = 0i32;
        while let Some(candidate) = child {
            if index == target_index {
                target_flow_child = candidate.downcast::<gtk4::FlowBoxChild>().ok();
                break;
            }
            index += 1;
            child = candidate.next_sibling();
        }
        let Some(target_flow_child) = target_flow_child else {
            return ControlFlow::Break;
        };

        let mut ancestor = pages_flow.clone().upcast::<gtk4::Widget>();
        let mut scrolled = None;
        while let Some(parent) = ancestor.parent() {
            if let Ok(window) = parent.clone().downcast::<gtk4::ScrolledWindow>() {
                scrolled = Some(window);
                break;
            }
            ancestor = parent;
        }
        let Some(scrolled) = scrolled else {
            return ControlFlow::Break;
        };
        let adjustment = scrolled.vadjustment();
        let child_y = f64::from(target_flow_child.allocation().y());
        let child_height = f64::from(target_flow_child.allocation().height());
        if child_y == 0.0 && child_height == 0.0 && target_index > 0 {
            return ControlFlow::Continue;
        }

        let view_top = adjustment.value();
        let view_bottom = view_top + adjustment.page_size();
        if child_y >= view_top && child_y + child_height <= view_bottom {
            return ControlFlow::Break;
        }

        let target_value = (child_y - 8.0).clamp(
            adjustment.lower(),
            adjustment.upper() - adjustment.page_size(),
        );
        let start_value = adjustment.value();
        if (target_value - start_value).abs() < 1.0 {
            return ControlFlow::Break;
        }

        const ANIM_DURATION_MS: u32 = 250;
        let started_at = Instant::now();
        let animation_generation = scroll_generation.clone();
        gtk4::glib::timeout_add_local(Duration::from_millis(16), move || {
            if animation_generation.get() != request_generation {
                return ControlFlow::Break;
            }
            let elapsed = started_at.elapsed().as_secs_f64() * 1000.0;
            let progress = (elapsed / f64::from(ANIM_DURATION_MS)).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - progress).powi(3);
            adjustment.set_value(start_value + (target_value - start_value) * eased);
            if progress >= 1.0 {
                adjustment.set_value(target_value);
                ControlFlow::Break
            } else {
                ControlFlow::Continue
            }
        });
        ControlFlow::Break
    });
}

fn shift_thumbnail_window(
    direction: i32,
    pages_flow: &gtk4::FlowBox,
    controller: &ViewerController,
    thumbnail: &ThumbnailContext,
) {
    let page_count = controller.state.borrow().page_count;
    let max_start = (page_count - 1).max(0);
    let start = (thumbnail.window_state.start.get() + direction * THUMBNAIL_WINDOW_SIZE)
        .clamp(0, max_start);
    thumbnail.window_state.start.set(start);
    // The next repopulation must keep this explicitly chosen window instead
    // of recentering on the current page — otherwise the buttons are no-ops
    // (B32).
    thumbnail.window_state.suppress_recenter_once.set(true);
    populate_pages_flow(pages_flow, controller, thumbnail);
}

/// Moves only the outline selection to the current page, without
/// re-reading (and re-parsing) the document. Used on navigation when the
/// document itself did not change (B8).
#[allow(deprecated)]
fn refresh_outline_current(list: &gtk4::ListBox, current_page: i32) {
    let mut child = list.first_child();
    while let Some(row) = child {
        child = row.next_sibling();
        let Ok(row) = row.clone().downcast::<gtk4::ListBoxRow>() else {
            continue;
        };
        let page = row
            .widget_name()
            .strip_prefix("outline-page-")
            .and_then(|page| page.parse::<i32>().ok())
            .unwrap_or(-1);
        if page == current_page {
            list.select_row(Some(&row));
            return;
        }
    }
    // No outline entry covers this page (e.g. a chapter boundary):
    // clear the stale selection instead of leaving it pointing at
    // the previous chapter.
    list.unselect_all();
}

fn populate_outline_list(
    list: &gtk4::ListBox,
    controller: Rc<ViewerController>,
    generation: Arc<AtomicU64>,
) {
    let request_id = generation.fetch_add(1, Ordering::Relaxed) + 1;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    if controller.first_page_pending.get() {
        append_outline_message(list, "Carregando a estrutura do documento…");
        return;
    }

    let Some(path) = controller.state.borrow().path.clone() else {
        append_outline_message(list, "Abra um documento para carregar o sumário.");
        return;
    };

    append_outline_message(list, "Carregando a estrutura do documento…");
    let (sender, receiver) = mpsc::channel();
    let path_for_worker = path.clone();
    let generation_for_worker = generation.clone();
    if let Err(error) = thread::Builder::new()
        .name("gpdfview-outline".into())
        .spawn(move || {
            let result = crate::engine::document_outline_cancellable(&path_for_worker, || {
                generation_for_worker.load(Ordering::Relaxed) != request_id
            });
            let _ = sender.send(result);
        })
    {
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        append_outline_message(
            list,
            &format!("Não foi possível iniciar a leitura do sumário: {error}"),
        );
        return;
    }

    let weak_list = list.downgrade();
    gtk4::glib::timeout_add_local(Duration::from_millis(20), move || {
        if generation.load(Ordering::Relaxed) != request_id {
            return ControlFlow::Break;
        }
        match receiver.try_recv() {
            Ok(result) => {
                if let Some(list) = weak_list.upgrade() {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    populate_outline_result(&list, &controller, result);
                }
                ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(list) = weak_list.upgrade() {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    append_outline_message(
                        &list,
                        "A leitura do sumário foi interrompida antes de terminar.",
                    );
                }
                ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => ControlFlow::Continue,
        }
    });
}

fn append_outline_message(list: &gtk4::ListBox, message: &str) {
    let row = gtk4::ListBoxRow::new();
    let label = gtk4::Label::new(Some(message));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_margin_start(8);
    label.set_margin_end(8);
    label.set_margin_top(4);
    label.set_margin_bottom(4);
    row.set_child(Some(&label));
    list.append(&row);
}

fn populate_outline_result(
    list: &gtk4::ListBox,
    controller: &ViewerController,
    result: Result<Vec<crate::engine::OutlineEntry>, String>,
) {
    match result {
        Ok(entries) if entries.is_empty() => {
            append_outline_message(list, "Este PDF não tem um sumário navegável.");
        }
        Ok(entries) => {
            let current_page = controller.state.borrow().page_index;
            let manager = controller.tab_manager.clone();
            for entry in entries {
                let row = gtk4::ListBoxRow::new();
                row.set_widget_name(&format!("outline-page-{}", entry.page_index));
                let button = gtk4::Button::new();
                button.set_halign(gtk4::Align::Fill);
                button.set_hexpand(true);
                let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                row_box.set_margin_start(8);
                row_box.set_margin_end(8);
                row_box.set_margin_top(4);
                row_box.set_margin_bottom(4);
                let title = gtk4::Label::new(Some(&entry.title));
                title.set_xalign(0.0);
                title.set_hexpand(true);
                title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                title.set_margin_start((entry.depth.min(8) * 12) as i32);
                row_box.append(&title);
                let page = gtk4::Label::new(Some(&format!("{}", entry.page_index + 1)));
                page.set_xalign(1.0);
                row_box.append(&page);
                button.set_child(Some(&row_box));
                button
                    .set_tooltip_text(Some(&format!("Ir para a página {}", entry.page_index + 1)));
                let page_index = entry.page_index;
                let outline_manager = manager.clone();
                button.connect_clicked(move |_| {
                    if let Some(controller) = outline_manager
                        .upgrade()
                        .and_then(|manager| manager.borrow().active_controller())
                    {
                        controller.navigate_to(page_index);
                    }
                });
                row.set_child(Some(&button));
                list.append(&row);
                if entry.page_index == current_page {
                    list.select_row(Some(&row));
                }
            }
        }
        Err(error) => {
            append_outline_message(
                list,
                &format!("Não foi possível carregar o sumário: {error}"),
            );
        }
    }
}

fn populate_app_bookmarks_list(list: &gtk4::ListBox, controller: &ViewerController) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    let Some(path) = controller.state.borrow().path.clone() else {
        let row = gtk4::ListBoxRow::new();
        let label = gtk4::Label::new(Some("Abra um documento para criar marcadores de página."));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_margin_start(8);
        label.set_margin_end(8);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        row.set_child(Some(&label));
        list.append(&row);
        return;
    };

    let bookmarks = load_document_bookmarks(&path);
    if bookmarks.is_empty() {
        let row = gtk4::ListBoxRow::new();
        let label = gtk4::Label::new(Some("Nenhum marcador salvo para este documento."));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_margin_start(8);
        label.set_margin_end(8);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        row.set_child(Some(&label));
        list.append(&row);
        return;
    }

    let current_page = controller.state.borrow().page_index;
    for bookmark in bookmarks {
        let row = gtk4::ListBoxRow::new();
        let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        row_box.set_margin_start(8);
        row_box.set_margin_end(8);
        row_box.set_margin_top(4);
        row_box.set_margin_bottom(4);

        let label = gtk4::Label::new(Some(&bookmark.label));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        row_box.append(&label);

        let page_label = gtk4::Label::new(Some(&format!("{}", bookmark.page_index + 1)));
        page_label.set_xalign(1.0);
        row_box.append(&page_label);

        let bookmark_page = bookmark.page_index;
        let bookmark_path = bookmark.path.clone();
        let bookmark_manager = controller.tab_manager.clone();
        row.connect_activate(move |_| {
            if let Some(controller) = bookmark_manager
                .upgrade()
                .and_then(|manager| manager.borrow().active_controller())
            {
                controller.navigate_to(bookmark_page);
            }
        });

        let remove_button = gtk4::Button::from_icon_name("user-trash-symbolic");
        remove_button.set_has_frame(false);
        remove_button.set_tooltip_text(Some("Remover marcador"));
        let remove_path = bookmark_path.clone();
        let remove_page = bookmark_page;
        let remove_manager = controller.tab_manager.clone();
        let weak_list = list.downgrade();
        remove_button.connect_clicked(move |_| {
            if remove_bookmark_page(&remove_path, remove_page) {
                if let (Some(list), Some(controller)) = (
                    weak_list.upgrade(),
                    remove_manager
                        .upgrade()
                        .and_then(|manager| manager.borrow().active_controller()),
                ) {
                    populate_app_bookmarks_list(&list, &controller);
                }
            }
        });
        row_box.append(&remove_button);
        row.set_child(Some(&row_box));
        list.append(&row);
        if bookmark_page == current_page {
            list.select_row(Some(&row));
        }
    }
}

fn populate_search_results_list(list: &gtk4::ListBox, controller: &ViewerController) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    let state = controller.state.borrow();
    if state.search_results.is_empty() {
        let row = gtk4::ListBoxRow::new();
        let label = gtk4::Label::new(Some("Sem resultados de busca no momento."));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_margin_start(8);
        label.set_margin_end(8);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        row.set_child(Some(&label));
        list.append(&row);
        return;
    }

    let current = state.search_global_index;
    let entries = state.search_results.clone();
    drop(state);

    for (index, entry) in entries.iter().enumerate() {
        let row = gtk4::ListBoxRow::new();
        let button = gtk4::Button::new();
        button.set_halign(gtk4::Align::Fill);
        button.set_hexpand(true);
        let marker = if index == current { "▶ " } else { "" };
        button.set_label(&format!("{}Pag {}", marker, entry.page_index + 1));
        let result_controller = controller.clone();
        button.connect_clicked(move |_| {
            result_controller.focus_global_search_result(index);
        });
        row.set_child(Some(&button));
        list.append(&row);
    }
}

fn populate_properties_result(list: &gtk4::ListBox, result: Result<Vec<(String, String)>, String>) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    match result {
        Ok(properties) if properties.is_empty() => {
            append_sidebar_message(list, "Nenhuma propriedade disponível.");
        }
        Ok(properties) => {
            for (name, value) in properties {
                let row = gtk4::ListBoxRow::new();
                let content = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                content.set_margin_start(8);
                content.set_margin_end(8);
                content.set_margin_top(6);
                content.set_margin_bottom(6);
                let name_label = gtk4::Label::new(Some(&name));
                name_label.set_xalign(0.0);
                name_label.add_css_class("dim-label");
                let value_label = gtk4::Label::new(Some(&value));
                value_label.set_xalign(0.0);
                value_label.set_wrap(true);
                value_label.set_selectable(true);
                content.append(&name_label);
                content.append(&value_label);
                row.set_child(Some(&content));
                list.append(&row);
            }
        }
        Err(error) => append_sidebar_message(
            list,
            &format!("Não foi possível ler as propriedades: {error}"),
        ),
    }
}

fn populate_properties_list(
    list: &gtk4::ListBox,
    controller: &ViewerController,
    generation: Arc<AtomicU64>,
) {
    let generation_id = generation.fetch_add(1, Ordering::AcqRel) + 1;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    if controller.first_page_pending.get() {
        append_sidebar_message(list, "Carregando propriedades…");
        return;
    }

    let path = controller.state.borrow().path.clone();
    let Some(path) = path else {
        append_sidebar_message(list, "Abra um PDF para ver suas propriedades.");
        return;
    };
    append_sidebar_message(list, "Carregando propriedades…");

    let weak_list = list.downgrade();
    let generation_for_worker = generation.clone();
    let (sender, receiver) = mpsc::channel();
    if thread::Builder::new()
        .name("gpdfview-properties".into())
        .spawn(move || {
            if generation_for_worker.load(Ordering::Acquire) != generation_id {
                return;
            }
            let result = crate::engine::document_properties(&path);
            let _ = sender.send(result);
        })
        .is_err()
    {
        populate_properties_result(list, Err("Não foi possível iniciar a leitura.".to_string()));
        return;
    }

    gtk4::glib::timeout_add_local(Duration::from_millis(20), move || {
        if generation.load(Ordering::Acquire) != generation_id || weak_list.upgrade().is_none() {
            return ControlFlow::Break;
        }
        match receiver.try_recv() {
            Ok(result) => {
                if let Some(list) = weak_list.upgrade() {
                    populate_properties_result(&list, result);
                }
                ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(list) = weak_list.upgrade() {
                    populate_properties_result(
                        &list,
                        Err("A leitura foi interrompida antes de terminar.".to_string()),
                    );
                }
                ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => ControlFlow::Continue,
        }
    });
}

fn append_sidebar_message(list: &gtk4::ListBox, message: &str) {
    let row = gtk4::ListBoxRow::new();
    let label = gtk4::Label::new(Some(message));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_margin_start(8);
    label.set_margin_end(8);
    label.set_margin_top(6);
    label.set_margin_bottom(6);
    row.set_child(Some(&label));
    list.append(&row);
}

#[derive(Clone)]
pub struct SidebarBuildContext {
    pub app: adw::Application,
    pub window: adw::ApplicationWindow,
    pub tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub title_label: gtk4::Label,
    pub print_button: gtk4::Button,
    pub controller: Rc<ViewerController>,
    pub toolbar_host: gtk4::Box,
    pub search_host: gtk4::Box,
}

pub fn build_sidebar(context: &SidebarBuildContext) -> (gtk4::Box, gtk4::Box) {
    let app = &context.app;
    let window = &context.window;
    let tab_manager = context.tab_manager.clone();
    let title_label = context.title_label.clone();
    let print_button = context.print_button.clone();
    let controller = context.controller.clone();
    let toolbar_host = context.toolbar_host.clone();
    let search_host = context.search_host.clone();

    let open_context = SidebarOpenContext {
        open_document: OpenDocumentContext {
            renderer: controller.renderer.clone(),
            printer: controller.printer.clone(),
            app: app.clone(),
            window: window.clone(),
            tab_manager: tab_manager.clone(),
            title_label: title_label.clone(),
            print_button: print_button.clone(),
            toolbar_host,
            search_host,
            menu_bar: controller.menu_bar.clone(),
            header: controller.header.clone(),
            fullscreen_active: controller.fullscreen_active.clone(),
            sidebar: controller.sidebar.clone(),
            auxiliary_sidebar: controller.auxiliary_sidebar.clone(),
            presentation_sidebar_was_visible: controller.presentation_sidebar_was_visible.clone(),
            presentation_aux_was_visible: controller.presentation_aux_was_visible.clone(),
            presentation_active: controller.presentation_active.clone(),
            presentation_was_fullscreen: controller.presentation_was_fullscreen.clone(),
            toast_overlay: controller.toast_overlay.clone(),
        },
        refresh_lists: Rc::new(RefCell::new(None)),
    };

    let sidebar_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    sidebar_root.set_size_request(160, -1);
    sidebar_root.add_css_class("sidebar");

    let panel_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    panel_header.set_margin_start(8);
    panel_header.set_margin_end(8);
    panel_header.set_margin_top(6);
    panel_header.set_margin_bottom(6);
    let panel_title = gtk4::Label::new(Some("Miniaturas"));
    panel_title.set_xalign(0.0);
    panel_title.set_hexpand(true);
    panel_header.append(&panel_title);
    let previous_window_button = gtk4::Button::from_icon_name("go-up-symbolic");
    previous_window_button.set_has_frame(false);
    previous_window_button.set_tooltip_text(Some("Mostrar o bloco anterior de páginas"));
    panel_header.append(&previous_window_button);
    let next_window_button = gtk4::Button::from_icon_name("go-down-symbolic");
    next_window_button.set_has_frame(false);
    next_window_button.set_tooltip_text(Some("Mostrar o próximo bloco de páginas"));
    panel_header.append(&next_window_button);
    let close_button = gtk4::Button::from_icon_name("window-close-symbolic");
    close_button.set_has_frame(false);
    close_button.set_tooltip_text(Some("Ocultar painel"));
    panel_header.append(&close_button);
    sidebar_root.append(&panel_header);
    sidebar_root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    let hide_sidebar = sidebar_root.clone();
    close_button.connect_clicked(move |_| {
        hide_sidebar.set_visible(false);
    });

    let sidebar_scrolled = gtk4::ScrolledWindow::new();
    sidebar_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sidebar_scrolled.set_vexpand(true);
    sidebar_scrolled.set_hexpand(false);

    let sidebar = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    sidebar.set_margin_start(6);
    sidebar.set_margin_end(6);
    sidebar.set_margin_top(6);
    sidebar.set_margin_bottom(6);
    sidebar_scrolled.set_child(Some(&sidebar));
    sidebar_root.append(&sidebar_scrolled);

    let auxiliary_sidebar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    auxiliary_sidebar.set_size_request(180, -1);
    auxiliary_sidebar.add_css_class("sidebar");
    let auxiliary_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    auxiliary_header.set_margin_start(8);
    auxiliary_header.set_margin_end(8);
    auxiliary_header.set_margin_top(6);
    auxiliary_header.set_margin_bottom(6);
    let auxiliary_title = gtk4::Label::new(Some("Estrutura"));
    auxiliary_title.set_xalign(0.0);
    auxiliary_title.set_hexpand(true);
    auxiliary_header.append(&auxiliary_title);
    let auxiliary_close = gtk4::Button::from_icon_name("window-close-symbolic");
    auxiliary_close.set_has_frame(false);
    auxiliary_close.set_tooltip_text(Some("Ocultar painel auxiliar"));
    auxiliary_header.append(&auxiliary_close);
    auxiliary_sidebar.append(&auxiliary_header);
    auxiliary_sidebar.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
    let hide_auxiliary_sidebar = auxiliary_sidebar.clone();
    auxiliary_close.connect_clicked(move |_| hide_auxiliary_sidebar.set_visible(false));
    let auxiliary_scrolled = gtk4::ScrolledWindow::new();
    auxiliary_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    auxiliary_scrolled.set_vexpand(true);
    let auxiliary_stack = gtk4::Stack::new();
    auxiliary_stack.set_hexpand(true);
    auxiliary_stack.set_vexpand(true);
    let auxiliary_title_for_stack = auxiliary_title.clone();
    auxiliary_stack.connect_visible_child_notify(move |stack| {
        let title = match stack.visible_child_name().as_deref() {
            Some("outline") => "Estrutura",
            Some("search") => "Busca",
            Some("recent") => "Recentes",
            Some("favorites") => "Favoritos",
            Some("bookmarks") => "Marcadores",
            Some("properties") => "Propriedades",
            _ => "Painel",
        };
        auxiliary_title_for_stack.set_text(title);
    });
    auxiliary_scrolled.set_child(Some(&auxiliary_stack));
    auxiliary_sidebar.append(&auxiliary_scrolled);

    let pages_flow = gtk4::FlowBox::new();
    pages_flow.set_min_children_per_line(1);
    pages_flow.set_max_children_per_line(1);
    pages_flow.set_selection_mode(gtk4::SelectionMode::None);
    pages_flow.set_homogeneous(false);
    pages_flow.set_row_spacing(8);
    pages_flow.set_column_spacing(0);
    let thumbnail_context = ThumbnailContext {
        cache: Rc::new(RefCell::new(LruCache::new(THUMBNAIL_CACHE_BYTES))),
        generation: Arc::new(AtomicU64::new(0)),
        workers: Arc::new(ThumbnailWorkerPool::new()),
        window_state: Rc::new(ThumbnailWindowState::default()),
        previous_button: previous_window_button.clone(),
        next_button: next_window_button.clone(),
        last_sizing: Rc::new(Cell::new(None)),
        last_current_page: Rc::new(Cell::new(-1)),
        scroll_generation: Rc::new(Cell::new(0)),
        last_window_start: Rc::new(Cell::new(-1)),
        last_fingerprint: Rc::new(RefCell::new(None)),
    };
    populate_pages_flow(&pages_flow, &controller, &thumbnail_context);
    for (button, direction) in [(&previous_window_button, -1), (&next_window_button, 1)] {
        let pages_flow = pages_flow.clone();
        let thumbnail = thumbnail_context.clone();
        let manager = Rc::downgrade(&tab_manager);
        button.connect_clicked(move |_| {
            let Some(controller) = manager
                .upgrade()
                .and_then(|manager| manager.borrow().active_controller())
            else {
                return;
            };
            shift_thumbnail_window(direction, &pages_flow, &controller, &thumbnail);
        });
    }
    let thumbnails_section = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    thumbnails_section.append(&pages_flow);
    sidebar.append(&thumbnails_section);

    // Resize is event-driven: the sidebar lives in a GtkPaned whose
    // position changes when the user drags the divider. A debounced
    // rebuild follows the drag; no timer runs otherwise (B35).
    let resize_pages = pages_flow.clone();
    let resize_thumbnail = thumbnail_context.clone();
    let resize_manager = Rc::downgrade(&tab_manager);
    let resize_pending = Rc::new(Cell::new(false));
    let resize_wired = Rc::new(Cell::new(false));
    pages_flow.connect_map(move |flow| {
        if resize_wired.get() {
            return;
        }
        let mut ancestor = flow.clone().upcast::<gtk4::Widget>();
        while let Some(parent) = ancestor.parent() {
            if let Ok(paned) = parent.clone().downcast::<gtk4::Paned>() {
                resize_wired.set(true);
                let pages_flow = resize_pages.clone();
                let thumbnail = resize_thumbnail.clone();
                let manager = resize_manager.clone();
                let resize_pending = resize_pending.clone();
                paned.connect_position_notify(move |_| {
                    if resize_pending.get() {
                        return;
                    }
                    resize_pending.set(true);
                    let pages_flow = pages_flow.clone();
                    let thumbnail = thumbnail.clone();
                    let manager = manager.clone();
                    let resize_pending = resize_pending.clone();
                    gtk4::glib::timeout_add_local_once(Duration::from_millis(120), move || {
                        resize_pending.set(false);
                        let Some(manager) = manager.upgrade() else {
                            return;
                        };
                        let Some(controller) = manager.borrow().active_controller() else {
                            return;
                        };
                        if !pages_flow.is_visible() {
                            return;
                        }
                        populate_pages_flow(&pages_flow, &controller, &thumbnail);
                    });
                });
                return;
            }
            ancestor = parent;
        }
    });

    let outline_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    outline_header.set_halign(gtk4::Align::Fill);
    outline_header.set_hexpand(true);
    let outline_label = gtk4::Label::new(Some("Sumário do PDF"));
    outline_label.set_halign(gtk4::Align::Start);
    outline_label.set_hexpand(true);
    outline_label.set_markup("<b>Sumário do PDF</b>");
    outline_header.append(&outline_label);
    let refresh_outline = gtk4::Button::with_label("Atualizar");
    outline_header.append(&refresh_outline);

    let outline_list = gtk4::ListBox::new();
    outline_list.set_selection_mode(gtk4::SelectionMode::Single);
    outline_list.set_css_classes(&["boxed-list"]);
    let outline_generation = Arc::new(AtomicU64::new(0));
    populate_outline_list(
        &outline_list,
        controller.clone(),
        outline_generation.clone(),
    );
    let outline_manager = Rc::downgrade(&tab_manager);
    let outline_list_for_refresh = outline_list.clone();
    let outline_generation_for_refresh = outline_generation.clone();
    refresh_outline.connect_clicked(move |_| {
        if let Some(manager) = outline_manager.upgrade() {
            if let Some(controller) = manager.borrow().active_controller() {
                populate_outline_list(
                    &outline_list_for_refresh,
                    controller,
                    outline_generation_for_refresh.clone(),
                );
            }
        }
    });
    let outline_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    outline_section.append(&outline_header);
    outline_section.append(&outline_list);
    auxiliary_stack.add_titled(&outline_section, Some("outline"), "Estrutura");

    let search_list = gtk4::ListBox::new();
    search_list.set_selection_mode(gtk4::SelectionMode::None);
    search_list.set_css_classes(&["boxed-list"]);
    populate_search_results_list(&search_list, &controller);
    let search_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let search_title = gtk4::Label::new(Some("<b>Busca</b>"));
    search_title.set_use_markup(true);
    search_title.set_xalign(0.0);
    search_section.append(&search_title);
    search_section.append(&search_list);
    auxiliary_stack.add_titled(&search_section, Some("search"), "Busca");

    let recent_list = gtk4::ListBox::new();
    recent_list.set_selection_mode(gtk4::SelectionMode::Single);
    recent_list.set_css_classes(&["boxed-list"]);
    populate_sidebar_list(&recent_list, load_recent_documents(), &open_context);
    let recent_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let recent_title = gtk4::Label::new(Some("<b>Recentes</b>"));
    recent_title.set_use_markup(true);
    recent_title.set_xalign(0.0);
    recent_section.append(&recent_title);
    recent_section.append(&recent_list);
    auxiliary_stack.add_titled(&recent_section, Some("recent"), "Recentes");

    let favorites_list = gtk4::ListBox::new();
    favorites_list.set_selection_mode(gtk4::SelectionMode::Single);
    favorites_list.set_css_classes(&["boxed-list"]);
    populate_sidebar_list(&favorites_list, load_favorite_documents(), &open_context);
    let favorites_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let favorites_title = gtk4::Label::new(Some("<b>Favoritos</b>"));
    favorites_title.set_use_markup(true);
    favorites_title.set_xalign(0.0);
    favorites_section.append(&favorites_title);
    favorites_section.append(&favorites_list);
    auxiliary_stack.add_titled(&favorites_section, Some("favorites"), "Favoritos");

    // B21: refresh both lists on demand — opening a new document
    // adds it to Recentes, toggling a star changes Favoritos.
    let refresh_recent = recent_list.clone();
    let refresh_favorites = favorites_list.clone();
    let refresh_context = open_context.clone();
    *open_context.refresh_lists.borrow_mut() = Some(Rc::new(move || {
        populate_sidebar_list(&refresh_recent, load_recent_documents(), &refresh_context);
        populate_sidebar_list(
            &refresh_favorites,
            load_favorite_documents(),
            &refresh_context,
        );
    }));

    let app_bookmarks_list = gtk4::ListBox::new();
    app_bookmarks_list.set_selection_mode(gtk4::SelectionMode::Single);
    app_bookmarks_list.set_css_classes(&["boxed-list"]);
    populate_app_bookmarks_list(&app_bookmarks_list, &controller);
    let app_bookmarks_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let app_bookmarks_title = gtk4::Label::new(Some("<b>Marcadores</b>"));
    app_bookmarks_title.set_use_markup(true);
    app_bookmarks_title.set_xalign(0.0);
    app_bookmarks_section.append(&app_bookmarks_title);
    app_bookmarks_section.append(&app_bookmarks_list);
    auxiliary_stack.add_titled(&app_bookmarks_section, Some("bookmarks"), "Marcadores");

    let properties_list = gtk4::ListBox::new();
    properties_list.set_selection_mode(gtk4::SelectionMode::None);
    properties_list.set_css_classes(&["boxed-list"]);
    let properties_generation = Arc::new(AtomicU64::new(0));
    populate_properties_list(&properties_list, &controller, properties_generation.clone());
    let properties_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let properties_title = gtk4::Label::new(Some("<b>Propriedades</b>"));
    properties_title.set_use_markup(true);
    properties_title.set_xalign(0.0);
    properties_section.append(&properties_title);
    properties_section.append(&properties_list);
    auxiliary_stack.add_titled(&properties_section, Some("properties"), "Propriedades");
    let auxiliary_switcher = gtk4::StackSwitcher::new();
    auxiliary_switcher.set_stack(Some(&auxiliary_stack));
    auxiliary_switcher.set_halign(gtk4::Align::Center);
    auxiliary_sidebar.append(&auxiliary_switcher);

    let active_pages = pages_flow.clone();
    let active_outline = outline_list.clone();
    let active_search = search_list.clone();
    let active_bookmarks = app_bookmarks_list.clone();
    let active_properties = properties_list.clone();
    let active_properties_generation = properties_generation.clone();
    let active_thumbnail = thumbnail_context.clone();
    let observed_controllers = Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));
    let weak_tab_manager = Rc::downgrade(&tab_manager);
    tab_manager
        .borrow()
        .subscribe_active_controller(move |active_controller| {
            populate_pages_flow(&active_pages, &active_controller, &active_thumbnail);
            populate_outline_list(
                &active_outline,
                active_controller.clone(),
                outline_generation.clone(),
            );
            populate_search_results_list(&active_search, &active_controller);
            populate_app_bookmarks_list(&active_bookmarks, &active_controller);
            populate_properties_list(
                &active_properties,
                &active_controller,
                active_properties_generation.clone(),
            );

            // B30: stable controller id — the old code keyed the
            // "observed" set by the address of `state`, which a
            // reused allocation could collide with.
            let controller_id = active_controller.id;
            if !observed_controllers.borrow_mut().insert(controller_id) {
                return;
            }
            let watched_state = active_controller.state.clone();
            let pages = active_pages.clone();
            let outline = active_outline.clone();
            let search = active_search.clone();
            let bookmarks = active_bookmarks.clone();
            let properties = active_properties.clone();
            let properties_generation = active_properties_generation.clone();
            let outline_generation = outline_generation.clone();
            let thumbnail = active_thumbnail.clone();
            let manager = weak_tab_manager.clone();
            // What each auxiliary panel last showed, so a plain navigation
            // does not re-parse the document for every panel (B8): the
            // outline and the properties only reload when the document
            // changes, the search list only when its results change, and
            // the bookmarks only when the document or its bookmark count
            // changes.
            let observed_path =
                Rc::new(RefCell::new(active_controller.state.borrow().path.clone()));
            let observed_search = Rc::new(RefCell::new((String::new(), 0usize, 0usize)));
            let observed_bookmarks = Rc::new(RefCell::new((None::<PathBuf>, 0usize)));
            let observed_first_page_pending =
                Rc::new(Cell::new(active_controller.first_page_pending.get()));
            // B21: refresh Recentes/Favoritos when the open document
            // changes (the closure is set after the lists are built).
            let refresh_lists = open_context.refresh_lists.clone();
            active_controller.subscribe_state_changes(move || {
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                let is_active = manager
                    .borrow()
                    .active_controller()
                    .is_some_and(|current| Rc::ptr_eq(&current.state, &watched_state));
                if !is_active {
                    return;
                }
                let Some(controller) = manager.borrow().active_controller() else {
                    return;
                };
                // First page just presented: the deferred outline /
                // properties / thumbnails load now.
                let first_page_released = observed_first_page_pending
                    .replace(controller.first_page_pending.get())
                    && !controller.first_page_pending.get();
                // Thumbnails gate themselves: a navigation inside the
                // window only moves the highlight.
                populate_pages_flow(&pages, &controller, &thumbnail);
                if first_page_released {
                    populate_outline_list(&outline, controller.clone(), outline_generation.clone());
                    populate_properties_list(
                        &properties,
                        &controller,
                        properties_generation.clone(),
                    );
                }
                let (current_path, current_page, search_signature) = {
                    let state = controller.state.borrow();
                    (
                        state.path.clone(),
                        state.page_index,
                        (
                            state.search_query.clone(),
                            state.search_results.len(),
                            state.search_global_index,
                        ),
                    )
                };
                if *observed_path.borrow() != current_path {
                    *observed_path.borrow_mut() = current_path.clone();
                    populate_outline_list(&outline, controller.clone(), outline_generation.clone());
                    populate_properties_list(
                        &properties,
                        &controller,
                        properties_generation.clone(),
                    );
                    // B21: a new document joins Recentes.
                    if let Some(refresh) = refresh_lists.borrow().as_ref() {
                        refresh();
                    }
                } else {
                    refresh_outline_current(&outline, current_page);
                }
                if *observed_search.borrow() != search_signature {
                    *observed_search.borrow_mut() = search_signature;
                    populate_search_results_list(&search, &controller);
                }
                let bookmark_count = current_path
                    .as_ref()
                    .map(|path| load_document_bookmarks(path).len())
                    .unwrap_or(0);
                if *observed_bookmarks.borrow() != (current_path.clone(), bookmark_count) {
                    *observed_bookmarks.borrow_mut() = (current_path, bookmark_count);
                    populate_app_bookmarks_list(&bookmarks, &controller);
                }
            });
        });

    (sidebar_root, auxiliary_sidebar)
}

#[cfg(test)]
mod tests {
    use super::{page_range_for_sidebar, thumbnail_window_start, ThumbnailWorkerPool};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    #[test]
    fn page_range_for_sidebar_starts_with_the_requested_page() {
        assert_eq!(page_range_for_sidebar(12, 5), vec![5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(page_range_for_sidebar(5, 0), vec![0, 1, 2, 3, 4]);
        assert_eq!(page_range_for_sidebar(3, 2), vec![2]);
    }

    #[test]
    fn thumbnail_window_stays_put_while_the_page_is_inside_it() {
        // Navigating inside the window must not move it: no rebuild, no
        // re-parse (B8).
        assert_eq!(thumbnail_window_start(0, 5, 477, false, false, false), 0);
        assert_eq!(thumbnail_window_start(0, 8, 477, false, false, false), 0);
    }

    #[test]
    fn thumbnail_window_recenters_when_the_page_leaves_it() {
        assert_eq!(thumbnail_window_start(0, 9, 477, false, false, false), 9);
        assert_eq!(thumbnail_window_start(9, 3, 477, false, false, false), 3);
    }

    #[test]
    fn thumbnail_window_recenters_on_document_or_rotation_change() {
        assert_eq!(thumbnail_window_start(9, 2, 477, true, false, false), 2);
        assert_eq!(thumbnail_window_start(9, 2, 477, false, true, false), 2);
    }

    #[test]
    fn thumbnail_window_keeps_an_explicitly_moved_window() {
        // The window-shift buttons move the window even when the current
        // page is outside it (B32).
        assert_eq!(thumbnail_window_start(9, 0, 477, false, false, true), 9);
        assert_eq!(thumbnail_window_start(0, 0, 0, false, false, false), 0);
    }

    #[test]
    fn thumbnail_worker_permits_are_returned_on_drop() {
        let pool = Arc::new(ThumbnailWorkerPool::new());
        let generation = AtomicU64::new(1);
        {
            let _permit = pool.acquire(&generation, 1).expect("first slot");
            let _second = pool.acquire(&generation, 1).expect("second slot");
            let _third = pool.acquire(&generation, 1).expect("third slot");
            assert_eq!(*pool.active.lock().unwrap(), 3);
        }
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn thumbnail_worker_acquire_gives_up_on_a_new_generation() {
        let pool = Arc::new(ThumbnailWorkerPool::new());
        let generation = AtomicU64::new(1);
        // Fill all slots, then change the generation: a waiter must not
        // take a slot for the obsolete generation.
        let _first = pool.acquire(&generation, 1).expect("slot");
        let _second = pool.acquire(&generation, 1).expect("slot");
        let _third = pool.acquire(&generation, 1).expect("slot");
        generation.store(2, Ordering::Relaxed);
        pool.cancel_all();
        let pool_for_waiter = Arc::clone(&pool);
        let handle = std::thread::spawn(move || pool_for_waiter.acquire(&generation, 1));
        assert!(handle.join().expect("waiter").is_none());
    }
}
