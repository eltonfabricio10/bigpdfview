//! Os pedidos tipados da fila do serviço Poppler: o que pode ser
//! pedido, por quem, e como responder "cancelado" a quem esperava um
//! pedido que saiu da fila. A execução fica em `service_work`.

use crate::engine::{DocumentTextMatch, OpenError, OutlineEntry, RenderRequest, ThumbnailImage};
use crate::page_ops::{PageTextInfo, SelectedText};
use crate::service_queue::Priority;
use crate::ui_dispatch::WakeFn;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

use std::time::Instant;

/// Dono de um pedido: identificador do serviço + aba/painel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OwnerKey {
    pub(crate) instance: u64,
    pub(crate) owner: u64,
}

/// Trabalhos substituíveis por geração (trocar de termo/documento
/// cancela o anterior do mesmo dono).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WorkKind {
    Search,
    Thumbnail,
    Outline,
    Properties,
}

pub(crate) struct Job {
    pub(crate) priority: Priority,
    pub(crate) owner: Option<OwnerKey>,
    pub(crate) seq: u64,
    pub(crate) enqueued_at: Instant,
    pub(crate) kind: JobKind,
}

impl Job {
    pub(crate) fn new(priority: Priority, owner: Option<OwnerKey>, kind: JobKind) -> Self {
        Self {
            priority,
            owner,
            seq: 0,
            enqueued_at: Instant::now(),
            kind,
        }
    }

    pub(crate) fn render(owner: OwnerKey, priority: Priority, request: RenderRequest) -> Self {
        Self::new(priority, Some(owner), JobKind::Render(request))
    }

    pub(crate) fn blocking(priority: Priority, kind: JobKind) -> Self {
        Self::new(priority, None, kind)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn search(
        owner: OwnerKey,
        generation: u64,
        path: PathBuf,
        query: String,
        options: poppler::FindFlags,
        pivot_page: i32,
    ) -> Self {
        Self::new(
            Priority::Search,
            Some(owner),
            JobKind::Search(SearchJob {
                generation,
                path,
                query,
                options,
                pivot_page,
                next_page: 0,
                page_count: None,
                matches: Vec::new(),
                last_progress: 0,
            }),
        )
    }

    pub(crate) fn page_sizes_owner(owner: OwnerKey, path: PathBuf) -> Self {
        Self::new(
            Priority::Metadata,
            Some(owner),
            JobKind::PageSizes(PageSizesJob {
                path,
                next_page: 0,
                sizes: Vec::new(),
                reply: None,
            }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn thumbnail(
        owner: OwnerKey,
        generation: u64,
        path: PathBuf,
        page_index: i32,
        rotation: i32,
        max_edge_px: i32,
        reply: mpsc::Sender<Result<ThumbnailImage, String>>,
        wake: WakeFn,
    ) -> Self {
        Self::new(
            Priority::Thumbnail,
            Some(owner),
            JobKind::Thumbnail(ThumbnailJob {
                generation,
                path,
                page_index,
                rotation,
                max_edge_px,
                reply,
                wake,
            }),
        )
    }

    pub(crate) fn outline(
        owner: OwnerKey,
        generation: u64,
        path: PathBuf,
        reply: mpsc::Sender<Result<Vec<OutlineEntry>, String>>,
        wake: WakeFn,
    ) -> Self {
        Self::new(
            Priority::Metadata,
            Some(owner),
            JobKind::Outline(MetadataJob {
                generation,
                path,
                reply,
                wake,
            }),
        )
    }

    pub(crate) fn properties(
        owner: OwnerKey,
        generation: u64,
        path: PathBuf,
        reply: mpsc::Sender<Result<Vec<(String, String)>, String>>,
        wake: WakeFn,
    ) -> Self {
        Self::new(
            Priority::Metadata,
            Some(owner),
            JobKind::Properties(MetadataJob {
                generation,
                path,
                reply,
                wake,
            }),
        )
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        match &self.kind {
            JobKind::Render(request) => Some(&request.path),
            JobKind::Search(job) => Some(&job.path),
            JobKind::Thumbnail(job) => Some(&job.path),
            JobKind::Outline(job) => Some(&job.path),
            JobKind::Properties(job) => Some(&job.path),
            JobKind::PageSizes(job) => Some(&job.path),
            JobKind::Open { path, .. } => Some(path),
            JobKind::Inspect { path, .. } => Some(path),
            JobKind::PrintSheets(job) => Some(&job.source),
            JobKind::PrintPreview { path, .. } => Some(path),
            JobKind::PageInfo(job) => Some(&job.path),
            JobKind::SelectedText(job) => Some(&job.path),
            JobKind::PageImage(job) => Some(&job.path),
            JobKind::ForgetDocument { path } => Some(path),
            #[cfg(test)]
            JobKind::PanicForTest(_) => None,
        }
    }
}

pub(crate) enum JobKind {
    Render(RenderRequest),
    Search(SearchJob),
    Thumbnail(ThumbnailJob),
    Outline(MetadataJob<Vec<OutlineEntry>>),
    Properties(MetadataJob<Vec<(String, String)>>),
    PageSizes(PageSizesJob),
    Open {
        path: PathBuf,
        password: Option<String>,
        reply: mpsc::Sender<Result<i32, OpenError>>,
    },
    Inspect {
        path: PathBuf,
        reply: mpsc::Sender<Result<crate::printing::PdfPrintInfo, OpenError>>,
    },
    PrintSheets(PrintSheetsJob),
    PrintPreview {
        path: PathBuf,
        options: crate::printing::PrintOptions,
        sheet_index: u32,
        max_dimension_px: u32,
        reply: mpsc::Sender<Result<crate::printing::PreviewImage, String>>,
    },
    /// Texto/perm/links da página visível (uso diário).
    PageInfo(PageInfoJob),
    /// Texto de uma seleção (copiar), com permissão conferida.
    SelectedText(SelectedTextJob),
    /// Página em pixels numa escala exata (PNG/OCR).
    PageImage(PageImageJob),
    /// Última aba do caminho fechou: fechar o documento e
    /// esquecer a senha (fechar é trancar).
    ForgetDocument {
        path: PathBuf,
    },
    #[cfg(test)]
    PanicForTest(mpsc::Sender<Result<(), String>>),
}

pub(crate) struct SearchJob {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) query: String,
    pub(crate) options: poppler::FindFlags,
    pub(crate) pivot_page: i32,
    pub(crate) next_page: i32,
    pub(crate) page_count: Option<i32>,
    pub(crate) matches: Vec<DocumentTextMatch>,
    pub(crate) last_progress: i32,
}

pub(crate) struct ThumbnailJob {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) page_index: i32,
    pub(crate) rotation: i32,
    pub(crate) max_edge_px: i32,
    pub(crate) reply: mpsc::Sender<Result<ThumbnailImage, String>>,
    pub(crate) wake: WakeFn,
}

pub(crate) struct MetadataJob<T> {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) reply: mpsc::Sender<Result<T, String>>,
    pub(crate) wake: WakeFn,
}

type SizesReply = mpsc::Sender<Result<Vec<(f64, f64)>, String>>;

pub(crate) struct PageSizesJob {
    pub(crate) path: PathBuf,
    pub(crate) next_page: i32,
    pub(crate) sizes: Vec<(f64, f64)>,
    /// `Some` = quem chamou espera (impressão); `None` = evento do dono.
    pub(crate) reply: Option<SizesReply>,
}

impl PageSizesJob {
    pub(crate) fn blocking(path: PathBuf, reply: SizesReply) -> Self {
        Self {
            path,
            next_page: 0,
            sizes: Vec::new(),
            reply: Some(reply),
        }
    }
}

/// Composição das folhas da impressão raster, uma folha por fatia.
/// A superfície PDF nasce e vive na thread do serviço entre fatias.
pub(crate) struct PrintSheetsJob {
    pub(crate) source: PathBuf,
    pub(crate) destination: PathBuf,
    pub(crate) options: crate::printing::PrintOptions,
    pub(crate) sheets: Vec<Vec<i32>>,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) deadline: Instant,
    pub(crate) reply: Option<mpsc::Sender<Result<crate::printing::RenderedInfo, String>>>,
    pub(crate) next_sheet: usize,
    pub(crate) surface: Option<cairo::PdfSurface>,
    pub(crate) uniform_landscape: Option<bool>,
    pub(crate) mixed: bool,
}

// SAFETY: a superfície Cairo deste trabalho só é criada e usada na
// thread do serviço (entre fatias ela fica guardada na fila, sem uso).
// O pedido nasce sem superfície; quem espera (thread de impressão) só
// recebe o resultado final pelo canal.
unsafe impl Send for PrintSheetsJob {}

pub(crate) struct PageInfoJob {
    pub(crate) path: PathBuf,
    pub(crate) page_index: i32,
    pub(crate) reply: mpsc::Sender<Result<PageTextInfo, String>>,
    pub(crate) wake: WakeFn,
}

pub(crate) struct SelectedTextJob {
    pub(crate) path: PathBuf,
    pub(crate) page_index: i32,
    pub(crate) start: (f64, f64),
    pub(crate) end: (f64, f64),
    pub(crate) reply: mpsc::Sender<Result<SelectedText, String>>,
    pub(crate) wake: WakeFn,
}

pub(crate) struct PageImageJob {
    pub(crate) path: PathBuf,
    pub(crate) page_index: i32,
    pub(crate) scale: f64,
    pub(crate) rotation: i32,
    pub(crate) reply: mpsc::Sender<Result<ThumbnailImage, String>>,
    pub(crate) wake: WakeFn,
}

/// Responde "cancelado" a quem esperava um pedido que saiu da fila sem
/// executar, para nenhum tratador da interface ficar pendurado.
pub(crate) fn cancel_job(job: Job) {
    match job.kind {
        JobKind::Thumbnail(job) => {
            let _ = job.reply.send(Err("Miniatura cancelada.".to_string()));
            (job.wake)();
        }
        JobKind::Outline(job) => {
            let _ = job
                .reply
                .send(Err("Leitura do sumário cancelada.".to_string()));
            (job.wake)();
        }
        JobKind::Properties(job) => {
            let _ = job
                .reply
                .send(Err("Leitura das propriedades cancelada.".to_string()));
            (job.wake)();
        }
        JobKind::PageSizes(job) => {
            if let Some(reply) = job.reply {
                let _ = reply.send(Err("Leitura dos tamanhos cancelada.".to_string()));
            }
        }
        JobKind::Open { reply, .. } => {
            let _ = reply.send(Err(OpenError::Invalid {
                message: "O serviço de PDF foi encerrado.".to_string(),
                detail: None,
            }));
        }
        JobKind::Inspect { reply, .. } => {
            let _ = reply.send(Err(OpenError::Invalid {
                message: "O serviço de PDF foi encerrado.".to_string(),
                detail: None,
            }));
        }
        JobKind::PrintSheets(job) => {
            if let Some(reply) = job.reply {
                let _ = reply.send(Err("Impressão cancelada pelo usuário.".to_string()));
            }
        }
        JobKind::PrintPreview { reply, .. } => {
            let _ = reply.send(Err("Prévia cancelada.".to_string()));
        }
        JobKind::PageInfo(job) => {
            let _ = job
                .reply
                .send(Err("Leitura da página cancelada.".to_string()));
            (job.wake)();
        }
        JobKind::SelectedText(job) => {
            let _ = job.reply.send(Err("Cópia cancelada.".to_string()));
            (job.wake)();
        }
        JobKind::PageImage(job) => {
            let _ = job
                .reply
                .send(Err("Geração da imagem cancelada.".to_string()));
            (job.wake)();
        }
        JobKind::Render(_) | JobKind::Search(_) | JobKind::ForgetDocument { .. } => {}
        #[cfg(test)]
        JobKind::PanicForTest(reply) => {
            let _ = reply.send(Err("cancelado".to_string()));
        }
    }
}
