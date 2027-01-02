//! Pintura da página por textura: monta o `snapshot` do widget
//! com `append_texture` (placa de vídeo compõe; rolar não repinta
//! a página), sombra/borda/destaque de busca como retângulos por
//! cima da textura, sem overdraw de fundo branco sob página opaca.
//!
//! Página companheira (duas páginas) e modo contínuo usam o mesmo
//! caminho. Sem a textura exata do zoom atual, a melhor já
//! renderizada da mesma página entra escalada como prévia — é o
//! que mantém o zoom sem piscar nem pular enquanto o render novo
//! não chega pelo serviço.

use std::path::Path;

use gtk4::gdk;
use gtk4::graphene;
use gtk4::prelude::*;
use gtk4::Snapshot;

use crate::app::ViewerController;
use crate::i18n::tr;
use crate::layout::{rotated_size, search_highlight_rects, snap_pixel};
use crate::page_texture::{preview_key, render_scale_for, CachedPage};
use crate::viewer_state::{LayoutMode, RenderKey};

fn rect(x: f64, y: f64, width: f64, height: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, width as f32, height as f32)
}

fn fill(snapshot: &Snapshot, color: gdk::RGBA, x: f64, y: f64, width: f64, height: f64) {
    if width > 0.0 && height > 0.0 {
        snapshot.append_color(&color, &rect(x, y, width, height));
    }
}

/// Borda fina da página: quatro retângulos, sem Cairo.
fn border(snapshot: &Snapshot, x: f64, y: f64, width: f64, height: f64) {
    let color = gdk::RGBA::new(0.0, 0.0, 0.0, 0.20);
    fill(snapshot, color, x, y, width, 1.0);
    fill(snapshot, color, x, y + height - 1.0, width, 1.0);
    fill(snapshot, color, x, y, 1.0, height);
    fill(snapshot, color, x + width - 1.0, y, 1.0, height);
}

fn highlights(
    snapshot: &Snapshot,
    controller: &ViewerController,
    page_index: i32,
    dest: (f64, f64, f64, f64),
) {
    let rects = {
        let state = controller.runtime.state.borrow();
        if state.search_highlights.is_empty() {
            return;
        }
        let highlight_page = state
            .search_results
            .get(state.search_global_index)
            .map(|entry| entry.page_index);
        if highlight_page != Some(page_index) {
            return;
        }
        state.search_highlights.clone()
    };
    // Tamanho na orientação do PDF e rotação do usuário: girar
    // pelo botão gira o destaque junto com a palavra.
    let Some(page_size) = unrotated_page_size(controller, page_index) else {
        return;
    };
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    let (rotated_width, _) = rotated_size(page_size.0, page_size.1, rotation);
    let scale = dest.2 / rotated_width.max(1.0);
    let color = gdk::RGBA::new(1.0, 0.9, 0.1, 0.45);
    for (left, top, width, height) in
        search_highlight_rects(page_size, rotation, mirrored, scale, &rects)
    {
        fill(snapshot, color, dest.0 + left, dest.1 + top, width, height);
    }
}

/// Textura exata do zoom de exibição, ou a melhor prévia da mesma
/// página já no cache (escalada na tela). Peek: pintar não renova
/// recência nem conta como uso a cada quadro.
fn page_image(
    controller: &ViewerController,
    path: &Path,
    page_index: i32,
    display_scale: f64,
    rotation: i32,
) -> Option<CachedPage> {
    let device_scale = controller.device_scale();
    let key = RenderKey::with_device(
        path.to_path_buf(),
        page_index,
        display_scale,
        rotation,
        device_scale,
    );
    let cache = controller.runtime.cache.borrow();
    if let Some(image) = cache.peek(&key) {
        return Some(image.clone());
    }
    let target = render_scale_for(display_scale, device_scale);
    if let Some(preview) = preview_key(cache.keys(), path, page_index, rotation, target) {
        if let Some(image) = cache.peek(&preview) {
            return Some(image.clone());
        }
    }
    drop(cache);
    // Reserva: a textura já apresentada desta página. No zoom
    // máximo cada página tem dezenas de MiB e a pré-busca das
    // vizinhas despeja a atual do cache (ou a inserção dela é
    // recusada pelo teto somado) — sem esta reserva a página
    // ficava branca e nada pedia o conteúdo de volta.
    controller
        .runtime
        .page_image
        .borrow()
        .as_ref()
        .filter(|image| image.is_page(path, page_index, rotation))
        .cloned()
}

/// Desenha uma página no retângulo de destino: textura (exata ou
/// prévia escalada), placeholder branco só sem textura nenhuma.
fn draw_page(
    snapshot: &Snapshot,
    controller: &ViewerController,
    path: &Path,
    page_index: i32,
    dest: (f64, f64, f64, f64),
) -> bool {
    let display_scale = controller.display_scale();
    let rotation = controller.runtime.state.borrow().rotation;
    let (x, y, width, height) = dest;
    // Sombra da folha em todos os modos (contínuo, página única
    // e duas páginas): mesma folha, mesmo acabamento.
    fill(
        snapshot,
        gdk::RGBA::new(0.0, 0.0, 0.0, 0.12),
        x + 4.0,
        y + 6.0,
        width,
        height,
    );
    let image = page_image(controller, path, page_index, display_scale, rotation);
    let mirrored = controller.runtime.state.borrow().mirrored;
    match &image {
        // Espelho é só vista: inverte a textura na pintura; o
        // render, o cache e a impressão seguem originais.
        // Destaques/seleção ficam fora da inversão — as
        // coordenadas deles já vêm transformadas.
        Some(image) if mirrored => {
            snapshot.save();
            snapshot.translate(&graphene::Point::new((x + width) as f32, y as f32));
            snapshot.scale(-1.0, 1.0);
            image.append_to(snapshot, &rect(0.0, 0.0, width, height));
            snapshot.restore();
        }
        Some(image) => image.append_to(snapshot, &rect(x, y, width, height)),
        None => fill(
            snapshot,
            gdk::RGBA::new(1.0, 1.0, 1.0, 1.0),
            x,
            y,
            width,
            height,
        ),
    }
    border(snapshot, x, y, width, height);
    highlights(snapshot, controller, page_index, dest);
    selection_and_link(snapshot, controller, path, page_index, dest);
    image.is_some()
}

/// Tamanho da página sem rotação em pontos: da tabela de
/// tamanhos, ou derivado das dimensões giradas conhecidas.
pub(crate) fn unrotated_page_size(
    controller: &ViewerController,
    page_index: i32,
) -> Option<(f64, f64)> {
    let state = controller.runtime.state.borrow();
    if let Some((width, height)) = state.page_sizes.get(page_index.max(0) as usize) {
        return Some((*width, *height));
    }
    if state.page_width_points > 0.0 && state.page_height_points > 0.0 {
        return Some(match state.rotation.rem_euclid(360) {
            90 | 270 => (state.page_height_points, state.page_width_points),
            _ => (state.page_width_points, state.page_height_points),
        });
    }
    None
}

/// Destaque da seleção de texto e do link sob o mouse, sobre a
/// textura. Retângulos em pontos sem rotação viram pixels do
/// retângulo de destino, com a rotação de exibição aplicada.
fn selection_and_link(
    snapshot: &Snapshot,
    controller: &ViewerController,
    path: &Path,
    page_index: i32,
    dest: (f64, f64, f64, f64),
) {
    let Some((page_width, page_height)) = unrotated_page_size(controller, page_index) else {
        return;
    };
    let (rotation, mirrored) = {
        let state = controller.runtime.state.borrow();
        (state.rotation, state.mirrored)
    };
    let (rotated_width, _) = crate::layout::rotated_size(page_width, page_height, rotation);
    let scale = dest.2 / rotated_width.max(1.0);
    let paint_rect = |rect: crate::page_ops::PageRect, color: gdk::RGBA| {
        let displayed = crate::selection::page_rect_to_displayed(
            rect,
            page_width,
            page_height,
            rotation,
            mirrored,
        );
        fill(
            snapshot,
            color,
            dest.0 + displayed.0 * scale,
            dest.1 + displayed.1 * scale,
            displayed.2 * scale,
            displayed.3 * scale,
        );
    };
    let daily = controller.runtime.daily.borrow();
    // Marcas de texto só na tela, sob a seleção: acompanham
    // zoom/rotação/espelho/modo pela mesma transformação.
    if daily.highlights_path.as_deref() == Some(path) {
        for mark in daily
            .highlights
            .iter()
            .filter(|mark| mark.page_index == page_index)
        {
            let (r, g, b, a) = mark.color.rgba();
            paint_rect(mark.rect, gdk::RGBA::new(r, g, b, a));
        }
    }
    // Balões de anotação só no programa, sobre as marcas:
    // tamanho fixo de tela, rabo no ponto anotado, acompanhando
    // zoom/rotação/espelho/modo pela mesma transformação.
    if daily.notes_path.as_deref() == Some(path) {
        for note in daily
            .notes
            .iter()
            .filter(|note| note.page_index == page_index)
        {
            let displayed = crate::selection::page_rect_to_displayed(
                (note.x, note.y, 0.0, 0.0),
                page_width,
                page_height,
                rotation,
                mirrored,
            );
            let anchor = (dest.0 + displayed.0 * scale, dest.1 + displayed.1 * scale);
            let (bx, by, bw, bh) = crate::note::balloon_rect(anchor);
            let bounds = rect(bx - 4.0, by - 4.0, bw + 8.0, bh + 12.0);
            let context = snapshot.append_cairo(&bounds);
            // Cairo do snapshot usa as coordenadas dele; o
            // retângulo só recorta.
            // Rabo até o ponto anotado.
            context.set_source_rgba(0.98, 0.80, 0.20, 1.0);
            context.move_to(bx + 3.0, by + bh - 2.0);
            context.line_to(anchor.0, anchor.1);
            context.line_to(bx + 11.0, by + bh - 2.0);
            context.close_path();
            let _ = context.fill();
            // Corpo arredondado amarelo com borda escura.
            let radius = 6.0;
            context.new_sub_path();
            context.arc(
                bx + bw - radius,
                by + radius,
                radius,
                -std::f64::consts::FRAC_PI_2,
                0.0,
            );
            context.arc(
                bx + bw - radius,
                by + bh - radius,
                radius,
                0.0,
                std::f64::consts::FRAC_PI_2,
            );
            context.arc(
                bx + radius,
                by + bh - radius,
                radius,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            );
            context.arc(
                bx + radius,
                by + radius,
                radius,
                std::f64::consts::PI,
                1.5 * std::f64::consts::PI,
            );
            context.close_path();
            context.set_source_rgba(1.0, 0.87, 0.30, 1.0);
            let _ = context.fill_preserve();
            context.set_source_rgba(0.35, 0.28, 0.05, 0.9);
            context.set_line_width(1.2);
            let _ = context.stroke();
            // Linhinhas do texto dentro do balão.
            context.set_source_rgba(0.35, 0.28, 0.05, 0.85);
            context.set_line_width(1.6);
            for (index, line_width) in [14.0, 10.0].iter().enumerate() {
                let y = by + 7.0 + index as f64 * 6.0;
                context.move_to(bx + 5.0, y);
                context.line_to(bx + 5.0 + line_width, y);
                let _ = context.stroke();
            }
        }
    }
    // Pincelada em andamento não pinta a seleção interna: ela
    // é só o trecho arrastado, e o retângulo bruto dela virava
    // uma área de seleção sobre a página. Quem aparece é só a
    // marca, aplicada em tempo real conforme o texto chega
    // (na borracha, a marca sumindo). Fora do pincel, a
    // seleção normal pinta como sempre.
    if daily.brush_stroke.is_none() && daily.selection_path.as_deref() == Some(path) {
        if let Some(selection) = &daily.selection {
            let color = gdk::RGBA::new(0.20, 0.45, 0.95, 0.35);
            for rect in selection.highlight_rects_for(page_index, (page_width, page_height)) {
                paint_rect(rect, color);
            }
        }
    }
    if let Some((region_page, start, end)) = daily.region_drag {
        if region_page == page_index {
            paint_rect(
                (
                    start.0.min(end.0),
                    start.1.min(end.1),
                    (end.0 - start.0).abs(),
                    (end.1 - start.1).abs(),
                ),
                gdk::RGBA::new(0.20, 0.45, 0.95, 0.25),
            );
        }
    }
    if let Some((hover_page, rect)) = daily.hover_link {
        if hover_page == page_index {
            paint_rect(rect, gdk::RGBA::new(0.20, 0.45, 0.95, 0.18));
        }
    }
}

/// Retângulo lógico onde uma página é desenhada no canvas
/// (pixels), nos três modos — a mesma conta da pintura, para o
/// clique/arrasto acertar exatamente o que a pessoa vê.
/// `None` quando a página não está na tela neste modo.
pub(crate) fn page_dest_rect(
    controller: &ViewerController,
    page_index: i32,
    canvas_width: i32,
    canvas_height: i32,
) -> Option<(f64, f64, f64, f64)> {
    let display_scale = controller.display_scale();
    let layout_mode = controller.runtime.state.borrow().layout_mode;
    match layout_mode {
        LayoutMode::Continuous => {
            let page_count = controller.runtime.state.borrow().page_count;
            if page_index < 0 || page_index >= page_count {
                return None;
            }
            Some(
                controller
                    .continuous_geometry(display_scale)
                    .page_rect(page_index, canvas_width),
            )
        }
        _ => {
            let pages = {
                let state = controller.runtime.state.borrow();
                match state.layout_mode {
                    LayoutMode::TwoPage => state.two_page_layout_pages(),
                    _ => vec![state.page_index],
                }
            };
            let position = pages.iter().position(|page| *page == page_index)?;
            let rotation = controller.runtime.state.borrow().rotation;
            let sizes: Vec<(f64, f64)> = pages
                .iter()
                .map(|page| logical_size(controller, *page, display_scale, rotation))
                .collect::<Option<Vec<_>>>()?;
            let gutter = if layout_mode == LayoutMode::TwoPage && pages.len() > 1 {
                24.0
            } else {
                0.0
            };
            let total_width: f64 = sizes.iter().map(|(width, _)| *width).sum::<f64>()
                + gutter * (pages.len() - 1) as f64;
            let mut x = snap_pixel((f64::from(canvas_width) - total_width) / 2.0);
            for (index, (page_width, page_height)) in sizes.iter().enumerate() {
                if index == position {
                    let y = snap_pixel((f64::from(canvas_height) - page_height) / 2.0);
                    return Some((x, y, *page_width, *page_height));
                }
                x += page_width + gutter;
            }
            None
        }
    }
}

fn placeholder_text(snapshot: &Snapshot, width: i32, height: i32, text: &str) {
    let bounds = rect(0.0, 0.0, f64::from(width), f64::from(height));
    let context = snapshot.append_cairo(&bounds);
    context.set_source_rgb(0.78, 0.79, 0.80);
    context.select_font_face(
        "Sans",
        gtk4::cairo::FontSlant::Normal,
        gtk4::cairo::FontWeight::Normal,
    );
    context.set_font_size(16.0);
    context.move_to(24.0, 40.0);
    let _ = context.show_text(text);
}

/// Tamanho lógico de destino de uma página neste zoom: da
/// tabela de tamanhos, das dimensões conhecidas ou da textura
/// atual escalada. Sem nenhum dos três (primeira página ainda
/// carregando), `None`: desenhar uma folha estimada a 100%
/// para depois encolher no layout era o pulo relatado.
fn logical_size(
    controller: &ViewerController,
    page_index: i32,
    display_scale: f64,
    rotation: i32,
) -> Option<(f64, f64)> {
    let state = controller.runtime.state.borrow();
    if let Some((width, height)) = state.page_sizes.get(page_index.max(0) as usize) {
        let (width, height) = rotated_size(*width, *height, rotation);
        return Some((
            snap_pixel((width * display_scale).max(1.0)),
            snap_pixel((height * display_scale).max(1.0)),
        ));
    }
    if state.page_width_points > 0.0 && state.page_height_points > 0.0 {
        return Some((
            snap_pixel((state.page_width_points * display_scale).max(1.0)),
            snap_pixel((state.page_height_points * display_scale).max(1.0)),
        ));
    }
    drop(state);
    controller
        .runtime
        .page_image
        .borrow()
        .as_ref()
        .map(|image| {
            let ratio = display_scale / image.zoom().max(0.1);
            (
                snap_pixel((f64::from(image.logical_width()) * ratio).max(1.0)),
                snap_pixel((f64::from(image.logical_height()) * ratio).max(1.0)),
            )
        })
}

fn paint_continuous(
    snapshot: &Snapshot,
    controller: &ViewerController,
    width: i32,
    height: i32,
    path: &Path,
    display_scale: f64,
) {
    let page_count = controller.runtime.state.borrow().page_count.max(0);
    if page_count <= 0 {
        placeholder_text(snapshot, width, height, &tr("Loading document…"));
        return;
    }
    // Geometria em cache: nenhum recálculo por quadro.
    let geometry = controller.continuous_geometry(display_scale);
    let adjustment = controller.widgets.scrolled.vadjustment();
    let Some((first, last)) = geometry.visible_range(adjustment.value(), adjustment.page_size())
    else {
        return;
    };
    let start = (first - 1).clamp(0, page_count - 1);
    let end = (last + 1).clamp(0, page_count - 1);
    for page_index in start..=end {
        let dest = geometry.page_rect(page_index, width);
        draw_page(snapshot, controller, path, page_index, dest);
    }
}

fn paint_single_or_two(
    snapshot: &Snapshot,
    controller: &ViewerController,
    width: i32,
    height: i32,
    path: &Path,
    display_scale: f64,
) {
    let (layout_mode, pages) = {
        let state = controller.runtime.state.borrow();
        let pages = match state.layout_mode {
            LayoutMode::TwoPage => state.two_page_layout_pages(),
            _ => vec![state.page_index],
        };
        (state.layout_mode, pages)
    };
    if pages.is_empty() {
        placeholder_text(snapshot, width, height, &tr("Loading document…"));
        return;
    }
    let rotation = controller.runtime.state.borrow().rotation;
    let sizes: Vec<(f64, f64)> = pages
        .iter()
        .map(|page| logical_size(controller, *page, display_scale, rotation))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    if sizes.is_empty() {
        // Tamanho ainda desconhecido: só o aviso de carga,
        // nenhuma folha estimada para encolher depois.
        placeholder_text(snapshot, width, height, &tr("Loading document…"));
        return;
    }
    let gutter = if layout_mode == LayoutMode::TwoPage && pages.len() > 1 {
        24.0
    } else {
        0.0
    };
    let total_width: f64 =
        sizes.iter().map(|(width, _)| *width).sum::<f64>() + gutter * (pages.len() - 1) as f64;
    let mut x = snap_pixel((f64::from(width) - total_width) / 2.0);
    let mut any_image = false;
    for (page_index, (page_width, page_height)) in pages.iter().zip(sizes) {
        let y = snap_pixel((f64::from(height) - page_height) / 2.0);
        any_image |= draw_page(
            snapshot,
            controller,
            path,
            *page_index,
            (x, y, page_width, page_height),
        );
        x += page_width + gutter;
    }
    if !any_image {
        placeholder_text(snapshot, width, height, &tr("Loading document…"));
    }
}

/// Rede final contra página branca: página atual sem textura
/// nenhuma, sem render a caminho e sem gesto de zoom pendente
/// repede o conteúdo uma vez por vista. Render descartado,
/// despejado ou recusado pelo teto não deixa a página branca
/// para sempre esperando um toque da pessoa.
fn retry_white_page(controller: &ViewerController, path: &Path) {
    let (page_index, scale, rotation, busy) = {
        let state = controller.runtime.state.borrow();
        (
            state.page_index,
            state.scale,
            state.rotation,
            state.request_started.is_some()
                || controller.runtime.zoom_pending_target.borrow().is_some(),
        )
    };
    if busy || page_image(controller, path, page_index, scale, rotation).is_some() {
        return;
    }
    let key = (
        path.to_path_buf(),
        page_index,
        (scale * 1000.0).round() as i64,
        rotation,
    );
    if controller.runtime.white_page_retry.borrow().as_ref() == Some(&key) {
        return;
    }
    *controller.runtime.white_page_retry.borrow_mut() = Some(key);
    let weak = controller.runtime.weak_self.borrow().clone();
    let path = path.to_path_buf();
    gtk4::glib::idle_add_local_once(move || {
        if let Some(controller) = weak.upgrade() {
            let still_white = {
                let state = controller.runtime.state.borrow();
                state.path.as_ref() == Some(&path)
                    && state.page_index == page_index
                    && state.rotation == rotation
                    && state.request_started.is_none()
            };
            if still_white {
                controller.request_render(path, page_index, scale, rotation);
            }
        }
    });
}

/// Pintura completa do widget da página.
pub(crate) fn paint(controller: &ViewerController, snapshot: &Snapshot, width: i32, height: i32) {
    let (path, layout_mode) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.layout_mode)
    };
    let background = if path.is_some() {
        gdk::RGBA::new(0.50, 0.50, 0.50, 1.0)
    } else {
        gdk::RGBA::new(0.16, 0.17, 0.18, 1.0)
    };
    fill(
        snapshot,
        background,
        0.0,
        0.0,
        f64::from(width),
        f64::from(height),
    );
    let Some(path) = path else {
        placeholder_text(snapshot, width, height, &tr("Open a PDF to start reading"));
        return;
    };
    let display_scale = controller.display_scale();
    match layout_mode {
        LayoutMode::Continuous => {
            paint_continuous(snapshot, controller, width, height, &path, display_scale)
        }
        _ => paint_single_or_two(snapshot, controller, width, height, &path, display_scale),
    }
    retry_white_page(controller, &path);
}
