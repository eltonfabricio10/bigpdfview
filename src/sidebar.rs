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
type ThumbnailShown = (Option<PathBuf>, i32, i32, ThumbnailSizing, bool);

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
    /// Arrastar miniatura para fora soltando PDF de uma página.
    drag: crate::thumbnail_drag::ThumbnailDrag,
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

/// Moldura derivada da largura da barra (contínua, sem degrau
/// P/M/G — decisão de produto: arrastar o divisor redimensiona a
/// miniatura junto, e sem botões −/+ sobra espaço para o título).
/// Moldura = barra − 32 (padding do item 8 + barra de rolagem
/// ~14 + folgas 10): na barra mínima (124) a moldura é 92, perto
/// da antiga pequena (84); na máxima (256), 224, acima da antiga
/// grande (196) sem comer o documento. Altura segue a proporção
/// da folha; girado 90/270 a moldura deita dentro da largura.
fn thumbnail_sizing_for_width(bar_width: i32, rotation: i32) -> ThumbnailSizing {
    let bar_width = crate::session::normalize_sidebar_width(bar_width);
    let frame_width = bar_width - 32;
    let aspect_ratio = f64::from(THUMBNAIL_FRAME_HEIGHT) / f64::from(THUMBNAIL_FRAME_WIDTH);
    let frame_height = if rotation.rem_euclid(180) == 0 {
        (f64::from(frame_width) * aspect_ratio).round() as i32
    } else {
        (f64::from(frame_width) / aspect_ratio).round() as i32
    };
    ThumbnailSizing {
        frame_width,
        frame_height: frame_height.max(64),
        max_edge: frame_width.max(frame_height).clamp(96, 320),
    }
}

/// Estado da largura da barra, compartilhado entre o painel
/// (que sabe o documento ativo) e o divisor no layout (que sabe
/// a posição). A largura é do documento: trocar de aba assume a
/// guardada dele; arrastar grava para o documento ativo.
struct SidebarWidthState {
    current_width: Cell<i32>,
    /// Mudança programática de posição (troca de aba/reabertura):
    /// não é arrasto do usuário, não grava nem repovoa.
    applying: Cell<bool>,
    /// Geração do settle do arrasto: só o último timer vale.
    settle_generation: Cell<u64>,
    /// Redimensionar miniaturas já agendado para o próximo
    /// quadro: eventos de arrasto mais rápidos que o quadro
    /// só atualizam a largura pendente, sem repetir o trabalho.
    resize_scheduled: Cell<bool>,
    paned: RefCell<Option<gtk4::glib::WeakRef<gtk4::Paned>>>,
    root: RefCell<Option<gtk4::glib::WeakRef<gtk4::Box>>>,
    thumbnail: RefCell<Option<ThumbnailContext>>,
}

thread_local! {
    /// Algum divisor lateral está sendo arrastado agora. Quem
    /// reajusta a página ao viewport (fit) espera o arrasto
    /// acabar: reajustar no meio do gesto, numa pausa do mouse,
    /// fazia a página pular de escala e a tela tremer.
    static DIVIDER_DRAGGING: Cell<bool> = const { Cell::new(false) };
    static SIDEBAR_WIDTH: SidebarWidthState = const { SidebarWidthState {
        current_width: Cell::new(crate::session::SIDEBAR_WIDTH_DEFAULT),
        applying: Cell::new(false),
        settle_generation: Cell::new(0),
        resize_scheduled: Cell::new(false),
        paned: RefCell::new(None),
        root: RefCell::new(None),
        thumbnail: RefCell::new(None),
    } };
}

pub(crate) fn set_divider_dragging(dragging: bool) {
    DIVIDER_DRAGGING.with(|state| state.set(dragging));
}

pub(crate) fn divider_dragging() -> bool {
    DIVIDER_DRAGGING.with(|state| state.get())
}

/// Limites do divisor: os mesmos da largura guardada.
pub(crate) fn sidebar_min_width() -> i32 {
    crate::session::SIDEBAR_WIDTH_MIN
}

pub(crate) fn sidebar_max_width() -> i32 {
    crate::session::SIDEBAR_WIDTH_MAX
}

/// Posição do divisor durante o arrasto, presa nos limites da
/// barra: continuar estreitando para no mínimo utilizável, a
/// barra não some — esconder é só pelo botão/menu/× do painel.
pub(crate) fn sidebar_drag_width(position: i32) -> i32 {
    position.clamp(sidebar_min_width(), sidebar_max_width())
}

/// Largura para reabrir a barra: a do documento ativo.
pub(crate) fn sidebar_target_width() -> i32 {
    SIDEBAR_WIDTH.with(|state| state.current_width.get())
}

/// O layout registra o divisor para o painel poder ajustar a
/// largura ao trocar de aba.
pub(crate) fn register_sidebar_paned(paned: &gtk4::Paned) {
    SIDEBAR_WIDTH.with(|state| {
        *state.paned.borrow_mut() = Some(paned.downgrade());
    });
}

/// Desconto da barra deste documento na largura visível da
/// página, para o ajuste da primeira página nascer na
/// geometria final: a largura guardada dele pode diferir da
/// posição atual do divisor (documento anterior), e a
/// alocação nova só assenta no quadro seguinte. Com `apply`,
/// o divisor já assume a largura deste documento.
pub(crate) fn sidebar_viewport_delta(controller: &ViewerController, apply: bool) -> i32 {
    let target = controller_sidebar_width(controller);
    let delta = SIDEBAR_WIDTH.with(|state| {
        let Some(paned) = state
            .paned
            .borrow()
            .as_ref()
            .and_then(|paned| paned.upgrade())
        else {
            return 0;
        };
        let visible = paned.start_child().is_some_and(|child| child.is_visible());
        // A largura visível de referência é a do divisor: o
        // desconto é quanto ela muda quando a barra assume a
        // largura deste documento.
        crate::initial_open::viewport_width_after_sidebar(
            paned.width(),
            paned.position(),
            target,
            visible,
        ) - paned.width()
    });
    if apply {
        apply_sidebar_width(target);
    }
    delta
}

/// Aplica a largura do documento ativo no divisor (troca de
/// aba, abertura, reabertura): sem gravar, sem repovoar — quem
/// chama já repovoa com a moldura desta largura.
fn apply_sidebar_width(width: i32) {
    SIDEBAR_WIDTH.with(|state| {
        let width = crate::session::normalize_sidebar_width(width);
        state.current_width.set(width);
        if let Some(root) = state.root.borrow().as_ref().and_then(|root| root.upgrade()) {
            root.set_size_request(crate::session::SIDEBAR_WIDTH_MIN, -1);
        }
        if let Some(paned) = state
            .paned
            .borrow()
            .as_ref()
            .and_then(|paned| paned.upgrade())
        {
            let sidebar_visible = paned.start_child().is_some_and(|child| child.is_visible());
            if sidebar_visible && paned.position() != width {
                state.applying.set(true);
                paned.set_position(width);
                state.applying.set(false);
            }
        }
    });
}

/// Usuário arrastou o divisor: a miniatura acompanha na hora
/// (só a janela visível redimensiona, agrupada por quadro, e a
/// imagem atual escala sem pedir render a cada pixel); ao
/// assentar (250 ms sem mexer), grava a largura para o
/// documento ativo e repovoa pedindo só a janela visível no
/// tamanho novo — sem tempestade de pedidos.
pub(crate) fn note_sidebar_drag(width: i32) {
    let (thumbnail, generation) = SIDEBAR_WIDTH.with(|state| {
        if state.applying.get() {
            return (None, 0);
        }
        let width = crate::session::normalize_sidebar_width(width);
        state.current_width.set(width);
        let generation = state.settle_generation.get().wrapping_add(1);
        state.settle_generation.set(generation);
        (state.thumbnail.borrow().clone(), generation)
    });
    let Some(thumbnail) = thumbnail else {
        return;
    };
    let width = crate::session::normalize_sidebar_width(width);
    // Estado em memória já vale: navegar/trocar de aba no meio
    // do settle não volta para a largura antiga.
    if let Some(controller) = thumbnail
        .tab_manager
        .upgrade()
        .and_then(|manager| manager.borrow().active_controller())
    {
        set_controller_sidebar_width(&thumbnail, &controller, width);
    }
    // Agrupa por quadro: arrastar dispara posição a cada pixel,
    // e redimensionar miniatura a cada evento fazia a tela
    // tremer (relato registrado) — o quadro usa a última largura.
    let schedule_resize = SIDEBAR_WIDTH.with(|state| {
        if state.resize_scheduled.get() {
            false
        } else {
            state.resize_scheduled.set(true);
            true
        }
    });
    if schedule_resize {
        let resize_thumbnail = thumbnail.clone();
        gtk4::glib::idle_add_local_once(move || {
            SIDEBAR_WIDTH.with(|state| state.resize_scheduled.set(false));
            resize_bound_thumbnails(&resize_thumbnail, sidebar_target_width());
        });
    }
    gtk4::glib::timeout_add_local_once(Duration::from_millis(250), move || {
        let current = SIDEBAR_WIDTH.with(|state| state.settle_generation.get());
        if current != generation {
            return;
        }
        let Some(controller) = thumbnail
            .tab_manager
            .upgrade()
            .and_then(|manager| manager.borrow().active_controller())
        else {
            return;
        };
        // Grava junto da vista do documento (debounce de 500 ms
        // já existente) e repovoa na moldura nova.
        let (path, page_index, scale, rotation, layout_mode, zoom_mode, mirrored) = {
            let state = controller.runtime.state.borrow();
            (
                state.path.clone(),
                state.page_index,
                state.scale,
                state.rotation,
                state.layout_mode,
                state.zoom_mode,
                state.mirrored,
            )
        };
        if let Some(path) = path {
            controller.schedule_remember_document_view(
                path,
                page_index,
                scale,
                rotation,
                layout_mode.as_str(),
                zoom_mode.as_str(),
                width,
                mirrored,
            );
        }
        populate_thumbnails(&controller, &thumbnail);
    });
}

/// Largura no estado da aba ativa e das outras abas do mesmo
/// documento (é largura do documento, não da aba).
fn set_controller_sidebar_width(
    thumbnail: &ThumbnailContext,
    controller: &ViewerController,
    width: i32,
) {
    let path = controller.runtime.state.borrow().path.clone();
    controller.runtime.state.borrow_mut().sidebar_width = width;
    if let (Some(path), Some(manager)) = (path, thumbnail.tab_manager.upgrade()) {
        for other in manager.borrow().all_controllers() {
            let mut state = other.runtime.state.borrow_mut();
            if state.path.as_ref() == Some(&path) {
                state.sidebar_width = width;
            }
        }
    }
}

/// Redimensiona só as miniaturas da janela visível da barra
/// para a moldura da largura nova durante o arrasto: a imagem
/// que já está lá escala no desenho (draw usa a alocação),
/// nenhum render novo é pedido aqui. Ligado não é visível — o
/// GtkListView liga centenas de itens (medido: 205 num documento
/// de 477 páginas) e redimensionar todos a cada quadro do
/// arrasto invalidava o layout da lista inteira e fazia a tela
/// tremer (relato registrado). Fora da janela, o item assume a
/// moldura nova ao ligar de novo ou no repovoar do settle.
fn resize_bound_thumbnails(thumbnail: &ThumbnailContext, bar_width: i32) {
    let Some((_, rotation, page_count, shown_sizing, _)) = thumbnail.shown.borrow().clone() else {
        return;
    };
    let sizing = thumbnail_sizing_for_width(bar_width, rotation);
    let adjustment = thumbnail.scrolled.vadjustment();
    // Quem está visível se mede pela altura que a lista tem
    // agora, não pela altura nova: ao diminuir a barra, dividir
    // a rolagem atual pela altura menor apontava para páginas
    // abaixo das visíveis, que ficavam sem redimensionar até o
    // settle — a miniatura descia de soquinho, enquanto ao
    // aumentar a conta incluía as visíveis e fluía (relato do
    // usuário).
    let Some((first, last)) = thumbnail_request_range(
        adjustment.value(),
        adjustment.page_size(),
        effective_thumbnail_item_height(adjustment.upper(), page_count, shown_sizing.item_height()),
        page_count,
    ) else {
        return;
    };
    let bound = thumbnail.bound_contents.borrow();
    for page_index in first..=last {
        let Some(content) = bound.get(&page_index) else {
            continue;
        };
        content.set_size_request(-1, sizing.item_height());
        if let Some(preview) = content
            .first_child()
            .and_then(|child| child.downcast::<gtk4::DrawingArea>().ok())
        {
            preview.set_content_width(0);
            preview.set_content_height(sizing.frame_height);
            preview.set_size_request(-1, sizing.frame_height);
        }
    }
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

/// Altura real de cada item na lista, medida pelo ajuste
/// (altura total / páginas). A altura presumida do dimensionamento
/// é só o mínimo pedido: margem, fonte do número e tema podem
/// deixar o item real mais alto, e a diferença acumula página a
/// página — lá pela página 200 a janela calculada já não cobria
/// os itens visíveis, que ficavam só com o número até o usuário
/// mexer na barra (relato registrado ao trocar de aba).
fn effective_thumbnail_item_height(upper: f64, page_count: i32, fallback: i32) -> i32 {
    if upper > 0.0 && page_count > 0 {
        ((upper / f64::from(page_count)).round() as i32).max(1)
    } else {
        fallback
    }
}

/// A página está na faixa que pode pedir miniatura agora?
fn thumbnail_in_request_range(thumbnail: &ThumbnailContext, page_index: i32) -> bool {
    let Some((_, _, page_count, sizing, _)) = thumbnail.shown.borrow().clone() else {
        return false;
    };
    let adjustment = thumbnail.scrolled.vadjustment();
    thumbnail_request_range(
        adjustment.value(),
        adjustment.page_size(),
        effective_thumbnail_item_height(adjustment.upper(), page_count, sizing.item_height()),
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
            ".thumbnail-item { padding: 4px; border-radius: 8px; } \
             .thumbnail-current { background-color: alpha(@accent_bg_color, 0.28); }",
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

/// Retângulo da folha dentro da moldura da miniatura: a página
/// renderizada ajustada (sem corte) na área interna, centrada,
/// na proporção da própria página. A folha branca desenhada é
/// este retângulo — página fora da proporção da moldura não
/// ganha borda branca inventada nas laterais nem em cima/baixo.
fn thumbnail_page_rect(
    frame_width: f64,
    frame_height: f64,
    surface_width: f64,
    surface_height: f64,
) -> (f64, f64, f64, f64) {
    let margin = 6.0;
    let inner_width = (frame_width - margin * 2.0).max(1.0);
    let inner_height = (frame_height - margin * 2.0).max(1.0);
    let scale = (inner_width / surface_width.max(1.0)).min(inner_height / surface_height.max(1.0));
    let width = surface_width.max(1.0) * scale;
    let height = surface_height.max(1.0) * scale;
    (
        margin + (inner_width - width) / 2.0,
        margin + (inner_height - height) / 2.0,
        width,
        height,
    )
}

fn draw_thumbnail(
    context: &gtk4::cairo::Context,
    width: i32,
    height: i32,
    surface: Option<&gtk4::cairo::ImageSurface>,
    page_index: i32,
    mirrored: bool,
) {
    // A moldura é a alocação atual: arrastar a barra redimensiona
    // o item e a imagem escala junto, sem render novo por pixel.
    let frame_width = f64::from(width.max(1));
    let frame_height = f64::from(height.max(1));
    // Sem fundo escuro pintado na moldura: a sobra entre a
    // folha e a moldura fixa (proporção da página diferente)
    // mostra o fundo da barra/destaque, não uma área escura
    // inventada ao redor da página.

    let page_margin = 6.0;
    let page_width = frame_width - (page_margin * 2.0);
    let page_height = frame_height - (page_margin * 2.0);
    // A folha é o retângulo da página renderizada, na proporção
    // dela — nunca a moldura inteira. A moldura tem proporção
    // fixa (perto de A4); página mais alta/estreita que ela
    // (capa do poemas, 1057×1687 pt) ganhava borda branca
    // lateral inventada que a tela principal não tem.
    let sheet = surface.map(|thumbnail| {
        thumbnail_page_rect(
            frame_width,
            frame_height,
            f64::from(thumbnail.width()),
            f64::from(thumbnail.height()),
        )
    });
    // Sem imagem ainda: folha cinza clara com o número da página,
    // nunca branco piscando nem imagem de outra página.
    if surface.is_none() {
        context.set_source_rgb(0.90, 0.90, 0.91);
    } else {
        context.set_source_rgb(1.0, 1.0, 1.0);
    }
    let (sheet_x, sheet_y, sheet_width, sheet_height) =
        sheet.unwrap_or((page_margin, page_margin, page_width, page_height));
    context.rectangle(sheet_x, sheet_y, sheet_width, sheet_height);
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
    // Sem teto de 1.0: durante o arrasto a imagem atual amplia
    // (um pouco borrada) até o settle pedir o render no tamanho
    // novo; no tamanho assentado a superfície já vem maior.
    // A imagem preenche a folha exatamente: sem sobra branca.
    let scale = sheet_width / surface_width.max(1.0);
    let (draw_x, draw_y, draw_width) = (sheet_x, sheet_y, sheet_width);

    context.save().ok();
    if mirrored {
        context.translate(draw_x + draw_width, draw_y);
        context.scale(-scale, scale);
    } else {
        context.translate(draw_x, draw_y);
        context.scale(scale, scale);
    }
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
                            "The thumbnail could not be made. Try again in a moment.",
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
    let Some((_, _, page_count, sizing, _)) = thumbnail.shown.borrow().clone() else {
        return;
    };
    let adjustment = thumbnail.scrolled.vadjustment();
    let Some((first, last)) = thumbnail_request_range(
        adjustment.value(),
        adjustment.page_size(),
        effective_thumbnail_item_height(adjustment.upper(), page_count, sizing.item_height()),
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
    let Some((path, rotation, _page_count, _shown_sizing, mirrored)) =
        bind_thumbnail.shown.borrow().clone()
    else {
        return;
    };
    // Moldura da largura de agora: item que liga no meio do
    // arrasto já nasce no tamanho novo, sem esperar o settle.
    let sizing = thumbnail_sizing_for_width(sidebar_target_width(), rotation);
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
    content.set_size_request(-1, sizing.item_height());
    preview.set_content_width(0);
    preview.set_content_height(sizing.frame_height);
    preview.set_size_request(-1, sizing.frame_height);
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
    preview.set_draw_func(move |_, context, width, height| {
        draw_thumbnail(
            context,
            width,
            height,
            draw_surface.borrow().as_ref(),
            page_index,
            mirrored,
        );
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
    // Nome para o teclado da janela saber que o foco está na
    // miniatura: lá cima/baixo muda de página; na tela
    // principal, as setas rolam como sempre.
    list_view.set_widget_name("thumbnail-list");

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
        prefetch_requested: Rc::new(RefCell::new(std::collections::HashSet::new())),
        pending: Rc::new(RefCell::new(HashMap::new())),
        drag: crate::thumbnail_drag::ThumbnailDrag::default(),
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

    let setup_thumbnail = thumbnail.clone();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        content.set_tooltip_text(Some(&tr("Drag out to save page as PDF")));
        {
            let resolve_thumbnail = setup_thumbnail.clone();
            let resolve: crate::thumbnail_drag::DragResolver =
                Rc::new(move |content: &gtk4::Box| {
                    let page_index = resolve_thumbnail
                        .bound_contents
                        .borrow()
                        .iter()
                        .find(|(_, bound)| *bound == content)
                        .map(|(page, _)| *page)?;
                    let (path, _, _, _, _) = resolve_thumbnail.shown.borrow().clone()?;
                    let path = path?;
                    let controller = resolve_thumbnail
                        .tab_manager
                        .upgrade()
                        .and_then(|manager| manager.borrow().active_controller())?;
                    // A barra mostra o documento da aba ativa; se
                    // ela trocou no meio do gesto, não arrasta
                    // página de outro documento.
                    if controller.runtime.state.borrow().path.as_ref() != Some(&path) {
                        return None;
                    }
                    Some((controller, path, page_index))
                });
            setup_thumbnail.drag.attach(&content, resolve);
        }
        // Respiro por padding (não margem): o fundo do destaque
        // cobre a volta inteira da miniatura e do número, em vez
        // de sobrar só do lado direito e embaixo.
        content.add_css_class("thumbnail-item");
        // Largura pela alocação, sem tamanho mínimo da moldura:
        // com mínimo, aumentar a barra esticava a miniatura na
        // hora, mas diminuir ficava preso no mínimo antigo até
        // o redimensionamento agrupado baixar os pedidos — e os
        // itens ligados fora da vista seguravam o mínimo da
        // barra inteira. O resultado era descer de soquinho
        // (relato registrado). Margens fixas de 12px de cada lado
        // + padding de 4px mantêm a moldura em barra − 32, como
        // o dimensionamento espera, nos dois sentidos.
        content.set_halign(gtk4::Align::Fill);
        content.set_margin_start(12);
        content.set_margin_end(12);
        let preview = gtk4::DrawingArea::new();
        preview.set_halign(gtk4::Align::Fill);
        let label = gtk4::Label::new(None);
        label.set_halign(gtk4::Align::Center);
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

/// Largura efetiva da barra do documento desta aba: a guardada
/// dele, ou a do tamanho padrão das Configurações (que continua
/// valendo) para documento novo.
fn controller_sidebar_width(controller: &ViewerController) -> i32 {
    let saved = controller.runtime.state.borrow().sidebar_width;
    crate::session::with_current_app_settings(|settings| {
        crate::session::document_sidebar_width(
            saved,
            crate::session::default_sidebar_width(&settings.thumbnail_size),
        )
    })
}

fn populate_thumbnails(controller: &ViewerController, thumbnail: &ThumbnailContext) {
    // A barra assume a largura deste documento (troca de aba,
    // abertura, settle do arrasto); a moldura deriva dela.
    let bar_width = controller_sidebar_width(controller);
    apply_sidebar_width(bar_width);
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
    let (path, rotation, page_count, current_page, mirrored) = {
        let state = controller.runtime.state.borrow();
        (
            state.path.clone(),
            state.rotation,
            state.page_count,
            state.page_index,
            state.mirrored,
        )
    };
    let sizing = thumbnail_sizing_for_width(bar_width, rotation);
    // Espelho entra no "mostrado": alternar repovoa e redesenha
    // invertido, reaproveitando as superfícies em cache.
    let wanted = (path.clone(), rotation, page_count, sizing, mirrored);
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
                }
                // Pede sempre, mesmo se a página mudou no meio da
                // espera: quem está visível agora não pode ficar
                // pendente até o usuário rolar a barra.
                request_visible_thumbnails(&thumbnail);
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
            effective_thumbnail_item_height(adjustment.upper(), page_count, sizing.item_height()),
            current_page,
        ) {
            thumbnail
                .list_view
                .scroll_to(current_page as u32, gtk4::ListScrollFlags::NONE, None);
        }
    }
    // Troca de aba sem repovoar (mesmo documento) ou navegação:
    // a janela visível pede agora e de novo no idle, depois que
    // o scroll_to assentar — sem depender de notify do ajuste,
    // que não dispara se o valor não mudar.
    request_visible_thumbnails(thumbnail);
    let thumbnail = thumbnail.clone();
    gtk4::glib::idle_add_local_once(move || {
        request_visible_thumbnails(&thumbnail);
    });
}

/// Índice do capítulo da página atual entre as páginas das
/// entradas carregadas: a entrada de maior página que não
/// passa da atual — lendo o meio de um capítulo, marca o
/// capítulo, não apaga. Maior página, não última da lista:
/// sumário nem sempre vem em ordem de página (a "3ª Capa"
/// pode vir no topo apontando para o fim do livro); pegar a
/// última da lista fazia o clique nela pular a seleção e a
/// rolagem para o último item. Empate na mesma página fica
/// com a última entrada (subcapítulo que começa junto).
fn outline_current_index(pages: &[Option<i32>], current_page: i32) -> Option<usize> {
    let mut candidate: Option<(usize, i32)> = None;
    for (index, page) in pages.iter().enumerate() {
        if let Some(page) = page {
            if *page <= current_page && candidate.is_none_or(|(_, best)| *page >= best) {
                candidate = Some((index, *page));
            }
        }
    }
    candidate.map(|(index, _)| index)
}

/// Move só a seleção do sumário para o capítulo da página
/// atual, sem reler o documento.
/// Usado na navegação quando o documento não mudou (B8).
#[allow(deprecated)]
fn refresh_outline_current(list: &gtk4::ListBox, current_page: i32) {
    let mut rows: Vec<gtk4::ListBoxRow> = Vec::new();
    let mut pages: Vec<Option<i32>> = Vec::new();
    let mut child = list.first_child();
    while let Some(row) = child {
        child = row.next_sibling();
        let Ok(row) = row.clone().downcast::<gtk4::ListBoxRow>() else {
            continue;
        };
        pages.push(
            row.widget_name()
                .strip_prefix("outline-page-")
                .and_then(|page| page.parse::<i32>().ok()),
        );
        rows.push(row);
    }
    let candidate =
        outline_current_index(&pages, current_page).and_then(|index| rows.into_iter().nth(index));
    match candidate {
        Some(row) => {
            list.select_row(Some(&row));
            scroll_outline_row_into_view(list, &row);
        }
        None => list.unselect_all(),
    }
}

/// Rola a lista do sumário até a linha selecionada ficar
/// visível (navegar longe mudava a seleção fora da vista).
/// Linha já visível não mexe na rolagem.
fn scroll_outline_row_into_view(list: &gtk4::ListBox, row: &gtk4::ListBoxRow) {
    if !list.is_visible() || row.height() <= 0 {
        return;
    }
    let Some(scrolled) = list
        .ancestor(gtk4::ScrolledWindow::static_type())
        .and_then(|widget| widget.downcast::<gtk4::ScrolledWindow>().ok())
    else {
        return;
    };
    let adjustment = scrolled.vadjustment();
    let viewport = adjustment.page_size();
    if viewport <= 0.0 {
        return;
    }
    // Posição da linha dentro da área visível; fora dela, rola
    // para a linha ficar no meio da vista.
    let Some(point) = row.compute_point(&scrolled, &gtk4::graphene::Point::new(0.0, 0.0)) else {
        return;
    };
    let row_y = f64::from(point.y());
    let row_height = f64::from(row.height());
    if row_y >= 0.0 && row_y + row_height <= viewport {
        return;
    }
    let content_y = adjustment.value() + row_y;
    let target = (content_y - (viewport - row_height) / 2.0).clamp(
        adjustment.lower(),
        (adjustment.upper() - viewport).max(adjustment.lower()),
    );
    adjustment.set_value(target);
}

/// Linha do sumário entra antes do aviso de corte, se houver:
/// o aviso fica sempre no fim, mesmo expandindo blocos.
fn append_outline_row(list: &gtk4::ListBox, row: &gtk4::ListBoxRow) {
    let mut child = list.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if widget.widget_name() == "outline-truncated" {
            if let Ok(warning) = widget.downcast::<gtk4::ListBoxRow>() {
                list.insert(row, warning.index());
                return;
            }
        }
    }
    list.append(row);
}

fn populate_outline_list(
    list: &gtk4::ListBox,
    controller: Rc<ViewerController>,
    generation: Arc<AtomicU64>,
    panel: &AuxiliaryPanel,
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
        // Sem documento não há sumário: o painel mostra só
        // Detalhes, sem aba de sumário vazia ocupando largura.
        panel.set_outline_available(false);
        append_sidebar_message(list, &tr("Open a document to load the outline."), 4);
        return;
    };

    append_sidebar_message(list, &tr("Loading the document structure…"), 4);
    // Sumário pelo serviço (cacheado no documento aberto); resposta
    // por evento, geração velha descartada na fila.
    let receiver: crate::ui_dispatch::ReplyReceiver<crate::engine::DocumentOutline> =
        Rc::new(RefCell::new(None));
    let receiver_slot = receiver.clone();
    let weak_list = list.downgrade();
    let controller_for_dispatch = controller.clone();
    let panel_for_dispatch = panel.clone();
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
                    populate_outline_result(
                        &list,
                        &controller_for_dispatch,
                        &panel_for_dispatch,
                        result,
                    );
                }
                false
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                if let Some(list) = weak_list.upgrade() {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    // Falha ao ler o sumário não vira erro feio:
                    // o painel cai para Detalhes.
                    panel_for_dispatch.set_outline_available(false);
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
    panel: &AuxiliaryPanel,
    result: Result<crate::engine::DocumentOutline, String>,
) {
    match result {
        Ok(outline) if outline.entries.is_empty() => {
            // PDF sem sumário: só Detalhes no painel.
            panel.set_outline_available(false);
            append_sidebar_message(list, &tr("This PDF has no navigable outline."), 4);
        }
        Ok(outline) => {
            panel.set_outline_available(true);
            let current_page = controller.runtime.state.borrow().page_index;
            let manager = controller.services.tab_manager.clone();
            let truncated = outline.truncated;
            let entries = Rc::new(outline.entries);
            append_outline_chunk(list, &entries, 0, current_page, &manager);
            if truncated {
                // Corte real (teto atingido), não tamanho redondo:
                // aviso no fim da lista, depois do "mostrar mais".
                let row = gtk4::ListBoxRow::new();
                row.set_widget_name("outline-truncated");
                let label = gtk4::Label::new(Some(&tr("Part of the outline is not shown.")));
                label.set_xalign(0.0);
                label.set_wrap(true);
                label.set_width_chars(1);
                label.set_margin_start(8);
                label.set_margin_end(8);
                label.set_margin_top(4);
                label.set_margin_bottom(4);
                row.set_child(Some(&label));
                list.append(&row);
            }
        }
        Err(error) => {
            // Falha ao carregar o sumário: cai para Detalhes,
            // sem mensagem de erro ocupando o painel.
            panel.set_outline_available(false);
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
        // Sem página válida a linha é só título: nome próprio
        // para a seleção do capítulo ignorar, sem número falso.
        match entry.page_index {
            Some(page_index) => row.set_widget_name(&format!("outline-page-{page_index}")),
            None => row.set_widget_name("outline-heading"),
        }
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
        // Título longo corta com reticências (inteiro no
        // tooltip), nunca alarga a barra.
        title.set_width_chars(1);
        title.set_max_width_chars(1);
        title.set_tooltip_text(Some(&entry.title));
        title.set_margin_start((entry.depth.min(8) * 12) as i32);
        row_box.append(&title);
        let page_text = entry
            .page_index
            .map(|page_index| format!("{}", page_index + 1))
            .unwrap_or_default();
        let page = gtk4::Label::new(Some(&page_text));
        page.set_xalign(1.0);
        row_box.append(&page);
        button.set_child(Some(&row_box));
        match entry.page_index {
            Some(page_index) => {
                button.set_tooltip_text(Some(&trf(
                    "Go to page {page}",
                    &[("page", (page_index + 1).to_string())],
                )));
                let outline_manager = manager.clone();
                button.connect_clicked(move |_| {
                    if let Some(controller) = outline_manager
                        .upgrade()
                        .and_then(|manager| manager.borrow().active_controller())
                    {
                        controller.navigate_to(page_index);
                    }
                });
            }
            None => button.set_sensitive(false),
        }
        row.set_child(Some(&button));
        append_outline_row(list, &row);
    }
    if end < entries.len() {
        let row = gtk4::ListBoxRow::new();
        // Rótulo próprio elipsando: o texto inteiro como mínimo
        // do botão alargava o painel sozinho (~328px medidos
        // com sumário grande) — título longo elipsa, largura
        // só muda arrastando o divisor.
        let more_text = ntr(
            "Show more of the outline ({count} item remaining)",
            "Show more of the outline ({count} items remaining)",
            (entries.len() - end) as u64,
            &[("count", (entries.len() - end).to_string())],
        );
        let button = gtk4::Button::new();
        let more_label = gtk4::Label::new(Some(&more_text));
        more_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        more_label.set_width_chars(1);
        button.set_child(Some(&more_label));
        button.set_tooltip_text(Some(&more_text));
        button.set_halign(gtk4::Align::Fill);
        button.set_hexpand(true);
        row.set_child(Some(&button));
        append_outline_row(list, &row);
        let list_weak = list.downgrade();
        let row_weak = row.downgrade();
        let entries = entries.clone();
        let manager = manager.clone();
        button.connect_clicked(move |_| {
            if let Some(list) = list_weak.upgrade() {
                // O botão sai e o próximo bloco entra no lugar dele
                // (o aviso de corte, se houver, fica no fim).
                if let Some(row) = row_weak.upgrade() {
                    list.remove(&row);
                }
                // Página atual de agora, não a do carregamento:
                // expandir depois de navegar seleciona o
                // capítulo certo.
                let current_page = manager
                    .upgrade()
                    .and_then(|manager| manager.borrow().active_controller())
                    .map(|controller| controller.runtime.state.borrow().page_index)
                    .unwrap_or(current_page);
                append_outline_chunk(&list, &entries, end, current_page, &manager);
            }
        });
    }
    // Seleção do capítulo atual sobre tudo que já nasceu,
    // incluindo bloco recém-expandido.
    refresh_outline_current(list, current_page);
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
                name_label.set_width_chars(1);
                name_label.add_css_class("dim-label");
                let value_label = gtk4::Label::new(Some(&value));
                value_label.set_xalign(0.0);
                value_label.set_wrap(true);
                // Valor sem espaços (caminho comprido) quebra no
                // meio: nenhuma linha cortada na largura mínima.
                value_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                value_label.set_width_chars(1);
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
    label.set_width_chars(1);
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
    let (sidebar_root, thumbnail_context) = build_thumbnail_panel(context, &tab_manager);
    SIDEBAR_WIDTH.with(|state| {
        *state.thumbnail.borrow_mut() = Some(thumbnail_context.clone());
    });
    let (auxiliary_sidebar, auxiliary_panel) = build_auxiliary_shell();
    populate_thumbnails(&controller, &thumbnail_context);
    let (outline_list, properties_list, outline_generation, properties_generation) =
        build_auxiliary_sections(&controller, &tab_manager, &auxiliary_panel);
    subscribe_sidebar_updates(
        &tab_manager,
        &thumbnail_context,
        &outline_list,
        &properties_list,
        &outline_generation,
        &properties_generation,
        &auxiliary_panel,
    );
    (sidebar_root, auxiliary_sidebar)
}

/// Painel de miniaturas: só a lista, sem cabeçalho. A faixa
/// de abas em largura total já é o andar de cima; um título
/// aqui virava segundo andar só sobre a barra, desalinhado da
/// página (relato registrado). Esconder é o botão da barra de
/// título / menu Exibir. Sem botões −/+: o tamanho é a
/// largura da barra, arrastando o divisor.
fn build_thumbnail_panel(
    context: &SidebarBuildContext,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
) -> (gtk4::Box, ThumbnailContext) {
    let sidebar_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    sidebar_root.set_size_request(crate::session::SIDEBAR_WIDTH_MIN, -1);
    sidebar_root.add_css_class("sidebar");
    SIDEBAR_WIDTH.with(|state| {
        *state.root.borrow_mut() = Some(sidebar_root.downgrade());
    });

    let (sidebar_scrolled, thumbnail_placeholder, thumbnail_context) =
        build_thumbnail_list(tab_manager, context.poppler.clone());
    sidebar_root.append(&thumbnail_placeholder);
    sidebar_root.append(&sidebar_scrolled);

    (sidebar_root, thumbnail_context)
}

/// Largura do painel auxiliar (sumário/detalhes): padrão
/// estreito para não comer o documento, arrastar o divisor
/// continua possível entre o mínimo legível e o teto.
pub(crate) const AUXILIARY_PANEL_WIDTH_DEFAULT: i32 = 200;
pub(crate) const AUXILIARY_PANEL_WIDTH_MIN: i32 = 180;
pub(crate) const AUXILIARY_PANEL_WIDTH_MAX: i32 = 360;

/// Largura do painel presa nos limites, ao arrastar o divisor.
pub(crate) fn auxiliary_panel_width(width: i32) -> i32 {
    width.clamp(AUXILIARY_PANEL_WIDTH_MIN, AUXILIARY_PANEL_WIDTH_MAX)
}

/// Posição do divisor para o painel ficar com a largura
/// desejada, qualquer que seja a largura total disponível —
/// a largura é do painel, não sobra da janela.
pub(crate) fn auxiliary_paned_position(total_width: i32, panel_width: i32) -> i32 {
    (total_width - auxiliary_panel_width(panel_width)).max(0)
}

/// Estado do painel auxiliar: o sumário só existe quando o
/// documento tem um (e ele carregou). Sem sumário — PDF sem
/// outline, falha de leitura ou nenhum documento — o painel
/// mostra só Detalhes: a aba Sumário e o seletor somem, em vez
/// de uma página vazia ocupando largura. A escolha da pessoa
/// (sumário ou detalhes) é lembrada e volta quando um documento
/// com sumário aparece.
#[derive(Clone)]
struct AuxiliaryPanel {
    stack: gtk4::Stack,
    /// Seletor Sumário/Detalhes próprio (dois botões ligados):
    /// o GtkStackSwitcher impunha mínimo de ~134px por botão e
    /// alargava a barra para ~283px sozinho.
    switcher: gtk4::Box,
    bottom: gtk4::Box,
    outline_button: gtk4::ToggleButton,
    details_button: gtk4::ToggleButton,
    outline_section: Rc<RefCell<Option<gtk4::Box>>>,
    outline_available: Rc<Cell<bool>>,
    outline_desired: Rc<Cell<bool>>,
    applying: Rc<Cell<bool>>,
}

impl AuxiliaryPanel {
    fn set_outline_available(&self, available: bool) {
        self.outline_available.set(available);
        self.applying.set(true);
        if let Some(section) = self.outline_section.borrow().as_ref() {
            self.stack.page(section).set_visible(available);
        }
        // Seletor com uma aba só não serve para nada: sem o ×, a
        // barra de baixo inteira some junto com ele.
        self.switcher.set_visible(available);
        self.bottom.set_visible(available);
        let show_outline = available && self.outline_desired.get();
        self.outline_button.set_active(show_outline);
        self.details_button.set_active(!show_outline);
        // Durante a montagem, o sumário pode responder antes de as
        // páginas entrarem na pilha: trocar para uma página que
        // ainda não existe só gera aviso do GTK ("Child name
        // 'properties' not found in GtkStack"). A página certa é
        // aplicada em `register_outline_section`, logo depois.
        let page = if show_outline {
            "outline"
        } else {
            "properties"
        };
        if self.stack.child_by_name(page).is_some() {
            self.stack.set_visible_child_name(page);
        }
        self.applying.set(false);
    }

    fn register_outline_section(&self, section: &gtk4::Box) {
        *self.outline_section.borrow_mut() = Some(section.clone());
        // As páginas acabaram de nascer: sincroniza aba, seletor
        // e página visível com o que já se sabe do documento.
        self.set_outline_available(self.outline_available.get());
    }
}

/// Casca do painel auxiliar (sumário/detalhes).
fn build_auxiliary_shell() -> (gtk4::Box, AuxiliaryPanel) {
    let auxiliary_sidebar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    // Largura mínima legível do sumário/detalhes: títulos e
    // valores quebram/elipsam em vez de cortar ao arrastar.
    auxiliary_sidebar.set_size_request(AUXILIARY_PANEL_WIDTH_MIN, -1);
    auxiliary_sidebar.set_overflow(gtk4::Overflow::Hidden);
    auxiliary_sidebar.add_css_class("sidebar");
    // Sem título em cima: o conteúdo começa alinhado com a
    // página, como as miniaturas — recolher/expandir fica na
    // borda do painel (>> / <<).
    let auxiliary_scrolled = gtk4::ScrolledWindow::new();
    auxiliary_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    auxiliary_scrolled.set_vexpand(true);
    let auxiliary_stack = gtk4::Stack::new();
    // Não homogênea: a página escondida (detalhes com caminho
    // comprido, sumário com título longo) não empurra a largura
    // mínima do painel — quem manda é a largura desejada.
    auxiliary_stack.set_hhomogeneous(false);
    auxiliary_stack.set_vhomogeneous(false);
    auxiliary_stack.set_hexpand(true);
    auxiliary_stack.set_vexpand(true);
    auxiliary_scrolled.set_child(Some(&auxiliary_stack));
    auxiliary_sidebar.append(&auxiliary_scrolled);
    // Seletor próprio: dois botões ligados dividindo a largura
    // do painel, rótulos elipsando — nunca empurram o mínimo
    // para além do padrão estreito.
    let auxiliary_switcher = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    auxiliary_switcher.add_css_class("linked");
    auxiliary_switcher.set_halign(gtk4::Align::Fill);
    auxiliary_switcher.set_hexpand(true);
    auxiliary_switcher.set_visible(false);
    let switcher_button = |label: &str| {
        let button = gtk4::ToggleButton::new();
        let text = gtk4::Label::new(Some(label));
        text.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        text.set_width_chars(1);
        text.set_max_width_chars(1);
        button.set_child(Some(&text));
        button.set_hexpand(true);
        button
    };
    let outline_button = switcher_button(&tr("Outline"));
    let details_button = switcher_button(&tr("Details"));
    details_button.set_group(Some(&outline_button));
    auxiliary_switcher.append(&outline_button);
    auxiliary_switcher.append(&details_button);
    // Linha de baixo do painel: seletor (só aparece quando há sumário).
    let auxiliary_bottom = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    auxiliary_bottom.set_margin_start(8);
    auxiliary_bottom.set_margin_end(8);
    auxiliary_bottom.set_margin_top(6);
    auxiliary_bottom.set_margin_bottom(8);
    auxiliary_bottom.set_visible(false);
    auxiliary_bottom.append(&auxiliary_switcher);
    auxiliary_sidebar.append(&auxiliary_bottom);

    let panel = AuxiliaryPanel {
        stack: auxiliary_stack.clone(),
        switcher: auxiliary_switcher,
        bottom: auxiliary_bottom,
        outline_button: outline_button.clone(),
        details_button: details_button.clone(),
        outline_section: Rc::new(RefCell::new(None)),
        outline_available: Rc::new(Cell::new(false)),
        outline_desired: Rc::new(Cell::new(true)),
        applying: Rc::new(Cell::new(false)),
    };
    // Clique no seletor troca a página; a escolha lembrada é
    // registrada no notify da pilha, abaixo.
    for (button, page) in [
        (&outline_button, "outline"),
        (&details_button, "properties"),
    ] {
        let stack = auxiliary_stack.clone();
        button.connect_toggled(move |button| {
            // Mesmo cuidado da montagem: página ainda fora da
            // pilha não recebe troca (aviso do GTK à toa).
            if button.is_active() && stack.child_by_name(page).is_some() {
                stack.set_visible_child_name(page);
            }
        });
    }
    // Troca feita pela pessoa no seletor vira a escolha lembrada;
    // troca programática (sumário sumiu/apareceu) não apaga a
    // escolha.
    let available_for_stack = panel.outline_available.clone();
    let desired_for_stack = panel.outline_desired.clone();
    let applying_for_stack = panel.applying.clone();
    auxiliary_stack.connect_visible_child_notify(move |stack| {
        let show_outline = stack.visible_child_name().as_deref() == Some("outline");
        if !applying_for_stack.get() && available_for_stack.get() {
            desired_for_stack.set(show_outline);
        }
    });

    (auxiliary_sidebar, panel)
}

/// Seções Sumário e Detalhes dentro do painel auxiliar.
fn build_auxiliary_sections(
    controller: &Rc<ViewerController>,
    tab_manager: &Rc<RefCell<DocumentTabManager>>,
    panel: &AuxiliaryPanel,
) -> (gtk4::ListBox, gtk4::ListBox, Arc<AtomicU64>, Arc<AtomicU64>) {
    let auxiliary_stack = &panel.stack;
    let outline_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    outline_header.set_halign(gtk4::Align::Fill);
    outline_header.set_hexpand(true);
    let outline_label = gtk4::Label::new(Some(&tr("PDF outline")));
    outline_label.set_halign(gtk4::Align::Start);
    outline_label.set_hexpand(true);
    outline_label.set_markup(&format!("<b>{}</b>", tr("PDF outline")));
    // Painel estreito: o título elipsa em vez de empurrar o
    // botão Atualizar para fora.
    outline_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    outline_label.set_width_chars(1);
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
        panel,
    );
    let outline_manager = Rc::downgrade(tab_manager);
    let outline_list_for_refresh = outline_list.clone();
    let outline_generation_for_refresh = outline_generation.clone();
    let panel_for_refresh = panel.clone();
    refresh_outline.connect_clicked(move |_| {
        if let Some(manager) = outline_manager.upgrade() {
            if let Some(controller) = manager.borrow().active_controller() {
                populate_outline_list(
                    &outline_list_for_refresh,
                    controller,
                    outline_generation_for_refresh.clone(),
                    &panel_for_refresh,
                );
            }
        }
    });
    let outline_section = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    // Respiro das bordas do painel: texto e lista não colam na
    // lateral (apontamento de produto).
    outline_section.set_margin_start(8);
    outline_section.set_margin_end(8);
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
    properties_section.set_margin_start(8);
    properties_section.set_margin_end(8);
    properties_section.set_margin_top(10);
    properties_section.set_margin_bottom(12);
    let properties_title = gtk4::Label::new(Some(&format!("<b>{}</b>", tr("Document details"))));
    properties_title.set_use_markup(true);
    properties_title.set_xalign(0.0);
    properties_title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    properties_title.set_width_chars(1);
    properties_section.append(&properties_title);
    properties_section.append(&properties_list);
    auxiliary_stack.add_titled(&properties_section, Some("properties"), &tr("Details"));
    panel.register_outline_section(&outline_section);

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
    panel: &AuxiliaryPanel,
) {
    let panel = panel.clone();
    let thumbnail_context = thumbnail_context.clone();
    let outline_list = outline_list.clone();
    let properties_list = properties_list.clone();
    let outline_generation = outline_generation.clone();
    let properties_generation = properties_generation.clone();
    let active_outline = outline_list.clone();
    let active_properties = properties_list.clone();
    let active_properties_generation = properties_generation.clone();
    let active_thumbnail = thumbnail_context.clone();
    let active_panel = panel.clone();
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
                &active_panel,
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
            let panel = active_panel.clone();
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
                    populate_outline_list(
                        &outline,
                        controller.clone(),
                        outline_generation.clone(),
                        &panel,
                    );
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
                    populate_outline_list(
                        &outline,
                        controller.clone(),
                        outline_generation.clone(),
                        &panel,
                    );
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
        auxiliary_paned_position, auxiliary_panel_width, effective_thumbnail_item_height,
        outline_current_index, sidebar_drag_width, thumbnail_is_current, thumbnail_page_rect,
        thumbnail_page_visible, thumbnail_request_range, thumbnail_retry_counts,
        thumbnail_retry_delay, thumbnail_retry_shows_reason, thumbnail_sizing_for_width,
    };

    #[test]
    fn outline_current_is_greatest_page_not_last_in_list() {
        // Sumário fora de ordem de página: capa, 2ª capa e
        // 3ª capa (fim do livro) no topo, capítulos depois.
        // Clicar na 3ª capa (página 215) marca ela, não o
        // último item da lista.
        let pages = [
            Some(0),
            Some(1),
            Some(214),
            None,
            Some(9),
            Some(165),
            Some(200),
        ];
        assert_eq!(outline_current_index(&pages, 214), Some(2));
        assert_eq!(outline_current_index(&pages, 215), Some(2));
        // Meio de capítulo marca o capítulo; antes da primeira
        // entrada, nada.
        assert_eq!(outline_current_index(&pages, 170), Some(5));
        assert_eq!(outline_current_index(&pages, 5), Some(1));
        assert_eq!(outline_current_index(&[Some(3)], 2), None);
        assert_eq!(outline_current_index(&[], 0), None);
        // Empate na mesma página: última entrada (subcapítulo).
        assert_eq!(
            outline_current_index(&[Some(4), Some(4), Some(8)], 4),
            Some(1)
        );
    }

    #[test]
    fn auxiliary_panel_width_is_narrow_and_clamped() {
        // Padrão estreito (200) qualquer que seja a janela: a
        // posição do divisor deriva da largura do painel, não o
        // contrário — janela larga não estica o sumário.
        assert_eq!(super::AUXILIARY_PANEL_WIDTH_DEFAULT, 200);
        assert_eq!(auxiliary_paned_position(1280, 200), 1080);
        assert_eq!(auxiliary_paned_position(900, 200), 700);
        // Arrastar continua possível, preso nos limites.
        assert_eq!(auxiliary_panel_width(100), 180);
        assert_eq!(auxiliary_panel_width(260), 260);
        assert_eq!(auxiliary_panel_width(999), 360);
        assert_eq!(auxiliary_paned_position(1280, 999), 920);
        assert_eq!(auxiliary_paned_position(150, 200), 0);
    }

    #[test]
    fn dragging_past_the_minimum_stops_at_the_minimum() {
        // Continuar estreitando não esconde a barra: para no
        // mínimo utilizável (124 px).
        assert_eq!(sidebar_drag_width(0), 124);
        assert_eq!(sidebar_drag_width(25), 124);
        assert_eq!(sidebar_drag_width(100), 124);
        assert_eq!(sidebar_drag_width(123), 124);
        assert_eq!(sidebar_drag_width(124), 124);
        assert_eq!(sidebar_drag_width(180), 180);
        assert_eq!(sidebar_drag_width(256), 256);
        assert_eq!(sidebar_drag_width(400), 256);
    }

    #[test]
    fn thumbnail_frame_follows_sidebar_width() {
        // Moldura = barra − 32, contínua: arrastar redimensiona.
        assert_eq!(thumbnail_sizing_for_width(124, 0).frame_width, 92);
        assert_eq!(thumbnail_sizing_for_width(172, 0).frame_width, 140);
        assert_eq!(thumbnail_sizing_for_width(200, 0).frame_width, 168);
        assert_eq!(thumbnail_sizing_for_width(256, 0).frame_width, 224);
        // Fora dos limites, prende no limite.
        assert_eq!(
            thumbnail_sizing_for_width(50, 0),
            thumbnail_sizing_for_width(crate::session::SIDEBAR_WIDTH_MIN, 0)
        );
        assert_eq!(
            thumbnail_sizing_for_width(999, 0),
            thumbnail_sizing_for_width(crate::session::SIDEBAR_WIDTH_MAX, 0)
        );
        // Em pé a altura segue a proporção; girado, deita dentro
        // da mesma largura; 180 continua em pé.
        let upright = thumbnail_sizing_for_width(172, 0);
        assert!(upright.frame_height > upright.frame_width);
        let turned = thumbnail_sizing_for_width(172, 90);
        assert_eq!(turned.frame_width, upright.frame_width);
        assert!(turned.frame_height < turned.frame_width);
        assert_eq!(thumbnail_sizing_for_width(172, 270), turned);
        assert_eq!(thumbnail_sizing_for_width(172, 180), upright);
    }

    #[test]
    fn thumbnail_sheet_matches_page_aspect_without_invented_border() {
        // Capa do poemas: página 1057,5×1687,5 pt (mais alta que
        // a moldura ~A4). A folha é a página ajustada pela
        // altura, centrada — largura menor que a área interna,
        // sem sobra branca desenhada ao redor da imagem.
        let (x, y, width, height) = thumbnail_page_rect(140.0, 195.0, 1057.5, 1687.5);
        assert!((height - 183.0).abs() < 0.01, "altura {height}");
        assert!((width / height - 1057.5 / 1687.5).abs() < 0.001);
        assert!(width < 128.0, "largura {width}");
        assert!((x - (140.0 - width) / 2.0).abs() < 0.01);
        assert!((y - 6.0).abs() < 0.01);
        // Página deitada: ajusta pela largura, centrada na
        // altura, mesma regra sem borda inventada.
        let (x, y, width, height) = thumbnail_page_rect(140.0, 101.0, 1687.5, 1057.5);
        assert!((width - 128.0).abs() < 0.01, "largura {width}");
        assert!((width / height - 1687.5 / 1057.5).abs() < 0.001);
        assert!((x - 6.0).abs() < 0.01);
        assert!((y - (101.0 - height) / 2.0).abs() < 0.01);
    }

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
    fn thumbnail_window_uses_the_real_item_height() {
        // Regressão (troca de aba, página 200+): o item real era
        // 8px mais alto que o presumido (margens fora do tamanho
        // pedido). Na página 220, a janela calculada com a altura
        // presumida começava na 226 — os itens visíveis ficavam
        // só com o número até mexer na barra.
        let page_count = 477;
        let presumed = 218;
        let real = 226;
        let scroll = f64::from(real * 220);
        let (first, _) =
            thumbnail_request_range(scroll, 654.0, presumed, page_count).expect("faixa presumida");
        assert!(first > 222, "altura presumida perde a janela: {first}");
        let effective =
            effective_thumbnail_item_height(f64::from(real * page_count), page_count, presumed);
        assert_eq!(effective, real);
        let (first, last) =
            thumbnail_request_range(scroll, 654.0, effective, page_count).expect("faixa real");
        assert!(
            first <= 220 && last >= 222,
            "janela real cobre: {first}..={last}"
        );
        // Sem medida ainda, vale a presumida.
        assert_eq!(
            effective_thumbnail_item_height(0.0, page_count, presumed),
            presumed
        );
        assert_eq!(
            effective_thumbnail_item_height(1000.0, 0, presumed),
            presumed
        );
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
