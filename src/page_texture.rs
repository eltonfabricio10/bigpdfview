//! Página renderizada pronta para desenhar: textura da placa de
//! vídeo (`MemoryTexture`, desenhada por `append_texture` no
//! `snapshot`) em vez de repintar com Cairo a cada movimento.
//!
//! A textura guarda os pixels na resolução do monitor
//! (zoom × `scale_factor`); o retângulo de destino na tela é o
//! tamanho lógico (pontos × zoom), então rolar e dar zoom só
//! reposiciona/escala a textura — nenhum render novo por quadro.
//!
//! Fallback honesto: se a textura não puder ser criada (dimensões
//! inválidas) ou se `BIGPDFVIEW_NO_TEXTURE=1` estiver no ambiente, a
//! página fica como superfície Cairo e o desenho usa o caminho
//! antigo, sem erro para o usuário.

use std::sync::OnceLock;

use gtk4::cairo::{Format, ImageSurface};
use gtk4::gdk;
use gtk4::graphene;
use gtk4::prelude::*;

use crate::engine::RenderedPage;
use crate::viewer_state::RenderKey;

/// Teto da escala de renderização: zoom máximo (4×) na resolução de
/// um monitor de escala 2. O teto de memória por página do motor
/// continua valendo por cima disto.
pub(crate) const MAX_RENDER_SCALE: f64 = 8.0;

/// Escala do monitor quantizada para cima em passos de 1/8:
/// renderizar um pouco maior que o necessário é barato; renderizar
/// menor borra a página. 1,0 (monitor de produto) continua 1,0.
pub(crate) fn quantize_device_scale(scale_factor: f64) -> f64 {
    if !scale_factor.is_finite() || scale_factor <= 1.0 {
        return 1.0;
    }
    ((scale_factor * 8.0).ceil() / 8.0).min(3.0)
}

/// Escala em que a página é renderizada: zoom da pessoa vezes a
/// resolução do monitor, sem passar do teto.
pub(crate) fn render_scale_for(zoom: f64, device_scale: f64) -> f64 {
    let zoom = if zoom.is_finite() { zoom } else { 1.0 };
    (zoom * quantize_device_scale(device_scale)).clamp(0.1, MAX_RENDER_SCALE)
}

fn texture_disabled_by_environment() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED
        .get_or_init(|| std::env::var_os("BIGPDFVIEW_NO_TEXTURE").is_some_and(|value| value != "0"))
}

#[derive(Clone)]
enum PageImage {
    Texture(gdk::MemoryTexture),
    Surface(ImageSurface),
}

/// Uma página no cache: imagem (textura ou superfície), tamanho
/// lógico de destino e as escalas que a produziram. Clonar é barato
/// (referências), como a superfície Cairo era antes.
#[derive(Clone)]
pub(crate) struct CachedPage {
    image: PageImage,
    logical_width: i32,
    logical_height: i32,
    /// Zoom em que foi renderizada: a prévia de zoom escala o
    /// tamanho lógico pela razão zoom novo / este zoom.
    zoom: f64,
    bytes: usize,
    /// Identidade da página: a textura apresentada continua
    /// pintando mesmo se o cache despejar/recusar a entrada
    /// (zoom máximo enche o cache com as vizinhas e a atual
    /// caía fora — página branca sem voltar).
    path: std::path::PathBuf,
    page_index: i32,
    rotation: i32,
}

impl CachedPage {
    /// Vira textura (ou superfície, no fallback) consumindo os
    /// pixels do render que veio do serviço Poppler.
    pub(crate) fn from_rendered(page: &mut RenderedPage) -> Result<Self, String> {
        let logical_width = (page.page_width_points * page.zoom).round().max(1.0) as i32;
        let logical_height = (page.page_height_points * page.zoom).round().max(1.0) as i32;
        let bytes = (page.stride.max(0) as usize).saturating_mul(page.height.max(0) as usize);
        let pixels = std::mem::take(&mut page.pixels);
        let image = if texture_disabled_by_environment()
            || page.width <= 0
            || page.height <= 0
            || page.stride < page.width.saturating_mul(4)
        {
            PageImage::Surface(
                ImageSurface::create_for_data(
                    pixels,
                    Format::ARgb32,
                    page.width,
                    page.height,
                    page.stride,
                )
                .map_err(|error| error.to_string())?,
            )
        } else {
            let bytes = gtk4::glib::Bytes::from_owned(pixels);
            PageImage::Texture(gdk::MemoryTexture::new(
                page.width,
                page.height,
                gdk::MemoryFormat::B8g8r8a8Premultiplied,
                &bytes,
                page.stride as usize,
            ))
        };
        Ok(Self {
            image,
            logical_width,
            logical_height,
            zoom: page.zoom,
            bytes,
            path: page.path.clone(),
            page_index: page.page_index,
            rotation: page.rotation,
        })
    }

    pub(crate) fn logical_width(&self) -> i32 {
        self.logical_width
    }

    pub(crate) fn logical_height(&self) -> i32 {
        self.logical_height
    }

    pub(crate) fn zoom(&self) -> f64 {
        self.zoom
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Esta textura é da página pedida (documento, página e
    /// rotação)? O zoom pode ser outro: ela entra escalada.
    pub(crate) fn is_page(&self, path: &std::path::Path, page_index: i32, rotation: i32) -> bool {
        self.path == path && self.page_index == page_index && self.rotation == rotation
    }

    #[cfg(test)]
    pub(crate) fn is_texture(&self) -> bool {
        matches!(self.image, PageImage::Texture(_))
    }

    /// Desenha a página no retângulo lógico dado (origem já
    /// alinhada ao pixel por quem chama). Na prévia de zoom o
    /// retângulo é maior/menor que o tamanho lógico original e a
    /// placa de vídeo escala a textura na hora, sem render novo.
    pub(crate) fn append_to(&self, snapshot: &gtk4::Snapshot, rect: &graphene::Rect) {
        match &self.image {
            PageImage::Texture(texture) => snapshot.append_texture(texture, rect),
            PageImage::Surface(surface) => {
                let context = snapshot.append_cairo(rect);
                let scale_x = f64::from(rect.width()) / f64::from(surface.width().max(1));
                let scale_y = f64::from(rect.height()) / f64::from(surface.height().max(1));
                context.translate(f64::from(rect.x()), f64::from(rect.y()));
                context.scale(scale_x, scale_y);
                if context.set_source_surface(surface, 0.0, 0.0).is_ok() {
                    let _ = context.paint();
                }
            }
        }
    }
}

/// Prévia de zoom: entre as páginas já no cache, a melhor para
/// mostrar escalada enquanto o render no zoom novo não chega.
/// Mesma página/rotação/documento; prefere a menor resolução que
/// ainda cobre o alvo (nítida sem desperdício), senão a maior
/// abaixo dele. `None` = nada para mostrar (placeholder).
pub(crate) fn preview_key<'a>(
    candidates: impl Iterator<Item = &'a RenderKey>,
    path: &std::path::Path,
    page_index: i32,
    rotation: i32,
    target_render_scale: f64,
) -> Option<RenderKey> {
    let mut best_covering: Option<(f64, &RenderKey)> = None;
    let mut best_below: Option<(f64, &RenderKey)> = None;
    for key in candidates {
        if key.path != path || key.page_index != page_index || key.rotation != rotation {
            continue;
        }
        let render_scale = key.scale() * key.device_scale();
        if render_scale >= target_render_scale {
            if best_covering.is_none_or(|(best, _)| render_scale < best) {
                best_covering = Some((render_scale, key));
            }
        } else if best_below.is_none_or(|(best, _)| render_scale > best) {
            best_below = Some((render_scale, key));
        }
    }
    best_covering.or(best_below).map(|(_, key)| key.clone())
}

#[cfg(test)]
mod tests {
    use super::{
        preview_key, quantize_device_scale, render_scale_for, CachedPage, MAX_RENDER_SCALE,
    };
    use crate::cache::{LruCache, MemoryBudget};
    use crate::engine::RenderedPage;
    use crate::viewer_state::RenderKey;
    use std::path::PathBuf;

    fn rendered(zoom: f64, device_scale: f64) -> RenderedPage {
        let scale = zoom * device_scale;
        let width = (612.0 * scale).ceil() as i32;
        let height = (792.0 * scale).ceil() as i32;
        RenderedPage {
            generation: 1,
            path: PathBuf::from("/tmp/doc.pdf"),
            scale,
            zoom,
            device_scale,
            rotation: 0,
            prefetch: false,
            page_index: 0,
            page_count: 1,
            page_width_points: 612.0,
            page_height_points: 792.0,
            width,
            height,
            stride: width * 4,
            pixels: vec![255; (width * height * 4) as usize],
        }
    }

    #[test]
    fn cached_page_is_a_texture_with_logical_size_at_the_zoom() {
        // Monitor de escala 2: pixels em dobro, tamanho lógico o
        // do zoom — a textura desenha 1:1 nos pixels do monitor.
        let mut page = rendered(1.0, 2.0);
        let image = CachedPage::from_rendered(&mut page).expect("textura");
        assert!(image.is_texture());
        assert_eq!(image.logical_width(), 612);
        assert_eq!(image.logical_height(), 792);
        assert_eq!(image.zoom(), 1.0);
        assert_eq!(image.bytes(), 1224 * 1584 * 4);
    }

    #[test]
    fn presented_texture_knows_its_page_for_the_paint_fallback() {
        // A reserva da pintura só usa a textura apresentada se
        // ela for desta página: documento, página e rotação
        // conferem; o zoom pode ser outro (entra escalada).
        let mut page = rendered(4.0, 1.0);
        let image = CachedPage::from_rendered(&mut page).expect("textura");
        assert!(image.is_page(std::path::Path::new("/tmp/doc.pdf"), 0, 0));
        assert!(!image.is_page(std::path::Path::new("/tmp/doc.pdf"), 1, 0));
        assert!(!image.is_page(std::path::Path::new("/tmp/doc.pdf"), 0, 90));
        assert!(!image.is_page(std::path::Path::new("/tmp/outro.pdf"), 0, 0));
    }

    #[test]
    fn textures_share_the_global_memory_budget_and_evict_lru() {
        // Duas abas, orçamento somado pequeno: a textura da segunda
        // despeja a menos usada da primeira aba não — recusa sem
        // estourar o teto; fechar (clear) devolve o espaço.
        let budget = MemoryBudget::new(3_000_000);
        let mut first: LruCache<RenderKey, CachedPage> =
            LruCache::with_budget(10_000_000, budget.clone());
        let mut second: LruCache<RenderKey, CachedPage> =
            LruCache::with_budget(10_000_000, budget.clone());
        let path = PathBuf::from("/tmp/doc.pdf");
        let mut page = rendered(0.5, 1.0);
        let image = CachedPage::from_rendered(&mut page).expect("textura");
        let bytes = image.bytes(); // 306×396×4 ≈ 0,48 MB
        first.insert(
            RenderKey::with_device(path.clone(), 0, 0.5, 0, 1.0),
            image.clone(),
            bytes,
        );
        for index in 1..7 {
            second.insert(
                RenderKey::with_device(path.clone(), index, 0.5, 0, 1.0),
                image.clone(),
                bytes,
            );
        }
        // Teto somado respeitado: nem tudo coube.
        assert!(first.bytes_used() + second.bytes_used() <= 3_000_000);
        assert!(second.bytes_used() < 6 * bytes);
        first.clear();
        assert_eq!(first.bytes_used(), 0);
        second.insert(RenderKey::with_device(path, 99, 0.5, 0, 1.0), image, bytes);
        assert!(second.bytes_used() > 0);
    }

    #[test]
    fn device_scale_quantizes_up_in_eighths_and_never_below_one() {
        assert_eq!(quantize_device_scale(1.0), 1.0);
        assert_eq!(quantize_device_scale(0.5), 1.0);
        assert_eq!(quantize_device_scale(f64::NAN), 1.0);
        assert_eq!(quantize_device_scale(1.25), 1.25);
        // 4/3 (escala fracionária comum) sobe para 1,375: nítido,
        // sem renderizar o dobro.
        assert_eq!(quantize_device_scale(4.0 / 3.0), 1.375);
        assert_eq!(quantize_device_scale(1.5), 1.5);
        assert_eq!(quantize_device_scale(2.0), 2.0);
        assert_eq!(quantize_device_scale(9.0), 3.0);
    }

    #[test]
    fn render_scale_is_zoom_times_monitor_resolution_within_the_cap() {
        assert_eq!(render_scale_for(1.0, 1.0), 1.0);
        assert_eq!(render_scale_for(1.5, 2.0), 3.0);
        assert_eq!(render_scale_for(4.0, 2.0), MAX_RENDER_SCALE);
        assert_eq!(render_scale_for(4.0, 3.0), MAX_RENDER_SCALE);
        assert_eq!(render_scale_for(f64::NAN, 1.0), 1.0);
    }

    #[test]
    fn preview_picks_the_sharpest_cached_page_for_the_same_page() {
        let path = PathBuf::from("/tmp/doc.pdf");
        let keys = [
            RenderKey::with_device(path.clone(), 3, 0.5, 0, 1.0),
            RenderKey::with_device(path.clone(), 3, 1.0, 0, 1.0),
            RenderKey::with_device(path.clone(), 3, 2.0, 0, 1.0),
            // Outra página, outra rotação e outro documento não servem.
            RenderKey::with_device(path.clone(), 4, 1.5, 0, 1.0),
            RenderKey::with_device(path.clone(), 3, 1.5, 90, 1.0),
            RenderKey::with_device(PathBuf::from("/tmp/outro.pdf"), 3, 1.5, 0, 1.0),
        ];
        // Alvo 1,5: a de 2,0 cobre sem desperdiçar a maior.
        let picked = preview_key(keys.iter(), &path, 3, 0, 1.5).expect("prévia");
        assert_eq!(picked.scale(), 2.0);
        // Alvo acima de todas: a maior abaixo dele.
        let picked = preview_key(keys.iter(), &path, 3, 0, 3.0).expect("prévia");
        assert_eq!(picked.scale(), 2.0);
        // Alvo pequeno: a menor que cobre.
        let picked = preview_key(keys.iter(), &path, 3, 0, 0.4).expect("prévia");
        assert_eq!(picked.scale(), 0.5);
        // Página sem nada no cache: sem prévia.
        assert!(preview_key(keys.iter(), &path, 9, 0, 1.0).is_none());
    }

    #[test]
    fn texture_key_distinguishes_monitor_resolution() {
        let path = PathBuf::from("/tmp/doc.pdf");
        let plain = RenderKey::with_device(path.clone(), 0, 1.0, 0, 1.0);
        let retina = RenderKey::with_device(path, 0, 1.0, 0, 2.0);
        assert_ne!(plain, retina);
        assert_eq!(retina.device_scale(), 2.0);
    }
}
