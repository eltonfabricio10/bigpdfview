//! Operações do Poppler sobre um documento já aberto.
//!
//! Este módulo NÃO abre documento por conta própria nem cria thread:
//! quem é dono dos documentos abertos é o serviço
//! (`poppler_service`), e só a thread dele chama estas funções. Assim
//! nenhum outro lugar do programa toca o Poppler direto — era o lock
//! global antigo, aposentado na Fase 3.
//!
//! Aqui moram os tipos de pedido/resposta da página e as operações
//! puras sobre `Document`: renderizar, miniatura, sumário, tamanhos,
//! propriedades e fatias de busca.

use gtk4::gio;
use gtk4::gio::prelude::*;
use gtk4::glib::translate::ToGlibPtr;
use poppler::{Document, Page};
use std::ffi::CStr;
use std::path::{Path, PathBuf};

/// Zoom máximo (4×) vezes a resolução de um monitor de escala 2:
/// a página é renderizada na resolução do monitor para a textura
/// não borrar. O teto de memória por página vale por cima.
const RENDER_SCALE_LIMIT: f64 = 8.0;
/// Teto de pixels de uma página renderizada. 64 MiB cobre A4 a
/// 400% com folga e mantém página gigante (pôster, MediaBox
/// patológico) dentro do orçamento somado: com 128 MiB, uma página
/// só — mais a companheira e a prévia de zoom — estourava o teto
/// do conjunto e o RSS passava de 500 MB na auditoria.
const PAGE_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Pré-busca (±2) de página que renderizaria maior que isto é
/// pulada: vizinha gigante não vale dezenas de MiB nem segundos da
/// thread principal antes de a pessoa chegar nela. A página explícita
/// e a companheira visível renderizam sempre (no teto acima).
const PREFETCH_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PDF_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_DOCUMENT_SEARCH_RESULTS: usize = 1_000;

/// Ajuste pedido sem a interface conhecer o tamanho da página
/// (abertura): o motor calcula a escala exata com o tamanho real
/// e renderiza uma vez só, em vez de renderizar a 100% para a
/// interface descobrir o tamanho e pedir de novo na escala do
/// ajuste — numa página-imagem grande, dois decodes em série.
#[derive(Clone, Copy, Debug)]
pub struct FitSpec {
    pub mode: crate::viewer_state::ZoomMode,
    pub viewport_width: i32,
    pub viewport_height: i32,
    pub layout_mode: crate::viewer_state::LayoutMode,
}

#[derive(Clone, Debug)]
pub struct RenderRequest {
    /// Aba (dono) que pediu a página: a resposta volta só para ela.
    pub owner: u64,
    pub path: PathBuf,
    pub page_index: i32,
    /// Escala de renderização (zoom × resolução do monitor).
    pub scale: f64,
    /// Zoom lógico pedido e resolução do monitor: voltam na
    /// resposta para a textura ser guardada sob a chave certa
    /// mesmo quando o teto de memória reduz a escala renderizada.
    pub zoom: f64,
    pub device_scale: f64,
    pub rotation: i32,
    pub generation: u64,
    pub prefetch: bool,
    /// Pré-busca de vizinha (±2), não página na tela: pode ser
    /// pulada se a página for gigante (ver teto de pré-busca).
    pub background: bool,
    /// Ajuste calculado no motor (ver `FitSpec`); `None` usa
    /// `scale`/`zoom` como pedidos.
    pub fit: Option<FitSpec>,
}

/// Raster da última página explícita renderizada neste documento,
/// guardado na thread do serviço. Zoom menor, reajuste e prévia
/// de impressão reduzem estes pixels em vez de re-renderizar no
/// Poppler — que decodifica a imagem embutida a cada render
/// (medido: ~300 ms numa página-imagem de 1728×2464, em qualquer
/// tamanho de saída). Teto de tamanho: página gigante não fica
/// guardada além do orçamento.
#[derive(Clone, Debug)]
pub struct CachedRaster {
    pub page_index: i32,
    pub rotation: i32,
    /// Escala realmente renderizada (pontos -> pixels).
    pub scale: f64,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub pixels: Vec<u8>,
}

pub(crate) const CACHED_RASTER_LIMIT_BYTES: usize = 32 * 1024 * 1024;

impl CachedRaster {
    pub(crate) fn from_rendered(page: &RenderedPage) -> Option<Self> {
        if page.pixels.len() > CACHED_RASTER_LIMIT_BYTES {
            return None;
        }
        Some(Self {
            page_index: page.page_index,
            rotation: page.rotation,
            scale: page.scale,
            width: page.width,
            height: page.height,
            stride: page.stride,
            pixels: page.pixels.clone(),
        })
    }

    /// Serve para um pedido desta página/rotação em escala menor
    /// ou igual: reduzir é fiel. Tolerância de 3% para a
    /// oscilação do ajuste quando a janela assenta (0,308 ->
    /// 0,317 na abertura): ampliar 3% não se vê, e o passo de
    /// zoom de 5% continua renderizando nítido.
    pub(crate) fn serves(&self, page_index: i32, rotation: i32, scale: f64) -> bool {
        self.page_index == page_index && self.rotation == rotation && self.scale >= scale * 0.97
    }
}

impl RenderRequest {
    /// Mesma página, escala e rotação para o mesmo dono: duplicata na
    /// fila, ou render pronto que satisfaz o pedido explícito pendente.
    pub(crate) fn same_page_as(&self, other: &RenderRequest) -> bool {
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
    /// Escala realmente renderizada (pode ser menor que
    /// zoom × monitor pelo teto de memória).
    pub scale: f64,
    pub zoom: f64,
    pub device_scale: f64,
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

/// Miniatura pronta em pixels (a barra monta a superfície na interface).
#[derive(Debug)]
pub struct ThumbnailImage {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub pixels: Vec<u8>,
}

/// Por que uma miniatura não veio. `Cancelled` não é erro da
/// página: é a fila dizendo "agora não" (teto de pendentes,
/// geração trocada, aba fechada, serviço encerrando). Quem pede
/// distingue sem comparar texto traduzido — cancelamento não
/// queima tentativa de erro na barra de miniaturas.
#[derive(Debug)]
pub enum ThumbnailError {
    Cancelled,
    Failed(String),
}

pub type ThumbnailResult = Result<ThumbnailImage, ThumbnailError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub title: String,
    /// Página de destino, quando a entrada navega para uma
    /// página válida do documento. Entrada sem destino interno
    /// (URI, ação remota, destino nomeado não resolvido, página
    /// fora do intervalo) continua visível como título, para a
    /// estrutura do sumário não sumir nem deixar filho órfão —
    /// só não é clicável.
    pub page_index: Option<i32>,
    pub depth: u32,
}

/// Sumário lido, com aviso honesto de corte: teto de entradas,
/// de nós visitados ou de profundidade atingido.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentOutline {
    pub entries: Vec<OutlineEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DocumentTextMatch {
    pub page_index: i32,
    pub rect: (f64, f64, f64, f64),
}

#[derive(Debug)]
pub struct DocumentSearchResult {
    pub matches: Vec<DocumentTextMatch>,
    pub truncated: bool,
}

/// Por que um documento não abriu, em português e sem detalhe cru.
/// A tela de senha (frente seguinte) usa `NeedsPassword`/`WrongPassword`
/// para pedir a senha e reabrir; o caminho interno já está pronto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// PDF protegido e nenhuma senha foi informada.
    NeedsPassword,
    /// A senha informada não abre este PDF.
    WrongPassword,
    /// Arquivo inválido, corrompido ou ilegível: mensagem pronta para a
    /// pessoa e, quando há, o detalhe cru do sistema separado.
    Invalid {
        message: String,
        detail: Option<String>,
    },
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::NeedsPassword => {
                write!(f, "{}", crate::i18n::tr("This PDF is password-protected."))
            }
            OpenError::WrongPassword => {
                write!(
                    f,
                    "{}",
                    crate::i18n::tr(
                        "The password provided does not open this PDF. Check it and try again."
                    )
                )
            }
            OpenError::Invalid { message, .. } => write!(f, "{message}"),
        }
    }
}

/// Verdadeiro quando a mensagem crua do Poppler fala de senha/criptografia.
pub(crate) fn is_password_error_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("encrypt") || lower.contains("password") || lower.contains("senha")
}

/// Abre o documento (só a thread do serviço chama). A senha, quando
/// existe, vive só na memória do serviço — nunca em disco.
pub(crate) fn open_document(path: &Path, password: Option<&str>) -> Result<Document, OpenError> {
    let invalid = |message: String| OpenError::Invalid {
        message,
        detail: None,
    };
    validate_pdf_path(path).map_err(invalid)?;
    check_pdf_magic(path).map_err(invalid)?;
    let file = gio::File::for_path(path);
    Document::from_file(&file.uri(), password).map_err(|error| {
        let message = error.to_string();
        if is_password_error_message(&message) {
            if password.is_some() {
                OpenError::WrongPassword
            } else {
                OpenError::NeedsPassword
            }
        } else {
            OpenError::Invalid {
                message: crate::i18n::trf(
                    "This file is not a PDF the program can open, or it is damaged.",
                    &[("message", message.clone())],
                ),
                detail: Some(message),
            }
        }
    })
}

fn check_pdf_magic(path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut header = [0u8; 5];
    let mut file = std::fs::File::open(path).map_err(|error| {
        crate::i18n::trf(
            "Could not read the PDF: {error}",
            &[("error", error.to_string())],
        )
    })?;
    file.read_exact(&mut header)
        .map_err(|_| crate::i18n::tr("The file is empty or is not a valid PDF."))?;
    if &header != b"%PDF-" {
        return Err(crate::i18n::tr(
            "The file is not a valid PDF (it does not start with %PDF-).",
        ));
    }
    Ok(())
}

pub(crate) fn validate_pdf_path(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(crate::i18n::trf(
            "{path} is not a readable local PDF file.",
            &[("path", path.display().to_string())],
        ));
    }
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
    {
        return Err(crate::i18n::tr(
            "The selected file does not have a PDF extension.",
        ));
    }
    let metadata = path.metadata().map_err(|error| {
        crate::i18n::trf(
            "Could not check the PDF: {error}",
            &[("error", error.to_string())],
        )
    })?;
    if metadata.len() == 0 {
        return Err(crate::i18n::tr("The PDF file is empty."));
    }
    if metadata.len() > MAX_PDF_FILE_BYTES {
        return Err(crate::i18n::trf(
            "The PDF exceeds the operational limit of {limit} MiB.",
            &[("limit", (MAX_PDF_FILE_BYTES / (1024 * 1024)).to_string())],
        ));
    }
    Ok(())
}

/// Sumário do documento aberto (destinos nomeados resolvidos).
pub(crate) fn document_outline(document: &Document) -> DocumentOutline {
    let mut state = OutlineCollect::default();
    unsafe {
        let document_ptr = document.to_glib_none().0;
        let root = poppler::ffi::poppler_index_iter_new(document_ptr);
        if root.is_null() {
            return DocumentOutline {
                entries: state.entries,
                truncated: state.truncated,
            };
        }
        collect_outline_entries(document_ptr, root, 0, document.n_pages(), &mut state);
        poppler::ffi::poppler_index_iter_free(root);
    }
    DocumentOutline {
        entries: group_repeated_outline_entries(state.entries),
        truncated: state.truncated,
    }
}

/// Agrupa sequência plana repetida do sumário: entradas
/// seguidas, na mesma profundidade e apontando para a mesma
/// página, mostram só a primeira (caso real de produto: sumário
/// verso a verso, tudo na página 8, centenas de linhas para o
/// mesmo destino). Estrutura é preservada: entrada com filhos
/// nunca é escondida nem absorve a seguinte — capítulo com
/// hierarquia na mesma página que o anterior continua visível
/// com os filhos — e título sem página também não agrupa.
fn group_repeated_outline_entries(entries: Vec<OutlineEntry>) -> Vec<OutlineEntry> {
    // Tem filhos = a próxima entrada é mais profunda.
    let has_children = |index: usize| {
        entries
            .get(index + 1)
            .is_some_and(|next| next.depth > entries[index].depth)
    };
    let mut grouped: Vec<OutlineEntry> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let repeats_previous = grouped.last().is_some_and(|previous: &OutlineEntry| {
            previous.depth == entry.depth
                && previous.page_index.is_some()
                && previous.page_index == entry.page_index
        });
        // Só esconde folha plana repetida: quem tem filhos é
        // capítulo legítimo e fica, com a subárvore inteira.
        if repeats_previous && !has_children(index) {
            continue;
        }
        grouped.push(entry.clone());
    }
    grouped
}

/// Miniatura a partir do raster guardado (página lembrada em
/// disco), reduzindo os pixels: a capa não decodifica de novo
/// só para a miniatura. `None` se o raster é de outra
/// página/rotação ou menor que a miniatura pedida.
pub(crate) fn thumbnail_from_cached(
    document: &Document,
    cached: &CachedRaster,
    page_index: i32,
    rotation: i32,
    max_edge_px: i32,
) -> Option<Result<ThumbnailImage, String>> {
    let page = document.page(page_index)?;
    let (page_width_points, page_height_points) = page.size();
    let rotation = normalize_rotation(rotation);
    let (rotated_width, rotated_height) =
        rotated_page_dimensions(page_width_points, page_height_points, rotation);
    let scale = thumbnail_scale(rotated_width, rotated_height, max_edge_px).ok()?;
    if !cached.serves(page_index, rotation, scale) {
        return None;
    }
    let width = (rotated_width * scale).ceil().max(1.0) as i32;
    let height = (rotated_height * scale).ceil().max(1.0) as i32;
    Some(
        crate::pixel_buffer::downscale_pixels(
            &cached.pixels,
            cached.width,
            cached.height,
            cached.stride,
            width,
            height,
        )
        .map(|(stride, pixels)| ThumbnailImage {
            width,
            height,
            stride,
            pixels,
        }),
    )
}

/// Miniatura de uma página do documento aberto, em pixels.
pub(crate) fn render_thumbnail(
    document: &Document,
    page_index: i32,
    rotation: i32,
    max_edge_px: i32,
) -> Result<ThumbnailImage, String> {
    let page_count = document.n_pages();
    if page_index < 0 || page_index >= page_count {
        return Err(crate::i18n::trf(
            "Page {page} does not exist.",
            &[("page", (page_index + 1).to_string())],
        ));
    }
    let page = document.page(page_index).ok_or_else(|| {
        crate::i18n::trf(
            "Page {page} does not exist.",
            &[("page", (page_index + 1).to_string())],
        )
    })?;
    let (page_width_points, page_height_points) = page.size();
    let rotation = normalize_rotation(rotation);
    let (rotated_width, rotated_height) =
        rotated_page_dimensions(page_width_points, page_height_points, rotation);
    let scale = thumbnail_scale(rotated_width, rotated_height, max_edge_px)?;
    let width = (rotated_width * scale).ceil() as i32;
    let height = (rotated_height * scale).ceil() as i32;
    if width <= 0 || height <= 0 {
        return Err(crate::i18n::tr(
            "This page has a size the program cannot use.",
        ));
    }
    // Direto no vetor entregue, sem cópia da superfície no fim.
    let (stride, pixels) = crate::pixel_buffer::render_to_pixels(width, height, |context| {
        // Fundo branco opaco no próprio raster: o Poppler deixa área não
        // pintada transparente e o desenho não preenche branco por baixo.
        context.set_source_rgb(1.0, 1.0, 1.0);
        context.paint().map_err(|e| e.to_string())?;
        let angle = rotation as f64 * std::f64::consts::PI / 180.0;
        context.translate(width as f64 / 2.0, height as f64 / 2.0);
        context.rotate(angle);
        context.translate(
            -page_width_points * scale / 2.0,
            -page_height_points * scale / 2.0,
        );
        context.scale(scale, scale);
        page.render(context);
        Ok(())
    })?;
    drop(page);
    Ok(ThumbnailImage {
        width,
        height,
        stride,
        pixels,
    })
}

/// Tamanhos (largura, altura em pt) das páginas de `start` até
/// `start + count` (fatia da tabela de tamanhos).
pub(crate) fn page_sizes_slice(document: &Document, start: i32, count: i32) -> Vec<(f64, f64)> {
    let page_count = document.n_pages();
    let end = (start + count).min(page_count);
    let mut sizes = Vec::new();
    for index in start.max(0)..end {
        match document.page(index) {
            Some(page) => sizes.push(page.size()),
            None => break,
        }
    }
    sizes
}

/// Uma fatia da busca no documento: varre páginas a partir de `start`
/// até o orçamento de tempo/páginas acabar, acumulando em `matches`.
/// Devolve (próxima página, truncou). Quem chama (o serviço) reenfileira
/// a continuação atrás de qualquer página que a pessoa pediu — a busca
/// nunca segura a virada de página.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_slice(
    document: &Document,
    query: &str,
    options: poppler::FindFlags,
    start: i32,
    page_count: i32,
    matches: &mut Vec<DocumentTextMatch>,
    max_pages: i32,
    deadline: std::time::Instant,
) -> (i32, bool) {
    let mut page_index = start;
    let slice_end = (start + max_pages).min(page_count);
    while page_index < slice_end {
        if let Some(page) = document.page(page_index) {
            for rect in page.find_text_with_options(query, options) {
                if matches.len() >= MAX_DOCUMENT_SEARCH_RESULTS {
                    return (page_index, true);
                }
                matches.push(DocumentTextMatch {
                    page_index,
                    rect: (rect.x1(), rect.y1(), rect.x2(), rect.y2()),
                });
            }
        }
        page_index += 1;
        if page_index < slice_end && std::time::Instant::now() >= deadline {
            break;
        }
    }
    (page_index, false)
}

pub(crate) fn sanitize_request_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(0.1, RENDER_SCALE_LIMIT)
    } else {
        1.0
    }
}

/// A pathological outline (deep nesting or tens of thousands of
/// entries) must not recurse forever or grow the sidebar without bound
/// (B31). Real documents nest a handful of levels; 64 is generous.
/// O teto de nós visitados conta também entrada descartada/
/// sem destino: sem ele, milhões de itens inválidos travariam
/// a thread única do serviço, com a renderização esperando atrás.
const MAX_OUTLINE_DEPTH: u32 = 64;
const MAX_OUTLINE_ENTRIES: usize = 10_000;
const MAX_OUTLINE_VISITED: usize = 50_000;

#[derive(Default)]
struct OutlineCollect {
    entries: Vec<OutlineEntry>,
    visited: usize,
    truncated: bool,
}

unsafe fn collect_outline_entries(
    document: *mut poppler::ffi::PopplerDocument,
    iter: *mut poppler::ffi::PopplerIndexIter,
    depth: u32,
    page_count: i32,
    state: &mut OutlineCollect,
) {
    loop {
        if depth > MAX_OUTLINE_DEPTH
            || state.entries.len() >= MAX_OUTLINE_ENTRIES
            || state.visited >= MAX_OUTLINE_VISITED
        {
            state.truncated = true;
            break;
        }
        state.visited += 1;
        if let Some(entry) = outline_entry_from_iter(document, iter, depth, page_count) {
            state.entries.push(entry);
        }

        let child = poppler::ffi::poppler_index_iter_get_child(iter);
        if !child.is_null() {
            collect_outline_entries(document, child, depth + 1, page_count, state);
            poppler::ffi::poppler_index_iter_free(child);
        }

        if poppler::ffi::poppler_index_iter_next(iter) == 0 {
            break;
        }
    }
}

/// Página de destino válida: o Poppler devolve 0/negativo ou
/// além do fim para destino quebrado — isso não vira "página 1"
/// falsa, a entrada fica só como título.
fn outline_page_index(page_num: i32, page_count: i32) -> Option<i32> {
    (1..=page_count).contains(&page_num).then_some(page_num - 1)
}

unsafe fn outline_entry_from_iter(
    document: *mut poppler::ffi::PopplerDocument,
    iter: *mut poppler::ffi::PopplerIndexIter,
    depth: u32,
    page_count: i32,
) -> Option<OutlineEntry> {
    let action = poppler::ffi::poppler_index_iter_get_action(iter);
    if action.is_null() {
        return None;
    }

    let any = (*action).any;
    let title = if any.title.is_null() {
        crate::i18n::tr("Section")
    } else {
        let value = CStr::from_ptr(any.title)
            .to_string_lossy()
            .trim()
            .to_string();
        if value.is_empty() {
            crate::i18n::tr("Section")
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
            page_num.and_then(|page_num| outline_page_index(page_num, page_count))
        }
    } else {
        None
    };

    poppler::ffi::poppler_action_free(action);
    Some(OutlineEntry {
        title,
        page_index,
        depth,
    })
}

/// Palavras-chave como o PDF guarda ("a,b, c") viram lista
/// legível ("a, b, c"), sem item vazio nem repetido.
fn clean_keywords(raw: &str) -> Option<String> {
    let mut seen: Vec<&str> = Vec::new();
    for part in raw.split([',', ';']) {
        let part = part.trim();
        if !part.is_empty() && !seen.contains(&part) {
            seen.push(part);
        }
    }
    if seen.is_empty() {
        None
    } else {
        Some(seen.join(", "))
    }
}

/// Data do documento no fuso de quem lê, legível ("03/11/2026
/// às 12:48" em pt_BR). O formato é traduzível para cada idioma
/// ordenar dia/mês/ano do seu jeito.
fn readable_date(unix_seconds: i64) -> Option<String> {
    if unix_seconds <= 0 {
        return None;
    }
    let local = gtk4::glib::DateTime::from_unix_utc(unix_seconds)
        .ok()?
        .to_local()
        .ok()?;
    local
        .format(&crate::i18n::tr("%m/%d/%Y at %I:%M %p"))
        .ok()
        .map(|text| text.to_string())
}

pub(crate) fn document_properties(
    document: &Document,
    path: &Path,
    protected: bool,
) -> Vec<(String, String)> {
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
    // Criador e produtor iguais (Canva/Canva) viram uma linha só;
    // campo vazio não aparece, como no resto da lista.
    let creator = text(document.creator());
    let producer = text(document.producer()).filter(|producer| Some(producer) != creator.as_ref());
    let mut properties: Vec<(String, String)> = [
        (crate::i18n::tr("Title"), text(document.title())),
        (crate::i18n::tr("Author"), text(document.author())),
        (crate::i18n::tr("Subject"), text(document.subject())),
        (
            crate::i18n::tr("Keywords"),
            text(document.keywords()).and_then(|raw| clean_keywords(&raw)),
        ),
        (crate::i18n::tr("Created by"), creator),
        (crate::i18n::tr("Produced by"), producer),
        (
            crate::i18n::tr("Created"),
            readable_date(document.creation_date()),
        ),
        (
            crate::i18n::tr("Modified"),
            readable_date(document.modification_date()),
        ),
        (crate::i18n::tr("Pages"), Some(page_count.to_string())),
        (crate::i18n::tr("Page size"), page_size),
        (
            crate::i18n::tr("PDF version"),
            text(document.pdf_version_string()),
        ),
        (
            crate::i18n::tr("Protected"),
            Some(if protected {
                crate::i18n::tr("Yes")
            } else {
                crate::i18n::tr("No")
            }),
        ),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.map(|value| (label, value.trim().to_string())))
    .collect();
    if let Ok(metadata) = std::fs::metadata(path) {
        properties.push((
            crate::i18n::tr("File size"),
            human_file_size(metadata.len()),
        ));
    }
    properties.push((crate::i18n::tr("File"), path.display().to_string()));
    properties
}

/// Nome do papel pelo tamanho em mm (retrato ou paisagem), com
/// tolerância de 3 mm. `None` para tamanho fora do comum.
fn paper_name(width_mm: f64, height_mm: f64) -> Option<String> {
    let (short, long) = if width_mm <= height_mm {
        (width_mm, height_mm)
    } else {
        (height_mm, width_mm)
    };
    for (name, paper_short, paper_long) in [
        ("A5", 148.0, 210.0),
        ("A4", 210.0, 297.0),
        ("A3", 297.0, 420.0),
        ("Letter", 216.0, 279.0),
        ("Legal", 216.0, 356.0),
    ] {
        if (short - paper_short).abs() <= 3.0 && (long - paper_long).abs() <= 3.0 {
            // A5/A4/A3 são os mesmos em qualquer idioma; Carta/Ofício traduzem.
            return Some(match name {
                "Letter" => crate::i18n::tr("Letter"),
                "Legal" => crate::i18n::tr("Legal"),
                other => other.to_string(),
            });
        }
    }
    None
}

pub(crate) fn human_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        crate::i18n::ntr(
            "1 byte",
            "{count} bytes",
            bytes,
            &[("count", bytes.to_string())],
        )
    } else if bytes < 1024 * 1024 {
        crate::i18n::trf(
            "{size} KB",
            &[("size", format!("{:.0}", bytes as f64 / 1024.0))],
        )
    } else {
        // Separador decimal do idioma: "." no original, "," em pt_BR.
        let size =
            format!("{:.1}", bytes as f64 / (1024.0 * 1024.0)).replace('.', &crate::i18n::tr("."));
        crate::i18n::trf("{size} MB", &[("size", size)])
    }
}

pub(crate) fn normalize_rotation(rotation: i32) -> i32 {
    // B53: `rem_euclid(360)` never returns 360, so the old branch was dead.
    rotation.rem_euclid(360)
}

pub(crate) fn rotated_page_dimensions(
    width_points: f64,
    height_points: f64,
    rotation: i32,
) -> (f64, f64) {
    match normalize_rotation(rotation) {
        90 | 270 => (height_points, width_points),
        _ => (width_points, height_points),
    }
}

/// A página tem anotações (inclui campos de formulário)? O
/// render de tela mostra anotações que o de impressão pode
/// esconder; a prévia só reusa o raster de tela sem anotações.
/// A crate segura não expõe o mapeamento: FFI pequeno, lista
/// liberada item a item como manda a API do Poppler.
pub(crate) fn page_has_annotations(page: &Page) -> bool {
    // SAFETY: ponteiro válido enquanto `page` vive; a lista e
    // cada mapeamento são liberados uma vez, como na
    // documentação de poppler_page_get_annot_mapping.
    unsafe {
        let list = poppler::ffi::poppler_page_get_annot_mapping(page.to_glib_none().0);
        if list.is_null() {
            return false;
        }
        let mut node = list;
        while !node.is_null() {
            let mapping = (*node).data as *mut poppler::ffi::PopplerAnnotMapping;
            if !mapping.is_null() {
                poppler::ffi::poppler_annot_mapping_free(mapping);
            }
            node = (*node).next;
        }
        gtk4::glib::ffi::g_list_free(list);
        true
    }
}

/// Página pedida a partir do raster guardado, reduzindo os
/// pixels: sem tocar no Poppler nem decodificar a imagem de
/// novo. `None` se o raster não serve (outra página/rotação ou
/// escala maior que a guardada).
pub(crate) fn render_from_cached(
    cached: &CachedRaster,
    request: &RenderRequest,
    page_count: i32,
    rotated_width: f64,
    rotated_height: f64,
) -> Option<Result<RenderedPage, String>> {
    if !cached.serves(request.page_index, request.rotation, request.scale) {
        return None;
    }
    let width = (rotated_width * request.scale).ceil().max(1.0) as i32;
    let height = (rotated_height * request.scale).ceil().max(1.0) as i32;
    let rendered = crate::pixel_buffer::downscale_pixels(
        &cached.pixels,
        cached.width,
        cached.height,
        cached.stride,
        width,
        height,
    );
    Some(rendered.map(|(stride, pixels)| RenderedPage {
        generation: request.generation,
        path: request.path.clone(),
        scale: request.scale,
        zoom: request.zoom,
        device_scale: request.device_scale,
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
    }))
}

pub(crate) fn render_page(
    document: &Document,
    request: &RenderRequest,
    cached: Option<&CachedRaster>,
) -> Result<RenderedPage, String> {
    let page_count = document.n_pages();
    // A saved page can exceed the new length if the document was replaced.
    let mut request = request.clone();
    if !request.prefetch && page_count > 0 {
        request.page_index = request.page_index.clamp(0, page_count - 1);
    }
    if request.page_index < 0 || request.page_index >= page_count {
        return Err(crate::i18n::trf(
            "Page {page} does not exist.",
            &[("page", (request.page_index + 1).to_string())],
        ));
    }
    let page = document.page(request.page_index).ok_or_else(|| {
        crate::i18n::trf(
            "Page {page} does not exist.",
            &[("page", (request.page_index + 1).to_string())],
        )
    })?;
    let (page_width_points, page_height_points) = page.size();
    let (rotated_width, rotated_height) =
        rotated_page_dimensions(page_width_points, page_height_points, request.rotation);
    // Ajuste calculado aqui, com o tamanho real: um render só.
    if let Some(fit) = request.fit {
        if let Some(target) = crate::layout::fit_scale(
            fit.mode,
            rotated_width,
            rotated_height,
            fit.viewport_width,
            fit.viewport_height,
            fit.layout_mode,
        ) {
            request.zoom = target;
            request.scale = crate::viewer_state::sanitize_scale(target * request.device_scale);
        }
    }
    // Raster guardado serve: reduzir pixels prontos em vez de
    // decodificar a página de novo no Poppler.
    if let Some(cached) = cached {
        if let Some(rendered) =
            render_from_cached(cached, &request, page_count, rotated_width, rotated_height)
        {
            return rendered;
        }
    }
    let rendered = render_to_pixels(
        &page,
        &request,
        page_width_points,
        page_height_points,
        rotated_width,
        rotated_height,
    );
    drop(page);
    let (stride, pixels, scale, width, height) = rendered?;

    Ok(RenderedPage {
        generation: request.generation,
        path: request.path.clone(),
        scale,
        zoom: request.zoom,
        device_scale: request.device_scale,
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

/// Renderiza a página direto no vetor de pixels entregue, sem a
/// cópia da superfície no fim (pico de 2× a página).
fn render_to_pixels(
    page: &Page,
    request: &RenderRequest,
    page_width_points: f64,
    page_height_points: f64,
    rotated_width: f64,
    rotated_height: f64,
) -> Result<(i32, Vec<u8>, f64, i32, i32), String> {
    let scale = choose_render_scale(rotated_width, rotated_height, request.scale)?;
    let width = (rotated_width * scale).ceil() as i32;
    let height = (rotated_height * scale).ceil() as i32;
    if width <= 0 || height <= 0 {
        return Err(crate::i18n::tr(
            "This page has a size the program cannot use.",
        ));
    }
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| crate::i18n::tr("The page dimensions exceed the supported limits."))?;
    if pixel_bytes > PAGE_MEMORY_LIMIT_BYTES {
        return Err(crate::i18n::trf(
            "The page is too large to show safely.",
            &[(
                "limit",
                (PAGE_MEMORY_LIMIT_BYTES / (1024 * 1024)).to_string(),
            )],
        ));
    }
    if request.background && pixel_bytes > PREFETCH_MEMORY_LIMIT_BYTES {
        // Vizinha gigante: pular a pré-busca é melhor que segurar a
        // thread principal e dezenas de MiB por uma página que a pessoa
        // talvez nem abra. Ao chegar nela, o pedido explícito
        // renderiza no teto normal.
        return Err(crate::i18n::tr("Prefetch skipped: page too large."));
    }
    let (stride, pixels) = crate::pixel_buffer::render_to_pixels(width, height, |context| {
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
        page.render(context);
        Ok(())
    })?;
    Ok((stride, pixels, scale, width, height))
}

fn thumbnail_scale(width: f64, height: f64, max_edge_px: i32) -> Result<f64, String> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(crate::i18n::tr(
            "This page has a size the program cannot use.",
        ));
    }
    // Thumbnails must stay small even for gigantic PDF media boxes.
    let max_edge = f64::from(max_edge_px.clamp(16, 1024));
    let scale = (max_edge / width.max(height)).min(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return Err(crate::i18n::tr(
            "The page dimensions exceed the supported limits.",
        ));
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
        return Err(crate::i18n::tr(
            "This page has a size the program cannot use.",
        ));
    }

    let area_points = rotated_width_points * rotated_height_points;
    let max_pixels = PAGE_MEMORY_LIMIT_BYTES as f64 / 4.0;
    let max_safe_scale = (max_pixels / area_points).sqrt();
    if !max_safe_scale.is_finite() || max_safe_scale <= 0.0 {
        return Err(crate::i18n::tr(
            "The page dimensions exceed the supported limits.",
        ));
    }

    // Keep a small safety margin to avoid ceil/stride edge cases crossing the memory cap.
    let adaptive_scale = (max_safe_scale * 0.98).max(0.01);
    let final_scale = requested_scale.min(adaptive_scale);
    if final_scale <= 0.0 || !final_scale.is_finite() {
        return Err(crate::i18n::tr("The page is too large to show safely."));
    }

    Ok(final_scale)
}

#[cfg(test)]
mod tests {
    use super::{
        clean_keywords, group_repeated_outline_entries, normalize_rotation, readable_date,
        thumbnail_scale, CachedRaster, OutlineEntry,
    };

    fn entry(title: &str, page_index: Option<i32>, depth: u32) -> OutlineEntry {
        OutlineEntry {
            title: title.to_string(),
            page_index,
            depth,
        }
    }

    fn titles(entries: &[OutlineEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.title.as_str()).collect()
    }

    #[test]
    fn verse_by_verse_outline_shows_only_the_first_of_the_page() {
        // Caso real: capítulo na página 8 e versículo a
        // versículo, todos na página 8 — fica capítulo + o
        // primeiro versículo; o capítulo seguinte, em outra
        // página, continua normal.
        let mut entries = vec![entry("Capítulo 8", Some(7), 0)];
        for verse in 1..=20 {
            entries.push(entry(&format!("Versículo {verse}"), Some(7), 1));
        }
        entries.push(entry("Capítulo 9", Some(8), 0));
        entries.push(entry("9.1", Some(8), 1));
        entries.push(entry("9.2", Some(9), 1));
        assert_eq!(
            titles(&group_repeated_outline_entries(entries)),
            ["Capítulo 8", "Versículo 1", "Capítulo 9", "9.1", "9.2"]
        );
        // Sequência plana na mesma página também agrupa.
        let flat = vec![
            entry("Linha A", Some(10), 0),
            entry("Linha B", Some(10), 0),
            entry("Linha C", Some(10), 0),
            entry("Capítulo 12", Some(11), 0),
        ];
        assert_eq!(
            titles(&group_repeated_outline_entries(flat)),
            ["Linha A", "Capítulo 12"]
        );
    }

    #[test]
    fn normal_chapters_and_hierarchy_are_preserved() {
        // Capítulos normais em páginas diferentes: nada some.
        let normal = vec![
            entry("Capítulo 1", Some(0), 0),
            entry("1.1", Some(1), 1),
            entry("Capítulo 2", Some(5), 0),
            entry("2.1", Some(5), 1),
            entry("2.2", Some(6), 1),
        ];
        assert_eq!(
            titles(&group_repeated_outline_entries(normal.clone())),
            titles(&normal)
        );
        // Capítulo com filhos na mesma página que o anterior
        // não é escondido, e a subárvore dele fica inteira.
        let hierarchy = vec![
            entry("Capítulo 8", Some(7), 0),
            entry("Versículo 1", Some(7), 1),
            entry("Capítulo 9", Some(7), 0),
            entry("9.1", Some(7), 1),
            entry("9.2", Some(8), 1),
            entry("Capítulo 10", Some(7), 0),
        ];
        assert_eq!(
            titles(&group_repeated_outline_entries(hierarchy)),
            [
                "Capítulo 8",
                "Versículo 1",
                "Capítulo 9",
                "9.1",
                "9.2",
                "Capítulo 10"
            ]
        );
        // Título sem página não agrupa nem é agrupado.
        let headings = vec![
            entry("Parte I", None, 0),
            entry("Parte II", None, 0),
            entry("Capítulo 1", Some(0), 0),
        ];
        assert_eq!(
            titles(&group_repeated_outline_entries(headings.clone())),
            titles(&headings)
        );
    }

    #[test]
    fn thumbnail_dimensions_remain_bounded_for_giant_pages() {
        for (width, height) in [(100_000.0_f64, 100_000.0_f64), (1.0, 1_000_000.0)] {
            let scale = thumbnail_scale(width, height, 156).unwrap();
            assert!((width * scale).ceil() <= 156.0);
            assert!((height * scale).ceil() <= 156.0);
        }
        assert!(thumbnail_scale(f64::NAN, 100.0, 156).is_err());
        assert!(thumbnail_scale(100.0, 0.0, 156).is_err());
    }

    #[test]
    fn cached_raster_serves_smaller_and_fit_wobble_but_not_zoom_in() {
        let raster = CachedRaster {
            page_index: 0,
            rotation: 0,
            scale: 0.308,
            width: 326,
            height: 520,
            stride: 326 * 4,
            pixels: vec![255; 326 * 4 * 520],
        };
        // Zoom menor e oscilação do ajuste na abertura (0,317).
        assert!(raster.serves(0, 0, 0.2));
        assert!(raster.serves(0, 0, 0.317));
        // Passo de zoom de 5% renderiza nítido de novo.
        assert!(!raster.serves(0, 0, 0.308 * 1.05));
        // Outra página/rotação nunca reusa.
        assert!(!raster.serves(1, 0, 0.2));
        assert!(!raster.serves(0, 90, 0.2));
    }

    #[test]
    fn keywords_are_cleaned_and_dates_are_readable() {
        assert_eq!(
            clean_keywords("DAGmO-pS1f8,BAE8pfwCWMQ").as_deref(),
            Some("DAGmO-pS1f8, BAE8pfwCWMQ")
        );
        assert_eq!(clean_keywords(" a ; b, a ,, ").as_deref(), Some("a, b"));
        assert_eq!(clean_keywords(" , ; "), None);
        // Data legível no fuso local, nunca a forma crua do PDF.
        let shown = readable_date(1_793_701_731).expect("readable date");
        assert!(shown.contains("2026"), "{shown}");
        assert!(!shown.contains("UTC"), "{shown}");
        assert_eq!(readable_date(-1), None);
    }

    #[test]
    fn rotation_is_always_normalized_to_a_quarter_turn() {
        assert_eq!(normalize_rotation(0), 0);
        assert_eq!(normalize_rotation(360), 0);
        assert_eq!(normalize_rotation(-90), 270);
        assert_eq!(normalize_rotation(450), 90);
    }
}
