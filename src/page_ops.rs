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
use crate::i18n::{tr, trf};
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
/// extraível, se ela parece escaneada (só-imagem ou mista, com
/// cabeçalho digital e corpo em imagem — candidata a OCR), se o
/// PDF permite copiar e quais links clicáveis ela tem.
#[derive(Clone, Debug)]
pub struct PageTextInfo {
    pub page_index: i32,
    pub has_text: bool,
    /// Vale oferecer OCR: página só-imagem ou mista (pouco texto
    /// extraível com imagem grande — ver `page_needs_ocr`).
    pub needs_ocr: bool,
    pub copy_allowed: bool,
    /// Documento cifrado (senha ou restrições de dono): o cache
    /// de OCR não grava nem carrega texto dele em claro. O
    /// serviço completa com o que sabe (aberto com senha), aqui
    /// entra o que as permissões mostram.
    pub encrypted: bool,
    pub links: Vec<PageLink>,
}

/// Mensagem única de cópia proibida (respeitar sempre a permissão
/// do PDF): copiar, OCR, extrair páginas e salvar imagem bloqueiam
/// com este aviso, sem contornar.
pub fn copy_denied_message() -> String {
    crate::i18n::tr("This document was protected by its author against copying. That is why BigPDFView does not copy the text, does not recognize it with OCR, does not extract pages and does not save the page as an image. You can still read and print the document as usual.")
}

/// Teto de links guardados por página: página com dezenas de
/// milhares de links não vira dezenas de milhares de objetos na
/// aba (o clique continua achando os primeiros, que são os da
/// página de verdade; o resto é patologia).
const MAX_PAGE_LINKS: usize = 2_000;
/// Teto de retângulos de destaque de uma seleção.
const MAX_SELECTION_RECTS: usize = 10_000;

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
#[cfg(test)]
pub fn text_is_meaningful(text: &str) -> bool {
    text.chars().filter(|c| !c.is_whitespace()).count() >= 3
}

/// Vale oferecer OCR nesta página? Só-imagem (quase nenhum texto
/// extraível) sempre. Mista — cabeçalho/carimbo digital com o
/// corpo escaneado — quando uma imagem grande cobre boa parte da
/// página e o texto extraível é pouco para ser o corpo: copiar
/// traria só o cabeçalho. Página digital com figura grande e texto
/// de verdade (centenas de caracteres) não recebe a oferta, e
/// escaneado que já tem camada de texto do OCR de origem também
/// não. A oferta é dispensável e o menu continua oferecendo.
pub fn page_needs_ocr(text_chars: usize, image_coverage: f64) -> bool {
    if text_chars < 3 {
        return true;
    }
    (image_coverage >= 0.40 && text_chars < 160) || (image_coverage >= 0.75 && text_chars < 400)
}

/// O arquivo inteiro é praticamente sem texto copiável?
/// Amostra de páginas (caracteres não-espaço por página, com teto):
/// página com texto de verdade tem centenas; cabeçalho digital de
/// escaneado tem dezenas. Só oferece OCR quando quase nenhuma
/// página amostrada tem texto — documento digital ou misto com
/// texto copiável não ganha banner página a página.
/// Limiar ajustado para documentos longos: com mais de ~20% das
/// páginas com texto de verdade, o documento é considerado
/// digital/misto e não ganha banner de OCR documental (a oferta
/// página a página continua disponível no menu).
pub fn document_is_scanned(sample_chars: &[usize]) -> bool {
    if sample_chars.is_empty() {
        return false;
    }
    let copyable = sample_chars.iter().filter(|chars| **chars >= 160).count();
    // Menos de 1 em cada 5 páginas com texto: escaneado (capa e
    // sumário digitais não salvam o corpo escaneado). Para amostras
    // grandes (documentos longos), a proporção é mais segura: 20%
    // de páginas digitais já indicam documento misto.
    if sample_chars.len() >= 20 {
        return copyable * 5 < sample_chars.len();
    }
    copyable * 5 < sample_chars.len()
}

/// Amostra o texto do documento inteiro (até 12 páginas espalhadas)
/// para decidir a oferta de OCR pelo arquivo, não pela página.
pub(crate) fn document_text_survey(document: &Document) -> bool {
    let page_count = document.n_pages();
    if page_count <= 0 {
        return false;
    }
    // Amostra mais páginas em documentos longos: 12 pode enganar
    // em um arquivo de centenas de páginas que é mista (digital
    // e escaneado intercalados), onde o corpo escaneado aparece
    // só em uma das amostras sorteadas. O teto evita ler centenas
    // de páginas na abertura: 60 mantém a decisão rápida.
    let samples = page_count.min(60);
    let mut chars = Vec::with_capacity(samples as usize);
    for index in 0..samples {
        // Espalha pela obra inteira, incluindo primeira e última.
        // Em documentos muito longos, há folgas maiores para cobrir
        // blocos contíguos (capa, sumário, corpos).
        let page_index = if samples == 1 {
            0
        } else {
            index * (page_count - 1) / (samples - 1)
        };
        let count = document
            .page(page_index)
            .and_then(|page| page.text())
            .map(|text| {
                text.chars()
                    .filter(|c| !c.is_whitespace())
                    .take(401)
                    .count()
            })
            .unwrap_or(0);
        chars.push(count);
    }
    document_is_scanned(&chars)
}

/// Fração da página coberta por imagens: soma das áreas das
/// imagens (escaneado em tiras soma as tiras), presa a 1. Áreas
/// são (x1, y1, x2, y2) em pontos, em qualquer convenção de
/// origem — só o tamanho importa aqui.
pub fn image_coverage(page_size: (f64, f64), areas: &[(f64, f64, f64, f64)]) -> f64 {
    let page_area = page_size.0 * page_size.1;
    if page_area <= 0.0 {
        return 0.0;
    }
    let covered: f64 = areas
        .iter()
        .map(|(x1, y1, x2, y2)| (x2 - x1).abs() * (y2 - y1).abs())
        .sum();
    (covered / page_area).clamp(0.0, 1.0)
}

fn page_or_error(document: &Document, page_index: i32) -> Result<poppler::Page, String> {
    let page_count = document.n_pages();
    if page_index < 0 || page_index >= page_count {
        return Err(trf(
            "Page {page} does not exist.",
            &[("page", (page_index + 1).to_string())],
        ));
    }
    document.page(page_index).ok_or_else(|| {
        trf(
            "Page {page} does not exist.",
            &[("page", (page_index + 1).to_string())],
        )
    })
}

pub(crate) fn copy_allowed(document: &Document) -> bool {
    document.permissions().contains(Permissions::OK_TO_COPY)
}

/// Texto/perm/links da página (thread do serviço).
pub(crate) fn page_text_info(document: &Document, page_index: i32) -> Result<PageTextInfo, String> {
    let page = page_or_error(document, page_index)?;
    let text = page.text().map(|text| text.to_string()).unwrap_or_default();
    // Só importa saber se passa dos limiares da oferta de OCR
    // (400 caracteres): contar página-bomba inteira é CPU à toa.
    let text_chars = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(401)
        .count();
    let page_size = page.size();
    let image_areas: Vec<(f64, f64, f64, f64)> = page
        .image_mapping()
        .iter()
        .take(10_000)
        .filter_map(|mapping| {
            let ptr: *mut poppler::ffi::PopplerImageMapping = mapping.to_glib_none().0;
            if ptr.is_null() {
                return None;
            }
            // SAFETY: o mapeamento vive enquanto `mapping` viver;
            // só lemos a área, sem guardar ponteiro nenhum.
            let area = unsafe { (*ptr).area };
            Some((area.x1, area.y1, area.x2, area.y2))
        })
        .collect();
    let coverage = image_coverage(page_size, &image_areas);
    let links = page_links(document, &page, page_size.1);
    Ok(PageTextInfo {
        page_index,
        has_text: text_chars >= 3,
        needs_ocr: page_needs_ocr(text_chars, coverage),
        copy_allowed: copy_allowed(document),
        encrypted: document.permissions() != Permissions::FULL,
        links,
    })
}

/// Links clicáveis da página: só destino interno e endereço
/// externo permitido. Launch/JavaScript/formulário/remoto são
/// ignorados em silêncio (não são erro da pessoa).
fn page_links(document: &Document, page: &poppler::Page, page_height: f64) -> Vec<PageLink> {
    let document_ptr = document.to_glib_none().0;
    let mut links = Vec::new();
    for mapping in page.link_mapping().iter().take(MAX_PAGE_LINKS * 2) {
        if links.len() >= MAX_PAGE_LINKS {
            break;
        }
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
            (0..region.num_rectangles().min(MAX_SELECTION_RECTS as i32))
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
        return Err(tr("The PDF page has invalid dimensions."));
    }
    // Arredonda (não teto): 792 pt a 150 dpi são 1650 px exatos,
    // e o teto da conta em ponto flutuante daria 1651.
    let width = (rotated_width * scale).round() as i32;
    let height = (rotated_height * scale).round() as i32;
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| tr("The page is too large to generate the image."))?;
    if width <= 0 || height <= 0 || pixel_bytes > 128 * 1024 * 1024 {
        return Err(tr(
            "The page is too large to generate the image at this resolution. Choose a lower resolution.",
        ));
    }
    // Direto no vetor entregue, sem cópia da superfície no fim.
    let (stride, pixels) = crate::pixel_buffer::render_to_pixels(width, height, |context| {
        context.set_source_rgb(1.0, 1.0, 1.0);
        context.paint().map_err(|e| e.to_string())?;
        let angle = f64::from(rotation) * std::f64::consts::PI / 180.0;
        context.translate(f64::from(width) / 2.0, f64::from(height) / 2.0);
        context.rotate(angle);
        context.translate(-page_width * scale / 2.0, -page_height * scale / 2.0);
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

#[cfg(test)]
mod tests {
    use super::{
        document_is_scanned, external_uri_allowed, image_coverage, page_needs_ocr,
        text_is_meaningful,
    };

    #[test]
    fn ocr_offer_follows_the_whole_document_not_the_page() {
        // Escaneado: nada ou só cabeçalho digital.
        assert!(document_is_scanned(&[0, 0, 0, 0]));
        assert!(document_is_scanned(&[13, 13, 13, 13, 13]));
        // Digital: texto de verdade nas páginas.
        assert!(!document_is_scanned(&[900, 1200, 800, 1500]));
        // Misto com texto copiável: sem banner página a página.
        assert!(!document_is_scanned(&[900, 900, 0, 0, 900]));
        // Capa/sumário digitais, corpo escaneado: oferece.
        assert!(document_is_scanned(&[900, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!document_is_scanned(&[]));
    }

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

    #[test]
    fn ocr_offer_covers_scanned_and_mixed_but_not_digital() {
        // Só-imagem: sem texto extraível, oferece.
        assert!(page_needs_ocr(0, 1.0));
        assert!(page_needs_ocr(2, 0.9));
        // Mista: cabeçalho digital (~25 caracteres) + corpo
        // escaneado cobrindo a página — o caso que não oferecia.
        assert!(page_needs_ocr(25, 0.85));
        assert!(page_needs_ocr(120, 0.5));
        // Escaneado com camada de texto pobre sobre imagem cheia.
        assert!(page_needs_ocr(300, 0.9));
        // Digital com figura grande e texto de verdade: não oferece.
        assert!(!page_needs_ocr(900, 0.6));
        assert!(!page_needs_ocr(200, 0.5));
        // Digital comum, sem imagem grande: não oferece.
        assert!(!page_needs_ocr(50, 0.05));
        assert!(!page_needs_ocr(2000, 0.0));
        // Escaneado que já veio com OCR de origem (texto cheio).
        assert!(!page_needs_ocr(1500, 1.0));
    }

    #[test]
    fn image_coverage_sums_strips_and_clamps() {
        let page = (595.0, 842.0);
        assert_eq!(image_coverage(page, &[]), 0.0);
        let full = image_coverage(page, &[(0.0, 0.0, 595.0, 842.0)]);
        assert!((full - 1.0).abs() < 0.001);
        // Tiras de escaneado somam; origem embaixo ou em cima
        // não muda a área.
        let strips = image_coverage(
            page,
            &[(0.0, 842.0, 595.0, 421.0), (0.0, 421.0, 595.0, 0.0)],
        );
        assert!((strips - 1.0).abs() < 0.001);
        // Sobreposição não passa de 1.
        let overlap = image_coverage(page, &[(0.0, 0.0, 595.0, 842.0), (0.0, 0.0, 595.0, 842.0)]);
        assert_eq!(overlap, 1.0);
        assert_eq!(image_coverage((0.0, 0.0), &[(0.0, 0.0, 10.0, 10.0)]), 0.0);
    }
}
