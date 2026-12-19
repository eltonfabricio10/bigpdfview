use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::gio;
use gtk4::gio::prelude::*;
use gtk4::glib::translate::ToGlibPtr;
use poppler::{Document, Page};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;

const RENDER_SCALE_LIMIT: f64 = 4.0;
const PAGE_MEMORY_LIMIT_BYTES: usize = 128 * 1024 * 1024;
/// Bounds the queued prefetches per owner (tab): the ±2 neighbours of
/// the current page. Visible companions have their own priority queue
/// with the same per-owner bound, so one tab cannot flood the worker
/// ahead of another tab's page.
const MAX_PENDING_PREFETCHES: usize = 4;
const MAX_PENDING_COMPANIONS: usize = 4;
const MAX_TOTAL_PREFETCHES: usize = 12;
/// Bounds how many rendered pages can wait undelivered to the UI. Without
/// a bound, a burst of obsolete renders could pile up in memory (B14).
const RESPONSE_CHANNEL_CAPACITY: usize = 16;
const MAX_PDF_FILE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RenderRequest {
    /// Controller (tab) that asked for this page. The renderer and its
    /// worker are shared by every tab; the owner routes the response
    /// back to the tab that asked, and only to it.
    pub owner: u64,
    pub path: PathBuf,
    pub page_index: i32,
    pub scale: f64,
    pub rotation: i32,
    pub generation: u64,
    pub prefetch: bool,
    /// Explicit and visible-companion pages take the Poppler lock as
    /// priority work; background prefetch yields to them.
    pub priority: bool,
}

impl RenderRequest {
    /// Same page at the same scale/rotation for the same owner: a
    /// queued duplicate, or a finished render that satisfies a pending
    /// explicit request.
    fn same_page_as(&self, other: &RenderRequest) -> bool {
        self.owner == other.owner
            && self.path == other.path
            && self.page_index == other.page_index
            && self.rotation == other.rotation
            && (self.scale * 1000.0).round() == (other.scale * 1000.0).round()
    }
}

#[derive(Debug)]
pub struct RenderedPage {
    pub generation: u64,
    pub path: PathBuf,
    pub scale: f64,
    pub rotation: i32,
    pub prefetch: bool,
    pub page_index: i32,
    pub page_count: i32,
    pub page_width_points: f64,
    pub page_height_points: f64,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub pixels: Vec<u8>,
}

#[derive(Debug)]
pub struct RenderError {
    pub generation: u64,
    pub message: String,
}

#[derive(Debug)]
pub enum RenderResult {
    Page(RenderedPage),
    Error(RenderError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub title: String,
    pub page_index: i32,
    pub depth: u32,
}

#[cfg(test)]
pub fn document_outline(path: &PathBuf) -> Result<Vec<OutlineEntry>, String> {
    document_outline_cancellable(path, || false)
}

pub fn document_outline_cancellable<F>(
    path: &PathBuf,
    is_cancelled: F,
) -> Result<Vec<OutlineEntry>, String>
where
    F: Fn() -> bool,
{
    let document = load_document_low_priority(path)?;
    let guard = crate::poppler_lock::lock_low_priority();
    let mut entries = Vec::new();

    unsafe {
        let document_ptr = document.to_glib_none().0;
        let root = poppler::ffi::poppler_index_iter_new(document_ptr);
        if root.is_null() {
            return Ok(entries);
        }
        collect_outline_entries(document_ptr, root, 0, &mut entries, &is_cancelled);
        poppler::ffi::poppler_index_iter_free(root);
    }
    // Release the lock before the document drops (its Drop re-takes it).
    drop(guard);
    drop(document);

    Ok(entries)
}

#[cfg(test)]
pub fn render_page_thumbnail(
    path: &PathBuf,
    page_index: i32,
    rotation: i32,
    max_edge_px: i32,
) -> Result<ImageSurface, String> {
    render_page_thumbnail_cancellable(path, page_index, rotation, max_edge_px, || false)
}

pub fn render_page_thumbnail_cancellable<F>(
    path: &PathBuf,
    page_index: i32,
    rotation: i32,
    max_edge_px: i32,
    is_cancelled: F,
) -> Result<ImageSurface, String>
where
    F: Fn() -> bool,
{
    let document = load_document_low_priority(path)?;
    let guard = crate::poppler_lock::lock_low_priority();
    if is_cancelled() {
        return Err("Miniatura cancelada.".into());
    }
    let page_count = document.n_pages();
    if page_index < 0 || page_index >= page_count {
        return Err(format!("A página {} não existe.", page_index + 1));
    }
    let page = document
        .page(page_index)
        .ok_or_else(|| format!("A página {} não existe.", page_index + 1))?;
    let (page_width_points, page_height_points) = page.size();
    let rotation = normalize_rotation(rotation);
    let (rotated_width, rotated_height) =
        rotated_page_dimensions(page_width_points, page_height_points, rotation);

    let scale = thumbnail_scale(rotated_width, rotated_height, max_edge_px)?;
    let width = (rotated_width * scale).ceil() as i32;
    let height = (rotated_height * scale).ceil() as i32;
    if width <= 0 || height <= 0 {
        return Err("A página do PDF tem dimensões inválidas.".into());
    }

    let surface =
        ImageSurface::create(Format::ARgb32, width, height).map_err(|error| error.to_string())?;
    let context = Context::new(&surface).map_err(|error| error.to_string())?;
    // Opaque white page background in the raster itself: Poppler
    // leaves unpainted areas transparent, and the draw function no
    // longer fills white under the page (overdraw).
    context.set_source_rgb(1.0, 1.0, 1.0);
    context.paint().map_err(|error| error.to_string())?;
    let angle = rotation as f64 * std::f64::consts::PI / 180.0;
    context.translate(width as f64 / 2.0, height as f64 / 2.0);
    context.rotate(angle);
    context.translate(
        -page_width_points * scale / 2.0,
        -page_height_points * scale / 2.0,
    );
    context.scale(scale, scale);
    page.render(&context);
    surface.flush();
    drop(context);
    drop(page);
    drop(guard);
    drop(document);

    Ok(surface)
}

/// A pathological outline (deep nesting or tens of thousands of
/// entries) must not recurse forever or grow the sidebar without bound
/// (B31). Real documents nest a handful of levels; 64 is generous.
const MAX_OUTLINE_DEPTH: u32 = 64;
const MAX_OUTLINE_ENTRIES: usize = 10_000;

unsafe fn collect_outline_entries(
    document: *mut poppler::ffi::PopplerDocument,
    iter: *mut poppler::ffi::PopplerIndexIter,
    depth: u32,
    entries: &mut Vec<OutlineEntry>,
    is_cancelled: &impl Fn() -> bool,
) {
    loop {
        if is_cancelled() || depth > MAX_OUTLINE_DEPTH || entries.len() >= MAX_OUTLINE_ENTRIES {
            break;
        }
        if let Some(entry) = outline_entry_from_iter(document, iter, depth) {
            entries.push(entry);
        }

        let child = poppler::ffi::poppler_index_iter_get_child(iter);
        if !child.is_null() {
            collect_outline_entries(document, child, depth + 1, entries, is_cancelled);
            poppler::ffi::poppler_index_iter_free(child);
        }

        if poppler::ffi::poppler_index_iter_next(iter) == 0 {
            break;
        }
    }
}

unsafe fn outline_entry_from_iter(
    document: *mut poppler::ffi::PopplerDocument,
    iter: *mut poppler::ffi::PopplerIndexIter,
    depth: u32,
) -> Option<OutlineEntry> {
    let action = poppler::ffi::poppler_index_iter_get_action(iter);
    if action.is_null() {
        return None;
    }

    let any = (*action).any;
    let title = if any.title.is_null() {
        "Section".to_string()
    } else {
        let value = CStr::from_ptr(any.title)
            .to_string_lossy()
            .trim()
            .to_string();
        if value.is_empty() {
            "Section".to_string()
        } else {
            value
        }
    };

    let page_index = if any.type_ == poppler::ffi::POPPLER_ACTION_GOTO_DEST {
        let goto_dest = (*action).goto_dest;
        if goto_dest.dest.is_null() {
            None
        } else {
            let dest = &*goto_dest.dest;
            // Named destinations carry no page number until resolved
            // against the document: real-world PDFs (e.g. the
            // Ghostscript docs) use them for the whole outline, and
            // without this every entry pointed at page 1.
            let page_num = if dest.type_ == poppler::ffi::POPPLER_DEST_NAMED
                && !dest.named_dest.is_null()
            {
                let resolved = poppler::ffi::poppler_document_find_dest(document, dest.named_dest);
                if resolved.is_null() {
                    None
                } else {
                    let page_num = (*resolved).page_num;
                    poppler::ffi::poppler_dest_free(resolved);
                    Some(page_num)
                }
            } else {
                Some(dest.page_num)
            };
            page_num.map(|page_num| (page_num - 1).max(0))
        }
    } else {
        None
    };

    poppler::ffi::poppler_action_free(action);
    page_index.map(|page_index| OutlineEntry {
        title,
        page_index,
        depth,
    })
}

#[allow(dead_code)]
pub fn find_text_in_page(path: &PathBuf, page_index: i32, query: &str) -> Result<usize, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }

    let document = load_document_low_priority(path)?;
    // B1: `page()` and `find_text()` touch Poppler state and must run
    // under the global lock, like every other Poppler call.
    let guard = crate::poppler_lock::lock_low_priority();
    let page = document
        .page(page_index)
        .ok_or_else(|| format!("A página {} não existe.", page_index + 1))?;
    let count = page.find_text(trimmed).len();
    drop(page);
    drop(guard);
    drop(document);
    Ok(count)
}

#[allow(dead_code)]
pub fn find_text_rectangles_in_page(
    path: &PathBuf,
    page_index: i32,
    query: &str,
) -> Result<Vec<(f64, f64, f64, f64)>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let document = load_document_low_priority(path)?;
    // B1: see `find_text_in_page`.
    let guard = crate::poppler_lock::lock_low_priority();
    let page = document
        .page(page_index)
        .ok_or_else(|| format!("A página {} não existe.", page_index + 1))?;
    let rectangles = page
        .find_text(trimmed)
        .into_iter()
        .map(|rect| (rect.x1(), rect.y1(), rect.x2(), rect.y2()))
        .collect();
    drop(page);
    drop(guard);
    drop(document);
    Ok(rectangles)
}

#[derive(Clone, Debug, PartialEq)]
pub struct DocumentTextMatch {
    pub page_index: i32,
    pub rect: (f64, f64, f64, f64),
}

pub struct DocumentSearchResult {
    pub matches: Vec<DocumentTextMatch>,
    pub truncated: bool,
}

const MAX_DOCUMENT_SEARCH_RESULTS: usize = 1_000;

pub fn find_text_rectangles_in_document_cancellable<F, P>(
    path: &PathBuf,
    query: &str,
    options: poppler::FindFlags,
    is_cancelled: F,
    mut on_progress: P,
) -> Result<DocumentSearchResult, String>
where
    F: Fn() -> bool,
    P: FnMut(i32, i32),
{
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(DocumentSearchResult {
            matches: Vec::new(),
            truncated: false,
        });
    }

    let document = load_document_low_priority(path)?;
    let result = (|| {
        let page_count = {
            let _guard = crate::poppler_lock::lock_low_priority();
            document.n_pages()
        };
        let mut matches = Vec::new();
        let mut truncated = false;
        'pages: for page_index in 0..page_count {
            if is_cancelled() {
                return Ok(DocumentSearchResult {
                    matches,
                    truncated: false,
                });
            }
            // One page per lock slice, as low-priority work: a page the
            // user asked to see yields ahead of the next search slice
            // instead of starving behind release/re-take cycles.
            let guard = crate::poppler_lock::lock_low_priority();
            if let Some(page) = document.page(page_index) {
                for rect in page.find_text_with_options(trimmed, options) {
                    if matches.len() == MAX_DOCUMENT_SEARCH_RESULTS {
                        truncated = true;
                        break 'pages;
                    }
                    matches.push(DocumentTextMatch {
                        page_index,
                        rect: (rect.x1(), rect.y1(), rect.x2(), rect.y2()),
                    });
                }
                drop(page);
            }
            drop(guard);
            crate::poppler_lock::yield_to_priority();
            // Progress every 25 pages (and at the end): a status update
            // per page churns layout on the GTK thread for nothing.
            if (page_index + 1) % 25 == 0 || page_index + 1 == page_count {
                on_progress(page_index + 1, page_count);
            }
        }
        Ok(DocumentSearchResult { matches, truncated })
    })();
    drop(document);
    result
}

#[derive(Default)]
struct PendingState {
    /// Explicit page requests, at most one per owner (tab): a newer
    /// request from the same tab replaces its own, never another
    /// tab's pending page.
    explicit: VecDeque<RenderRequest>,
    /// Visible companion pages (two-page / split / continuous range):
    /// ahead of background prefetch, behind explicit requests.
    companions: VecDeque<RenderRequest>,
    /// Background ±2 prefetch, lowest priority.
    prefetches: VecDeque<RenderRequest>,
    /// The request the worker is rendering right now, so prefetch can
    /// dedupe against it instead of rendering the same page twice.
    in_flight: Option<RenderRequest>,
    /// Files that changed on disk: the worker must drop its open
    /// document for them before the next render, or it would keep
    /// showing the old content (the UI cache alone was not enough).
    reload_paths: HashSet<PathBuf>,
    stopped: bool,
    #[cfg(test)]
    die: bool,
}

impl PendingState {
    fn has_work_for(&self, owner: u64) -> bool {
        self.explicit.iter().any(|request| request.owner == owner)
            || self.companions.iter().any(|request| request.owner == owner)
            || self.prefetches.iter().any(|request| request.owner == owner)
            || self
                .in_flight
                .as_ref()
                .is_some_and(|request| request.owner == owner)
    }

    fn is_queued_or_in_flight(&self, candidate: &RenderRequest) -> bool {
        self.explicit
            .iter()
            .chain(self.companions.iter())
            .chain(self.prefetches.iter())
            .any(|request| request.same_page_as(candidate))
            || self
                .in_flight
                .as_ref()
                .is_some_and(|request| request.same_page_as(candidate))
    }

    fn remove_owner_work(&mut self, owner: u64) {
        self.explicit.retain(|request| request.owner != owner);
        self.companions.retain(|request| request.owner != owner);
        self.prefetches.retain(|request| request.owner != owner);
    }
}

/// Response channels keyed by owner (tab), shared with the worker.
/// A result is only ever sent to the tab that asked for it; a tab
/// whose poll is busy can no longer consume and discard another
/// tab's page.
#[derive(Default)]
struct ResponseRoutes {
    senders: HashMap<u64, mpsc::SyncSender<RenderResult>>,
    /// Results sent but not yet picked up by the owner's poll, so the
    /// poll loop stays alive until they are delivered (a finished
    /// render must not sit in the channel with nobody draining it).
    undelivered: HashMap<u64, usize>,
}

type SharedRoutes = Arc<Mutex<ResponseRoutes>>;

fn lock_routes(routes: &SharedRoutes) -> std::sync::MutexGuard<'_, ResponseRoutes> {
    routes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn route_result(routes: &SharedRoutes, owner: u64, result: RenderResult) {
    let sender = {
        let mut routes = lock_routes(routes);
        match routes.senders.get(&owner).cloned() {
            Some(sender) => {
                *routes.undelivered.entry(owner).or_insert(0) += 1;
                sender
            }
            // The tab closed while rendering: drop the result instead
            // of blocking the shared worker on a dead channel.
            None => return,
        }
    };
    if sender.send(result).is_err() {
        let mut routes = lock_routes(routes);
        if let Some(count) = routes.undelivered.get_mut(&owner) {
            *count = count.saturating_sub(1);
        }
        routes.senders.remove(&owner);
    }
}

/// Background page request for one owner (tab).
#[derive(Clone, Debug)]
pub struct PrefetchRequest {
    pub owner: u64,
    pub path: PathBuf,
    pub scale: f64,
    pub generation: u64,
    pub rotation: i32,
    /// On screen now (companion) vs ±2 background prefetch.
    pub visible_companion: bool,
}

/// The shared render service: one worker thread for the whole window,
/// with per-owner (per-tab) queues and response routing. Closing a
/// tab unregisters its owner; the worker itself only stops when the
/// application closes (`shutdown`) or the service is dropped.
pub struct PdfRenderer {
    pending: Arc<(Mutex<PendingState>, Condvar)>,
    routes: SharedRoutes,
    receivers: Mutex<HashMap<u64, mpsc::Receiver<RenderResult>>>,
    /// The worker thread handle (B3): the old code discarded it, so a
    /// dead worker failed silently and renders queued forever. Keeping
    /// the handle lets the poll loop detect the death, warn the user
    /// and restart the worker.
    worker: RefCell<Option<thread::JoinHandle<()>>>,
    next_generation: AtomicU64,
}

fn lock_pending(
    pending: &Arc<(Mutex<PendingState>, Condvar)>,
) -> std::sync::MutexGuard<'_, PendingState> {
    // Recover a poisoned queue like the Poppler lock (B13): ignoring
    // the error used to drop requests silently and hang the UI.
    pending
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl PdfRenderer {
    pub fn new() -> Result<Self, std::io::Error> {
        let pending = Arc::new((Mutex::new(PendingState::default()), Condvar::new()));
        let routes: SharedRoutes = Arc::new(Mutex::new(ResponseRoutes::default()));
        let worker_pending = Arc::clone(&pending);
        let worker_routes = Arc::clone(&routes);

        let worker = thread::Builder::new()
            .name("gpdfview-renderer".into())
            .spawn(move || render_worker(worker_pending, worker_routes))?;
        Ok(Self {
            pending,
            routes,
            receivers: Mutex::new(HashMap::new()),
            worker: RefCell::new(Some(worker)),
            next_generation: AtomicU64::new(1),
        })
    }

    /// Registers a tab as a response owner. Idempotent.
    pub fn register_owner(&self, owner: u64) {
        let mut receivers = self
            .receivers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if receivers.contains_key(&owner) {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(RESPONSE_CHANNEL_CAPACITY);
        lock_routes(&self.routes).senders.insert(owner, sender);
        receivers.insert(owner, receiver);
    }

    /// Unregisters a tab (it closed): its queued work is dropped and
    /// late results for it are discarded by the worker. Other tabs
    /// and the shared worker are unaffected.
    pub fn unregister_owner(&self, owner: u64) {
        {
            let mut state = lock_pending(&self.pending);
            state.remove_owner_work(owner);
            self.pending.1.notify_one();
        }
        {
            let mut routes = lock_routes(&self.routes);
            routes.senders.remove(&owner);
            routes.undelivered.remove(&owner);
        }
        self.receivers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&owner);
    }

    /// True while the render worker thread is alive.
    pub fn worker_alive(&self) -> bool {
        self.worker
            .borrow()
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }

    /// Restarts a dead worker, keeping the pending queues and the
    /// per-owner response routes: work queued while the worker was
    /// dead is picked up by the new one. Does nothing when the worker
    /// is alive, and refuses when the renderer was shut down (the new
    /// worker would exit immediately). The caller shows the error
    /// instead of waiting forever for a render that will never come
    /// (B3).
    pub fn restart_worker(&self) -> Result<(), String> {
        if self.worker_alive() {
            return Ok(());
        }
        if lock_pending(&self.pending).stopped {
            return Err("O renderizador foi encerrado.".to_string());
        }
        // Drop the finished handle so a second death is detected again.
        self.worker.borrow_mut().take();
        let worker_pending = Arc::clone(&self.pending);
        let worker_routes = Arc::clone(&self.routes);
        match thread::Builder::new()
            .name("gpdfview-renderer".into())
            .spawn(move || render_worker(worker_pending, worker_routes))
        {
            Ok(worker) => {
                *self.worker.borrow_mut() = Some(worker);
                Ok(())
            }
            Err(error) => Err(format!(
                "Não foi possível reiniciar o renderizador: {error}"
            )),
        }
    }

    /// Drops every queued request of one owner (document closed or
    /// replaced in that tab) and returns a fresh generation. Other
    /// tabs' work is untouched.
    pub fn invalidate(&self, owner: u64) -> u64 {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let mut state = lock_pending(&self.pending);
        state.remove_owner_work(owner);
        self.pending.1.notify_one();
        generation
    }

    /// Drops only the owner's pending explicit request, keeping its
    /// companion/prefetch work: navigating to a cached page must not
    /// throw away prefetches that are still useful.
    pub fn cancel_explicit(&self, owner: u64) {
        let mut state = lock_pending(&self.pending);
        state.explicit.retain(|request| request.owner != owner);
        self.pending.1.notify_one();
    }

    /// The file changed on disk: queued background work for it is
    /// stale, and the worker must re-open it before rendering again.
    pub fn reload_document(&self, path: &Path) {
        let mut state = lock_pending(&self.pending);
        state.reload_paths.insert(path.to_path_buf());
        state.companions.retain(|request| request.path != path);
        state.prefetches.retain(|request| request.path != path);
        self.pending.1.notify_one();
    }

    /// Stops the shared worker. Application shutdown only — closing a
    /// tab unregisters its owner instead.
    pub fn shutdown(&self) {
        let mut state = lock_pending(&self.pending);
        state.stopped = true;
        state.explicit.clear();
        state.companions.clear();
        state.prefetches.clear();
        self.pending.1.notify_one();
    }

    pub fn request(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
    ) -> u64 {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let request = RenderRequest {
            owner,
            path,
            page_index,
            scale: sanitize_request_scale(scale),
            rotation: normalize_rotation(rotation),
            generation,
            prefetch: false,
            priority: true,
        };
        let mut state = lock_pending(&self.pending);
        if state.stopped {
            return generation;
        }
        // Replace only this owner's explicit request. Its queued
        // companion/prefetch pages survive when they still match the
        // new page's document/scale/rotation (navigating one page
        // over keeps the neighbours); other tabs are untouched.
        state.explicit.retain(|queued| queued.owner != owner);
        let still_useful = |queued: &RenderRequest| {
            queued.owner != owner
                || (queued.path == request.path
                    && queued.rotation == request.rotation
                    && (queued.scale * 1000.0).round() == (request.scale * 1000.0).round())
        };
        state.companions.retain(still_useful);
        state.prefetches.retain(still_useful);
        state.explicit.push_back(request);
        self.pending.1.notify_one();
        generation
    }

    /// Queues background pages for one owner. Visible companion
    /// pages (on screen now) go to the priority companion queue;
    /// plain prefetch goes last. Pages already queued or rendering
    /// for this owner are skipped — the caller additionally filters
    /// out pages already in its cache.
    pub fn prefetch(&self, request: &PrefetchRequest, page_indices: &[i32]) {
        let PrefetchRequest {
            owner,
            path,
            scale,
            generation,
            rotation,
            visible_companion,
        } = request.clone();
        let scale = sanitize_request_scale(scale);
        let rotation = normalize_rotation(rotation);
        let mut state = lock_pending(&self.pending);
        if state.stopped {
            return;
        }
        for &page_index in page_indices {
            let candidate = RenderRequest {
                owner,
                path: path.clone(),
                page_index,
                scale,
                rotation,
                generation,
                prefetch: true,
                priority: visible_companion,
            };
            if state.is_queued_or_in_flight(&candidate) {
                continue;
            }
            if visible_companion {
                state.companions.push_back(candidate);
                while state
                    .companions
                    .iter()
                    .filter(|request| request.owner == owner)
                    .count()
                    > MAX_PENDING_COMPANIONS
                {
                    if let Some(position) = state
                        .companions
                        .iter()
                        .position(|request| request.owner == owner)
                    {
                        state.companions.remove(position);
                    } else {
                        break;
                    }
                }
            } else {
                state.prefetches.push_back(candidate);
                while state
                    .prefetches
                    .iter()
                    .filter(|request| request.owner == owner)
                    .count()
                    > MAX_PENDING_PREFETCHES
                {
                    if let Some(position) = state
                        .prefetches
                        .iter()
                        .position(|request| request.owner == owner)
                    {
                        state.prefetches.remove(position);
                    } else {
                        break;
                    }
                }
                while state.prefetches.len() > MAX_TOTAL_PREFETCHES {
                    state.prefetches.pop_front();
                }
            }
        }
        self.pending.1.notify_one();
    }

    /// True while this owner has queued/rendering work or a result
    /// waiting to be picked up: its poll loop must stay alive.
    pub fn has_pending_work(&self, owner: u64) -> bool {
        if lock_pending(&self.pending).has_work_for(owner) {
            return true;
        }
        lock_routes(&self.routes)
            .undelivered
            .get(&owner)
            .is_some_and(|count| *count > 0)
    }

    pub fn try_recv(&self, owner: u64) -> Result<RenderResult, mpsc::TryRecvError> {
        let result = {
            let receivers = self
                .receivers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match receivers.get(&owner) {
                Some(receiver) => receiver.try_recv(),
                None => Err(mpsc::TryRecvError::Disconnected),
            }
        };
        if result.is_ok() {
            let mut routes = lock_routes(&self.routes);
            if let Some(count) = routes.undelivered.get_mut(&owner) {
                *count = count.saturating_sub(1);
            }
        }
        result
    }

    /// Test-only: makes the worker thread exit, simulating a crash.
    #[cfg(test)]
    pub fn kill_worker_for_test(&self) {
        let mut state = lock_pending(&self.pending);
        state.die = true;
        self.pending.1.notify_one();
    }
}

fn sanitize_request_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(0.1, RENDER_SCALE_LIMIT)
    } else {
        1.0
    }
}

impl Drop for PdfRenderer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The scale the engine will actually render at for the given page size and
/// requested scale: the memory budget may reduce it. `request_render` must
/// use this same value for the cache key, or a render stored under the
/// reduced scale would never be found again (B57).
pub(crate) fn effective_render_scale(
    requested_scale: f64,
    rotated_width_points: f64,
    rotated_height_points: f64,
) -> f64 {
    choose_render_scale(rotated_width_points, rotated_height_points, requested_scale)
        .unwrap_or_else(|_| requested_scale.clamp(0.1, RENDER_SCALE_LIMIT))
}

/// Unrotated page sizes (width, height) in points, in document order. Read
/// once per document open on a background thread so continuous mode can lay
/// out heterogeneous pages without assuming a uniform height (M1).
pub(crate) fn document_page_sizes(path: &PathBuf) -> Result<Vec<(f64, f64)>, String> {
    let document = load_document_low_priority(path)?;
    let page_count = {
        let _guard = crate::poppler_lock::lock_low_priority();
        document.n_pages()
    };
    let mut sizes = Vec::with_capacity(page_count.max(0) as usize);
    // Sliced low-priority work: release the lock every 64 pages so a
    // page the user asked for is never stuck behind the whole table.
    let mut index = 0;
    while index < page_count {
        let guard = crate::poppler_lock::lock_low_priority();
        let chunk_end = (index + 64).min(page_count);
        while index < chunk_end {
            let Some(page) = document.page(index) else {
                drop(guard);
                drop(document);
                return Ok(sizes);
            };
            sizes.push(page.size());
            drop(page);
            index += 1;
        }
        drop(guard);
        crate::poppler_lock::yield_to_priority();
    }
    drop(document);
    Ok(sizes)
}

/// Decides what happens to a finished render when a newer explicit
/// request from the same owner arrived while it was rendering:
///
/// - If the pending request asks for exactly this page, the finished
///   render *is* the answer: deliver it as the explicit result
///   (generation updated, pending request consumed) instead of
///   discarding it and rendering the same page again.
/// - If the pending request asks for something else and this was an
///   explicit render, it is obsolete: drop it.
/// - Prefetch/companion results are always delivered: the page is
///   still useful in the owner's cache even if navigation moved on.
fn classify_delivery(
    state: &mut PendingState,
    request: &RenderRequest,
    result: RenderResult,
) -> Option<RenderResult> {
    let pending_position = state
        .explicit
        .iter()
        .position(|queued| queued.owner == request.owner);
    let Some(position) = pending_position else {
        return Some(result);
    };
    if let RenderResult::Page(page) = &result {
        let pending = &state.explicit[position];
        let matches_pending = pending.path == page.path
            && pending.page_index == page.page_index
            && pending.rotation == page.rotation
            && (pending.scale * 1000.0).round() == (page.scale * 1000.0).round();
        if matches_pending {
            let pending = state.explicit.remove(position).expect("position checked");
            let mut page = match result {
                RenderResult::Page(page) => page,
                RenderResult::Error(_) => unreachable!(),
            };
            page.generation = pending.generation;
            page.prefetch = false;
            return Some(RenderResult::Page(page));
        }
    }
    if request.prefetch {
        Some(result)
    } else {
        None
    }
}

fn render_worker(pending: Arc<(Mutex<PendingState>, Condvar)>, routes: SharedRoutes) {
    let mut current_path: Option<PathBuf> = None;
    let mut current_document: Option<crate::poppler_lock::LockedDocument> = None;

    loop {
        let request = {
            let (lock, wake) = &*pending;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

            while state.explicit.is_empty()
                && state.companions.is_empty()
                && state.prefetches.is_empty()
                && !state.stopped
            {
                #[cfg(test)]
                if state.die {
                    break;
                }
                state = wake
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }

            #[cfg(test)]
            if state.die {
                state.die = false;
                drop(state);
                drop(current_document.take());
                return;
            }
            if state.stopped {
                drop(state);
                drop(current_document.take());
                return;
            }
            // Priority order: explicit pages first, then visible
            // companions, then background prefetch.
            let Some(request) = state
                .explicit
                .pop_front()
                .or_else(|| state.companions.pop_front())
                .or_else(|| state.prefetches.pop_front())
            else {
                continue;
            };
            // The file changed on disk since the document was opened:
            // drop it so the next render re-opens the new content.
            let reload_current = current_path
                .as_ref()
                .is_some_and(|path| state.reload_paths.contains(path));
            if reload_current {
                if let Some(path) = current_path.take() {
                    state.reload_paths.remove(&path);
                }
                drop(state);
                drop(current_document.take());
                state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            state.in_flight = Some(request.clone());
            request
        };

        let result = if current_path.as_ref() != Some(&request.path) {
            let loaded = if request.priority {
                load_document_priority(&request.path)
            } else {
                load_document_low_priority(&request.path)
            };
            match loaded {
                Ok(document) => {
                    current_path = Some(request.path.clone());
                    drop(current_document.take());
                    current_document = Some(document);
                    match current_document.as_ref() {
                        Some(document) => render_page(document, &request),
                        None => Err("O documento PDF não está aberto.".to_string()),
                    }
                }
                Err(message) => Err(message),
            }
        } else if let Some(document) = current_document.as_ref() {
            render_page(document, &request)
        } else {
            Err("O documento PDF não está aberto.".to_string())
        };

        let response = match result {
            Ok(page) => RenderResult::Page(page),
            Err(message) => RenderResult::Error(RenderError {
                generation: request.generation,
                message,
            }),
        };

        let delivery = {
            let mut state = lock_pending(&pending);
            state.in_flight = None;
            classify_delivery(&mut state, &request, response)
        };
        if let Some(response) = delivery {
            route_result(&routes, request.owner, response);
        }
    }
}

fn open_document(
    path: &PathBuf,
    priority: Option<bool>,
) -> Result<crate::poppler_lock::LockedDocument, String> {
    validate_pdf_path(path)?;
    let _guard = match priority {
        Some(true) => crate::poppler_lock::lock_priority(),
        Some(false) => crate::poppler_lock::lock_low_priority(),
        None => crate::poppler_lock::lock(),
    };
    let file = gio::File::for_path(path);
    Document::from_file(&file.uri(), None)
        .map(crate::poppler_lock::LockedDocument::new)
        .map_err(|error| error.to_string())
}

fn load_document(path: &PathBuf) -> Result<crate::poppler_lock::LockedDocument, String> {
    open_document(path, None)
}

fn load_document_priority(path: &PathBuf) -> Result<crate::poppler_lock::LockedDocument, String> {
    open_document(path, Some(true))
}

fn load_document_low_priority(
    path: &PathBuf,
) -> Result<crate::poppler_lock::LockedDocument, String> {
    open_document(path, Some(false))
}

pub(crate) fn validate_pdf_path(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!(
            "{} não é um arquivo PDF local legível.",
            path.display()
        ));
    }
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
    {
        return Err("O arquivo selecionado não tem extensão PDF.".to_string());
    }
    let metadata = path
        .metadata()
        .map_err(|error| format!("Não foi possível consultar o PDF: {error}"))?;
    if metadata.len() == 0 {
        return Err("O arquivo PDF está vazio.".to_string());
    }
    if metadata.len() > MAX_PDF_FILE_BYTES {
        return Err(format!(
            "O PDF excede o limite operacional de {} MiB.",
            MAX_PDF_FILE_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Validates a PDF's content before opening it (B10): the old
/// `validate_pdf_path` only checked existence, extension and size, so
/// a corrupt file was recorded in Recentes and only failed later, in
/// the render worker, with a generic message. This checks the `%PDF`
/// magic and parses the document once; encrypted files get a clear
/// message instead of a cryptic render error (password support
/// itself, B2/F1, is separate work).
pub(crate) fn validate_pdf_content(path: &Path) -> Result<(), String> {
    validate_pdf_path(path)?;
    let mut header = [0u8; 5];
    {
        use std::io::Read;
        let mut file = std::fs::File::open(path)
            .map_err(|error| format!("Não foi possível ler o PDF: {error}"))?;
        file.read_exact(&mut header)
            .map_err(|_| "O arquivo está vazio ou não é um PDF válido.".to_string())?;
    }
    if &header != b"%PDF-" {
        return Err("O arquivo não é um PDF válido (não começa com %PDF-).".to_string());
    }
    match load_document(&path.to_path_buf()) {
        Ok(_) => Ok(()),
        Err(message) => {
            let lower = message.to_lowercase();
            if lower.contains("encrypt") || lower.contains("password") || lower.contains("senha") {
                Err("Este PDF está protegido por senha. A abertura de PDFs com senha ainda não é suportada.".to_string())
            } else {
                Err(format!(
                    "O arquivo não é um PDF válido ou está corrompido: {message}"
                ))
            }
        }
    }
}

pub fn document_properties(path: &PathBuf) -> Result<Vec<(String, String)>, String> {
    let document = load_document_low_priority(path)?;
    let guard = crate::poppler_lock::lock_low_priority();
    let fallback_title = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "Documento PDF".to_string());
    let text = |value: Option<gtk4::glib::GString>| {
        value
            .map(|value| value.to_string())
            .filter(|value| !value.trim().is_empty())
    };
    let page_count = document.n_pages();
    // Tamanho da primeira página: é o que se confere antes de
    // imprimir (A4, Carta, outro).
    let page_size = document.page(0).map(|page| {
        let (width_points, height_points) = page.size();
        let width_mm = width_points * 25.4 / 72.0;
        let height_mm = height_points * 25.4 / 72.0;
        let paper = paper_name(width_mm, height_mm);
        match paper {
            Some(name) => format!("{name} ({width_mm:.0} × {height_mm:.0} mm)"),
            None => format!("{width_mm:.0} × {height_mm:.0} mm"),
        }
    });
    let mut properties: Vec<(String, String)> = [
        ("Título", text(document.title()).or(Some(fallback_title))),
        ("Autor", text(document.author())),
        ("Assunto", text(document.subject())),
        ("Criado por", text(document.creator())),
        ("Produzido por", text(document.producer())),
        ("Páginas", Some(page_count.to_string())),
        ("Tamanho da página", page_size),
        ("Versão do PDF", text(document.pdf_version_string())),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.map(|value| (label.to_string(), value.trim().to_string())))
    .collect();
    if let Ok(metadata) = std::fs::metadata(path) {
        properties.push((
            "Tamanho do arquivo".to_string(),
            human_file_size(metadata.len()),
        ));
    }
    properties.push(("Arquivo".to_string(), path.display().to_string()));
    drop(guard);
    drop(document);
    Ok(properties)
}

/// Nome do papel pelo tamanho em mm (retrato ou paisagem), com
/// tolerância de 3 mm. `None` para tamanho fora do comum.
fn paper_name(width_mm: f64, height_mm: f64) -> Option<&'static str> {
    let (short, long) = if width_mm <= height_mm {
        (width_mm, height_mm)
    } else {
        (height_mm, width_mm)
    };
    for (name, paper_short, paper_long) in [
        ("A5", 148.0, 210.0),
        ("A4", 210.0, 297.0),
        ("A3", 297.0, 420.0),
        ("Carta", 216.0, 279.0),
        ("Ofício", 216.0, 356.0),
    ] {
        if (short - paper_short).abs() <= 3.0 && (long - paper_long).abs() <= 3.0 {
            return Some(name);
        }
    }
    None
}

fn human_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)).replace('.', ",")
    }
}

fn normalize_rotation(rotation: i32) -> i32 {
    // B53: `rem_euclid(360)` never returns 360, so the old branch was dead.
    rotation.rem_euclid(360)
}

fn rotated_page_dimensions(width_points: f64, height_points: f64, rotation: i32) -> (f64, f64) {
    match normalize_rotation(rotation) {
        90 | 270 => (height_points, width_points),
        _ => (width_points, height_points),
    }
}

fn render_page(document: &Document, request: &RenderRequest) -> Result<RenderedPage, String> {
    // Explicit/companion pages take the lock as priority work so
    // background slices yield to them; prefetch yields.
    let guard = if request.priority {
        crate::poppler_lock::lock_priority()
    } else {
        crate::poppler_lock::lock_low_priority()
    };
    let page_count = document.n_pages();
    // A saved page can exceed the new length if the document was replaced.
    let mut request = request.clone();
    if !request.prefetch && page_count > 0 {
        request.page_index = request.page_index.clamp(0, page_count - 1);
    }
    if request.page_index < 0 || request.page_index >= page_count {
        return Err(format!("A página {} não existe.", request.page_index + 1));
    }
    let page = document
        .page(request.page_index)
        .ok_or_else(|| format!("A página {} não existe.", request.page_index + 1))?;
    let (page_width_points, page_height_points) = page.size();
    let (rotated_width, rotated_height) =
        rotated_page_dimensions(page_width_points, page_height_points, request.rotation);
    let rendered = render_to_surface(
        &page,
        &request,
        page_width_points,
        page_height_points,
        rotated_width,
        rotated_height,
    );
    drop(page);
    // The raster copy below is pure Cairo/memory work: it must not
    // hold the Poppler lock while other work waits for it.
    drop(guard);
    let (mut surface, scale, width, height) = rendered?;

    let stride = surface.stride();
    let pixels = surface.data().map_err(|error| error.to_string())?.to_vec();

    Ok(RenderedPage {
        generation: request.generation,
        path: request.path.clone(),
        scale,
        rotation: request.rotation,
        prefetch: request.prefetch,
        page_index: request.page_index,
        page_count,
        page_width_points: rotated_width,
        page_height_points: rotated_height,
        width,
        height,
        stride,
        pixels,
    })
}

/// Renders the page into a Cairo surface. Caller holds the Poppler
/// lock; copying the pixels out happens after it is released.
fn render_to_surface(
    page: &Page,
    request: &RenderRequest,
    page_width_points: f64,
    page_height_points: f64,
    rotated_width: f64,
    rotated_height: f64,
) -> Result<(ImageSurface, f64, i32, i32), String> {
    let scale = choose_render_scale(rotated_width, rotated_height, request.scale)?;
    let width = (rotated_width * scale).ceil() as i32;
    let height = (rotated_height * scale).ceil() as i32;
    if width <= 0 || height <= 0 {
        return Err("A página do PDF tem dimensões inválidas.".into());
    }
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "As dimensões da página excedem os limites suportados.".to_string())?;
    if pixel_bytes > PAGE_MEMORY_LIMIT_BYTES {
        return Err(format!(
            "A página é grande demais para renderizar com segurança (limite de {} MiB).",
            PAGE_MEMORY_LIMIT_BYTES / (1024 * 1024)
        ));
    }
    let surface =
        ImageSurface::create(Format::ARgb32, width, height).map_err(|error| error.to_string())?;
    let context = Context::new(&surface).map_err(|error| error.to_string())?;
    context.set_source_rgb(1.0, 1.0, 1.0);
    context.paint().map_err(|error| error.to_string())?;
    let angle = request.rotation as f64 * std::f64::consts::PI / 180.0;
    context.translate(width as f64 / 2.0, height as f64 / 2.0);
    context.rotate(angle);
    context.translate(
        -page_width_points * scale / 2.0,
        -page_height_points * scale / 2.0,
    );
    context.scale(scale, scale);
    page.render(&context);
    surface.flush();
    drop(context);

    Ok((surface, scale, width, height))
}

fn thumbnail_scale(width: f64, height: f64, max_edge_px: i32) -> Result<f64, String> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err("A página do PDF tem dimensões inválidas.".into());
    }
    // Thumbnails must stay small even for gigantic PDF media boxes.
    let max_edge = f64::from(max_edge_px.clamp(16, 1024));
    let scale = (max_edge / width.max(height)).min(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return Err("As dimensões da página excedem os limites suportados.".into());
    }
    Ok(scale)
}

fn choose_render_scale(
    rotated_width_points: f64,
    rotated_height_points: f64,
    requested_scale: f64,
) -> Result<f64, String> {
    if !rotated_width_points.is_finite()
        || !rotated_height_points.is_finite()
        || rotated_width_points <= 0.0
        || rotated_height_points <= 0.0
    {
        return Err("A página do PDF tem dimensões inválidas.".to_string());
    }

    let area_points = rotated_width_points * rotated_height_points;
    let max_pixels = PAGE_MEMORY_LIMIT_BYTES as f64 / 4.0;
    let max_safe_scale = (max_pixels / area_points).sqrt();
    if !max_safe_scale.is_finite() || max_safe_scale <= 0.0 {
        return Err("As dimensões da página excedem os limites suportados.".to_string());
    }

    // Keep a small safety margin to avoid ceil/stride edge cases crossing the memory cap.
    let adaptive_scale = (max_safe_scale * 0.98).max(0.01);
    let final_scale = requested_scale.min(adaptive_scale);
    if final_scale <= 0.0 || !final_scale.is_finite() {
        return Err("A página é grande demais para renderizar com segurança.".to_string());
    }

    Ok(final_scale)
}

#[cfg(test)]
mod tests {
    use super::{validate_pdf_content, PdfRenderer, RenderResult};
    use cairo::{Context, PdfSurface};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn validate_pdf_content_accepts_a_valid_pdf() {
        let path = PathBuf::from("tests/fixtures/small.pdf");
        assert!(validate_pdf_content(&path).is_ok());
    }

    #[test]
    fn validate_pdf_content_rejects_a_corrupt_file() {
        // B10: a file with a PDF extension but no %PDF magic is
        // rejected before the tab is created or Recentes is written.
        let directory =
            std::env::temp_dir().join(format!("gpdfview-validate-{}", std::process::id()));
        let _ = fs::create_dir_all(&directory);
        let path = directory.join("fake.pdf");
        fs::write(&path, b"not a pdf at all").expect("write fake pdf");
        let error = validate_pdf_content(&path).expect_err("corrupt file accepted");
        assert!(
            error.contains("não é um PDF válido"),
            "unexpected error: {error}"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    /// Minimal base64 decoder (standard alphabet), just enough to
    /// materialize the text-encoded test fixtures.
    fn decode_base64(input: &str) -> Vec<u8> {
        fn value(byte: u8) -> Option<u8> {
            match byte {
                b'A'..=b'Z' => Some(byte - b'A'),
                b'a'..=b'z' => Some(byte - b'a' + 26),
                b'0'..=b'9' => Some(byte - b'0' + 52),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            }
        }
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut nbits = 0;
        for &byte in input.as_bytes() {
            if byte == b'=' {
                break;
            }
            let Some(v) = value(byte) else {
                continue;
            };
            acc = (acc << 6) | u32::from(v);
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push((acc >> nbits) as u8);
            }
        }
        out
    }

    #[test]
    fn validate_pdf_content_rejects_an_encrypted_pdf_with_a_clear_message() {
        // B10 (password support itself, B2/F1, is separate work):
        // an encrypted file must fail with the password message, not
        // with a cryptic render error. Fixture: Standard handler,
        // RC4 40-bit, user password "senha123" (pdftotext agrees:
        // it fails without a password and extracts with -upw).
        // The fixture lives as base64 text (encrypted.pdf.b64) so the
        // repository stays free of binary fixtures; it is decoded to a
        // temp file here, and the decoded bytes are the same PDF.
        let directory = std::env::temp_dir().join(format!(
            "gpdfview-validate-encrypted-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&directory);
        let encoded =
            fs::read_to_string("tests/fixtures/encrypted.pdf.b64").expect("read b64 fixture");
        let path = directory.join("encrypted.pdf");
        fs::write(&path, decode_base64(&encoded)).expect("write decoded fixture");
        let error = validate_pdf_content(&path).expect_err("encrypted file accepted");
        assert!(
            error.contains("protegido por senha"),
            "unexpected error: {error}"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn thumbnail_dimensions_remain_bounded_for_giant_pages() {
        for (width, height) in [(100_000.0_f64, 100_000.0_f64), (1.0, 1_000_000.0)] {
            let scale = super::thumbnail_scale(width, height, 156).unwrap();
            assert!((width * scale).ceil() <= 156.0);
            assert!((height * scale).ceil() <= 156.0);
        }
        assert!(super::thumbnail_scale(f64::NAN, 100.0, 156).is_err());
        assert!(super::thumbnail_scale(100.0, 0.0, 156).is_err());
    }

    #[test]
    fn outline_resolves_named_destinations_to_the_right_pages() {
        // The Ghostscript docs use named destinations for the whole
        // outline: without resolving them, every entry pointed at page 1.
        let entries =
            super::document_outline(&std::path::PathBuf::from("tests/fixtures/large-long.pdf"))
                .expect("outline");
        assert!(!entries.is_empty());
        let page_of = |title: &str| {
            entries
                .iter()
                .find(|entry| entry.title == title)
                .map(|entry| entry.page_index + 1)
        };
        assert_eq!(page_of("Introduction"), Some(7));
        assert_eq!(page_of("News"), Some(11));
        assert_eq!(page_of("Ghostscript Release Dates"), Some(13));
        // No entry may point at page 1 except a genuine first-page one.
        assert!(
            entries.iter().filter(|entry| entry.page_index == 0).count() <= 1,
            "outline entries unexpectedly point at page 1: {:?}",
            entries
                .iter()
                .filter(|entry| entry.page_index == 0)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn dead_render_worker_is_detected_and_restarted() {
        // B3: a dead worker used to fail silently. Kill it by closing
        // its response channel, check the death is visible, restart it
        // and prove the new worker renders again.
        let renderer = PdfRenderer::new().expect("start renderer");
        renderer.register_owner(1);
        assert!(renderer.worker_alive());
        renderer.register_owner(1);
        renderer.kill_worker_for_test();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("small.pdf");
        renderer.request(1, fixture.clone(), 0, 1.0, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while renderer.worker_alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !renderer.worker_alive(),
            "worker should have exited after its response channel closed"
        );
        renderer.restart_worker().expect("restart the worker");
        assert!(renderer.worker_alive());
        renderer.request(1, fixture, 0, 1.0, 0);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) => {
                    assert_eq!(page.page_index, 0);
                    assert!(page.width > 0 && page.height > 0);
                    break;
                }
                Ok(RenderResult::Error(error)) => {
                    panic!("render after restart failed: {}", error.message)
                }
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "no render result after restart within 10s"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("response channel disconnected after restart")
                }
            }
        }
        renderer.shutdown();
    }

    #[test]
    fn restart_is_refused_after_shutdown() {
        let renderer = PdfRenderer::new().expect("start renderer");
        renderer.register_owner(1);
        renderer.shutdown();
        let deadline = Instant::now() + Duration::from_secs(5);
        while renderer.worker_alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!renderer.worker_alive());
        assert!(renderer.restart_worker().is_err());
    }

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    struct PdfFixture(PathBuf);

    impl PdfFixture {
        fn two_page() -> Self {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "gpdfview-engine-test-{}-{id}.pdf",
                std::process::id()
            ));
            let surface = PdfSurface::new(612.0, 792.0, &path).expect("create test PDF");
            let context = Context::new(&surface).expect("create PDF context");
            context.move_to(40.0, 60.0);
            context
                .show_text("First fixture page")
                .expect("draw first page");
            context.show_page().expect("finish first fixture page");
            context.move_to(40.0, 60.0);
            context
                .show_text("Second fixture page")
                .expect("draw second page");
            surface.finish();
            Self(path)
        }

        fn large_page() -> Self {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "gpdfview-engine-test-{}-{id}.pdf",
                std::process::id()
            ));
            let surface = PdfSurface::new(10_000.0, 10_000.0, &path).expect("create large PDF");
            let context = Context::new(&surface).expect("create large PDF context");
            context.move_to(40.0, 60.0);
            context.show_text("Large page").expect("draw large page");
            surface.finish();
            Self(path)
        }

        fn invalid() -> Self {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "gpdfview-engine-test-{}-{id}.pdf",
                std::process::id()
            ));
            fs::write(&path, b"not a PDF").expect("create invalid PDF fixture");
            Self(path)
        }
    }

    impl Drop for PdfFixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn finds_text_matches_on_a_pdf_page() {
        let fixture = PdfFixture::two_page();
        let matches = super::find_text_in_page(&fixture.0, 0, "First").expect("search should work");
        assert!(matches > 0, "expected at least one match for 'First'");
    }

    #[test]
    fn thumbnail_render_returns_a_small_surface() {
        let fixture = PdfFixture::two_page();
        let surface = super::render_page_thumbnail(&fixture.0, 0, 0, 120)
            .expect("thumbnail render should succeed");
        assert!(surface.width() > 0);
        assert!(surface.height() > 0);
        assert!(surface.width().max(surface.height()) <= 120);
    }

    #[test]
    fn outline_lookup_is_safe_for_valid_documents() {
        let fixture = PdfFixture::two_page();
        let outline = super::document_outline(&fixture.0).expect("outline lookup should succeed");
        assert!(outline.len() <= 10_000);
    }

    #[test]
    fn document_properties_include_page_count_even_without_metadata() {
        let fixture = PdfFixture::two_page();
        let properties =
            super::document_properties(&fixture.0).expect("document metadata should be readable");
        assert!(
            properties
                .iter()
                .any(|(name, value)| name == "Páginas" && value == "2"),
            "expected page count in metadata output: {properties:?}"
        );
    }

    #[test]
    fn loads_and_renders_a_pdf_page_on_the_worker() {
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let generation = renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        let deadline = Instant::now() + Duration::from_secs(5);

        loop {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) => {
                    assert_eq!(page.generation, generation);
                    assert_eq!(page.page_index, 0);
                    assert_eq!(page.page_count, 2);
                    assert_eq!(page.width, 306);
                    assert_eq!(page.height, 396);
                    assert_eq!(page.pixels.len(), (page.stride * page.height) as usize);
                    break;
                }
                Ok(RenderResult::Error(error)) => panic!("render failed: {}", error.message),
                Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("renderer did not return a page: {error}"),
            }
        }
    }

    #[test]
    fn clamps_saved_page_to_replaced_document_length() {
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let generation = renderer.request(1, fixture.0.clone(), 99, 1.0, 0);
        let deadline = Instant::now() + Duration::from_secs(5);

        loop {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) => {
                    assert_eq!(page.generation, generation);
                    assert_eq!(page.page_index, 1);
                    break;
                }
                Ok(RenderResult::Error(error)) => panic!("saved page did not clamp: {error:?}"),
                Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("renderer did not return an error: {error}"),
            }
        }
    }

    #[test]
    fn prefetches_an_adjacent_page_without_advancing_the_visible_generation() {
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let generation = renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut visible_page_received = false;

        while Instant::now() < deadline {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) if !page.prefetch => {
                    visible_page_received = true;
                    break;
                }
                Ok(RenderResult::Error(error)) => panic!("render failed: {}", error.message),
                _ => thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(visible_page_received, "visible page did not render");

        renderer.prefetch(
            &super::PrefetchRequest {
                owner: 1,
                path: fixture.0.clone(),
                scale: 0.5,
                generation,
                rotation: 0,
                visible_companion: false,
            },
            &[1],
        );
        let mut prefetched_page_received = false;
        while Instant::now() < deadline {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) if page.prefetch => {
                    assert_eq!(page.generation, generation);
                    assert_eq!(page.page_index, 1);
                    prefetched_page_received = true;
                    break;
                }
                Ok(RenderResult::Error(error)) => panic!("prefetch failed: {}", error.message),
                _ => thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(prefetched_page_received, "adjacent page did not prefetch");
    }

    #[test]
    fn coalesces_rapid_navigation_to_the_latest_page_request() {
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        renderer.request(1, fixture.0.clone(), 1, 0.5, 0);
        let latest_generation = renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        let deadline = Instant::now() + Duration::from_secs(5);

        while Instant::now() < deadline {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) if page.generation == latest_generation => {
                    assert_eq!(page.page_index, 0);
                    return;
                }
                Ok(RenderResult::Error(error)) if error.generation == latest_generation => {
                    panic!("latest render failed: {}", error.message);
                }
                _ => thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("latest page request was not rendered");
    }

    #[test]
    fn auto_scales_a_page_that_exceeds_the_render_memory_limit() {
        let fixture = PdfFixture::large_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let generation = renderer.request(1, fixture.0.clone(), 0, 4.0, 0);
        let deadline = Instant::now() + Duration::from_secs(5);

        while Instant::now() < deadline {
            match renderer.try_recv(1) {
                Ok(RenderResult::Page(page)) if page.generation == generation => {
                    assert!(page.scale < 4.0);
                    assert!(page.width > 0);
                    assert!(page.height > 0);
                    let bytes = (page.stride as usize) * (page.height as usize);
                    assert!(bytes <= super::PAGE_MEMORY_LIMIT_BYTES);
                    return;
                }
                Ok(RenderResult::Error(error)) if error.generation == generation => {
                    panic!(
                        "oversized render should have been downscaled: {}",
                        error.message
                    );
                }
                _ => thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("oversized page request did not return a page");
    }

    #[test]
    fn shutdown_rejects_new_render_work() {
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        renderer.shutdown();

        let generation = renderer.request(1, fixture.0.clone(), 0, 1.0, 0);
        let (_, wake) = &*renderer.pending;
        wake.notify_all();
        thread::sleep(Duration::from_millis(25));

        assert!(renderer.try_recv(1).is_err());
        let state = renderer.pending.0.lock().expect("renderer state");
        assert!(state.stopped);
        assert!(state.explicit.is_empty());
        assert!(state.prefetches.is_empty());
        assert!(generation > 0);
    }

    #[test]
    fn prefetch_queue_is_bounded() {
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let path = PathBuf::from("/tmp/bounded-prefetch.pdf");
        let generation = renderer.next_generation.fetch_add(1, Ordering::Relaxed);
        renderer.prefetch(
            &super::PrefetchRequest {
                owner: 1,
                path,
                scale: 1.0,
                generation,
                rotation: 0,
                visible_companion: false,
            },
            &[0, 1, 2, 3, 4, 5, 6, 7],
        );

        let (lock, wake) = &*renderer.pending;
        let mut state = lock.lock().expect("renderer state");
        state.explicit.clear();
        let queued = state.prefetches.len();
        state.stopped = true;
        state.prefetches.clear();
        wake.notify_all();
        drop(state);

        assert!(queued <= super::MAX_PENDING_PREFETCHES);
    }

    fn fabricated_page(owner_generation: u64, page_index: i32, prefetch: bool) -> RenderResult {
        RenderResult::Page(super::RenderedPage {
            generation: owner_generation,
            path: PathBuf::from("/tmp/doc.pdf"),
            scale: 1.0,
            rotation: 0,
            prefetch,
            page_index,
            page_count: 10,
            page_width_points: 612.0,
            page_height_points: 792.0,
            width: 612,
            height: 792,
            stride: 612 * 4,
            pixels: Vec::new(),
        })
    }

    fn fabricated_request(
        owner: u64,
        page_index: i32,
        generation: u64,
        prefetch: bool,
    ) -> super::RenderRequest {
        super::RenderRequest {
            owner,
            path: PathBuf::from("/tmp/doc.pdf"),
            page_index,
            scale: 1.0,
            rotation: 0,
            generation,
            prefetch,
            priority: !prefetch,
        }
    }

    #[test]
    fn finished_render_matching_pending_request_is_delivered_not_discarded() {
        // The prefetch of page 3 finished after the user navigated to
        // page 3: it must be delivered as the explicit answer, not
        // thrown away and rendered again.
        let mut state = super::PendingState::default();
        state
            .explicit
            .push_back(fabricated_request(1, 3, 42, false));
        let delivery = super::classify_delivery(
            &mut state,
            &fabricated_request(1, 3, 7, true),
            fabricated_page(7, 3, true),
        );
        match delivery {
            Some(RenderResult::Page(page)) => {
                assert_eq!(page.generation, 42);
                assert!(!page.prefetch);
                assert_eq!(page.page_index, 3);
            }
            _ => panic!("matching render was not delivered"),
        }
        assert!(state.explicit.is_empty(), "pending request not consumed");
    }

    #[test]
    fn obsolete_explicit_render_is_dropped_but_prefetch_is_kept_for_cache() {
        let mut state = super::PendingState::default();
        state
            .explicit
            .push_back(fabricated_request(1, 5, 42, false));
        // Explicit page 3 superseded by page 5: dropped.
        assert!(super::classify_delivery(
            &mut state,
            &fabricated_request(1, 3, 7, false),
            fabricated_page(7, 3, false),
        )
        .is_none());
        // Prefetch page 4 is still useful in cache: delivered.
        assert!(super::classify_delivery(
            &mut state,
            &fabricated_request(1, 4, 7, true),
            fabricated_page(7, 4, true),
        )
        .is_some());
        // Another owner's pending request never supersedes this tab.
        let mut state = super::PendingState::default();
        state
            .explicit
            .push_back(fabricated_request(2, 5, 42, false));
        assert!(super::classify_delivery(
            &mut state,
            &fabricated_request(1, 3, 7, false),
            fabricated_page(7, 3, false),
        )
        .is_some());
    }

    #[test]
    fn responses_are_routed_only_to_the_owning_tab() {
        // Two owners share one renderer; each poll must only ever see
        // its own pages, and closing one owner must not stop the other.
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        renderer.register_owner(2);
        renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        renderer.request(2, fixture.0.clone(), 1, 0.5, 0);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut owner1_page = None;
        let mut owner2_page = None;
        while Instant::now() < deadline && (owner1_page.is_none() || owner2_page.is_none()) {
            if let Ok(RenderResult::Page(page)) = renderer.try_recv(1) {
                owner1_page = Some(page.page_index);
            }
            if let Ok(RenderResult::Page(page)) = renderer.try_recv(2) {
                owner2_page = Some(page.page_index);
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(owner1_page, Some(0));
        assert_eq!(owner2_page, Some(1));

        // Closing owner 1 leaves owner 2 fully working.
        renderer.unregister_owner(1);
        renderer.request(2, fixture.0.clone(), 0, 0.5, 0);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut page_after_close = None;
        while Instant::now() < deadline && page_after_close.is_none() {
            if let Ok(RenderResult::Page(page)) = renderer.try_recv(2) {
                page_after_close = Some(page.page_index);
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(page_after_close, Some(0));
        assert!(renderer.worker_alive());
    }

    #[test]
    fn prefetch_dedupes_against_queued_and_explicit_pages() {
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let fixture = PdfFixture::two_page();
        let path = fixture.0.clone();
        // Hold the Poppler lock so the worker cannot finish (or even
        // start) the explicit render while we queue prefetches: the
        // explicit page stays queued/in-flight the whole time.
        let _guard = crate::poppler_lock::lock();
        renderer.request(1, path.clone(), 2, 1.0, 0);
        renderer.prefetch(
            &super::PrefetchRequest {
                owner: 1,
                path: path.clone(),
                scale: 1.0,
                generation: 9,
                rotation: 0,
                visible_companion: false,
            },
            &[2, 3, 3],
        );
        let state = renderer.pending.0.lock().expect("renderer state");
        let prefetched: Vec<i32> = state.prefetches.iter().map(|r| r.page_index).collect();
        assert_eq!(
            prefetched,
            vec![3],
            "duplicate/explicit pages queued: {prefetched:?}"
        );
    }

    #[test]
    fn reload_document_reopens_a_changed_file() {
        // Edit the PDF on disk (different page count), reload, and the
        // next render must come from the new file, not the worker's
        // still-open old document.
        let fixture = PdfFixture::two_page();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let wait_page_count = |renderer: &PdfRenderer| -> i32 {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match renderer.try_recv(1) {
                    Ok(RenderResult::Page(page)) => return page.page_count,
                    Ok(RenderResult::Error(error)) => panic!("render failed: {}", error.message),
                    _ => {
                        assert!(Instant::now() < deadline, "render timed out");
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        };
        renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        assert_eq!(wait_page_count(&renderer), 2);

        // Replace with a one-page PDF at the same path.
        {
            let surface = PdfSurface::new(612.0, 792.0, &fixture.0).expect("rewrite PDF");
            let context = Context::new(&surface).expect("context");
            context.move_to(40.0, 60.0);
            context.show_text("Only page now").expect("draw");
            surface.finish();
        }
        renderer.reload_document(&fixture.0);
        renderer.request(1, fixture.0.clone(), 0, 0.5, 0);
        assert_eq!(wait_page_count(&renderer), 1);
    }

    #[test]
    fn rejects_empty_missing_and_non_pdf_paths_before_poppler() {
        let base = std::env::temp_dir().join(format!(
            "gpdfview-path-validation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch available")
                .as_nanos()
        ));
        fs::create_dir_all(&base).expect("create validation directory");
        let missing = base.join("missing.pdf");
        let empty = base.join("empty.pdf");
        let text = base.join("notes.txt");
        fs::write(&empty, b"").expect("create empty PDF");
        fs::write(&text, b"not a PDF").expect("create text file");

        assert!(super::validate_pdf_path(&missing).is_err());
        assert!(super::validate_pdf_path(&empty).is_err());
        assert!(super::validate_pdf_path(&text).is_err());
        assert!(super::validate_pdf_path(&base).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reports_an_invalid_pdf_as_a_render_error() {
        let fixture = PdfFixture::invalid();
        let renderer = PdfRenderer::new().expect("start worker");
        renderer.register_owner(1);
        let generation = renderer.request(1, fixture.0.clone(), 0, 1.0, 0);
        let deadline = Instant::now() + Duration::from_secs(5);

        while Instant::now() < deadline {
            match renderer.try_recv(1) {
                Ok(RenderResult::Error(error)) if error.generation == generation => {
                    assert!(!error.message.is_empty());
                    return;
                }
                Ok(RenderResult::Page(page)) if page.generation == generation => {
                    panic!("invalid PDF unexpectedly rendered");
                }
                _ => thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("invalid PDF did not return an error");
    }
}
