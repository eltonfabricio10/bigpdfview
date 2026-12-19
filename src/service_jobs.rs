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
    /// Abertura assíncrona de uma aba: pedido novo substitui o
    /// anterior ainda na fila (cancelar/trocar de arquivo).
    Open,
    /// Prévia da folha de impressão: mudança de controle substitui
    /// a prévia velha ainda na fila, sem renderizar o que ninguém
    /// mais quer ver.
    PrintPreview,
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
            JobKind::PrintPreview(job) => Some(&job.path),
            JobKind::PageInfo(job) => Some(&job.path),
            JobKind::TextSurvey { path, .. } => Some(path),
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
        /// Geração da abertura assíncrona (0 no caminho síncrono):
        /// geração velha na fila nem abre o documento.
        generation: u64,
        path: PathBuf,
        password: Option<String>,
        reply: mpsc::Sender<Result<i32, OpenError>>,
        wake: Option<WakeFn>,
    },
    Inspect {
        path: PathBuf,
        reply: mpsc::Sender<Result<crate::printing::PdfPrintInfo, OpenError>>,
    },
    PrintSheets(PrintSheetsJob),
    PrintPreview(PrintPreviewJob),
    /// Texto/perm/links da página visível (uso diário).
    PageInfo(PageInfoJob),
    /// Amostragem de texto do arquivo inteiro (oferta de OCR).
    TextSurvey {
        path: PathBuf,
        reply: mpsc::Sender<Result<bool, String>>,
        wake: WakeFn,
    },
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

/// Prévia de uma folha da impressão, com dono e geração: o diálogo
/// coalesce mudanças de controle cancelando a prévia velha na fila,
/// e o envio (prioridade maior) passa na frente dela.
pub(crate) struct PrintPreviewJob {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) options: crate::printing::PrintOptions,
    pub(crate) sheet_index: u32,
    pub(crate) max_dimension_px: u32,
    pub(crate) reply: mpsc::Sender<Result<crate::printing::PreviewImage, String>>,
    pub(crate) wake: Option<WakeFn>,
}

pub(crate) struct PageInfoJob {
    pub(crate) path: PathBuf,
    pub(crate) page_index: i32,
    /// Quem pediu esta página: pedido duplicado na fila funde a
    /// resposta aqui em vez de extrair texto/links duas vezes (e
    /// sem cancelar quem pediu primeiro, que pode ser o portão de
    /// permissão de cópia esperando a resposta).
    pub(crate) replies: Vec<(mpsc::Sender<Result<PageTextInfo, String>>, WakeFn)>,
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
        JobKind::Open { reply, wake, .. } => {
            let _ = reply.send(Err(OpenError::Invalid {
                message: "A abertura do documento foi cancelada.".to_string(),
                detail: None,
            }));
            if let Some(wake) = wake {
                wake();
            }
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
        JobKind::PrintPreview(job) => {
            let _ = job.reply.send(Err("Prévia cancelada.".to_string()));
            if let Some(wake) = job.wake {
                wake();
            }
        }
        JobKind::TextSurvey { reply, wake, .. } => {
            let _ = reply.send(Err("Amostragem de texto cancelada.".to_string()));
            wake();
        }
        JobKind::PageInfo(job) => {
            for (reply, wake) in job.replies {
                let _ = reply.send(Err("Leitura da página cancelada.".to_string()));
                wake();
            }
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

/// Quem responde "falha interna" se o pedido panicar na thread do
/// serviço. Antes só o render recebia erro: pânico em PageInfo,
/// cópia, imagem, busca ou miniatura derrubava o canal e quem
/// esperava ficava no escuro ("Gerando a imagem…" para sempre).
/// Os remetentes são clonados antes de executar; se a resposta já
/// tinha saído quando o pânico veio, o segundo envio só falha em
/// silêncio no canal, sem efeito na interface.
/// Resposta de erro pronta para entregar se o trabalho entrar em
/// pânico no serviço (quem esperava não fica esperando para sempre).
pub(crate) type PanicResponder = Box<dyn FnOnce(&crate::service_queue::Shared)>;

pub(crate) fn panic_responder(job: &Job) -> Option<PanicResponder> {
    use crate::engine::{RenderError, RenderResult};
    use crate::service_queue::ServiceEvent;
    let owner = job.owner;
    match &job.kind {
        JobKind::Render(request) => {
            let (owner, generation) = (owner?, request.generation);
            Some(Box::new(move |shared| {
                shared.route_event(
                    owner,
                    ServiceEvent::Render(RenderResult::Error(RenderError {
                        generation,
                        message: "A página não pôde ser exibida (falha interna ao ler o PDF). Tente de novo; se continuar, feche e reabra o documento."
                            .to_string(),
                    })),
                );
            }))
        }
        JobKind::Search(job) => {
            let (owner, generation, path, query, pivot) = (
                owner?,
                job.generation,
                job.path.clone(),
                job.query.clone(),
                job.pivot_page,
            );
            Some(Box::new(move |shared| {
                shared.route_event(
                    owner,
                    ServiceEvent::SearchDone {
                        generation,
                        path,
                        query,
                        pivot_page: pivot,
                        result: Err(
                            "A busca foi interrompida por uma falha interna ao ler o PDF. Tente de novo."
                                .to_string(),
                        ),
                    },
                );
            }))
        }
        JobKind::Thumbnail(job) => {
            let (reply, wake) = (job.reply.clone(), job.wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "A miniatura não pôde ser gerada (falha interna ao ler o PDF).".to_string(),
                ));
                wake();
            }))
        }
        JobKind::Outline(job) => {
            let (reply, wake) = (job.reply.clone(), job.wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "O sumário não pôde ser lido (falha interna ao ler o PDF).".to_string(),
                ));
                wake();
            }))
        }
        JobKind::Properties(job) => {
            let (reply, wake) = (job.reply.clone(), job.wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "As propriedades não puderam ser lidas (falha interna ao ler o PDF)."
                        .to_string(),
                ));
                wake();
            }))
        }
        JobKind::PageSizes(job) => {
            let (reply, path) = (job.reply.clone(), job.path.clone());
            Some(Box::new(move |shared| match reply {
                Some(reply) => {
                    let _ = reply.send(Err(
                        "Os tamanhos das páginas não puderam ser lidos (falha interna ao ler o PDF)."
                            .to_string(),
                    ));
                }
                None => {
                    if let Some(owner) = owner {
                        shared.route_event(
                            owner,
                            ServiceEvent::PageSizes {
                                path,
                                sizes: Vec::new(),
                            },
                        );
                    }
                }
            }))
        }
        JobKind::Open { reply, wake, .. } => {
            let (reply, wake) = (reply.clone(), wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(OpenError::Invalid {
                    message:
                        "O documento não pôde ser aberto (falha interna ao ler o PDF). Tente de novo."
                            .to_string(),
                    detail: None,
                }));
                if let Some(wake) = wake {
                    wake();
                }
            }))
        }
        JobKind::Inspect { reply, .. } => {
            let reply = reply.clone();
            Some(Box::new(move |_| {
                let _ = reply.send(Err(OpenError::Invalid {
                    message:
                        "O documento não pôde ser inspecionado para impressão (falha interna ao ler o PDF)."
                            .to_string(),
                    detail: None,
                }));
            }))
        }
        JobKind::PrintSheets(job) => {
            let reply = job.reply.clone()?;
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "A renderização para impressão foi interrompida por uma falha interna ao ler o PDF."
                        .to_string(),
                ));
            }))
        }
        JobKind::PrintPreview(job) => {
            let (reply, wake) = (job.reply.clone(), job.wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "A prévia não pôde ser gerada (falha interna ao ler o PDF).".to_string(),
                ));
                if let Some(wake) = wake {
                    wake();
                }
            }))
        }
        JobKind::TextSurvey { reply, wake, .. } => {
            let reply = reply.clone();
            let wake = wake.clone();
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "O documento não pôde ser lido (falha interna ao ler o PDF).".to_string(),
                ));
                wake();
            }))
        }
        JobKind::PageInfo(job) => {
            let replies = job.replies.clone();
            Some(Box::new(move |_| {
                for (reply, wake) in replies {
                    let _ = reply.send(Err(
                        "A página não pôde ser lida (falha interna ao ler o PDF).".to_string(),
                    ));
                    wake();
                }
            }))
        }
        JobKind::SelectedText(job) => {
            let (reply, wake) = (job.reply.clone(), job.wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "O texto não pôde ser copiado (falha interna ao ler o PDF).".to_string(),
                ));
                wake();
            }))
        }
        JobKind::PageImage(job) => {
            let (reply, wake) = (job.reply.clone(), job.wake.clone());
            Some(Box::new(move |_| {
                let _ = reply.send(Err(
                    "A imagem da página não pôde ser gerada (falha interna ao ler o PDF)."
                        .to_string(),
                ));
                wake();
            }))
        }
        JobKind::ForgetDocument { .. } => None,
        #[cfg(test)]
        JobKind::PanicForTest(_) => None,
    }
}
