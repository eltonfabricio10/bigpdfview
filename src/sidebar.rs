use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crate::app::ViewerController;
use crate::cache::LruCache;
use crate::document_tabs::DocumentTabManager;
use crate::i18n::{ntr, tr, trf};
use crate::viewer_state::RenderKey;

const THUMBNAIL_CACHE_BYTES: usize = 24 * 1024 * 1024;
const THUMBNAIL_FRAME_WIDTH: i32 = 112;
const THUMBNAIL_FRAME_HEIGHT: i32 = 156;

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
    /// Serviço Poppler único e o dono desta barra na fila dele.
    poppler: Arc<crate::poppler_service::PopplerService>,
    owner: u64,
    model: gtk4::StringList,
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
    /// Caixa de cada item visível (página -> widget): o destaque
    /// da página atual é classe CSS nesta caixa, não a seleção do
    /// GtkListView — rolar a barra arrastava a seleção junto e o
    /// fundo pulava para longe e voltava no "settle".
    bound_contents: Rc<RefCell<HashMap<i32, gtk4::Box>>>,
    /// Cobrança no orçamento global das miniaturas visíveis cuja
    /// inserção no cache foi recusada pelo teto: sem ela, cada
    /// miniatura ligada segurava pixels não contados.
    bound_charges: Rc<RefCell<HashMap<i32, crate::cache::BudgetCharge>>>,
    next_token: Rc<Cell<u64>>,
    /// (path, fingerprint) the thumbnail cache was built from: a file
    /// regenerated on disk must not keep showing old thumbnails.
    last_fingerprint: Rc<RefCell<Option<ThumbnailFingerprint>>>,
    /// Botões −/+ ao lado do título (ligados depois da construção
    /// do painel): desabilitam nos extremos Pequenas/Grandes.
    size_buttons: Rc<RefCell<Option<(gtk4::Button, gtk4::Button)>>>,
    /// Vizinhas já pedidas em pré-busca (página, tamanho): não
    /// enfileirar a mesma de novo a cada bind.
    prefetch_requested: Rc<RefCell<std::collections::HashSet<(i32, i32)>>>,
    /// Itens ligados ainda sem imagem (página -> pedido guardado).
    /// Ligado NÃO é visível: ao abrir um documento o GtkListView
    /// liga um bloco enorme de itens (medido: 205, com a lista
    /// ainda sem altura), e pedir miniatura de todos afogava o
    /// pool — o teto de pendentes despejava os pedidos das
    /// primeiras páginas, o retry recolocava, e as páginas na
    /// tela ficavam só com o número enquanto páginas longe
    /// renderizavam. Só pede quem está na janela da barra (com
    /// margem); o resto espera aqui e pede ao rolar para dentro.
    pending: Rc<RefCell<HashMap<i32, PendingThumbnail>>>,
}

/// Miniatura de item ligado aguardando pedido, resposta ou nova
/// tentativa. Guarda tudo para pedir depois, quando o item
/// entrar na janela da barra, sem depender de um novo bind
/// (item ligado não religa ao rolar para dentro da vista).
struct PendingThumbnail {
    token: u64,
    path: PathBuf,
    rotation: i32,
    sizing: ThumbnailSizing,
    surface_state: Rc<RefCell<Option<gtk4::cairo::ImageSurface>>>,
    preview: gtk4::DrawingArea,
    label: gtk4::Label,
    /// Pedido em andamento ou retry agendado: não pedir de novo.
    requested: bool,
    attempts: u32,
    cancellations: u32,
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

/// Faixa de páginas cuja miniatura pode ser pedida agora: as da
/// janela da barra mais uma margem de itens de cada lado (rolar
/// um pouco encontra pronto, sem pedir o documento inteiro).
/// Sem janela medida (lista ainda sem altura, painel escondido)
/// não pede nada: o ajuste avisa quando ela existir.
fn thumbnail_request_range(
    scroll_value: f64,
    page_size: f64,
    item_height: i32,
    page_count: i32,
) -> Option<(i32, i32)> {
    if item_height <= 0 || page_count <= 0 || page_size <= 0.0 {
        return None;
    }
    const MARGIN_ITEMS: i32 = 2;
    let height = f64::from(item_height);
    let first = (scroll_value / height).floor() as i32 - MARGIN_ITEMS;
    let last = ((scroll_value + page_size) / height).ceil() as i32 + MARGIN_ITEMS;
    let first = first.clamp(0, page_count - 1);
    let last = last.clamp(first, page_count - 1);
    Some((first, last))
}

/// A página está na faixa que pode pedir miniatura agora?
fn thumbnail_in_request_range(thumbnail: &ThumbnailContext, page_index: i32) -> bool {
    let Some((_, _, page_count, sizing)) = thumbnail.shown.borrow().clone() else {
        return false;
    };
    let adjustment = thumbnail.scrolled.vadjustment();
    thumbnail_request_range(
        adjustment.value(),
        adjustment.page_size(),
        sizing.item_height(),
        page_count,
    )
    .is_some_and(|(first, last)| (first..=last).contains(&page_index))
}

/// Este item é o da página atual (o que ganha o fundo de
/// destaque)? Página atual inválida não destaca nada.
fn thumbnail_is_current(page_index: i32, current_page: i32) -> bool {
    current_page >= 0 && page_index == current_page
}

/// Aplica/remove o fundo de destaque nos itens visíveis conforme
/// a página atual. Chamado quando a página muda e depois de
/// refazer o modelo (bind pode ter acontecido com a página
/// anterior ainda registrada).
fn refresh_thumbnail_highlight(thumbnail: &ThumbnailContext) {
    let current = thumbnail.last_current_page.get();
    for (page_index, content) in thumbnail.bound_contents.borrow().iter() {
        if thumbnail_is_current(*page_index, current) {
            content.add_css_class("thumbnail-current");
        } else {
            content.remove_css_class("thumbnail-current");
        }
    }
}

/// CSS do destaque da miniatura atual, instalado uma vez. Cor de
/// destaque do tema (Adwaita), translúcida para a miniatura e o
/// número continuarem legíveis em tema claro e escuro.
fn install_thumbnail_highlight_css() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.replace(true) {
            return;
        }
        let provider = gtk4::CssProvider::new();
        provider.load_from_string(
            ".thumbnail-current { background-color: alpha(@accent_bg_color, 0.28); border-radius: 8px; }",
        );
        if let Some(display) = gtk4::gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

fn draw_thumbnail(
    context: &gtk4::cairo::Context,
    sizing: ThumbnailSizing,
    surface: Option<&gtk4::cairo::ImageSurface>,
    page_index: i32,
) {
    let frame_width = f64::from(sizing.frame_width);
    let frame_height = f64::from(sizing.frame_height);
    context.set_source_rgb(0.18, 0.19, 0.20);
    context.rectangle(0.0, 0.0, frame_width, frame_height);
    let _ = context.fill();

    let page_margin = 6.0;
    let page_width = frame_width - (page_margin * 2.0);
    let page_height = frame_height - (page_margin * 2.0);
    // Sem imagem ainda: folha cinza clara com o número da página,
    // nunca branco piscando nem imagem de outra página.
    if surface.is_none() {
        context.set_source_rgb(0.90, 0.90, 0.91);
    } else {
        context.set_source_rgb(1.0, 1.0, 1.0);
    }
    context.rectangle(page_margin, page_margin, page_width, page_height);
    let _ = context.fill_preserve();
    context.set_source_rgba(0.0, 0.0, 0.0, 0.2);
    context.set_line_width(1.0);
    let _ = context.stroke();

    let Some(thumbnail) = surface else {
        context.set_source_rgb(0.35, 0.36, 0.38);
        context.set_font_size(14.0);
        let text = format!("{}", page_index + 1);
        if let Ok(extents) = context.text_extents(&text) {
            context.move_to(
                page_margin + (page_width - extents.width()) / 2.0,
                page_margin + (page_height + extents.height()) / 2.0,
            );
            let _ = context.show_text(&text);
        }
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

/// Espera antes de tentar a miniatura de novo, pela quantidade
/// de falhas seguidas (cancelamentos + erros). Cresce até um
/// teto e NUNCA acaba: miniatura visível não fica terminal em
/// "indisponível" — enquanto o item estiver na tela, ela continua
/// tentando espaçado (arquivo regenerado, fila que esvaziou,
/// senha digitada depois). Antes eram 5 tentativas e pronto:
/// abrir documento grande enchia a fila, os cancelamentos pelo
/// teto de pendentes queimavam as tentativas em ~10 s e algumas
/// miniaturas ficavam "indisponível" até rolar para longe e
/// voltar.
fn thumbnail_retry_delay(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::from_millis(250),
        2 => Duration::from_millis(600),
        3 => Duration::from_millis(1_200),
        4 => Duration::from_millis(2_500),
        5 => Duration::from_millis(5_000),
        6 => Duration::from_millis(10_000),
        _ => Duration::from_millis(15_000),
    }
}

/// Contadores da nova tentativa: cancelamento (fila cheia,
/// geração trocada) não é erro da página e não queima tentativa
/// de erro — só espaça a espera. Devolve (erros, cancelamentos)
/// já contando esta falha.
fn thumbnail_retry_counts(attempts: u32, cancellations: u32, cancelled: bool) -> (u32, u32) {
    if cancelled {
        (attempts, cancellations.saturating_add(1))
    } else {
        (attempts.saturating_add(1), cancellations)
    }
}

/// A partir de quantos erros seguidos o motivo aparece no
/// tooltip (o rótulo continua "carregando": a tentativa periódica
/// não para, então "indisponível" seria mentira).
const THUMBNAIL_REASON_AFTER_ERRORS: u32 = 5;

fn thumbnail_retry_shows_reason(attempts: u32) -> bool {
    attempts >= THUMBNAIL_REASON_AFTER_ERRORS
}

/// Pede o render de uma miniatura visível ao pool de miniaturas.
/// Cancelamento/erro com o item ainda visível tenta de novo
/// sozinho, com espera crescente até o teto, mostrando
/// "carregando" — nunca "indisponível" terminal. Erro repetido
/// mostra o motivo no tooltip, mas a tentativa periódica
/// continua enquanto o item estiver na tela.
struct ThumbnailRenderRequest {
    page_index: i32,
    token: u64,
    path: PathBuf,
    rotation: i32,
    sizing: ThumbnailSizing,
    surface_state: Rc<RefCell<Option<gtk4::cairo::ImageSurface>>>,
    preview: gtk4::DrawingArea,
    label: gtk4::Label,
    /// Pré-busca de vizinha: só enche o cache, prioridade menor.
    prefetch: bool,
}

fn request_thumbnail_render(thumbnail: &ThumbnailContext, request: ThumbnailRenderRequest) {
    request_thumbnail_render_retry(thumbnail, request, 0, 0);
}

fn request_thumbnail_render_retry(
    thumbnail: &ThumbnailContext,
    request: ThumbnailRenderRequest,
    attempts: u32,
    cancellations: u32,
) {
    let ThumbnailRenderRequest {
        page_index,
        token,
        path,
        rotation,
        sizing,
        surface_state,
        preview,
        label,
        prefetch,
    } = request;
    let generation_id = thumbnail.generation.load(Ordering::Relaxed);
    let scale = f64::from(sizing.max_edge) / 1000.0;
    let key = RenderKey::new(path.clone(), page_index, scale, rotation);
    // Miniatura pelo serviço Poppler: atrás da página principal na
    // fila, uma página por pedido (a fila é a fatia), geração velha
    // descartada. A resposta acorda a interface por evento.
    // Canal tipado: cancelamento não é erro da página (ver
    // ThumbnailError), então não passa pelo ReplyReceiver comum.
    let receiver: Rc<RefCell<Option<mpsc::Receiver<crate::engine::ThumbnailResult>>>> =
        Rc::new(RefCell::new(None));
    let receiver_slot = receiver.clone();
    let thumbnail = thumbnail.clone();
    let preview_weak = preview.downgrade();
    let retry_path = path.clone();
    let retry_surface_state = surface_state.clone();
    let retry_preview = preview.clone();
    let retry_label = label.clone();
    let thumbnail_for_handler = thumbnail.clone();
    let dispatch = crate::ui_dispatch::register(Rc::new(move || {
        let thumbnail = &thumbnail_for_handler;
        if thumbnail.generation.load(Ordering::Relaxed) != generation_id {
            // Geração mudou no meio (troca de tamanho, repovoar):
            // se o item continua visível mostrando esta página,
            // pedir de novo na geração atual — senão o placeholder
            // fica preso até rolar para longe e voltar (branco
            // intermitente ao rolar/trocar tamanho).
            if prefetch {
                thumbnail
                    .prefetch_requested
                    .borrow_mut()
                    .remove(&(page_index, sizing.max_edge));
            } else if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                retry_thumbnail(
                    thumbnail,
                    ThumbnailRenderRequest {
                        page_index,
                        token,
                        path: retry_path.clone(),
                        rotation,
                        sizing,
                        surface_state: retry_surface_state.clone(),
                        preview: retry_preview.clone(),
                        label: retry_label.clone(),
                        prefetch,
                    },
                    attempts,
                    cancellations,
                    crate::engine::ThumbnailError::Cancelled,
                );
            }
            return false;
        }
        let result = receiver_slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(pixels))) => {
                let bytes = pixels.pixels.len();
                if let Ok(surface) = gtk4::cairo::ImageSurface::create_for_data(
                    pixels.pixels,
                    gtk4::cairo::Format::ARgb32,
                    pixels.width,
                    pixels.height,
                    pixels.stride,
                ) {
                    let in_cache =
                        thumbnail
                            .cache
                            .borrow_mut()
                            .insert(key.clone(), surface.clone(), bytes);
                    if !in_cache && thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token)
                    {
                        thumbnail
                            .bound_charges
                            .borrow_mut()
                            .insert(page_index, crate::cache::BudgetCharge::new(bytes));
                    }
                    // Só pinta se o item ainda mostra esta página.
                    if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                        thumbnail.pending.borrow_mut().remove(&page_index);
                        label.set_text(&format!("{}", page_index + 1));
                        label.set_tooltip_text(None);
                        *surface_state.borrow_mut() = Some(surface);
                        if let Some(preview) = preview_weak.upgrade() {
                            preview.queue_draw();
                        }
                    }
                } else if !prefetch
                    && thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token)
                {
                    // Superfície não montou: tenta de novo como
                    // qualquer falha, nada de terminal silencioso.
                    retry_thumbnail(
                        thumbnail,
                        ThumbnailRenderRequest {
                            page_index,
                            token,
                            path: retry_path.clone(),
                            rotation,
                            sizing,
                            surface_state: retry_surface_state.clone(),
                            preview: retry_preview.clone(),
                            label: retry_label.clone(),
                            prefetch,
                        },
                        attempts,
                        cancellations,
                        crate::engine::ThumbnailError::Failed(tr(
                            "The thumbnail could not be generated (internal failure while reading the PDF).",
                        )),
                    );
                }
                false
            }
            Some(Ok(Err(error))) => {
                if prefetch {
                    // Pré-busca que não veio: libera a marca para
                    // um bind futuro pedir de novo (visível ou
                    // pré-busca), sem retry escondido.
                    thumbnail
                        .prefetch_requested
                        .borrow_mut()
                        .remove(&(page_index, sizing.max_edge));
                } else if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                    retry_thumbnail(
                        thumbnail,
                        ThumbnailRenderRequest {
                            page_index,
                            token,
                            path: retry_path.clone(),
                            rotation,
                            sizing,
                            surface_state: retry_surface_state.clone(),
                            preview: retry_preview.clone(),
                            label: retry_label.clone(),
                            prefetch,
                        },
                        attempts,
                        cancellations,
                        error,
                    );
                }
                false
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                // Canal caiu sem resposta: mesmo tratamento, nada
                // de miniatura morta em silêncio.
                if prefetch {
                    thumbnail
                        .prefetch_requested
                        .borrow_mut()
                        .remove(&(page_index, sizing.max_edge));
                } else if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
                    retry_thumbnail(
                        thumbnail,
                        ThumbnailRenderRequest {
                            page_index,
                            token,
                            path: retry_path.clone(),
                            rotation,
                            sizing,
                            surface_state: retry_surface_state.clone(),
                            preview: retry_preview.clone(),
                            label: retry_label.clone(),
                            prefetch,
                        },
                        attempts,
                        cancellations,
                        crate::engine::ThumbnailError::Failed(tr("The thumbnail did not respond.")),
                    );
                }
                false
            }
            _ => true,
        }
    }));
    let rx = thumbnail.poppler.thumbnail(
        thumbnail.owner,
        generation_id,
        path,
        page_index,
        rotation,
        sizing.max_edge,
        crate::ui_dispatch::wake_fn(dispatch),
        prefetch,
    );
    *receiver.borrow_mut() = Some(rx);
}

/// Tenta de novo (com espera crescente até o teto) enquanto o
/// item continua visível — sem desistir. O rótulo é sempre
/// "carregando"; erro repetido mostra o motivo no tooltip, mas
/// a tentativa periódica continua (o arquivo pode ter sido
/// regenerado, a senha pode ter sido digitada, a fila esvaziou).
/// O retry para sozinho quando o item desvincula, recicla para
/// outra página ou o documento/tamanho troca: o token guardado
/// deixa de conferir e o timer morre sem pedir nada. Cada
/// tentativa registra um tratador novo e o anterior já retornou
/// `false` (removido do registro), então nada vaza por retry.
fn retry_thumbnail(
    thumbnail: &ThumbnailContext,
    request: ThumbnailRenderRequest,
    attempts: u32,
    cancellations: u32,
    failure: crate::engine::ThumbnailError,
) {
    let (attempts, cancellations) = thumbnail_retry_counts(
        attempts,
        cancellations,
        matches!(failure, crate::engine::ThumbnailError::Cancelled),
    );
    // Fora da janela da barra não tenta de novo agora: volta
    // para a espera e pede ao rolar para dentro. Sem isto, os
    // itens ligados longe da vista disputavam o pool com os da
    // tela, despejando justamente os visíveis pelo teto.
    if !thumbnail_in_request_range(thumbnail, request.page_index) {
        defer_thumbnail(
            thumbnail,
            request.page_index,
            request.token,
            attempts,
            cancellations,
        );
        return;
    }
    let delay = thumbnail_retry_delay(attempts.saturating_add(cancellations));
    request.label.set_text(&trf(
        "{page} · loading…",
        &[("page", (request.page_index + 1).to_string())],
    ));
    match &failure {
        crate::engine::ThumbnailError::Failed(reason) if thumbnail_retry_shows_reason(attempts) => {
            request.label.set_tooltip_text(Some(reason));
        }
        crate::engine::ThumbnailError::Failed(_) => {
            request.label.set_tooltip_text(None);
        }
        // Cancelamento não apaga o motivo já mostrado.
        crate::engine::ThumbnailError::Cancelled => {}
    }
    let thumbnail = thumbnail.clone();
    let page_index = request.page_index;
    let token = request.token;
    gtk4::glib::timeout_add_local_once(delay, move || {
        // Só tenta se o item ainda mostra esta página (não foi
        // reciclado nem saiu da vista no meio da espera) e continua
        // na janela da barra; fora dela, volta para a espera.
        if thumbnail.bound_tokens.borrow().get(&page_index) == Some(&token) {
            if thumbnail_in_request_range(&thumbnail, page_index) {
                request_thumbnail_render_retry(&thumbnail, request, attempts, cancellations);
            } else {
                defer_thumbnail(&thumbnail, page_index, token, attempts, cancellations);
            }
        }
    });
}

/// Pede as miniaturas pendentes que estão na janela da barra
/// (com margem). Chamado no bind, ao rolar, ao medir a lista e
/// ao repovoar: é o único caminho que transforma item ligado em
/// pedido, para o bloco de itens que o GtkListView liga na
/// abertura não afogar o pool. Quem já chegou ao cache pela
/// pré-busca pinta direto, sem pedido novo.
fn request_visible_thumbnails(thumbnail: &ThumbnailContext) {
    let Some((_, _, page_count, sizing)) = thumbnail.shown.borrow().clone() else {
        return;
    };
    let adjustment = thumbnail.scrolled.vadjustment();
    let Some((first, last)) = thumbnail_request_range(
        adjustment.value(),
        adjustment.page_size(),
        sizing.item_height(),
        page_count,
    ) else {
        return;
    };
    for page_index in first..=last {
        // Tira da espera só para pedir/pintar; se falhar fora da
        // janela, o tratador devolve para a espera.
        let Some(mut pending) = thumbnail.pending.borrow_mut().remove(&page_index) else {
            continue;
        };
        if pending.requested
            || thumbnail.bound_tokens.borrow().get(&page_index) != Some(&pending.token)
        {
            thumbnail.pending.borrow_mut().insert(page_index, pending);
            continue;
        }
        let scale = f64::from(pending.sizing.max_edge) / 1000.0;
        let key = RenderKey::new(pending.path.clone(), page_index, scale, pending.rotation);
        if let Some(surface) = thumbnail.cache.borrow_mut().get(&key).cloned() {
            pending.label.set_text(&format!("{}", page_index + 1));
            pending.label.set_tooltip_text(None);
            *pending.surface_state.borrow_mut() = Some(surface);
            pending.preview.queue_draw();
            continue;
        }
        pending.requested = true;
        let attempts = pending.attempts;
        let cancellations = pending.cancellations;
        let request = ThumbnailRenderRequest {
            page_index,
            token: pending.token,
            path: pending.path.clone(),
            rotation: pending.rotation,
            sizing: pending.sizing,
            surface_state: pending.surface_state.clone(),
            preview: pending.preview.clone(),
            label: pending.label.clone(),
            prefetch: false,
        };
        thumbnail.pending.borrow_mut().insert(page_index, pending);
        request_thumbnail_render_retry(thumbnail, request, attempts, cancellations);
        request_prefetch_neighbors(thumbnail, page_index, page_count);
    }
}

/// Pré-busca das vizinhas (±1, ±2) de uma página visível, em
/// prioridade menor: rolar um pouco encontra a miniatura pronta,
/// sem competir com a visível. Só a partir de página na janela —
/// item ligado longe da vista não dispara pré-busca.
fn request_prefetch_neighbors(thumbnail: &ThumbnailContext, page_index: i32, page_count: i32) {
    let Some(pending) = thumbnail.pending.borrow().get(&page_index).map(|pending| {
        (
            pending.path.clone(),
            pending.rotation,
            pending.sizing,
            pending.preview.clone(),
            pending.label.clone(),
        )
    }) else {
        return;
    };
    let (path, rotation, sizing, preview, label) = pending;
    let scale = f64::from(sizing.max_edge) / 1000.0;
    for neighbor in [
        page_index - 2,
        page_index - 1,
        page_index + 1,
        page_index + 2,
    ] {
        if neighbor < 0 || neighbor >= page_count {
            continue;
        }
        let key = RenderKey::new(path.clone(), neighbor, scale, rotation);
        if thumbnail.cache.borrow().contains(&key)
            || !thumbnail
                .prefetch_requested
                .borrow_mut()
                .insert((neighbor, sizing.max_edge))
        {
            continue;
        }
        request_thumbnail_render(
            thumbnail,
            ThumbnailRenderRequest {
                page_index: neighbor,
                token: u64::MAX,
                path: path.clone(),
                rotation,
                sizing,
                surface_state: Rc::new(RefCell::new(None)),
                preview: preview.clone(),
                label: label.clone(),
                prefetch: true,
            },
        );
    }
}

/// Devolve a miniatura para a espera sem pedido: falhou ou o
/// retry venceu fora da janela da barra. O rótulo volta a ser só
/// o número (não está carregando) e o pedido sai quando o item
/// rolar para dentro, com os contadores de espera preservados.
fn defer_thumbnail(
    thumbnail: &ThumbnailContext,
    page_index: i32,
    token: u64,
    attempts: u32,
    cancellations: u32,
) {
    let mut pending = thumbnail.pending.borrow_mut();
    if let Some(entry) = pending.get_mut(&page_index) {
        if entry.token == token {
            entry.requested = false;
            entry.attempts = attempts;
            entry.cancellations = cancellations;
            entry.label.set_text(&format!("{}", page_index + 1));
        }
    }
}

/// Monta a lista virtualizada de miniaturas (todas as páginas).
/// Liga um item da lista à página: tamanho, número, cache e
/// pedido de render quando a miniatura ainda não existe.
fn bind_thumbnail_item(bind_thumbnail: &ThumbnailContext, item: &gtk4::glib::Object) {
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
    let Some((path, rotation, _page_count, sizing)) = bind_thumbnail.shown.borrow().clone() else {
        return;
    };
    let token = bind_thumbnail.next_token.get().wrapping_add(1);
    bind_thumbnail.next_token.set(token);
    bind_thumbnail
        .bound_tokens
        .borrow_mut()
        .insert(page_index, token);
    bind_thumbnail
        .bound_contents
        .borrow_mut()
        .insert(page_index, content.clone());
    if thumbnail_is_current(page_index, bind_thumbnail.last_current_page.get()) {
        content.add_css_class("thumbnail-current");
    } else {
        content.remove_css_class("thumbnail-current");
    }
    content.set_size_request(sizing.frame_width + 8, sizing.item_height());
    preview.set_content_width(sizing.frame_width);
    preview.set_content_height(sizing.frame_height);
    preview.set_size_request(sizing.frame_width, sizing.frame_height);
    label.set_text(&format!("{}", page_index + 1));
    label.set_tooltip_text(None);
    content.set_tooltip_text(Some(&trf(
        "Go to page {page}",
        &[("page", (page_index + 1).to_string())],
    )));

    let scale = f64::from(sizing.max_edge) / 1000.0;
    let cached = path.as_ref().and_then(|path| {
        let key = RenderKey::new(path.clone(), page_index, scale, rotation);
        let mut cache = bind_thumbnail.cache.borrow_mut();
        // Exata ou, enquanto ela não chega, a mesma página em outro
        // tamanho que já esteja no cache (nunca outra página).
        cache.get(&key).cloned().or_else(|| {
            let interim = cache
                .keys()
                .find(|candidate| {
                    candidate.path == *path
                        && candidate.page_index == page_index
                        && candidate.rotation == rotation
                })
                .cloned();
            interim.and_then(|candidate| cache.peek(&candidate).cloned())
        })
    });
    let exact_cached = path.as_ref().is_some_and(|path| {
        let key = RenderKey::new(path.clone(), page_index, scale, rotation);
        bind_thumbnail.cache.borrow().contains(&key)
    });
    let surface_state = Rc::new(RefCell::new(cached));
    let draw_surface = surface_state.clone();
    preview.set_draw_func(move |_, context, _, _| {
        draw_thumbnail(context, sizing, draw_surface.borrow().as_ref(), page_index);
    });
    preview.queue_draw();
    if !exact_cached {
        if let Some(path) = &path {
            // Não pede já: ligado não é visível. Guarda na espera
            // e deixa a janela da barra decidir quem pede (na
            // abertura o GtkListView liga centenas de itens de
            // uma vez, e pedir todos afogava o pool).
            bind_thumbnail.pending.borrow_mut().insert(
                page_index,
                PendingThumbnail {
                    token,
                    path: path.clone(),
                    rotation,
                    sizing,
                    surface_state,
                    preview: preview.clone(),
                    label: label.clone(),
                    requested: false,
                    attempts: 0,
                    cancellations: 0,
                },
            );
            request_visible_thumbnails(bind_thumbnail);
        }
    } else {
        bind_thumbnail.pending.borrow_mut().remove(&page_index);
    }
}
fn build_thumbnail_list(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    poppler: Arc<crate::poppler_service::PopplerService>,
) -> (gtk4::ScrolledWindow, gtk4::Label, ThumbnailContext) {
    install_thumbnail_highlight_css();
    let model = gtk4::StringList::new(&[]);
    // Sem seleção: o destaque da página atual é classe CSS
    // própria. Com SingleSelection, rolar a barra arrastava a
    // seleção (o fundo) para longe da página atual e ele voltava
    // depois — o "fundo pulando". Clicar continua ativando o
    // item (connect_activate), seleção nunca foi o clique.
    let selection = gtk4::NoSelection::new(Some(model.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    let list_view = gtk4::ListView::new(Some(selection), Some(factory.clone()));
    list_view.set_single_click_activate(true);
    list_view.set_vexpand(true);

    let placeholder = gtk4::Label::new(Some(&tr("Open a PDF to see the thumbnails.")));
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
        poppler,
        owner: crate::app::next_controller_id(),
        model,
        list_view: list_view.clone(),
        placeholder: placeholder.clone(),
        scrolled: scrolled.clone(),
        tab_manager: Rc::downgrade(tab_manager),
        shown: Rc::new(RefCell::new(None)),
        last_current_page: Rc::new(Cell::new(-1)),
        bound_tokens: Rc::new(RefCell::new(HashMap::new())),
        bound_contents: Rc::new(RefCell::new(HashMap::new())),
        bound_charges: Rc::new(RefCell::new(HashMap::new())),
        next_token: Rc::new(Cell::new(0)),
        last_fingerprint: Rc::new(RefCell::new(None)),
        size_buttons: Rc::new(RefCell::new(None)),
        prefetch_requested: Rc::new(RefCell::new(std::collections::HashSet::new())),
        pending: Rc::new(RefCell::new(HashMap::new())),
    };

    // Rolar, medir ou redimensionar a barra muda quem está na
    // janela: quem entrou pede a miniatura agora. É este aviso
    // que acorda os itens ligados na abertura (lista ainda sem
    // altura) quando a janela passa a existir.
    {
        let adjustment = scrolled.vadjustment();
        for property in ["value", "page-size", "upper"] {
            let scroll_thumbnail = thumbnail.clone();
            adjustment.connect_notify_local(Some(property), move |_, _| {
                request_visible_thumbnails(&scroll_thumbnail);
            });
        }
    }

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
        bind_thumbnail_item(&bind_thumbnail, item);
    });

    let unbind_thumbnail = thumbnail.clone();
    factory.connect_unbind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let position = item.position() as i32;
        // Só desliga o que é deste item: se a página já foi
        // religada noutro item (reciclagem/relayout), o token e a
        // espera novos ficam — removê-los deixava o item visível
        // sem pedido e sem retry, só com o número.
        let own_content = item
            .child()
            .and_then(|child| child.downcast::<gtk4::Box>().ok());
        let is_own = own_content.as_ref().is_some_and(|own| {
            unbind_thumbnail
                .bound_contents
                .borrow()
                .get(&position)
                .is_some_and(|bound| bound == own)
        });
        if is_own {
            unbind_thumbnail.bound_tokens.borrow_mut().remove(&position);
            unbind_thumbnail
                .bound_charges
                .borrow_mut()
                .remove(&position);
            unbind_thumbnail.pending.borrow_mut().remove(&position);
            if let Some(content) = unbind_thumbnail
                .bound_contents
                .borrow_mut()
                .remove(&position)
            {
                // Item reciclado não carrega o destaque para a
                // próxima página que ele mostrar.
                content.remove_css_class("thumbnail-current");
            }
        }
    });

    // Clicar numa miniatura vai para a página, pelo sinal de
    // ativação. Rolar a barra não navega nem mexe no destaque: a
    // barra rola independente da tela principal.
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

    (scrolled, placeholder, thumbnail)
}

/// Sincroniza a barra com o documento/página atuais. Chamado a cada
/// mudança de estado; no caminho comum (só navegação) mexe apenas no
/// destaque e, se a página saiu da vista, rola a barra até ela.
/// − desabilita em Pequenas, + em Grandes (degraus existentes).
fn refresh_thumbnail_size_buttons(thumbnail: &ThumbnailContext) {
    if let Some((smaller, larger)) = thumbnail.size_buttons.borrow().as_ref() {
        let size = crate::session::normalize_thumbnail_size(
            &crate::session::current_app_settings().thumbnail_size,
        );
        smaller.set_sensitive(size != "small");
        larger.set_sensitive(size != "large");
    }
}

fn populate_thumbnails(controller: &ViewerController, thumbnail: &ThumbnailContext) {
    refresh_thumbnail_size_buttons(thumbnail);
    // First page first: thumbnails wait until it is presented
    // instead of competing with it for the Poppler lock.
    if controller.runtime.first_page_pending.get() {
        thumbnail.generation.fetch_add(1, Ordering::Relaxed);
        *thumbnail.shown.borrow_mut() = None;
        thumbnail.prefetch_requested.borrow_mut().clear();
        thumbnail.bound_tokens.borrow_mut().clear();
        thumbnail.bound_charges.borrow_mut().clear();
        thumbnail.pending.borrow_mut().clear();
        thumbnail.last_current_page.set(-1);
        let count = thumbnail.model.n_items();
        if count > 0 {
            thumbnail.model.splice(0, count, &[]);
        }
        thumbnail.placeholder.set_text(&tr("Loading thumbnails…"));
        thumbnail.placeholder.set_visible(true);
        thumbnail.scrolled.set_visible(false);
        return;
    }
    // File regenerated on disk: cached thumbnails are stale.
    if let Some(path) = controller.runtime.state.borrow().path.clone() {
        if let Some(fingerprint) = crate::cache::file_fingerprint(&path) {
            let mut last = thumbnail.last_fingerprint.borrow_mut();
            let changed = matches!(&*last, Some((last_path, last_fp))
                if *last_path == path && *last_fp != fingerprint);
            if changed {
                thumbnail.cache.borrow_mut().clear();
                thumbnail.generation.fetch_add(1, Ordering::Relaxed);
                *thumbnail.shown.borrow_mut() = None;
                thumbnail.prefetch_requested.borrow_mut().clear();
                thumbnail.prefetch_requested.borrow_mut().clear();
            }
            *last = Some((path, fingerprint));
        }
    }
    let (path, rotation, page_count, current_page) = {
        let state = controller.runtime.state.borrow();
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
        thumbnail.bound_charges.borrow_mut().clear();
        thumbnail.pending.borrow_mut().clear();
        *thumbnail.shown.borrow_mut() = Some(wanted);
        // O modelo é só contagem: o bind usa a posição do item,
        // não o texto. Strings vazias evitam 20 mil alocações de
        // rótulo num documento de 20 mil páginas.
        let refs: Vec<&str> = vec![""; page_count.max(0) as usize];
        let old_count = thumbnail.model.n_items();
        thumbnail.model.splice(0, old_count, &refs);
        thumbnail.last_current_page.set(current_page);
        // Bind durante o splice pode ter destacado a página
        // anterior; o fundo certo é o da página atual.
        refresh_thumbnail_highlight(thumbnail);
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
                    request_visible_thumbnails(&thumbnail);
                }
            });
        }
    }
    let has_pages = page_count > 0;
    thumbnail.placeholder.set_visible(!has_pages);
    thumbnail.scrolled.set_visible(has_pages);
    if !has_pages {
        thumbnail.placeholder.set_text(&if path.is_some() {
            tr("This PDF contains no available pages.")
        } else {
            tr("Open a PDF to see the thumbnails.")
        });
        return;
    }
    if rebuild {
        return;
    }
    // Só a página mudou: destaca a atual e acompanha se ela saiu da
    // vista da barra (sem brigar com a rolagem do usuário).
    if thumbnail.last_current_page.replace(current_page) != current_page {
        refresh_thumbnail_highlight(thumbnail);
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
    if controller.runtime.first_page_pending.get() {
        append_sidebar_message(list, &tr("Loading the document structure…"), 4);
        return;
    }

    let Some(path) = controller.runtime.state.borrow().path.clone() else {
        append_sidebar_message(list, &tr("Open a document to load the outline."), 4);
        return;
    };

    append_sidebar_message(list, &tr("Loading the document structure…"), 4);
    // Sumário pelo serviço (cacheado no documento aberto); resposta
    // por evento, geração velha descartada na fila.
    let receiver: crate::ui_dispatch::ReplyReceiver<Vec<crate::engine::OutlineEntry>> =
        Rc::new(RefCell::new(None));
    let receiver_slot = receiver.clone();
    let weak_list = list.downgrade();
    let controller_for_dispatch = controller.clone();
    let dispatch = crate::ui_dispatch::register(Rc::new(move || {
        if generation.load(Ordering::Relaxed) != request_id {
            return false;
        }
        let result = receiver_slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(result)) => {
                if let Some(list) = weak_list.upgrade() {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    populate_outline_result(&list, &controller_for_dispatch, result);
                }
                false
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                if let Some(list) = weak_list.upgrade() {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    append_sidebar_message(
                        &list,
                        &tr("Reading the outline was interrupted before it finished."),
                        4,
                    );
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.outline(
        controller.runtime.id,
        request_id,
        path,
        crate::ui_dispatch::wake_fn(dispatch),
    );
    *receiver.borrow_mut() = Some(rx);
}

/// Quantas linhas do sumário nascem de uma vez. Sumário enorme
/// (10 mil itens no teto do motor) construía 10 mil linhas/botões
/// na interface mesmo com o painel escondido — RSS de 300 MB na
/// auditoria. Agora nascem as primeiras e o botão "mostrar mais"
/// acrescenta o próximo bloco quando a pessoa pedir.
const OUTLINE_CHUNK: usize = 400;

fn populate_outline_result(
    list: &gtk4::ListBox,
    controller: &ViewerController,
    result: Result<Vec<crate::engine::OutlineEntry>, String>,
) {
    match result {
        Ok(entries) if entries.is_empty() => {
            append_sidebar_message(list, &tr("This PDF has no navigable outline."), 4);
        }
        Ok(entries) => {
            let current_page = controller.runtime.state.borrow().page_index;
            let manager = controller.services.tab_manager.clone();
            let total = entries.len();
            let entries = Rc::new(entries);
            append_outline_chunk(list, &entries, 0, current_page, &manager);
            if total >= 10_000 {
                append_sidebar_message(
                    list,
                    &tr("Outline is very large: showing up to 10,000 items."),
                    4,
                );
            }
        }
        Err(error) => {
            append_sidebar_message(
                list,
                &trf(
                    "Could not load the outline: {error}",
                    &[("error", error.to_string())],
                ),
                4,
            );
        }
    }
}

/// Acrescenta o próximo bloco de linhas do sumário e, se ainda
/// restar item, o botão de mostrar mais (que se remove ao clicar).
fn append_outline_chunk(
    list: &gtk4::ListBox,
    entries: &Rc<Vec<crate::engine::OutlineEntry>>,
    start: usize,
    current_page: i32,
    manager: &Weak<RefCell<DocumentTabManager>>,
) {
    let end = (start + OUTLINE_CHUNK).min(entries.len());
    for entry in &entries[start..end] {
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
        button.set_tooltip_text(Some(&trf(
            "Go to page {page}",
            &[("page", (entry.page_index + 1).to_string())],
        )));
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
    if end < entries.len() {
        let row = gtk4::ListBoxRow::new();
        let button = gtk4::Button::with_label(&ntr(
            "Show more of the outline ({count} item remaining)",
            "Show more of the outline ({count} items remaining)",
            (entries.len() - end) as u64,
            &[("count", (entries.len() - end).to_string())],
        ));
        button.set_halign(gtk4::Align::Fill);
        button.set_hexpand(true);
        row.set_child(Some(&button));
        list.append(&row);
        let list_weak = list.downgrade();
        let row_weak = row.downgrade();
        let entries = entries.clone();
        let manager = manager.clone();
        button.connect_clicked(move |_| {
            if let Some(list) = list_weak.upgrade() {
                // O botão sai e o próximo bloco entra no lugar dele
                // (a nota de sumário enorme, se houver, fica depois).
                if let Some(row) = row_weak.upgrade() {
                    list.remove(&row);
                }
                append_outline_chunk(&list, &entries, end, current_page, &manager);
            }
        });
    }
}

fn populate_properties_result(list: &gtk4::ListBox, result: Result<Vec<(String, String)>, String>) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    match result {
        Ok(properties) if properties.is_empty() => {
            append_sidebar_message(list, &tr("No properties available."), 6);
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
                name_label.set_wrap(true);
                name_label.add_css_class("dim-label");
                let value_label = gtk4::Label::new(Some(&value));
                value_label.set_xalign(0.0);
                value_label.set_wrap(true);
                // Valor sem espaços (caminho comprido) quebra no
                // meio: nenhuma linha cortada na largura mínima.
                value_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                value_label.set_selectable(true);
                content.append(&name_label);
                content.append(&value_label);
                row.set_child(Some(&content));
                list.append(&row);
            }
        }
        Err(error) => append_sidebar_message(
            list,
            &trf(
                "Could not read the properties: {error}",
                &[("error", error.to_string())],
            ),
            6,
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
    if controller.runtime.first_page_pending.get() {
        append_sidebar_message(list, &tr("Loading properties…"), 6);
        return;
    }

    let path = controller.runtime.state.borrow().path.clone();
    let Some(path) = path else {
        append_sidebar_message(list, &tr("Open a PDF to see its properties."), 6);
        return;
    };
    append_sidebar_message(list, &tr("Loading properties…"), 6);

    // Propriedades pelo serviço (cacheadas no documento aberto);
    // resposta por evento, geração velha descartada na fila.
    let receiver: crate::ui_dispatch::ReplyReceiver<Vec<(String, String)>> =
        Rc::new(RefCell::new(None));
    let receiver_slot = receiver.clone();
    let weak_list = list.downgrade();
    let dispatch = crate::ui_dispatch::register(Rc::new(move || {
        if generation.load(Ordering::Acquire) != generation_id || weak_list.upgrade().is_none() {
            return false;
        }
        let result = receiver_slot.borrow().as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(result)) => {
                if let Some(list) = weak_list.upgrade() {
                    populate_properties_result(&list, result);
                }
                false
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                if let Some(list) = weak_list.upgrade() {
                    populate_properties_result(
                        &list,
                        Err(tr("Reading was interrupted before it finished.")),
                    );
                }
                false
            }
            _ => true,
        }
    }));
    let rx = controller.services.poppler.properties(
        controller.runtime.id,
        generation_id,
        path,
        crate::ui_dispatch::wake_fn(dispatch),
    );
    *receiver.borrow_mut() = Some(rx);
}

fn append_sidebar_message(list: &gtk4::ListBox, message: &str, vertical_margin: i32) {
    let row = gtk4::ListBoxRow::new();
    let label = gtk4::Label::new(Some(message));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_margin_start(8);
    label.set_margin_end(8);
    label.set_margin_top(vertical_margin);
    label.set_margin_bottom(vertical_margin);
    row.set_child(Some(&label));
    list.append(&row);
}

#[derive(Clone)]
pub struct SidebarBuildContext {
    pub tab_manager: Rc<RefCell<DocumentTabManager>>,
    pub controller: Rc<ViewerController>,
    pub poppler: Arc<crate::poppler_service::PopplerService>,
}

pub fn build_sidebar(context: &SidebarBuildContext) -> (gtk4::Box, gtk4::Box) {
    let tab_manager = context.tab_manager.clone();
    let controller = context.controller.clone();
    let (sidebar_root, smaller, larger, thumbnail_context) =
        build_thumbnail_panel(context, &tab_manager);
    *thumbnail_context.size_buttons.borrow_mut() = Some((smaller.clone(), larger.clone()));
    refresh_thumbnail_size_buttons(&thumbnail_context);
    let (auxiliary_sidebar, auxiliary_stack) = build_auxiliary_shell();
    populate_thumbnails(&controller, &thumbnail_context);
    wire_thumbnail_size_buttons(&tab_manager, &smaller, &larger, &thumbnail_context);
    let (outline_list, properties_list, outline_generation, properties_generation) =
        build_auxiliary_sections(
            &controller,
            &tab_manager,
            &auxiliary_sidebar,
            &auxiliary_stack,
        );
    subscribe_sidebar_updates(
        &tab_manager,
        &thumbnail_context,
        &outline_list,
        &properties_list,
        &outline_generation,
        &properties_generation,
    );
    (sidebar_root, auxiliary_sidebar)
}

/// Painel de miniaturas: título, tamanho P/M/G, fechar e lista.
fn build_thumbnail_panel(
    context: &SidebarBuildContext,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
) -> (gtk4::Box, gtk4::Button, gtk4::Button, ThumbnailContext) {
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
    let panel_title = gtk4::Label::new(Some(&tr("Thumbnails")));
    panel_title.set_xalign(0.0);
    panel_title.set_hexpand(true);
    panel_header.append(&panel_title);
    let smaller_thumbnails_button = gtk4::Button::from_icon_name("bigpdfview-minus-symbolic");
    crate::ui_helpers::set_button_icon_size(
        &smaller_thumbnails_button,
        crate::ui_helpers::ICON_PIXEL_SIZE,
    );
    smaller_thumbnails_button.set_has_frame(false);
    smaller_thumbnails_button.set_size_request(28, 28);
    smaller_thumbnails_button.set_tooltip_text(Some(&tr("Smaller thumbnails")));
    panel_header.append(&smaller_thumbnails_button);
    let larger_thumbnails_button = gtk4::Button::from_icon_name("bigpdfview-plus-symbolic");
    crate::ui_helpers::set_button_icon_size(
        &larger_thumbnails_button,
        crate::ui_helpers::ICON_PIXEL_SIZE,
    );
    larger_thumbnails_button.set_has_frame(false);
    larger_thumbnails_button.set_size_request(28, 28);
    larger_thumbnails_button.set_tooltip_text(Some(&tr("Larger thumbnails")));
    panel_header.append(&larger_thumbnails_button);
    let close_button = gtk4::Button::from_icon_name("bigpdfview-x-symbolic");
    crate::ui_helpers::set_button_icon_size(&close_button, crate::ui_helpers::ICON_PIXEL_SIZE);
    close_button.set_has_frame(false);
    close_button.set_size_request(28, 28);
    close_button.set_tooltip_text(Some(&tr("Hide panel")));
    panel_header.append(&close_button);
    sidebar_root.append(&panel_header);
    sidebar_root.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    let hide_sidebar = sidebar_root.clone();
    close_button.connect_clicked(move |_| {
        hide_sidebar.set_visible(false);
    });

    let (sidebar_scrolled, thumbnail_placeholder, thumbnail_context) =
        build_thumbnail_list(tab_manager, context.poppler.clone());
    sidebar_root.append(&thumbnail_placeholder);
    sidebar_root.append(&sidebar_scrolled);

    (
        sidebar_root,
        smaller_thumbnails_button,
        larger_thumbnails_button,
        thumbnail_context,
    )
}

/// Casca do painel auxiliar (sumário/detalhes).
fn build_auxiliary_shell() -> (gtk4::Box, gtk4::Stack) {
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
    let auxiliary_title = gtk4::Label::new(Some(&tr("Outline")));
    auxiliary_title.set_xalign(0.0);
    auxiliary_title.set_hexpand(true);
    auxiliary_header.append(&auxiliary_title);
    let auxiliary_close = gtk4::Button::from_icon_name("bigpdfview-x-symbolic");
    crate::ui_helpers::set_button_icon_size(&auxiliary_close, crate::ui_helpers::ICON_PIXEL_SIZE);
    auxiliary_close.set_has_frame(false);
    auxiliary_close.set_tooltip_text(Some(&tr("Hide side panel")));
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
            Some("properties") => tr("Details"),
            _ => tr("Outline"),
        };
        auxiliary_title_for_stack.set_text(&title);
    });
    auxiliary_scrolled.set_child(Some(&auxiliary_stack));
    auxiliary_sidebar.append(&auxiliary_scrolled);

    (auxiliary_sidebar, auxiliary_stack)
}

/// Botões de tamanho das miniaturas: salva e repovoa.
fn wire_thumbnail_size_buttons(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    smaller_thumbnails_button: &gtk4::Button,
    larger_thumbnails_button: &gtk4::Button,
    thumbnail_context: &ThumbnailContext,
) {
    for (button, direction) in [
        (&smaller_thumbnails_button, -1),
        (&larger_thumbnails_button, 1),
    ] {
        let thumbnail = thumbnail_context.clone();
        let manager = Rc::downgrade(tab_manager);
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
                    controller.show_error_dialog(&tr("Could not save the thumbnail size"), &error);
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
}

/// Seções Sumário e Detalhes dentro do painel auxiliar.
fn build_auxiliary_sections(
    controller: &Rc<ViewerController>,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    auxiliary_sidebar: &gtk4::Box,
    auxiliary_stack: &gtk4::Stack,
) -> (gtk4::ListBox, gtk4::ListBox, Arc<AtomicU64>, Arc<AtomicU64>) {
    let outline_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    outline_header.set_halign(gtk4::Align::Fill);
    outline_header.set_hexpand(true);
    let outline_label = gtk4::Label::new(Some(&tr("PDF outline")));
    outline_label.set_halign(gtk4::Align::Start);
    outline_label.set_hexpand(true);
    outline_label.set_markup(&format!("<b>{}</b>", tr("PDF outline")));
    outline_header.append(&outline_label);
    let refresh_outline = gtk4::Button::with_label(&tr("Refresh"));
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
    let outline_manager = Rc::downgrade(tab_manager);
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
    // Respiro das bordas do painel: texto e lista não colam na
    // lateral (apontamento do Elton).
    outline_section.set_margin_start(12);
    outline_section.set_margin_end(12);
    outline_section.set_margin_top(10);
    outline_section.set_margin_bottom(12);
    outline_section.append(&outline_header);
    outline_section.append(&outline_list);
    auxiliary_stack.add_titled(&outline_section, Some("outline"), &tr("Outline"));

    let properties_list = gtk4::ListBox::new();
    properties_list.set_selection_mode(gtk4::SelectionMode::None);
    properties_list.set_css_classes(&["boxed-list"]);
    let properties_generation = Arc::new(AtomicU64::new(0));
    populate_properties_list(&properties_list, controller, properties_generation.clone());
    let properties_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    properties_section.set_margin_start(12);
    properties_section.set_margin_end(12);
    properties_section.set_margin_top(10);
    properties_section.set_margin_bottom(12);
    let properties_title = gtk4::Label::new(Some(&format!("<b>{}</b>", tr("Document details"))));
    properties_title.set_use_markup(true);
    properties_title.set_xalign(0.0);
    properties_section.append(&properties_title);
    properties_section.append(&properties_list);
    auxiliary_stack.add_titled(&properties_section, Some("properties"), &tr("Details"));
    let auxiliary_switcher = gtk4::StackSwitcher::new();
    auxiliary_switcher.set_stack(Some(auxiliary_stack));
    auxiliary_switcher.set_halign(gtk4::Align::Center);
    auxiliary_switcher.set_margin_top(6);
    auxiliary_switcher.set_margin_bottom(10);
    auxiliary_sidebar.append(&auxiliary_switcher);

    (
        outline_list,
        properties_list,
        outline_generation,
        properties_generation,
    )
}

/// Aba ativa e mudanças de estado repovoam miniaturas, sumário e
/// detalhes (sem reler o documento a cada navegação).
fn subscribe_sidebar_updates(
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    thumbnail_context: &ThumbnailContext,
    outline_list: &gtk4::ListBox,
    properties_list: &gtk4::ListBox,
    outline_generation: &Arc<AtomicU64>,
    properties_generation: &Arc<AtomicU64>,
) {
    let thumbnail_context = thumbnail_context.clone();
    let outline_list = outline_list.clone();
    let properties_list = properties_list.clone();
    let outline_generation = outline_generation.clone();
    let properties_generation = properties_generation.clone();
    let active_outline = outline_list.clone();
    let active_properties = properties_list.clone();
    let active_properties_generation = properties_generation.clone();
    let active_thumbnail = thumbnail_context.clone();
    let observed_controllers = Rc::new(RefCell::new(std::collections::HashSet::<u64>::new()));
    let weak_tab_manager = Rc::downgrade(tab_manager);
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
            let controller_id = active_controller.runtime.id;
            if !observed_controllers.borrow_mut().insert(controller_id) {
                return;
            }
            let watched_state = active_controller.runtime.state.clone();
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
            let observed_path = Rc::new(RefCell::new(
                active_controller.runtime.state.borrow().path.clone(),
            ));
            let observed_first_page_pending = Rc::new(Cell::new(
                active_controller.runtime.first_page_pending.get(),
            ));
            active_controller.subscribe_state_changes(move || {
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                let is_active = manager
                    .borrow()
                    .active_controller()
                    .is_some_and(|current| Rc::ptr_eq(&current.runtime.state, &watched_state));
                if !is_active {
                    return;
                }
                let Some(controller) = manager.borrow().active_controller() else {
                    return;
                };
                // First page just presented: the deferred outline /
                // properties / thumbnails load now.
                let first_page_released = observed_first_page_pending
                    .replace(controller.runtime.first_page_pending.get())
                    && !controller.runtime.first_page_pending.get();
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
                    let state = controller.runtime.state.borrow();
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
}

#[cfg(test)]
mod tests {
    use super::{
        stepped_thumbnail_size, thumbnail_is_current, thumbnail_page_visible,
        thumbnail_request_range, thumbnail_retry_counts, thumbnail_retry_delay,
        thumbnail_retry_shows_reason, thumbnail_sizing,
    };

    #[test]
    fn thumbnail_requests_only_cover_the_sidebar_window() {
        // Regressão: na abertura o GtkListView liga centenas de
        // itens com a lista ainda sem altura; pedir miniatura de
        // todos afogava o pool e as páginas na tela ficavam só
        // com o número. Sem janela medida, não pede nada.
        assert_eq!(thumbnail_request_range(0.0, 0.0, 218, 477), None);
        // Janela no topo (3 itens visíveis): pede os visíveis
        // mais a margem, não o documento inteiro.
        assert_eq!(thumbnail_request_range(0.0, 654.0, 218, 477), Some((0, 5)));
        // Rolado para o meio: faixa acompanha a janela.
        let (first, last) =
            thumbnail_request_range(218.0 * 100.0, 654.0, 218, 477).expect("faixa no meio");
        assert_eq!((first, last), (98, 105));
        // No fim, a faixa trava na última página.
        let (first, last) =
            thumbnail_request_range(218.0 * 476.0, 654.0, 218, 477).expect("faixa no fim");
        assert_eq!(last, 476);
        assert!(first <= 476);
        // Documento vazio ou item sem altura: nada a pedir.
        assert_eq!(thumbnail_request_range(0.0, 654.0, 218, 0), None);
        assert_eq!(thumbnail_request_range(0.0, 654.0, 0, 477), None);
    }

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
    fn thumbnail_retry_waits_increasingly_and_never_gives_up() {
        // Miniatura visível nunca fica terminal: a espera cresce
        // até o teto de 15 s e continua para sempre enquanto o
        // item estiver na tela.
        let delays: Vec<u64> = (1..=9)
            .map(|failures| thumbnail_retry_delay(failures).as_millis() as u64)
            .collect();
        assert_eq!(
            delays,
            vec![250, 600, 1_200, 2_500, 5_000, 10_000, 15_000, 15_000, 15_000]
        );
        assert_eq!(thumbnail_retry_delay(1_000).as_millis(), 15_000);
        assert_eq!(thumbnail_retry_delay(u32::MAX).as_millis(), 15_000);
    }

    #[test]
    fn thumbnail_cancellation_does_not_burn_error_attempts() {
        // Fila cheia/geração trocada espaça a espera sem contar
        // como erro da página; o motivo só aparece depois de
        // erros de verdade repetidos.
        let (attempts, cancellations) = thumbnail_retry_counts(0, 0, true);
        assert_eq!((attempts, cancellations), (0, 1));
        let (attempts, cancellations) = thumbnail_retry_counts(attempts, cancellations, true);
        assert_eq!((attempts, cancellations), (0, 2));
        assert!(!thumbnail_retry_shows_reason(attempts));
        let (attempts, cancellations) = thumbnail_retry_counts(attempts, cancellations, false);
        assert_eq!((attempts, cancellations), (1, 2));
        assert!(!thumbnail_retry_shows_reason(4));
        assert!(thumbnail_retry_shows_reason(5));
        assert!(thumbnail_retry_shows_reason(50));
        // Contadores saturam em vez de transbordar.
        assert_eq!(
            thumbnail_retry_counts(u32::MAX, u32::MAX, false),
            (u32::MAX, u32::MAX)
        );
    }

    #[test]
    fn thumbnail_highlight_is_only_the_current_page() {
        // O fundo de destaque é da página atual e de nenhuma
        // outra; sem página atual (carregando/fechado), nada
        // destaca — e rolar a barra não entra nesta conta.
        assert!(thumbnail_is_current(7, 7));
        assert!(!thumbnail_is_current(6, 7));
        assert!(!thumbnail_is_current(8, 7));
        assert!(!thumbnail_is_current(0, -1));
        assert!(!thumbnail_is_current(-1, -1));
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
}
