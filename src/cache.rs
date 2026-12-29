use std::collections::HashMap;
use std::hash::Hash;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Teto somado de todos os caches de imagem (páginas de todas as
/// abas e miniaturas). Cada cache também tem o teto próprio; este é o
/// teto do conjunto, para abrir várias abas de documento grande não
/// somar o teto de cada uma sem limite.
pub const GLOBAL_CACHE_LIMIT_BYTES: usize = 192 * 1024 * 1024;

/// Contabilidade compartilhada do teto global: quanto todos os caches
/// juntos estão usando agora.
pub struct MemoryBudget {
    limit: usize,
    used: Mutex<usize>,
}

impl MemoryBudget {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            used: Mutex::new(0),
        })
    }

    /// O orçamento único do programa.
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<MemoryBudget>> = OnceLock::new();
        GLOBAL
            .get_or_init(|| MemoryBudget::new(GLOBAL_CACHE_LIMIT_BYTES))
            .clone()
    }

    fn used(&self) -> usize {
        *self.used.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn adjust(&self, delta: isize) {
        let mut used = self.used.lock().unwrap_or_else(|p| p.into_inner());
        *used = used.saturating_add_signed(delta);
    }

    /// Quanto um cache que já usa `own_bytes` ainda pode crescer sem
    /// estourar o teto somado (o que as outras abas usam conta contra).
    fn allowance(&self, own_bytes: usize) -> usize {
        let others = self.used().saturating_sub(own_bytes);
        self.limit.saturating_sub(others)
    }
}

/// Cobrança avulsa no orçamento global, para imagem que vive fora
/// de um cache (página atual cuja inserção foi recusada, miniatura
/// visível idem): sem ela, cada aba segurava até uma página inteira
/// não contada e o teto somado era ficção. Soltar a cobrança
/// devolve os bytes.
pub struct BudgetCharge {
    budget: Arc<MemoryBudget>,
    bytes: usize,
}

impl BudgetCharge {
    pub fn new(bytes: usize) -> Self {
        Self::with_budget(MemoryBudget::global(), bytes)
    }

    pub fn with_budget(budget: Arc<MemoryBudget>, bytes: usize) -> Self {
        budget.adjust(bytes as isize);
        Self { budget, bytes }
    }
}

impl Drop for BudgetCharge {
    fn drop(&mut self) {
        self.budget.adjust(-(self.bytes as isize));
    }
}

/// Identity of a file on disk used to invalidate the render cache: the
/// modification time (nanoseconds since the epoch) and the file size.
/// Both must match for a cached render to be trusted. Nanosecond
/// resolution matters: regenerating a PDF (LaTeX, LibreOffice) within
/// the same second at the same size used to keep the stale render.
pub(crate) fn file_fingerprint(path: &Path) -> Option<(u128, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((mtime, metadata.len()))
}

pub struct LruCache<K, V> {
    entries: HashMap<K, Entry<V>>,
    byte_limit: usize,
    budget: Arc<MemoryBudget>,
    bytes_used: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    rejected: u64,
}

/// Contadores internos do cache (testes/diagnóstico). Não vão para
/// a barra de status: telemetria não é comunicação com o usuário.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub rejected: u64,
    pub bytes_used: usize,
    pub entries: usize,
}

struct Entry<V> {
    value: V,
    bytes: usize,
    last_used: u64,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(byte_limit: usize) -> Self {
        Self::with_budget(byte_limit, MemoryBudget::global())
    }

    pub fn with_budget(byte_limit: usize, budget: Arc<MemoryBudget>) -> Self {
        Self {
            entries: HashMap::new(),
            byte_limit,
            budget,
            bytes_used: 0,
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            rejected: 0,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.clock = self.clock.wrapping_add(1);
        let Some(entry) = self.entries.get_mut(key) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        self.hits = self.hits.saturating_add(1);
        entry.last_used = self.clock;
        Some(&entry.value)
    }

    /// Looks an entry up without touching recency or statistics: the
    /// draw function and the prefetch filter run per frame / per
    /// navigation and must not renew entries just by checking them.
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Chaves presentes, sem tocar recência: a prévia de zoom
    /// procura a melhor página já renderizada entre elas.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.keys()
    }

    /// Insere despejando o menos usado até caber. Devolve `false`
    /// quando a entrada foi recusada pelo teto (próprio ou somado):
    /// quem guarda a imagem fora do cache mesmo assim precisa
    /// cobrá-la do orçamento (`BudgetCharge`), senão ela some da
    /// contabilidade.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) -> bool {
        if bytes > self.byte_limit {
            self.rejected = self.rejected.saturating_add(1);
            return false;
        }

        // Verifica antes de remover a versão existente. Uma cobrança
        // externa pode ter reduzido o espaço desde a última inserção.
        let effective_limit = self.byte_limit.min(self.budget.allowance(self.bytes_used));
        if bytes > effective_limit {
            self.rejected = self.rejected.saturating_add(1);
            return false;
        }

        if let Some(old) = self.entries.remove(&key) {
            self.bytes_used -= old.bytes;
            self.budget.adjust(-(old.bytes as isize));
        }

        // Teto efetivo: o menor entre o teto deste cache e o que sobra
        // do orçamento global depois do que os outros caches usam.
        // Despeja o menos usado daqui até caber; se nem vazio couber
        // (outras abas segurando o orçamento), recusa a entrada em vez
        // de estourar o teto somado.
        while self.bytes_used.saturating_add(bytes) > effective_limit {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };

            if let Some(oldest) = self.entries.remove(&oldest_key) {
                self.bytes_used -= oldest.bytes;
                self.budget.adjust(-(oldest.bytes as isize));
                self.evictions = self.evictions.saturating_add(1);
            }
        }

        self.clock = self.clock.wrapping_add(1);
        self.bytes_used += bytes;
        self.budget.adjust(bytes as isize);
        self.entries.insert(
            key,
            Entry {
                value,
                bytes,
                last_used: self.clock,
            },
        );
        true
    }

    #[cfg(test)]
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    /// Removes every entry and resets the accounting. Used when a document
    /// is closed and when the file on disk changed under us.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.budget.adjust(-(self.bytes_used as isize));
        self.bytes_used = 0;
        self.clock = 0;
        self.hits = 0;
        self.misses = 0;
        self.evictions = 0;
        self.rejected = 0;
    }

    #[cfg(test)]
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            rejected: self.rejected,
            bytes_used: self.bytes_used,
            entries: self.entries.len(),
        }
    }
}

impl<K, V> Drop for LruCache<K, V> {
    fn drop(&mut self) {
        // Devolve os bytes ao orçamento global: fechar uma aba libera
        // espaço para as outras.
        self.budget.adjust(-(self.bytes_used as isize));
    }
}

#[cfg(test)]
mod tests {
    use super::{LruCache, MemoryBudget};

    #[test]
    fn evicts_least_recently_used_entry_to_respect_byte_limit() {
        let mut cache = LruCache::new(9);
        cache.insert("first", 1, 4);
        cache.insert("second", 2, 4);
        assert_eq!(cache.get(&"first"), Some(&1));

        cache.insert("third", 3, 5);

        assert_eq!(cache.bytes_used(), 9);
        assert_eq!(cache.get(&"first"), Some(&1));
        assert_eq!(cache.get(&"second"), None);
        assert_eq!(cache.get(&"third"), Some(&3));
    }

    #[test]
    fn ignores_entries_larger_than_the_entire_budget() {
        let mut cache = LruCache::new(4);
        cache.insert("oversized", 1, 5);

        assert_eq!(cache.bytes_used(), 0);
        assert_eq!(cache.get(&"oversized"), None);
    }

    #[test]
    fn cache_stats_track_hits_misses_evictions_and_rejections() {
        let mut cache = LruCache::new(5);
        assert_eq!(cache.get(&"missing"), None);
        cache.insert("first", 1, 3);
        assert_eq!(cache.get(&"first"), Some(&1));
        cache.insert("second", 2, 3);
        cache.insert("oversized", 3, 6);

        let stats = cache.stats();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.evictions, 1);
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.bytes_used, 3);
    }

    #[test]
    fn replacing_an_entry_updates_its_accounted_size() {
        let mut cache = LruCache::new(8);
        cache.insert("page", 1, 4);
        cache.insert("page", 2, 6);

        assert_eq!(cache.bytes_used(), 6);
        assert_eq!(cache.get(&"page"), Some(&2));
    }

    #[test]
    fn external_charge_can_reduce_allowance_below_existing_bytes() {
        let budget = MemoryBudget::new(100);
        let mut cache = LruCache::with_budget(100, budget.clone());
        assert!(cache.insert("a", 1, 60));
        let _charge = super::BudgetCharge::with_budget(budget.clone(), 70);
        // O cache deve despejar entradas até caber, sem subtração negativa.
        assert!(cache.insert("b", 2, 20));
        assert_eq!(cache.peek(&"a"), None);
        assert_eq!(budget.used(), 90);
    }

    #[test]
    fn rejected_replacement_preserves_existing_entry() {
        let budget = MemoryBudget::new(100);
        let mut cache = LruCache::with_budget(100, budget.clone());
        assert!(cache.insert("a", 1, 40));
        let _charge = super::BudgetCharge::with_budget(budget.clone(), 50);
        assert!(!cache.insert("a", 2, 60));
        assert_eq!(cache.peek(&"a"), Some(&1));
        assert_eq!(budget.used(), 90);
    }

    #[test]
    fn clear_empties_the_cache_and_resets_the_accounting() {
        let mut cache = LruCache::new(8);
        cache.insert("page", 1, 4);
        assert_eq!(cache.get(&"page"), Some(&1));
        cache.clear();

        assert_eq!(cache.bytes_used(), 0);
        assert_eq!(cache.get(&"page"), None);
        let stats = cache.stats();
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.entries, 0);
    }

    #[test]
    fn file_fingerprint_changes_when_the_file_changes() {
        let dir = std::env::temp_dir().join("bigpdfview-fingerprint-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("doc.pdf");
        std::fs::write(&path, b"first").unwrap();
        let first = super::file_fingerprint(&path).expect("fingerprint");
        std::fs::write(&path, b"second version, longer").unwrap();
        let second = super::file_fingerprint(&path).expect("fingerprint");
        assert_ne!(first, second);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn peek_and_contains_do_not_touch_recency_or_stats() {
        let mut cache = LruCache::new(9);
        cache.insert("first", 1, 4);
        cache.insert("second", 2, 4);
        assert_eq!(cache.peek(&"first"), Some(&1));
        assert!(cache.contains(&"second"));
        assert!(!cache.contains(&"missing"));
        // "first" was only peeked, so it is still the eviction victim.
        cache.insert("third", 3, 5);
        assert_eq!(cache.peek(&"first"), None);
        assert_eq!(cache.peek(&"second"), Some(&2));
        assert_eq!(cache.stats().hits, 0);
        assert_eq!(cache.stats().misses, 0);
    }

    #[test]
    fn global_budget_caps_the_sum_of_all_caches() {
        // Duas "abas" com teto próprio de 100, orçamento somado de 120:
        // a segunda não consegue encher o teto dela porque a primeira
        // já segura 80 do conjunto.
        let budget = MemoryBudget::new(120);
        let mut first = LruCache::with_budget(100, budget.clone());
        let mut second = LruCache::with_budget(100, budget.clone());
        first.insert("a", 1, 80);
        second.insert("b", 2, 80);
        assert_eq!(second.bytes_used(), 0, "não cabia no teto somado");
        second.insert("c", 3, 40);
        assert_eq!(second.bytes_used(), 40);
        assert_eq!(budget.used(), 120);
        // Fechar a primeira aba devolve o espaço.
        drop(first);
        assert_eq!(budget.used(), 40);
        second.insert("d", 4, 60);
        assert_eq!(second.bytes_used(), 100);
        // Limpar também devolve.
        second.clear();
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn insert_reports_rejection_and_charge_counts_outside_the_cache() {
        let budget = MemoryBudget::new(100);
        let mut cache = LruCache::with_budget(100, budget.clone());
        // Imagem fora do cache (página atual recusada, miniatura
        // visível) cobra do mesmo orçamento e devolve ao soltar.
        let charge = super::BudgetCharge::with_budget(budget.clone(), 30);
        assert_eq!(budget.used(), 30);
        // Com 30 cobrados fora, 80 não cabe no teto somado mesmo
        // com o cache vazio: recusa dita, não silenciosa.
        assert!(!cache.insert("a", 1, 80));
        assert!(cache.insert("a", 1, 60));
        assert_eq!(budget.used(), 90);
        // Nem despejando o próprio cache o "b" cabe (30 + 80 > 100).
        assert!(!cache.insert("b", 2, 80));
        assert!(budget.used() <= 100);
        drop(charge);
        assert_eq!(budget.used(), 60);
    }

    #[test]
    fn file_fingerprint_is_none_for_a_missing_file() {
        assert_eq!(
            super::file_fingerprint(std::path::Path::new("/definitely/not/here.pdf")),
            None
        );
    }
}
