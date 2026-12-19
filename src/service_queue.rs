//! A fila do serviço Poppler: prioridades, eventos aos donos e o
//! estado compartilhado entre os identificadores e a thread dona.
//!
//! Quem pede não espera segurando nada: o pedido entra na fila e a
//! resposta volta ao dono pelo canal dele, acordando a interface por
//! evento. A fila sempre entrega primeiro o pedido de maior
//! prioridade (página que a pessoa está olhando antes de busca).

use crate::engine::{DocumentSearchResult, RenderRequest, RenderResult};
use crate::service_jobs::{Job, OwnerKey, WorkKind};
use crate::ui_dispatch::WakeFn;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Prioridade de um pedido na fila (menor = antes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Priority {
    Visible,
    Companion,
    Print,
    Prefetch,
    Thumbnail,
    Metadata,
    Search,
}

/// Evento entregue ao dono (aba) que pediu: página pronta, progresso e
/// fim da busca, tabela de tamanhos. A interface é acordada por evento
/// e drena a caixa do dono — sem poll de 16 ms.
#[derive(Debug)]
pub enum ServiceEvent {
    Render(RenderResult),
    SearchProgress {
        generation: u64,
        path: PathBuf,
        current_page: i32,
        total_pages: i32,
    },
    SearchDone {
        generation: u64,
        path: PathBuf,
        query: String,
        pivot_page: i32,
        result: Result<DocumentSearchResult, String>,
    },
    PageSizes {
        path: PathBuf,
        sizes: Vec<(f64, f64)>,
    },
}

/// Pedido de páginas em segundo plano de um dono (aba).
#[derive(Clone, Debug)]
pub struct PrefetchRequest {
    pub owner: u64,
    pub path: PathBuf,
    /// Zoom lógico e resolução do monitor (a escala renderizada é
    /// o produto, como no pedido da página principal).
    pub zoom: f64,
    pub device_scale: f64,
    pub generation: u64,
    pub rotation: i32,
    /// Na tela agora (companheira) ou vizinha ±2 (pré-busca).
    pub visible_companion: bool,
}

/// Caixa de respostas de um dono + acorde da interface dele.
pub(crate) struct OwnerRoute {
    pub(crate) sender: mpsc::Sender<ServiceEvent>,
    /// Receptor até a interface pegá-lo com `take_receiver` (testes
    /// drenam por `try_recv` sem pegá-lo).
    pub(crate) receiver: Option<mpsc::Receiver<ServiceEvent>>,
    pub(crate) wake: Option<WakeFn>,
    pub(crate) undelivered: usize,
}

#[derive(Default)]
pub(crate) struct Queue {
    pub(crate) jobs: VecDeque<Job>,
    pub(crate) seq: u64,
    pub(crate) routes: HashMap<OwnerKey, OwnerRoute>,
    /// Geração mais recente de cada trabalho substituível por dono:
    /// pedido de geração velha é descartado ao sair da fila
    /// (cancelamento ao trocar de documento/página/termo).
    pub(crate) latest_generation: HashMap<(OwnerKey, WorkKind), u64>,
    /// O pedido que a thread está executando agora (para deduplicar).
    pub(crate) in_flight: Option<RenderRequest>,
    pub(crate) reload_paths: HashSet<PathBuf>,
    pub(crate) stopped: bool,
    #[cfg(test)]
    pub(crate) die: bool,
}

impl Queue {
    pub(crate) fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub(crate) fn push(&mut self, mut job: Job) {
        job.seq = self.next_seq();
        job.enqueued_at = Instant::now();
        self.jobs.push_back(job);
    }

    /// Reenfileira a continuação de um trabalho fatiado mantendo a
    /// posição original na ordem da mesma prioridade: fatia nova não
    /// passa na frente de quem já esperava, mas qualquer prioridade
    /// maior passa na frente dela.
    pub(crate) fn push_continuation(&mut self, job: Job) {
        self.jobs.push_back(job);
    }

    /// Tira da fila o pedido mais prioritário (e o mais antigo dentro
    /// da prioridade). Pedido esperando há muito tempo sobe um nível
    /// (sem passar da página companheira), para busca/metadado não
    /// morrer de fome atrás de miniatura e pré-busca contínuas.
    pub(crate) fn pop_next(&mut self) -> Option<Job> {
        let now = Instant::now();
        let effective = |job: &Job| {
            if now.duration_since(job.enqueued_at) > Duration::from_secs(3)
                && job.priority > Priority::Prefetch
            {
                Priority::Prefetch
            } else {
                job.priority
            }
        };
        let position = self
            .jobs
            .iter()
            .enumerate()
            .min_by_key(|(_, job)| (effective(job), job.seq))
            .map(|(position, _)| position)?;
        self.jobs.remove(position)
    }

    /// Tira da fila os pedidos que casam com o predicado, devolvendo-os
    /// para quem chamou responder "cancelado" a quem esperava (senão o
    /// tratador da interface fica registrado para sempre).
    pub(crate) fn take_where(&mut self, mut pred: impl FnMut(&Job) -> bool) -> Vec<Job> {
        let mut taken = Vec::new();
        let mut kept = VecDeque::new();
        while let Some(job) = self.jobs.pop_front() {
            if pred(&job) {
                taken.push(job);
            } else {
                kept.push_back(job);
            }
        }
        self.jobs = kept;
        taken
    }

    pub(crate) fn remove_owner_jobs(&mut self, owner: OwnerKey) {
        for job in self.take_where(|job| job.owner == Some(owner)) {
            crate::service_work::cancel_job(job);
        }
    }

    pub(crate) fn is_current_generation(&self, owner: OwnerKey, kind: WorkKind, gen: u64) -> bool {
        self.latest_generation
            .get(&(owner, kind))
            .is_none_or(|latest| *latest == gen)
    }

    pub(crate) fn note_generation(&mut self, owner: OwnerKey, kind: WorkKind, generation: u64) {
        let entry = self.latest_generation.entry((owner, kind)).or_insert(0);
        *entry = (*entry).max(generation);
    }
}

/// Estado compartilhado entre os identificadores e a thread do serviço.
pub(crate) struct Shared {
    pub(crate) queue: Mutex<Queue>,
    pub(crate) wake_worker: Condvar,
    pub(crate) worker_alive: AtomicBool,
    pub(crate) opens_by_path: Mutex<HashMap<PathBuf, usize>>,
    pub(crate) document_hits: AtomicU64,
    pub(crate) metadata_hits: AtomicU64,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            queue: Mutex::new(Queue::default()),
            wake_worker: Condvar::new(),
            worker_alive: AtomicBool::new(false),
            opens_by_path: Mutex::new(HashMap::new()),
            document_hits: AtomicU64::new(0),
            metadata_hits: AtomicU64::new(0),
        }
    }

    pub(crate) fn lock_queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn note_open(&self, path: &Path) {
        let mut opens = self
            .opens_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *opens.entry(path.to_path_buf()).or_insert(0) += 1;
    }

    pub(crate) fn note_document_hit(&self) {
        self.document_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn note_metadata_hit(&self) {
        self.metadata_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Entrega um evento ao dono e acorda a interface dele. Dono que já
    /// fechou: o evento é descartado, sem travar a thread do serviço.
    pub(crate) fn route_event(&self, owner: OwnerKey, event: ServiceEvent) {
        let wake = {
            let mut queue = self.lock_queue();
            match queue.routes.get_mut(&owner) {
                Some(route) => {
                    if route.sender.send(event).is_err() {
                        queue.routes.remove(&owner);
                        return;
                    }
                    route.undelivered += 1;
                    route.wake.clone()
                }
                None => return,
            }
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(crate) fn wake_all_owners(&self) {
        let wakes: Vec<WakeFn> = {
            let queue = self.lock_queue();
            queue
                .routes
                .values()
                .filter_map(|route| route.wake.clone())
                .collect()
        };
        for wake in wakes {
            wake();
        }
    }

    pub(crate) fn submit(&self, job: Job) -> bool {
        let mut queue = self.lock_queue();
        if queue.stopped {
            return false;
        }
        queue.push(job);
        self.wake_worker.notify_one();
        true
    }
}
