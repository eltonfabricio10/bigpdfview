//! A fila do serviço Poppler: prioridades, eventos aos donos e o
//! estado compartilhado entre os identificadores, a thread
//! principal e o pool de miniaturas.
//!
//! Quem pede não espera segurando nada: o pedido entra na fila e a
//! resposta volta ao dono pela caixa dele, acordando a interface por
//! evento. A fila sempre entrega primeiro o pedido de maior
//! prioridade (página que a pessoa está olhando antes de busca).
//!
//! A caixa de eventos de cada dono tem teto de bytes: render pronto
//! que a interface ainda não drenou não acumula sem limite atrás de
//! uma interface ocupada — pré-busca e render obsoleto são
//! descartados na entrega, a página explícita atual nunca.

use crate::engine::{DocumentSearchResult, RenderRequest, RenderResult};
use crate::service_jobs::{Job, OwnerKey, WorkKind};
use crate::thumbnail_pool::ThumbnailPool;
use crate::ui_dispatch::WakeFn;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// Prioridade de um pedido na fila (menor = antes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Priority {
    Visible,
    Companion,
    Print,
    /// Prévia da folha no diálogo de impressão: atrás do envio e da
    /// inspeção (clicar Imprimir nunca espera prévia), na frente do
    /// trabalho de fundo da leitura.
    Preview,
    Prefetch,
    Thumbnail,
    /// Pré-busca de miniaturas vizinhas: atrás das visíveis.
    ThumbnailPrefetch,
    Metadata,
    Search,
}

impl Priority {
    /// Sobe `levels` níveis, sem passar da pré-busca: página
    /// visível, companheira, impressão e prévia nunca são
    /// ultrapassadas por trabalho de fundo envelhecido.
    fn promoted(self, levels: u64) -> Self {
        let order = [
            Priority::Visible,
            Priority::Companion,
            Priority::Print,
            Priority::Preview,
            Priority::Prefetch,
            Priority::Thumbnail,
            Priority::ThumbnailPrefetch,
            Priority::Metadata,
            Priority::Search,
        ];
        let index = order.iter().position(|p| *p == self).unwrap_or(7);
        let floor = order
            .iter()
            .position(|p| *p == Priority::Prefetch)
            .unwrap_or(4);
        order[index.saturating_sub(levels as usize).max(floor.min(index))]
    }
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

impl ServiceEvent {
    /// Bytes aproximados que o evento segura na caixa do dono.
    fn bytes(&self) -> usize {
        match self {
            ServiceEvent::Render(RenderResult::Page(page)) => page.pixels.len(),
            ServiceEvent::PageSizes { sizes, .. } => sizes.len() * 16,
            ServiceEvent::SearchDone { result, .. } => result
                .as_ref()
                .map(|result| result.matches.len() * 40)
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// Render que pode ser descartado na entrega sem deixar a pessoa
    /// esperando: pré-busca/companheira ou página explícita de uma
    /// geração que já foi substituída.
    fn is_droppable_render(&self, latest_render_generation: u64) -> bool {
        match self {
            ServiceEvent::Render(RenderResult::Page(page)) => {
                page.prefetch || page.generation != latest_render_generation
            }
            _ => false,
        }
    }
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

/// Teto de bytes de eventos prontos esperando a interface drenar,
/// por dono. Acima dele, render de pré-busca/obsoleto é descartado
/// na entrega em vez de acumular páginas inteiras na caixa.
pub(crate) const MAX_UNDELIVERED_BYTES: usize = 48 * 1024 * 1024;

#[derive(Default)]
struct EventQueue {
    deque: VecDeque<ServiceEvent>,
    bytes: usize,
}

/// Caixa de eventos de um dono, compartilhada entre a thread do
/// serviço (quem entrega) e a interface (quem drena).
pub(crate) struct EventBox {
    queue: Mutex<EventQueue>,
    /// Um acorde já foi agendado e a interface ainda não drenou:
    /// não agenda outro (dezenas de respostas = um acorde só).
    wake_pending: AtomicBool,
}

impl EventBox {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(EventQueue::default()),
            wake_pending: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EventQueue> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Entrega um evento respeitando o teto da caixa. Progresso de
    /// busca e tabela de tamanhos substituem o anterior do mesmo
    /// trabalho (o velho não interessa mais a ninguém).
    fn push(&self, event: ServiceEvent, latest_render_generation: u64) {
        let mut queue = self.lock();
        match &event {
            ServiceEvent::SearchProgress { generation, .. } => {
                let generation = *generation;
                queue.deque.retain(|queued| {
                    !matches!(queued, ServiceEvent::SearchProgress { generation: old, .. } if *old == generation)
                });
            }
            ServiceEvent::PageSizes { path, .. } => {
                queue.deque.retain(|queued| {
                    !matches!(queued, ServiceEvent::PageSizes { path: old, .. } if old == path)
                });
            }
            _ => {}
        }
        queue.bytes = queue.deque.iter().map(ServiceEvent::bytes).sum();
        let incoming = event.bytes();
        if incoming > 0 {
            while queue.bytes + incoming > MAX_UNDELIVERED_BYTES {
                let Some(position) = queue
                    .deque
                    .iter()
                    .position(|queued| queued.is_droppable_render(latest_render_generation))
                else {
                    break;
                };
                let dropped = queue.deque.remove(position).expect("position checked");
                queue.bytes -= dropped.bytes();
            }
            if queue.bytes + incoming > MAX_UNDELIVERED_BYTES
                && event.is_droppable_render(latest_render_generation)
            {
                // Caixa cheia e este render é descartável: ele cai
                // aqui, sem segurar memória esperando drenagem.
                return;
            }
        }
        queue.bytes += incoming;
        queue.deque.push_back(event);
    }

    #[cfg(test)]
    fn try_recv(&self) -> Option<ServiceEvent> {
        self.wake_pending.store(false, Ordering::Relaxed);
        let mut queue = self.lock();
        let event = queue.deque.pop_front()?;
        queue.bytes -= event.bytes();
        Some(event)
    }

    fn drain_all(&self) -> Vec<ServiceEvent> {
        // Limpa o acorde antes de drenar: evento que chegar durante
        // a drenagem agenda acorde novo e não se perde.
        self.wake_pending.store(false, Ordering::Relaxed);
        let mut queue = self.lock();
        queue.bytes = 0;
        queue.deque.drain(..).collect()
    }
}

/// Lado da interface da caixa de eventos de um dono.
#[derive(Clone)]
pub struct EventReceiver {
    events: Arc<EventBox>,
}

impl EventReceiver {
    #[cfg(test)]
    pub(crate) fn try_recv(&self) -> Option<ServiceEvent> {
        self.events.try_recv()
    }

    /// Drena tudo que estiver na caixa, na ordem da entrega.
    pub fn drain_all(&self) -> Vec<ServiceEvent> {
        self.events.drain_all()
    }
}

/// Caixa de respostas de um dono + acorde da interface dele.
pub(crate) struct OwnerRoute {
    pub(crate) events: Arc<EventBox>,
    pub(crate) wake: Option<WakeFn>,
}

impl OwnerRoute {
    pub(crate) fn receiver(&self) -> EventReceiver {
        EventReceiver {
            events: Arc::clone(&self.events),
        }
    }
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
    /// Geração do pedido explícito mais recente de cada dono: é ela
    /// que decide qual render pronto é obsoleto na entrega.
    pub(crate) latest_render_generation: HashMap<OwnerKey, u64>,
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

    /// Reenfileira a continuação de um trabalho fatiado com idade e
    /// sequência NOVAS: a fatia que acabou de rodar volta para o fim
    /// da prioridade dela. Manter a idade original fazia a busca
    /// longa, depois de envelhecer, passar na frente de miniatura e
    /// metadado a cada fatia até terminar (fome inversa: as
    /// miniaturas congelavam durante a busca). Com a idade renovada,
    /// trabalho novo de prioridade maior roda entre fatias, e a
    /// continuação só volta a subir se esperar de verdade.
    pub(crate) fn push_continuation(&mut self, mut job: Job) {
        job.seq = self.next_seq();
        job.enqueued_at = Instant::now();
        self.jobs.push_back(job);
    }

    /// Tira da fila o pedido mais prioritário (e o mais antigo dentro
    /// da prioridade). Pedido esperando há muito tempo sobe UM nível
    /// a cada 3 s (sem passar da pré-busca), para busca/metadado não
    /// morrer de fome atrás de miniatura e pré-busca contínuas — e
    /// sem um salto único colocar trabalho de fundo na frente de
    /// tudo que chegou depois dele.
    pub(crate) fn pop_next(&mut self) -> Option<Job> {
        let now = Instant::now();
        let effective = |job: &Job| {
            let levels = now.duration_since(job.enqueued_at).as_secs() / 3;
            job.priority.promoted(levels)
        };
        // Miniatura visível: a mais nova primeiro. Rolando rápido,
        // os binds recentes são os que estão na tela; os antigos já
        // saíram da vista e não podem segurar a fila na frente.
        let position = self
            .jobs
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                effective(a).cmp(&effective(b)).then_with(|| {
                    if a.priority == Priority::Thumbnail {
                        b.seq.cmp(&a.seq)
                    } else {
                        a.seq.cmp(&b.seq)
                    }
                })
            })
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
        // A geração mais recente é a do último pedido submetido
        // (quem submete é a interface, numa thread só). Não é
        // `max`: cancelar marca u64::MAX para invalidar o que está
        // na fila, e o próximo pedido precisa valer por cima disso
        // — com max, cancelar uma busca envenenava todas as
        // seguintes da aba.
        self.latest_generation.insert((owner, kind), generation);
    }
}

/// Senhas guardadas: caminho -> (impressão digital, senha).
pub(crate) type PasswordMap = HashMap<PathBuf, (Option<(u128, u64)>, String)>;

/// Estado compartilhado entre os identificadores, a thread
/// principal do serviço e as threads do pool de miniaturas.
pub(crate) struct Shared {
    pub(crate) queue: Mutex<Queue>,
    pub(crate) wake_worker: Condvar,
    pub(crate) worker_alive: AtomicBool,
    pub(crate) opens_by_path: Mutex<HashMap<PathBuf, usize>>,
    pub(crate) document_hits: AtomicU64,
    pub(crate) metadata_hits: AtomicU64,
    /// Senhas já informadas, compartilhadas entre a thread
    /// principal e o pool de miniaturas (cada thread abre a sua
    /// cópia do documento protegido). Só em memória, nunca em
    /// disco/log/argv, vinculadas à impressão digital do arquivo:
    /// arquivo trocado no disco não recebe a senha velha. Fechar a
    /// última aba esquece a senha e fecha todas as cópias.
    pub(crate) passwords: Mutex<PasswordMap>,
    /// Pool paralelo de miniaturas (fila e threads próprias).
    pub(crate) thumbnails: ThumbnailPool,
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
            passwords: Mutex::new(HashMap::new()),
            thumbnails: ThumbnailPool::new(),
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

    /// Bytes de eventos prontos esperando o dono drenar. Pré-busca
    /// consulta isto antes de renderizar: caixa cheia, não renderiza
    /// página que seria descartada na entrega.
    pub(crate) fn owner_backlog_bytes(&self, owner: OwnerKey) -> usize {
        let queue = self.lock_queue();
        queue
            .routes
            .get(&owner)
            .map(|route| route.events.bytes())
            .unwrap_or(0)
    }

    /// Entrega um evento ao dono e acorda a interface dele. Dono que já
    /// fechou: o evento é descartado, sem travar a thread do serviço.
    /// Acorde já agendado não agenda outro: a drenagem pega tudo.
    pub(crate) fn route_event(&self, owner: OwnerKey, event: ServiceEvent) {
        let wake = {
            let queue = self.lock_queue();
            let Some(route) = queue.routes.get(&owner) else {
                return;
            };
            let latest = queue
                .latest_render_generation
                .get(&owner)
                .copied()
                .unwrap_or(0);
            route.events.push(event, latest);
            if route.events.wake_pending.swap(true, Ordering::Relaxed) {
                None
            } else {
                route.wake.clone()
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

    fn lock_passwords(&self) -> std::sync::MutexGuard<'_, PasswordMap> {
        self.passwords
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Senha guardada para o arquivo exato (impressão digital
    /// igual). Impressão diferente: a senha velha é esquecida e a
    /// abertura pede a nova, em vez de tentar a velha.
    pub(crate) fn password_for(
        &self,
        path: &Path,
        fingerprint: Option<(u128, u64)>,
    ) -> Option<String> {
        let mut passwords = self.lock_passwords();
        match passwords.get(path) {
            Some((stored_fingerprint, password))
                if *stored_fingerprint == fingerprint && fingerprint.is_some() =>
            {
                Some(password.clone())
            }
            Some(_) => {
                passwords.remove(path);
                None
            }
            None => None,
        }
    }

    pub(crate) fn remember_password(&self, path: &Path, password: &str) {
        self.lock_passwords().insert(
            path.to_path_buf(),
            (crate::cache::file_fingerprint(path), password.to_string()),
        );
    }

    /// Esquece a senha guardada, se ainda for esta: uma abertura
    /// nova pode ter guardado outra no meio (reabertura), e ela
    /// não pode cair junto com a velha que não abriu mais.
    pub(crate) fn forget_password_if(&self, path: &Path, password: &str) {
        let mut passwords = self.lock_passwords();
        if passwords
            .get(path)
            .is_some_and(|(_, stored)| stored == password)
        {
            passwords.remove(path);
        }
    }

    pub(crate) fn forget_password(&self, path: &Path) {
        self.lock_passwords().remove(path);
    }

    pub(crate) fn clear_passwords(&self) {
        self.lock_passwords().clear();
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

impl OwnerRoute {
    pub(crate) fn new(wake: Option<WakeFn>) -> Self {
        Self {
            events: EventBox::new(),
            wake,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EventBox, Priority, Queue, ServiceEvent, MAX_UNDELIVERED_BYTES};
    use crate::engine::{RenderResult, RenderedPage};
    use crate::service_jobs::{Job, JobKind};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn dummy_job(priority: Priority) -> Job {
        Job::new(
            priority,
            None,
            JobKind::ForgetDocument {
                path: PathBuf::from("/tmp/doc.pdf"),
            },
        )
    }

    fn page(generation: u64, prefetch: bool, bytes: usize) -> ServiceEvent {
        ServiceEvent::Render(RenderResult::Page(RenderedPage {
            generation,
            path: PathBuf::from("/tmp/doc.pdf"),
            scale: 1.0,
            zoom: 1.0,
            device_scale: 1.0,
            rotation: 0,
            prefetch,
            page_index: 0,
            page_count: 10,
            page_width_points: 612.0,
            page_height_points: 792.0,
            width: 612,
            height: 792,
            stride: 612 * 4,
            pixels: vec![0; bytes],
        }))
    }

    #[test]
    fn event_box_drops_obsolete_renders_instead_of_growing_without_bound() {
        let events = EventBox::new();
        let chunk = MAX_UNDELIVERED_BYTES / 2;
        // Duas pré-buscas enchem a caixa; a terceira despeja a
        // mais velha em vez de acumular página inteira sem teto.
        events.push(page(1, true, chunk), 9);
        events.push(page(1, true, chunk), 9);
        events.push(page(1, true, chunk), 9);
        assert!(events.bytes() <= MAX_UNDELIVERED_BYTES);
        // A página explícita atual entra despejando pré-busca velha:
        // quem a pessoa está esperando nunca é descartado.
        events.push(page(9, false, chunk), 9);
        assert!(events.bytes() <= MAX_UNDELIVERED_BYTES);
        let drained = events.drain_all();
        assert!(drained.iter().any(|event| matches!(
            event,
            ServiceEvent::Render(RenderResult::Page(page)) if page.generation == 9 && !page.prefetch
        )));
        assert_eq!(events.bytes(), 0);
    }

    #[test]
    fn aging_promotes_one_level_at_a_time_and_never_past_prefetch() {
        assert_eq!(Priority::Search.promoted(0), Priority::Search);
        assert_eq!(Priority::Search.promoted(1), Priority::Metadata);
        assert_eq!(Priority::Search.promoted(2), Priority::ThumbnailPrefetch);
        assert_eq!(Priority::Search.promoted(3), Priority::Thumbnail);
        assert_eq!(Priority::Search.promoted(4), Priority::Prefetch);
        assert_eq!(Priority::Search.promoted(100), Priority::Prefetch);
        assert_eq!(Priority::Thumbnail.promoted(1), Priority::Prefetch);
        // Prioridade alta não é rebaixada pela conta.
        assert_eq!(Priority::Visible.promoted(5), Priority::Visible);
        assert_eq!(Priority::Print.promoted(5), Priority::Print);
    }

    #[test]
    fn sliced_continuation_renews_age_and_does_not_starve_thumbnails() {
        // Fome inversa: busca envelhecida sobe e roda uma fatia,
        // mas a continuação volta com idade nova — a miniatura que
        // chegou depois roda antes da próxima fatia, em vez de
        // esperar a busca inteira terminar.
        let mut queue = Queue::default();
        queue.push(dummy_job(Priority::Search));
        queue.push(dummy_job(Priority::Thumbnail));
        // Busca esperando há 10 s: promovida acima da miniatura.
        queue.jobs[0].enqueued_at = Instant::now() - Duration::from_secs(10);
        let first = queue.pop_next().expect("primeiro");
        assert_eq!(first.priority, Priority::Search);
        // Fatia rodou; continuação reenfileirada com idade nova.
        queue.push_continuation(first);
        let second = queue.pop_next().expect("segundo");
        assert_eq!(
            second.priority,
            Priority::Thumbnail,
            "miniatura não espera a busca longa terminar"
        );
        let third = queue.pop_next().expect("terceiro");
        assert_eq!(third.priority, Priority::Search);
    }

    #[test]
    fn print_and_inspection_pass_ahead_of_queued_preview() {
        // Clicar Imprimir nunca espera prévia enfileirada: envio e
        // inspeção (Print) saem antes da prévia (Preview), mesmo
        // chegando depois dela.
        let mut queue = Queue::default();
        queue.push(dummy_job(Priority::Preview));
        queue.push(dummy_job(Priority::Print));
        queue.push(dummy_job(Priority::Visible));
        assert_eq!(queue.pop_next().unwrap().priority, Priority::Visible);
        assert_eq!(queue.pop_next().unwrap().priority, Priority::Print);
        assert_eq!(queue.pop_next().unwrap().priority, Priority::Preview);
    }
}
