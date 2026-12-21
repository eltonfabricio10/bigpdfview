use std::path::PathBuf;
use std::time::Instant;

pub const DEFAULT_ZOOM: f64 = 1.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutMode {
    #[default]
    SinglePage,
    Continuous,
    TwoPage,
}

/// Modo de zoom: "ajustar" é um modo persistente, não um cálculo de
/// um instante. Em `FitPage`/`FitWidth` a escala é recalculada
/// quando a janela, o painel ou a aba muda de tamanho; qualquer zoom
/// manual (roda, teclas, percentual) volta para `Manual`. Documento
/// novo abre em `FitPage` — página inteira visível, sem corte — e o
/// modo é lembrado por documento na sessão.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZoomMode {
    #[default]
    FitPage,
    FitWidth,
    Manual,
}

impl ZoomMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FitPage => "fit-page",
            Self::FitWidth => "fit-width",
            Self::Manual => "manual",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "fit-width" => Self::FitWidth,
            "manual" => Self::Manual,
            _ => Self::FitPage,
        }
    }

    pub fn is_fit(self) -> bool {
        self != Self::Manual
    }
}

impl LayoutMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::SinglePage => Self::Continuous,
            Self::Continuous => Self::TwoPage,
            Self::TwoPage => Self::SinglePage,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SinglePage => "single",
            Self::Continuous => "continuous",
            Self::TwoPage => "two-page",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "continuous" => Self::Continuous,
            "two-page" => Self::TwoPage,
            _ => Self::SinglePage,
        }
    }
}

/// Chave de uma página no cache de texturas: documento, página,
/// zoom (escala lógica), rotação e resolução do monitor em que foi
/// renderizada. A mesma página em outro monitor (escala diferente)
/// é outra textura — reusar a de resolução menor borraria.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct RenderKey {
    pub path: PathBuf,
    pub page_index: i32,
    pub scale_milli: u32,
    pub rotation: i32,
    pub device_scale_milli: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchOccurrence {
    pub page_index: i32,
    pub rect: (f64, f64, f64, f64),
}

impl RenderKey {
    pub fn new(path: PathBuf, page_index: i32, scale: f64, rotation: i32) -> Self {
        Self::with_device(path, page_index, scale, rotation, 1.0)
    }

    pub fn with_device(
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
        device_scale: f64,
    ) -> Self {
        Self {
            path,
            page_index,
            scale_milli: (scale * 1000.0).round() as u32,
            rotation: normalize_rotation(rotation),
            device_scale_milli: (device_scale.max(0.1) * 1000.0).round() as u32,
        }
    }

    pub fn scale(&self) -> f64 {
        f64::from(self.scale_milli) / 1000.0
    }

    pub fn device_scale(&self) -> f64 {
        f64::from(self.device_scale_milli) / 1000.0
    }
}

#[derive(Default)]
pub struct ViewerState {
    pub path: Option<PathBuf>,
    pub page_index: i32,
    pub page_count: i32,
    pub page_width_points: f64,
    pub page_height_points: f64,
    pub scale: f64,
    pub zoom_mode: ZoomMode,
    /// Última escala-alvo pedida pelo reajuste fit. Se o motor
    /// reduzir a escala (orçamento de memória), o alvo continua o
    /// mesmo e o reajuste não pede de novo — sem isso, fit e motor
    /// brigariam em laço.
    pub fit_target_scale: Option<f64>,
    pub rotation: i32,
    /// Vista espelhada na horizontal (da direita para a
    /// esquerda), como girar: só a tela/miniatura invertem —
    /// documento, texto e impressão continuam originais.
    /// Guardado por documento, junto da rotação.
    pub mirrored: bool,
    /// Largura da barra de miniaturas deste documento (px),
    /// lembrada por documento; 0 antes de abrir.
    pub sidebar_width: i32,
    pub generation: u64,
    pub request_started: Option<Instant>,
    pub layout_mode: LayoutMode,
    pub search_query: String,
    pub search_highlight_all: bool,
    pub search_results: Vec<SearchOccurrence>,
    pub search_global_index: usize,
    pub search_highlights: Vec<(f64, f64, f64, f64)>,
    pub search_index: usize,
    /// Ocorrência aguardando a página ser apresentada para rolar até
    /// ela: (página, retângulo). A página vai junto para o retângulo
    /// nunca ser aplicado a outra página se o usuário navegar antes
    /// de a renderização chegar.
    pub pending_search_rect: Option<(i32, (f64, f64, f64, f64))>,
    /// Unrotated page sizes (width, height) in points, in document order.
    /// Loaded in the background right after opening; continuous mode uses
    /// them for per-page geometry instead of assuming a uniform height.
    /// Empty until the background load finishes.
    pub page_sizes: Vec<(f64, f64)>,
    /// Sobe a cada troca da tabela de tamanhos: é parte da chave da
    /// geometria do contínuo em cache (`page_geometry`).
    pub page_sizes_generation: u64,
    /// (mtime nanoseconds, file size) of the open file when the cache was
    /// last validated. A mismatch means the file changed on disk and every
    /// cached render must be discarded.
    pub cache_fingerprint: Option<(u128, u64)>,
    /// True once the user was told the current render passed the 30 s
    /// mark: the warning shows once, but the request stays "started"
    /// so the poll loop survives and the late page still appears.
    pub request_timeout_notified: bool,
}

impl ViewerState {
    pub fn two_page_layout_pages(&self) -> Vec<i32> {
        if self.page_count <= 0 {
            return Vec::new();
        }
        let primary = self.page_index.clamp(0, self.page_count - 1);
        let left = primary - (primary % 2);
        let mut pages = vec![left];
        if left + 1 < self.page_count {
            pages.push(left + 1);
        }
        pages
    }

    pub fn companion_pages(&self) -> Vec<i32> {
        if self.page_count <= 0 {
            return Vec::new();
        }
        match self.layout_mode {
            LayoutMode::TwoPage => self.two_page_layout_pages(),
            _ => vec![self.page_index],
        }
    }
}

pub fn normalize_rotation(rotation: i32) -> i32 {
    // B53: `rem_euclid(360)` never returns 360, so the old branch was dead.
    rotation.rem_euclid(360)
}

/// O preset percentual está ativo? Só em zoom manual e na escala
/// exata do preset (tolerância só para o erro de ponto flutuante
/// dos passos de 10%). Em Largura/Página nenhum percentual marca,
/// mesmo coincidindo no instante: ali a escala muda ao
/// redimensionar, e marcar 100% passaria a ideia de zoom fixo.
pub fn zoom_preset_is_active(preset_scale: f64, scale: f64, mode: ZoomMode) -> bool {
    mode == ZoomMode::Manual && (scale - preset_scale).abs() < 0.001
}

pub fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(0.1, 4.0)
    } else {
        DEFAULT_ZOOM
    }
}

pub fn next_search_index(current: usize, total: usize, direction: i32) -> usize {
    if total == 0 {
        return 0;
    }
    let current = current as i32;
    let total = total as i32;
    ((current + direction).rem_euclid(total)) as usize
}

pub fn apply_render_request(
    state: &mut ViewerState,
    path: Option<PathBuf>,
    page_index: i32,
    scale: f64,
    rotation: i32,
) -> Option<(PathBuf, i32, f64, i32)> {
    let path = path?;
    let normalized_scale = sanitize_scale(scale);
    let normalized_rotation = normalize_rotation(rotation);
    let normalized_page_index = if state.page_count <= 0 {
        page_index.max(0)
    } else {
        page_index.clamp(0, state.page_count - 1)
    };

    state.page_index = normalized_page_index;
    state.scale = normalized_scale;
    state.rotation = normalized_rotation;
    // Destaque de busca NÃO é limpo aqui: girar/zoom/navegar
    // pede render novo, e o destaque tem que acompanhar a palavra
    // (a pintura só mostra na página da ocorrência). Limpar aqui
    // era o destaque sumindo ao girar pelo botão.

    Some((
        path,
        normalized_page_index,
        normalized_scale,
        normalized_rotation,
    ))
}

#[cfg(test)]
mod tests {
    use super::{LayoutMode, ViewerState, ZoomMode};

    #[test]
    fn layout_mode_cycles_across_single_continuous_and_two_page() {
        assert_eq!(LayoutMode::SinglePage.toggle(), LayoutMode::Continuous);
        assert_eq!(LayoutMode::Continuous.toggle(), LayoutMode::TwoPage);
        assert_eq!(LayoutMode::TwoPage.toggle(), LayoutMode::SinglePage);
    }

    #[test]
    fn initial_render_preserves_saved_page_until_page_count_is_known() {
        let mut state = ViewerState::default();
        let request = super::apply_render_request(
            &mut state,
            Some(std::path::PathBuf::from("saved.pdf")),
            7,
            1.0,
            0,
        )
        .unwrap();
        assert_eq!(request.1, 7);
        state.page_count = 3;
        let request = super::apply_render_request(
            &mut state,
            Some(std::path::PathBuf::from("saved.pdf")),
            7,
            1.0,
            0,
        )
        .unwrap();
        assert_eq!(request.1, 2);
    }

    #[test]
    fn render_request_keeps_search_highlights_when_rotating() {
        let mut state = ViewerState {
            page_count: 3,
            search_highlights: vec![(10.0, 20.0, 50.0, 30.0)],
            ..ViewerState::default()
        };
        super::apply_render_request(
            &mut state,
            Some(std::path::PathBuf::from("busca.pdf")),
            0,
            1.0,
            90,
        )
        .unwrap();
        assert_eq!(state.rotation, 90);
        assert_eq!(state.search_highlights, vec![(10.0, 20.0, 50.0, 30.0)]);
    }

    #[test]
    fn zoom_mode_defaults_to_fit_page_and_roundtrips() {
        assert_eq!(ViewerState::default().zoom_mode, ZoomMode::FitPage);
        for mode in [ZoomMode::FitPage, ZoomMode::FitWidth, ZoomMode::Manual] {
            assert_eq!(ZoomMode::from_str(mode.as_str()), mode);
        }
        // Valor desconhecido na sessão não pode quebrar a abertura.
        assert_eq!(ZoomMode::from_str("banana"), ZoomMode::FitPage);
        assert!(ZoomMode::FitPage.is_fit());
        assert!(ZoomMode::FitWidth.is_fit());
        assert!(!ZoomMode::Manual.is_fit());
    }

    #[test]
    fn zoom_preset_marks_only_manual_zoom_on_the_preset() {
        // Clicou 150% (ou chegou nele por passos de 10%): marca.
        assert!(super::zoom_preset_is_active(1.5, 1.5, ZoomMode::Manual));
        assert!(super::zoom_preset_is_active(
            1.5,
            1.4 + 0.1,
            ZoomMode::Manual
        ));
        // Fora de preset: nenhum marca.
        assert!(!super::zoom_preset_is_active(1.5, 1.6, ZoomMode::Manual));
        assert!(!super::zoom_preset_is_active(1.0, 1.33, ZoomMode::Manual));
        // Largura/Página coincindo com o percentual não marca:
        // a escala ali muda ao redimensionar, não é zoom fixo.
        assert!(!super::zoom_preset_is_active(1.0, 1.0, ZoomMode::FitWidth));
        assert!(!super::zoom_preset_is_active(1.0, 1.0, ZoomMode::FitPage));
    }

    #[test]
    fn viewer_defaults_to_single_page_layout() {
        let state = ViewerState::default();
        assert_eq!(state.layout_mode, LayoutMode::SinglePage);
    }

    #[test]
    fn search_index_wraps_around_for_next_and_previous_results() {
        assert_eq!(super::next_search_index(0, 3, 1), 1);
        assert_eq!(super::next_search_index(2, 3, 1), 0);
        assert_eq!(super::next_search_index(0, 3, -1), 2);
    }

    #[test]
    fn facing_pages_pair_consecutive_pages() {
        let mut state = ViewerState {
            page_count: 6,
            ..ViewerState::default()
        };

        state.page_index = 0;
        assert_eq!(state.two_page_layout_pages(), vec![0, 1]);
        state.page_index = 1;
        assert_eq!(state.two_page_layout_pages(), vec![0, 1]);
        state.page_index = 2;
        assert_eq!(state.two_page_layout_pages(), vec![2, 3]);
        state.page_index = 5;
        assert_eq!(state.two_page_layout_pages(), vec![4, 5]);
    }

    #[test]
    fn two_page_layout_pages_works_correctly() {
        let state = ViewerState {
            page_index: 3,
            page_count: 5,
            ..ViewerState::default()
        };
        assert_eq!(state.two_page_layout_pages(), vec![2, 3]);

        let state = ViewerState {
            page_index: 0,
            page_count: 5,
            ..ViewerState::default()
        };
        assert_eq!(state.two_page_layout_pages(), vec![0, 1]);

        let state = ViewerState {
            page_index: 4,
            page_count: 5,
            ..ViewerState::default()
        };
        assert_eq!(state.two_page_layout_pages(), vec![4]);

        let state = ViewerState {
            page_index: 6,
            page_count: 5,
            ..ViewerState::default()
        };
        assert_eq!(state.two_page_layout_pages(), vec![4]);
    }
}
