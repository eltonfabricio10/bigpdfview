//! A execução dos pedidos do serviço Poppler: a fila principal na
//! thread dona, e `execute_thumbnail` nas threads do pool de
//! miniaturas (cada uma com o seu `DocumentStore`).
//!
//! É o único lugar, junto com `engine`, que encosta no Poppler.
//! Trabalho longo (busca, tamanhos, composição de folhas da
//! impressão) é fatiado: `execute` faz uma fatia e devolve o pedido
//! como continuação, que volta para a fila atrás de qualquer página
//! que a pessoa pediu.

use crate::document_store::DocumentStore;
use crate::engine::{DocumentSearchResult, RenderError, RenderRequest, RenderResult};
pub(crate) use crate::service_jobs::{
    cancel_job, Job, JobKind, MetadataJob, OwnerKey, PageSizesJob, PrintPreviewJob, PrintSheetsJob,
    SearchJob, WorkKind,
};
use crate::service_queue::{Priority, ServiceEvent, Shared};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const SEARCH_SLICE_PAGES: i32 = 16;
const SEARCH_SLICE_BUDGET: Duration = Duration::from_millis(4);
const SIZES_SLICE_PAGES: i32 = 64;

/// Executa um pedido (ou uma fatia dele) na thread do serviço.
/// Devolve `Some(continuação)` quando o trabalho fatiado ainda não
/// acabou: a continuação volta para a fila e cede lugar a prioridades
/// maiores que chegarem no meio.
pub(crate) fn execute(shared: &Shared, store: &mut DocumentStore, job: Job) -> Option<Job> {
    let Job {
        priority,
        owner,
        seq,
        enqueued_at,
        kind,
    } = job;
    let continuation = |kind: JobKind| {
        Some(Job {
            priority,
            owner,
            seq,
            enqueued_at,
            kind,
        })
    };
    match kind {
        JobKind::Render(request) => {
            execute_render(shared, store, owner, request);
            None
        }
        JobKind::Search(job) => {
            let owner = owner.expect("search has owner");
            if !is_current(shared, owner, WorkKind::Search, job.generation) {
                return None;
            }
            match execute_search_slice(shared, store, owner, job) {
                Ok(Some(job)) => continuation(JobKind::Search(job)),
                Ok(None) => None,
                Err(()) => None,
            }
        }
        JobKind::Outline(job) => {
            execute_outline(shared, store, owner, job);
            None
        }
        JobKind::Properties(job) => {
            execute_properties(shared, store, owner, job);
            None
        }
        JobKind::PageSizes(job) => match execute_sizes_slice(shared, store, owner, job) {
            Some(job) => continuation(JobKind::PageSizes(job)),
            None => None,
        },
        JobKind::Open {
            generation,
            path,
            password,
            reply,
            wake,
        } => {
            execute_open(
                shared, store, owner, generation, path, password, reply, wake,
            );
            None
        }
        JobKind::Inspect { path, reply } => {
            let result =
                store
                    .get_or_open(shared, &path)
                    .map(|entry| crate::printing::PdfPrintInfo {
                        page_count: entry.page_count,
                        encrypted: entry.encrypted,
                        copy_allowed: crate::page_ops::copy_allowed(&entry.document),
                    });
            let _ = reply.send(result);
            None
        }
        JobKind::PrintSheets(job) => match execute_print_sheets(shared, store, job) {
            Some(kind) => continuation(kind),
            None => None,
        },
        JobKind::PrintPreview(job) => {
            execute_print_preview(shared, store, owner, job);
            None
        }
        JobKind::PageInfo(job) => {
            let result = store
                .get_or_open(shared, &job.path)
                .map_err(|error| error.to_string())
                .and_then(|entry| {
                    // O serviço sabe se abriu com senha (inclusive
                    // senha compartilhada de outra aba): é a
                    // verdade sobre criptografia, não só o que as
                    // permissões mostram depois de destrancar.
                    let encrypted = entry.encrypted;
                    crate::page_ops::page_text_info(&entry.document, job.page_index).map(
                        |mut info| {
                            info.encrypted = encrypted;
                            info
                        },
                    )
                });
            for (reply, wake) in job.replies {
                let _ = reply.send(result.clone());
                wake();
            }
            None
        }
        JobKind::TextSurvey { path, reply, wake } => {
            let result = store
                .get_or_open(shared, &path)
                .map_err(|error| error.to_string())
                .map(|entry| crate::page_ops::document_text_survey(&entry.document));
            let _ = reply.send(result);
            wake();
            None
        }
        JobKind::SelectedText(job) => {
            let result = store
                .get_or_open(shared, &job.path)
                .map_err(|error| error.to_string())
                .and_then(|entry| {
                    crate::page_ops::selected_text(
                        &entry.document,
                        job.page_index,
                        job.start,
                        job.end,
                        job.whole_page,
                    )
                });
            let _ = job.reply.send(result);
            (job.wake)();
            None
        }
        JobKind::PageImage(job) => {
            // Página em pixels só serve a OCR e salvar imagem:
            // cópia proibida bloqueia aqui também, mesmo se o
            // arquivo foi trocado depois da conferência da tela.
            let result = store
                .get_or_open(shared, &job.path)
                .map_err(|error| error.to_string())
                .and_then(|entry| {
                    if !crate::page_ops::copy_allowed(&entry.document) {
                        return Err(crate::page_ops::copy_denied_message());
                    }
                    crate::page_ops::render_page_image(
                        &entry.document,
                        job.page_index,
                        job.scale,
                        job.rotation,
                    )
                });
            let _ = job.reply.send(result);
            (job.wake)();
            None
        }
        JobKind::ForgetDocument { path } => {
            store.forget(shared, &path);
            None
        }
        #[cfg(test)]
        JobKind::PanicForTest(reply) => {
            // O pânico é capturado pelo laço do serviço, que responde
            // erro a quem pediu página e continua vivo. Aqui só
            // registramos que ele aconteceu antes de panicar.
            let _ = reply.send(Err("test panic".to_string()));
            panic!("Poppler service test panic");
        }
    }
}

/// Sumário com cache por documento.
fn execute_outline(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: Option<OwnerKey>,
    job: MetadataJob<crate::engine::DocumentOutline>,
) {
    let owner = owner.expect("outline has owner");
    let result = if is_current(shared, owner, WorkKind::Outline, job.generation) {
        store
            .get_or_open(shared, &job.path)
            .map_err(|error| error.to_string())
            .map(|entry| match &entry.outline {
                Some(cached) => {
                    shared.note_metadata_hit();
                    cached.clone()
                }
                None => {
                    let entries = crate::engine::document_outline(&entry.document);
                    entry.outline = Some(entries.clone());
                    entries
                }
            })
    } else {
        Err(crate::i18n::tr("Reading the outline cancelled."))
    };
    let _ = job.reply.send(result);
    (job.wake)();
}

/// Propriedades com cache por documento.
fn execute_properties(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: Option<OwnerKey>,
    job: MetadataJob<Vec<(String, String)>>,
) {
    let owner = owner.expect("properties has owner");
    let result = if is_current(shared, owner, WorkKind::Properties, job.generation) {
        let path = job.path.clone();
        store
            .get_or_open(shared, &path)
            .map_err(|error| error.to_string())
            .map(|entry| match &entry.properties {
                Some(cached) => {
                    shared.note_metadata_hit();
                    cached.clone()
                }
                None => {
                    let properties =
                        crate::engine::document_properties(&entry.document, &path, entry.encrypted);
                    entry.properties = Some(properties.clone());
                    properties
                }
            })
    } else {
        Err(crate::i18n::tr("Reading the properties cancelled."))
    };
    let _ = job.reply.send(result);
    (job.wake)();
}

/// Fatia de impressão: devolve a continuação quando faltam folhas.
fn execute_print_sheets(
    shared: &Shared,
    store: &mut DocumentStore,
    mut job: PrintSheetsJob,
) -> Option<JobKind> {
    if job.cancel.load(Ordering::Relaxed) {
        if let Some(reply) = job.reply.take() {
            let _ = reply.send(Err(crate::i18n::tr("Printing cancelled by the user.")));
        }
        return None;
    }
    if Instant::now() >= job.deadline {
        if let Some(reply) = job.reply.take() {
            let _ = reply.send(Err(crate::i18n::tr("Printing time limit exceeded.")));
        }
        return None;
    }
    let source = job.source.clone();
    let result = store
        .get_or_open(shared, &source)
        .map_err(|error| crate::printing::print_open_error(&error))
        .and_then(|entry| crate::printing::print_sheets_slice(&entry.document, &mut job));
    match result {
        Ok(true) => Some(JobKind::PrintSheets(job)),
        Ok(false) => {
            if let Some(reply) = job.reply.take() {
                let info = crate::printing::RenderedInfo {
                    sheets: job.sheets.len() as u32,
                    uniform_landscape: if job.mixed {
                        None
                    } else {
                        job.uniform_landscape
                    },
                };
                let _ = reply.send(Ok(info));
            }
            None
        }
        Err(message) => {
            if let Some(reply) = job.reply.take() {
                let _ = reply.send(Err(message));
            }
            None
        }
    }
}

/// Prévia de folha do diálogo de impressão.
fn execute_print_preview(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: Option<OwnerKey>,
    job: PrintPreviewJob,
) {
    // Prévia velha (controle mexeu de novo, diálogo fechou,
    // clicou Imprimir): nem renderiza. É a coalescência na
    // fila — antes o trabalho rodava inteiro e só o
    // resultado era descartado na interface.
    let stale = owner.is_some_and(|owner| {
        job.generation != 0 && !is_current(shared, owner, WorkKind::PrintPreview, job.generation)
    });
    let result = if stale {
        Err(crate::i18n::tr("Preview cancelled."))
    } else {
        store
            .get_or_open(shared, &job.path)
            .map_err(|error| crate::printing::print_open_error(&error))
            .and_then(|entry| {
                crate::printing::preview_sheet(
                    &entry.document,
                    entry.page_count,
                    &job.options,
                    job.sheet_index,
                    job.max_dimension_px,
                    &entry.cached_rasters,
                )
            })
    };
    let _ = job.reply.send(result);
    if let Some(wake) = job.wake {
        wake();
    }
}

/// Miniatura de uma página, numa thread do pool (cancelada se a
/// geração passou).
pub(crate) fn execute_thumbnail(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: OwnerKey,
    job: crate::service_jobs::ThumbnailJob,
) {
    let result = if is_current(shared, owner, WorkKind::Thumbnail, job.generation) {
        store
            .get_or_open(shared, &job.path)
            .map_err(|error| crate::engine::ThumbnailError::Failed(error.to_string()))
            .and_then(|entry| {
                // Página lembrada em disco serve de miniatura
                // reduzida: sem decodificar a capa de novo no
                // pool, competindo com a página principal.
                if crate::page_cache::enabled()
                    && !entry.encrypted
                    && crate::page_ops::copy_allowed(&entry.document)
                {
                    if let (Some(dir), Some(fingerprint)) =
                        (crate::page_cache::cache_dir(), entry.fingerprint)
                    {
                        if let Some(raster) = crate::page_cache::load(
                            &dir,
                            &job.path,
                            fingerprint,
                            job.page_index,
                            job.rotation,
                        ) {
                            if let Some(thumbnail) = crate::engine::thumbnail_from_cached(
                                &entry.document,
                                &raster,
                                job.page_index,
                                job.rotation,
                                job.max_edge_px,
                            ) {
                                return thumbnail.map_err(crate::engine::ThumbnailError::Failed);
                            }
                        }
                    }
                }
                crate::engine::render_thumbnail(
                    &entry.document,
                    job.page_index,
                    job.rotation,
                    job.max_edge_px,
                )
                .map_err(crate::engine::ThumbnailError::Failed)
            })
    } else {
        // Geração velha: cancelado, não erro da página.
        Err(crate::engine::ThumbnailError::Cancelled)
    };
    let _ = job.reply.send(result);
    (job.wake)();
}

/// Abertura de documento (com senha quando houver).
#[allow(clippy::too_many_arguments)]
fn execute_open(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: Option<OwnerKey>,
    generation: u64,
    path: std::path::PathBuf,
    password: Option<String>,
    reply: std::sync::mpsc::Sender<Result<i32, crate::engine::OpenError>>,
    wake: Option<crate::ui_dispatch::WakeFn>,
) {
    // Geração velha (cancelou/trocou de arquivo enquanto
    // esperava na fila): nem abre, responde cancelado. A
    // abertura já em execução é atômica no Poppler e termina;
    // quem cancelou ignora a resposta pela geração.
    let stale = owner.is_some_and(|owner| {
        generation != 0 && !is_current(shared, owner, WorkKind::Open, generation)
    });
    let result = if stale {
        Err(crate::engine::OpenError::Invalid {
            message: crate::i18n::tr("Opening the document was cancelled."),
            detail: None,
        })
    } else {
        store.open_and_validate(shared, &path, password.as_deref())
    };
    let _ = reply.send(result);
    if let Some(wake) = wake {
        wake();
    }
}
pub(crate) fn is_current(
    shared: &Shared,
    owner: OwnerKey,
    kind: WorkKind,
    generation: u64,
) -> bool {
    shared
        .lock_queue()
        .is_current_generation(owner, kind, generation)
}

fn execute_render(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: Option<OwnerKey>,
    request: RenderRequest,
) {
    let Some(owner) = owner else { return };
    // Caixa do dono cheia de render pronto que a interface ainda
    // não drenou: pré-busca nova seria descartada na entrega, então
    // nem renderiza — a thread principal fica livre para a página que
    // a pessoa está olhando.
    if request.background
        && shared.owner_backlog_bytes(owner) > crate::service_queue::MAX_UNDELIVERED_BYTES / 2
    {
        return;
    }
    // Diagnóstico opt-in (contagem de renders): rolar/dar zoom não
    // pode disparar render por quadro; com a variável ligada cada
    // render de verdade aparece no stderr para conferir.
    let debug_renders = std::env::var_os("BIGPDFVIEW_DEBUG_RENDERS").is_some();
    let render_started = std::time::Instant::now();
    let mut disk_cache_fingerprint = None;
    let mut loaded_disk_scale = None;
    let result = store
        .get_or_open(shared, &request.path)
        .map_err(|error| error.to_string())
        .and_then(|entry| {
            // Página lembrada em disco: reabrir mostra na hora,
            // sem decodificar a imagem da capa de novo. Mesma
            // regra do cache de OCR — documento com senha ou
            // cópia proibida nunca grava nem carrega.
            let remember = crate::page_cache::enabled()
                && !entry.encrypted
                && crate::page_ops::copy_allowed(&entry.document);
            if remember
                && entry
                    .cached_raster_for(request.page_index, request.rotation)
                    .is_none()
            {
                if let (Some(dir), Some(fingerprint)) =
                    (crate::page_cache::cache_dir(), entry.fingerprint)
                {
                    if let Some(raster) = crate::page_cache::load(
                        &dir,
                        &request.path,
                        fingerprint,
                        request.page_index,
                        request.rotation,
                    ) {
                        loaded_disk_scale = Some(raster.scale);
                        entry.insert_raster(raster);
                    }
                }
            }
            let rendered = crate::engine::render_page(
                &entry.document,
                &request,
                entry.cached_raster_for(request.page_index, request.rotation),
            );
            // Explícita e pré-busca viram raster guardado por
            // página: as duas já pagaram o decode, e voltar à
            // página ou abrir a prévia da folha reusa em vez de
            // decodificar a imagem de novo.
            if let Ok(page) = &rendered {
                entry.remember_raster(page);
                // A página que a pessoa está vendo vira a
                // lembrada em disco (fora desta thread):
                // reabrir o documento mostra ela na hora.
                // Pré-busca de vizinha não — ninguém pediu.
                if remember
                    && !request.prefetch
                    && !request.background
                    && !loaded_disk_scale.is_some_and(|scale| scale >= page.scale * 0.97)
                {
                    if let Some(fingerprint) = entry.fingerprint {
                        disk_cache_fingerprint = Some(fingerprint);
                    }
                }
            }
            rendered
        });
    if debug_renders {
        match &result {
            Ok(page) => eprintln!(
                "render page={} zoom={:.3} escala={:.3} prefetch={} em {:?}",
                page.page_index,
                page.zoom,
                page.scale,
                request.prefetch,
                render_started.elapsed()
            ),
            Err(message) => eprintln!("render page={} erro: {message}", request.page_index),
        }
    }
    // Erro de pré-busca de vizinha (inclusive página gigante
    // pulada) não vira diálogo nem toast: ninguém pediu aquela
    // página ainda. Ao chegar nela, o pedido explícito mostra o
    // erro de verdade se houver.
    if request.background && result.is_err() {
        return;
    }
    let response = match result {
        Ok(page) => RenderResult::Page(page),
        Err(message) => RenderResult::Error(RenderError {
            generation: request.generation,
            message,
        }),
    };
    let delivery = {
        let mut queue = shared.lock_queue();
        classify_delivery(&mut queue.jobs, owner, &request, response)
    };
    if let Some(response) = delivery {
        shared.route_event(owner, ServiceEvent::Render(response));
    }
    // Entrega a página antes de copiar pixels para a gravação em disco.
    // O raster em memória já foi guardado acima; não decodifica de novo.
    if let Some(fingerprint) = disk_cache_fingerprint {
        if let Some(raster) = store
            .documents
            .iter()
            .find(|entry| entry.path == request.path && entry.fingerprint == Some(fingerprint))
            .and_then(|entry| entry.cached_raster_for(request.page_index, request.rotation))
        {
            crate::page_cache::save_async(request.path.clone(), fingerprint, raster);
        }
    }
}

/// Uma fatia da busca. `Ok(Some(job))` = continua depois, cedendo a
/// fila; `Ok(None)` = terminou e o evento foi entregue.
fn execute_search_slice(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: OwnerKey,
    mut job: SearchJob,
) -> Result<Option<SearchJob>, ()> {
    let entry = match store.get_or_open(shared, &job.path) {
        Ok(entry) => entry,
        Err(error) => {
            shared.route_event(
                owner,
                ServiceEvent::SearchDone {
                    generation: job.generation,
                    path: job.path.clone(),
                    query: job.query.clone(),
                    pivot_page: job.pivot_page,
                    result: Err(error.to_string()),
                },
            );
            return Ok(None);
        }
    };
    let page_count = *job.page_count.get_or_insert(entry.page_count);
    let query = job.query.trim().to_string();
    if query.is_empty() || page_count <= 0 {
        shared.route_event(
            owner,
            ServiceEvent::SearchDone {
                generation: job.generation,
                path: job.path.clone(),
                query: job.query.clone(),
                pivot_page: job.pivot_page,
                result: Ok(DocumentSearchResult {
                    matches: Vec::new(),
                    truncated: false,
                }),
            },
        );
        return Ok(None);
    }
    let (next_page, truncated) = crate::engine::search_slice(
        &entry.document,
        &query,
        job.options,
        job.next_page,
        page_count,
        &mut job.matches,
        SEARCH_SLICE_PAGES,
        Instant::now() + SEARCH_SLICE_BUDGET,
    );
    job.next_page = next_page;
    // Progresso a cada 25 páginas (e no fim): atualizar a barra a cada
    // página só faz a interface relayoutar à toa.
    if next_page - job.last_progress >= 25 || next_page >= page_count {
        job.last_progress = next_page;
        shared.route_event(
            owner,
            ServiceEvent::SearchProgress {
                generation: job.generation,
                path: job.path.clone(),
                current_page: next_page,
                total_pages: page_count,
            },
        );
    }
    if truncated || next_page >= page_count {
        shared.route_event(
            owner,
            ServiceEvent::SearchDone {
                generation: job.generation,
                path: job.path.clone(),
                query: job.query.clone(),
                pivot_page: job.pivot_page,
                result: Ok(DocumentSearchResult {
                    matches: std::mem::take(&mut job.matches),
                    truncated,
                }),
            },
        );
        Ok(None)
    } else {
        Ok(Some(job))
    }
}

/// Uma fatia da tabela de tamanhos; no fim guarda no documento aberto
/// (calculada uma vez) e entrega a quem pediu.
fn execute_sizes_slice(
    shared: &Shared,
    store: &mut DocumentStore,
    owner: Option<OwnerKey>,
    mut job: PageSizesJob,
) -> Option<PageSizesJob> {
    let entry = match store.get_or_open(shared, &job.path) {
        Ok(entry) => entry,
        Err(error) => {
            deliver_sizes(shared, owner, job, Err(error.to_string()));
            return None;
        }
    };
    if let Some(cached) = &entry.sizes {
        shared.note_metadata_hit();
        let sizes = cached.clone();
        deliver_sizes(shared, owner, job, Ok(sizes));
        return None;
    }
    let page_count = entry.page_count;
    let slice = crate::engine::page_sizes_slice(&entry.document, job.next_page, SIZES_SLICE_PAGES);
    let got = slice.len() as i32;
    job.sizes.extend(slice);
    job.next_page += got;
    if got == 0 || job.next_page >= page_count {
        let sizes = std::mem::take(&mut job.sizes);
        entry.sizes = Some(sizes.clone());
        deliver_sizes(shared, owner, job, Ok(sizes));
        None
    } else {
        Some(job)
    }
}

fn deliver_sizes(
    shared: &Shared,
    owner: Option<OwnerKey>,
    job: PageSizesJob,
    result: Result<Vec<(f64, f64)>, String>,
) {
    match job.reply {
        Some(reply) => {
            let _ = reply.send(result);
        }
        None => {
            if let Some(owner) = owner {
                // Erro vira tabela vazia: a interface limpa a espera e
                // segue com a altura uniforme (comportamento antigo).
                shared.route_event(
                    owner,
                    ServiceEvent::PageSizes {
                        path: job.path.clone(),
                        sizes: result.unwrap_or_default(),
                    },
                );
            }
        }
    }
}

/// Decide o destino de um render pronto quando um pedido explícito
/// mais novo do mesmo dono chegou enquanto ele renderizava:
///
/// - pendente pede exatamente esta página: o render pronto É a
///   resposta (geração atualizada, pendente consumido), sem
///   renderizar de novo;
/// - pendente pede outra e este era explícito: obsoleto, descarta;
/// - companheira/pré-busca sempre entrega (serve ao cache da aba).
fn classify_delivery(
    jobs: &mut std::collections::VecDeque<Job>,
    owner: OwnerKey,
    request: &RenderRequest,
    response: RenderResult,
) -> Option<RenderResult> {
    let pending_position = jobs.iter().position(|job| {
        job.owner == Some(owner)
            && job.priority == Priority::Visible
            && matches!(job.kind, JobKind::Render(_))
    });
    let Some(position) = pending_position else {
        return Some(response);
    };
    let matches_pending = match (&jobs[position].kind, &response) {
        (JobKind::Render(pending), RenderResult::Page(page)) => {
            pending.path == page.path
                && pending.page_index == page.page_index
                && pending.rotation == page.rotation
                && (pending.scale * 1000.0).round() == (page.scale * 1000.0).round()
        }
        _ => false,
    };
    if matches_pending {
        let pending = jobs.remove(position).expect("position checked");
        let generation = match pending.kind {
            JobKind::Render(pending) => pending.generation,
            _ => unreachable!(),
        };
        match response {
            RenderResult::Page(mut page) => {
                page.generation = generation;
                page.prefetch = false;
                Some(RenderResult::Page(page))
            }
            RenderResult::Error(_) => unreachable!(),
        }
    } else if request.prefetch {
        Some(response)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_delivery, Job, OwnerKey};
    use crate::engine::{RenderRequest, RenderResult, RenderedPage};
    use crate::service_queue::Priority;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    fn request(page_index: i32, generation: u64, prefetch: bool) -> RenderRequest {
        RenderRequest {
            owner: 1,
            path: PathBuf::from("/tmp/doc.pdf"),
            page_index,
            scale: 1.0,
            zoom: 1.0,
            device_scale: 1.0,
            rotation: 0,
            generation,
            prefetch,
            background: prefetch,
            fit: None,
        }
    }

    fn page(page_index: i32, generation: u64, prefetch: bool) -> RenderResult {
        RenderResult::Page(RenderedPage {
            generation,
            path: PathBuf::from("/tmp/doc.pdf"),
            scale: 1.0,
            zoom: 1.0,
            device_scale: 1.0,
            rotation: 0,
            prefetch,
            page_index,
            page_count: 10,
            page_width_points: 612.0,
            page_height_points: 792.0,
            width: 612,
            height: 792,
            stride: 612 * 4,
            pixels: Vec::new(),
        })
    }

    #[test]
    fn finished_render_matching_pending_request_is_delivered_not_discarded() {
        let owner = OwnerKey {
            instance: 1,
            owner: 1,
        };
        let mut jobs =
            VecDeque::from([Job::render(owner, Priority::Visible, request(2, 9, false))]);
        let delivery = classify_delivery(&mut jobs, owner, &request(2, 8, true), page(2, 8, true));
        match delivery {
            Some(RenderResult::Page(page)) => {
                assert_eq!(page.generation, 9);
                assert!(!page.prefetch);
            }
            other => panic!("expected delivered page, got {other:?}"),
        }
        assert!(jobs.is_empty(), "pendente consumido");
    }

    #[test]
    fn obsolete_explicit_render_is_dropped_but_prefetch_is_kept() {
        let owner = OwnerKey {
            instance: 1,
            owner: 1,
        };
        let mut jobs =
            VecDeque::from([Job::render(owner, Priority::Visible, request(5, 9, false))]);
        assert!(
            classify_delivery(&mut jobs, owner, &request(2, 8, false), page(2, 8, false)).is_none()
        );
        assert!(
            classify_delivery(&mut jobs, owner, &request(2, 8, true), page(2, 8, true)).is_some()
        );
    }
}
