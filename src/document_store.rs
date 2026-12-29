//! Os documentos abertos de uma thread do serviço Poppler: cache
//! pequeno (2, o menos usado sai) com sumário, tamanhos e
//! propriedades calculados uma vez e guardados junto. Cada thread
//! (a principal e as do pool de miniaturas) tem o seu
//! `DocumentStore`: nenhum documento é compartilhado entre
//! threads, cada uma abre a sua cópia — as senhas é que são
//! compartilhadas, pelo `Shared`.

use crate::engine::{CachedRaster, DocumentOutline, OpenError};
use crate::service_queue::Shared;
use poppler::Document;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Documento aberto e seus metadados já calculados. Só a thread
/// dona deste `DocumentStore` encosta nisto.
pub(crate) struct OpenDocument {
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: Option<(u128, u64)>,
    pub(crate) document: Document,
    pub(crate) page_count: i32,
    /// Protegido por senha/criptografia: aberto com senha, ou com
    /// restrições de permissão que só documento cifrado tem. A
    /// impressão usa isto para nunca mandar o arquivo cifrado
    /// direto ao CUPS. (Cifrado que abre sem senha e sem restrição
    /// nenhuma não é detectável pelo Poppler — limitação conhecida.)
    pub(crate) encrypted: bool,
    pub(crate) sizes: Option<Vec<(f64, f64)>>,
    pub(crate) outline: Option<DocumentOutline>,
    pub(crate) properties: Option<Vec<(String, String)>>,
    /// Rasters das páginas já renderizadas (reuso em zoom
    /// menor, reajuste, voltar à página e prévia da folha).
    /// Antes era só a última página explícita: navegar até o
    /// fim e abrir a prévia decodificava a capa de novo
    /// (~200 ms medidos no poemas). Morrem com o documento:
    /// arquivo mudou, senha trancou ou cache despejou, nada
    /// velho é reusado. Teto total em `remember_raster`.
    pub(crate) cached_rasters: Vec<CachedRaster>,
}

/// Os documentos abertos desta thread (no máximo 2, o menos
/// usado sai). As senhas já informadas vivem no `Shared`,
/// compartilhadas entre as threads: fechar a última aba daquele
/// caminho esquece a senha e fecha todas as cópias — fechar é
/// trancar, reabrir pede a senha de novo.
#[derive(Default)]
pub(crate) struct DocumentStore {
    pub(crate) documents: VecDeque<OpenDocument>,
}

const MAX_OPEN_DOCUMENTS: usize = 2;

/// O documento é cifrado? Aberto com senha, sim. Sem senha, só
/// documento cifrado tem permissão restrita (o Poppler devolve
/// permissão total para documento sem criptografia) — é assim que
/// o PDF que abre sem senha mas tem dono/restrições também é
/// detectado, sem falso positivo para documento comum.
fn document_is_encrypted(document: &Document, opened_with_password: bool) -> bool {
    opened_with_password || document.permissions() != poppler::Permissions::FULL
}

/// Teto dos rasters guardados por documento: páginas de ajuste
/// cabem várias; zoom gigante de uma página não expulsa tudo
/// nem estoura a memória.
const CACHED_RASTERS_LIMIT_BYTES: usize = 64 * 1024 * 1024;

impl OpenDocument {
    pub(crate) fn cached_raster_for(
        &self,
        page_index: i32,
        rotation: i32,
    ) -> Option<&CachedRaster> {
        self.cached_rasters
            .iter()
            .find(|raster| raster.page_index == page_index && raster.rotation == rotation)
    }

    /// Guarda o raster desta página (explícita ou pré-busca:
    /// as duas já pagaram o decode). Reuso com ampliação mínima
    /// não substitui o original de escala maior; o mais antigo
    /// sai quando o teto estoura.
    pub(crate) fn remember_raster(&mut self, page: &crate::engine::RenderedPage) {
        // Verifica antes de copiar os pixels. Reabrir ou reduzir uma
        // página já guardada não precisa alocar outro raster inteiro.
        if let Some(position) = self.cached_rasters.iter().position(|cached| {
            cached.page_index == page.page_index
                && cached.rotation == page.rotation
                && cached.scale >= page.scale
        }) {
            let cached = self.cached_rasters.remove(position);
            self.cached_rasters.push(cached);
            return;
        }
        if let Some(raster) = CachedRaster::from_rendered(page) {
            self.insert_raster(raster);
        }
    }

    /// Guarda um raster pronto (renderizado ou vindo da página
    /// lembrada em disco) com as mesmas regras de teto.
    pub(crate) fn insert_raster(&mut self, raster: CachedRaster) {
        if let Some(position) = self.cached_rasters.iter().position(|cached| {
            cached.page_index == raster.page_index && cached.rotation == raster.rotation
        }) {
            if self.cached_rasters[position].scale >= raster.scale {
                let cached = self.cached_rasters.remove(position);
                self.cached_rasters.push(cached);
                return;
            }
            self.cached_rasters.remove(position);
        }
        self.cached_rasters.push(raster);
        while self.cached_rasters.len() > 1
            && self
                .cached_rasters
                .iter()
                .map(|raster| raster.pixels.len())
                .sum::<usize>()
                > CACHED_RASTERS_LIMIT_BYTES
        {
            self.cached_rasters.remove(0);
        }
    }
}

impl DocumentStore {
    /// O documento aberto de `path`, abrindo (uma vez) se preciso.
    /// Arquivo que mudou no disco (mtime/tamanho) é reaberto: nunca
    /// serve conteúdo velho.
    pub(crate) fn get_or_open(
        &mut self,
        shared: &Shared,
        path: &Path,
    ) -> Result<&mut OpenDocument, OpenError> {
        let fingerprint = crate::cache::file_fingerprint(path);
        if let Some(position) = self.documents.iter().position(|entry| {
            entry.path == path && entry.fingerprint == fingerprint && fingerprint.is_some()
        }) {
            shared.note_document_hit();
            let entry = self.documents.remove(position).expect("position checked");
            self.documents.push_front(entry);
            return Ok(self.documents.front_mut().expect("just inserted"));
        }
        // Fora do cache ou arquivo mudou: descarta a cópia velha e abre.
        self.documents.retain(|entry| entry.path != path);
        // Senha compartilhada, só para o arquivo exato em que foi
        // informada (o `Shared` esquece a de impressão diferente).
        let password = shared.password_for(path, fingerprint);
        let opened_with_password = password.is_some();
        let document = match crate::engine::open_document(path, password.as_deref()) {
            Ok(document) => document,
            Err(error) => {
                // Senha guardada que não abre mais não fica para
                // tentar de novo: a próxima abertura pede a senha.
                if let Some(password) = &password {
                    shared.forget_password_if(path, password);
                }
                return Err(error);
            }
        };
        shared.note_open(path);
        let page_count = document.n_pages();
        let encrypted = document_is_encrypted(&document, opened_with_password);
        self.documents.push_front(OpenDocument {
            path: path.to_path_buf(),
            fingerprint,
            document,
            page_count,
            encrypted,
            sizes: None,
            outline: None,
            properties: None,
            cached_rasters: Vec::new(),
        });
        while self.documents.len() > MAX_OPEN_DOCUMENTS {
            // O documento menos usado fecha aqui, na thread dona
            // deste cache.
            self.documents.pop_back();
        }
        Ok(self.documents.front_mut().expect("just inserted"))
    }

    /// Abertura com validação fundida: valida e abre uma vez só, e o
    /// documento fica no cache para a primeira página não parsear de
    /// novo. Com senha, abre com ela e guarda a senha só em memória;
    /// senha errada é erro claro e não derruba um documento já aberto.
    pub(crate) fn open_and_validate(
        &mut self,
        shared: &Shared,
        path: &Path,
        password: Option<&str>,
    ) -> Result<i32, OpenError> {
        if password.is_none() {
            return self.get_or_open(shared, path).map(|entry| entry.page_count);
        }
        let document = crate::engine::open_document(path, password)?;
        shared.note_open(path);
        let page_count = document.n_pages();
        let encrypted = document_is_encrypted(&document, true);
        shared.remember_password(path, password.expect("checked"));
        self.documents.retain(|entry| entry.path != path);
        self.documents.push_front(OpenDocument {
            path: path.to_path_buf(),
            fingerprint: crate::cache::file_fingerprint(path),
            document,
            page_count,
            encrypted,
            sizes: None,
            outline: None,
            properties: None,
            cached_rasters: Vec::new(),
        });
        while self.documents.len() > MAX_OPEN_DOCUMENTS {
            self.documents.pop_back();
        }
        Ok(page_count)
    }

    pub(crate) fn evict(&mut self, path: &Path) {
        self.documents.retain(|entry| entry.path != path);
    }

    /// Última aba deste caminho fechou: fecha a cópia desta
    /// thread e esquece a senha compartilhada. Reabrir pede a
    /// senha de novo. As cópias do pool são fechadas pelo despejo
    /// enfileirado no `forget_document`.
    pub(crate) fn forget(&mut self, shared: &Shared, path: &Path) {
        self.evict(path);
        shared.forget_password(path);
    }

    /// Fecha só os documentos desta thread, sem tocar nas senhas
    /// compartilhadas: é o caminho do pânico numa thread do pool,
    /// que não pode trancar o documento para as outras.
    pub(crate) fn clear_documents(&mut self) {
        self.documents.clear();
    }

    /// Fecha os documentos desta thread e esquece todas as
    /// senhas: pânico na thread principal, como antes do pool.
    pub(crate) fn clear(&mut self, shared: &Shared) {
        self.documents.clear();
        shared.clear_passwords();
    }
}
