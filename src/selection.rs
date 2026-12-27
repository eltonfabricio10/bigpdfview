//! Geometria da seleção de texto e dos links: conversão entre o
//! canvas (pixels de tela) e a página (pontos, origem em cima,
//! sem rotação), nos três modos de exibição, nas quatro rotações
//! e com a vista espelhada na horizontal. Funções puras,
//! testáveis sem interface.
//!
//! A página desenhada gira no sentido horário (90° mostra a
//! página deitada para a direita), como a textura é composta em
//! `engine::render_page`: ponto sem rotação (x, y) de página
//! (w, h) aparece em (h − y, x) no retângulo girado. Espelhar é
//! inverter o x do retângulo já girado (da direita para a
//! esquerda, como um espelho na vertical): a textura é invertida
//! só na pintura, e toda coordenada que entra ou sai passa por
//! aqui — seleção, copiar, busca e link continuam sobre a
//! palavra certa, e o documento/impressão não mudam.

use crate::page_ops::PageRect;

/// Seleção atual de uma aba: página e pontos inicial/final em
/// pontos da página sem rotação (origem em cima). `rects` são os
/// destaques por linha que o serviço devolveu; enquanto não
/// chegam (arrastando), o destaque é o retângulo entre os pontos.
/// Trecho da seleção numa página: (página, ponto inicial, ponto final).
pub type SelectionSegment = (i32, (f64, f64), (f64, f64));

#[derive(Clone, Debug)]
pub struct TextSelection {
    pub page_index: i32,
    pub start: (f64, f64),
    /// Página onde o arrasto terminou: pode ser outra página
    /// (contínuo/duas páginas) — a seleção cruza páginas e copia
    /// o trecho inteiro, sem corte silencioso na borda.
    pub end_page_index: i32,
    pub end: (f64, f64),
    /// Destaques por linha, com a página de cada um.
    pub page_rects: Vec<(i32, PageRect)>,
    /// Texto já extraído desta seleção (para o Ctrl+C imediato).
    pub text: Option<String>,
    /// Selecionar tudo da página (clique direito): marca
    /// própria, para arrasto que começa exatamente no canto
    /// (0,0) não copiar a página toda.
    pub whole_page: bool,
    /// Selecionar tudo do documento (menu/Ctrl+A): da primeira
    /// à última página, cada página inteira no tamanho real
    /// dela, mesmo se a tabela de tamanhos ainda não chegou.
    pub whole_document: bool,
}

impl TextSelection {
    pub fn new(page_index: i32, start: (f64, f64)) -> Self {
        Self {
            page_index,
            start,
            end_page_index: page_index,
            end: start,
            page_rects: Vec::new(),
            text: None,
            whole_page: false,
            whole_document: false,
        }
    }

    /// Arrastar quase nada é clique, não seleção.
    pub fn is_click(&self) -> bool {
        self.page_index == self.end_page_index
            && (self.end.0 - self.start.0).abs() < 3.0
            && (self.end.1 - self.start.1).abs() < 3.0
    }

    pub fn spans_pages(&self) -> bool {
        self.page_index != self.end_page_index
    }

    /// Trechos por página, em ordem do documento, para buscar o
    /// texto: primeira página do ponto inicial até o fim, páginas
    /// do meio inteiras, última do começo até o ponto final.
    /// Arrastar para cima (página final menor) inverte os papéis,
    /// mas a ordem de leitura continua a do documento.
    pub fn segments(&self, page_size: impl Fn(i32) -> Option<(f64, f64)>) -> Vec<SelectionSegment> {
        if !self.spans_pages() {
            return vec![(self.page_index, self.start, self.end)];
        }
        let (first_page, first_point, last_page, last_point) =
            if self.end_page_index > self.page_index {
                (self.page_index, self.start, self.end_page_index, self.end)
            } else {
                (self.end_page_index, self.end, self.page_index, self.start)
            };
        let mut segments = Vec::new();
        for page in first_page..=last_page {
            let (width, height) = page_size(page).unwrap_or((612.0, 792.0));
            let segment = if page == first_page {
                (page, first_point, (width, height))
            } else if page == last_page {
                (page, (0.0, 0.0), last_point)
            } else {
                (page, (0.0, 0.0), (width, height))
            };
            segments.push(segment);
        }
        segments
    }

    /// Retângulos de destaque desta página: os do serviço, ou o
    /// trecho arrastado nela enquanto o texto não chega.
    pub fn highlight_rects_for(&self, page_index: i32, page_size: (f64, f64)) -> Vec<PageRect> {
        if !self.page_rects.is_empty() {
            return self
                .page_rects
                .iter()
                .filter(|(page, _)| *page == page_index)
                .map(|(_, rect)| *rect)
                .collect();
        }
        for (page, start, end) in self.segments(|_| Some(page_size)) {
            if page == page_index {
                return vec![(
                    start.0.min(end.0),
                    start.1.min(end.1),
                    (end.0 - start.0).abs(),
                    (end.1 - start.1).abs(),
                )];
            }
        }
        Vec::new()
    }
}

/// Largura do retângulo girado (90/270 trocam largura/altura).
fn rotated_width(page_width: f64, page_height: f64, rotation: i32) -> f64 {
    match rotation.rem_euclid(360) {
        90 | 270 => page_height,
        _ => page_width,
    }
}

/// Ponto no retângulo exibido da página (pontos, girado e
/// talvez espelhado) → ponto na página sem rotação (pontos,
/// origem em cima). Desespelha primeiro, depois desgira.
pub fn displayed_to_page(
    point: (f64, f64),
    page_width: f64,
    page_height: f64,
    rotation: i32,
    mirrored: bool,
) -> (f64, f64) {
    let (dx, dy) = if mirrored {
        (
            rotated_width(page_width, page_height, rotation) - point.0,
            point.1,
        )
    } else {
        point
    };
    match rotation.rem_euclid(360) {
        90 => (dy, page_height - dx),
        180 => (page_width - dx, page_height - dy),
        270 => (page_width - dy, dx),
        _ => (dx, dy),
    }
}

/// Ponto na página sem rotação → ponto no retângulo exibido
/// (gira, depois espelha o x se a vista estiver espelhada).
pub fn page_to_displayed(
    point: (f64, f64),
    page_width: f64,
    page_height: f64,
    rotation: i32,
    mirrored: bool,
) -> (f64, f64) {
    let (x, y) = point;
    let rotated = match rotation.rem_euclid(360) {
        90 => (page_height - y, x),
        180 => (page_width - x, page_height - y),
        270 => (y, page_width - x),
        _ => (x, y),
    };
    if mirrored {
        (
            rotated_width(page_width, page_height, rotation) - rotated.0,
            rotated.1,
        )
    } else {
        rotated
    }
}

/// Retângulo da página sem rotação → retângulo no espaço girado
/// (para pintar destaque/link sobre a textura girada).
pub fn page_rect_to_displayed(
    rect: PageRect,
    page_width: f64,
    page_height: f64,
    rotation: i32,
    mirrored: bool,
) -> PageRect {
    let (x, y, width, height) = rect;
    let a = page_to_displayed((x, y), page_width, page_height, rotation, mirrored);
    let b = page_to_displayed(
        (x + width, y + height),
        page_width,
        page_height,
        rotation,
        mirrored,
    );
    (
        a.0.min(b.0),
        a.1.min(b.1),
        (b.0 - a.0).abs(),
        (b.1 - a.1).abs(),
    )
}

/// Ponto do canvas dentro do retângulo de destino da página →
/// ponto da página sem rotação, preso aos limites da página.
/// `dest` é o retângulo lógico onde a textura foi desenhada
/// (pixels), `page_size` o tamanho sem rotação em pontos.
pub fn canvas_to_page_point(
    canvas: (f64, f64),
    dest: (f64, f64, f64, f64),
    page_size: (f64, f64),
    rotation: i32,
    mirrored: bool,
) -> (f64, f64) {
    let (dest_x, dest_y, dest_width, dest_height) = dest;
    let (page_width, page_height) = page_size;
    let (rotated_width, rotated_height) = match rotation.rem_euclid(360) {
        90 | 270 => (page_height, page_width),
        _ => (page_width, page_height),
    };
    let displayed = (
        (canvas.0 - dest_x) / dest_width.max(1.0) * rotated_width,
        (canvas.1 - dest_y) / dest_height.max(1.0) * rotated_height,
    );
    let point = displayed_to_page(displayed, page_width, page_height, rotation, mirrored);
    (
        point.0.clamp(0.0, page_width),
        point.1.clamp(0.0, page_height),
    )
}

/// Verdadeiro quando o ponto do canvas cai dentro do retângulo de
/// destino da página (com uma folga para o clique na borda).
pub fn canvas_point_in_dest(canvas: (f64, f64), dest: (f64, f64, f64, f64)) -> bool {
    canvas.0 >= dest.0
        && canvas.0 <= dest.0 + dest.2
        && canvas.1 >= dest.1
        && canvas.1 <= dest.1 + dest.3
}

/// Link sob o ponto da página (pontos, origem em cima), se houver.
pub fn link_at(
    links: &[crate::page_ops::PageLink],
    point: (f64, f64),
) -> Option<&crate::page_ops::PageLink> {
    links.iter().find(|link| {
        let (x, y, width, height) = link.rect;
        point.0 >= x && point.0 <= x + width && point.1 >= y && point.1 <= y + height
    })
}

#[cfg(test)]
mod tests {
    use super::{
        canvas_to_page_point, displayed_to_page, link_at, page_rect_to_displayed,
        page_to_displayed, TextSelection,
    };
    use crate::page_ops::{LinkTarget, PageLink};

    #[test]
    fn rotation_roundtrips_points() {
        for rotation in [0, 90, 180, 270] {
            let point = (100.0, 200.0);
            let displayed = page_to_displayed(point, 612.0, 792.0, rotation, false);
            let back = displayed_to_page(displayed, 612.0, 792.0, rotation, false);
            assert_eq!(back, point, "rotação {rotation}");
        }
        // 90° horário: o canto superior esquerdo da página vai
        // para o canto superior direito do retângulo girado.
        assert_eq!(
            page_to_displayed((0.0, 0.0), 612.0, 792.0, 90, false),
            (792.0, 0.0)
        );
        assert_eq!(
            page_rect_to_displayed((72.0, 55.0, 292.0, 24.0), 612.0, 792.0, 0, false),
            (72.0, 55.0, 292.0, 24.0)
        );
    }

    #[test]
    fn mirror_roundtrips_points_in_every_rotation() {
        for rotation in [0, 90, 180, 270] {
            for point in [(0.0, 0.0), (100.0, 200.0), (612.0, 792.0)] {
                let displayed = page_to_displayed(point, 612.0, 792.0, rotation, true);
                let back = displayed_to_page(displayed, 612.0, 792.0, rotation, true);
                assert_eq!(back, point, "rotação {rotation} ponto {point:?}");
            }
        }
        // Sem girar, espelhar troca esquerda/direita: o canto
        // superior esquerdo da página aparece no superior direito.
        assert_eq!(
            page_to_displayed((0.0, 0.0), 612.0, 792.0, 0, true),
            (612.0, 0.0)
        );
        // Retângulo de palavra à esquerda vira retângulo à
        // direita, mesma largura/altura (destaque sobre a palavra).
        assert_eq!(
            page_rect_to_displayed((72.0, 55.0, 100.0, 24.0), 612.0, 792.0, 0, true),
            (440.0, 55.0, 100.0, 24.0)
        );
        // Clique no lado direito da tela espelhada acerta o ponto
        // do lado esquerdo da página (selecionar/copiar certos).
        let dest = (0.0, 0.0, 612.0, 792.0);
        assert_eq!(
            canvas_to_page_point((540.0, 72.0), dest, (612.0, 792.0), 0, true),
            (72.0, 72.0)
        );
    }

    #[test]
    fn canvas_point_maps_into_page_and_clamps() {
        // Página 612×792 desenhada em (100, 50) com 612×792 px.
        let dest = (100.0, 50.0, 612.0, 792.0);
        assert_eq!(
            canvas_to_page_point((172.0, 122.0), dest, (612.0, 792.0), 0, false),
            (72.0, 72.0)
        );
        // Fora da página: preso à borda, nunca ponto impossível.
        assert_eq!(
            canvas_to_page_point((0.0, 9999.0), dest, (612.0, 792.0), 0, false),
            (0.0, 792.0)
        );
        // Zoom 2: metade dos pixels por ponto.
        let dest2 = (0.0, 0.0, 1224.0, 1584.0);
        assert_eq!(
            canvas_to_page_point((144.0, 144.0), dest2, (612.0, 792.0), 0, false),
            (72.0, 72.0)
        );
    }

    #[test]
    fn click_is_not_a_selection() {
        let mut selection = TextSelection::new(0, (72.0, 72.0));
        assert!(selection.is_click());
        selection.end = (300.0, 72.0);
        assert!(!selection.is_click());
        assert_eq!(
            selection.highlight_rects_for(0, (612.0, 792.0)),
            vec![(72.0, 72.0, 228.0, 0.0)]
        );
    }

    #[test]
    fn selection_crossing_pages_segments_in_document_order() {
        let mut selection = TextSelection::new(0, (72.0, 700.0));
        selection.end_page_index = 2;
        selection.end = (300.0, 100.0);
        let segments = selection.segments(|_| Some((612.0, 792.0)));
        assert_eq!(
            segments,
            vec![
                (0, (72.0, 700.0), (612.0, 792.0)),
                (1, (0.0, 0.0), (612.0, 792.0)),
                (2, (0.0, 0.0), (300.0, 100.0)),
            ]
        );
        assert!(!selection.is_click());
        // Arrastar para cima: mesmos trechos, ordem do documento.
        let mut upward = TextSelection::new(2, (300.0, 100.0));
        upward.end_page_index = 0;
        upward.end = (72.0, 700.0);
        assert_eq!(upward.segments(|_| Some((612.0, 792.0))), segments);
    }

    #[test]
    fn whole_document_segments_cover_every_page() {
        let mut selection = TextSelection::new(0, (0.0, 0.0));
        selection.end_page_index = 215;
        selection.end = (612.0, 792.0);
        selection.whole_document = true;
        let segments = selection.segments(|_| Some((612.0, 792.0)));
        assert_eq!(segments.len(), 216);
        assert_eq!(segments[0], (0, (0.0, 0.0), (612.0, 792.0)));
        assert_eq!(segments[215], (215, (0.0, 0.0), (612.0, 792.0)));
        assert!(!selection.is_click());
    }

    #[test]
    fn link_hit_test_uses_page_points() {
        let links = vec![PageLink {
            rect: (72.0, 202.0, 248.0, 30.0),
            target: LinkTarget::External("https://example.org".to_string()),
        }];
        assert!(link_at(&links, (100.0, 210.0)).is_some());
        assert!(link_at(&links, (100.0, 100.0)).is_none());
        assert!(link_at(&links, (400.0, 210.0)).is_none());
    }
}
