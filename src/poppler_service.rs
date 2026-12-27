//! Serviço Poppler único (Fase 3): uma thread principal dona da
//! leitura e da impressão, mais um pool paralelo só de miniaturas.
//!
//! Antes, cada parte do programa abria o documento por conta própria
//! (render, busca, miniaturas, sumário, propriedades, tamanhos,
//! impressão), todas atrás de um lock global sem prioridade de verdade:
//! documento frio parseado de novo a cada miniatura, busca segurando a
//! virada de página, respostas coletadas por poll/timer.
//!
//! A thread principal tem uma fila de pedidos tipados por prioridade:
//!
//! 1. página principal (a que a pessoa está olhando / abrindo);
//! 2. página companheira visível (duas páginas, faixa do contínuo);
//! 3. impressão (inspecionar, compor folhas, prévia) — o caminho rápido
//!    ao CUPS nem passa por aqui, continua enviando o PDF original;
//! 4. pré-busca das páginas vizinhas (±2);
//! 5. metadados (tamanhos, sumário, propriedades — calculados uma vez
//!    e guardados no documento aberto);
//! 6. busca no documento, fatiada: cada fatia volta para o fim da fila
//!    e cede lugar a qualquer pedido acima.
//!
//! Miniatura não passa mais por essa fila: PDF escaneado custa
//! ~78 ms por miniatura (decodifica a imagem inteira da página), e
//! uma atrás da outra, atrás da pré-busca, a barra demorava a
//! preencher. O pool (`thumbnail_pool`, 3 threads) renderiza as
//! visíveis ao mesmo tempo, com fila própria (visível na frente da
//! pré-busca de vizinhas) e sem competir com a página principal.
//!
//! Respostas são roteadas ao dono (aba/painel) que pediu e acordam a
//! interface por evento (`ui_dispatch`), sem poll. Fechar uma aba
//! cancela os pedidos dela sem afetar as outras.
//!
//! O serviço é único no processo: `PopplerService::new()` devolve um
//! identificador (handle) para o mesmo serviço global. Nenhum
//! documento é compartilhado entre threads: a principal e cada
//! thread do pool têm o seu `DocumentStore` (cache pequeno, 2
//! documentos, o menos usado sai) e abrem a própria cópia — as
//! senhas é que são compartilhadas, pelo `Shared`, para a cópia do
//! pool abrir documento protegido. Fechar a última aba esquece a
//! senha e fecha todas as cópias: fechar é trancar.

use crate::document_store::DocumentStore;
use crate::engine::{
    normalize_rotation, sanitize_request_scale, DocumentOutline, OpenError, RenderRequest,
    ThumbnailImage,
};
use crate::service_jobs::{Job, JobKind, OwnerKey, ThumbnailJob, WorkKind};
pub use crate::service_queue::{EventReceiver, PrefetchRequest, ServiceEvent};
use crate::service_queue::{OwnerRoute, Priority, Shared};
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
/// Tetos dos pedidos de uso diário por aba: sem teto, página
/// visível atrás de página visível (contínuo com páginas
/// minúsculas), Ctrl+C repetido e exportação repetida enfileiravam
/// trabalho atômico sem limite na thread principal.
const MAX_PENDING_PAGE_INFOS: usize = 8;
const MAX_PENDING_SELECTED_TEXTS: usize = 2;
const MAX_PENDING_PAGE_IMAGES: usize = 2;
/// Tempo limite de um pedido síncrono (abertura/validação,
/// inspeção e tamanhos da impressão): serviço preso num PDF
/// patológico vira erro claro em português, não espera eterna.
/// O trabalho enfileirado pode terminar depois; a resposta tardia
/// cai num canal sem ouvinte e é descartada.
const BLOCKING_TIMEOUT: Duration = Duration::from_secs(120);

/// Identificador do serviço Poppler único. Vários identificadores
/// apontam para o mesmo serviço (thread principal + pool de
/// miniaturas); cada um tem seu espaço de donos, para fechar um não
/// cancelar o trabalho do outro.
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
            .get_or_init(|| Arc::new(PopplerService::new().expect("start the Poppler service")))
            .clone()
    }

    fn owner_key(&self, owner: u64) -> OwnerKey {
        OwnerKey {
            instance: self.instance,
            owner,
        }
    }

    fn ensure_worker(&self) -> Result<(), std::io::Error> {
        if self.shared.lock_queue().stopped {
            return Err(std::io::Error::other(crate::i18n::tr(
                "the program stopped reading documents",
            )));
        }
        // O pool de miniaturas sobe junto (uma vez só, mesmo se a
        // thread principal reiniciar depois de um pânico).
        self.shared.thumbnails.ensure_workers(&self.shared)?;
        if self.shared.worker_alive.load(Ordering::Relaxed) {
            return Ok(());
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
            .name("bigpdfview-poppler".into())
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
        self.ensure_worker().map_err(|error| {
            crate::i18n::trf(
                "The program stopped reading documents. Restart the program and try again.",
                &[("error", error.to_string())],
            )
        })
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
                queue.routes.insert(key, OwnerRoute::new(wake));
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
        {
            let mut queue = self.shared.lock_queue();
            queue.remove_owner_jobs(key);
            queue.routes.remove(&key);
            queue
                .latest_generation
                .retain(|(route_owner, _), _| *route_owner != key);
            queue.latest_render_generation.remove(&key);
        }
        // Miniaturas enfileiradas do dono também cancelam, no pool.
        for job in self.shared.thumbnails.cancel_owner(key) {
            crate::thumbnail_pool::cancel_thumbnail(job);
        }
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

    /// Encerra o serviço inteiro (fechar o programa): a thread
    /// principal e as do pool fecham os documentos e saem.
    pub fn shutdown_service(&self) {
        let jobs = {
            let mut queue = self.shared.lock_queue();
            queue.stopped = true;
            let jobs: Vec<Job> = queue.jobs.drain(..).collect();
            self.shared.wake_worker.notify_one();
            jobs
        };
        // Miniaturas pendentes no pool também recebem "cancelado".
        for job in self.shared.thumbnails.shutdown() {
            crate::thumbnail_pool::cancel_thumbnail(job);
        }
        // Quem esperava um pedido enfileirado recebe "cancelado",
        // não um canal que fecha em silêncio. A superfície Cairo de
        // uma composição pendente morre aqui com o pedido — ela
        // nunca foi usada fora da thread do serviço (nasce nela),
        // e sem uso nenhum a destruição é só liberar memória.
        for job in jobs {
            crate::service_work::cancel_job(job);
        }
    }

    /// Última aba deste caminho fechou: o serviço fecha o
    /// documento e esquece a senha dele (fechar é trancar;
    /// reabrir pede a senha de novo). Prioridade da página
    /// visível e ordem da fila garantem que roda antes de uma
    /// reabertura pedida depois.
    pub fn forget_document(&self, path: PathBuf) {
        // Senha esquecida já, antes de qualquer fila: miniatura que
        // chegar depois disto não abre o documento protegido com a
        // senha velha. As cópias abertas fecham nos despejos — o da
        // thread principal pelo pedido abaixo, os do pool pelo
        // `evict` (que não mexe na senha, para uma reabertura no
        // meio não perder a senha nova).
        self.shared.forget_password(&path);
        for job in self.shared.thumbnails.cancel_path(&path) {
            crate::thumbnail_pool::cancel_thumbnail(job);
        }
        self.shared.thumbnails.evict(path.clone());
        let job = Job::new(Priority::Visible, None, JobKind::ForgetDocument { path });
        let _ = self.shared.submit(job);
    }

    /// Descarta o trabalho enfileirado de um dono (documento fechado ou
    /// trocado na aba) e devolve uma geração nova.
    pub fn invalidate(&self, owner: u64) -> u64 {
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let key = self.owner_key(owner);
        {
            let mut queue = self.shared.lock_queue();
            queue.remove_owner_jobs(key);
        }
        for job in self.shared.thumbnails.cancel_owner(key) {
            crate::thumbnail_pool::cancel_thumbnail(job);
        }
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
        {
            let mut queue = self.shared.lock_queue();
            queue.reload_paths.insert(path.to_path_buf());
            for job in queue.take_where(|job| {
                matches!(job.priority, Priority::Companion | Priority::Prefetch)
                    && job.path() == Some(path)
            }) {
                crate::service_work::cancel_job(job);
            }
        }
        // No pool: miniatura enfileirada do arquivo velho cancela e
        // as cópias abertas fecham, para a próxima miniatura ler o
        // arquivo novo. A senha fica: se o arquivo trocou, a
        // impressão digital não casa e ela é esquecida na abertura.
        for job in self.shared.thumbnails.cancel_path(path) {
            crate::thumbnail_pool::cancel_thumbnail(job);
        }
        self.shared.thumbnails.evict(path.to_path_buf());
        self.shared.wake_worker.notify_one();
    }

    /// Pede a página principal de um dono (prioridade máxima). Um
    /// pedido novo do mesmo dono substitui o explícito pendente dele;
    /// companheiras/pré-busca que ainda servem sobrevivem.
    #[cfg(test)]
    pub fn request(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        zoom: f64,
        device_scale: f64,
        rotation: i32,
    ) -> u64 {
        self.request_with_fit(owner, path, page_index, zoom, device_scale, rotation, None)
    }

    /// Como `request`, com ajuste calculado no motor quando a
    /// interface ainda não conhece o tamanho da página.
    #[allow(clippy::too_many_arguments)]
    pub fn request_with_fit(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        zoom: f64,
        device_scale: f64,
        rotation: i32,
        fit: Option<crate::engine::FitSpec>,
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
            background: false,
            fit,
        };
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        if queue.stopped {
            return generation;
        }
        queue.latest_render_generation.insert(key, generation);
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
                background: !request.visible_companion,
                fit: None,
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

    /// Miniatura de uma página, pelo pool paralelo (3 threads,
    /// visível na frente da pré-busca de vizinhas, sem competir
    /// com a página principal). A resposta volta pelo canal
    /// devolvido e o acorde acorda quem pediu; geração velha (barra
    /// refeita, documento trocado) é descartada ao sair da fila do
    /// pool.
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
        prefetch: bool,
    ) -> mpsc::Receiver<crate::engine::ThumbnailResult> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        {
            let mut queue = self.shared.lock_queue();
            queue.note_generation(key, WorkKind::Thumbnail, generation);
            if queue.stopped {
                let _ = sender.send(Err(crate::engine::ThumbnailError::Cancelled));
                return receiver;
            }
        }
        let job = ThumbnailJob {
            generation,
            path,
            page_index,
            rotation,
            max_edge_px,
            reply: sender,
            wake,
        };
        match self.shared.thumbnails.submit(key, prefetch, job) {
            Ok(dropped) => {
                // Despejados pelo teto por dono respondem
                // "cancelado", para quem esperava não ficar pendurado.
                for job in dropped {
                    crate::thumbnail_pool::cancel_thumbnail(job);
                }
            }
            Err(job) => {
                // Pool encerrado: cancelado, não erro da página.
                let _ = job
                    .reply
                    .send(Err(crate::engine::ThumbnailError::Cancelled));
                (job.wake)();
            }
        }
        receiver
    }

    /// Sumário do documento (cacheado no documento aberto).
    pub fn outline(
        &self,
        owner: u64,
        generation: u64,
        path: PathBuf,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<DocumentOutline, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let mut queue = self.shared.lock_queue();
        queue.note_generation(key, WorkKind::Outline, generation);
        if queue.stopped {
            let _ = sender.send(Err(crate::i18n::tr(
                "The program stopped reading documents. Restart the program and try again.",
            )));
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
            let _ = sender.send(Err(crate::i18n::tr(
                "The program stopped reading documents. Restart the program and try again.",
            )));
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

    /// Enfileira um pedido de uso diário com dono e teto por aba:
    /// fechar/trocar a aba cancela o que ainda espera (antes esses
    /// pedidos não tinham dono e rodavam até o fim para ninguém), e
    /// acima do teto o mais antigo sai respondendo "cancelado" a
    /// quem esperava — nunca silêncio, nunca fila sem limite.
    fn submit_limited(&self, owner: u64, job: Job, limit: usize, same_kind: fn(&JobKind) -> bool) {
        let key = self.owner_key(owner);
        let mut cancelled = Vec::new();
        {
            let mut queue = self.shared.lock_queue();
            if queue.stopped {
                cancelled.push(job);
            } else {
                queue.push(job);
                loop {
                    let own: Vec<usize> = queue
                        .jobs
                        .iter()
                        .enumerate()
                        .filter(|(_, queued)| queued.owner == Some(key) && same_kind(&queued.kind))
                        .map(|(position, _)| position)
                        .collect();
                    if own.len() <= limit {
                        break;
                    }
                    cancelled.push(queue.jobs.remove(own[0]).expect("position checked"));
                }
                self.shared.wake_worker.notify_one();
            }
        }
        for job in cancelled {
            crate::service_work::cancel_job(job);
        }
    }

    /// Texto/perm/links da página visível (uso diário): prioridade
    /// de companheira — atrás da página principal, na frente do
    /// resto. Com dono (fechar a aba cancela), teto por aba e
    /// deduplicação: a mesma página pedida duas vezes enquanto
    /// espera extrai uma vez só e responde aos dois.
    pub fn page_text_info(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<crate::page_ops::PageTextInfo, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        {
            let mut queue = self.shared.lock_queue();
            if !queue.stopped {
                for job in queue.jobs.iter_mut() {
                    if job.owner == Some(key) {
                        if let JobKind::PageInfo(queued) = &mut job.kind {
                            if queued.path == path && queued.page_index == page_index {
                                queued.replies.push((sender, wake));
                                return receiver;
                            }
                        }
                    }
                }
            }
        }
        let job = Job::new(
            Priority::Companion,
            Some(key),
            JobKind::PageInfo(crate::service_jobs::PageInfoJob {
                path,
                page_index,
                replies: vec![(sender, wake)],
            }),
        );
        self.submit_limited(owner, job, MAX_PENDING_PAGE_INFOS, |kind| {
            matches!(kind, JobKind::PageInfo(_))
        });
        receiver
    }

    /// Amostragem de texto do arquivo inteiro: `true` quando
    /// praticamente nada é copiável (escaneado de verdade). É o
    /// que decide a oferta de OCR — pelo documento, não pela
    /// página, para não virar aviso a cada página.
    pub fn document_text_survey(
        &self,
        owner: u64,
        path: PathBuf,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<bool, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let job = Job::new(
            Priority::Companion,
            Some(key),
            JobKind::TextSurvey {
                path,
                reply: sender,
                wake,
            },
        );
        self.submit_limited(owner, job, 1, |kind| {
            matches!(kind, JobKind::TextSurvey { .. })
        });
        receiver
    }

    /// Texto de uma seleção para copiar (prioridade máxima: a
    /// pessoa está esperando o Ctrl+C responder). Com dono e teto:
    /// Ctrl+C repetido não enfileira extrações sem limite, e fechar
    /// a aba cancela a que ainda espera.
    #[allow(clippy::too_many_arguments)]
    pub fn selected_text(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        start: (f64, f64),
        end: (f64, f64),
        whole_page: bool,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<crate::page_ops::SelectedText, String>> {
        let (sender, receiver) = mpsc::channel();
        let job = Job::new(
            Priority::Visible,
            Some(self.owner_key(owner)),
            JobKind::SelectedText(crate::service_jobs::SelectedTextJob {
                path,
                page_index,
                start,
                end,
                whole_page,
                reply: sender,
                wake,
            }),
        );
        self.submit_limited(owner, job, MAX_PENDING_SELECTED_TEXTS, |kind| {
            matches!(kind, JobKind::SelectedText(_))
        });
        receiver
    }

    /// Página em pixels numa escala exata (exportar PNG, OCR):
    /// prioridade de impressão, atrás da página na tela. Com dono
    /// e teto: exportar repetido não enfileira renders grandes sem
    /// limite, e fechar a aba cancela o que ainda espera.
    pub fn page_image(
        &self,
        owner: u64,
        path: PathBuf,
        page_index: i32,
        scale: f64,
        rotation: i32,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<ThumbnailImage, String>> {
        let (sender, receiver) = mpsc::channel();
        let job = Job::new(
            Priority::Print,
            Some(self.owner_key(owner)),
            JobKind::PageImage(crate::service_jobs::PageImageJob {
                path,
                page_index,
                scale,
                rotation,
                reply: sender,
                wake,
            }),
        );
        self.submit_limited(owner, job, MAX_PENDING_PAGE_IMAGES, |kind| {
            matches!(kind, JobKind::PageImage(_))
        });
        receiver
    }

    /// Abertura assíncrona: validar/abrir fora da thread da
    /// interface, com dono e geração. A aba nasce em estado
    /// "abrindo…" e a janela continua respondendo mesmo se o
    /// serviço estiver ocupado com um PDF patológico de outra aba
    /// — antes, abrir esperava em `recv()` na thread da interface
    /// e congelava a janela inteira sem aviso nem cancelar.
    /// Pedido novo do mesmo dono substitui o anterior na fila.
    pub fn open_async(
        &self,
        owner: u64,
        generation: u64,
        path: PathBuf,
        password: Option<String>,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<i32, OpenError>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let _ = self.restart_worker();
        let cancelled;
        {
            let mut queue = self.shared.lock_queue();
            queue.note_generation(key, WorkKind::Open, generation);
            if queue.stopped {
                let _ = sender.send(Err(OpenError::Invalid {
                    message: crate::i18n::tr(
                        "The program stopped reading documents. Restart the program and try again.",
                    ),
                    detail: None,
                }));
                return receiver;
            }
            cancelled = queue.take_where(|job| {
                job.owner == Some(key) && matches!(job.kind, JobKind::Open { .. })
            });
            queue.push(Job::new(
                Priority::Visible,
                Some(key),
                JobKind::Open {
                    generation,
                    path,
                    password,
                    reply: sender,
                    wake: Some(wake),
                },
            ));
            self.shared.wake_worker.notify_one();
        }
        for job in cancelled {
            crate::service_work::cancel_job(job);
        }
        receiver
    }

    /// Cancela a abertura enfileirada desta aba (botão Cancelar do
    /// estado "abrindo…"). A que já está executando no Poppler é
    /// atômica e termina; a resposta dela é ignorada pela geração.
    pub fn cancel_open(&self, owner: u64) {
        let key = self.owner_key(owner);
        let cancelled = {
            let mut queue = self.shared.lock_queue();
            queue.note_generation(key, WorkKind::Open, u64::MAX);
            let cancelled = queue.take_where(|job| {
                job.owner == Some(key) && matches!(job.kind, JobKind::Open { .. })
            });
            self.shared.wake_worker.notify_one();
            cancelled
        };
        for job in cancelled {
            crate::service_work::cancel_job(job);
        }
    }

    /// Prévia de folha assíncrona com dono e geração: mudança de
    /// controle coalesce cancelando a prévia velha na fila (não só
    /// descartando o resultado), e a prioridade dela é abaixo do
    /// envio/inspeção — clicar Imprimir nunca espera prévia.
    #[allow(clippy::too_many_arguments)]
    pub fn print_preview_async(
        &self,
        owner: u64,
        generation: u64,
        path: &Path,
        options: crate::printing::PrintOptions,
        sheet_index: u32,
        max_dimension_px: u32,
        wake: WakeFn,
    ) -> mpsc::Receiver<Result<crate::printing::PreviewImage, String>> {
        let (sender, receiver) = mpsc::channel();
        let key = self.owner_key(owner);
        let _ = self.restart_worker();
        let cancelled;
        {
            let mut queue = self.shared.lock_queue();
            queue.note_generation(key, WorkKind::PrintPreview, generation);
            if queue.stopped {
                let _ = sender.send(Err(crate::i18n::tr(
                    "The program stopped reading documents. Restart the program and try again.",
                )));
                return receiver;
            }
            cancelled = queue.take_where(|job| {
                job.owner == Some(key) && matches!(job.kind, JobKind::PrintPreview(_))
            });
            queue.push(Job::new(
                Priority::Preview,
                Some(key),
                JobKind::PrintPreview(crate::service_jobs::PrintPreviewJob {
                    generation,
                    path: path.to_path_buf(),
                    options,
                    sheet_index,
                    max_dimension_px,
                    reply: sender,
                    wake: Some(wake),
                }),
            ));
            self.shared.wake_worker.notify_one();
        }
        for job in cancelled {
            crate::service_work::cancel_job(job);
        }
        receiver
    }

    /// Cancela as prévias enfileiradas deste diálogo (fechou ou
    /// clicou Imprimir).
    pub fn cancel_print_previews(&self, owner: u64) {
        let key = self.owner_key(owner);
        let cancelled = {
            let mut queue = self.shared.lock_queue();
            queue.note_generation(key, WorkKind::PrintPreview, u64::MAX);
            let cancelled = queue.take_where(|job| {
                job.owner == Some(key) && matches!(job.kind, JobKind::PrintPreview(_))
            });
            self.shared.wake_worker.notify_one();
            cancelled
        };
        for job in cancelled {
            crate::service_work::cancel_job(job);
        }
    }

    /// Drena um evento do dono, se houver (caminho dos testes; a
    /// interface drena tudo de uma vez pelo `EventReceiver`).
    #[cfg(test)]
    pub fn try_recv(&self, owner: u64) -> Result<ServiceEvent, mpsc::TryRecvError> {
        let key = self.owner_key(owner);
        let events = {
            let queue = self.shared.lock_queue();
            match queue.routes.get(&key) {
                Some(route) => route.receiver(),
                None => return Err(mpsc::TryRecvError::Disconnected),
            }
        };
        events.try_recv().ok_or(mpsc::TryRecvError::Empty)
    }

    /// Entrega o receptor de eventos do dono a quem vai drenar (a
    /// interface). Registre o dono antes.
    pub fn take_receiver(&self, owner: u64) -> Option<EventReceiver> {
        let key = self.owner_key(owner);
        let queue = self.shared.lock_queue();
        queue.routes.get(&key).map(|route| route.receiver())
    }

    // ---- Pedidos síncronos (quem chama espera a resposta) ----
    // Usados pela abertura/validação e pela impressão, que já rodam
    // fora do caminho quente ou precisam da resposta para decidir.
    // Entram na mesma fila, com a prioridade deles: uma página que a
    // pessoa pediu passa na frente de uma impressão enfileirada.

    /// Cancela toda prévia enfileirada: envio e inspeção de
    /// impressão não esperam prévia que ninguém mais quer. A prévia
    /// já executando é atômica, mas agora rasteriza no tamanho
    /// exibido — termina rápido.
    fn cancel_queued_previews(&self) {
        let cancelled = {
            let mut queue = self.shared.lock_queue();
            // Só prévias de diálogo (com dono): prévia interna
            // bloqueante não é descartável por outro envio.
            queue.take_where(|job| {
                job.owner.is_some() && matches!(job.kind, JobKind::PrintPreview(_))
            })
        };
        for job in cancelled {
            crate::service_work::cancel_job(job);
        }
    }

    fn blocking<T>(
        &self,
        priority: Priority,
        make_job: impl FnOnce(mpsc::Sender<T>) -> JobKind,
        error: impl Fn(String) -> T,
    ) -> T {
        let _ = self.restart_worker();
        if priority == Priority::Print {
            self.cancel_queued_previews();
        }
        let (sender, receiver) = mpsc::channel();
        let job = Job::blocking(priority, make_job(sender));
        if !self.shared.submit(job) {
            return error(crate::i18n::tr(
                "The program stopped reading documents. Restart the program and try again.",
            ));
        }
        match receiver.recv_timeout(BLOCKING_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => error(crate::i18n::tr(
                "Reading this document is taking too long. Try again; if it continues, close and reopen the program.",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                error(crate::i18n::tr(
                    "Reading was interrupted. Try again.",
                ))
            }
        }
    }

    /// Valida e abre o documento uma vez só (validação fundida com a
    /// abertura), deixando-o no cache para a primeira página.
    /// Devolve o número de páginas. A interface usa a abertura
    /// assíncrona (`open_async`); esta forma síncrona fica para os
    /// testes do caminho interno.
    #[cfg(test)]
    pub fn open_and_validate(&self, path: &Path, password: Option<&str>) -> Result<i32, OpenError> {
        let path = path.to_path_buf();
        let password = password.map(str::to_string);
        self.blocking(
            Priority::Visible,
            move |sender| JobKind::Open {
                generation: 0,
                path,
                password,
                reply: sender,
                wake: None,
            },
            |message| {
                Err(OpenError::Invalid {
                    message,
                    detail: None,
                })
            },
        )
    }

    /// Inspeção para impressão: número de páginas e se o documento
    /// está protegido por senha, sem renderizar.
    pub(crate) fn inspect_blocking(
        &self,
        path: &Path,
    ) -> Result<crate::printing::PdfPrintInfo, OpenError> {
        self.inspect_blocking_at(path, Priority::Print)
    }

    /// A mesma inspeção em prioridade de metadados, para a sonda
    /// do diálogo de impressão: ela só decide detalhes do caminho
    /// e não pode passar na frente da prévia da folha (em
    /// prioridade de impressão ela ainda cancelava a prévia
    /// enfileirada — a prévia demorava a aparecer).
    pub(crate) fn inspect_blocking_background(
        &self,
        path: &Path,
    ) -> Result<crate::printing::PdfPrintInfo, OpenError> {
        self.inspect_blocking_at(path, Priority::Metadata)
    }

    fn inspect_blocking_at(
        &self,
        path: &Path,
        priority: Priority,
    ) -> Result<crate::printing::PdfPrintInfo, OpenError> {
        let path = path.to_path_buf();
        self.blocking(
            priority,
            move |sender| JobKind::Inspect {
                path,
                reply: sender,
            },
            |message| {
                Err(OpenError::Invalid {
                    message,
                    detail: None,
                })
            },
        )
    }

    /// Tamanhos de todas as páginas (fatiado, cacheado), para a
    /// impressão decidir cópia fiel e para o diálogo.
    pub(crate) fn page_sizes_blocking(&self, path: &Path) -> Result<Vec<(f64, f64)>, String> {
        self.page_sizes_blocking_at(path, Priority::Print)
    }

    /// Tamanhos em prioridade de metadados (sonda do diálogo):
    /// fatiado e cedendo lugar à prévia da folha, em vez de
    /// segurar a thread do serviço lendo todas as páginas antes
    /// de a prévia aparecer.
    pub(crate) fn page_sizes_blocking_background(
        &self,
        path: &Path,
    ) -> Result<Vec<(f64, f64)>, String> {
        self.page_sizes_blocking_at(path, Priority::Metadata)
    }

    fn page_sizes_blocking_at(
        &self,
        path: &Path,
        priority: Priority,
    ) -> Result<Vec<(f64, f64)>, String> {
        let path = path.to_path_buf();
        self.blocking(
            priority,
            move |sender| {
                JobKind::PageSizes(crate::service_work::PageSizesJob::blocking(path, sender))
            },
            Err,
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
        self.cancel_queued_previews();
        let (sender, receiver) = mpsc::channel();
        let mut job = job;
        job.reply = Some(sender);
        let job_cancel = job.cancel.clone();
        if !self
            .shared
            .submit(Job::blocking(Priority::Print, JobKind::PrintSheets(job)))
        {
            return Err(crate::i18n::tr(
                "The program stopped reading documents. Restart the program and try again.",
            ));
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
                    return Err(crate::i18n::tr(
                        "Preparing the pages for printing was interrupted. Try again.",
                    ));
                }
            }
        }
    }

    /// Prévia de uma folha da impressão (só teste; produção usa
    /// o pedido com dono/geração).
    #[cfg(test)]
    pub(crate) fn print_preview_blocking(
        &self,
        path: &Path,
        options: crate::printing::PrintOptions,
        sheet_index: u32,
        max_dimension_px: u32,
    ) -> Result<crate::printing::PreviewImage, String> {
        let path = path.to_path_buf();
        self.blocking(
            Priority::Preview,
            move |sender| {
                JobKind::PrintPreview(crate::service_jobs::PrintPreviewJob {
                    generation: 0,
                    path,
                    options,
                    sheet_index,
                    max_dimension_px,
                    reply: sender,
                    wake: None,
                })
            },
            Err,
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
/// cache para a primeira página). Mensagem pronta no idioma do usuário.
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
        // Quem responde se este pedido panicar (todo tipo de
        // pedido, não só render): remetentes clonados antes de
        // executar, porque o pedido é consumido na execução.
        let panic_responder = crate::service_jobs::panic_responder(&job);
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
                store.clear(&shared);
                if let Some(responder) = panic_responder {
                    responder(&shared);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
