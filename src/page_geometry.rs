//! Geometria do modo contínuo calculada uma vez por layout
//! (tamanhos das páginas + zoom + rotação) e reutilizada por
//! quadro: topos, larguras e alturas de todas as páginas, altura
//! total do canvas, página sob a rolagem e faixa visível.
//!
//! Antes, cada pintura e cada evento de rolagem recalculavam os
//! topos de todas as páginas (477 num documento grande) e clonava
//! a tabela de tamanhos. Agora o controlador guarda uma geometria
//! por chave e só recalcula quando o layout muda de verdade.

use crate::layout::{
    continuous_page_tops, rotated_size, snap_pixel, CONTINUOUS_BOTTOM_MARGIN,
    CONTINUOUS_SIDE_MARGIN,
};

/// Identidade de um layout: mudou qualquer item, a geometria é
/// recalculada; rolagem e pintura com a mesma chave reutilizam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GeometryKey {
    pub sizes_generation: u64,
    pub page_count: i32,
    pub scale_bits: u64,
    pub rotation: i32,
    pub fallback_width_bits: u64,
    pub fallback_height_bits: u64,
}

impl GeometryKey {
    pub(crate) fn new(
        sizes_generation: u64,
        page_count: i32,
        scale: f64,
        rotation: i32,
        fallback_width_points: f64,
        fallback_height_points: f64,
    ) -> Self {
        Self {
            sizes_generation,
            page_count,
            // A geometria usa os valores completos. Arredondar só a chave
            // reutilizava medidas de outro zoom perto do limite de pixel.
            scale_bits: scale.to_bits(),
            rotation: crate::viewer_state::normalize_rotation(rotation),
            fallback_width_bits: fallback_width_points.to_bits(),
            fallback_height_bits: fallback_height_points.to_bits(),
        }
    }
}

/// Topos e tamanhos lógicos (pixels de tela) de todas as páginas.
pub(crate) struct ContinuousGeometry {
    tops: Vec<f64>,
    widths: Vec<f64>,
    heights: Vec<f64>,
    content_height: i32,
}

impl ContinuousGeometry {
    /// `sizes` é a tabela de tamanhos em pontos (sem rotação);
    /// página fora da tabela usa o tamanho da página atual como
    /// estimativa, como antes, até a tabela chegar do serviço.
    pub(crate) fn build(
        sizes: &[(f64, f64)],
        fallback_width_points: f64,
        fallback_height_points: f64,
        page_count: i32,
        scale: f64,
        rotation: i32,
    ) -> Self {
        let page_count = page_count.max(0);
        let tops = continuous_page_tops(sizes, fallback_height_points, page_count, scale, rotation);
        let mut widths = Vec::with_capacity(page_count as usize);
        let mut heights = Vec::with_capacity(page_count as usize);
        for index in 0..page_count {
            let (width_points, height_points) = match sizes.get(index as usize) {
                Some((width, height)) => rotated_size(*width, *height, rotation),
                None => (fallback_width_points, fallback_height_points),
            };
            widths.push((width_points.max(1.0) * scale.max(0.1)).max(1.0));
            heights.push((height_points.max(1.0) * scale.max(0.1)).max(1.0));
        }
        let content_height = match (tops.last(), heights.last()) {
            (Some(top), Some(height)) => (top + height + CONTINUOUS_BOTTOM_MARGIN).ceil() as i32,
            _ => (crate::layout::CONTINUOUS_TOP_MARGIN + CONTINUOUS_BOTTOM_MARGIN) as i32,
        };
        Self {
            tops,
            widths,
            heights,
            content_height,
        }
    }

    pub(crate) fn content_height(&self) -> i32 {
        self.content_height
    }

    pub(crate) fn page_top(&self, page_index: i32) -> f64 {
        self.tops
            .get(page_index.max(0) as usize)
            .copied()
            .unwrap_or(crate::layout::CONTINUOUS_TOP_MARGIN)
    }

    /// Retângulo lógico da página no canvas, origem e tamanho
    /// alinhados ao pixel inteiro: origem fracionária faz a placa
    /// de vídeo reamostrar (borrar) a textura inteira a cada quadro.
    pub(crate) fn page_rect(&self, page_index: i32, canvas_width: i32) -> (f64, f64, f64, f64) {
        let index = page_index.max(0) as usize;
        let width = snap_pixel(self.widths.get(index).copied().unwrap_or(1.0));
        let height = snap_pixel(self.heights.get(index).copied().unwrap_or(1.0));
        let x = snap_pixel(((f64::from(canvas_width) - width) / 2.0).max(CONTINUOUS_SIDE_MARGIN));
        let y = snap_pixel(self.page_top(page_index));
        (x, y, width, height)
    }

    /// Página sob o centro da área visível (a "atual" do contínuo,
    /// derivada da rolagem sem reposicioná-la).
    pub(crate) fn page_at_offset(&self, scroll_offset: f64, viewport_height: f64) -> i32 {
        if self.tops.is_empty() {
            return 0;
        }
        // Busca binária: documento de 20 mil páginas não varre a
        // tabela inteira a cada rolagem/desenho.
        let center = scroll_offset.max(0.0) + viewport_height.max(0.0) * 0.5;
        let selected = self.tops.partition_point(|top| center >= *top);
        (selected as i32 - 1).clamp(0, self.tops.len() as i32 - 1)
    }

    /// Primeira e última página (inclusive) que cruzam a área
    /// visível: são as que precisam de textura na tela.
    pub(crate) fn visible_range(
        &self,
        scroll_offset: f64,
        viewport_height: f64,
    ) -> Option<(i32, i32)> {
        if self.tops.is_empty() {
            return None;
        }
        let view_top = scroll_offset.max(0.0);
        let view_bottom = view_top + viewport_height.max(0.0);
        let last_index = self.tops.len() as i32 - 1;
        // Primeira página cujo fim passa do topo visível (os fins
        // crescem com os topos): busca binária manual.
        let (mut low, mut high) = (0usize, self.tops.len());
        while low < high {
            let middle = (low + high) / 2;
            if self.tops[middle] + self.heights[middle] > view_top {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        let first = if low < self.tops.len() {
            low as i32
        } else {
            last_index
        };
        let last_count = self.tops.partition_point(|top| *top < view_bottom);
        let last = if last_count > 0 {
            last_count as i32 - 1
        } else {
            first
        };
        Some((first.min(last), last.max(first)))
    }
}

#[cfg(test)]
mod tests {
    use super::{ContinuousGeometry, GeometryKey};
    use crate::layout::{
        continuous_content_height_for_sizes, continuous_page_at_offset_for_sizes,
        continuous_page_top_for_sizes, continuous_visible_range,
    };

    #[test]
    fn geometry_matches_the_layout_functions_it_caches() {
        // Páginas de tamanhos diferentes, com rotação: a geometria
        // em cache tem que dar os mesmos números das funções puras.
        let sizes = [(100.0, 100.0), (100.0, 200.0), (100.0, 50.0)];
        for rotation in [0, 90] {
            let geometry = ContinuousGeometry::build(&sizes, 100.0, 100.0, 3, 2.0, rotation);
            for page in 0..3 {
                assert_eq!(
                    geometry.page_top(page),
                    continuous_page_top_for_sizes(page, &sizes, 100.0, 3, 2.0, rotation)
                );
            }
            assert_eq!(
                geometry.content_height(),
                continuous_content_height_for_sizes(&sizes, 100.0, 3, 2.0, rotation)
            );
            for (offset, viewport) in [(0.0, 200.0), (300.0, 200.0), (700.0, 200.0)] {
                assert_eq!(
                    geometry.page_at_offset(offset, viewport),
                    continuous_page_at_offset_for_sizes(
                        offset, viewport, &sizes, 100.0, 3, 2.0, rotation
                    )
                );
                assert_eq!(
                    geometry.visible_range(offset, viewport),
                    continuous_visible_range(offset, viewport, &sizes, 100.0, 3, 2.0, rotation)
                );
            }
        }
    }

    #[test]
    fn page_rect_is_pixel_aligned_and_centered_with_side_margin() {
        let sizes = [(101.0, 201.0)];
        let geometry = ContinuousGeometry::build(&sizes, 101.0, 201.0, 1, 1.5, 0);
        let (x, y, width, height) = geometry.page_rect(0, 800);
        for value in [x, y, width, height] {
            assert_eq!(value.fract(), 0.0, "coordenada fracionária: {value}");
        }
        assert_eq!(width, 152.0); // 101 × 1,5 = 151,5 → 152
        assert_eq!(x, 324.0); // (800 − 152) / 2
                              // Canvas estreito: respeita a margem lateral mínima.
        let (x, ..) = geometry.page_rect(0, 100);
        assert_eq!(x, crate::layout::CONTINUOUS_SIDE_MARGIN);
    }

    #[test]
    fn geometry_key_changes_only_when_the_layout_changes() {
        let base = GeometryKey::new(7, 477, 1.25, 0, 612.0, 792.0);
        assert_eq!(base, GeometryKey::new(7, 477, 1.25, 360, 612.0, 792.0));
        assert_ne!(base, GeometryKey::new(8, 477, 1.25, 0, 612.0, 792.0));
        assert_ne!(base, GeometryKey::new(7, 477, 1.5, 0, 612.0, 792.0));
        assert_ne!(base, GeometryKey::new(7, 477, 1.2501, 0, 612.0, 792.0));
        assert_ne!(base, GeometryKey::new(7, 477, 1.25, 0, 612.0001, 792.0));
        assert_ne!(base, GeometryKey::new(7, 477, 1.25, 90, 612.0, 792.0));
        assert_ne!(base, GeometryKey::new(7, 476, 1.25, 0, 612.0, 792.0));
    }

    #[test]
    fn empty_document_geometry_is_safe() {
        let geometry = ContinuousGeometry::build(&[], 612.0, 792.0, 0, 1.0, 0);
        assert_eq!(geometry.page_at_offset(0.0, 600.0), 0);
        assert_eq!(geometry.visible_range(0.0, 600.0), None);
        assert!(geometry.content_height() > 0);
    }
}
