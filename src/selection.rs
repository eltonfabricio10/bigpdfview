//! Geometria da seleção de texto e dos links: conversão entre o
//! canvas (pixels de tela) e a página (pontos, origem em cima,
//! sem rotação), nos três modos de exibição e nas quatro
//! rotações. Funções puras, testáveis sem interface.
//!
//! A página desenhada gira no sentido horário (90° mostra a
//! página deitada para a direita), como a textura é composta em
//! `engine::render_page`: ponto sem rotação (x, y) de página
//! (w, h) aparece em (h − y, x) no retângulo girado.

use crate::page_ops::PageRect;

/// Seleção atual de uma aba: página e pontos inicial/final em
/// pontos da página sem rotação (origem em cima). `rects` são os
/// destaques por linha que o serviço devolveu; enquanto não
/// chegam (arrastando), o destaque é o retângulo entre os pontos.
#[derive(Clone, Debug)]
pub struct TextSelection {
    pub page_index: i32,
    pub start: (f64, f64),
    pub end: (f64, f64),
    pub rects: Vec<PageRect>,
    /// Texto já extraído desta seleção (para o Ctrl+C imediato).
    pub text: Option<String>,
    /// Selecionar tudo (Ctrl+A): marca própria, para arrasto que
    /// começa exatamente no canto (0,0) não copiar a página toda.
    pub whole_page: bool,
}

impl TextSelection {
    pub fn new(page_index: i32, start: (f64, f64)) -> Self {
        Self {
            page_index,
            start,
            end: start,
            rects: Vec::new(),
            text: None,
            whole_page: false,
        }
    }

    /// Retângulo arrastado (pontos, origem em cima).
    pub fn rect(&self) -> PageRect {
        (
            self.start.0.min(self.end.0),
            self.start.1.min(self.end.1),
            (self.end.0 - self.start.0).abs(),
            (self.end.1 - self.start.1).abs(),
        )
    }

    /// Arrastar quase nada é clique, não seleção.
    pub fn is_click(&self) -> bool {
        (self.end.0 - self.start.0).abs() < 3.0 && (self.end.1 - self.start.1).abs() < 3.0
    }

    /// Retângulos de destaque em pontos: os do serviço, ou o
    /// retângulo entre os pontos enquanto arrasta.
    pub fn highlight_rects(&self) -> Vec<PageRect> {
        if !self.rects.is_empty() {
            return self.rects.clone();
        }
        let x = self.start.0.min(self.end.0);
        let y = self.start.1.min(self.end.1);
        vec![(
            x,
            y,
            (self.end.0 - self.start.0).abs(),
            (self.end.1 - self.start.1).abs(),
        )]
    }
}

/// Ponto no retângulo girado da página (pontos) → ponto na página
/// sem rotação (pontos, origem em cima).
pub fn displayed_to_page(
    point: (f64, f64),
    page_width: f64,
    page_height: f64,
    rotation: i32,
) -> (f64, f64) {
    let (dx, dy) = point;
    match rotation.rem_euclid(360) {
        90 => (dy, page_height - dx),
        180 => (page_width - dx, page_height - dy),
        270 => (page_width - dy, dx),
        _ => (dx, dy),
    }
}

/// Ponto na página sem rotação → ponto no retângulo girado.
pub fn page_to_displayed(
    point: (f64, f64),
    page_width: f64,
    page_height: f64,
    rotation: i32,
) -> (f64, f64) {
    let (x, y) = point;
    match rotation.rem_euclid(360) {
        90 => (page_height - y, x),
        180 => (page_width - x, page_height - y),
        270 => (y, page_width - x),
        _ => (x, y),
    }
}

/// Retângulo da página sem rotação → retângulo no espaço girado
/// (para pintar destaque/link sobre a textura girada).
pub fn page_rect_to_displayed(
    rect: PageRect,
    page_width: f64,
    page_height: f64,
    rotation: i32,
) -> PageRect {
    let (x, y, width, height) = rect;
    let a = page_to_displayed((x, y), page_width, page_height, rotation);
    let b = page_to_displayed((x + width, y + height), page_width, page_height, rotation);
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
    let point = displayed_to_page(displayed, page_width, page_height, rotation);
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
            let displayed = page_to_displayed(point, 612.0, 792.0, rotation);
            let back = displayed_to_page(displayed, 612.0, 792.0, rotation);
            assert_eq!(back, point, "rotação {rotation}");
        }
        // 90° horário: o canto superior esquerdo da página vai
        // para o canto superior direito do retângulo girado.
        assert_eq!(
            page_to_displayed((0.0, 0.0), 612.0, 792.0, 90),
            (792.0, 0.0)
        );
        assert_eq!(
            page_rect_to_displayed((72.0, 55.0, 292.0, 24.0), 612.0, 792.0, 0),
            (72.0, 55.0, 292.0, 24.0)
        );
    }

    #[test]
    fn canvas_point_maps_into_page_and_clamps() {
        // Página 612×792 desenhada em (100, 50) com 612×792 px.
        let dest = (100.0, 50.0, 612.0, 792.0);
        assert_eq!(
            canvas_to_page_point((172.0, 122.0), dest, (612.0, 792.0), 0),
            (72.0, 72.0)
        );
        // Fora da página: preso à borda, nunca ponto impossível.
        assert_eq!(
            canvas_to_page_point((0.0, 9999.0), dest, (612.0, 792.0), 0),
            (0.0, 792.0)
        );
        // Zoom 2: metade dos pixels por ponto.
        let dest2 = (0.0, 0.0, 1224.0, 1584.0);
        assert_eq!(
            canvas_to_page_point((144.0, 144.0), dest2, (612.0, 792.0), 0),
            (72.0, 72.0)
        );
    }

    #[test]
    fn click_is_not_a_selection() {
        let mut selection = TextSelection::new(0, (72.0, 72.0));
        assert!(selection.is_click());
        selection.end = (300.0, 72.0);
        assert!(!selection.is_click());
        assert_eq!(selection.highlight_rects(), vec![(72.0, 72.0, 228.0, 0.0)]);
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
