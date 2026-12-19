//! Serviço Poppler único (Fase 3): uma thread dona de tudo que é Poppler.
//!
//! Antes, cada parte do programa abria o documento por conta própria
//! (render, busca, miniaturas, sumário, propriedades, tamanhos,
//! impressão), todas atrás de um lock global sem prioridade de verdade:
//! documento frio parseado de novo a cada miniatura, busca segurando a
//! virada de página, respostas coletadas por poll/timer.
//!
//! Agora há uma thread só, dona dos documentos abertos (cache pequeno,
//! 2 documentos, o menos usado sai), com uma fila de pedidos tipados
//! por prioridade:
//!
//! 1. página principal (a que a pessoa está olhando / abrindo);
//! 2. página companheira visível (duas páginas, faixa do contínuo);
//! 3. impressão (inspecionar, compor folhas, prévia) — o caminho rápido
//!    ao CUPS nem passa por aqui, continua enviando o PDF original;
//! 4. pré-busca das páginas vizinhas (±2);
//! 5. miniaturas visíveis da barra;
//! 6. metadados (tamanhos, sumário, propriedades — calculados uma vez
//!    e guardados no documento aberto);
//! 7. busca no documento, fatiada: cada fatia volta para o fim da fila
//!    e cede lugar a qualquer pedido acima.
//!
//! Respostas são roteadas ao dono (aba/painel) que pediu e acordam a
//! interface por evento (`ui_dispatch`), sem poll. Fechar uma aba
//! cancela os pedidos dela sem afetar as outras.
//!
//! O serviço é único no processo: `PopplerService::new()` devolve um
//! identificador (handle) para o mesmo serviço global. Isso mantém a
//! garantia antiga do lock — só uma thread toca o Poppler — sem lock:
//! a thread dona é a única que chama o Poppler, e os documentos nascem
//! e morrem nela.

use crate::document_store::DocumentStore;
use crate::engine::{
    normalize_rotation, sanitize_request_scale, OpenError, OutlineEntry, RenderError,
    RenderRequest, RenderResult, ThumbnailImage,
};
use crate::service_jobs::{Job, JobKind, OwnerKey, WorkKind};
use crate::service_queue::{OwnerRoute, Priority, Shared};
pub use crate::service_queue::{PrefetchRequest, ServiceEvent};
use crate::service_work::execute;
use crate::ui_dispatch::WakeFn;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

fn global_shared() -> Arc<Shared> {
    static GLOBAL: OnceLock<Arc<Shared>> = OnceLock::new();
    GLOBAL.get_or_init(|| Arc::new(Shared::new())).clone()
}

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

const MAX_PENDING_PREFETCHES: usize = 4;
const MAX_PENDING_COMPANIONS: usize = 4;
const MAX_TOTAL_PREFETCHES: usize = 12;
const MAX_PENDING_THUMBNAILS: usize = 32;

/// Identificador do serviço Poppler único. Vários identificadores
/// apontam para o mesmo serviço (a thread é uma só); cada um tem seu
/// espaço de donos, para fechar um não cancelar o trabalho do outro.
pub struct PopplerService {
    shared: Arc<Shared>,
    instance: u64,
    owners: Mutex<HashSet<u64>>,
}

impl PopplerService {
    pub fn new() -> Result<Self, std::io::Error> {
        let service = Self {
            shared: global_shared(),
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            owners: Mutex::new(HashSet::new()),
        };
        service.ensure_worker()?;
        Ok(service)
    }

    /// O serviço único do programa, compartilhado.
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<PopplerService>> = OnceLock::new();
        GLOBAL
            .get_or_init(|| Arc::new(PopplerService::new().expect("iniciar o serviço Poppler")))
            .clone()
    }

    fn owner_key(&self, owner: u64) -> OwnerKey {
        OwnerKey {
            instance: self.instance,
            owner,
        }
    }

    fn ensure_worker(&self) -> Result<(), std::io::Error> {
        if self.shared.worker_alive.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.shared.lock_queue().stopped {
            return Err(std::io::Error::other("o serviço Poppler foi encerrado"));
        }
        // Marca antes de subir a thread para dois identificadores não
        // subirem duas threads donas ao mesmo tempo.
        if self
            .shared
            .worker_alive
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return Ok(());
        }
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("gpdfview-poppler".into())
            .spawn(move || worker_loop(shared))
        {
            Ok(_) => Ok(()),
            Err(error) => {
                self.shared.worker_alive.store(false, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    /// Verdadeiro enquanto a thread do serviço está viva.
    pub fn worker_alive(&self) -> bool {
        self.shared.worker_alive.load(Ordering::Relaxed)
    }

    /// Reinicia a thread do serviço se ela morreu (pânico fora de um
    /// pedido). A fila e as rotas dos donos sobrevivem: o trabalho
    /// enfileirado é retomado pela thread nova.
    pub fn restart_worker(&self) -> Result<(), String> {
        if self.worker_alive() {
            return Ok(());
        }
        self.ensure_worker()
            .map_err(|error| format!("Não foi possível reiniciar o serviço de PDF: {error}"))
    }

    /// Registra uma aba/painel como dono de respostas, com o acorde que
    /// acorda a interface dele. Idempotente; atualiza o acorde.
    pub fn register_owner(&self, owner: u64, wake: Option<WakeFn>) {
        self.owners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(owner);
        let mut queue = self.shared.lock_queue();
        let key = self.owner_key(owner);
        match queue.routes.get_mut(&key) {
            Some(route) => {
                if wake.is_some() {
                    route.wake = wake;
                }
            }
            None => {
                let (sender, receiver) = mpsc::channel();
                queue.routes.insert(
                    key,
                    OwnerRoute {
                        sender,
                        receiver: Some(receiver),
                        wake,
                        undelivered: 0,
                    },
                );
            }
        }
    }

    /// Fecha um dono (aba fechada): cancela os pedidos dele e descarta
    /// respostas tardias. As outras abas não são afetadas.
    pub fn unregister_owner(&self, owner: u64) {
        self.owners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&owner);
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.remove_owner_jobs(key);
        queue.routes.remove(&key);
        queue
            .latest_generation
            .retain(|(route_owner, _), _| *route_owner != key);
        self.shared.wake_worker.notify_one();
    }

    /// Encerra este identificador: cancela o trabalho dos donos dele.
    /// A thread do serviço continua para os outros identificadores.
    #[cfg(test)]
    pub fn shutdown(&self) {
        let owners: Vec<u64> = self
            .owners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .collect();
        for owner in owners {
            self.unregister_owner(owner);
        }
    }

    /// Encerra o serviço inteiro (fechar o programa): a thread dona
    /// fecha os documentos e sai.
    pub fn shutdown_service(&self) {
        let mut queue = self.shared.lock_queue();
        queue.stopped = true;
        queue.jobs.clear();
        self.shared.wake_worker.notify_one();
    }

    /// Última aba deste caminho fechou: o serviço fecha o
    /// documento e esquece a senha dele (fechar é trancar;
    /// reabrir pede a senha de novo). Prioridade da página
    /// visível e ordem da fila garantem que roda antes de uma
    /// reabertura pedida depois.
    pub fn forget_document(&self, path: PathBuf) {
        let job = Job::new(Priority::Visible, None, JobKind::ForgetDocument { path });
        let _ = self.shared.submit(job);
    }

    /// Descarta o trabalho enfileirado de um dono (documento fechado ou
    /// trocado na aba) e devolve uma geração nova.
    pub fn invalidate(&self, owner: u64) -> u64 {
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.remove_owner_jobs(key);
        self.shared.wake_worker.notify_one();
        generation
    }

    /// Descarta só o pedido explícito pendente do dono (navegou para
    /// página em cache): companheiras e pré-busca continuam úteis.
    pub fn cancel_explicit(&self, owner: u64) {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.jobs.retain(|job| {
            !(job.owner == Some(key)
                && job.priority == Priority::Visible
                && matches!(job.kind, JobKind::Render(_)))
        });
        self.shared.wake_worker.notify_one();
    }

    /// Cancela a busca enfileirada/em fatias de um dono (termo apagado,
    /// documento trocado). A fatia em execução termina e a continuação
    /// é descartada pela geração.
    pub fn cancel_search(&self, owner: u64) {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.take_where(|job| job.owner == Some(key) && matches!(job.kind, JobKind::Search(_)));
        queue.note_generation(key, WorkKind::Search, u64::MAX);
        self.shared.wake_worker.notify_one();
    }

    /// O arquivo mudou no disco: trabalho de fundo dele está velho e o
    /// documento aberto precisa reabrir antes do próximo pedido.
    pub fn reload_document(&self, path: &Path) {
        let mut queue = self.shared.lock_queue();
        queue.reload_paths.insert(path.to_path_buf());
        for job in queue.take_where(|job| {
            matches!(
                job.priority,
                Priority::Companion | Priority::Prefetch | Priority::Thumbnail
            ) && job.path() == Some(path)
        }) {
            crate::service_work::cancel_job(job);
        }
        self.shared.wake_worker.notify_one();
    }

    /// Pede a página principal de um dono (prioridade máxima). Um
    /// pedido novo do mesmo dono substitui o explícito pendente dele;
    /// companheiras/pré-busca que ainda servem sobrevivem.
    pub fn request(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        zoom: f64,
        device_scale: f64,
        rotation: i32,
    ) -> u64 {
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let request = RenderRequest {
            owner,
            path,
            page_index,
            scale: sanitize_request_scale(zoom * device_scale),
            zoom,
            device_scale,
            rotation: normalize_rotation(rotation),
            generation,
            prefetch: false,
        };
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        if queue.stopped {
            return generation;
        }
        queue.jobs.retain(|job| {
            if job.owner != Some(key) {
                return true;
            }
            match &job.kind {
                JobKind::Render(queued) if job.priority == Priority::Visible => false,
                JobKind::Render(queued) => {
                    queued.path == request.path
                        && queued.rotation == request.rotation
                        && (queued.scale * 1000.0).round() == (request.scale * 1000.0).round()
                }
                _ => true,
            }
        });
        queue.push(Job::render(key, Priority::Visible, request));
        self.shared.wake_worker.notify_one();
        generation
    }

    /// Enfileira páginas companheiras visíveis ou vizinhas ±2 de um
    /// dono, com teto por dono e deduplicação contra a fila e o pedido
    /// em execução.
    pub fn prefetch(&self, request: &PrefetchRequest, page_indices: &[i32]) {
        let key = self.owner_key(request.owner);
        let priority = if request.visible_companion {
            Priority::Companion
        } else {
            Priority::Prefetch
        };
        let mut queue = self.shared.lock_queue();
        if queue.stopped {
            return;
        }
        for &page_index in page_indices {
            let candidate = RenderRequest {
                owner: request.owner,
                path: request.path.clone(),
                page_index,
                scale: sanitize_request_scale(request.zoom * request.device_scale),
                zoom: request.zoom,
                device_scale: request.device_scale,
                rotation: normalize_rotation(request.rotation),
                generation: request.generation,
                prefetch: true,
            };
            let duplicate = queue
                .jobs
                .iter()
                .any(|job| matches!(&job.kind, JobKind::Render(queued) if job.owner == Some(key) && queued.same_page_as(&candidate)))
                || queue
                    .in_flight
                    .as_ref()
                    .is_some_and(|in_flight| in_flight.owner == request.owner && in_flight.same_page_as(&candidate));
            if duplicate {
                continue;
            }
            queue.push(Job::render(key, priority, candidate));
            // Teto por dono (e total da pré-busca): o mais antigo sai.
            let (limit, total_limit) = if request.visible_companion {
                (MAX_PENDING_COMPANIONS, usize::MAX)
            } else {
                (MAX_PENDING_PREFETCHES, MAX_TOTAL_PREFETCHES)
            };
            loop {
                let own = queue
                    .jobs
                    .iter()
                    .filter(|job| job.owner == Some(key) && job.priority == priority)
                    .count();
                let total = queue
                    .jobs
                    .iter()
                    .filter(|job| job.priority == priority)
                    .count();
                if own <= limit && total <= total_limit {
                    break;
                }
                let Some(position) = queue.jobs.iter().position(|job| {
                    job.priority == priority
                        && (own > limit && job.owner == Some(key) || own <= limit)
                }) else {
                    break;
                };
                queue.jobs.remove(position);
            }
        }
        self.shared.wake_worker.notify_one();
    }

    /// Busca fatiada no documento de um dono. Uma busca nova substitui
    /// a anterior do mesmo dono (geração); o resultado e o progresso
    /// voltam como eventos do dono.
    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &self,
        owner: u64,
        generation: u64,
        path: PathBuf,
        query: String,
        options: poppler::FindFlags,
        pivot_page: i32,
    ) {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        if queue.stopped {
            return;
        }
        queue.note_generation(key, WorkKind::Search, generation);
        queue.take_where(|job| job.owner == Some(key) && matches!(job.kind, JobKind::Search(_)));
        queue.push(Job::search(
            key, generation, path, query, options, pivot_page,
        ));
        self.shared.wake_worker.notify_one();
    }

    /// Tabela de tamanhos de página de um dono (fatiada, cacheada no
    /// documento aberto). O resultado volta como evento do dono.
    pub fn page_sizes(&self, owner: u64, path: PathBuf) {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        if queue.stopped {
            return;
        }
        queue.take_where(|job| job.owner == Some(key) && matches!(job.kind, JobKind::PageSizes(_)));
        queue.push(Job::page_sizes_owner(key, path));
        self.shared.wake_worker.notify_one();
    }

    /// Miniatura de uma página (prioridade atrás da página principal,
    /// companheira, impressão e pré-busca). A resposta volta pelo canal
    /// devolvido e o acorde acorda quem pediu; geração velha (barra
    /// refeita, documento trocado) é descartada na fila.
    #[allow(clippy::too_many_arguments)]
    pub fn thumbnail(
        &self,
        owner: u64,
        generation: u64,
        path: PathBuf,
        page_index: i32,
        rotation: i32,
        max_edge_px: i32,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<ThumbnailImage, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.note_generation(key, WorkKind::Thumbnail, generation);
        if queue.stopped {
            let _ = sender.send(Err("O serviço de PDF foi encerrado.".to_string()));
            return receiver;
        }
        queue.push(Job::thumbnail(
            key,
            generation,
            path,
            page_index,
            rotation,
            max_edge_px,
            sender,
            wake,
        ));
        // Teto de miniaturas por dono: rolar rápido pela barra não
        // enfileira centenas de renders; a mais antiga sai (e responde
        // cancelada para quem esperava não ficar pendurado).
        loop {
            let own: Vec<usize> = queue
                .jobs
                .iter()
                .enumerate()
                .filter(|(_, job)| {
                    job.owner == Some(key) && matches!(job.kind, JobKind::Thumbnail(_))
                })
                .map(|(position, _)| position)
                .collect();
            if own.len() <= MAX_PENDING_THUMBNAILS {
                break;
            }
            let dropped = queue.jobs.remove(own[0]).expect("position checked");
            crate::service_work::cancel_job(dropped);
        }
        self.shared.wake_worker.notify_one();
        receiver
    }

    /// Sumário do documento (cacheado no documento aberto).
    pub fn outline(
        &self,
        owner: u64,
        generation: u64,
        path: PathBuf,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<Vec<OutlineEntry>, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.note_generation(key, WorkKind::Outline, generation);
        if queue.stopped {
            let _ = sender.send(Err("O serviço de PDF foi encerrado.".to_string()));
            return receiver;
        }
        for job in queue
            .take_where(|job| job.owner == Some(key) && matches!(job.kind, JobKind::Outline(_)))
        {
            crate::service_work::cancel_job(job);
        }
        queue.push(Job::outline(key, generation, path, sender, wake));
        self.shared.wake_worker.notify_one();
        receiver
    }

    /// Propriedades do documento (cacheadas no documento aberto).
    pub fn properties(
        &self,
        owner: u64,
        generation: u64,
        path: PathBuf,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<Vec<(String, String)>, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.note_generation(key, WorkKind::Properties, generation);
        if queue.stopped {
            let _ = sender.send(Err("O serviço de PDF foi encerrado.".to_string()));
            return receiver;
        }
        for job in queue
            .take_where(|job| job.owner == Some(key) && matches!(job.kind, JobKind::Properties(_)))
        {
            crate::service_work::cancel_job(job);
        }
        queue.push(Job::properties(key, generation, path, sender, wake));
        self.shared.wake_worker.notify_one();
        receiver
    }

    /// Texto/perm/links da página visível (uso diário): prioridade
    /// de companheira — atrás da página principal, na frente do
    /// resto. A resposta acorda quem pediu pelo acorde.
    pub fn page_text_info(
        &self,
        path: PathBuf,
        page_index: i32,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<crate::page_ops::PageTextInfo, String>> {
        let (sender, receiver) = mpsc::channel();
        let job = Job::new(
            Priority::Companion,
            None,
            JobKind::PageInfo(crate::service_jobs::PageInfoJob {
                path,
                page_index,
                reply: sender,
                wake,
            }),
        );
        // Serviço encerrado: o pedido cai, o canal fecha e quem
        // pediu vê o desligamento em vez de esperar para sempre.
        let _ = self.shared.submit(job);
        receiver
    }

    /// Texto de uma seleção para copiar (prioridade máxima: a
    /// pessoa está esperando o Ctrl+C responder).
    pub fn selected_text(
        &self,
        path: PathBuf,
        page_index: i32,
        start: (f64, f64),
        end: (f64, f64),
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<crate::page_ops::SelectedText, String>> {
        let (sender, receiver) = mpsc::channel();
        let job = Job::new(
            Priority::Visible,
            None,
            JobKind::SelectedText(crate::service_jobs::SelectedTextJob {
                path,
                page_index,
                start,
                end,
                reply: sender,
                wake,
            }),
        );
        let _ = self.shared.submit(job);
        receiver
    }

    /// Página em pixels numa escala exata (exportar PNG, OCR):
    /// prioridade de impressão, atrás da página na tela.
    pub fn page_image(
        &self,
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<ThumbnailImage, String>> {
        let (sender, receiver) = mpsc::channel();
        let job = Job::new(
            Priority::Print,
            None,
            JobKind::PageImage(crate::service_jobs::PageImageJob {
                path,
                page_index,
                scale,
                rotation,
                reply: sender,
                wake,
            }),
        );
        let _ = self.shared.submit(job);
        receiver
    }

    /// Drena um evento do dono, se houver. Os receptores vivem com a
    /// interface através de `take_receiver`; aqui é o caminho dos
    /// testes e de quem prefere puxar.
    #[cfg(test)]
    pub fn try_recv(&self, owner: u64) -> Result<ServiceEvent, mpsc::TryRecvError> {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        let Some(route) = queue.routes.get_mut(&key) else {
            return Err(mpsc::TryRecvError::Disconnected);
        };
        // O receptor foi entregue a quem registrou via take_receiver;
        // sem ele, não há o que drenar por aqui.
        match route.receiver.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(event)) => {
                route.undelivered = route.undelivered.saturating_sub(1);
                Ok(event)
            }
            Some(Err(error)) => Err(error),
            None => Err(mpsc::TryRecvError::Empty),
        }
    }

    /// Entrega o receptor de eventos do dono a quem vai drenar (a
    /// interface). Registre o dono antes.
    pub fn take_receiver(&self, owner: u64) -> Option<mpsc::Receiver<ServiceEvent>> {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue
            .routes
            .get_mut(&key)
            .and_then(|route| route.receiver.take())
    }

    /// Marca um evento como drenado pela interface (contagem de
    /// pendências do dono).
    pub fn note_drained(&self, owner: u64, count: usize) {
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        if let Some(route) = queue.routes.get_mut(&key) {
            route.undelivered = route.undelivered.saturating_sub(count);
        }
    }

    // ---- Pedidos síncronos (quem chama espera a resposta) ----
    // Usados pela abertura/validação e pela impressão, que já rodam
    // fora do caminho quente ou precisam da resposta para decidir.
    // Entram na mesma fila, com a prioridade deles: uma página que a
    // pessoa pediu passa na frente de uma impressão enfileirada.

    fn blocking<T>(
        &self,
        priority: Priority,
        make_job: impl FnOnce(mpsc::Sender<T>) -> JobKind,
        stopped: T,
    ) -> T {
        let _ = self.restart_worker();
        let (sender, receiver) = mpsc::channel();
        let job = Job::blocking(priority, make_job(sender));
        if !self.shared.submit(job) {
            return stopped;
        }
        receiver.recv().unwrap_or(stopped)
    }

    /// Valida e abre o documento uma vez só (validação fundida com a
    /// abertura), deixando-o no cache para a primeira página.
    /// Devolve o número de páginas.
    pub fn open_and_validate(&self, path: &Path, password: Option<&str>) -> Result<i32, OpenError> {
        let path = path.to_path_buf();
        let password = password.map(str::to_string);
        self.blocking(
            Priority::Visible,
            move |sender| JobKind::Open {
                path,
                password,
                reply: sender,
            },
            Err(OpenError::Invalid {
                message: "O serviço de PDF foi encerrado.".to_string(),
                detail: None,
            }),
        )
    }

    /// Inspeção para impressão: número de páginas e se o documento
    /// está protegido por senha, sem renderizar.
    pub(crate) fn inspect_blocking(
        &self,
        path: &Path,
    ) -> Result<crate::printing::PdfPrintInfo, OpenError> {
        let path = path.to_path_buf();
        self.blocking(
            Priority::Print,
            move |sender| JobKind::Inspect {
                path,
                reply: sender,
            },
            Err(OpenError::Invalid {
                message: "O serviço de PDF foi encerrado.".to_string(),
                detail: None,
            }),
        )
    }

    /// Tamanhos de todas as páginas (fatiado, cacheado), para a
    /// impressão decidir cópia fiel e para o diálogo.
    pub(crate) fn page_sizes_blocking(&self, path: &Path) -> Result<Vec<(f64, f64)>, String> {
        let path = path.to_path_buf();
        self.blocking(
            Priority::Print,
            move |sender| {
                JobKind::PageSizes(crate::service_work::PageSizesJob::blocking(path, sender))
            },
            Err("O serviço de PDF foi encerrado.".to_string()),
        )
    }

    /// Composição de folhas da impressão raster, fatiada por folha:
    /// entre uma folha e outra, a página principal passa na frente.
    /// Quem chama (thread de impressão) espera o fim, espelhando o
    /// cancelamento dele para o trabalho na fila.
    pub(crate) fn print_sheets_blocking(
        &self,
        job: crate::service_work::PrintSheetsJob,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<crate::printing::RenderedInfo, String> {
        let _ = self.restart_worker();
        let (sender, receiver) = mpsc::channel();
        let mut job = job;
        job.reply = Some(sender);
        let job_cancel = job.cancel.clone();
        if !self
            .shared
            .submit(Job::blocking(Priority::Print, JobKind::PrintSheets(job)))
        {
            return Err("O serviço de PDF foi encerrado.".to_string());
        }
        loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::Relaxed) {
                        job_cancel.store(true, Ordering::Relaxed);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("A renderização para impressão foi interrompida.".to_string());
                }
            }
        }
    }

    /// Prévia de uma folha da impressão.
    pub(crate) fn print_preview_blocking(
        &self,
        path: &Path,
        options: crate::printing::PrintOptions,
        sheet_index: u32,
        max_dimension_px: u32,
    ) -> Result<crate::printing::PreviewImage, String> {
        let path = path.to_path_buf();
        self.blocking(
            Priority::Print,
            move |sender| JobKind::PrintPreview {
                path,
                options,
                sheet_index,
                max_dimension_px,
                reply: sender,
            },
            Err("O serviço de PDF foi encerrado.".to_string()),
        )
    }

    /// Quantas vezes este caminho foi parseado (aberto) pelo serviço.
    /// Diagnóstico/testes: navegação e metadados não reparseiam.
    #[cfg(test)]
    pub fn opens_for_path(&self, path: &Path) -> usize {
        self.shared
            .opens_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn panic_for_test(&self) -> mpsc::Receiver<Result<(), String>> {
        let (sender, receiver) = mpsc::channel();
        self.shared.submit(Job::blocking(
            Priority::Metadata,
            JobKind::PanicForTest(sender),
        ));
        receiver
    }
}

/// Valida o PDF abrindo-o no serviço (uma parse só, documento fica no
/// cache para a primeira página). Mensagem pronta em português.
/// A abertura usa `open_and_validate` direto (precisa distinguir
/// senha); esta forma fica para os testes do caminho interno.
#[cfg(test)]
pub fn validate_pdf_content(path: &Path) -> Result<(), String> {
    PopplerService::global()
        .open_and_validate(path, None)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Ao sair (morte ou encerramento), a thread acorda todos os donos:
/// a interface percebe a morte, avisa e reinicia, em vez de esperar
/// para sempre por uma página que não vem (B3).
struct WorkerExitGuard(Arc<Shared>);

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.0.worker_alive.store(false, Ordering::Relaxed);
        self.0.wake_all_owners();
    }
}

fn worker_loop(shared: Arc<Shared>) {
    let _guard = WorkerExitGuard(Arc::clone(&shared));
    let mut store = DocumentStore::default();
    loop {
        let job = {
            let mut queue = shared.lock_queue();
            loop {
                #[cfg(test)]
                if queue.die {
                    queue.die = false;
                    return;
                }
                if queue.stopped {
                    return;
                }
                if let Some(job) = queue.pop_next() {
                    break job;
                }
                queue = shared
                    .wake_worker
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        // Arquivo que mudou no disco: fecha a cópia aberta antes de
        // executar o próximo pedido dele.
        if let Some(path) = job.path().map(Path::to_path_buf) {
            let reload = {
                let mut queue = shared.lock_queue();
                queue.reload_paths.remove(&path)
            };
            if reload {
                store.evict(&path);
            }
        }
        if let JobKind::Render(request) = &job.kind {
            shared.lock_queue().in_flight = Some(request.clone());
        }
        let owner = job.owner;
        let render_generation = match &job.kind {
            JobKind::Render(request) => Some(request.generation),
            _ => None,
        };
        // Pânico num pedido não mata o serviço: fecha os documentos
        // (estado do Poppler pode ter ficado inconsistente), responde
        // erro claro a quem pediu e continua com o próximo.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute(&shared, &mut store, job)
        }));
        shared.lock_queue().in_flight = None;
        match result {
            Ok(Some(continuation)) => {
                let mut queue = shared.lock_queue();
                if !queue.stopped {
                    queue.push_continuation(continuation);
                    shared.wake_worker.notify_one();
                } else {
                    drop(queue);
                    crate::service_work::cancel_job(continuation);
                }
            }
            Ok(None) => {}
            Err(_) => {
                store.clear();
                if let (Some(owner), Some(generation)) = (owner, render_generation) {
                    shared.route_event(
                        owner,
                        ServiceEvent::Render(RenderResult::Error(RenderError {
                            generation,
                            message: "A página não pôde ser exibida (falha interna ao ler o PDF). Tente de novo; se continuar, feche e reabra o documento."
                                .to_string(),
                        })),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
