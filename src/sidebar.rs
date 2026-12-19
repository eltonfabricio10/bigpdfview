use gtk4::glib::ControlFlow;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::app::ViewerController;
use crate::cache::LruCache;
use crate::document_tabs::DocumentTabManager;
use crate::viewer_state::RenderKey;

const THUMBNAIL_CACHE_BYTES: usize = 24 * 1024 * 1024;
const THUMBNAIL_FRAME_WIDTH: i32 = 112;
const THUMBNAIL_FRAME_HEIGHT: i32 = 156;
const MAX_THUMBNAIL_WORKERS: usize = 3;

/// (path, file fingerprint) the thumbnail cache was built from.
type ThumbnailFingerprint = (PathBuf, (u128, u64));

/// O que a lista de miniaturas mostra agora.
type ThumbnailShown = (Option<PathBuf>, i32, i32, ThumbnailSizing);

/// Estado da barra de miniaturas: TODAS as páginas do documento numa
/// lista virtualizada (GtkListView) que rola por conta própria, sem
/// depender do modo da tela principal. Só as miniaturas visíveis são
/// desenhadas/renderizadas; o resto é só o modelo (um item por
/// página), então um documento de centenas de páginas não dispara
/// centenas de renders nem trava a leitura.
#[derive(Clone)]
struct ThumbnailContext {
    cache: Rc<RefCell<LruCache<RenderKey, gtk4::cairo::ImageSurface>>>,
    generation: Arc<AtomicU64>,
    workers: Arc<ThumbnailWorkerPool>,
    model: gtk4::StringList,
    selection: gtk4::SingleSelection,
    list_view: gtk4::ListView,
    placeholder: gtk4::Label,
    scrolled: gtk4::ScrolledWindow,
    tab_manager: Weak<RefCell<DocumentTabManager>>,
    /// O que a lista mostra agora: (caminho, rotação, nº de páginas,
    /// tamanho). Mudou qualquer um, o modelo é refeito.
    shown: Rc<RefCell<Option<ThumbnailShown>>>,
    last_current_page: Rc<Cell<i32>>,
    /// Token de cada item visível (página -> token do bind atual):
    /// resultado de render que chega depois de o item ser reciclado
    /// para outra página é descartado.
    bound_tokens: Rc<RefCell<HashMap<i32, u64>>>,
    next_token: Rc<Cell<u64>>,
    /// (path, fingerprint) the thumbnail cache was built from: a file
    /// regenerated on disk must not keep showing old thumbnails.
    last_fingerprint: Rc<RefCell<Option<ThumbnailFingerprint>>>,
}

/// At most MAX_THUMBNAIL_WORKERS thumbnail renders run at once.
struct ThumbnailWorkerPool {
    active: Mutex<usize>,
}

impl ThumbnailWorkerPool {
    fn new() -> Self {
        Self {
            active: Mutex::new(0),
        }
    }

    /// Slot livre agora, sem esperar: quem não consegue tenta de novo
    /// daqui a pouco, se o item continuar visível. Assim rolar rápido
    /// pela barra não enfileira centenas de threads.
    fn try_acquire(self: &Arc<Self>) -> Option<ThumbnailWorkerPermit> {
        let mut active = self.active.lock().ok()?;
        if *active >= MAX_THUMBNAIL_WORKERS {
            return None;
        }
        *active += 1;
        Some(ThumbnailWorkerPermit {
            pool: Arc::clone(self),
        })
    }

    fn release(&self) {
        if let Ok(mut active) = self.active.lock() {
            *active = active.saturating_sub(1);
        }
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ThumbnailSizing {
    frame_width: i32,
    frame_height: i32,
    max_edge: i32,
}

impl ThumbnailSizing {
    /// Altura de cada item da lista (moldura + número da página).
    fn item_height(self) -> i32 {
        self.frame_height + 34
    }
}

/// Tamanho das miniaturas escolhido nas configurações (pequeno,
/// médio, grande): largura fixa da moldura, para o tamanho não
/// mudar ao arrastar o divisor nem depender da janela.
fn thumbnail_sizing(size: &str) -> ThumbnailSizing {
    let frame_width = match crate::session::normalize_thumbnail_size(size).as_str() {
        "small" => 84,
        "large" => 196,
        _ => 132,
    };
    let aspect_ratio = f64::from(THUMBNAIL_FRAME_HEIGHT) / f64::from(THUMBNAIL_FRAME_WIDTH);
    let frame_height = ((f64::from(frame_width) * aspect_ratio).round() as i32).max(96);
    ThumbnailSizing {
        frame_width,
        frame_height,
        max_edge: frame_width.max(frame_height).clamp(96, 320),
    }
}

/// Próximo tamanho ao clicar nos botões −/+ do painel.
fn stepped_thumbnail_size(current: &str, direction: i32) -> &'static str {
    let sizes = ["small", "medium", "large"];
    let index = sizes
        .iter()
        .position(|size| *size == crate::session::normalize_thumbnail_size(current))
        .unwrap_or(1) as i32;
    sizes[(index + direction).clamp(0, 2) as usize]
}

/// A página atual já está visível na barra? Se estiver, a barra não
/// se mexe — quem rola a barra é o usuário, sem briga com a tela
/// principal. Só rola para acompanhar quando a página saiu da vista.
fn thumbnail_page_visible(
    scroll_value: f64,
    page_size: f64,
    item_height: i32,
    page_index: i32,
) -> bool {
    if item_height <= 0 || page_index < 0 {
        return false;
    }
    let top = f64::from(page_index * item_height);
    let bottom = top + f64::from(item_height);
    top >= scroll_value && bottom <= scroll_value + page_size
}

fn draw_thumbnail(
    context: &gtk4::cairo::Context,
    sizing: ThumbnailSizing,
    surface: Option<&gtk4::cairo::ImageSurface>,
) {
    let frame_width = f64::from(sizing.frame_width);
    let frame_height = f64::from(sizing.frame_height);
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

    let Some(thumbnail) = surface else {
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
    if context.set_source_surface(thumbnail, 0.0, 0.0).is_ok() {
        let _ = context.paint();
    }
    context.restore().ok();
}

/// Pede o render de uma miniatura visível. Sem slot livre, tenta de
/// novo em 60 ms enquanto o item continuar visível (token válido) —
/// rolar rápido não acumula threads nem renders de páginas que já
/// saíram da vista. A prioridade da página principal se mantém: o
/// render usa o lock de baixa prioridade do Poppler.
struct ThumbnailRenderRequest {
    page_index: i32,
    token: u64,
    path: PathBuf,
    rotation: i32,
    sizing: ThumbnailSizing,
    surface_state: Rc<RefCell<Option<gtk4::cairo::ImageSurface>>>,
    preview: gtk4::DrawingArea,
    label: gtk4::Label,
}

fn request_thumbnail_render(thumbnail: &ThumbnailContext, request: ThumbnailRenderRequest) {
    let ThumbnailRenderRequest {
        page_index,
        token,
        path,
        rotation,
        sizing,
        surface_state,
        preview,
        label,
    } = request;
    let generation_id = thumbnail.generation.load(Ordering::Relaxed);
    let Some(permit) = thumbnail.workers.try_acquire() else {
        let thumbnail = thumbnail.clone();
        gtk4::glib::timeout_add_local_once(Duration::from_millis(60), move || {
            if thumbnail.bound_tokens.borrow().get(&page_index) != Some(&token)
                || thumbnail.generation.load(Ordering::Relaxed) != generation_id
            {
                return;
            }
            request_thumbnail_render(
                &thumbnail,
                ThumbnailRenderRequest {
                    page_index,
                    token,
                    path,
                    rotation,
                    sizing,
                    surface_state,
                    preview,
                    label,
                },
            );
        });
        return;
    };
    let scale = f64::from(sizing.max_edge) / 1000.0;
    let key = RenderKey::new(path.clone(), page_index, scale, rotation);
    let generation = thumbnail.generation.clone();
    let (sender, receiver) = mpsc::channel();
    let spawned = thread::Builder::new()
        .name("gpdfview-thumbnail".into())
        .spawn(move || {
            let _permit = permit;
            let result = crate::engine::render_page_thumbnail_cancellable(
                &path,
                page_index,
                rotation,
                sizing.max_edge,
                || generation.load(Ordering::Relaxed) != generation_id,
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
        .is_ok();
    if !spawned {
        label.set_text("Miniatura indisponível");
        return;
    }
    let thumbnail = thumbnail.clone();
    let preview_weak = preview.downgrade();
    gtk4::glib::timeout_add_local(Duration::from_millis(20), move || {
        if thumbnail.generation.load(Ordering::Relaxed) != generation_id {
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
                    thumbnail
                        .cache
                        .borrow_mut()
                        .insert(key.clone(), surface.clone(), bytes);
                    // Só pinta se o item ainda mostra esta página.
                    if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                        *surface_state.borrow_mut() = Some(surface);
                        if let Some(preview) = preview_weak.upgrade() {
                            preview.queue_draw();
                        }
                    }
                } else if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                    label.set_text("Miniatura indisponível");
                }
                ControlFlow::Break
            }
            Ok(Err(error)) => {
                if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                    label.set_text("Miniatura indisponível");
                    label.set_tooltip_text(Some(&error));
                }
                ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Disconnected) => ControlFlow::Break,
            Err(mpsc::TryRecvError::Empty) => ControlFlow::Continue,
        }
    });
}

/// Monta a lista virtualizada de miniaturas (todas as páginas).
fn build_thumbnail_list(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
) -> (gtk4::ScrolledWindow, gtk4::Label, ThumbnailContext) {
    let model = gtk4::StringList::new(&[]);
    let selection = gtk4::SingleSelection::new(Some(model.clone()));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    let factory = gtk4::SignalListItemFactory::new();
    let list_view = gtk4::ListView::new(Some(selection.clone()), Some(factory.clone()));
    list_view.set_single_click_activate(true);
    list_view.set_vexpand(true);

    let placeholder = gtk4::Label::new(Some("Abra um PDF para ver as miniaturas."));
    placeholder.set_xalign(0.0);
    placeholder.set_wrap(true);
    placeholder.add_css_class("dim-label");
    placeholder.set_margin_start(8);
    placeholder.set_margin_end(8);
    placeholder.set_margin_top(4);

    let scrolled = gtk4::ScrolledWindow::new();
    scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    scrolled.set_vexpand(true);
    scrolled.set_hexpand(false);
    scrolled.set_child(Some(&list_view));

    let thumbnail = ThumbnailContext {
        cache: Rc::new(RefCell::new(LruCache::new(THUMBNAIL_CACHE_BYTES))),
        generation: Arc::new(AtomicU64::new(0)),
        workers: Arc::new(ThumbnailWorkerPool::new()),
        model,
        selection,
        list_view: list_view.clone(),
        placeholder: placeholder.clone(),
        scrolled: scrolled.clone(),
        tab_manager: Rc::downgrade(tab_manager),
        shown: Rc::new(RefCell::new(None)),
        last_current_page: Rc::new(Cell::new(-1)),
        bound_tokens: Rc::new(RefCell::new(HashMap::new())),
        next_token: Rc::new(Cell::new(0)),
        last_fingerprint: Rc::new(RefCell::new(None)),
    };

    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        content.set_margin_start(4);
        content.set_margin_end(4);
        content.set_margin_top(4);
        content.set_margin_bottom(4);
        content.set_halign(gtk4::Align::Center);
        let preview = gtk4::DrawingArea::new();
        let label = gtk4::Label::new(None);
        label.add_css_class("dim-label");
        content.append(&preview);
        content.append(&label);
        item.set_child(Some(&content));
    });

    let bind_thumbnail = thumbnail.clone();
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let page_index = item.position() as i32;
        let Some(content) = item
            .child()
            .and_then(|child| child.downcast::<gtk4::Box>().ok())
        else {
            return;
        };
        let Some(preview) = content
            .first_child()
            .and_then(|child| child.downcast::<gtk4::DrawingArea>().ok())
        else {
            return;
        };
        let Some(label) = content
            .last_child()
            .and_then(|child| child.downcast::<gtk4::Label>().ok())
        else {
            return;
        };
        let Some((path, rotation, _page_count, sizing)) = bind_thumbnail.shown.borrow().clone()
        else {
            return;
        };
        let token = bind_thumbnail.next_token.get().wrapping_add(1);
        bind_thumbnail.next_token.set(token);
        bind_thumbnail
            .bound_tokens
            .borrow_mut()
            .insert(page_index, token);
        content.set_size_request(sizing.frame_width + 8, sizing.item_height());
        preview.set_content_width(sizing.frame_width);
        preview.set_content_height(sizing.frame_height);
        preview.set_size_request(sizing.frame_width, sizing.frame_height);
        label.set_text(&format!("{}", page_index + 1));
        label.set_tooltip_text(None);
        content.set_tooltip_text(Some(&format!("Ir para a página {}", page_index + 1)));

        let scale = f64::from(sizing.max_edge) / 1000.0;
        let cached = path.as_ref().and_then(|path| {
            let key = RenderKey::new(path.clone(), page_index, scale, rotation);
            bind_thumbnail.cache.borrow_mut().get(&key).cloned()
        });
        let surface_state = Rc::new(RefCell::new(cached));
        let draw_surface = surface_state.clone();
        preview.set_draw_func(move |_, context, _, _| {
            draw_thumbnail(context, sizing, draw_surface.borrow().as_ref());
        });
        preview.queue_draw();
        if surface_state.borrow().is_none() {
            if let Some(path) = path {
                request_thumbnail_render(
                    &bind_thumbnail,
                    ThumbnailRenderRequest {
                        page_index,
                        token,
                        path,
                        rotation,
                        sizing,
                        surface_state,
                        preview,
                        label,
                    },
                );
            }
        }
    });

    let unbind_thumbnail = thumbnail.clone();
    factory.connect_unbind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        unbind_thumbnail
            .bound_tokens
            .borrow_mut()
            .remove(&(item.position() as i32));
    });

    // Clicar numa miniatura vai para a página. É o sinal de
    // ativação, não a mudança de seleção: rolar a barra com a roda
    // também mexe na seleção do GtkListView, e isso não pode
    // arrastar a tela principal junto — a barra rola independente.
    let activate_thumbnail = thumbnail.clone();
    list_view.connect_activate(move |_, position| {
        let page_index = position as i32;
        if page_index == activate_thumbnail.last_current_page.get() {
            return;
        }
        if let Some(controller) = activate_thumbnail
            .tab_manager
            .upgrade()
            .and_then(|manager| manager.borrow().active_controller())
        {
            controller.navigate_to(page_index);
        }
    });

    // Rolar a barra mexe na seleção do GtkListView; o destaque tem
    // que continuar sendo a página atual. Quando a rolagem para,
    // a seleção volta para ela (sem rolar a barra de volta).
    let scroll_settle = Rc::new(Cell::new(0u64));
    let settle_thumbnail = thumbnail.clone();
    scrolled.vadjustment().connect_value_changed(move |_| {
        let generation = scroll_settle.get().wrapping_add(1);
        scroll_settle.set(generation);
        let scroll_settle = scroll_settle.clone();
        let thumbnail = settle_thumbnail.clone();
        gtk4::glib::timeout_add_local_once(Duration::from_millis(200), move || {
            if scroll_settle.get() != generation {
                return;
            }
            let current = thumbnail.last_current_page.get();
            if current >= 0 && thumbnail.selection.selected() as i32 != current {
                thumbnail.selection.set_selected(current as u32);
            }
        });
    });

    (scrolled, placeholder, thumbnail)
}

/// Sincroniza a barra com o documento/página atuais. Chamado a cada
/// mudança de estado; no caminho comum (só navegação) mexe apenas na
/// seleção e, se a página saiu da vista, rola a barra até ela.
fn populate_thumbnails(controller: &ViewerController, thumbnail: &ThumbnailContext) {
    // First page first: thumbnails wait until it is presented
    // instead of competing with it for the Poppler lock.
    if controller.first_page_pending.get() {
        thumbnail.generation.fetch_add(1, Ordering::Relaxed);
        *thumbnail.shown.borrow_mut() = None;
        thumbnail.bound_tokens.borrow_mut().clear();
        let count = thumbnail.model.n_items();
        if count > 0 {
            thumbnail.model.splice(0, count, &[]);
        }
        thumbnail.placeholder.set_text("Carregando miniaturas…");
        thumbnail.placeholder.set_visible(true);
        thumbnail.scrolled.set_visible(false);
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
                *thumbnail.shown.borrow_mut() = None;
            }
            *last = Some((path, fingerprint));
        }
    }
    let (path, rotation, page_count, current_page) = {
        let state = controller.state.borrow();
        (
            state.path.clone(),
            state.rotation,
            state.page_count,
            state.page_index,
        )
    };
    let sizing = crate::session::with_current_app_settings(|settings| {
        thumbnail_sizing(&settings.thumbnail_size)
    });
    let wanted = (path.clone(), rotation, page_count, sizing);
    let rebuild = thumbnail.shown.borrow().as_ref() != Some(&wanted);
    if rebuild {
        thumbnail.generation.fetch_add(1, Ordering::Relaxed);
        thumbnail.bound_tokens.borrow_mut().clear();
        *thumbnail.shown.borrow_mut() = Some(wanted);
        let labels: Vec<String> = (1..=page_count.max(0))
            .map(|page| page.to_string())
            .collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let old_count = thumbnail.model.n_items();
        thumbnail.model.splice(0, old_count, &refs);
        if page_count > 0 {
            thumbnail
                .selection
                .set_selected(current_page.clamp(0, page_count - 1) as u32);
        }
        thumbnail.last_current_page.set(current_page);
        if page_count > 0 {
            let target = current_page.clamp(0, page_count - 1) as u32;
            thumbnail
                .list_view
                .scroll_to(target, gtk4::ListScrollFlags::NONE, None);
            // Na abertura (restaurando a última aba) a lista ainda
            // não foi medida e o scroll_to acima se perde: repete
            // quando ela já tem tamanho, se nada mudou no meio.
            let thumbnail = thumbnail.clone();
            gtk4::glib::timeout_add_local_once(Duration::from_millis(80), move || {
                if thumbnail.last_current_page.get() == current_page {
                    thumbnail
                        .list_view
                        .scroll_to(target, gtk4::ListScrollFlags::NONE, None);
                }
            });
        }
    }
    let has_pages = page_count > 0;
    thumbnail.placeholder.set_visible(!has_pages);
    thumbnail.scrolled.set_visible(has_pages);
    if !has_pages {
        thumbnail.placeholder.set_text(if path.is_some() {
            "Este PDF não contém páginas disponíveis."
        } else {
            "Abra um PDF para ver as miniaturas."
        });
        return;
    }
    if rebuild {
        return;
    }
    // Só a página mudou: destaca a atual e acompanha se ela saiu da
    // vista da barra (sem brigar com a rolagem do usuário).
    if thumbnail.last_current_page.replace(current_page) != current_page {
        thumbnail.selection.set_selected(current_page as u32);
        let adjustment = thumbnail.scrolled.vadjustment();
        if !thumbnail_page_visible(
            adjustment.value(),
            adjustment.page_size(),
            sizing.item_height(),
            current_page,
        ) {
            thumbnail
                .list_view
                .scroll_to(current_page as u32, gtk4::ListScrollFlags::NONE, None);
        }
    }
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
                title.set_tooltip_text(Some(&entry.title));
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
    pub tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub controller: Rc<ViewerController>,
}

pub fn build_sidebar(context: &SidebarBuildContext) -> (gtk4::Box, gtk4::Box) {
    let tab_manager = context.tab_manager.clone();
    let controller = context.controller.clone();

    // Largura mínima legível: abaixo disso o título do painel e os
    // botões ficam cortados. O divisor não encolhe além daqui.
    let sidebar_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    sidebar_root.set_size_request(236, -1);
    sidebar_root.add_css_class("sidebar");

    let panel_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
    panel_header.set_margin_start(6);
    panel_header.set_margin_end(6);
    panel_header.set_margin_top(6);
    panel_header.set_margin_bottom(6);
    let panel_title = gtk4::Label::new(Some("Miniaturas"));
    panel_title.set_xalign(0.0);
    panel_title.set_hexpand(true);
    panel_header.append(&panel_title);
    let smaller_thumbnails_button = gtk4::Button::from_icon_name("gpdfview-photo-minus-symbolic");
    smaller_thumbnails_button.set_has_frame(false);
    smaller_thumbnails_button.set_size_request(28, 28);
    smaller_thumbnails_button.set_tooltip_text(Some("Miniaturas menores"));
    panel_header.append(&smaller_thumbnails_button);
    let larger_thumbnails_button = gtk4::Button::from_icon_name("gpdfview-photo-plus-symbolic");
    larger_thumbnails_button.set_has_frame(false);
    larger_thumbnails_button.set_size_request(28, 28);
    larger_thumbnails_button.set_tooltip_text(Some("Miniaturas maiores"));
    panel_header.append(&larger_thumbnails_button);
    let close_button = gtk4::Button::from_icon_name("gpdfview-x-symbolic");
    close_button.set_has_frame(false);
    close_button.set_size_request(28, 28);
    close_button.set_tooltip_text(Some("Ocultar painel"));
    panel_header.append(&close_button);
    sidebar_root.append(&panel_header);
    sidebar_root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    let hide_sidebar = sidebar_root.clone();
    close_button.connect_clicked(move |_| {
        hide_sidebar.set_visible(false);
    });

    let (sidebar_scrolled, thumbnail_placeholder, thumbnail_context) =
        build_thumbnail_list(&tab_manager);
    sidebar_root.append(&thumbnail_placeholder);
    sidebar_root.append(&sidebar_scrolled);

    let auxiliary_sidebar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    // Largura mínima legível do sumário/detalhes: títulos e valores
    // não ficam cortados ao arrastar o divisor.
    auxiliary_sidebar.set_size_request(220, -1);
    auxiliary_sidebar.add_css_class("sidebar");
    let auxiliary_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    auxiliary_header.set_margin_start(8);
    auxiliary_header.set_margin_end(8);
    auxiliary_header.set_margin_top(6);
    auxiliary_header.set_margin_bottom(6);
    let auxiliary_title = gtk4::Label::new(Some("Sumário"));
    auxiliary_title.set_xalign(0.0);
    auxiliary_title.set_hexpand(true);
    auxiliary_header.append(&auxiliary_title);
    let auxiliary_close = gtk4::Button::from_icon_name("gpdfview-x-symbolic");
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
            Some("properties") => "Detalhes",
            _ => "Sumário",
        };
        auxiliary_title_for_stack.set_text(title);
    });
    auxiliary_scrolled.set_child(Some(&auxiliary_stack));
    auxiliary_sidebar.append(&auxiliary_scrolled);

    populate_thumbnails(&controller, &thumbnail_context);
    for (button, direction) in [
        (&smaller_thumbnails_button, -1),
        (&larger_thumbnails_button, 1),
    ] {
        let thumbnail = thumbnail_context.clone();
        let manager = Rc::downgrade(&tab_manager);
        button.connect_clicked(move |_| {
            let mut settings = crate::session::current_app_settings();
            let next = stepped_thumbnail_size(&settings.thumbnail_size, direction);
            if next == settings.thumbnail_size {
                return;
            }
            settings.thumbnail_size = next.to_string();
            if let Err(error) = crate::session::save_current_app_settings(&settings) {
                if let Some(controller) = manager
                    .upgrade()
                    .and_then(|manager| manager.borrow().active_controller())
                {
                    controller.show_error_dialog(
                        "Não foi possível salvar o tamanho das miniaturas",
                        &error,
                    );
                }
                return;
            }
            if let Some(controller) = manager
                .upgrade()
                .and_then(|manager| manager.borrow().active_controller())
            {
                populate_thumbnails(&controller, &thumbnail);
            }
        });
    }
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
    auxiliary_stack.add_titled(&outline_section, Some("outline"), "Sumário");

    let properties_list = gtk4::ListBox::new();
    properties_list.set_selection_mode(gtk4::SelectionMode::None);
    properties_list.set_css_classes(&["boxed-list"]);
    let properties_generation = Arc::new(AtomicU64::new(0));
    populate_properties_list(&properties_list, &controller, properties_generation.clone());
    let properties_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let properties_title = gtk4::Label::new(Some("<b>Detalhes do documento</b>"));
    properties_title.set_use_markup(true);
    properties_title.set_xalign(0.0);
    properties_section.append(&properties_title);
    properties_section.append(&properties_list);
    auxiliary_stack.add_titled(&properties_section, Some("properties"), "Detalhes");
    let auxiliary_switcher = gtk4::StackSwitcher::new();
    auxiliary_switcher.set_stack(Some(&auxiliary_stack));
    auxiliary_switcher.set_halign(gtk4::Align::Center);
    auxiliary_sidebar.append(&auxiliary_switcher);

    let active_outline = outline_list.clone();
    let active_properties = properties_list.clone();
    let active_properties_generation = properties_generation.clone();
    let active_thumbnail = thumbnail_context.clone();
    let observed_controllers = Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));
    let weak_tab_manager = Rc::downgrade(&tab_manager);
    tab_manager
        .borrow()
        .subscribe_active_controller(move |active_controller| {
            populate_thumbnails(&active_controller, &active_thumbnail);
            populate_outline_list(
                &active_outline,
                active_controller.clone(),
                outline_generation.clone(),
            );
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
            let outline = active_outline.clone();
            let properties = active_properties.clone();
            let properties_generation = active_properties_generation.clone();
            let outline_generation = outline_generation.clone();
            let thumbnail = active_thumbnail.clone();
            let manager = weak_tab_manager.clone();
            // What the auxiliary panel last showed, so a plain
            // navigation does not re-parse the document (B8): the
            // outline and the details only reload when the document
            // changes.
            let observed_path =
                Rc::new(RefCell::new(active_controller.state.borrow().path.clone()));
            let observed_first_page_pending =
                Rc::new(Cell::new(active_controller.first_page_pending.get()));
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
                populate_thumbnails(&controller, &thumbnail);
                if first_page_released {
                    populate_outline_list(&outline, controller.clone(), outline_generation.clone());
                    populate_properties_list(
                        &properties,
                        &controller,
                        properties_generation.clone(),
                    );
                }
                let (current_path, current_page) = {
                    let state = controller.state.borrow();
                    (state.path.clone(), state.page_index)
                };
                if *observed_path.borrow() != current_path {
                    *observed_path.borrow_mut() = current_path.clone();
                    populate_outline_list(&outline, controller.clone(), outline_generation.clone());
                    populate_properties_list(
                        &properties,
                        &controller,
                        properties_generation.clone(),
                    );
                } else {
                    refresh_outline_current(&outline, current_page);
                }
            });
        });

    (sidebar_root, auxiliary_sidebar)
}

#[cfg(test)]
mod tests {
    use super::{
        stepped_thumbnail_size, thumbnail_page_visible, thumbnail_sizing, ThumbnailWorkerPool,
    };
    use std::sync::Arc;

    #[test]
    fn thumbnail_sizes_step_and_measure_consistently() {
        assert_eq!(stepped_thumbnail_size("small", -1), "small");
        assert_eq!(stepped_thumbnail_size("small", 1), "medium");
        assert_eq!(stepped_thumbnail_size("medium", 1), "large");
        assert_eq!(stepped_thumbnail_size("large", 1), "large");
        assert_eq!(stepped_thumbnail_size("banana", 1), "large");
        let small = thumbnail_sizing("small");
        let medium = thumbnail_sizing("medium");
        let large = thumbnail_sizing("large");
        assert!(small.frame_width < medium.frame_width);
        assert!(medium.frame_width < large.frame_width);
        assert_eq!(thumbnail_sizing("banana").frame_width, medium.frame_width);
    }

    #[test]
    fn thumbnail_bar_only_follows_the_page_when_it_left_the_view() {
        // Item de 200 px, vista de 600 px rolada até a página 10.
        assert!(thumbnail_page_visible(2000.0, 600.0, 200, 10));
        assert!(thumbnail_page_visible(2000.0, 600.0, 200, 12));
        assert!(!thumbnail_page_visible(2000.0, 600.0, 200, 9));
        assert!(!thumbnail_page_visible(2000.0, 600.0, 200, 13));
        assert!(!thumbnail_page_visible(0.0, 600.0, 200, -1));
    }

    #[test]
    fn thumbnail_worker_permits_are_returned_on_drop() {
        let pool = Arc::new(ThumbnailWorkerPool::new());
        {
            let _permit = pool.try_acquire().expect("first slot");
            let _second = pool.try_acquire().expect("second slot");
            let _third = pool.try_acquire().expect("third slot");
            assert_eq!(*pool.active.lock().unwrap(), 3);
        }
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn thumbnail_worker_try_acquire_gives_up_when_full() {
        // Barra rolando rápido: sem slot, não enfileira thread — o
        // item tenta de novo só se continuar visível.
        let pool = Arc::new(ThumbnailWorkerPool::new());
        let _first = pool.try_acquire().expect("slot");
        let _second = pool.try_acquire().expect("slot");
        let _third = pool.try_acquire().expect("slot");
        assert!(pool.try_acquire().is_none());
    }
}
