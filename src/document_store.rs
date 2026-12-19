//! Os documentos abertos do serviço Poppler: cache pequeno (2, o
//! menos usado sai) com sumário, tamanhos e propriedades calculados
//! uma vez e guardados junto. Só a thread dona encosta aqui — os
//! documentos nascem, vivem e morrem nela.

use crate::engine::{OpenError, OutlineEntry};
use crate::service_queue::Shared;
use poppler::Document;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

/// Documento aberto e seus metadados já calculados. Só a thread do
/// serviço encosta nisto.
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
    pub(crate) outline: Option<Vec<OutlineEntry>>,
    pub(crate) properties: Option<Vec<(String, String)>>,
}

/// Os documentos abertos (no máximo 2, o menos usado sai) e as senhas
/// já informadas — só em memória, nunca em disco/log/argv, para
/// reabrir um documento protegido que saiu do cache enquanto ele
/// continua aberto em alguma aba. Fechar a última aba daquele
/// caminho esquece a senha e fecha o documento: fechar é trancar,
/// reabrir pede a senha de novo. A senha é vinculada à impressão
/// digital do arquivo (mtime/tamanho): arquivo trocado no disco
/// não recebe a senha velha — pede a nova.
#[derive(Default)]
pub(crate) struct DocumentStore {
    pub(crate) documents: VecDeque<OpenDocument>,
    pub(crate) passwords: HashMap<PathBuf, (Option<(u128, u64)>, String)>,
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
        // Senha só vale para o arquivo exato em que foi informada:
        // impressão digital diferente, senha esquecida e a abertura
        // pede a senha nova em vez de tentar a velha.
        let password = match self.passwords.get(path) {
            Some((stored_fingerprint, password))
                if *stored_fingerprint == fingerprint && fingerprint.is_some() =>
            {
                Some(password.clone())
            }
            Some(_) => {
                self.passwords.remove(path);
                None
            }
            None => None,
        };
        let opened_with_password = password.is_some();
        let document = match crate::engine::open_document(path, password.as_deref()) {
            Ok(document) => document,
            Err(error) => {
                // Senha guardada que não abre mais não fica para
                // tentar de novo: a próxima abertura pede a senha.
                if password.is_some() {
                    self.passwords.remove(path);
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
        });
        while self.documents.len() > MAX_OPEN_DOCUMENTS {
            // O documento menos usado fecha aqui, na thread dona.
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
        self.passwords.insert(
            path.to_path_buf(),
            (
                crate::cache::file_fingerprint(path),
                password.expect("checked").to_string(),
            ),
        );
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
        });
        while self.documents.len() > MAX_OPEN_DOCUMENTS {
            self.documents.pop_back();
        }
        Ok(page_count)
    }

    pub(crate) fn evict(&mut self, path: &Path) {
        self.documents.retain(|entry| entry.path != path);
    }

    /// Última aba deste caminho fechou: fecha o documento e
    /// esquece a senha. Reabrir pede a senha de novo.
    pub(crate) fn forget(&mut self, path: &Path) {
        self.evict(path);
        self.passwords.remove(path);
    }

    pub(crate) fn clear(&mut self) {
        self.documents.clear();
        self.passwords.clear();
    }
}
