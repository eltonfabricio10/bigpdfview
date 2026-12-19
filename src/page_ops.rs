//! Operações de página do uso diário sobre o documento aberto:
//! texto selecionado, permissão de cópia, links e imagem da página.
//!
//! Como `engine`, este módulo NÃO abre documento nem cria thread:
//! só a thread do serviço Poppler chama estas funções.
//!
//! Coordenadas: pontos do PDF com origem no canto superior
//! esquerdo da página sem rotação (y para baixo) — é a convenção
//! de `get_selected_text`/`get_selected_region` do Poppler,
//! conferida por sonda contra fixture com texto em posição
//! conhecida. A área dos links vem do Poppler na convenção do
//! PDF (origem embaixo) e é convertida aqui, na borda.

use crate::engine::ThumbnailImage;
use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::glib::translate::ToGlibPtr;
use poppler::{Document, Permissions, SelectionStyle};
use std::ffi::CStr;

/// Retângulo em pontos, origem em cima: (x, y, largura, altura).
pub type PageRect = (f64, f64, f64, f64);

/// Para onde um link clicável leva. Só existem estes dois tipos:
/// ação Launch, JavaScript, formulário e afins nunca viram link
/// clicável — são descartados na leitura, não executados.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// Página do próprio documento (0-based).
    Internal(i32),
    /// Endereço externo já filtrado (http, https ou mailto).
    External(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PageLink {
    pub rect: PageRect,
    pub target: LinkTarget,
}

/// O que a interface precisa saber da página visível: se há texto
/// extraível (senão é página só-imagem, candidata a OCR), se o
/// PDF permite copiar e quais links clicáveis ela tem.
#[derive(Clone, Debug)]
pub struct PageTextInfo {
    pub page_index: i32,
    pub has_text: bool,
    pub copy_allowed: bool,
    pub links: Vec<PageLink>,
}

/// Resultado de pedir o texto de uma seleção.
#[derive(Clone, Debug, PartialEq)]
pub enum SelectedText {
    /// Texto selecionado e os retângulos de destaque (pontos,
    /// origem em cima), um por linha.
    Text { text: String, rects: Vec<PageRect> },
    /// A seleção não cobre texto nenhum.
    Empty,
    /// O PDF proíbe copiar: nada é devolvido, nem escondido.
    CopyDenied,
}

/// Endereço externo aceitável para abrir no navegador/programa de
/// e-mail. Qualquer outro esquema (file:, javascript:, programa
/// local) é recusado — link de PDF não executa nada nesta máquina.
pub fn external_uri_allowed(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        && !uri.chars().any(|c| c.is_control() || c == ' ')
}

/// Verdadeiro quando o texto extraível é só espaço/quebra: página
/// escaneada costuma devolver vazio ou meia dúzia de espaços.
pub fn text_is_meaningful(text: &str) -> bool {
    text.chars().filter(|c| !c.is_whitespace()).count() >= 3
}

fn page_or_error(document: &Document, page_index: i32) -> Result<poppler::Page, String> {
    let page_count = document.n_pages();
    if page_index < 0 || page_index >= page_count {
        return Err(format!("A página {} não existe.", page_index + 1));
    }
    document
        .page(page_index)
        .ok_or_else(|| format!("A página {} não existe.", page_index + 1))
}

pub(crate) fn copy_allowed(document: &Document) -> bool {
    document.permissions().contains(Permissions::OK_TO_COPY)
}

/// Texto/perm/links da página (thread do serviço).
pub(crate) fn page_text_info(document: &Document, page_index: i32) -> Result<PageTextInfo, String> {
    let page = page_or_error(document, page_index)?;
    let has_text = page
        .text()
        .map(|text| text_is_meaningful(&text))
        .unwrap_or(false);
    let (_, page_height) = page.size();
    let links = page_links(document, &page, page_height);
    Ok(PageTextInfo {
        page_index,
        has_text,
        copy_allowed: copy_allowed(document),
        links,
    })
}

/// Links clicáveis da página: só destino interno e endereço
/// externo permitido. Launch/JavaScript/formulário/remoto são
/// ignorados em silêncio (não são erro da pessoa).
fn page_links(document: &Document, page: &poppler::Page, page_height: f64) -> Vec<PageLink> {
    let document_ptr = document.to_glib_none().0;
    let mut links = Vec::new();
    for mapping in page.link_mapping() {
        let ptr: *mut poppler::ffi::PopplerLinkMapping = mapping.to_glib_none().0;
        if ptr.is_null() {
            continue;
        }
        // SAFETY: o mapeamento vive enquanto `mapping` viver; só
        // lemos área e ação, sem guardar ponteiro nenhum.
        let (area, target) = unsafe {
            let area = (*ptr).area;
            let action = (*ptr).action;
            let target = if action.is_null() {
                None
            } else {
                link_target(document_ptr, action)
            };
            (area, target)
        };
        let Some(target) = target else { continue };
        // Área do Poppler: origem embaixo (convenção do PDF).
        let x = area.x1.min(area.x2);
        let width = (area.x2 - area.x1).abs();
        let top = page_height - area.y1.max(area.y2);
        let height = (area.y2 - area.y1).abs();
        if width > 0.0 && height > 0.0 {
            links.push(PageLink {
                rect: (x, top, width, height),
                target,
            });
        }
    }
    links
}

/// SAFETY: `action` é uma ação válida do Poppler enquanto o
/// mapeamento de onde veio viver; `document` idem.
unsafe fn link_target(
    document: *mut poppler::ffi::PopplerDocument,
    action: *mut poppler::ffi::PopplerAction,
) -> Option<LinkTarget> {
    match (*action).any.type_ {
        poppler::ffi::POPPLER_ACTION_URI => {
            let uri_ptr = (*action).uri.uri;
            if uri_ptr.is_null() {
                return None;
            }
            let uri = CStr::from_ptr(uri_ptr).to_string_lossy().trim().to_string();
            external_uri_allowed(&uri).then_some(LinkTarget::External(uri))
        }
        poppler::ffi::POPPLER_ACTION_GOTO_DEST => {
            let dest = (*action).goto_dest.dest;
            if dest.is_null() {
                return None;
            }
            // Destino nomeado só tem página depois de resolvido
            // contra o documento (mesmo cuidado do sumário).
            let page_num = if (*dest).type_ == poppler::ffi::POPPLER_DEST_NAMED
                && !(*dest).named_dest.is_null()
            {
                let resolved =
                    poppler::ffi::poppler_document_find_dest(document, (*dest).named_dest);
                if resolved.is_null() {
                    return None;
                }
                let page_num = (*resolved).page_num;
                poppler::ffi::poppler_dest_free(resolved);
                page_num
            } else {
                (*dest).page_num
            };
            (page_num >= 1).then_some(LinkTarget::Internal(page_num - 1))
        }
        // Launch, JavaScript, formulário, remoto, filme: nunca.
        _ => None,
    }
}

/// Texto entre o ponto inicial e o final da seleção (pontos,
/// origem em cima), com os retângulos de destaque por linha.
/// Permissão de cópia é conferida antes de extrair qualquer
/// caractere: proibido é proibido, sem caminho escondido.
pub(crate) fn selected_text(
    document: &Document,
    page_index: i32,
    start: (f64, f64),
    end: (f64, f64),
) -> Result<SelectedText, String> {
    if !copy_allowed(document) {
        return Ok(SelectedText::CopyDenied);
    }
    let page = page_or_error(document, page_index)?;
    let mut selection = poppler::Rectangle::default();
    selection.set_x1(start.0);
    selection.set_y1(start.1);
    selection.set_x2(end.0);
    selection.set_y2(end.1);
    let text = page
        .selected_text(SelectionStyle::Glyph, &mut selection)
        .map(|text| text.to_string())
        .unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(SelectedText::Empty);
    }
    let mut selection = poppler::Rectangle::default();
    selection.set_x1(start.0);
    selection.set_y1(start.1);
    selection.set_x2(end.0);
    selection.set_y2(end.1);
    let rects: Vec<PageRect> = page
        .selected_region(1.0, SelectionStyle::Glyph, &mut selection)
        .map(|region| {
            (0..region.num_rectangles())
                .map(|index| {
                    let rect = region.rectangle(index);
                    (
                        f64::from(rect.x()),
                        f64::from(rect.y()),
                        f64::from(rect.width()),
                        f64::from(rect.height()),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    // O Poppler encaixa os pontos no texto mais próximo: arrastar
    // numa margem vazia "selecionaria" a linha de cima. Se nenhum
    // destaque cruza o retângulo arrastado, é trecho vazio.
    let (box_x, box_y) = (start.0.min(end.0), start.1.min(end.1));
    let (box_right, box_bottom) = (start.0.max(end.0), start.1.max(end.1));
    let intersects = rects.iter().any(|(x, y, width, height)| {
        *x < box_right && x + width > box_x && *y < box_bottom && y + height > box_y
    });
    if !rects.is_empty() && !intersects {
        return Ok(SelectedText::Empty);
    }
    Ok(SelectedText::Text { text, rects })
}

/// Página renderizada em pixels numa escala exata (exportar PNG,
/// OCR), com a rotação de exibição aplicada. Fundo branco opaco,
/// como na tela. Teto de memória igual ao da página principal.
pub(crate) fn render_page_image(
    document: &Document,
    page_index: i32,
    scale: f64,
    rotation: i32,
) -> Result<ThumbnailImage, String> {
    let page = page_or_error(document, page_index)?;
    let (page_width, page_height) = page.size();
    let rotation = crate::engine::normalize_rotation(rotation);
    let (rotated_width, rotated_height) = match rotation {
        90 | 270 => (page_height, page_width),
        _ => (page_width, page_height),
    };
    if !scale.is_finite() || scale <= 0.0 || rotated_width <= 0.0 || rotated_height <= 0.0 {
        return Err("A página do PDF tem dimensões inválidas.".to_string());
    }
    // Arredonda (não teto): 792 pt a 150 dpi são 1650 px exatos,
    // e o teto da conta em ponto flutuante daria 1651.
    let width = (rotated_width * scale).round() as i32;
    let height = (rotated_height * scale).round() as i32;
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "A página é grande demais para gerar a imagem.".to_string())?;
    if width <= 0 || height <= 0 || pixel_bytes > 128 * 1024 * 1024 {
        return Err(
            "A página é grande demais para gerar a imagem nessa resolução. Escolha uma resolução menor."
                .to_string(),
        );
    }
    let mut surface =
        ImageSurface::create(Format::ARgb32, width, height).map_err(|e| e.to_string())?;
    let context = Context::new(&surface).map_err(|e| e.to_string())?;
    context.set_source_rgb(1.0, 1.0, 1.0);
    context.paint().map_err(|e| e.to_string())?;
    let angle = f64::from(rotation) * std::f64::consts::PI / 180.0;
    context.translate(f64::from(width) / 2.0, f64::from(height) / 2.0);
    context.rotate(angle);
    context.translate(-page_width * scale / 2.0, -page_height * scale / 2.0);
    context.scale(scale, scale);
    page.render(&context);
    surface.flush();
    drop(context);
    drop(page);
    let stride = surface.stride();
    let pixels = surface.data().map_err(|e| e.to_string())?.to_vec();
    Ok(ThumbnailImage {
        width,
        height,
        stride,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::{external_uri_allowed, text_is_meaningful};

    #[test]
    fn external_uri_only_allows_web_and_mail() {
        assert!(external_uri_allowed("https://example.org/pagina"));
        assert!(external_uri_allowed("http://example.org"));
        assert!(external_uri_allowed("mailto:alguem@example.org"));
        assert!(!external_uri_allowed("file:///etc/passwd"));
        assert!(!external_uri_allowed("javascript:alert(1)"));
        assert!(!external_uri_allowed("/usr/bin/programa"));
        assert!(!external_uri_allowed("https://example.org/com espaco"));
        assert!(!external_uri_allowed(""));
    }

    #[test]
    fn meaningful_text_ignores_blank_pages() {
        assert!(text_is_meaningful("Texto de verdade"));
        assert!(!text_is_meaningful(""));
        assert!(!text_is_meaningful("  \n \t "));
        assert!(!text_is_meaningful("ab"));
    }
}
