//! Pool paralelo de miniaturas: 3 threads só disso, cada uma dona
//! do seu `DocumentStore` (nenhum documento é compartilhado entre
//! threads — cada uma abre a sua cópia, com a senha compartilhada
//! pelo `Shared`).
//!
//! Por quê: miniatura de PDF escaneado custa ~78 ms mesmo pequena
//! (o Poppler decodifica a imagem inteira da página para reduzir),
//! e na fila única elas saíam uma atrás da outra, atrás até da
//! pré-busca da página principal. No pool, as visíveis renderizam
//! ao mesmo tempo e não competem com a página que a pessoa lê.
//!
//! A fila do pool é própria: miniatura visível na frente da
//! pré-busca de vizinhas, teto por dono com a pré-busca mais
//! antiga saindo primeiro, e despejo (`evict`) que cada thread
//! precisa executar na sua cópia — fechar a última aba tranca o
//! documento também aqui.

use crate::document_store::DocumentStore;
use crate::service_jobs::{OwnerKey, ThumbnailJob};
use crate::service_queue::Shared;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

pub(crate) const THUMBNAIL_WORKERS: usize = 3;
/// Teto de miniaturas pendentes por dono (o mesmo de antes, quando
/// elas moravam na fila principal).
pub(crate) const MAX_PENDING_THUMBNAILS: usize = 32;

enum PoolItem {
    Render {
        owner: OwnerKey,
        prefetch: bool,
        seq: u64,
        job: ThumbnailJob,
    },
    /// Fechar a cópia deste caminho nesta thread. `pending` guarda
    /// as threads que ainda não executaram: quem tira da fila,
    /// despeja a sua cópia e devolve o item para as outras.
    Evict {
        path: PathBuf,
        pending: HashSet<usize>,
    },
}

#[derive(Default)]
struct PoolQueue {
    items: VecDeque<PoolItem>,
    seq: u64,
    started: bool,
    stopped: bool,
}

impl PoolQueue {
    /// Próximo item para a thread `worker`: despejo primeiro
    /// (fechar é trancar, não espera render), depois miniatura
    /// visível — a mais nova primeiro, como na fila antiga, porque
    /// rolando rápido os pedidos recentes são os que estão na
    /// tela — e por último a pré-busca, a mais antiga primeiro.
    fn pop_next(&mut self, worker: usize) -> Option<PoolItem> {
        // Despejo fica na fila até todas as threads executarem:
        // tirá-lo da fila enquanto uma thread despeja abria uma
        // janela em que outra renderizava da cópia ainda destrancada
        // (fechar deixou de trancar, intermitente). Quem ainda deve
        // o despejo recebe a tarefa sem remover o item; marca o
        // feito em `finish_evict`.
        if let Some(path) = self.items.iter().find_map(|item| match item {
            PoolItem::Evict { path, pending } if pending.contains(&worker) => Some(path.clone()),
            _ => None,
        }) {
            return Some(PoolItem::Evict {
                path,
                pending: HashSet::new(),
            });
        }
        // Caminho em despejo não renderiza em thread nenhuma até o
        // despejo terminar em todas.
        let evicting: Vec<PathBuf> = self
            .items
            .iter()
            .filter_map(|item| match item {
                PoolItem::Evict { path, .. } => Some(path.clone()),
                PoolItem::Render { .. } => None,
            })
            .collect();
        let seq_of = |item: &PoolItem| match item {
            PoolItem::Render { seq, .. } => *seq,
            PoolItem::Evict { .. } => 0,
        };
        let is_render = |item: &PoolItem, prefetch: bool| matches!(item, PoolItem::Render { prefetch: p, job, .. } if *p == prefetch && !evicting.contains(&job.path));
        let position = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| is_render(item, false))
            .max_by_key(|(_, item)| seq_of(item))
            .or_else(|| {
                self.items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| is_render(item, true))
                    .min_by_key(|(_, item)| seq_of(item))
            })
            .map(|(position, _)| position)?;
        self.items.remove(position)
    }

    /// Marca o despejo de `path` como feito nesta thread; quando
    /// todas fizeram, o item sai da fila e os renders do caminho
    /// voltam a sair.
    fn finish_evict(&mut self, worker: usize, path: &std::path::Path) {
        if let Some(position) = self.items.iter().position(|item| {
            matches!(item, PoolItem::Evict { path: p, pending } if p == path && pending.contains(&worker))
        }) {
            if let PoolItem::Evict { pending, .. } = &mut self.items[position] {
                pending.remove(&worker);
                if pending.is_empty() {
                    self.items.remove(position);
                }
            }
        }
    }

    fn take_renders(
        &mut self,
        mut pred: impl FnMut(OwnerKey, &ThumbnailJob) -> bool,
    ) -> Vec<ThumbnailJob> {
        let mut taken = Vec::new();
        let mut kept = VecDeque::new();
        while let Some(item) = self.items.pop_front() {
            match item {
                PoolItem::Render { owner, job, .. } if pred(owner, &job) => taken.push(job),
                other => kept.push_back(other),
            }
        }
        self.items = kept;
        taken
    }
}

pub(crate) struct ThumbnailPool {
    queue: Mutex<PoolQueue>,
    wake: Condvar,
}

impl Default for ThumbnailPool {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbnailPool {
    pub(crate) fn new() -> Self {
        Self {
            queue: Mutex::new(PoolQueue::default()),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolQueue> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sobe as threads do pool uma vez só. Se uma não subir, as
    /// que subiram continuam servindo (miniatura mais lenta, não
    /// quebrada) e o erro só aparece se nenhuma subir.
    pub(crate) fn ensure_workers(&self, shared: &Arc<Shared>) -> Result<(), std::io::Error> {
        {
            let mut queue = self.lock();
            if queue.started || queue.stopped {
                return Ok(());
            }
            queue.started = true;
        }
        let mut spawned = 0;
        let mut last_error = None;
        for worker in 0..THUMBNAIL_WORKERS {
            let shared = Arc::clone(shared);
            match std::thread::Builder::new()
                .name(format!("bigpdfview-thumbnail-{worker}"))
                .spawn(move || worker_loop(shared, worker))
            {
                Ok(_) => spawned += 1,
                Err(error) => last_error = Some(error),
            }
        }
        if spawned == 0 {
            self.lock().started = false;
            return Err(last_error.expect("nenhuma thread subiu sem erro"));
        }
        Ok(())
    }

    /// Enfileira uma miniatura. Devolve os pedidos despejados pelo
    /// teto por dono (quem chamou responde "cancelado" a eles, fora
    /// do lock), ou o próprio pedido de volta se o pool já encerrou.
    pub(crate) fn submit(
        &self,
        owner: OwnerKey,
        prefetch: bool,
        job: ThumbnailJob,
    ) -> Result<Vec<ThumbnailJob>, ThumbnailJob> {
        let mut dropped = Vec::new();
        {
            let mut queue = self.lock();
            if queue.stopped {
                return Err(job);
            }
            queue.seq += 1;
            let seq = queue.seq;
            queue.items.push_back(PoolItem::Render {
                owner,
                prefetch,
                seq,
                job,
            });
            // Teto por dono: sai primeiro a pré-busca mais antiga;
            // visível só sai se não houver pré-busca para sacrificar.
            loop {
                let own: Vec<usize> = queue
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| {
                        matches!(item, PoolItem::Render { owner: o, .. } if *o == owner)
                    })
                    .map(|(position, _)| position)
                    .collect();
                if own.len() <= MAX_PENDING_THUMBNAILS {
                    break;
                }
                let drop_at = own
                    .iter()
                    .copied()
                    .find(|&position| {
                        matches!(
                            queue.items[position],
                            PoolItem::Render { prefetch: true, .. }
                        )
                    })
                    .unwrap_or(own[0]);
                if let Some(PoolItem::Render { job, .. }) = queue.items.remove(drop_at) {
                    dropped.push(job);
                }
            }
        }
        self.wake.notify_one();
        Ok(dropped)
    }

    /// Cancela as miniaturas enfileiradas de um dono (aba fechou ou
    /// trocou de documento). As em execução terminam e a resposta
    /// tardia é descartada pela geração, como antes.
    pub(crate) fn cancel_owner(&self, owner: OwnerKey) -> Vec<ThumbnailJob> {
        self.lock().take_renders(|job_owner, _| job_owner == owner)
    }

    /// Cancela as miniaturas enfileiradas de um caminho (arquivo
    /// mudou no disco ou última aba fechou).
    pub(crate) fn cancel_path(&self, path: &std::path::Path) -> Vec<ThumbnailJob> {
        self.lock().take_renders(|_, job| job.path == path)
    }

    /// Fecha a cópia deste caminho em todas as threads do pool.
    /// Não mexe na senha compartilhada: quem esquece a senha é o
    /// `forget_document` (antes de enfileirar isto), e um despejo
    /// que chegue depois de uma reabertura só fecha a cópia —
    /// a próxima miniatura reabre com a senha nova.
    pub(crate) fn evict(&self, path: PathBuf) {
        {
            let mut queue = self.lock();
            if queue.stopped {
                return;
            }
            queue.items.push_back(PoolItem::Evict {
                path,
                pending: (0..THUMBNAIL_WORKERS).collect(),
            });
        }
        self.wake.notify_all();
    }

    /// Encerra o pool: devolve as miniaturas pendentes para quem
    /// chamou responder "cancelado", e acorda as threads para
    /// fecharem os documentos e saírem.
    pub(crate) fn shutdown(&self) -> Vec<ThumbnailJob> {
        let pending = {
            let mut queue = self.lock();
            queue.stopped = true;
            queue.take_renders(|_, _| true)
        };
        self.wake.notify_all();
        pending
    }

    #[cfg(test)]
    pub(crate) fn queued_for_owner(&self, owner: OwnerKey) -> usize {
        self.lock()
            .items
            .iter()
            .filter(|item| matches!(item, PoolItem::Render { owner: o, .. } if *o == owner))
            .count()
    }
}

/// Responde "cancelado" a um pedido de miniatura que saiu da fila
/// sem executar, para nenhum tratador da interface ficar pendurado.
pub(crate) fn cancel_thumbnail(job: ThumbnailJob) {
    let _ = job
        .reply
        .send(Err(crate::engine::ThumbnailError::Cancelled));
    (job.wake)();
}

fn worker_loop(shared: Arc<Shared>, worker: usize) {
    let mut store = DocumentStore::default();
    loop {
        let item = {
            let mut queue = shared.thumbnails.lock();
            loop {
                if queue.stopped {
                    return;
                }
                if let Some(item) = queue.pop_next(worker) {
                    break item;
                }
                queue = shared
                    .thumbnails
                    .wake
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        match item {
            PoolItem::Evict { path, .. } => {
                store.evict(&path);
                shared.thumbnails.lock().finish_evict(worker, &path);
                shared.thumbnails.wake.notify_all();
            }
            PoolItem::Render { owner, job, .. } => {
                // Quem responde se este pedido panicar: remetentes
                // clonados antes, porque o pedido é consumido.
                let reply = job.reply.clone();
                let wake = job.wake.clone();
                // Pânico num pedido não mata a thread do pool:
                // fecha os documentos dela (estado do Poppler pode
                // ter ficado inconsistente), responde erro claro e
                // continua. A senha compartilhada fica: as outras
                // threads e a principal não têm nada com o pânico.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::service_work::execute_thumbnail(&shared, &mut store, owner, job)
                }));
                if result.is_err() {
                    store.clear_documents();
                    let _ = reply.send(Err(crate::engine::ThumbnailError::Failed(
                        crate::i18n::tr(
                            "The thumbnail could not be generated (internal failure while reading the PDF).",
                        ),
                    )));
                    wake();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ThumbnailPool, MAX_PENDING_THUMBNAILS};
    use crate::service_jobs::{OwnerKey, ThumbnailJob};
    use std::path::PathBuf;
    use std::sync::{mpsc, Arc};

    fn owner(id: u64) -> OwnerKey {
        OwnerKey {
            instance: 1,
            owner: id,
        }
    }

    fn thumb_job(
        page_index: i32,
    ) -> (ThumbnailJob, mpsc::Receiver<crate::engine::ThumbnailResult>) {
        let (reply, receiver) = mpsc::channel();
        (
            ThumbnailJob {
                generation: 1,
                path: PathBuf::from("/tmp/doc.pdf"),
                page_index,
                rotation: 0,
                max_edge_px: 184,
                reply,
                wake: Arc::new(|| {}),
            },
            receiver,
        )
    }

    #[test]
    fn visible_thumbnails_pass_prefetch_and_cap_drops_oldest_prefetch() {
        // Sem threads: a fila guarda tudo e dá para conferir a
        // ordem de saída e o teto por dono.
        let pool = ThumbnailPool::new();
        // Enche o teto com pré-busca; a visível nova despeja a
        // pré-busca mais antiga, não outra visível.
        let mut receivers = Vec::new();
        for page in 0..MAX_PENDING_THUMBNAILS as i32 {
            let (job, receiver) = thumb_job(page);
            receivers.push(receiver);
            assert!(pool
                .submit(owner(1), true, job)
                .map_err(|_| "pool encerrado")
                .expect("submit")
                .is_empty());
        }
        let (visible, _receiver) = thumb_job(999);
        let dropped = pool
            .submit(owner(1), false, visible)
            .map_err(|_| "pool encerrado")
            .expect("submit");
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].page_index, 0, "saiu a pré-busca mais antiga");
        assert_eq!(pool.queued_for_owner(owner(1)), MAX_PENDING_THUMBNAILS);
        // Outro dono não é afetado pelo teto do primeiro.
        let (other, _receiver) = thumb_job(7);
        assert!(pool
            .submit(owner(2), false, other)
            .map_err(|_| "pool encerrado")
            .expect("submit")
            .is_empty());
        // Ordem de saída: visível primeiro (a mais nova), depois a
        // pré-busca mais antiga.
        let mut queue = pool.lock();
        match queue.pop_next(0).expect("primeiro") {
            super::PoolItem::Render { job, prefetch, .. } => {
                assert!(!prefetch);
                assert_eq!(job.page_index, 7, "visível mais nova primeiro");
            }
            super::PoolItem::Evict { .. } => panic!("despejo inesperado"),
        }
        match queue.pop_next(0).expect("segundo") {
            super::PoolItem::Render { job, prefetch, .. } => {
                assert!(!prefetch);
                assert_eq!(job.page_index, 999);
            }
            super::PoolItem::Evict { .. } => panic!("despejo inesperado"),
        }
        match queue.pop_next(0).expect("terceiro") {
            super::PoolItem::Render { job, prefetch, .. } => {
                assert!(prefetch);
                assert_eq!(job.page_index, 1, "pré-busca mais antiga primeiro");
            }
            super::PoolItem::Evict { .. } => panic!("despejo inesperado"),
        }
    }

    #[test]
    fn cancel_owner_and_shutdown_return_queued_thumbnails() {
        let pool = ThumbnailPool::new();
        for page in 0..3 {
            let (job, _receiver) = thumb_job(page);
            pool.submit(owner(1), false, job)
                .map_err(|_| "pool encerrado")
                .expect("submit");
        }
        let (job, _receiver) = thumb_job(9);
        pool.submit(owner(2), false, job)
            .map_err(|_| "pool encerrado")
            .expect("submit");
        assert_eq!(pool.cancel_owner(owner(1)).len(), 3);
        assert_eq!(pool.queued_for_owner(owner(1)), 0);
        assert_eq!(pool.queued_for_owner(owner(2)), 1);
        // Encerrar devolve o que restou e recusa pedido novo.
        assert_eq!(pool.shutdown().len(), 1);
        let (job, _receiver) = thumb_job(10);
        assert!(pool.submit(owner(2), false, job).is_err());
    }
}
