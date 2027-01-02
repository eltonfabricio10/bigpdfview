use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gtk4::prelude::*;

use crate::app::{CachedPageMetadata, ViewerController};
use crate::engine::{RenderResult, RenderedPage};
use crate::layout::continuous_content_height;
use crate::page_texture::CachedPage;
use crate::viewer_state::apply_render_request;
use crate::viewer_state::LayoutMode;

/// Tamanho lógico (pixels de tela) da página atual no zoom de
/// exibição: da tabela de tamanhos, dos pontos conhecidos ou da
/// textura atual escalada (prévia de zoom). `None` sem documento.
fn current_logical_size(controller: &ViewerController) -> Option<(i32, i32)> {
    let display_scale = controller.display_scale();
    let state = controller.runtime.state.borrow();
    if let Some((width, height)) = state.page_sizes.get(state.page_index.max(0) as usize) {
        let (width, height) = crate::layout::rotated_size(*width, *height, state.rotation);
        return Some((
            (width * display_scale).round().max(1.0) as i32,
            (height * display_scale).round().max(1.0) as i32,
        ));
    }
    if state.page_width_points > 0.0 && state.page_height_points > 0.0 {
        return Some((
            (state.page_width_points * display_scale).round().max(1.0) as i32,
            (state.page_height_points * display_scale).round().max(1.0) as i32,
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
                (f64::from(image.logical_width()) * ratio).round().max(1.0) as i32,
                (f64::from(image.logical_height()) * ratio).round().max(1.0) as i32,
            )
        })
}

pub(crate) fn update_canvas_size(controller: &ViewerController) {
    let (layout_mode, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.layout_mode, state.page_count)
    };
    let Some((logical_width, logical_height)) = current_logical_size(controller) else {
        return;
    };

    // How many pages the draw function actually lays out side by side.
    // A lone last page in two-page mode (odd page count) is a single
    // page: giving it a double-wide canvas would center it in the wide
    // canvas and leave empty space on the left of the viewport.
    let displayed_pages = {
        let state = controller.runtime.state.borrow();
        if layout_mode == LayoutMode::TwoPage {
            state.two_page_layout_pages().len()
        } else {
            1
        }
    };

    let (content_width, content_height) = if layout_mode == LayoutMode::Continuous {
        // Geometria em cache (alturas por página, M1): a altura do
        // canvas não é recalculada a cada quadro/rolagem.
        let height = if page_count > 0 {
            controller
                .continuous_geometry(controller.display_scale())
                .content_height()
        } else {
            continuous_content_height(logical_height, page_count)
        };
        (logical_width.saturating_add(96), height)
    } else if layout_mode == LayoutMode::TwoPage && displayed_pages > 1 {
        (
            logical_width.saturating_mul(2).saturating_add(64),
            logical_height.saturating_add(32),
        )
    } else {
        (
            logical_width.saturating_add(32),
            logical_height.saturating_add(32),
        )
    };
    if controller.widgets.area.content_width() != content_width {
        controller.widgets.area.set_content_width(content_width);
    }
    if controller.widgets.area.content_height() != content_height {
        controller.widgets.area.set_content_height(content_height);
    }
    // The new height only reaches the scrollbar's adjustment on the next
    // frame, but callers position the scroll right now (layout switch,
    // fit, navigation). Sync the adjustment's upper here so a set_value
    // for the current page is not clamped to the old canvas height — a
    // clamped value made the scroll handler read it as "the user scrolled
    // to page 1" and reset the current page.
    let adjustment = controller.widgets.scrolled.vadjustment();
    if adjustment.upper() != f64::from(content_height) {
        adjustment.set_upper(f64::from(content_height));
    }
    // Idem na horizontal: sem sincronizar, ancorar o zoom da roda
    // prendia no limite velho e a volta derivava (pulo lateral).
    let hadjustment = controller.widgets.scrolled.hadjustment();
    if hadjustment.upper() != f64::from(content_width) {
        hadjustment.set_upper(f64::from(content_width));
    }
}

/// Requests a page that is on screen next to the current one
/// (two-page or the continuous visible range) through the
/// poppler's priority companion queue. Cached pages are skipped
/// without touching cache recency.
pub(crate) fn request_companion_render(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    scale: f64,
    rotation: i32,
) {
    let device_scale = controller.device_scale();
    let key = crate::viewer_state::RenderKey::with_device(
        path.clone(),
        page_index,
        scale,
        rotation,
        device_scale,
    );
    if controller.runtime.cache.borrow().contains(&key) {
        return;
    }
    let generation = controller.runtime.state.borrow().generation;
    controller.services.poppler.prefetch(
        &crate::poppler_service::PrefetchRequest {
            owner: controller.runtime.id,
            path,
            zoom: scale,
            device_scale,
            generation,
            rotation,
            visible_companion: true,
        },
        &[page_index],
    );
    controller.ensure_drain_scheduled();
}

/// In continuous mode, requests every page intersecting the viewport
/// (not just the centred one) as a visible companion, so no page on
/// screen stays white at low zoom. No-op in other modes.
pub(crate) fn request_visible_continuous_pages(controller: &ViewerController) {
    let (path, page_index, page_count, scale, rotation) = {
        let state = controller.runtime.state.borrow();
        if state.layout_mode != LayoutMode::Continuous {
            return;
        }
        (
            state.path.clone(),
            state.page_index,
            state.page_count,
            state.scale,
            state.rotation,
        )
    };
    let Some(path) = path else {
        return;
    };
    if page_count <= 0 {
        return;
    }
    let adjustment = controller.widgets.scrolled.vadjustment();
    let geometry = controller.continuous_geometry(scale);
    let Some((first, last)) = geometry.visible_range(adjustment.value(), adjustment.page_size())
    else {
        return;
    };
    for visible in first..=last {
        if visible != page_index {
            request_companion_render(controller, path.clone(), visible, scale, rotation);
        }
    }
}

/// Continuous mode: the current page is *derived* from the scroll
/// position. This updates state/spin/highlights and requests the
/// visible pages, but never touches the scroll adjustment — the old
/// code called the explicit navigation here, which forced the scroll
/// to the top of the detected page and made continuous scrolling jump
/// half a viewport at every page crossing, fighting kinetic scroll.
pub(crate) fn sync_current_page_from_scroll(controller: &ViewerController, target_page: i32) {
    let (path, current_page, page_count, scale, rotation) = {
        let state = controller.runtime.state.borrow();
        (
            state.path.clone(),
            state.page_index,
            state.page_count,
            state.scale,
            state.rotation,
        )
    };
    let Some(path) = path else {
        return;
    };
    if page_count <= 0 {
        return;
    }
    let target_page = target_page.clamp(0, page_count - 1);
    if target_page != current_page {
        {
            let mut state = controller.runtime.state.borrow_mut();
            state.page_index = target_page;
        }
        controller.set_page_entry_value(target_page + 1);
        controller.sync_page_nav_buttons(target_page, page_count);
        // Render/present the new current page (cache hit presents
        // immediately); the scroll position is left exactly where the
        // user put it.
        request_render(controller, path, target_page, scale, rotation);
        controller.notify_state_changed();
    }
    request_visible_continuous_pages(controller);
}

/// Rótulo do botão de zoom durante um pedido: percentual da
/// escala pedida, ou "—" enquanto o ajuste ainda está sendo
/// calculado no motor (a escala de partida é só marcador).
fn zoom_label_for_request(scale: f64, fit_pending: bool) -> String {
    if fit_pending {
        "—".to_string()
    } else {
        format!("{:.0}%", scale * 100.0)
    }
}

pub(crate) fn request_render(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    scale: f64,
    rotation: i32,
) {
    request_render_with_viewport(controller, path, page_index, scale, rotation, None);
}

/// Como `request_render`, com a área visível final já
/// calculada por quem chama (abertura: barra de miniaturas
/// deste documento descontada antes de a alocação assentar).
pub(crate) fn request_render_with_viewport(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    scale: f64,
    rotation: i32,
    viewport: Option<(i32, i32)>,
) {
    let (viewport_width, viewport_height) = viewport.unwrap_or_else(|| {
        (
            controller.widgets.scrolled.width(),
            controller.widgets.scrolled.height(),
        )
    });
    // A resposta acorda a interface por evento quando chegar.
    let (page_index, scale, rotation) = {
        let mut state = controller.runtime.state.borrow_mut();
        let request_path = path.clone();
        let requested_page = page_index;
        let requested_scale = scale;
        let requested_rotation = rotation;
        let render_context = apply_render_request(
            &mut state,
            Some(request_path),
            requested_page,
            requested_scale,
            requested_rotation,
        );
        let Some((_, page_index, scale, rotation)) = render_context else {
            return;
        };
        (page_index, scale, rotation)
    };
    // Modo ajuste: a escala certa antes do pedido, não depois.
    // Tamanho conhecido (tabela de tamanhos): calcula aqui.
    // Desconhecido (abertura): o motor calcula com o tamanho
    // real e renderiza uma vez só — antes renderizava a 100%
    // para descobrir o tamanho e de novo na escala do ajuste,
    // dois decodes em série numa página-imagem grande.
    let (scale, fit_spec) = {
        let mut state = controller.runtime.state.borrow_mut();
        if !state.zoom_mode.is_fit() {
            (scale, None)
        } else if let Some((width, height)) =
            state.page_sizes.get(page_index.max(0) as usize).copied()
        {
            let (width, height) = crate::layout::rotated_size(width, height, rotation);
            match crate::layout::fit_scale(
                state.zoom_mode,
                width,
                height,
                viewport_width,
                viewport_height,
                state.layout_mode,
            ) {
                Some(target) if (target - scale).abs() > scale.max(0.1) * 0.004 => {
                    state.scale = target;
                    state.fit_target_scale = Some(target);
                    (target, None)
                }
                _ => (scale, None),
            }
        } else {
            (
                scale,
                Some(crate::engine::FitSpec {
                    mode: state.zoom_mode,
                    viewport_width,
                    viewport_height,
                    layout_mode: state.layout_mode,
                }),
            )
        }
    };
    let page_count = controller.runtime.state.borrow().page_count;
    controller.sync_page_nav_buttons(page_index, page_count);
    // Feedback imediato: o número da página muda no clique, não só
    // quando a renderização termina.
    controller.set_page_entry_value(page_index + 1);

    // B16: the file on disk may have changed since the last render. When
    // its (mtime, size) fingerprint differs, every cached surface is
    // stale and must go before the lookup — and the worker must drop
    // its open document too, or the re-render would still come from
    // the old file content.
    if let Some(fingerprint) = crate::cache::file_fingerprint(&path) {
        let mut state = controller.runtime.state.borrow_mut();
        if state.cache_fingerprint != Some(fingerprint) {
            if state.cache_fingerprint.is_some() {
                controller.runtime.cache.borrow_mut().clear();
                controller.runtime.page_metadata.borrow_mut().clear();
                controller.services.poppler.reload_document(&path);
            }
            state.cache_fingerprint = Some(fingerprint);
        }
    }

    // Chave da textura: zoom + resolução do monitor. Render que o
    // teto de memória reduziu continua guardado sob o zoom pedido
    // (B57), então a próxima visita encontra em vez de re-renderizar.
    // O zoom assentado substitui a prévia do gesto da roda.
    controller.runtime.preview_scale.set(None);
    let device_scale = controller.device_scale();
    let key = crate::viewer_state::RenderKey::with_device(
        path.clone(),
        page_index,
        scale,
        rotation,
        device_scale,
    );
    // Ajuste ainda sendo calculado no motor: o rótulo espera
    // a escala do layout — mostrar o marcador de partida
    // (100% no documento novo) era o zoom "tentando" 100%
    // antes de a página encolher para o layout.
    controller
        .widgets
        .zoom_button
        .set_label(&zoom_label_for_request(key.scale(), fit_spec.is_some()));

    // Com ajuste pendente, a chave ainda é a do marcador:
    // textura guardada nela (100%) não apresenta — o motor
    // entrega direto na escala do layout, reusando o raster
    // guardado dele reduzido, sem passar pelo 100% na tela.
    let cached = if fit_spec.is_some() {
        None
    } else {
        controller.runtime.cache.borrow_mut().get(&key).cloned()
    };
    if let Some(cached) = cached {
        present_cached_page(controller, path, page_index, scale, rotation, &key, cached);
        return;
    }

    let generation = controller.services.poppler.request_with_fit(
        controller.runtime.id,
        path.clone(),
        page_index,
        scale,
        device_scale,
        rotation,
        fit_spec,
    );
    // Prévia imediata: a textura atual (ou a melhor do cache) já
    // aparece escalada no zoom novo enquanto o render não chega —
    // sem piscar, sem pular, e a rolagem continua suave nela.
    update_canvas_size(controller);
    controller.widgets.area.queue_draw();
    {
        let mut state = controller.runtime.state.borrow_mut();
        state.generation = generation;
        state.request_started = Some(Instant::now());
        state.request_timeout_notified = false;
    }
    schedule_render_timeout_notice(controller, generation);
    controller.set_render_spinner(true);
    let total = controller.runtime.state.borrow().page_count;
    if total > 0 {
        controller.show_routine_status(&crate::i18n::trf(
            "Loading page {page} of {total}…",
            &[
                ("page", (page_index + 1).to_string()),
                ("total", total.to_string()),
            ],
        ));
    } else {
        controller.show_routine_status(&crate::i18n::tr("Loading the first page…"));
    }
    let count = controller.runtime.state.borrow().page_count;
    if count > 0 {
        controller.set_page_total(&count.to_string());
    } else {
        controller.set_page_total("…");
    }
}

/// Página vinda do cache: apresenta sem renderizar, atualiza
/// metadados/status, lembra a vista e agenda prefetch.
#[allow(clippy::too_many_arguments)]
fn present_cached_page(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    scale: f64,
    rotation: i32,
    key: &crate::viewer_state::RenderKey,
    cached: CachedPage,
) {
    // Cached navigation: cancel only a pending explicit render.
    // Queued companion/prefetch work stays — it is still useful,
    // and invalidating it here used to throw away finished work.
    controller
        .services
        .poppler
        .cancel_explicit(controller.runtime.id);
    {
        let mut state = controller.runtime.state.borrow_mut();
        state.request_started = None;
        state.request_timeout_notified = false;
    }
    *controller.runtime.page_image_charge.borrow_mut() = None;
    *controller.runtime.page_image.borrow_mut() = Some(cached);
    if let Some(meta) = controller.runtime.page_metadata.borrow().get(key).cloned() {
        let mut state = controller.runtime.state.borrow_mut();
        state.page_count = meta.page_count;
        state.page_width_points = meta.page_width_points;
        state.page_height_points = meta.page_height_points;
        state.scale = key.scale();
        drop(state);
        controller.set_page_total(&meta.page_count.to_string());
        controller
            .widgets
            .zoom_button
            .set_label(&format!("{:.0}%", key.scale() * 100.0));
        controller.sync_layout_toggle_label();
    }
    update_canvas_size(controller);
    controller.set_page_entry_value(page_index + 1);
    controller.widgets.area.queue_draw();
    controller.set_render_spinner(false);
    // Status enxuto, sem jargão de desenvolvedor.
    let total = controller.runtime.state.borrow().page_count;
    if total > 0 {
        controller.show_routine_status(&crate::i18n::trf(
            "Page {page} of {total}",
            &[
                ("page", (page_index + 1).to_string()),
                ("total", total.to_string()),
            ],
        ));
    } else {
        controller.show_routine_status(&crate::i18n::trf(
            "Page {page}",
            &[("page", (page_index + 1).to_string())],
        ));
    }
    // B20: a cached navigation still persists the view, so reopening
    // the document resumes on this page. Debounced (B24): the write
    // acontece no flush agendado, 500 ms depois da última navegação.
    let (layout_mode, zoom_mode, sidebar_width, mirrored) = {
        let state = controller.runtime.state.borrow();
        (
            state.layout_mode,
            state.zoom_mode,
            state.sidebar_width,
            state.mirrored,
        )
    };
    controller.schedule_remember_document_view(
        path.clone(),
        page_index,
        scale,
        rotation,
        layout_mode.as_str(),
        zoom_mode.as_str(),
        sidebar_width,
        mirrored,
    );
    // Modo fit com escala velha (janela mudou de tamanho):
    // reajusta antes de prefetch/liberar barras laterais.
    if crate::navigation::refit_if_needed(controller, crate::navigation::RefitAnchor::PreservePoint)
    {
        return;
    }
    let page_count = controller.runtime.state.borrow().page_count;
    let generation = controller.runtime.state.borrow().generation;
    controller.schedule_prefetch(path, page_index, page_count, scale, generation, rotation);
    request_visible_continuous_pages(controller);
    controller.release_first_page();
    if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
        crate::page_interaction::on_page_presented(&controller);
    }
}
/// Aviso de página demorando (30 s), um timer único por pedido em vez
/// de conferir a cada poll: spinner sem explicação parece travamento.
/// A página tardia continua valendo quando chegar.
fn schedule_render_timeout_notice(controller: &ViewerController, generation: u64) {
    let weak = controller.runtime.weak_self.borrow().clone();
    gtk4::glib::timeout_add_local(Duration::from_secs(30), move || {
        if let Some(controller) = weak.upgrade() {
            let timed_out = {
                let mut state = controller.runtime.state.borrow_mut();
                if state.generation == generation
                    && state.request_started.is_some()
                    && !state.request_timeout_notified
                {
                    state.request_timeout_notified = true;
                    true
                } else {
                    false
                }
            };
            if timed_out {
                controller.show_toast(&crate::i18n::tr(
                    "The page is taking longer than expected to load. If it does not appear, close and reopen the app.",
                ));
                controller.show_status(&crate::i18n::tr(
                    "The page is taking longer than expected to load (30 s).",
                ));
            }
        }
        gtk4::glib::ControlFlow::Break
    });
}

pub(crate) fn present_page(controller: &ViewerController, mut page: RenderedPage) {
    // Owner routing already delivered this page to the tab that asked.
    // Within the tab: a result for a document that was closed/replaced
    // is dropped, but a result whose generation merely moved on (the
    // user navigated while it rendered) is still useful — it goes to
    // the cache, and presents if it is the page on screen now. The
    // old generation check discarded finished prefetch work wholesale.
    let (is_current_document, is_current_page, current_scale, current_rotation, fit_generation) = {
        let state = controller.runtime.state.borrow();
        (
            state.path.as_ref() == Some(&page.path),
            state.page_index == page.page_index,
            state.scale,
            state.rotation,
            // Ajuste calculado no motor: a escala volta diferente
            // da pedida, mas é a resposta do pedido atual.
            state.zoom_mode.is_fit() && page.generation == state.generation,
        )
    };
    if !is_current_document {
        return;
    }
    let key = crate::viewer_state::RenderKey::with_device(
        page.path.clone(),
        page.page_index,
        page.zoom,
        page.rotation,
        page.device_scale,
    );
    let page_image = match CachedPage::from_rendered(&mut page) {
        Ok(image) => image,
        Err(error) => {
            controller.set_render_spinner(false);
            controller.show_error_dialog(
                &crate::i18n::tr("Could not display the page"),
                &crate::i18n::trf(
                    "Could not display the page: {error}",
                    &[("error", error.to_string())],
                ),
            );
            return;
        }
    };
    let bytes = page_image.bytes();
    let in_cache =
        controller
            .runtime
            .cache
            .borrow_mut()
            .insert(key.clone(), page_image.clone(), bytes);
    {
        // Metadados por chave com teto: navegar/zoom em documento
        // enorme não acumula mapa sem limite na aba.
        let mut metadata = controller.runtime.page_metadata.borrow_mut();
        if metadata.len() >= 256 && !metadata.contains_key(&key) {
            metadata.clear();
        }
        metadata.insert(
            key,
            CachedPageMetadata {
                page_count: page.page_count,
                page_width_points: page.page_width_points,
                page_height_points: page.page_height_points,
            },
        );
    }

    // Gesto de zoom da roda em andamento: o render que assentou
    // antes já está no cache e vira reserva da página atual, mas
    // não apresenta nem agenda companheiras/prefetch na escala
    // velha — isso enfileirava trabalho obsoleto, despejava a
    // página e fazia a vista pular no estresse +/−.
    if controller.runtime.zoom_pending_target.borrow().is_some() {
        if is_current_page && current_rotation == page.rotation {
            *controller.runtime.page_image_charge.borrow_mut() =
                (!in_cache).then(|| crate::cache::BudgetCharge::new(bytes));
            *controller.runtime.page_image.borrow_mut() = Some(page_image);
        }
        controller.widgets.area.queue_draw();
        return;
    }

    // Present only when this is the page on screen at the current
    // scale/rotation. Anything else just landed in the cache; redraw
    // if it is a visible companion/continuous neighbour.
    // O zoom pedido volta na resposta: render reduzido pelo teto
    // de memória ainda é a página deste zoom; pré-busca de zoom
    // velho não encolhe a vista (fica só no cache).
    let scale_matches =
        fit_generation || (current_scale * 1000.0).round() == (page.zoom * 1000.0).round();
    if !is_current_page || current_rotation != page.rotation || !scale_matches {
        // O usuário já saiu da página da ocorrência pendente: o
        // retângulo não pode ser aplicado depois, em outra página.
        {
            let mut state = controller.runtime.state.borrow_mut();
            if state
                .pending_search_rect
                .is_some_and(|(pending_page, _)| pending_page != state.page_index)
            {
                state.pending_search_rect = None;
            }
        }
        let visible = controller
            .runtime
            .state
            .borrow()
            .companion_pages()
            .contains(&page.page_index)
            || controller.runtime.state.borrow().layout_mode == LayoutMode::Continuous;
        if visible {
            controller.widgets.area.queue_draw();
        }
        return;
    }

    controller.runtime.state.borrow_mut().request_started.take();
    controller
        .runtime
        .state
        .borrow_mut()
        .request_timeout_notified = false;
    let pending_scroll = {
        let mut state = controller.runtime.state.borrow_mut();
        state.page_count = page.page_count;
        state.page_index = page.page_index;
        state.page_width_points = page.page_width_points;
        state.page_height_points = page.page_height_points;
        state.scale = page.zoom;
        state.rotation = page.rotation;
        // Só consome o pendente se ele for desta página.
        match state.pending_search_rect {
            Some((pending_page, _)) if pending_page == page.page_index => {
                state.pending_search_rect.take()
            }
            _ => None,
        }
    };
    // Modo fit: se esta escala não é a que cabe na área visível
    // atual (abertura, resize, painel), pede a certa antes de
    // apresentar/status/prefetch — o usuário não vê a página
    // cortada nem espera atrás de trabalho na escala errada.
    // Na primeira página, a textura fora da escala final nem
    // entra na tela: apresentar e depois encolher era o pulo
    // relatado. Ela já está no cache; a certa vem a seguir.
    let first_page_pending = controller.runtime.first_page_pending.get();
    let refit = crate::navigation::refit_if_needed(
        controller,
        crate::navigation::RefitAnchor::PreservePoint,
    );
    if refit && first_page_pending {
        if let Some(pending) = pending_scroll {
            controller.runtime.state.borrow_mut().pending_search_rect = Some(pending);
        }
        return;
    }
    // Página atual fora do cache (inserção recusada pelo teto
    // somado) continua contada no orçamento global pela cobrança
    // avulsa; dentro do cache, quem conta é o cache.
    *controller.runtime.page_image_charge.borrow_mut() =
        (!in_cache).then(|| crate::cache::BudgetCharge::new(bytes));
    *controller.runtime.page_image.borrow_mut() = Some(page_image);
    update_canvas_size(controller);
    if refit {
        if let Some(pending) = pending_scroll {
            controller.runtime.state.borrow_mut().pending_search_rect = Some(pending);
        }
        return;
    }
    finish_present_page(controller, &page, pending_scroll);
}

/// Apresentação final: controles, status, lembrar vista,
/// companheiras/prefetch e rolagem até a ocorrência pendente.
fn finish_present_page(
    controller: &ViewerController,
    page: &RenderedPage,
    pending_scroll: Option<(i32, (f64, f64, f64, f64))>,
) {
    controller.set_render_spinner(false);
    controller.widgets.area.queue_draw();
    controller
        .widgets
        .page_indicator
        .set_visible_child_name("page");
    controller.set_page_entry_value(page.page_index + 1);
    controller
        .widgets
        .page_entry
        .set_sensitive(page.page_count > 0);
    controller
        .widgets
        .zoom_button
        .set_sensitive(page.page_count > 0);
    controller.sync_page_nav_buttons(page.page_index, page.page_count);
    controller.set_page_total(&page.page_count.to_string());
    controller.sync_layout_toggle_label();
    controller.widgets.zoom_button.set_label(&format!(
        "{:.0}%",
        controller.runtime.state.borrow().scale * 100.0
    ));
    // Status para o usuário, não telemetria: nada de cache/hits/
    // evictions sobrescrevendo mensagens úteis.
    controller.show_routine_status(&crate::i18n::trf(
        "Page {page} of {total}",
        &[
            ("page", (page.page_index + 1).to_string()),
            ("total", page.page_count.to_string()),
        ],
    ));
    // Abertura/restauração em contínuo: posicionar a rolagem na
    // página restaurada. Sem isto a rolagem fica no topo, o
    // sincronizador deriva "página 1" da posição e sobrescreve a
    // página salva — páginas anteriores somem da vista.
    if controller.runtime.first_page_pending.get()
        && controller.runtime.state.borrow().layout_mode
            == crate::viewer_state::LayoutMode::Continuous
    {
        let scale = controller.runtime.state.borrow().scale;
        let target = controller
            .continuous_geometry(scale)
            .page_top(page.page_index);
        controller.set_scroll_value_programmatic(target);
    }
    let path = controller.runtime.state.borrow().path.clone();
    let scale = controller.runtime.state.borrow().scale;
    let rotation = controller.runtime.state.borrow().rotation;
    let generation = controller.runtime.state.borrow().generation;
    if let Some(path) = path {
        let state = controller.runtime.state.borrow();
        // B24: debounced — a escrita acontece no flush agendado, 500 ms
        // after the last navigation.
        controller.schedule_remember_document_view(
            path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
            state.layout_mode.as_str(),
            state.zoom_mode.as_str(),
            state.sidebar_width,
            state.mirrored,
        );
        let companion_pages = state
            .companion_pages()
            .into_iter()
            .filter(|page_index| *page_index != state.page_index)
            .collect::<Vec<_>>();
        drop(state);
        for companion_page in companion_pages {
            request_companion_render(controller, path.clone(), companion_page, scale, rotation);
        }
        request_visible_continuous_pages(controller);
        controller.schedule_prefetch(
            path,
            page.page_index,
            page.page_count,
            scale,
            generation,
            rotation,
        );
    }

    if let Some((pending_page, rect)) = pending_scroll {
        let scale = controller.runtime.state.borrow().scale;
        controller.scroll_to_search_match(pending_page, rect, scale);
    }
    controller.release_first_page();
    if let Some(controller) = controller.runtime.weak_self.borrow().upgrade() {
        crate::page_interaction::on_page_presented(&controller);
    }
}
/// Prefetch pages still missing from the cache, in neighbour order.
/// Pure given the cache contents, so the filtering is unit-testable.
fn prefetch_candidates(
    page_index: i32,
    page_count: i32,
    is_cached: impl Fn(i32) -> bool,
) -> Vec<i32> {
    let mut pages = Vec::with_capacity(4);
    for candidate in [
        page_index - 1,
        page_index + 1,
        page_index - 2,
        page_index + 2,
    ] {
        if candidate >= 0 && candidate < page_count && !is_cached(candidate) {
            pages.push(candidate);
        }
    }
    pages
}

/// Teto estimado de uma página de pré-busca: acima disto a
/// vizinha não vale a memória nem o risco de despejar a atual.
const PREFETCH_PAGE_LIMIT_BYTES: f64 = 16.0 * 1024.0 * 1024.0;

fn prefetch_page_too_large(
    width_points: f64,
    height_points: f64,
    scale: f64,
    device_scale: f64,
) -> bool {
    if width_points <= 0.0 || height_points <= 0.0 {
        return false;
    }
    let render_scale = scale * device_scale;
    width_points * height_points * render_scale * render_scale * 4.0 > PREFETCH_PAGE_LIMIT_BYTES
}

/// Schedules the ±2 background prefetch ~250 ms after the view
/// settles (the qpdfview mechanism): it must not compete with the
/// page on screen, and rapid navigation replaces the schedule
/// instead of queueing renders for pages already left behind.
/// Cached pages are filtered out at schedule time and again when the
/// timer fires; the engine additionally dedupes queued/in-flight.
pub(crate) fn schedule_prefetch(
    controller: &ViewerController,
    path: PathBuf,
    page_index: i32,
    page_count: i32,
    scale: f64,
    generation: u64,
    rotation: i32,
) {
    let device_scale = controller.device_scale();
    // Vizinha gigante não entra na pré-busca: no zoom máximo
    // cada página tem dezenas de MiB, quatro vizinhas enchem o
    // cache e despejam a página que a pessoa está olhando
    // (página branca no limite do zoom). Ao chegar nela, o
    // pedido explícito renderiza como sempre.
    {
        let state = controller.runtime.state.borrow();
        if prefetch_page_too_large(
            state.page_width_points,
            state.page_height_points,
            scale,
            device_scale,
        ) {
            return;
        }
    }
    let has_candidates = !prefetch_candidates(page_index, page_count, |candidate| {
        let key = crate::viewer_state::RenderKey::with_device(
            path.clone(),
            candidate,
            scale,
            rotation,
            device_scale,
        );
        controller.runtime.cache.borrow().contains(&key)
    })
    .is_empty();
    if !has_candidates {
        return;
    }
    let schedule_id = controller
        .runtime
        .prefetch_generation
        .fetch_add(1, Ordering::Relaxed)
        + 1;
    controller.runtime.prefetch_scheduled.set(true);
    controller.ensure_drain_scheduled();
    let weak = controller.runtime.weak_self.borrow().clone();
    let prefetch_generation = controller.runtime.prefetch_generation.clone();
    gtk4::glib::timeout_add_local(Duration::from_millis(250), move || {
        if prefetch_generation.load(Ordering::Relaxed) != schedule_id {
            return gtk4::glib::ControlFlow::Break;
        }
        let Some(controller) = weak.upgrade() else {
            return gtk4::glib::ControlFlow::Break;
        };
        controller.runtime.prefetch_scheduled.set(false);
        // Only prefetch for the view that scheduled it: if the user
        // moved on, the newer schedule (or navigation) owns prefetch.
        let still_current = {
            let state = controller.runtime.state.borrow();
            state.path.as_ref() == Some(&path)
                && state.page_index == page_index
                && state.rotation == rotation
                && (state.scale * 1000.0).round() == (scale * 1000.0).round()
        };
        if still_current {
            let device_scale = controller.device_scale();
            let pages = prefetch_candidates(page_index, page_count, |candidate| {
                let key = crate::viewer_state::RenderKey::with_device(
                    path.clone(),
                    candidate,
                    scale,
                    rotation,
                    device_scale,
                );
                controller.runtime.cache.borrow().contains(&key)
            });
            if !pages.is_empty() {
                controller.services.poppler.prefetch(
                    &crate::poppler_service::PrefetchRequest {
                        owner: controller.runtime.id,
                        path: path.clone(),
                        zoom: scale,
                        device_scale,
                        generation,
                        rotation,
                        visible_companion: false,
                    },
                    &pages,
                );
                controller.ensure_drain_scheduled();
            }
        }
        gtk4::glib::ControlFlow::Break
    });
}

/// Returns keyboard focus to the canvas after a view change (mode
/// switch). The keyboard shortcuts live on the DrawingArea, so after a
/// menu or toolbar action they would stay dead until the user clicked the
/// page. Focusing the huge canvas makes the ScrolledWindow scroll it to
/// "reveal" the focused widget, so the scroll position is saved and
/// restored around the focus grab (same trick as the click handler).
fn return_focus_to_canvas(controller: &ViewerController) {
    let value = controller.widgets.scrolled.vadjustment().value();
    controller.widgets.area.grab_focus();
    controller.set_scroll_value_programmatic(value);
}

/// Scrolls the view so the current page is at the top of the viewport in
/// continuous mode, or back to the top for the other modes.
fn position_scroll_for_layout(controller: &ViewerController, mode: LayoutMode, page_index: i32) {
    let value = if mode == LayoutMode::Continuous {
        let scale = controller.runtime.state.borrow().scale;
        controller.continuous_geometry(scale).page_top(page_index)
    } else {
        0.0
    };
    controller.set_scroll_value_programmatic(value);
}

/// Single entry point for every layout-mode change (menu, toggle button,
/// cycle): sets the mode, syncs the toggle label,
/// resizes the canvas, positions the scroll and renders the pages that
/// become visible (B7, B49).
pub(crate) fn apply_layout_mode(controller: &ViewerController, mode: LayoutMode) {
    let (path, page_index, scale, rotation) = {
        let mut state = controller.runtime.state.borrow_mut();
        state.layout_mode = mode;
        (
            state.path.clone(),
            state.page_index,
            state.scale,
            state.rotation,
        )
    };
    controller.sync_layout_toggle_label();
    update_canvas_size(controller);
    let Some(path) = path else {
        controller.widgets.area.queue_draw();
        return;
    };
    position_scroll_for_layout(controller, mode, page_index);
    controller.request_render(path.clone(), page_index, scale, rotation);
    let companions = {
        let state = controller.runtime.state.borrow();
        state.companion_pages()
    };
    for companion in companions {
        if companion != page_index {
            request_companion_render(controller, path.clone(), companion, scale, rotation);
        }
    }
    controller.widgets.area.queue_draw();
    return_focus_to_canvas(controller);
}

/// Drena as respostas desta aba (serviço Poppler + impressão).
/// Chamado quando um serviço acorda a interface por evento — não há
/// mais poll de 16 ms. Cada acorde drena tudo que estiver na caixa.
pub(crate) fn drain_events(controller: &ViewerController) {
    // B3: a thread do serviço morta falhava em silêncio — páginas
    // enfileiradas para sempre atrás de "Renderizando página…". A
    // morte acorda todos os donos; aqui detecta, avisa, reinicia e
    // pede a página atual de novo. Reinícios têm trava de 10 s para
    // uma página que mata o serviço não virar laço.
    if !controller.services.poppler.worker_alive()
        && controller.runtime.state.borrow().path.is_some()
    {
        let recently_restarted = controller
            .runtime
            .worker_restarted_at
            .borrow()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(10));
        if !recently_restarted {
            match controller.services.poppler.restart_worker() {
                Ok(()) => {
                    *controller.runtime.worker_restarted_at.borrow_mut() = Some(Instant::now());
                    controller.show_toast(&crate::i18n::tr(
                        "Reading was interrupted and started again. Loading the page again…",
                    ));
                    let (path, page_index, scale, rotation) = {
                        let state = controller.runtime.state.borrow();
                        (
                            state.path.clone(),
                            state.page_index,
                            state.scale,
                            state.rotation,
                        )
                    };
                    if let Some(path) = path {
                        controller.request_render(path, page_index, scale, rotation);
                    }
                }
                Err(error) => {
                    controller.show_error_dialog(
                        &crate::i18n::tr("Could not display the page"),
                        &crate::i18n::trf(
                            "Reading stopped. Restart the program and try again.",
                            &[("error", error.to_string())],
                        ),
                    );
                }
            }
        }
    }

    // Eventos do serviço para esta aba, na ordem em que foram
    // pedidos. A caixa tem teto de bytes no serviço: render
    // obsoleto já foi descartado na entrega, não acumula aqui.
    let events: Vec<crate::poppler_service::ServiceEvent> = {
        let borrowed = controller.runtime.event_receiver.borrow();
        match borrowed.as_ref() {
            Some(receiver) => receiver.drain_all(),
            None => Vec::new(),
        }
    };
    for event in events {
        match event {
            crate::poppler_service::ServiceEvent::Render(RenderResult::Page(page)) => {
                controller.present_page(page);
            }
            crate::poppler_service::ServiceEvent::Render(RenderResult::Error(error)) => {
                controller.show_error(error);
            }
            crate::poppler_service::ServiceEvent::SearchProgress {
                generation,
                path,
                current_page,
                total_pages,
            } => {
                let current_generation =
                    controller.runtime.search_generation.load(Ordering::Relaxed);
                let current_path = controller.runtime.state.borrow().path.clone();
                if generation == current_generation && current_path.as_ref() == Some(&path) {
                    controller.show_routine_status(&crate::i18n::trf(
                        "Searching page {current_page} of {total_pages}…",
                        &[
                            ("current_page", current_page.to_string()),
                            ("total_pages", total_pages.to_string()),
                        ],
                    ));
                }
            }
            crate::poppler_service::ServiceEvent::SearchDone {
                generation,
                path,
                query,
                pivot_page,
                result,
            } => {
                if generation == controller.runtime.search_in_flight.get() {
                    controller.runtime.search_in_flight.set(0);
                }
                let current_generation =
                    controller.runtime.search_generation.load(Ordering::Relaxed);
                let current_path = controller.runtime.state.borrow().path.clone();
                let current_query = controller.runtime.state.borrow().search_query.clone();
                if is_search_response_current(
                    current_generation,
                    generation,
                    current_path.as_ref(),
                    &path,
                    &current_query,
                    &query,
                ) {
                    complete_document_search(
                        controller,
                        crate::app::SearchResponse {
                            query,
                            pivot_page,
                            result,
                        },
                    );
                }
            }
            crate::poppler_service::ServiceEvent::PageSizes { path, sizes } => {
                handle_page_sizes(controller, path, sizes);
            }
        }
    }
    loop {
        match controller.services.printer.try_recv(controller.runtime.id) {
            // O tratamento (frente e verso manual, sobrescrever,
            // cancelar na fila, erro persistente) mora no fluxo
            // guiado, que sabe qual trabalho originou o resultado.
            Ok(result) => controller.handle_print_result(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                controller.handle_print_disconnected();
                break;
            }
        }
    }
    // B24: flush da vista pendente vencida (o timer único também faz).
    let flush_view = controller
        .runtime
        .pending_view
        .borrow()
        .as_ref()
        .is_some_and(|(queued_at, ..)| queued_at.elapsed() > Duration::from_millis(500));
    if flush_view {
        controller.flush_pending_document_view();
    }
}

/// Tabela de tamanhos que chegou do serviço: ignora documento já
/// fechado/trocado e contagem que não bate com o documento aberto.
/// Quando bate, o contínuo relayouta com alturas por página (M1).
fn handle_page_sizes(controller: &ViewerController, path: PathBuf, sizes: Vec<(f64, f64)>) {
    if controller.runtime.page_sizes_in_flight.borrow().as_ref() == Some(&path) {
        *controller.runtime.page_sizes_in_flight.borrow_mut() = None;
    }
    let (current_path, page_count) = {
        let state = controller.runtime.state.borrow();
        (state.path.clone(), state.page_count)
    };
    if current_path.as_ref() != Some(&path) {
        return;
    }
    if page_count != 0 && page_count as usize != sizes.len() {
        return;
    }
    {
        let mut state = controller.runtime.state.borrow_mut();
        state.page_sizes = sizes;
        state.page_sizes_generation += 1;
    }
    update_canvas_size(controller);
    controller.widgets.area.queue_draw();
    if controller.runtime.state.borrow().layout_mode == LayoutMode::Continuous {
        let adjustment = controller.widgets.scrolled.vadjustment();
        let scale = controller.runtime.state.borrow().scale;
        let target = controller
            .continuous_geometry(scale)
            .page_at_offset(adjustment.value(), adjustment.page_size());
        sync_current_page_from_scroll(controller, target);
    }
}

pub(crate) fn search_current_page(controller: &ViewerController) {
    let generation = controller
        .runtime
        .search_generation
        .fetch_add(1, Ordering::Relaxed)
        + 1;
    let state = controller.runtime.state.borrow();
    let Some(path) = state.path.clone() else {
        controller.show_toast(&crate::i18n::tr("Open a PDF before starting a search."));
        return;
    };
    let query = controller.widgets.search_entry.text().trim().to_string();
    if query.is_empty() {
        drop(state);
        let mut state = controller.runtime.state.borrow_mut();
        state.search_query.clear();
        state.search_results.clear();
        state.search_global_index = 0;
        state.search_highlights.clear();
        state.pending_search_rect = None;
        drop(state);
        controller
            .runtime
            .search_generation
            .fetch_add(1, Ordering::Relaxed);
        controller.runtime.search_in_flight.set(0);
        controller
            .services
            .poppler
            .cancel_search(controller.runtime.id);
        controller
            .widgets
            .search_previous_button
            .set_sensitive(false);
        controller.widgets.search_next_button.set_sensitive(false);
        controller.widgets.area.queue_draw();
        controller.set_search_count_label("");
        controller.show_status(&crate::i18n::tr(
            "Type a word or phrase to search in the PDF.",
        ));
        controller.notify_state_changed();
        return;
    }
    let page_index = state.page_index;
    drop(state);
    let mut options = poppler::FindFlags::empty();
    if controller.widgets.search_case_sensitive.is_active() {
        options |= poppler::FindFlags::CASE_SENSITIVE;
    }
    if controller.widgets.search_whole_words.is_active() {
        options |= poppler::FindFlags::WHOLE_WORDS_ONLY;
    }

    {
        let mut state = controller.runtime.state.borrow_mut();
        state.search_query = query.clone();
        state.search_highlight_all = controller.widgets.search_highlight_all.is_active();
        state.search_results.clear();
        state.search_global_index = 0;
        state.search_highlights.clear();
        state.search_index = 0;
        state.pending_search_rect = None;
    }
    controller
        .widgets
        .search_previous_button
        .set_sensitive(false);
    controller.widgets.search_next_button.set_sensitive(false);
    controller.set_search_count_label(&crate::i18n::tr("searching…"));
    controller.show_routine_status(&crate::i18n::tr("Searching the document…"));
    controller.widgets.area.queue_draw();

    // Busca fatiada no serviço Poppler, atrás da página principal:
    // virar a página durante a busca não espera a busca terminar.
    controller.runtime.search_in_flight.set(generation);
    controller.services.poppler.search(
        controller.runtime.id,
        generation,
        path,
        query,
        options,
        page_index,
    );
}

fn complete_document_search(controller: &ViewerController, response: crate::app::SearchResponse) {
    match response.result {
        Ok(search_result) => {
            let was_truncated = search_result.truncated;
            let mut ordered_matches = search_result.matches;
            // Texto reconhecido por OCR também é encontrado pela
            // busca (páginas escaneadas não têm texto do Poppler).
            // Documento com cópia proibida não mescla OCR: o OCR
            // nem roda nele, e resultado antigo não vaza na busca.
            if let Some(path) = controller
                .runtime
                .state
                .borrow()
                .path
                .clone()
                .filter(|path| controller.runtime.daily.borrow().copy_denied(path) != Some(true))
            {
                let case_sensitive = controller.widgets.search_case_sensitive.is_active();
                let whole_words = controller.widgets.search_whole_words.is_active();
                let page_sizes = controller.runtime.state.borrow().page_sizes.clone();
                let fallback_height = controller.runtime.state.borrow().page_height_points;
                let daily = controller.runtime.daily.borrow();
                let mut ocr_matches: Vec<crate::engine::DocumentTextMatch> = Vec::new();
                for ((ocr_path, page_index), ocr_page) in daily.ocr.iter() {
                    if *ocr_path != path {
                        continue;
                    }
                    let page_height = page_sizes
                        .get((*page_index).max(0) as usize)
                        .map(|(_, height)| *height)
                        .unwrap_or(fallback_height);
                    for rect in
                        ocr_page.search(&response.query, case_sensitive, whole_words, page_height)
                    {
                        ocr_matches.push(crate::engine::DocumentTextMatch {
                            page_index: *page_index,
                            rect,
                        });
                    }
                }
                drop(daily);
                if !ocr_matches.is_empty() {
                    ordered_matches.extend(ocr_matches);
                    ordered_matches.sort_by_key(|entry| entry.page_index);
                }
            }
            if let Some(pivot) = ordered_matches
                .iter()
                .position(|entry| entry.page_index >= response.pivot_page)
            {
                ordered_matches.rotate_left(pivot);
            }
            {
                let mut state = controller.runtime.state.borrow_mut();
                state.search_query = response.query.clone();
                state.search_results = ordered_matches
                    .into_iter()
                    .map(|entry| crate::viewer_state::SearchOccurrence {
                        page_index: entry.page_index,
                        rect: entry.rect,
                    })
                    .collect();
                state.search_global_index = 0;
                state.search_highlights.clear();
                state.search_index = 0;
                state.pending_search_rect = None;
            }
            let total = controller.runtime.state.borrow().search_results.len();
            controller
                .widgets
                .search_previous_button
                .set_sensitive(total > 0);
            controller
                .widgets
                .search_next_button
                .set_sensitive(total > 0);
            if total == 0 {
                controller.set_search_count_label(&crate::i18n::trf(
                    "{current} of {total}",
                    &[("current", "0".to_string()), ("total", "0".to_string())],
                ));
                controller.show_status(&crate::i18n::trf(
                    "No matches found for \"{query}\" in this document.",
                    &[("query", response.query.clone())],
                ));
                controller.widgets.area.queue_draw();
                controller.notify_state_changed();
                return;
            }
            controller.focus_global_search_result(0);
            if was_truncated {
                let page = controller
                    .runtime
                    .state
                    .borrow()
                    .search_results
                    .first()
                    .map(|entry| entry.page_index + 1)
                    .unwrap_or(1);
                controller.show_status(&crate::i18n::trf(
                    "Match 1 of {total} (page {page}; showing only the first results). Refine the search to reduce matches.",
                    &[("total", total.to_string()), ("page", page.to_string())],
                ));
            }
        }
        Err(error) => {
            let mut state = controller.runtime.state.borrow_mut();
            state.search_results.clear();
            state.search_highlights.clear();
            state.search_query.clear();
            state.pending_search_rect = None;
            drop(state);
            controller
                .widgets
                .search_previous_button
                .set_sensitive(false);
            controller.widgets.search_next_button.set_sensitive(false);
            controller.widgets.area.queue_draw();
            controller.set_search_count_label("");
            let message = crate::i18n::trf(
                "The search failed: {error}",
                &[("error", error.to_string())],
            );
            controller.show_status(&message);
            controller.show_toast(&message);
            controller.notify_state_changed();
        }
    }
}

fn is_search_response_current(
    current_generation: u64,
    response_generation: u64,
    current_path: Option<&PathBuf>,
    response_path: &PathBuf,
    current_query: &str,
    response_query: &str,
) -> bool {
    response_generation == current_generation
        && current_path == Some(response_path)
        && current_query == response_query
}

#[cfg(test)]
mod tests {
    use super::{
        is_search_response_current, prefetch_candidates, prefetch_page_too_large,
        zoom_label_for_request,
    };
    use std::path::PathBuf;

    #[test]
    fn zoom_label_waits_for_the_layout_scale() {
        // Documento novo em ajuste: marcador de 100% não aparece.
        assert_eq!(zoom_label_for_request(1.0, true), "—");
        // Escala conhecida (manual salva ou ajuste calculado):
        // percentual direto, sem etapa intermediária.
        assert_eq!(zoom_label_for_request(1.25, false), "125%");
        assert_eq!(zoom_label_for_request(0.77, false), "77%");
    }

    #[test]
    fn prefetch_candidates_skip_cached_and_out_of_range_pages() {
        // Nothing cached: neighbours in order, ±1 before ±2.
        assert_eq!(prefetch_candidates(5, 10, |_| false), vec![4, 6, 3, 7]);
        // Cached neighbours are not re-rendered.
        assert_eq!(
            prefetch_candidates(5, 10, |page| page == 4 || page == 7),
            vec![6, 3]
        );
        // Everything cached: no prefetch work at all.
        assert!(prefetch_candidates(5, 10, |_| true).is_empty());
        // Edges of the document.
        assert_eq!(prefetch_candidates(0, 10, |_| false), vec![1, 2]);
        assert_eq!(prefetch_candidates(9, 10, |_| false), vec![8, 7]);
        assert!(prefetch_candidates(0, 1, |_| false).is_empty());
    }

    #[test]
    fn prefetch_skips_giant_neighbours_at_max_zoom() {
        // A4: zoom comum pré-busca, zoom máximo (400%) não —
        // quatro vizinhas de ~32 MiB despejavam a página atual.
        assert!(!prefetch_page_too_large(595.0, 842.0, 1.0, 1.0));
        assert!(!prefetch_page_too_large(595.0, 842.0, 2.0, 1.0));
        assert!(prefetch_page_too_large(595.0, 842.0, 4.0, 1.0));
        assert!(prefetch_page_too_large(595.0, 842.0, 2.0, 2.0));
        // Tamanho desconhecido não bloqueia a pré-busca.
        assert!(!prefetch_page_too_large(0.0, 0.0, 4.0, 1.0));
    }

    #[test]
    fn accepts_only_search_responses_matching_generation_path_and_query() {
        let current = PathBuf::from("/tmp/current.pdf");
        let other = PathBuf::from("/tmp/other.pdf");

        assert!(is_search_response_current(
            4,
            4,
            Some(&current),
            &current,
            "Aparecida",
            "Aparecida"
        ));
        assert!(!is_search_response_current(
            5,
            4,
            Some(&current),
            &current,
            "Aparecida",
            "Aparecida"
        ));
        assert!(!is_search_response_current(
            4,
            4,
            Some(&current),
            &other,
            "Aparecida",
            "Aparecida"
        ));
        assert!(!is_search_response_current(
            4,
            4,
            Some(&current),
            &current,
            "Maria",
            "Aparecida"
        ));
    }
}
